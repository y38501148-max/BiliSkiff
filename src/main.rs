use anyhow::{Context, Result, bail, ensure};
use biliskiff::{
    api::Api,
    auth::Session,
    desktop,
    download::{self, DEFAULT_PATTERN, Outcome, Request, Update},
    extras::Extras,
    library::{Kind, Query},
    mcp,
    queue::Queue,
    transfer::{self, Mode},
};
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::{
    io::{self, BufRead, IsTerminal, Read, Write},
    path::PathBuf,
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

#[derive(Parser)]
#[command(
    name = "biliskiff",
    version,
    about = "BiliSkiff · B 站视频下载器",
    after_help = "不带参数启动图形界面。只下载获准保存的内容。",
    disable_help_subcommand = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// 打开图形界面
    Gui,
    /// 打开登录窗口并保存本次 B 站登录
    Login {
        #[arg(long)]
        ipv6_only: bool,
        /// 在终端隐藏输入 SESSDATA
        #[arg(long)]
        ask_sessdata: bool,
    },
    /// 删除本地保存的 B 站登录
    Logout,
    /// 按视频名或 UP 主名搜索
    Search {
        keyword: String,
        /// 搜索 UP 主及其近期投稿
        #[arg(long)]
        author: bool,
        #[arg(long, default_value_t = 1)]
        page: u32,
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        auth: Auth,
    },
    /// 查看当前账号的收藏夹，或其中一页视频
    Favorites {
        /// 收藏夹数字编号
        #[arg(long)]
        folder: Option<u64>,
        #[arg(long, default_value_t = 1)]
        page: u32,
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        auth: Auth,
    },
    /// 解析链接，查看分集、可用画质和权限要求
    Info {
        url: String,
        #[arg(long)]
        page: Option<usize>,
        #[command(flatten)]
        auth: Auth,
        /// 以 JSON 输出
        #[arg(long)]
        json: bool,
    },
    /// 下载播放页或编号指向的内容，可传入多个链接
    #[command(visible_alias = "get")]
    Download(Box<Download>),
    /// 启动本地 MCP 标准输入输出服务
    Mcp {
        /// 所有任务的保存根目录
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// 强制所有任务仅走 IPv6
        #[arg(long)]
        ipv6_only: bool,
        /// 允许 MCP 使用已保存的登录
        #[arg(long)]
        use_saved: bool,
        /// 登录方式，terminal 要求可用的独立交互终端
        #[arg(long, value_enum, default_value = "window")]
        auth: AuthMode,
    },
    /// 检查媒体工具是否可用
    Doctor,
}

#[derive(Clone, Copy, ValueEnum)]
enum AuthMode {
    Window,
    Terminal,
    Disabled,
}

#[derive(Args)]
struct Auth {
    /// 只用 IPv6 连接，关闭代理和 IPv4 回退
    #[arg(long)]
    ipv6_only: bool,
    /// 使用已保存的 B 站登录
    #[arg(long, group = "auth")]
    use_saved: bool,
    /// 在独立窗口扫码或登录
    #[arg(long, group = "auth")]
    login: bool,
    /// 在终端隐藏输入一次 SESSDATA
    #[arg(long, group = "auth")]
    ask_sessdata: bool,
    /// 从管道读取一行 SESSDATA，不接受命令行明文
    #[arg(long, group = "auth")]
    sessdata_stdin: bool,
}

impl Auth {
    fn session(&self) -> Result<Option<Arc<Session>>> {
        if self.use_saved {
            return Ok(Some(
                Session::restore(self.ipv6_only)?
                    .context("请先运行 biliskiff login 或在应用内勾选记住登录")?,
            ));
        }
        if self.login {
            return desktop::login(self.ipv6_only).map(Some);
        }
        let input = if self.ask_sessdata {
            Zeroizing::new(
                rpassword::prompt_password("SESSDATA（输入隐藏） ").context("需要交互终端")?,
            )
        } else if self.sessdata_stdin {
            ensure!(
                !io::stdin().is_terminal(),
                "请用 --ask-sessdata 隐藏输入，或通过管道传入一行"
            );
            let mut secret = Zeroizing::new(String::new());
            io::stdin()
                .lock()
                .take(2100)
                .read_line(&mut secret)
                .context("不能读取本次授权")?;
            ensure!(secret.len() < 2100, "输入过长");
            secret
        } else {
            return Ok(None);
        };
        Ok(Some(Session::validate(&input, self.ipv6_only)?))
    }
}

