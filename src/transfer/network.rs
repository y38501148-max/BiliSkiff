use super::{
    Options, Task,
    checkpoint::{CHUNK, Track},
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use reqwest::{
    StatusCode,
    blocking::{Client, Response},
    header::{
        ACCEPT_ENCODING, CONTENT_RANGE, CONTENT_TYPE, ETAG, HeaderValue, IF_RANGE, RANGE, REFERER,
    },
    redirect::Policy,
};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Read, Write},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc::{RecvTimeoutError, SyncSender, sync_channel},
    },
    thread,
    time::{Duration, Instant},
};
use url::Url;

const SAMPLE: u64 = 4096;

fn trusted(url: &Url) -> bool {
    let Some(host) = url.domain() else {
        return false;
    };
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && (host.ends_with(".bilivideo.com") || host.ends_with(".bilivideo.cn"))
        && (url.port().is_none()
            || (host.ends_with(".mcdn.bilivideo.cn") && url.port() == Some(4483)))
}

/// An official Bilibili edge can redirect the same media object to its
/// storage provider. Never accept such a URL as an initial user-supplied source.
fn allowed_hop(previous: &[Url], next: &Url) -> bool {
    if previous.len() > 4 {
        return false;
    }
    if trusted(next) {
        return true;
    }
    previous.last().is_some_and(|from| {
        trusted(from)
            && from
                .domain()
                .is_some_and(|h| h.starts_with("upos-") && h.ends_with(".bilivideo.com"))
            && next.scheme() == "https"
            && next.username().is_empty()
            && next.password().is_none()
            && next.port().is_none()
            && next.path() == from.path()
            && next
                .domain()
                .is_some_and(|h| h.ends_with(".huatongcloud.com"))
    })
}

#[derive(Clone)]
pub(super) struct Network {
    pub options: Options,
    client: Client,
    #[cfg(test)]
    local: bool,
}

struct Resource {
    id: [u8; 32],
    total: u64,
    etag: Option<HeaderValue>,
    head: [u8; 32],
    tail: Box<[u8; SAMPLE as usize]>,
}

enum Event {
    Start(Option<u64>),
    Data(Vec<u8>),
    End,
    Ranges(Resource),
    Traffic(usize),
    Chunk(usize, Vec<u8>),
}

type Sender = SyncSender<Result<Event>>;

fn send(tx: &Sender, event: Event) -> Result<()> {
    tx.send(Ok(event)).map_err(|_| anyhow!("已取消"))
}

fn worker(tx: Sender, job: impl FnOnce(&Sender) -> Result<()> + Send + 'static) -> Result<()> {
    thread::Builder::new()
        .spawn(move || {
            if let Err(e) = job(&tx) {
                let _ = tx.send(Err(e));
            }
        })
        .context("无法启动下载线程")?;
    Ok(())
}

