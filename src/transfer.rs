use anyhow::{Context, Result, bail, ensure};
use checkpoint::Track;
use network::Network;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::ErrorKind,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};
use tempfile::TempPath;

mod checkpoint;
mod network;
mod tools;
pub use tools::check_tools;

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Video,
    Audio,
    Silent,
}

impl Mode {
    fn streams(self) -> &'static [&'static str] {
        match self {
            Self::Video => &["video", "audio"],
            Self::Audio => &["audio"],
            Self::Silent => &["video"],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    pub ipv6_only: bool,
    pub threads: u8,
    pub limit_kib: u32,
    pub mode: Mode,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            ipv6_only: false,
            threads: 4,
            limit_kib: 0,
            mode: Mode::Video,
        }
    }
}

pub struct Media {
    pub video: Vec<String>,
    pub audio: Vec<String>,
    pub duration_ms: u64,
}

pub struct Progress {
    pub stage: &'static str,
    // Downloads count bytes. FFmpeg counts milliseconds of media processed.
    pub done: u64,
    pub total: Option<u64>,
}

struct Task<'a> {
    cancel: &'a AtomicBool,
    report: &'a mut dyn FnMut(Progress),
}

impl Task<'_> {
    fn check(&self) -> Result<()> {
        ensure!(!self.cancel.load(Ordering::Relaxed), "已取消");
        Ok(())
    }

    fn pause(&self, delay: std::time::Duration) -> Result<()> {
        let deadline = std::time::Instant::now() + delay;
        while let Some(time) = deadline.checked_duration_since(std::time::Instant::now()) {
            self.check()?;
            std::thread::sleep(time.min(std::time::Duration::from_millis(50)));
        }
        self.check()
    }

    fn progress(&mut self, stage: &'static str, done: u64, total: Option<u64>) -> Result<()> {
        (self.report)(Progress { stage, done, total });
        self.check()
    }
}

pub fn verify_existing(
    path: &Path,
    mode: Mode,
    duration_ms: u64,
    cancel: &AtomicBool,
    mut report: impl FnMut(Progress),
) -> Result<()> {
    ensure!(path.is_absolute(), "请选择绝对文件路径");
    let mut task = Task {
        cancel,
        report: &mut report,
    };
    tools::verify(&mut task, path, duration_ms, mode)
}

pub fn save(
    media: &Media,
    destination: &Path,
    options: &Options,
    cancel: &AtomicBool,
    mut report: impl FnMut(Progress),
) -> Result<()> {
    let mut task = Task {
        cancel,
        report: &mut report,
    };
    task.check()?;
    ensure!((1..=8).contains(&options.threads), "下载线程数应为 1 至 8");
    let network = Network::new(*options)?;
    save_from(media, destination, &mut task, &network)
}

fn save_from(
    media: &Media,
    destination: &Path,
    task: &mut Task<'_>,
    network: &Network,
) -> Result<()> {
    let dir = destination.parent().context("保存路径无效")?;
    ensure!(destination.is_absolute(), "请选择绝对保存路径");
    ensure!(
        !destination.try_exists().context("无法检查保存路径")?,
        "目标文件已存在，请更换文件名"
    );
    let mut workspace = tempfile::Builder::new();
    workspace.prefix(".biliskiff-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        workspace.permissions(fs::Permissions::from_mode(0o700));
    }
    let workspace = workspace
        .tempdir_in(dir)
        .context("无法在保存目录创建临时目录")?;
    let mode = network.options.mode;
    let (stage, urls) = match mode {
        Mode::Audio if !media.audio.is_empty() => ("audio", &media.audio),
        Mode::Audio => ("audio", &media.video),
        _ => ("video", &media.video),
    };
    let mut first = Track::new(workspace.path(), destination, stage)?;
    let mut audio = if mode == Mode::Video && !media.audio.is_empty() {
        Some(Track::new(workspace.path(), destination, "audio")?)
    } else {
        None
    };
    let result =
        TempPath::try_from_path(workspace.path().join("result.mp4")).context("临时路径无效")?;
    let mut downloaded = false;
    let transfer = (|| {
        network.download(task, urls, &mut first)?;
        if let Some(second) = &mut audio {
            network.download(task, &media.audio, second)?;
        }
        downloaded = true;
        tools::merge(
            task,
            &first.path,
            audio.as_ref().map(|a| &*a.path),
            &result,
            media.duration_ms,
            mode,
        )?;
        tools::verify(task, &result, media.duration_ms, mode)?;
        publish(task, result, destination)
    })();
    // A failed decode must not leave the same bad media ready to reuse.
    let keep = transfer.is_err() && (!downloaded || task.cancel.load(Ordering::Relaxed));
    for track in [Some(first), audio].into_iter().flatten() {
        track.finish(keep).context(if transfer.is_ok() {
            "文件已保存，但旧断点清理失败"
        } else {
            "无法保存或清理下载断点"
        })?;
    }
    transfer
}

fn publish(task: &Task<'_>, result: TempPath, destination: &Path) -> Result<()> {
    fs::File::options()
        .write(true)
        .open(&result)
        .context("无法打开合并后的视频")?
        .sync_all()
        .context("无法将视频写入磁盘")?;
    task.check()?;
    // The preliminary existence check only saves work. Publish without replacement
    // on the same filesystem, even if another process created the name meanwhile.
    if let Err(error) = result.persist_noclobber(destination) {
        if error.error.kind() == ErrorKind::AlreadyExists {
            bail!("目标文件已存在，请更换文件名");
        }
        return Err(error.error).context("无法保存视频，请检查目录权限和剩余空间");
    }
    Ok(())
}

#[cfg(test)]
mod tests;
