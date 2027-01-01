//! Local storage for one account. Secrets never go to the settings file or command line.
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

pub(super) struct Store {
    session: PathBuf,
    #[cfg(target_os = "macos")]
    key: PathBuf,
}

fn read(path: &Path) -> Result<Option<Zeroizing<Vec<u8>>>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => anyhow::bail!("无法读取登录文件"),
    };
    ensure!(
        metadata.is_file() && metadata.len() <= 16384,
        "登录文件无效，请重新登录"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            metadata.permissions().mode() & 0o077 == 0,
            "登录文件权限过宽，请退出登录后重新授权"
        );
    }
    let mut bytes = Zeroizing::new(Vec::new());
    fs::File::open(path)
        .context("无法打开登录文件")?
        .take(16385)
        .read_to_end(&mut bytes)
        .context("无法读取登录文件")?;
    ensure!(bytes.len() <= 16384, "登录文件过大");
    Ok(Some(bytes))
}

fn stage(path: &Path, data: &[u8]) -> Result<tempfile::NamedTempFile> {
    let dir = path.parent().context("登录目录无效")?;
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir).context("无法创建登录目录")?;
    ensure!(fs::symlink_metadata(dir)?.is_dir(), "登录目录无效");
    let mut tmp = tempfile::NamedTempFile::new_in(dir).context("无法保存登录信息")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    tmp.write_all(data).context("无法写入登录文件")?;
    tmp.as_file().sync_all().context("无法保存登录信息")?;
    Ok(tmp)
}

