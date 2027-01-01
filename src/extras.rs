//! Optional sidecars. Never change the media file or forward a session to a CDN.
use crate::{api::Api, auth::Session};
use flate2::read::{DeflateDecoder, GzDecoder, ZlibDecoder};
use reqwest::{
    blocking::Client,
    header::{CONTENT_ENCODING, REFERER},
    redirect::Policy,
};
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tempfile::NamedTempFile;
use url::Url;

mod subtitle;
#[cfg(test)]
mod tests;

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Extras {
    pub cover: bool,
    pub subtitle: Option<String>,
    pub language: Option<String>,
    pub danmaku: bool,
    pub nfo: bool,
}

pub struct Details<'a> {
    pub bvid: &'a str,
    pub cid: u64,
    pub title: &'a str,
    pub part: &'a str,
    pub author: &'a str,
    pub cover_url: &'a str,
    pub duration_ms: u64,
    pub page: usize,
    pub ep_id: Option<u64>,
}

#[derive(Default)]
pub struct Report {
    pub paths: Vec<PathBuf>,
    pub warnings: Vec<String>,
}

// Only fixed messages cross this boundary. Network errors can carry signed URLs.
type Result<T> = std::result::Result<T, &'static str>;
type Sidecar = (String, Vec<u8>);
const MIB: usize = 1024 * 1024;
const TOO_LARGE: &str = "文件超过大小限制";
const EXISTING: &str = "已保留同名文件";

fn check(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err("已取消")
    } else {
        Ok(())
    }
}

/// Reuse the same cover across adjacent parts of a multi-page upload.
#[derive(Default)]
pub(crate) struct Batch {
    cover: Option<(String, Sidecar)>,
}

impl Batch {
    pub(crate) fn save(
        &mut self,
        api: &Api,
        session: Option<&Session>,
        details: &Details<'_>,
        options: &Extras,
        destination: &Path,
        cancel: &AtomicBool,
    ) -> Report {
        let mut report = Report::default();
        let mut add = |label: &str, result: Result<Sidecar>| match result
            .and_then(|(ext, data)| publish(destination, &ext, &data, cancel))
        {
            Ok(path) => report.paths.push(path),
            Err(EXISTING) => {}
            Err(msg) => report.warnings.push(format!("{label}保存失败，{msg}")),
        };
        if options.nfo {
            add(
                "NFO",
                check(cancel).map(|()| ("nfo".into(), nfo(details).into_bytes())),
            );
        }
        if !options.cover && !options.danmaku && options.subtitle.is_none()
            || check(cancel).is_err()
        {
            return report;
        }
        let Ok(client) = crate::network::client_builder(api.ipv6_only)
            .user_agent(crate::USER_AGENT)
            .https_only(true)
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(6))
            .timeout(Duration::from_secs(15))
            .build()
        else {
            report.warnings.push("无法初始化附加文件网络连接".into());
            return report;
        };
        let download = Download { client, cancel };
        if options.cover
            && !["jpg", "png", "webp"].iter().any(|ext| {
                std::fs::symlink_metadata(destination.with_extension(ext))
                    .is_ok_and(|m| m.is_file() && m.len() > 0)
            })
        {
            let cover = match &self.cover {
                Some((source, file)) if source == details.cover_url => Ok(file.clone()),
                _ => download.cover(details.cover_url).inspect(|file| {
                    self.cover = Some((details.cover_url.to_owned(), file.clone()));
                }),
            };
            add("封面", cover);
        }
        if options.danmaku && check(cancel).is_ok() {
            add("弹幕", download.danmaku(details.cid));
        }
        if let Some(format) = &options.subtitle
            && check(cancel).is_ok()
        {
            add(
                "字幕",
                subtitle::fetch(
                    &download,
                    api,
                    session,
                    details,
                    format,
                    options.language.as_deref(),
                ),
            );
        }
        report
    }
}

fn publish(media: &Path, extension: &str, bytes: &[u8], cancel: &AtomicBool) -> Result<PathBuf> {
    check(cancel)?;
    // Reuse the selected local stem. Remote titles and language labels never become paths.
    let stem = media
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or("无效的文件名")?;
    let base = stem
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let device = matches!(
        base.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || matches!(
        base.as_bytes(),
        [b'C', b'O', b'M', b'0'..=b'9'] | [b'L', b'P', b'T', b'0'..=b'9']
    );
    if device
        || stem.trim_matches([' ', '.']).is_empty()
        || stem
            .chars()
            .any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c))
        || extension
            .split('.')
            .any(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    {
        return Err("无效的文件名");
    }
    let path = media.with_extension(extension);
    let mut tmp = NamedTempFile::new_in(media.parent().ok_or("无效的文件目录")?)
        .map_err(|_| "无法创建临时文件")?;
    tmp.write_all(bytes)
        .and_then(|()| tmp.as_file().sync_all())
        .map_err(|_| "写入磁盘失败")?;
    check(cancel)?;
    tmp.persist_noclobber(&path).map_err(|e| {
        if e.error.kind() == std::io::ErrorKind::AlreadyExists
            && std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() > 0)
        {
            EXISTING
        } else {
            "无法写入目标目录"
        }
    })?;
    Ok(path)
}