impl Network {
    pub fn new(options: Options) -> Result<Self> {
        let client = crate::network::client_builder(options.ipv6_only)
            .user_agent(crate::USER_AGENT)
            .https_only(true)
            .referer(false)
            .redirect(Policy::custom(|attempt| {
                if allowed_hop(attempt.previous(), attempt.url()) {
                    attempt.follow()
                } else {
                    attempt.stop()
                }
            }))
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|_| anyhow!("无法初始化下载客户端"))?;
        Ok(Self {
            client,
            options,
            #[cfg(test)]
            local: false,
        })
    }

    #[cfg(test)]
    pub fn local(options: Options) -> Self {
        let client = crate::network::client_builder(options.ipv6_only)
            .user_agent(crate::USER_AGENT)
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .redirect(Policy::none())
            .build()
            .unwrap();
        Self {
            client,
            options,
            local: true,
        }
    }

    fn get(
        &self,
        url: &Url,
        range: Option<(u64, u64)>,
        etag: Option<&HeaderValue>,
    ) -> Result<Response> {
        let mut request = self
            .client
            .get(url.clone())
            .header(REFERER, "https://www.bilibili.com/")
            .header(ACCEPT_ENCODING, "identity");
        if let Some((start, end)) = range {
            request = request.header(RANGE, format!("bytes={start}-{end}"));
        }
        if let Some(tag) = etag {
            request = request.header(IF_RANGE, tag.clone());
        }
        let response = request.send().map_err(|_| anyhow!("无法连接视频服务器"))?;
        let status = response.status();
        ensure!(
            matches!(
                status,
                StatusCode::OK | StatusCode::PARTIAL_CONTENT | StatusCode::RANGE_NOT_SATISFIABLE
            ),
            "视频服务器返回 HTTP {}",
            status.as_u16()
        );
        if status == StatusCode::RANGE_NOT_SATISFIABLE {
            return Ok(response);
        }
        if let Some(kind) = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
        {
            ensure!(
                !kind.starts_with("text/") && !kind.contains("json"),
                "视频服务器未返回媒体数据"
            );
        }
        Ok(response)
    }

    fn probe(&self, url: &Url, tx: &Sender) -> Result<()> {
        let mut first = self.get(url, Some((0, SAMPLE - 1)), None)?;
        if first.status() == StatusCode::OK {
            return self.stream(first, tx);
        }
        if first.status() == StatusCode::RANGE_NOT_SATISFIABLE {
            return self.stream(self.get(url, None, None)?, tx);
        }
        let total = first
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.rsplit_once('/'))
            .and_then(|(_, s)| s.parse::<u64>().ok())
            .filter(|n| *n > 0)
            .context("媒体总长度无效")?;
        let etag = first
            .headers()
            .get(ETAG)
            .filter(|v| v.as_bytes().starts_with(b"\"") && v.as_bytes().ends_with(b"\""))
            .cloned();
        let n = SAMPLE.min(total);
        validate_range(&first, 0, n, total, etag.as_ref())?;
        if total <= CHUNK {
            if total > n {
                drop(first);
                first = self.get(url, Some((0, total - 1)), etag.as_ref())?;
                ensure!(first.content_length() == Some(total), "媒体总长度发生变化");
            }
            return self.stream(first, tx);
        }
        // Some CDNs issue a fresh Last-Modified timestamp on every request.
        // Bind the checkpoint to the path, length and both ends of the media.
        let mut hash = Sha256::new();
        hash.update(CHUNK.to_le_bytes());
        hash.update(total.to_le_bytes());
        hash.update(url.path().as_bytes());
        hash.update([0]);
        if let Some(tag) = &etag {
            hash.update(tag.as_bytes());
        }
        let mut sample = [0; SAMPLE as usize];
        first
            .read_exact(&mut sample)
            .map_err(|_| anyhow!("媒体首段不完整"))?;
        let head = Sha256::digest(sample).into();
        hash.update(sample);
        send(tx, Event::Traffic(sample.len()))?;
        let start = total - SAMPLE;
        let mut last = self.get(url, Some((start, total - 1)), etag.as_ref())?;
        if last.status() == StatusCode::OK {
            return self.stream(last, tx);
        }
        validate_range(&last, start, total, total, etag.as_ref())?;
        last.read_exact(&mut sample)
            .map_err(|_| anyhow!("媒体末段不完整"))?;
        hash.update(sample);
        send(tx, Event::Traffic(sample.len()))?;
        send(
            tx,
            Event::Ranges(Resource {
                head,
                tail: Box::new(sample),
                id: hash.finalize().into(),
                total,
                etag,
            }),
        )
    }

    fn buffer_size(&self) -> usize {
        match self.options.limit_kib {
            0 => 64 * 1024,
            n => (n as usize * 128 / self.options.threads as usize).clamp(32, 64 * 1024),
        }
    }

    fn stream(&self, mut response: Response, tx: &Sender) -> Result<()> {
        let total = response.content_length();
        if response.status() != StatusCode::OK {
            let len = total.context("媒体长度无效")?;
            validate_range(&response, 0, len, len, None)?;
        }
        send(tx, Event::Start(total))?;
        let mut buf = vec![0; self.buffer_size()];
        let mut done = 0;
        loop {
            let n = response
                .read(&mut buf)
                .map_err(|_| anyhow!("媒体下载中断"))?;
            if n == 0 {
                break;
            }
            done += n as u64;
            send(tx, Event::Data(buf[..n].to_vec()))?;
        }
        ensure!(
            done > 0 && total.is_none_or(|size| size == done),
            "下载内容为空或不完整"
        );
        send(tx, Event::End)
    }

    fn chunk(&self, url: &Url, resource: &Resource, index: usize, tx: &Sender) -> Result<()> {
        let start = index as u64 * CHUNK;
        let end = (start + CHUNK).min(resource.total);
        let mut response = self.get(url, Some((start, end - 1)), resource.etag.as_ref())?;
        validate_range(
            &response,
            start,
            end,
            resource.total,
            resource.etag.as_ref(),
        )?;
        let mut bytes = vec![0; (end - start) as usize];
        for buf in bytes.chunks_mut(self.buffer_size()) {
            response
                .read_exact(buf)
                .map_err(|_| anyhow!("下载分片中断"))?;
            send(tx, Event::Traffic(buf.len()))?;
        }
        if start == 0 {
            ensure!(
                Sha256::digest(&bytes[..SAMPLE as usize])[..] == resource.head,
                "媒体首段在下载期间发生变化"
            );
        }
        let tail_start = resource.total - SAMPLE;
        if end > tail_start {
            let from = start.max(tail_start);
            ensure!(
                bytes[(from - start) as usize..]
                    == resource.tail[(from - tail_start) as usize..(end - tail_start) as usize],
                "媒体末段在下载期间发生变化"
            );
        }
        send(tx, Event::Chunk(index, bytes))
    }

    pub fn download(&self, task: &mut Task<'_>, urls: &[String], track: &mut Track) -> Result<()> {
        let urls: Vec<_> = urls
            .iter()
            .filter_map(|s| Url::parse(s).ok())
            .filter(|url| {
                #[cfg(test)]
                if self.local {
                    return matches!(url.host_str(), Some("127.0.0.1" | "localhost"));
                }
                trusted(url)
            })
            .take(6)
            .collect();
        ensure!(!urls.is_empty(), "缺少可信的哔哩哔哩 HTTPS 媒体地址");
        let mut file = File::options()
            .write(true)
            .open(&track.path)
            .context("无法打开临时文件")?;
        let mut last = anyhow!("没有可用的下载地址");
        for (attempt, url) in urls
            .iter()
            .cycle()
            .take((urls.len() + 1).max(3))
            .enumerate()
        {
            if attempt > 0 {
                task.pause(Duration::from_millis(250))?;
            }
            task.progress(track.stage, 0, None)?;
            match self.attempt(task, url, track, &mut file) {
                Ok(()) => return Ok(()),
                Err(err) => {
                    task.check()?;
                    if err.is::<std::io::Error>() {
                        return Err(err).context("写入临时文件失败，请检查剩余空间");
                    }
                    last = err;
                }
            }
        }
        if self.options.ipv6_only {
            bail!("仅 IPv6 模式下媒体下载失败（{last}），请检查 IPv6 连接和 CDN 可用性");
        }
        Err(last)
    }

    fn attempt(
        &self,
        task: &mut Task<'_>,
        url: &Url,
        track: &mut Track,
        file: &mut File,
    ) -> Result<()> {
        let (tx, rx) = sync_channel(1);
        let (network, source) = (self.clone(), url.clone());
        worker(tx.clone(), move |tx| network.probe(&source, tx))?;
        let mut done = 0;
        let mut total = None;
        let mut remaining = 0;
        let mut received = 0;
        let mut updated = Instant::now();
        let mut budget = Instant::now();
        let mut sender = Some(tx);
        loop {
            task.check()?;
            let event = match rx.recv_timeout(Duration::from_millis(80)) {
                Ok(event) => event?,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => bail!("下载线程意外退出"),
            };
            let traffic = match event {
                Event::Start(size) => {
                    sender.take();
                    track.reset(file)?;
                    total = size;
                    task.progress(track.stage, 0, total)?;
                    0
                }
                Event::Data(bytes) => {
                    file.write_all(&bytes)?;
                    done += bytes.len() as u64;
                    bytes.len()
                }
                Event::End => return task.progress(track.stage, done, total),
                Event::Traffic(n) => {
                    if remaining > 0 {
                        received += n as u64;
                    }
                    n
                }
                Event::Ranges(resource) => {
                    track.restore(file, resource.id, resource.total, task)?;
                    total = Some(resource.total);
                    let missing = Arc::new(track.missing());
                    remaining = missing.len();
                    done = resource.total
                        - missing
                            .iter()
                            .map(|&i| CHUNK.min(resource.total - i as u64 * CHUNK))
                            .sum::<u64>();
                    received = done;
                    task.progress(track.stage, done, total)?;
                    if remaining == 0 {
                        return Ok(());
                    }
                    let resource = Arc::new(resource);
                    let next = Arc::new(AtomicUsize::new(0));
                    let sender = sender.take().context("重复的分片请求")?;
                    for _ in 0..remaining.min(self.options.threads as usize) {
                        let (network, source) = (self.clone(), url.clone());
                        let (next, missing, resource) =
                            (next.clone(), missing.clone(), resource.clone());
                        worker(sender.clone(), move |tx| {
                            while let Some(&index) =
                                missing.get(next.fetch_add(1, Ordering::Relaxed))
                            {
                                network.chunk(&source, &resource, index, tx)?;
                            }
                            Ok(())
                        })?;
                    }
                    0
                }
                Event::Chunk(index, bytes) => {
                    track.write(file, index, &bytes)?;
                    done += bytes.len() as u64;
                    remaining -= 1;
                    if remaining == 0 {
                        return task.progress(track.stage, done, total);
                    }
                    task.progress(track.stage, received, total)?;
                    0
                }
            };
            // Backpressure on the bounded channel applies one budget to all workers.
            if self.options.limit_kib > 0 && traffic > 0 {
                budget += Duration::from_secs_f64(
                    traffic as f64 / (1024.0 * self.options.limit_kib as f64),
                );
                task.pause(budget.saturating_duration_since(Instant::now()))?;
            }
            if updated.elapsed() >= Duration::from_millis(100) {
                task.progress(track.stage, done.max(received.saturating_sub(1)), total)?;
                updated = Instant::now();
            }
        }
    }
}

