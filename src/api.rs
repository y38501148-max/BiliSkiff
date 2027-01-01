use crate::{
    USER_AGENT,
    auth::Session,
    catalog::{Catalog, Entry, parse_season, parse_video, with_collection},
    link::{self, Link},
    network,
    streams::Streams,
};
use anyhow::{Context, Result, bail, ensure};
use reqwest::{
    blocking::{Client, RequestBuilder, Response},
    header::{LOCATION, REFERER},
    redirect::Policy,
};
use serde_json::Value;
use std::{fmt, io::Read, time::Duration};
use url::Url;

#[derive(Debug)]
pub struct LoginNeeded;
impl fmt::Display for LoginNeeded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("此内容或所选画质需要登录，请授权后重试")
    }
}
impl std::error::Error for LoginNeeded {}

#[derive(Debug)]
pub struct Backoff;
impl fmt::Display for Backoff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("B 站限制了本次请求，请稍后再试")
    }
}
impl std::error::Error for Backoff {}

pub struct Api {
    client: Client,
    pub ipv6_only: bool,
}

fn limit_body(response: Response, max: u64) -> Result<Vec<u8>> {
    ensure!(
        response.content_length().unwrap_or(0) <= max,
        "服务器返回的数据过大"
    );
    let mut body = Vec::new();
    response
        .take(max + 1)
        .read_to_end(&mut body)
        .context("未能完整接收数据，请重试")?;
    ensure!(body.len() as u64 <= max, "服务器返回的数据过大");
    Ok(body)
}

