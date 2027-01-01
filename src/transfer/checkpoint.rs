use super::Task;
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{ErrorKind, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use tempfile::{NamedTempFile, TempPath};

pub(super) const CHUNK: u64 = 2 * 1024 * 1024;
const MAGIC: &[u8] = b"BiliSkiff-part-v1";
type Hash = [u8; 32];
const MISSING: Hash = [0; 32];

pub(super) struct Track {
    pub path: TempPath,
    pub stage: &'static str,
    cache: PathBuf,
    previous: Option<File>,
    resource: Hash,
    blocks: Vec<Hash>,
}

// Checkpoints are flat files. Never traverse a predictable cache directory,
// write into an existing file, or follow a symlink or Windows reparse point.
fn previous(path: &Path) -> Result<Option<File>> {
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    ensure!(meta.is_file(), "断点文件不是普通文件");
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            meta.file_attributes() & 0x400 == 0,
            "断点文件不能是重解析点"
        );
    }
    let mut file = File::open(path)?;
    file.try_lock().context("该断点已被其他下载任务占用")?;
    let mut magic = [0; MAGIC.len()];
    if file.seek(SeekFrom::End(-(MAGIC.len() as i64))).is_err()
        || file.read_exact(&mut magic).is_err()
        || magic != MAGIC
    {
        bail!("断点文件名与已有文件冲突，请更换保存路径");
    }
    Ok(Some(file))
}

impl Track {
    pub fn new(dir: &Path, destination: &Path, stage: &'static str) -> Result<Self> {
        let key = Sha256::digest(
            destination
                .file_name()
                .context("文件名无效")?
                .as_encoded_bytes(),
        );
        let cache = destination.with_file_name(format!(".biliskiff-{key:x}-{stage}.part"));
        let previous = previous(&cache).context("无法安全打开下载断点")?;
        Ok(Self {
            path: NamedTempFile::new_in(dir)
                .context("无法创建临时文件")?
                .into_temp_path(),
            stage,
            cache,
            previous,
            resource: MISSING,
            blocks: vec![],
        })
    }

    pub fn reset(&mut self, file: &mut File) -> Result<()> {
        self.blocks.clear();
        self.resource = MISSING;
        file.rewind()?;
        file.set_len(0)?;
        Ok(())
    }

    pub fn restore(
        &mut self,
        file: &mut File,
        id: Hash,
        total: u64,
        task: &Task<'_>,
    ) -> Result<()> {
        if self.resource == id && !self.blocks.is_empty() {
            return Ok(());
        }
        self.reset(file)?;
        self.resource = id;
        let count = total.div_ceil(CHUNK);
        ensure!(count <= 1_048_576, "媒体过大，无法安全分片");
        self.blocks.resize(count as usize, MISSING);
        let Some(old) = &mut self.previous else {
            return Ok(());
        };
        let footer = (count + 1) * 32 + MAGIC.len() as u64;
        let Some(data_len) = old.metadata()?.len().checked_sub(footer) else {
            return Ok(());
        };
        if data_len > total {
            return Ok(());
        }
        old.seek(SeekFrom::Start(data_len))?;
        let mut stored_id = [0; 32];
        old.read_exact(&mut stored_id)?;
        if stored_id != id {
            return Ok(());
        }
        let mut valid = vec![MISSING; count as usize];
        let mut hashes = vec![0; count as usize * 32];
        old.read_exact(&mut hashes)?;
        let mut buf = vec![0; CHUNK as usize];
        for (i, hash) in hashes.chunks_exact(32).enumerate() {
            task.check()?;
            let start = i as u64 * CHUNK;
            let end = (start + CHUNK).min(total);
            if hash == MISSING || end > data_len {
                continue;
            }
            let bytes = &mut buf[..(end - start) as usize];
            old.seek(SeekFrom::Start(start))?;
            old.read_exact(bytes)?;
            if Sha256::digest(&*bytes)[..] == *hash {
                file.seek(SeekFrom::Start(start))?;
                file.write_all(bytes)?;
                valid[i].copy_from_slice(hash);
            }
        }
        self.blocks = valid;
        Ok(())
    }

    pub fn missing(&self) -> Vec<usize> {
        self.blocks
            .iter()
            .enumerate()
            .filter_map(|(i, hash)| (*hash == MISSING).then_some(i))
            .collect()
    }

    pub fn write(&mut self, file: &mut File, index: usize, bytes: &[u8]) -> Result<()> {
        file.seek(SeekFrom::Start(index as u64 * CHUNK))?;
        file.write_all(bytes)?;
        self.blocks[index] = Sha256::digest(bytes).into();
        Ok(())
    }

    fn remove_previous(&mut self) -> Result<()> {
        if let Some(old) = self.previous.take() {
            drop(old);
            fs::remove_file(&self.cache)?;
        }
        Ok(())
    }

    // Layout: media bytes, resource fingerprint, one SHA-256 per block, magic.
    // Only fully received blocks get a digest. No URLs or raw validators are saved.
    pub fn finish(mut self, keep: bool) -> Result<()> {
        if !keep {
            return self.remove_previous();
        }
        if self.blocks.iter().all(|h| *h == MISSING) {
            return Ok(());
        }
        let mut file = File::options().append(true).open(&self.path)?;
        file.write_all(&self.resource)?;
        file.write_all(self.blocks.as_flattened())?;
        file.write_all(MAGIC)?;
        file.sync_all()?;
        drop(file);
        self.remove_previous()?;
        self.path.persist_noclobber(&self.cache)?;
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn never_follows_a_checkpoint_symlink() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let dest = dir.path().join("安全.mp4");
        let cache = Track::new(dir.path(), &dest, "video")?.cache;
        let ordinary = dir.path().join("ordinary");
        fs::write(&ordinary, MAGIC)?;
        symlink(&ordinary, &cache)?;
        assert!(Track::new(dir.path(), &dest, "video").is_err());
        assert!(cache.is_symlink());
        assert_eq!(fs::read(ordinary)?, MAGIC);
        Ok(())
    }
}
