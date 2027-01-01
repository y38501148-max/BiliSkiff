mod settings;
mod window;

use crate::{
    api::Api,
    auth::{Challenge, Poll, Session},
    download::{self, Request},
    mcp,
    queue::Queue,
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use settings::Settings;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use tao::{
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget},
    platform::run_return::EventLoopExtRunReturn,
};
use window::Panel;
use zeroize::Zeroizing;

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case", deny_unknown_fields)]
enum Input {
    Ready,
    Remember {
        enabled: bool,
    },
    Inspect {
        url: String,
        seq: u64,
        page: Option<usize>,
        cover: bool,
        ipv6_only: bool,
    },
    Browse {
        query: crate::library::Query,
        seq: u64,
        ipv6_only: bool,
    },
    Paste,
    Folder {
        initial: PathBuf,
    },
    Reveal {
        id: Option<u64>,
    },
    Enqueue {
        requests: Vec<Request>,
        output: PathBuf,
    },
    Jobs,
    Control {
        id: u64,
        action: String,
    },
    Settings {
        settings: Settings,
    },
    StartQr {
        ipv6_only: bool,
    },
    Manual {
        value: String,
        ipv6_only: bool,
    },
    Browser {
        ipv6_only: bool,
    },
    StopAttempt,
    LoginCancel,
    Logout,
}

