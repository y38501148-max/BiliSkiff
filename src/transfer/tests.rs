use super::*;
use std::{
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    process::Command,
    thread,
    time::{Duration, Instant},
};
use url::Url;

fn server(reply: impl FnOnce(TcpStream) + Send + 'static) -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/media?token=test-secret",
        listener.local_addr().unwrap()
    );
    thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let headers: Vec<_> = BufReader::new(&stream)
            .lines()
            .map(Result::unwrap)
            .take_while(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase())
            .collect();
        assert!(
            headers
                .iter()
                .any(|s| s == "referer: https://www.bilibili.com/")
        );
        assert!(!headers.iter().any(|s| s.starts_with("cookie:")));
        reply(stream);
    });
    Url::parse(&url).unwrap()
}

fn serve(data: Vec<u8>) -> Url {
    server(move |mut stream| {
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
            data.len()
        )
        .unwrap();
        stream.write_all(&data).unwrap();
    })
}

#[test]
fn backup_replaces_partial_bytes() -> Result<()> {
    let broken = server(|mut s| {
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 200\r\n\r\npartial")
            .unwrap();
    });
    let backup = serve(b"ok".to_vec());
    let dir = tempfile::tempdir()?;
    let mut track = Track::new(dir.path(), &dir.path().join("video.mp4"), "video")?;
    let mut events = vec![];
    let mut task = Task {
        cancel: &AtomicBool::new(false),
        report: &mut |p| events.push(p),
    };
    Network::local(Options::default()).download(
        &mut task,
        &[broken.into(), backup.into()],
        &mut track,
    )?;
    assert_eq!(fs::read(&track.path)?, b"ok");
    let last = events.last().unwrap();
    assert_eq!((last.stage, last.done, last.total), ("video", 2, Some(2)));
    Ok(())
}

#[test]
fn cancellation_interrupts_a_stalled_request() -> Result<()> {
    let url = server(|_| thread::sleep(Duration::from_secs(2)));
    let cancel = AtomicBool::new(false);
    let dir = tempfile::tempdir()?;
    let mut track = Track::new(dir.path(), &dir.path().join("video.mp4"), "video")?;
    let mut task = Task {
        cancel: &cancel,
        report: &mut |_| {},
    };
    let network = Network::local(Options::default());
    let start = Instant::now();
    let error = thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(Duration::from_millis(100));
            cancel.store(true, Ordering::Relaxed);
        });
        network
            .download(&mut task, &[url.into()], &mut track)
            .unwrap_err()
    });
    assert_eq!(error.to_string(), "已取消");
    assert!(start.elapsed() < Duration::from_secs(1));
    Ok(())
}

#[test]
fn untrusted_urls_are_never_printed_or_requested() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let media = Media {
        video: vec!["https://example.org/secret?token=private".to_string()],
        audio: vec![],
        duration_ms: 0,
    };
    let error = save(
        &media,
        &dir.path().join("video.mp4"),
        &Options::default(),
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap_err();
    assert!(!format!("{error:#}").contains("private"));
    assert_eq!(dir.path().read_dir()?.count(), 0);
    Ok(())
}

