use super::{EventMessage, Input};
use anyhow::{Context, Result, anyhow};
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use std::path::Path;
use tao::{
    dpi::LogicalSize,
    event_loop::{EventLoopProxy, EventLoopWindowTarget},
    window::{Window, WindowBuilder},
};
use url::Url;
use wry::{NewWindowResponse, WebContext, WebView, WebViewBuilder};
use zeroize::Zeroize;

pub(super) struct Panel {
    pub view: WebView,
    pub window: Window,
    _context: WebContext,
    _temp: tempfile::TempDir,
}

fn html() -> String {
    // HTML parsers normalize CRLF before enforcing the inline script hash.
    let script = include_str!("../../ui/app.js").replace("\r\n", "\n");
    let hash = STANDARD.encode(Sha256::digest(script.as_bytes()));
    include_str!("../../ui/index.html")
        .replace("<!--STYLE-->", include_str!("../../ui/style.css"))
        .replace("<!--ART-->", include_str!("../../ui/art.svg"))
        .replace("<!--LOGO-->", include_str!("../../ui/icon.svg"))
        .replace("<!--SCRIPT-->", &script)
        .replace("SCRIPT_HASH", &hash)
}

fn login_navigation(raw: &str) -> bool {
    let Ok(u) = Url::parse(raw) else { return false };
    u.scheme() == "https"
        && u.port().is_none()
        && u.username().is_empty()
        && u.password().is_none()
        && matches!(
            u.host_str(),
            Some("passport.bilibili.com" | "www.bilibili.com" | "account.bilibili.com")
        )
}

impl Panel {
    pub fn local(
        target: &EventLoopWindowTarget<EventMessage>,
        proxy: EventLoopProxy<EventMessage>,
        auth_only: bool,
    ) -> Result<Self> {
        let (w, h, min_w, min_h, title) = if auth_only {
            (480., 590., 420., 485., "BiliSkiff · 本次登录")
        } else {
            (1060., 740., 790., 588., "BiliSkiff")
        };
        let window = WindowBuilder::new()
            .with_title(title)
            .with_inner_size(LogicalSize::new(w, h))
            .with_min_inner_size(LogicalSize::new(min_w, min_h))
            .with_visible(false)
            .build(target)?;
        let temp = tempfile::Builder::new()
            .prefix("biliskiff-view-")
            .tempdir()?;
        let mut context = WebContext::new(Some(temp.path().to_owned()));
        let view = WebViewBuilder::new_with_web_context(&mut context)
            .with_html(html())
            .with_incognito(true)
            .with_devtools(false)
            .with_navigation_handler(|u| u == "about:blank" || u.is_empty())
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_download_started_handler(|_, _| false)
            .with_ipc_handler(move |request| {
                let mut body = request.into_body();
                if body.len() <= 512 * 1024 {
                    if let Ok(input) = serde_json::from_str::<Input>(&body) {
                        let _ = proxy.send_event(EventMessage::Input(Box::new(input)));
                    } else {
                        let _ = proxy.send_event(EventMessage::Message(
                            "error",
                            serde_json::json!("操作参数无效，请检查输入"),
                        ));
                    }
                }
                body.zeroize();
            })
            .build(&window)
            .map_err(|_| anyhow!("请检查系统 WebView 组件是否可用"))?;
        window.set_visible(true);
        window.set_focus();
        Ok(Self {
            view,
            window,
            _context: context,
            _temp: temp,
        })
    }

    /// A separate, empty, private browser. No IPC handlers and no access to the
    /// user's pre-existing Chrome, Edge or Safari profile.
    pub fn browser(target: &EventLoopWindowTarget<EventMessage>) -> Result<Self> {
        let window = WindowBuilder::new()
            .with_title("B 站登录 · 登录后自动授权本次会话")
            .with_inner_size(LogicalSize::new(960., 690.))
            .build(target)?;
        let temp = tempfile::Builder::new()
            .prefix("biliskiff-login-")
            .tempdir()?;
        let mut context = WebContext::new(Some(temp.path().to_owned()));
        let view = WebViewBuilder::new_with_web_context(&mut context)
            .with_incognito(true)
            .with_devtools(false)
            .with_url("https://passport.bilibili.com/login")
            .with_navigation_handler(|url| login_navigation(&url))
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_download_started_handler(|_, _| false)
            .build(&window)
            .map_err(|_| anyhow!("登录窗口无法打开，请改用扫码登录"))?;
        window.set_focus();
        Ok(Self {
            view,
            window,
            _context: context,
            _temp: temp,
        })
    }
    pub fn emit(&self, name: &str, data: serde_json::Value) {
        let params = serde_json::json!([name, data]);
        let _ = self
            .view
            .evaluate_script(&format!("window.receive?.(...{params})"));
    }
}

pub(super) fn open_folder(path: &Path) -> Result<()> {
    let path = std::path::absolute(path)?;
    anyhow::ensure!(path.is_dir(), "保存目录还不存在");
    #[cfg(target_os = "macos")]
    let mut command = std::process::Command::new("/usr/bin/open");
    #[cfg(target_os = "windows")]
    let mut command = std::process::Command::new("explorer.exe");
    let mut process = command.arg(path).spawn().context("无法打开目录")?;
    std::thread::spawn(move || {
        let _ = process.wait();
    });
    Ok(())
}

#[cfg(target_os = "macos")]
pub(super) fn menu() -> Result<muda::Menu> {
    use muda::{Menu, PredefinedMenuItem as Item, Submenu};
    let main = Submenu::with_items(
        "BiliSkiff",
        true,
        &[
            &Item::about(Some("关于 BiliSkiff"), None),
            &Item::separator(),
            &Item::hide(Some("隐藏 BiliSkiff")),
            &Item::close_window(Some("关闭窗口")),
            &Item::quit(Some("退出 BiliSkiff")),
        ],
    )?;
    let edit = Submenu::with_items(
        "编辑",
        true,
        &[
            &Item::undo(Some("撤销")),
            &Item::redo(Some("重做")),
            &Item::separator(),
            &Item::cut(Some("剪切")),
            &Item::copy(Some("复制")),
            &Item::paste(Some("粘贴")),
            &Item::select_all(Some("全选")),
        ],
    )?;
    let menu = Menu::with_items(&[&main, &edit])?;
    menu.init_for_nsapp();
    Ok(menu)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn browser_is_restricted() {
        assert!(login_navigation("https://passport.bilibili.com/login"));
        for u in [
            "https://bilibili.com.example.com/",
            "http://passport.bilibili.com/",
            "https://user@passport.bilibili.com/",
            "https://example.com/",
        ] {
            assert!(!login_navigation(u))
        }
    }
    #[test]
    fn script_is_hashed() {
        let html = html();
        let (_, body) = html.split_once("<script>").unwrap();
        let (script, _) = body.split_once("</script>").unwrap();
        let hash = STANDARD.encode(Sha256::digest(script.replace("\r\n", "\n").as_bytes()));
        assert!(html.contains(&format!("script-src 'sha256-{hash}'")));
        assert!(!html.contains("SCRIPT_HASH"));
    }
}