impl Api {
    pub fn new(ipv6_only: bool) -> Result<Self> {
        let client = network::client_builder(ipv6_only)
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(25))
            .redirect(Policy::none())
            .https_only(true)
            .build()
            .context("无法初始化网络连接")?;
        Ok(Self { client, ipv6_only })
    }

    fn request(&self, request: RequestBuilder) -> Result<Response> {
        let response = request
            .header(REFERER, "https://www.bilibili.com/")
            .send()
            .map_err(|_| {
                anyhow::anyhow!(if self.ipv6_only {
                    "仅 IPv6 连接失败，请检查网络和域名的 IPv6 支持"
                } else {
                    "无法连接 B 站，请检查网络后重试"
                })
            })?;
        match response.status().as_u16() {
            200..=399 => Ok(response),
            401 => Err(LoginNeeded.into()),
            403 | 412 | 429 => Err(Backoff.into()),
            n => bail!("B 站服务返回 HTTP {n}，请稍后重试"),
        }
    }

    pub(crate) fn payload(&self, response: Response) -> Result<Value> {
        ensure!(response.status().is_success(), "服务返回了意外跳转");
        let mut root: Value = serde_json::from_slice(&limit_body(response, 16 * 1024 * 1024)?)
            .map_err(|_| anyhow::anyhow!("B 站未返回有效数据，请稍后重试"))?;
        match root["code"].as_i64().context("无法识别 B 站的返回格式")? {
            0 => {}
            -101 | -104 | 6002003 => return Err(LoginNeeded.into()),
            -404 | 62002 | 62004 => bail!("视频不存在、已下架或当前不可见"),
            -352 | -412 | -509 | -799 => return Err(Backoff.into()),
            -403 | 6002001 | 6002002 => bail!("当前账号或所在地区无权访问此内容"),
            code => bail!("B 站未能处理请求（错误码 {code}），请核对链接和账号权限"),
        }
        for field in ["result", "data"] {
            if root[field].is_object() {
                return Ok(root[field].take());
            }
        }
        if root.get("data") == Some(&Value::Null) {
            return Ok(Value::Null);
        }
        bail!("B 站没有返回视频或登录信息")
    }

    pub(crate) fn api_json(
        &self,
        path: &str,
        query: &[(&str, &str)],
        session: Option<&Session>,
    ) -> Result<Value> {
        // The host is never taken from an input URL. Redirects are disabled, including on login.
        ensure!(
            path.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/_-".contains(&b)),
            "接口路径无效"
        );
        let request = self
            .client
            .get(format!("https://api.bilibili.com/{path}"))
            .query(query);
        let request = match session {
            Some(s) => s.authorize(request)?,
            None => request,
        };
        self.payload(self.request(request)?)
    }

    pub(crate) fn passport(&self, action: &str, query: &[(&str, &str)]) -> Result<Response> {
        ensure!(matches!(action, "generate" | "poll"), "无效的登录请求");
        self.request(
            self.client
                .get(format!(
                    "https://passport.bilibili.com/x/passport-login/web/qrcode/{action}"
                ))
                .query(&[("source", "main-fe-header")])
                .query(query),
        )
    }

    fn resolve(&self, mut link: Link) -> Result<Link> {
        for _ in 0..4 {
            let Link::Short(ref url) = link else {
                return Ok(link);
            };
            let response = self.request(self.client.get(url.clone()))?;
            ensure!(response.status().is_redirection(), "短链接没有指向播放页");
            let target = response
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .context("短链接已失效")?;
            let full = url.join(target).context("短链接跳转无效")?;
            link = link::parse(full.as_str())?;
        }
        bail!("短链接跳转次数过多")
    }

    pub fn catalog(&self, input: &str, session: Option<&Session>) -> Result<Catalog> {
        match self.resolve(link::parse(input)?)? {
            Link::Video { id, page } => {
                let q = if let Some(id) = id.strip_prefix("av") {
                    ("aid", id)
                } else {
                    ("bvid", id.as_str())
                };
                let data = self.api_json("x/web-interface/view", &[q], session)?;
                if let Some(url) = data["redirect_url"].as_str().filter(|v| !v.is_empty()) {
                    match link::parse(url)? {
                        Link::Episode(id) => return self.catalog(&format!("ep{id}"), session),
                        Link::Season(id) => return self.catalog(&format!("ss{id}"), session),
                        _ => bail!("请使用原始播放页链接"),
                    }
                }
                Ok(with_collection(&data, parse_video(&data, page)?))
            }
            Link::Episode(id) => {
                let data = self.api_json(
                    "pgc/view/web/season",
                    &[("ep_id", &id.to_string())],
                    session,
                )?;
                parse_season(&data, Some(id))
            }
            Link::Season(id) => {
                let data = self.api_json(
                    "pgc/view/web/season",
                    &[("season_id", &id.to_string())],
                    session,
                )?;
                parse_season(&data, None)
            }
            Link::Favorites(_) => bail!("请用我的收藏或 favorites 命令查看收藏夹"),
            Link::Short(_) => unreachable!(),
        }
    }

    pub fn streams(&self, entry: &Entry, session: Option<&Session>) -> Result<Streams> {
        entry.access(session)?;
        if let Some(page) = entry.source_page {
            let data = self.api_json("x/web-interface/view", &[("bvid", &entry.bvid)], session)?;
            let archive = parse_video(&data, page)?;
            let current = &archive.entries[page - 1];
            ensure!(
                current.bvid == entry.bvid && current.cid == entry.cid,
                "合集已更新，请重新解析"
            );
            current.access(session)?;
        }
        let cid = entry.cid.to_string();
        let ep = entry.ep_id.map(|n| n.to_string()).unwrap_or_default();
        let (path, identifier) = if entry.ep_id.is_some() {
            ("pgc/player/web/playurl", ("ep_id", ep.as_str()))
        } else {
            ("x/player/playurl", ("bvid", entry.bvid.as_str()))
        };
        let query = vec![
            identifier,
            ("cid", &cid),
            ("qn", "120"),
            ("fnver", "0"),
            ("fnval", "144"),
            ("fourk", "1"),
        ];
        let data = self.api_json(path, &query, session)?;
        Streams::parse(&data, entry.duration_ms, session.is_some())
    }

    pub fn cover(&self, cover: &str) -> Result<String> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let mut url = Url::parse(cover).context("无效封面")?;
        ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.port().is_none()
                && url.username().is_empty()
                && url.password().is_none()
                && url.host_str().is_some_and(|s| s.ends_with(".hdslb.com"))
                && url.path().starts_with("/bfs/"),
            "封面来源无效"
        );
        let _ = url.set_scheme("https");
        url.set_query(None);
        url.set_fragment(None);
        let mut candidates = network::cover_sources(url).into_iter().peekable();
        let response = loop {
            let next = candidates.next().context("没有可用封面地址")?;
            match self.request(self.client.get(next).timeout(Duration::from_secs(5))) {
                Ok(response) => break response,
                Err(e) if e.is::<Backoff>() || candidates.peek().is_none() => return Err(e),
                Err(_) => continue,
            }
        };
        let mime = match response
            .headers()
            .get("content-type")
            .and_then(|h| h.to_str().ok())
            .unwrap_or("")
            .split(';')
            .next()
        {
            Some("image/jpeg") => "image/jpeg",
            Some("image/png") => "image/png",
            Some("image/webp") => "image/webp",
            _ => bail!("暂不支持预览这种封面"),
        };
        Ok(format!(
            "data:{mime};base64,{}",
            STANDARD.encode(limit_body(response, 4 * 1024 * 1024)?)
        ))
    }
}