#[test]
fn ipv6_only_failure_does_not_retry_on_ipv4() -> Result<()> {
    let v4 = TcpListener::bind("127.0.0.1:0")?;
    v4.set_nonblocking(true)?;
    let url = Url::parse(&format!(
        "http://localhost:{}/?token=private",
        v4.local_addr()?.port()
    ))?;
    let network = Network::local(Options {
        ipv6_only: true,
        ..Options::default()
    });
    let dir = tempfile::tempdir()?;
    let mut track = Track::new(dir.path(), &dir.path().join("video.mp4"), "video")?;
    let mut task = Task {
        cancel: &AtomicBool::new(false),
        report: &mut |_| {},
    };
    let error = network
        .download(&mut task, &[url.into()], &mut track)
        .unwrap_err();
    assert!(error.to_string().contains("IPv6"));
    assert!(!format!("{error:#}").contains("private"));
    assert_eq!(v4.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    Ok(())
}

fn local_save(
    video: &Path,
    audio: Option<&Path>,
    duration_ms: u64,
    target: &Path,
    cancel: &AtomicBool,
    mut report: impl FnMut(Progress),
) -> Result<()> {
    let media = Media {
        video: vec![serve(fs::read(video)?).into()],
        audio: audio
            .map(|p| fs::read(p).map(|data| vec![serve(data).into()]))
            .transpose()?
            .unwrap_or_default(),
        duration_ms,
    };
    let mut task = Task {
        cancel,
        report: &mut report,
    };
    save_from(
        &media,
        target,
        &mut task,
        &Network::local(Options::default()),
    )
}

#[test]
#[ignore = "需要带编码器的 FFmpeg"]
fn end_to_end() -> Result<()> {
    check_tools()?;
    let sources = tempfile::tempdir()?;
    let video = sources.path().join("video.m4s");
    let audio = sources.path().join("audio.m4s");
    let status = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=duration=2:size=128x96:rate=24",
        ])
        .args(["-f", "lavfi", "-i", "sine=duration=2"])
        .args([
            "-map",
            "0:v",
            "-c:v",
            "libx264",
            "-movflags",
            "+frag_keyframe+empty_moov",
            "-f",
            "mp4",
        ])
        .arg(&video)
        .args([
            "-map",
            "1:a",
            "-c:a",
            "aac",
            "-movflags",
            "+frag_keyframe+empty_moov",
            "-f",
            "mp4",
        ])
        .arg(&audio)
        .status()?;
    assert!(status.success());
    let dir = tempfile::tempdir()?;
    let destination = dir.path().join("测试 video.mp4");
    let cancel = AtomicBool::new(false);
    let mut events = vec![];
    local_save(&video, Some(&audio), 2000, &destination, &cancel, |p| {
        events.push(p)
    })?;
    for stage in ["video", "audio", "merge", "verify"] {
        assert!(
            events
                .iter()
                .any(|p| p.stage == stage && p.done > 0 && p.total == Some(p.done))
        );
    }
    let other = dir.path().join("remux.mp4");
    local_save(&destination, None, 2000, &other, &cancel, |_| {})?;
    assert_eq!(dir.path().read_dir()?.count(), 2);
    let flv = sources.path().join("sample.flv");
    let status = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(&destination)
        .args(["-c", "copy", "-f", "flv"])
        .arg(&flv)
        .status()?;
    assert!(status.success());
    local_save(
        &flv,
        None,
        2000,
        &sources.path().join("from-flv.mp4"),
        &cancel,
        |_| {},
    )?;
    for (mode, source, name) in [
        (Mode::Audio, &audio, "声音.m4a"),
        (Mode::Silent, &video, "画面.mp4"),
        (Mode::Audio, &flv, "合流.m4a"),
    ] {
        let path = sources.path().join(name);
        let url = serve(fs::read(source)?).to_string();
        let mut media = Media {
            video: vec![url],
            audio: vec![],
            duration_ms: 2000,
        };
        if source == &audio {
            media.audio = std::mem::take(&mut media.video);
        }
        let mut task = Task {
            cancel: &cancel,
            report: &mut |_| {},
        };
        save_from(
            &media,
            &path,
            &mut task,
            &Network::local(Options {
                mode,
                ..Options::default()
            }),
        )?;
        verify_existing(&path, mode, 2000, &cancel, |_| {})?;
        assert!(verify_existing(&path, Mode::Video, 2000, &cancel, |_| {}).is_err());
    }
    let original = fs::read(&other)?;
    assert!(local_save(&video, None, 2000, &other, &cancel, |_| {}).is_err());
    assert_eq!(fs::read(&other)?, original);

    let failed = dir.path().join("failed.mp4");
    assert!(local_save(&video, None, 2000, &failed, &cancel, |_| {}).is_err());
    assert!(local_save(&destination, None, 5000, &failed, &cancel, |_| {}).is_err());
    let error = local_save(&destination, None, 2000, &failed, &cancel, |p| {
        if p.stage == "verify" && p.done > 0 {
            cancel.store(true, Ordering::Relaxed);
        }
    })
    .unwrap_err();
    assert_eq!(error.to_string(), "已取消");
    assert_eq!(dir.path().read_dir()?.count(), 2);

    cancel.store(false, Ordering::Relaxed);
    let conflict = local_save(&destination, None, 2000, &failed, &cancel, |p| {
        if p.stage == "verify" && p.done == 0 {
            fs::write(&failed, b"concurrent writer").unwrap();
        }
    });
    assert!(conflict.is_err());
    assert_eq!(fs::read(&failed)?, b"concurrent writer");
    assert_eq!(dir.path().read_dir()?.count(), 3);

    // Damage compressed packets while keeping the MP4 metadata intact.
    let mut damaged = original;
    let start = damaged.windows(4).position(|w| w == b"mdat").unwrap() + 4;
    damaged[start..start + 1024].fill(0);
    fs::write(&other, damaged)?;
    let mut task = Task {
        cancel: &cancel,
        report: &mut |_| {},
    };
    assert!(
        tools::verify(&mut task, &other, 2000, Mode::Video)
            .unwrap_err()
            .to_string()
            .contains("解码")
    );
    Ok(())
}