#[derive(Args)]
struct Download {
    /// 播放页、短链接或 BV、av、ep、ss、ml 编号
    #[arg(required=true,num_args=1..)]
    urls: Vec<String>,
    #[command(flatten)]
    auth: Auth,
    /// 保存目录，默认系统下载目录下的 BiliSkiff
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// 页码或分集序号，例 1,3-5 或 all
    #[arg(short, long, conflicts_with = "count")]
    pages: Option<String>,
    /// 从链接指定的分集连续下载几集
    #[arg(short, long, default_value_t = 1)]
    count: usize,
    /// best、lowest、360、480、720、720p60、1080、1080+、1080p60、2160
    #[arg(short, long, default_value = "best")]
    quality: String,
    /// auto、avc 或 hevc
    #[arg(long, default_value = "auto")]
    codec: String,
    /// 音质 auto、best 或 lowest
    #[arg(long, default_value = "auto")]
    audio: String,
    /// 输出完整视频、仅音频或无声视频
    #[arg(long,default_value="video",value_parser=["video","audio","silent"])]
    mode: String,
    /// 并发分片数，1 到 8
    #[arg(short = 'j', long, default_value_t = 4)]
    threads: u8,
    /// 全部下载线程合计限速，单位 KiB/s，0 表示不限速
    #[arg(long, default_value_t = 0)]
    limit_kib: u32,
    /// 文件名模板，支持 {title} {part} {author} {page} {id} {quality}
    #[arg(long,default_value=DEFAULT_PATTERN)]
    pattern: String,
    /// 同时保存原始封面
    #[arg(long)]
    cover: bool,
    /// 下载字幕，可选 srt、ass、txt 或 json
    #[arg(long)]
    subtitle: Option<String>,
    /// 指定字幕语言，如 zh-Hans
    #[arg(long, requires = "subtitle")]
    language: Option<String>,
    /// 保存 XML 弹幕
    #[arg(long)]
    danmaku: bool,
    /// 保存媒体库 NFO 文件
    #[arg(long)]
    nfo: bool,
    /// 以 JSON 输出结果
    #[arg(long)]
    json: bool,
}

fn show_progress(p: &Update, last: &mut Instant) {
    if last.elapsed() < Duration::from_millis(300) {
        return;
    }
    *last = Instant::now();
    let label = match p.stage {
        "video" => "下载视频",
        "audio" => "下载音频",
        "merge" => "合并",
        "verify" => "校验",
        "extras" => "保存附加文件",
        _ => "解析",
    };
    let percent = p
        .total
        .filter(|n| *n > 0)
        .map(|n| format!("{:5.1}%", p.done as f64 * 100. / n as f64))
        .unwrap_or_default();
    eprint!(
        "\r\x1b[2K[{}/{}] {label} {percent}  {}  {}",
        p.index,
        p.count,
        p.format,
        p.title.chars().take(45).collect::<String>()
    );
    let _ = io::stderr().flush();
}

fn run_download(d: Download) -> Result<()> {
    let root = d.output.unwrap_or_else(download::default_directory);
    let base = Request {
        pages: d.pages,
        count: d.count,
        mode: match d.mode.as_str() {
            "audio" => Mode::Audio,
            "silent" => Mode::Silent,
            _ => Mode::Video,
        },
        codec: d.codec,
        quality: d.quality,
        audio: d.audio,
        ipv6_only: d.auth.ipv6_only,
        threads: d.threads,
        limit_kib: d.limit_kib,
        pattern: d.pattern,
        extras: Extras {
            cover: d.cover,
            subtitle: d.subtitle,
            language: d.language,
            danmaku: d.danmaku,
            nfo: d.nfo,
        },
        ..Default::default()
    };
    let requests = d
        .urls
        .into_iter()
        .map(|url| Request {
            url,
            ..base.clone()
        })
        .collect::<Vec<_>>();
    for request in &requests {
        request.validate()?
    }
    transfer::check_tools()?;
    let session = d.auth.session()?;
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = cancel.clone();
    ctrlc::set_handler(move || stop.store(true, Ordering::Release)).context("无法启用中断处理")?;
    let mut out = Outcome::default();
    let mut errors = Vec::new();
    let show = io::stderr().is_terminal() && !d.json;
    let mut last = Instant::now() - Duration::from_secs(1);
    for (i, request) in requests.iter().enumerate() {
        let res = download::run(request, &root, session.as_deref(), &cancel, &mut out, |p| {
            if show {
                show_progress(p, &mut last)
            }
        });
        if show {
            eprint!("\r\x1b[2K")
        }
        if let Err(e) = res {
            let hint = if e.is::<biliskiff::api::LoginNeeded>() {
                "。可添加 --login 或 --ask-sessdata"
            } else {
                ""
            };
            errors.push(format!("第 {} 条链接，{e}{hint}", i + 1));
        }
        if cancel.load(Ordering::Acquire) {
            break;
        }
    }
    if d.json {
        let mut o = serde_json::to_value(&out)?;
        o["errors"] = serde_json::json!(errors);
        println!("{}", serde_json::to_string_pretty(&o)?);
    } else {
        for file in &out.saved {
            println!("已保存  {}", file.display())
        }
        for file in &out.skipped {
            println!("已校验并跳过  {}", file.display())
        }
        for file in &out.extras {
            println!("附加文件  {}", file.display())
        }
        for warning in &out.warnings {
            eprintln!("提示  {warning}")
        }
    }
    if !errors.is_empty() {
        bail!("{}", errors.join("\n"))
    }
    Ok(())
}