enum EventMessage {
    Input(Box<Input>),
    Message(&'static str, Value),
    AuthPrompt(u64),
    Restored(u64, Result<Option<Arc<Session>>>),
    AuthStep(u64, &'static str, Value),
    AuthResult(u64, Result<Arc<Session>>),
    ServerClosed(Result<()>),
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum ContextMode {
    Gui,
    Login,
    Mcp,
}

struct App {
    mode: ContextMode,
    proxy: EventLoopProxy<EventMessage>,
    queue: Queue,
    settings: Settings,
    panel: Option<Panel>,
    browser: Option<Panel>,
    next_browser_check: Instant,
    auth_id: Option<u64>,
    generation: u64,
    remember: bool,
    cancel: Arc<AtomicBool>,
    browse_cancel: Arc<AtomicBool>,
    closing: bool,
    result: Result<()>,
}

impl App {
    fn emit(&self, name: &'static str, data: Value) {
        if let Some(p) = &self.panel {
            p.emit(name, data)
        }
    }

    fn stop_auth(&mut self) {
        self.generation += 1;
        self.cancel.store(true, Ordering::Release);
        self.browser = None;
    }

    fn new_attempt(&mut self) -> u64 {
        self.stop_auth();
        if self.auth_id.is_none() {
            self.auth_id = self.queue.vault.begin()
        }
        self.cancel = Arc::default();
        self.generation
    }

    fn authorize(&mut self, secret: Zeroizing<String>, ipv6_only: bool) {
        let generation = self.new_attempt();
        let proxy = self.proxy.clone();
        thread::spawn(move || {
            let result = Session::validate(&secret, ipv6_only);
            let _ = proxy.send_event(EventMessage::AuthResult(generation, result));
        });
    }

    fn qr(&mut self, ipv6_only: bool) {
        let generation = self.new_attempt();
        let proxy = self.proxy.clone();
        let cancel = self.cancel.clone();
        thread::spawn(move || {
            let run = || -> Result<Arc<Session>> {
                let api = Api::new(ipv6_only)?;
                let challenge = Challenge::start(&api)?;
                let _ = proxy.send_event(EventMessage::AuthStep(
                    generation,
                    "qr",
                    json!(challenge.modules),
                ));
                for _ in 0..90 {
                    for _ in 0..20 {
                        ensure!(!cancel.load(Ordering::Acquire), "已取消");
                        thread::sleep(Duration::from_millis(100));
                    }
                    match challenge.poll(&api)? {
                        Poll::Waiting => {}
                        Poll::Scanned => {
                            let _ = proxy.send_event(EventMessage::AuthStep(
                                generation,
                                "scanned",
                                json!(true),
                            ));
                        }
                        Poll::Approved(session) => return Ok(session),
                    }
                }
                bail!("二维码已过期，请刷新")
            };
            let result = run();
            if !cancel.load(Ordering::Acquire) {
                let _ = proxy.send_event(EventMessage::AuthResult(generation, result));
            }
        });
    }

    fn close_login(&mut self) {
        self.stop_auth();
        if let Some(id) = self.auth_id.take() {
            self.queue
                .vault
                .finish(id, Err(anyhow!("用户已关闭登录窗口")));
        }
        if self.mode != ContextMode::Gui {
            self.panel = None
        }
        if self.mode == ContextMode::Login {
            self.closing = true
        }
    }

    fn inspect(&self, url: String, seq: u64, page: Option<usize>, v6: bool, with_cover: bool) {
        let session = self.queue.vault.get();
        let proxy = self.proxy.clone();
        thread::spawn(
            move || match download::inspect(&url, page, v6, session.as_deref()) {
                Ok(p) => {
                    let _ = proxy.send_event(EventMessage::Message(
                        "preview",
                        json!({"seq":seq,"data":p}),
                    ));
                    if !with_cover {
                        return;
                    }
                    let cover = &p.catalog.entries[p.catalog.selected - 1].cover_url;
                    if let Ok(img) = Api::new(v6).and_then(|api| api.cover(cover)) {
                        let _ = proxy.send_event(EventMessage::Message(
                            "cover",
                            json!({"seq":seq,"src":img}),
                        ));
                    }
                }
                Err(e) => {
                    let _=proxy.send_event(EventMessage::Message("preview",json!({"seq":seq,"error":e.to_string(),"needs_login":e.is::<crate::api::LoginNeeded>()})));
                }
            },
        );
    }

    fn browse(&mut self, query: crate::library::Query, seq: u64, ipv6_only: bool) {
        self.browse_cancel.store(true, Ordering::Release);
        self.browse_cancel = Arc::default();
        let cancel = self.browse_cancel.clone();
        let proxy = self.proxy.clone();
        let session = self.queue.vault.get();
        thread::spawn(move || {
            let response = Api::new(ipv6_only).and_then(|api| {
                let data = api.browse(&query, session.as_deref())?;
                Ok((api, data))
            });
            drop(session);
            if cancel.load(Ordering::Acquire) {
                return;
            }
            match response {
                Ok((api, data)) => {
                    let _ = proxy.send_event(EventMessage::Message(
                        "library",
                        json!({"seq":seq,"data":data}),
                    ));
                    for v in data.videos.iter().take(24) {
                        if cancel.load(Ordering::Acquire) {
                            break;
                        }
                        if !v.cover.is_empty()
                            && v.url.is_some()
                            && let Ok(src) = api.cover(&format!("{}@256w_144h_1c.webp", v.cover))
                        {
                            let _ = proxy.send_event(EventMessage::Message(
                                "library_cover",
                                json!({"seq":seq,"url":v.url,"src":src}),
                            ));
                        }
                    }
                }
                Err(e) => {
                    let _=proxy.send_event(EventMessage::Message("library",json!({"seq":seq,"error":e.to_string(),"needs_login":e.is::<crate::api::LoginNeeded>()})));
                }
            }
        });
    }

    fn input(&mut self, cmd: Input, target: &EventLoopWindowTarget<EventMessage>) -> Result<()> {
        let auth_only = self.mode != ContextMode::Gui;
        ensure!(
            !auth_only
                || matches!(
                    cmd,
                    Input::Ready
                        | Input::StopAttempt
                        | Input::LoginCancel
                        | Input::Manual { .. }
                        | Input::StartQr { .. }
                        | Input::Browser { .. }
                ),
            "此窗口仅用于授权"
        );
        match cmd {
            Input::Remember { enabled } => {
                self.remember = enabled;
            }
            Input::Ready => {
                self.emit("init",json!({
                "default_dir":download::default_directory(),"settings":self.settings,"auth_only":auth_only,"mcp":self.mode==ContextMode::Mcp,
                "signed_in":self.queue.vault.get().is_some(),"version":env!("CARGO_PKG_VERSION")
                }));
                if !auth_only && self.queue.vault.get().is_none() {
                    let proxy = self.proxy.clone();
                    let generation = self.generation;
                    let ipv6 = self.settings.ipv6_only;
                    thread::spawn(move || {
                        let _ = proxy
                            .send_event(EventMessage::Restored(generation, Session::restore(ipv6)));
                    });
                }
            }
            Input::Browse {
                query,
                seq,
                ipv6_only,
            } => self.browse(query, seq, ipv6_only),
            Input::Paste => {
                let text = arboard::Clipboard::new()
                    .and_then(|mut c| c.get_text())
                    .map_err(|_| anyhow!("剪贴板中没有文字，请手动粘贴链接"))?;
                ensure!(text.len() <= 100 * 4096, "剪贴板内容过长");
                let links = text
                    .lines()
                    .filter(|s| crate::link::parse(s).is_ok())
                    .take(101)
                    .collect::<Vec<_>>();
                if links.is_empty() {
                    ensure!(
                        text.trim().chars().count() <= 100
                            && !text.contains(['\n', '\r'])
                            && !text.to_ascii_lowercase().contains("sessdata="),
                        "请粘贴播放页链接或搜索词"
                    );
                    self.emit("pasted", json!(text.trim()));
                    return Ok(());
                }
                ensure!(links.len() <= 100, "一次最多粘贴 100 条链接");
                self.emit("pasted", json!(links.join("\n")));
            }
            Input::Inspect {
                url,
                seq,
                page,
                ipv6_only,
                cover,
            } => self.inspect(url, seq, page, ipv6_only, cover),
            Input::Folder { initial } => {
                let mut dialog = rfd::FileDialog::new().set_title("选择保存位置");
                if let Some(panel) = &self.panel {
                    dialog = dialog.set_parent(&panel.window)
                }
                if initial.is_dir() {
                    dialog = dialog.set_directory(initial)
                }
                if let Some(folder) = dialog.pick_folder() {
                    self.emit("folder", json!(folder))
                }
            }
            Input::Reveal { id } => {
                let folder = if let Some(id) = id {
                    let job = self.queue.get(id)?;
                    job.outcome
                        .saved
                        .first()
                        .or(job.outcome.skipped.first())
                        .and_then(|p| p.parent())
                        .context("尚未生成文件")?
                        .to_owned()
                } else {
                    self.settings.output.clone()
                };
                window::open_folder(&folder)?;
            }
            Input::Enqueue { requests, output } => {
                let dest = download::prepare_directory(&output)?;
                let ids = self.queue.add(requests, dest.clone())?;
                self.settings.output = dest;
                self.emit("added", json!(ids));
            }
            Input::Jobs => self.emit("jobs", json!(self.queue.list())),
            Input::Control { id, action } => {
                self.queue.action(id, &action)?;
                self.emit("jobs", json!(self.queue.list()))
            }
            Input::Settings { settings } => {
                settings.save()?;
                self.settings = settings;
                self.emit("settings", json!(self.settings));
            }
            Input::StartQr { ipv6_only } => {
                self.qr(ipv6_only || (auth_only && self.settings.ipv6_only))
            }
            Input::Manual { value, ipv6_only } => self.authorize(
                Zeroizing::new(value),
                ipv6_only || (auth_only && self.settings.ipv6_only),
            ),
            Input::Browser { ipv6_only } => {
                ensure!(
                    !(ipv6_only || (auth_only && self.settings.ipv6_only)),
                    "仅 IPv6 模式请使用扫码或手动登录"
                );
                self.new_attempt();
                match Panel::browser(target) {
                    Ok(browser) => {
                        self.browser = Some(browser);
                        self.next_browser_check = Instant::now() + Duration::from_secs(1);
                    }
                    Err(e) => self.emit("login_error", json!(e.to_string())),
                }
            }
            Input::StopAttempt => self.stop_auth(),
            Input::LoginCancel => self.close_login(),
            Input::Logout => {
                ensure!(!self.queue.busy(), "请先暂停下载或等待队列完成");
                self.browse_cancel.store(true, Ordering::Release);
                Session::forget()?;
                self.stop_auth();
                self.queue.vault.clear();
                self.auth_id = None;
                self.emit("auth", json!(false))
            }
        }
        Ok(())
    }

    fn poll_browser(&mut self) {
        let Some(browser) = &self.browser else { return };
        if Instant::now() < self.next_browser_check {
            return;
        }
        self.next_browser_check = Instant::now() + Duration::from_millis(1100);
        let value = browser
            .view
            .cookies_for_url("https://bilibili.com/")
            .ok()
            .and_then(|cookies| {
                cookies
                    .iter()
                    .find(|c| {
                        c.name() == "SESSDATA"
                            && c.domain() == Some("bilibili.com")
                            && c.secure().unwrap_or_default()
                            && !c.value().is_empty()
                    })
                    .map(|c| Zeroizing::new(c.value().to_owned()))
            });
        if let Some(secret) = value {
            self.emit("checking", json!(true));
            self.authorize(secret, false);
        }
    }

    fn event(&mut self, event: EventMessage, target: &EventLoopWindowTarget<EventMessage>) {
        match event {
            EventMessage::Input(input) => {
                if let Err(e) = self.input(*input, target) {
                    self.emit("error", json!(e.to_string()))
                }
            }
            EventMessage::Message(name, data) => self.emit(name, data),
            EventMessage::Restored(generation, res) if generation == self.generation => match res {
                Ok(Some(session)) => {
                    if let Some(id) = self.queue.vault.begin() {
                        self.queue.vault.finish(id, Ok(session));
                        self.emit("restored", json!(true));
                    }
                }
                Ok(None) => {}
                Err(e) => self.emit("error", json!(e.to_string())),
            },
            EventMessage::AuthPrompt(id) => {
                self.auth_id = Some(id);
                match Panel::local(target, self.proxy.clone(), true) {
                    Ok(panel) => self.panel = Some(panel),
                    Err(_) => {
                        self.queue.vault.finish(
                            id,
                            Err(anyhow!(
                                "无法打开登录窗口，请检查 WebView 组件或切换到终端登录"
                            )),
                        );
                        self.auth_id = None;
                    }
                }
            }
            EventMessage::AuthStep(generation, name, data) if generation == self.generation => {
                self.emit(name, data)
            }
            EventMessage::AuthResult(generation, result) if generation == self.generation => {
                match result {
                    Ok(session) => {
                        let persistence = if self.mode != ContextMode::Gui {
                            Ok(())
                        } else if self.remember {
                            session.remember()
                        } else {
                            Session::forget()
                        };
                        self.stop_auth();
                        if let Some(id) = self.auth_id.take() {
                            self.queue.vault.finish(id, Ok(session))
                        }
                        self.emit("auth", json!(true));
                        if let Err(e) = persistence {
                            self.emit("error", json!(format!("已登录，本地保存失败。{e}")));
                        }
                        if self.mode != ContextMode::Gui {
                            self.panel = None
                        }
                        if self.mode == ContextMode::Login {
                            self.closing = true
                        }
                    }
                    Err(e) => self.emit("login_error", json!(e.to_string())),
                }
            }
            EventMessage::ServerClosed(result) => {
                self.result = result;
                self.closing = true;
            }
            _ => {}
        }
    }
}

fn launch(mode: ContextMode, queue: Queue, output: Option<PathBuf>, ipv6: bool) -> Result<()> {
    let mut events = EventLoopBuilder::<EventMessage>::with_user_event().build();
    #[cfg(target_os = "macos")]
    {
        use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
        if mode == ContextMode::Mcp {
            events.set_activation_policy(ActivationPolicy::Accessory)
        }
        events.set_activate_ignoring_other_apps(mode != ContextMode::Mcp);
    }
    #[cfg(target_os = "macos")]
    let _menu = window::menu()?;
    let proxy = events.create_proxy();
    let mut app = App {
        queue: queue.clone(),
        mode,
        proxy: proxy.clone(),
        settings: if mode == ContextMode::Gui {
            Settings::load()
        } else {
            Settings {
                ipv6_only: ipv6,
                ..Default::default()
            }
        },
        panel: None,
        browser: None,
        next_browser_check: Instant::now(),
        auth_id: None,
        generation: 0,
        remember: mode == ContextMode::Gui,
        cancel: Arc::default(),
        browse_cancel: Arc::default(),
        closing: false,
        result: Ok(()),
    };
    if let Some(output) = output {
        let login = proxy.clone();
        let callback: mcp::LoginCallback = Arc::new(move |id| {
            login
                .send_event(EventMessage::AuthPrompt(id))
                .map_err(|_| anyhow!("登录窗口已关闭"))
        });
        thread::spawn(move || {
            let outcome = mcp::serve(queue, output, ipv6, Some(callback));
            let _ = proxy.send_event(EventMessage::ServerClosed(outcome));
        });
    } else {
        if mode == ContextMode::Login {
            app.auth_id = queue.vault.begin();
        }
        app.panel = Some(Panel::local(&events, proxy, mode == ContextMode::Login)?);
    }
    events.run_return(|event, target, flow| {
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                window_id,
                ..
            } => {
                if app
                    .browser
                    .as_ref()
                    .is_some_and(|b| b.window.id() == window_id)
                {
                    app.browser = None;
                    app.emit("login_error", json!("已关闭网页登录，可重新打开或扫码"));
                } else if app
                    .panel
                    .as_ref()
                    .is_some_and(|p| p.window.id() == window_id)
                {
                    if mode == ContextMode::Gui {
                        app.queue.stop();
                        app.stop_auth();
                        app.closing = true;
                        app.emit("closing", json!(true));
                    } else {
                        app.close_login()
                    }
                }
            }
            Event::UserEvent(message) if !app.closing => app.event(message, target),
            Event::MainEventsCleared => app.poll_browser(),
            _ => {}
        }
        *flow = if app.closing {
            if app.queue.busy() {
                ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(100))
            } else {
                ControlFlow::Exit
            }
        } else if app.browser.is_some() {
            ControlFlow::WaitUntil(app.next_browser_check)
        } else {
            ControlFlow::Wait
        };
    });
    app.stop_auth();
    app.queue.stop();
    app.queue.wait();
    app.result
}

pub fn show() -> Result<()> {
    launch(ContextMode::Gui, Queue::default(), None, false)
}
pub fn login(ipv6: bool) -> Result<Arc<Session>> {
    let queue = Queue::default();
    launch(ContextMode::Login, queue.clone(), None, ipv6)?;
    queue.vault.get().context("已取消登录")
}
pub fn mcp_with_login(queue: Queue, output: PathBuf, ipv6: bool) -> Result<()> {
    launch(ContextMode::Mcp, queue, Some(output), ipv6)
}