mod ranges {
    use super::*;
    use crate::transfer::checkpoint::CHUNK;
    use std::sync::{Arc, Mutex, atomic::AtomicUsize};

    #[derive(Default)]
    struct Stats {
        requests: Mutex<Vec<usize>>,
        active: AtomicUsize,
        peak: AtomicUsize,
    }

    struct Mock {
        url: String,
        stats: Arc<Stats>,
        stop: Arc<AtomicBool>,
    }

    impl Drop for Mock {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            let url = Url::parse(&self.url).unwrap();
            let _ = TcpStream::connect(("127.0.0.1", url.port().unwrap()));
        }
    }

    fn mock(data: Vec<u8>, tag: &'static str, bad: bool) -> Mock {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mock = Mock {
            url: format!(
                "http://{}/track?token=private",
                listener.local_addr().unwrap()
            ),
            stats: Arc::default(),
            stop: Arc::default(),
        };
        let stop = mock.stop.clone();
        let stats = mock.stats.clone();
        let data = Arc::new(data);
        thread::spawn(move || {
            for conn in listener.incoming() {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let (stats, data) = (stats.clone(), data.clone());
                thread::spawn(move || {
                    let mut stream = conn.unwrap();
                    let headers: Vec<_> = BufReader::new(&stream)
                        .lines()
                        .map(Result::unwrap)
                        .take_while(|s| !s.is_empty())
                        .map(|s| s.to_ascii_lowercase())
                        .collect();
                    let (start, end) = headers
                        .iter()
                        .find_map(|s| s.strip_prefix("range: bytes="))
                        .unwrap()
                        .split_once('-')
                        .unwrap();
                    let start: usize = start.parse().unwrap();
                    let end: usize = end.parse().unwrap();
                    let n = end + 1 - start;
                    if n != 4096 {
                        stats.requests.lock().unwrap().push(start);
                        let active = stats.active.fetch_add(1, Ordering::Relaxed) + 1;
                        stats.peak.fetch_max(active, Ordering::Relaxed);
                        thread::sleep(Duration::from_millis(60));
                        stats.active.fetch_sub(1, Ordering::Relaxed);
                    }
                    let advertised = if bad { start + 1 } else { start };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {advertised}-{end}/{}\r\nContent-Length: {n}\r\n{tag}Connection: close\r\n\r\n",
                        data.len()
                    );
                    let _ = stream.write_all(&data[start..=end]);
                });
            }
        });
        mock
    }

    #[test]
    fn parallel_ranges_share_one_rate_limit() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut track = Track::new(dir.path(), &dir.path().join("movie.mp4"), "video")?;
        let payload: Vec<u8> = (0..CHUNK * 3 + 123).map(|i| (i % 251) as u8).collect();
        let good = mock(payload.clone(), "ETag: \"stable\"\r\n", false);
        let network = Network::local(Options {
            threads: 3,
            limit_kib: 8192,
            ..Options::default()
        });
        let mut task = Task {
            cancel: &AtomicBool::new(false),
            report: &mut |_| {},
        };
        let started = Instant::now();
        network.download(&mut task, std::slice::from_ref(&good.url), &mut track)?;
        assert!(started.elapsed() >= Duration::from_millis(740));
        assert!((2..=3).contains(&good.stats.peak.load(Ordering::Relaxed)));
        assert_eq!(fs::read(&track.path)?, payload);
        Ok(())
    }

    #[test]
    fn rejects_wrong_range_and_uses_backup() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut track = Track::new(dir.path(), &dir.path().join("movie.mp4"), "video")?;
        let bad = mock(vec![1; 5000], "", true);
        let good = serve(b"backup".to_vec());
        let mut task = Task {
            cancel: &AtomicBool::new(false),
            report: &mut |_| {},
        };
        Network::local(Options::default()).download(
            &mut task,
            &[bad.url.clone(), good.into()],
            &mut track,
        )?;
        assert_eq!(fs::read(&track.path)?, b"backup");
        Ok(())
    }

    #[test]
    fn resume_reuses_only_valid_blocks_of_the_same_resource() -> Result<()> {
        let payload = vec![123; (CHUNK * 3) as usize];
        for scenario in ["unchanged", "corrupt", "changed", "new-tag"] {
            let dir = tempfile::tempdir()?;
            let dest = dir.path().join("断点 test.mp4");
            let tag = if scenario == "new-tag" {
                "ETag: \"v1\"\r\n"
            } else {
                ""
            };
            let first = mock(payload.clone(), tag, false);
            let network = Network::local(Options {
                threads: 1,
                ..Options::default()
            });
            let cancel = AtomicBool::new(false);
            let mut task = Task {
                cancel: &cancel,
                report: &mut |p| {
                    if p.done >= CHUNK * 2 {
                        cancel.store(true, Ordering::Relaxed);
                    }
                },
            };
            let media = Media {
                video: vec![first.url.clone()],
                audio: vec![],
                duration_ms: 0,
            };
            let error = save_from(&media, &dest, &mut task, &network).unwrap_err();
            assert_eq!(error.to_string(), "已取消");
            assert!(!dest.exists());
            let path = dir.path().read_dir()?.next().unwrap()?.path();
            let mut bytes = fs::read(&path)?;
            assert!(!bytes.windows(7).any(|w| w == b"private"));
            if scenario == "corrupt" {
                bytes[1] ^= 1;
                fs::write(&path, bytes)?;
            }
            let mut updated = payload.clone();
            if scenario == "changed" {
                *updated.last_mut().unwrap() ^= 1;
            }
            let tag = if scenario == "new-tag" {
                "ETag: \"v2\"\r\n"
            } else {
                ""
            };
            let second = mock(updated.clone(), tag, false);
            let mut track = Track::new(dir.path(), &dest, "video")?;
            let mut task = Task {
                cancel: &AtomicBool::new(false),
                report: &mut |_| {},
            };
            network.download(
                &mut task,
                &[second.url.replace("private", "new-token")],
                &mut track,
            )?;
            assert_eq!(fs::read(&track.path)?, updated);
            let count = second.stats.requests.lock().unwrap().len();
            match scenario {
                "unchanged" => assert_eq!(count, 1),
                "corrupt" => assert_eq!(count, 2),
                _ => assert_eq!(count, 3),
            }
            track.finish(false)?;
            assert_eq!(dir.path().read_dir()?.count(), 0);
        }
        Ok(())
    }
}
