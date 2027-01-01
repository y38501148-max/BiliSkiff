mod storage;
use anyhow::{Context, Result, bail, ensure};
use reqwest::header::{COOKIE, HeaderValue, SET_COOKIE};
use serde::Serialize;
use std::sync::{Arc, Mutex};
use zeroize::Zeroizing;

use crate::api::Api;

/// No Debug, Display or Serialize. The only outgoing use is an API Cookie header.
pub struct Session {
    value: Zeroizing<String>,
    pub vip: bool,
    pub(crate) mid: u64,
}

impl Session {
    fn from_input(raw: &str) -> Result<Self> {
        let raw = raw.trim();
        let value = raw
            .strip_prefix("SESSDATA=")
            .unwrap_or(raw)
            .trim_end_matches(';');
        ensure!(
            (8..=2048).contains(&value.len())
                && value
                    .bytes()
                    .all(|b| b.is_ascii_graphic() && !matches!(b, b';' | b',' | b'\\' | b'"')),
            "请仅填写 SESSDATA 的值，保留原有的百分号编码"
        );
        Ok(Self {
            value: Zeroizing::new(value.to_owned()),
            vip: false,
            mid: 0,
        })
    }

    pub fn remember(&self) -> Result<()> {
        storage::Store::local()?.save(self.value.as_bytes())
    }
    pub fn forget() -> Result<()> {
        storage::Store::local()?.clear()
    }
    pub fn restore(ipv6_only: bool) -> Result<Option<Arc<Self>>> {
        let store = storage::Store::local()?;
        let Some(bytes) = store.load()? else {
            return Ok(None);
        };
        let input = std::str::from_utf8(&bytes).context("保存的登录信息损坏，请重新登录")?;
        match Self::validate(input, ipv6_only) {
            Ok(session) => Ok(Some(session)),
            Err(e) if e.is::<crate::api::LoginNeeded>() => {
                if store.load()?.as_deref() == Some(&*bytes) {
                    store.clear()?;
                }
                Err(e.context("B 站登录已过期，请重新登录"))
            }
            Err(e) => Err(e),
        }
    }

    pub(crate) fn authorize(
        &self,
        request: reqwest::blocking::RequestBuilder,
    ) -> Result<reqwest::blocking::RequestBuilder> {
        let contents = Zeroizing::new(format!("SESSDATA={}", self.value.as_str()));
        let mut header = HeaderValue::from_str(&contents).context("登录信息格式有误")?;
        header.set_sensitive(true);
        Ok(request.header(COOKIE, header))
    }

    pub fn validate(raw: &str, ipv6: bool) -> Result<Arc<Self>> {
        let mut session = Self::from_input(raw)?;
        let nav = Api::new(ipv6)?.api_json("x/web-interface/nav", &[], Some(&session))?;
        if nav["isLogin"] != true {
            return Err(crate::api::LoginNeeded.into());
        }
        session.mid = nav["mid"]
            .as_u64()
            .filter(|id| *id > 0)
            .context("未取得登录用户信息")?;
        session.vip =
            nav["vipStatus"].as_u64() == Some(1) || nav["vip"]["status"].as_u64() == Some(1);
        Ok(Arc::new(session))
    }
}

pub struct Challenge {
    key: Zeroizing<String>,
    pub modules: Vec<Vec<bool>>,
}

pub enum Poll {
    Waiting,
    Scanned,
    Approved(Arc<Session>),
}

impl Challenge {
    pub fn start(api: &Api) -> Result<Self> {
        let response = api.passport("generate", &[])?;
        let data = api.payload(response)?;
        let url = data["url"].as_str().context("没有收到登录二维码")?;
        let parsed = url::Url::parse(url).context("登录页面无效")?;
        ensure!(
            parsed.scheme() == "https"
                && parsed.host_str() == Some("account.bilibili.com")
                && parsed.port().is_none(),
            "登录页面域名不正确"
        );
        let code = qrcode::QrCode::new(url.as_bytes()).context("无法生成二维码")?;
        let n = code.width();
        let modules = (0..n)
            .map(|y| {
                (0..n)
                    .map(|x| code[(x, y)] == qrcode::Color::Dark)
                    .collect()
            })
            .collect();
        let key = data["qrcode_key"]
            .as_str()
            .filter(|k| !k.is_empty() && k.len() <= 256)
            .context("登录二维码已失效")?;
        Ok(Self {
            key: Zeroizing::new(key.to_string()),
            modules,
        })
    }
    pub fn poll(&self, api: &Api) -> Result<Poll> {
        let response = api.passport("poll", &[("qrcode_key", self.key.as_str())])?;
        let value = response
            .headers()
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|h| h.to_str().ok())
            .find_map(|h| h.split(';').next()?.strip_prefix("SESSDATA="))
            .map(|s| Zeroizing::new(s.to_owned()));
        let data = api.payload(response)?;
        match data["code"].as_i64() {
            Some(86101) => Ok(Poll::Waiting),
            Some(86090) => Ok(Poll::Scanned),
            Some(86038) => bail!("二维码已过期，请刷新后重试"),
            Some(0) => Ok(Poll::Approved(Session::validate(
                &value.context("登录尚未完成，请重新授权")?,
                api.ipv6_only,
            )?)),
            _ => bail!("扫码登录未完成，请刷新二维码或改用手动登录"),
        }
    }
}

#[derive(Clone, Default)]
pub struct Vault(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    session: Option<Arc<Session>>,
    pending: bool,
    epoch: u64,
    error: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct AuthStatus {
    pub signed_in: bool,
    pub pending: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Vault {
    pub fn get(&self) -> Option<Arc<Session>> {
        self.0.lock().unwrap().session.clone()
    }

    pub fn status(&self) -> AuthStatus {
        let state = self.0.lock().unwrap();
        AuthStatus {
            signed_in: state.session.is_some(),
            pending: state.pending,
            error: state.error.clone(),
        }
    }
    pub fn begin(&self) -> Option<u64> {
        let mut state = self.0.lock().unwrap();
        if state.pending {
            return None;
        }
        state.epoch += 1;
        state.pending = true;
        state.error = None;
        Some(state.epoch)
    }
    pub fn finish(&self, epoch: u64, outcome: Result<Arc<Session>>) {
        let mut state = self.0.lock().unwrap();
        if epoch != state.epoch || !state.pending {
            return;
        }
        state.pending = false;
        match outcome {
            Ok(session) => {
                state.session = Some(session);
                state.error = None;
            }
            Err(e) => state.error = Some(e.to_string()),
        }
    }
    pub fn clear(&self) {
        let mut state = self.0.lock().unwrap();
        state.epoch += 1;
        state.session = None;
        state.pending = false;
        state.error = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_header_injection() {
        for bad in [
            "",
            "a b c d",
            "12345678; other=bad",
            "abcde\r\nfoo:bar",
            "abc中文",
        ] {
            assert!(Session::from_input(bad).is_err());
        }
        let session = Session::from_input("SESSDATA=example%2Cvalue;").unwrap();
        assert_eq!(session.value.as_str(), "example%2Cvalue");
    }
    #[test]
    fn late_authorization_cannot_undo_logout() {
        let v = Vault::default();
        let id = v.begin().unwrap();
        assert!(v.begin().is_none());
        v.clear();
        v.finish(id, Ok(Arc::new(Session::from_input("test-only").unwrap())));
        assert!(!v.status().signed_in);
        assert!(!v.status().pending);
    }
}