impl Store {
    pub(super) fn local() -> Result<Self> {
        let custom = std::env::var_os("BILISKIFF_CONFIG_DIR").map(PathBuf::from);
        let dir = custom
            .clone()
            .or_else(|| dirs::data_local_dir().map(|p| p.join("BiliSkiff")))
            .context("无法定位应用目录")?;
        Ok(Self {
            session: dir.join("auth/session.bin"),
            #[cfg(target_os = "macos")]
            key: custom
                .or_else(|| dirs::home_dir().map(|p| p.join(".local/share/biliskiff")))
                .context("无法定位密钥目录")?
                .join("keys/login.key"),
        })
    }
    pub(super) fn clear(&self) -> Result<()> {
        let remove = |p: &Path| -> Result<()> {
            match fs::remove_file(p) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
                Err(_) => anyhow::bail!("无法清除保存的登录，请检查文件权限"),
            }
        };
        remove(&self.session)?;
        #[cfg(target_os = "macos")]
        remove(&self.key)?;
        Ok(())
    }
    pub(super) fn save(&self, data: &[u8]) -> Result<()> {
        ensure!((8..=2048).contains(&data.len()), "登录信息长度无效");
        let sealed = self.protect(data, true)?;
        stage(&self.session, &sealed)?
            .persist(&self.session)
            .map_err(|_| anyhow::anyhow!("无法更新登录文件"))?;
        Ok(())
    }
    pub(super) fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>> {
        let Some(bytes) = read(&self.session)? else {
            return Ok(None);
        };
        ensure!(!bytes.is_empty(), "登录文件为空，请重新登录");
        let result = self.protect(&bytes, false)?;
        ensure!(
            (8..=2048).contains(&result.len()),
            "登录文件无效，请重新登录"
        );
        Ok(Some(result))
    }

    #[cfg(target_os = "macos")]
    fn protect(&self, data: &[u8], saving: bool) -> Result<Zeroizing<Vec<u8>>> {
        use ring::{
            aead::{self, Aad, LessSafeKey, Nonce, UnboundKey},
            rand::{SecureRandom, SystemRandom},
        };
        const CONTEXT: &[u8] = b"BiliSkiff session v1";
        let rng = SystemRandom::new();
        let random = |buf: &mut [u8]| rng.fill(buf).map_err(|_| anyhow::anyhow!("无法生成随机数"));
        if saving && !self.key.try_exists()? {
            let mut k = Zeroizing::new([0u8; 32]);
            random(k.as_mut())?;
            match stage(&self.key, k.as_ref())?.persist_noclobber(&self.key) {
                Ok(_) => {}
                Err(e) if e.error.kind() == ErrorKind::AlreadyExists => {}
                Err(_) => anyhow::bail!("无法保存密钥"),
            }
        }
        let bytes = read(&self.key)?.context("未找到登录密钥，请重新登录")?;
        let key = LessSafeKey::new(
            UnboundKey::new(&aead::AES_256_GCM, &bytes)
                .map_err(|_| anyhow::anyhow!("密钥无效，请重新登录"))?,
        );
        let mut nonce = [0u8; aead::NONCE_LEN];
        if saving {
            random(&mut nonce)?;
            let mut encrypted = Zeroizing::new(data.to_vec());
            key.seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(CONTEXT),
                &mut *encrypted,
            )
            .map_err(|_| anyhow::anyhow!("无法加密登录信息"))?;
            let mut out = Zeroizing::new(nonce.to_vec());
            out.extend_from_slice(&encrypted);
            Ok(out)
        } else {
            let (prefix, body) = data
                .split_at_checked(aead::NONCE_LEN)
                .context("登录文件不完整")?;
            nonce.copy_from_slice(prefix);
            let mut buf = Zeroizing::new(body.to_vec());
            let n = key
                .open_in_place(
                    Nonce::assume_unique_for_key(nonce),
                    Aad::from(CONTEXT),
                    &mut buf,
                )
                .map_err(|_| anyhow::anyhow!("登录文件校验失败，请重新登录"))?
                .len();
            buf.truncate(n);
            Ok(buf)
        }
    }

    #[cfg(target_os = "windows")]
    fn protect(&self, data: &[u8], saving: bool) -> Result<Zeroizing<Vec<u8>>> {
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::{
            Foundation::LocalFree,
            Security::Cryptography::{
                CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
            },
        };
        use zeroize::Zeroize;
        let input = CRYPT_INTEGER_BLOB {
            cbData: data.len().try_into()?,
            pbData: data.as_ptr().cast_mut(),
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        // DPAPI reads the input during this call, allocates the output with LocalAlloc
        // and associates it with the current user. No machine-wide key or UI.
        let ok = unsafe {
            if saving {
                CryptProtectData(
                    &input,
                    null(),
                    null(),
                    null(),
                    null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            } else {
                CryptUnprotectData(
                    &input,
                    null_mut(),
                    null(),
                    null(),
                    null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            }
        };
        ensure!(
            ok != 0 && !output.pbData.is_null(),
            "系统无法处理登录文件，请重新登录"
        );
        // On success the returned block contains exactly cbData bytes and belongs to us.
        unsafe {
            let buf = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
            let result = Zeroizing::new(buf.to_vec());
            buf.zeroize();
            LocalFree(output.pbData.cast());
            Ok(result)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn encrypted_roundtrip_replacement_tamper_and_logout() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let s = Store {
            session: temp.path().join("auth/session.bin"),
            #[cfg(target_os = "macos")]
            key: temp.path().join("keys/login.key"),
        };
        let sample = b"local-test-item-01234567";
        assert!(s.load()?.is_none());
        s.save(sample)?;
        let first = fs::read(&s.session)?;
        assert!(!first.windows(sample.len()).any(|w| w == sample));
        assert_eq!(&**s.load()?.unwrap(), sample);
        s.save(sample)?;
        let mut second = fs::read(&s.session)?;
        assert_ne!(first, second);
        second[0] ^= 1;
        fs::write(&s.session, second)?;
        assert!(s.load().is_err());
        s.save(b"another-synthetic-session")?;
        assert_eq!(&**s.load()?.unwrap(), b"another-synthetic-session");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&s.session)?.permissions().mode() & 0o777,
                0o600
            );
            fs::set_permissions(&s.session, fs::Permissions::from_mode(0o644))?;
            assert!(s.load().is_err());
        }
        s.clear()?;
        s.clear()?;
        assert!(s.load()?.is_none());
        #[cfg(target_os = "macos")]
        assert!(!s.key.exists());
        Ok(())
    }
}
