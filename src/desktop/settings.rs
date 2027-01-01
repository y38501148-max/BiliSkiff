use crate::download::{DEFAULT_PATTERN, Request, default_directory};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};

/// Only explicit preferences are stored. Source links, jobs and sessions are not settings.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Settings {
    pub output: PathBuf,
    pub theme: String,
    pub ipv6_only: bool,
    pub threads: u8,
    pub limit_kib: u32,
    pub pattern: String,
    pub codec: String,
    pub audio: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            output: default_directory(),
            theme: "system".into(),
            ipv6_only: false,
            threads: 4,
            limit_kib: 0,
            pattern: DEFAULT_PATTERN.into(),
            codec: "auto".into(),
            audio: "auto".into(),
        }
    }
}

impl Settings {
    fn path() -> Result<PathBuf> {
        let base = std::env::var_os("BILISKIFF_CONFIG_DIR")
            .map(PathBuf::from)
            .or_else(|| dirs::config_dir().map(|d| d.join("BiliSkiff")));
        Ok(base
            .context("无法定位偏好设置目录")?
            .join("preferences.json"))
    }

    pub fn load() -> Self {
        let read = || -> Option<Self> {
            let path = Self::path().ok()?;
            if fs::metadata(&path).ok()?.len() > 16384 {
                return None;
            }
            let data: Self = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
            data.validate().ok()?;
            Some(data)
        };
        read().unwrap_or_default()
    }

    fn validate(&self) -> Result<()> {
        ensure!(self.output.is_absolute(), "请选择绝对保存路径");
        ensure!(
            matches!(self.theme.as_str(), "system" | "light" | "dark"),
            "主题无效"
        );
        Request {
            url: "av1".into(),
            threads: self.threads,
            limit_kib: self.limit_kib,
            pattern: self.pattern.clone(),
            audio: self.audio.clone(),
            codec: self.codec.clone(),
            ..Default::default()
        }
        .validate()
    }

    pub fn save(&self) -> Result<()> {
        self.validate()?;
        let path = Self::path()?;
        let dir = path.parent().context("配置路径无效")?;
        fs::create_dir_all(dir).context("无法创建配置目录")?;
        let mut temp = tempfile::NamedTempFile::new_in(dir).context("无法保存设置")?;
        serde_json::to_writer_pretty(&mut temp, self)?;
        temp.persist(path).context("无法更新设置，请检查目录权限")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refuses_non_preferences() {
        for key in ["url", "password", "cookie", "session"] {
            let mut value = serde_json::json!({});
            value[key] = serde_json::json!("example");
            assert!(serde_json::from_value::<Settings>(value).is_err());
        }
    }
}
