use super::{Mode, Task};
use anyhow::{Context, Result, anyhow, ensure};
use serde_json::Value;
use std::{
    env,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{RecvTimeoutError, channel},
    thread,
    time::{Duration, Instant},
};

fn locate(name: &str) -> Result<PathBuf> {
    let file = format!("{name}{}", env::consts::EXE_SUFFIX);
    let exe = env::current_exe().context("无法确定程序安装位置")?;
    let path = env::var_os("PATH").unwrap_or_default();
    let dirs = exe
        .parent()
        .into_iter()
        .map(Path::to_owned)
        .chain(env::split_paths(&path).filter(|p| p.is_absolute()));
    #[cfg(target_os = "macos")]
    let dirs =
        dirs.chain(["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"].map(PathBuf::from));
    dirs.map(|dir| dir.join(&file))
        .find(|file| file.is_file())
        .with_context(|| format!("未找到 {name}，请将 FFmpeg 和 FFprobe 放在程序同一目录"))
}

fn command(name: &str) -> Result<Command> {
    let mut cmd = Command::new(locate(name)?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.env_remove("FFREPORT")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .args(["-hide_banner", "-loglevel", "error"]);
    Ok(cmd)
}

// Reap the process even when reporting progress fails or the caller cancels.
struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

pub fn check_tools() -> Result<()> {
    for name in ["ffmpeg", "ffprobe"] {
        let mut child = Process(
            command(name)?
                .arg("-version")
                .stdout(Stdio::null())
                .spawn()
                .with_context(|| format!("无法启动 {name}"))?,
        );
        let start = Instant::now();
        let status = loop {
            if let Some(status) = child.0.try_wait().context("检查媒体工具失败")? {
                break status;
            }
            ensure!(start.elapsed() < Duration::from_secs(8), "{name} 启动超时");
            thread::sleep(Duration::from_millis(20));
        };
        ensure!(status.success(), "{name} 运行失败，请重新安装 FFmpeg");
    }
    Ok(())
}

// Force a known demuxer. Playlists, network protocols and external track
// references must stay disabled even if the CDN returns a disguised file.
fn input(cmd: &mut Command, path: &Path) {
    cmd.args(["-protocol_whitelist", "file", "-f", "mov"])
        .args(["-enable_drefs", "0", "-use_absolute_path", "0"])
        .args(["-err_detect", "explode", "-i"])
        .arg(path);
}

fn run(
    cmd: &mut Command,
    task: &mut Task<'_>,
    mut line: impl FnMut(&mut Task<'_>, &str) -> Result<()>,
    failure: &str,
) -> Result<()> {
    task.check()?;
    let mut child = Process(
        cmd.stdout(Stdio::piped())
            .spawn()
            .context("无法启动媒体工具")?,
    );
    let output = child.0.stdout.take().context("未能获取媒体工具输出")?;
    let (tx, rx) = channel();
    thread::Builder::new()
        .spawn(move || {
            for line in BufReader::new(output).lines() {
                if tx.send(line).is_err() {
                    break;
                }
            }
        })
        .context("无法读取媒体工具输出")?;
    loop {
        task.check()?;
        match rx.recv_timeout(Duration::from_millis(80)) {
            Ok(text) => line(task, &text.context("读取媒体工具输出失败")?)?,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let status = loop {
        task.check()?;
        if let Some(status) = child.0.try_wait().context("无法等待媒体工具结束")? {
            break status;
        }
        task.pause(Duration::from_millis(20))?;
    };
    ensure!(status.success(), "{failure}");
    Ok(())
}

fn ffmpeg(
    task: &mut Task<'_>,
    cmd: &mut Command,
    stage: &'static str,
    duration_ms: u64,
    failure: &str,
) -> Result<()> {
    let total = (duration_ms > 0).then_some(duration_ms);
    task.progress(stage, 0, total)?;
    run(
        cmd,
        task,
        |task, text| {
            if let Some(us) = text
                .strip_prefix("out_time_us=")
                .and_then(|v| v.parse::<u64>().ok())
            {
                let ms = us / 1000;
                task.progress(stage, ms.min(total.unwrap_or(ms)), total)?;
            }
            Ok(())
        },
        failure,
    )?;
    if total.is_some() {
        task.progress(stage, duration_ms, total)?;
    }
    Ok(())
}

fn processor() -> Result<Command> {
    let mut cmd = command("ffmpeg")?;
    cmd.args(["-nostdin", "-xerror", "-progress", "pipe:1", "-nostats"]);
    Ok(cmd)
}

pub(super) fn merge(
    task: &mut Task<'_>,
    video: &Path,
    audio: Option<&Path>,
    output: &Path,
    duration_ms: u64,
    mode: Mode,
) -> Result<()> {
    let mut cmd = processor()?;
    let mut magic = [0; 4];
    std::fs::File::open(video)
        .and_then(|mut file| file.read_exact(&mut magic))
        .context("视频文件不完整")?;
    if audio.is_none() && magic == *b"FLV\x01" {
        cmd.args(["-protocol_whitelist", "file", "-f", "flv"])
            .args(["-err_detect", "explode", "-i"])
            .arg(video);
    } else {
        input(&mut cmd, video);
    }
    if let Some(path) = audio {
        input(&mut cmd, path);
    }
    let sound = if audio.is_some() { "1:a:0" } else { "0:a:0" };
    map(&mut cmd, mode, sound);
    cmd.args(["-map_metadata", "-1", "-map_chapters", "-1"])
        .args(["-c", "copy", "-movflags", "+faststart", "-f", "mp4", "-n"])
        .arg(output);
    ffmpeg(
        task,
        &mut cmd,
        "merge",
        duration_ms,
        "音视频合并失败，请检查媒体是否完整及剩余空间",
    )
}

fn map(cmd: &mut Command, mode: Mode, audio: &str) {
    for &kind in mode.streams() {
        cmd.args(["-map", if kind == "video" { "0:V:0" } else { audio }]);
    }
}

fn duration(value: &Value) -> Result<u64> {
    let seconds = value["duration"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s > 0.0)
        .context("无法读取有效的媒体时长")?;
    Ok((seconds * 1000.0).round() as u64)
}

fn validate(probe: &Value, expected_ms: u64, mode: Mode) -> Result<u64> {
    let length = duration(&probe["format"])?;
    let expected = if expected_ms == 0 {
        length
    } else {
        expected_ms
    };
    let tolerance = (expected / 10).clamp(200, 1500);
    ensure!(
        length.abs_diff(expected) <= tolerance,
        "文件时长与原视频不符"
    );
    let streams = probe["streams"].as_array().context("无法读取音视频轨道")?;
    ensure!(
        streams.len() == mode.streams().len(),
        "输出轨道数量不符合所选模式"
    );
    for &kind in mode.streams() {
        let label = if kind == "video" { "视频" } else { "音频" };
        let stream = streams
            .iter()
            .find(|track| track["codec_type"] == kind)
            .ok_or_else(|| anyhow!("文件缺少{label}轨道"))?;
        ensure!(
            duration(stream)?.abs_diff(expected) <= tolerance,
            "{label}轨道时长与原视频不符"
        );
    }
    Ok(length)
}

pub(super) fn verify(task: &mut Task<'_>, file: &Path, expected_ms: u64, mode: Mode) -> Result<()> {
    let mut probe = command("ffprobe")?;
    input(&mut probe, file);
    probe.args([
        "-show_entries",
        "stream=codec_type,duration:format=duration",
        "-of",
        "json",
    ]);
    let mut json = String::new();
    run(
        &mut probe,
        task,
        |_, text| {
            json.push_str(text);
            Ok(())
        },
        "无法读取合并后的视频信息",
    )?;
    let data = serde_json::from_str(&json).context("无法解析媒体信息")?;
    let length = validate(&data, expected_ms, mode)?;

    let mut cmd = processor()?;
    input(&mut cmd, file);
    map(&mut cmd, mode, "0:a:0");
    cmd.args(["-abort_on", "empty_output_stream", "-f", "null", "-"]);
    ffmpeg(
        task,
        &mut cmd,
        "verify",
        length,
        "全片解码校验失败，媒体损坏或解码器不可用",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(unix)]
    #[test]
    fn cancellation_reaps_live_process() -> Result<()> {
        use std::sync::atomic::{AtomicBool, Ordering};
        let cancel = AtomicBool::new(false);
        let mut task = Task {
            cancel: &cancel,
            report: &mut |_| {},
        };
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "echo $$; exec sleep 30"]);
        let mut pid = String::new();
        let started = Instant::now();
        let error = run(
            &mut cmd,
            &mut task,
            |_, line| {
                pid = line.into();
                cancel.store(true, Ordering::Relaxed);
                Ok(())
            },
            "子进程异常结束",
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "已取消");
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(
            !Command::new("ps")
                .args(["-p", &pid])
                .output()?
                .status
                .success()
        );
        Ok(())
    }

    #[test]
    fn checks_each_track_and_the_container() {
        let mut probe = json!({
            "format": {"duration":"120.016"},
            "streams": [
                {"codec_type":"audio", "duration":"120.016"},
                {"codec_type":"video", "duration":"120.000"}
            ]
        });
        assert_eq!(validate(&probe, 120000, Mode::Video).unwrap(), 120016);
        assert!(validate(&probe, 180000, Mode::Video).is_err());
        probe["streams"][0]["duration"] = json!("30.000");
        assert!(validate(&probe, 120000, Mode::Video).is_err());
        probe["streams"][0]["duration"] = json!("NaN");
        assert!(validate(&probe, 0, Mode::Video).is_err());
        probe["streams"][0] = Value::Null;
        assert!(validate(&probe, 0, Mode::Video).is_err());
    }
}