fn browse(query: Query, auth: Auth, json: bool) -> Result<()> {
    let session = auth.session()?;
    if matches!(query.kind, Kind::Folders | Kind::Favorites) && session.is_none() {
        bail!("查看收藏夹请添加 --use-saved 或 --login")
    }
    let page = Api::new(auth.ipv6_only)?.browse(&query, session.as_deref())?;
    if json {
        println!("{}", serde_json::to_string_pretty(&page)?);
    } else {
        let print_video = |v: &biliskiff::library::Video| {
            println!(
                "  {}  {}  {}",
                v.url.as_deref().unwrap_or("不可用"),
                v.author,
                v.title
            );
        };
        for f in &page.folders {
            println!("ml{}  {}  {} 项", f.id, f.title, f.count)
        }
        for a in &page.authors {
            println!("{}  {} 个投稿  {} 位粉丝", a.name, a.count, a.followers);
            for v in &a.recent {
                print_video(v)
            }
        }
        for v in &page.videos {
            print_video(v)
        }
        println!("第 {} 页，共 {} 项", page.page, page.total);
    }
    Ok(())
}

fn run() -> Result<()> {
    match Cli::parse().command.unwrap_or(Command::Gui) {
        Command::Gui => desktop::show(),
        Command::Login {
            ipv6_only,
            ask_sessdata,
        } => {
            let session = if ask_sessdata {
                let value = Zeroizing::new(
                    rpassword::prompt_password("SESSDATA（输入隐藏） ").context("需要交互终端")?,
                );
                Session::validate(&value, ipv6_only)?
            } else {
                desktop::login(ipv6_only)?
            };
            session.remember()?;
            println!("已保存 B 站登录");
            Ok(())
        }
        Command::Logout => {
            Session::forget()?;
            println!("已删除保存的登录");
            Ok(())
        }
        Command::Search {
            keyword,
            author,
            page,
            auth,
            json,
        } => browse(
            Query {
                keyword,
                kind: if author { Kind::Authors } else { Kind::Videos },
                page,
                folder: 0,
            },
            auth,
            json,
        ),
        Command::Favorites {
            folder,
            page,
            auth,
            json,
        } => browse(
            Query {
                keyword: String::new(),
                kind: if folder.is_some() {
                    Kind::Favorites
                } else {
                    Kind::Folders
                },
                page,
                folder: folder.unwrap_or_default(),
            },
            auth,
            json,
        ),
        Command::Doctor => {
            transfer::check_tools()?;
            println!(
                "BiliSkiff {} · FFmpeg、FFprobe 可用",
                env!("CARGO_PKG_VERSION")
            );
            Ok(())
        }
        Command::Info {
            url,
            page,
            auth,
            json,
        } => {
            biliskiff::link::parse(&url)?;
            let session = auth.session()?;
            let p = download::inspect(&url, page, auth.ipv6_only, session.as_deref())?;
            if json {
                println!("{}", serde_json::to_string_pretty(&p)?)
            } else {
                println!("{}  {}", p.catalog.title, p.catalog.author);
                for e in &p.catalog.entries {
                    let mark = if e.page == p.catalog.selected {
                        ">"
                    } else {
                        " "
                    };
                    let seconds = e.duration_ms / 1000;
                    println!(
                        "{mark} {:>3}  {:02}:{:02}  {}  {}",
                        e.page,
                        seconds / 60,
                        seconds % 60,
                        e.title,
                        e.badge
                    );
                }
                for f in &p.formats {
                    println!(
                        "{}  {}  {}×{}  {} kbps",
                        f.quality,
                        f.codec,
                        f.width,
                        f.height,
                        f.video_bps / 1000
                    )
                }
                if let Some(n) = p.notice {
                    println!("{n}")
                }
            }
            Ok(())
        }
        Command::Download(d) => run_download(*d),
        Command::Mcp {
            output,
            ipv6_only,
            use_saved,
            auth,
        } => {
            let out = output.unwrap_or_else(download::default_directory);
            let queue = Queue::default();
            if use_saved {
                let vault = queue.vault.clone();
                if let Some(id) = vault.begin() {
                    std::thread::spawn(move || {
                        let loaded =
                            Session::restore(ipv6_only).and_then(|s| s.context("没有保存的登录"));
                        vault.finish(id, loaded)
                    });
                }
            }
            match auth {
                AuthMode::Window => desktop::mcp_with_login(queue, out, ipv6_only),
                AuthMode::Terminal => {
                    let callback = mcp::terminal_login(queue.vault.clone(), ipv6_only);
                    mcp::serve(queue, out, ipv6_only, Some(callback))
                }
                AuthMode::Disabled => mcp::serve(queue, out, ipv6_only, None),
            }
        }
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("错误  {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;
    #[test]
    fn cli_is_consistent() {
        Cli::command().debug_assert()
    }
    #[test]
    fn flags_do_not_take_secrets() {
        assert!(
            Cli::try_parse_from(["biliskiff", "download", "av4", "--ask-sessdata", "--login"])
                .is_err()
        );
        assert!(
            Cli::try_parse_from(["biliskiff", "download", "av4", "--sessdata", "plaintext"])
                .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "biliskiff",
                "download",
                "av4",
                "--pages",
                "2,5",
                "--ipv6-only"
            ])
            .is_ok()
        );
    }
}