fn cdn_url(raw: &str, cover: bool) -> Result<Url> {
    let invalid = "资源地址无效";
    let mut url = if raw.starts_with("//") {
        Url::parse(&format!("https:{raw}"))
    } else {
        Url::parse(raw)
    }
    .map_err(|_| invalid)?;
    let host = url.domain().ok_or(invalid)?;
    let allowed = if cover {
        host.ends_with(".hdslb.com") && url.path().starts_with("/bfs/")
    } else {
        matches!(
            host,
            "aisubtitle.hdslb.com"
                | "subtitle.hdslb.com"
                | "i0.hdslb.com"
                | "i1.hdslb.com"
                | "i2.hdslb.com"
                | "subtitle.bilibili.com"
                | "aisubtitle.bilibili.com"
        )
    };
    if !allowed
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || !matches!(url.scheme(), "http" | "https")
    {
        return Err(invalid);
    }
    url.set_scheme("https").map_err(|_| invalid)?;
    url.set_fragment(None);
    if cover {
        url.set_query(None);
        if let Some((path, _)) = url.path().split_once('@') {
            let original = path.to_owned();
            url.set_path(&original);
        }
    }
    Ok(url)
}

struct Download<'a> {
    client: Client,
    cancel: &'a AtomicBool,
}

fn bounded(mut source: impl Read, limit: usize, cancel: &AtomicBool) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    let mut buf = [0; 16384];
    loop {
        check(cancel)?;
        let n = source.read(&mut buf).map_err(|_| "文件读取或解压失败")?;
        if n == 0 {
            return Ok(data);
        }
        if data.len() + n > limit {
            return Err(TOO_LARGE);
        }
        data.extend_from_slice(&buf[..n]);
    }
}

impl Download<'_> {
    fn get(&self, url: Url, limit: usize) -> Result<Vec<u8>> {
        check(self.cancel)?;
        let response = self
            .client
            .get(url)
            .header(REFERER, "https://www.bilibili.com/")
            .send()
            .map_err(|_| "网络连接失败")?;
        if response.status() != 200 {
            return Err("服务器未返回文件");
        }
        if response.content_length().is_some_and(|n| n > limit as u64) {
            return Err(TOO_LARGE);
        }
        let encoding = response
            .headers()
            .get(CONTENT_ENCODING)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let bytes = bounded(response, limit, self.cancel)?;
        match encoding.as_str() {
            "" | "identity" => Ok(bytes),
            "gzip" => bounded(GzDecoder::new(&bytes[..]), limit, self.cancel),
            // Bilibili's comment endpoint uses raw DEFLATE under the deflate header.
            "deflate"
                if bytes.first() == Some(&0x78)
                    && bytes
                        .get(1)
                        .is_some_and(|&b| u16::from_be_bytes([0x78, b]).is_multiple_of(31)) =>
            {
                bounded(ZlibDecoder::new(&bytes[..]), limit, self.cancel)
            }
            "deflate" => bounded(DeflateDecoder::new(&bytes[..]), limit, self.cancel),
            _ => Err("不支持的压缩格式"),
        }
    }

    fn cover(&self, raw: &str) -> Result<Sidecar> {
        let mut candidates = crate::network::cover_sources(cdn_url(raw, true)?)
            .into_iter()
            .peekable();
        let bytes = loop {
            let next = candidates.next().ok_or("没有可用封面地址")?;
            match self.get(next, 16 * MIB) {
                Err("网络连接失败") if candidates.peek().is_some() => continue,
                result => break result?,
            }
        };
        let ext = if bytes.starts_with(&[0xff, 0xd8, 0xff]) && bytes.ends_with(&[0xff, 0xd9]) {
            "jpg"
        } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.ends_with(b"IEND\xaeB`\x82") {
            "png"
        } else if bytes.starts_with(b"RIFF")
            && bytes.get(8..12) == Some(b"WEBP")
            && bytes.len() >= 20
        {
            "webp"
        } else {
            return Err("封面不完整或格式不受支持");
        };
        Ok((ext.into(), bytes))
    }

    fn danmaku(&self, cid: u64) -> Result<Sidecar> {
        let url = Url::parse(&format!("https://comment.bilibili.com/{cid}.xml"))
            .map_err(|_| "弹幕地址无效")?;
        let bytes = self.get(url, 16 * MIB)?;
        let xml = std::str::from_utf8(&bytes)
            .map_err(|_| "弹幕编码无效")?
            .trim();
        let xml = xml
            .strip_prefix("<?xml ")
            .and_then(|s| s.split_once("?>"))
            .map_or(xml, |(_, body)| body.trim());
        if !xml.starts_with("<i>")
            || !xml.ends_with("</i>")
            || xml.contains("<!")
            || xml.contains("<?")
            || !xml.contains(&format!("<chatid>{cid}</chatid>"))
        {
            return Err("服务器未返回有效弹幕 XML");
        }
        Ok(("xml".into(), bytes))
    }
}

fn xml(s: &str) -> String {
    s.chars()
        .take(2048)
        .filter(|c| !c.is_control() && !matches!(c, '\u{fffe}' | '\u{ffff}'))
        .collect::<String>()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn nfo(d: &Details<'_>) -> String {
    let title = if d.part.is_empty() || d.part == d.title {
        xml(d.title)
    } else {
        format!("{} - {}", xml(d.title), xml(d.part))
    };
    let id = d.ep_id.map_or_else(
        || format!("{}?p={}", xml(d.bvid), d.page),
        |ep| format!("ep{ep}"),
    );
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<movie>\n  <title>{title}</title>\n  <originaltitle>{}</originaltitle>\n  <director>{}</director>\n  <runtime>{}</runtime>\n  <uniqueid type=\"bilibili\" default=\"true\">{id}</uniqueid>\n</movie>\n",
        xml(d.title),
        xml(d.author),
        d.duration_ms.div_ceil(60_000)
    )
}