fn validate_range(
    response: &Response,
    start: u64,
    end: u64,
    total: u64,
    etag: Option<&HeaderValue>,
) -> Result<()> {
    ensure!(start < end && end <= total, "服务器返回的分片长度无效");
    let expected = format!("bytes {start}-{}/{total}", end - 1);
    ensure!(
        response.status() == StatusCode::PARTIAL_CONTENT
            && response.content_length() == Some(end - start)
            && response
                .headers()
                .get(CONTENT_RANGE)
                .is_some_and(|h| h == expected.as_str())
            && etag.is_none_or(|tag| response.headers().get(ETAG) == Some(tag)),
        "服务器返回的分片范围、长度或版本不一致"
    );
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_redirect_requires_matching_https_object_and_trusted_origin() {
        let original = Url::parse("https://upos-sz-mirrorhw.bilivideo.com/v/a.m4s?x=1").unwrap();
        let edge = Url::parse("https://example.sd15.huatongcloud.com/v/a.m4s?x=2").unwrap();
        assert!(!trusted(&edge));
        assert!(!allowed_hop(&[], &edge));
        assert!(allowed_hop(std::slice::from_ref(&original), &edge));
        for u in [
            "http://example.sd15.huatongcloud.com/v/a.m4s",
            "https://example.sd15.huatongcloud.com/v/b.m4s",
            "https://example.sd15.huatongcloud.com:8443/v/a.m4s",
            "https://example.sd15.huatongcloud.com.invalid.net/v/a.m4s",
            "https://name@example.sd15.huatongcloud.com/v/a.m4s",
        ] {
            assert!(!allowed_hop(
                std::slice::from_ref(&original),
                &Url::parse(u).unwrap()
            ));
        }
        assert!(!allowed_hop(&vec![original; 5], &edge));
    }

    #[test]
    fn cdn_policy_applies_to_every_hop() {
        for url in [
            "https://upos-sz-mirrorali.bilivideo.com/v.m4s?token=ok",
            "https://edge.bilivideo.cn:443/video",
            "https://a.mcdn.bilivideo.cn:4483/video",
        ] {
            assert!(trusted(&Url::parse(url).unwrap()));
        }
        for url in [
            "http://cdn.bilivideo.cn/video",
            "https://cdn.bilivideo.com.example.org/video",
            "https://evilbilivideo.com/video",
            "https://cdn.bilivideo.com@evil.example/video",
            "https://user@cdn.bilivideo.com/video",
            "https://cdn.bilivideo.com:8080/video",
            "https://cdn.bilivideo.cn:4483/video",
            "https://127.0.0.1/video",
            "file:///tmp/test.mp4",
        ] {
            assert!(!trusted(&Url::parse(url).unwrap()));
        }
    }
}
