use crate::{
    api::Api,
    auth::Session,
    catalog::{self, Catalog, Entry},
    extras::{self, Details, Extras},
    link,
    streams::{Choice, Format},
    transfer::{self, Mode, Options, Progress},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

pub const DEFAULT_PATTERN: &str = "{title} - {part} [{id}] [{quality}]";

#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Request {
    pub url: String,
    pub pages: Option<String>,
    pub count: usize,
    pub quality: String,
    pub codec: String,
    pub audio: String,
    pub mode: Mode,
    pub threads: u8,
    pub limit_kib: u32,
    pub ipv6_only: bool,
    pub pattern: String,
    pub extras: Extras,
}

impl Default for Request {
    fn default() -> Self {
        let choice = Choice::default();
        Self {
            url: String::new(),
            pages: None,
            count: 1,
            quality: choice.quality,
            codec: choice.codec,
            audio: choice.audio,
            mode: Mode::Video,
            threads: 4,
            limit_kib: 0,
            ipv6_only: false,
            pattern: DEFAULT_PATTERN.into(),
            extras: Extras::default(),
        }
    }
}

impl Request {
    pub fn choice(&self) -> Choice {
        Choice {
            quality: self.quality.clone(),
            codec: self.codec.clone(),
            audio: self.audio.clone(),
        }
    }
    pub fn validate(&self) -> Result<()> {
        if matches!(link::parse(&self.url)?, link::Link::Favorites(_)) {
            ensure!(
                self.pages.is_none() && self.count == 1,
                "整夹下载按收藏顺序进行，指定分集请使用视频链接"
            )
        }
        ensure!(
            self.count > 0 && self.pages.as_ref().is_none_or(|p| p.len() <= 8192),
            "分集数量或列表无效"
        );
        ensure!(
            (1..=8).contains(&self.threads),
            "并发线程数应在 1 到 8 之间"
        );
        ensure!(
            self.limit_kib <= 1024 * 1024,
            "限速最高为 1 GiB/s，填 0 表示不限速"
        );
        self.choice().validate()?;
        ensure!(
            self.extras
                .subtitle
                .as_ref()
                .is_none_or(|s| matches!(s.as_str(), "srt" | "ass" | "txt" | "json")),
            "字幕格式应为 srt、ass、txt 或 json"
        );
        ensure!(
            self.extras.language.as_ref().is_none_or(|s| s.len() <= 36
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))),
            "字幕语言代码无效"
        );
        ensure!(
            !self.pattern.trim().is_empty()
                && self.pattern.len() <= 256
                && !self.pattern.contains(['/', '\\', ':'])
                && !self.pattern.contains(".."),
            "命名模板不能包含路径或 .."
        );
        let mut plain = self.pattern.clone();
        for key in ["title", "part", "author", "page", "id", "quality"] {
            plain = plain.replace(&format!("{{{key}}}"), "")
        }
        ensure!(
            !plain.contains(['{', '}']),
            "未知命名字段，请使用 {DEFAULT_PATTERN}"
        );
        Ok(())
    }
}

pub fn default_directory() -> PathBuf {
    dirs::download_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("BiliSkiff")
}

pub fn prepare_directory(path: &Path) -> Result<PathBuf> {
    ensure!(!path.as_os_str().is_empty(), "请选择保存目录");
    let absolute = std::path::absolute(path).context("无法读取保存目录")?;
    fs::create_dir_all(&absolute).context("无法创建保存目录，请检查写入权限")?;
    ensure!(absolute.is_dir(), "保存路径不是文件夹");
    Ok(absolute)
}

fn truncate(s: &str, n: usize) -> &str {
    &s[..s.floor_char_boundary(n.min(s.len()))]
}

fn safe_filename(s: &str) -> String {
    let safe: String = s
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let mut s = safe.trim_matches([' ', '.']).to_owned();
    let base = s
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    if s.is_empty() {
        s.push_str("video")
    }
    if matches!(
        base.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$" | "CONOUT$" | "CONIN$"
    ) || ["COM", "LPT"].iter().any(|p| {
        base.strip_prefix(p)
            .is_some_and(|s| s.chars().count() == 1 && "0123456789¹²³".contains(s))
    }) {
        s.insert(0, '_')
    }
    s
}

fn filename(c: &Catalog, e: &Entry, r: &Request, resolution: &str) -> String {
    let page = format!("{:02}", e.page);
    let id = e.id();
    let part = if e.title == c.title { "" } else { &e.title };
    // Substitute in one pass so metadata can never create a new template field.
    let mut name = String::new();
    for token in r.pattern.split_inclusive('}') {
        if let Some((before, key)) = token.rsplit_once('{') {
            name.push_str(before);
            name.push_str(match key {
                "title}" => &c.title,
                "id}" => &id,
                "part}" => part,
                "author}" => &c.author,
                "page}" => &page,
                "quality}" => resolution,
                _ => "",
            })
        } else {
            name.push_str(token)
        }
    }
    if r.pattern == DEFAULT_PATTERN && part.is_empty() {
        name = format!("{} [{id}] [{resolution}]", c.title)
    }
    let mut name = safe_filename(&name);
    if name.len() > 175 {
        name = format!("{} [{id}] [{resolution}]", truncate(&name, 130).trim_end());
    } else if c.entries.len() > 1 && !r.pattern.contains("{id}") && !r.pattern.contains("{page}") {
        name.push_str(&format!(" [{id}]"));
    }
    match r.mode {
        Mode::Video => format!("{name}.mp4"),
        Mode::Audio => format!("{name}.m4a"),
        Mode::Silent => format!("{name}.silent.mp4"),
    }
}

#[derive(Clone, Serialize)]
pub struct Preview {
    pub catalog: Catalog,
    pub formats: Vec<Format>,
    pub needs_login: bool,
    pub notice: Option<String>,
}

pub fn inspect(
    url: &str,
    page: Option<usize>,
    ipv6_only: bool,
    session: Option<&Session>,
) -> Result<Preview> {
    let api = Api::new(ipv6_only)?;
    let mut catalog = api.catalog(url, session)?;
    if let Some(page) = page {
        ensure!(
            (1..=catalog.entries.len()).contains(&page),
            "分集编号超出范围"
        );
        catalog.selected = page;
    }
    let e = &catalog.entries[catalog.selected - 1];
    let (formats, needs_login, notice) = match api.streams(e, session) {
        Ok(s) => (s.formats(), false, None),
        Err(err) => (
            vec![],
            err.is::<crate::api::LoginNeeded>(),
            Some(err.to_string()),
        ),
    };
    Ok(Preview {
        catalog,
        formats,
        needs_login,
        notice,
    })
}

#[derive(Clone, Serialize, Default)]
pub struct Outcome {
    pub saved: Vec<PathBuf>,
    pub skipped: Vec<PathBuf>,
    pub extras: Vec<PathBuf>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Default, Serialize)]
pub struct Update {
    pub stage: &'static str,
    pub title: String,
    pub index: usize,
    pub count: usize,
    pub done: u64,
    pub total: Option<u64>,
    pub format: String,
}

fn check(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        bail!("已取消")
    }
    Ok(())
}

enum Plan {
    Episodes(Catalog, Vec<usize>),
    Favorites(Vec<String>),
}

fn run_batch(
    count: usize,
    cancel: &AtomicBool,
    outcome: &mut Outcome,
    mut run_one: impl FnMut(usize, &mut Outcome) -> Result<()>,
) -> Result<()> {
    let mut failed = 0;
    for i in 0..count {
        check(cancel)?;
        if let Err(e) = run_one(i, outcome) {
            check(cancel)?;
            if count == 1 || e.is::<crate::api::Backoff>() || e.is::<crate::api::LoginNeeded>() {
                return Err(e);
            }
            failed += 1;
            outcome
                .warnings
                .push(format!("第 {} 项下载失败，{e}", i + 1));
        }
    }
    ensure!(failed == 0, "共 {count} 项，{failed} 项失败");
    Ok(())
}

pub fn run(
    request: &Request,
    root: &Path,
    session: Option<&Session>,
    cancel: &AtomicBool,
    outcome: &mut Outcome,
    mut report: impl FnMut(&Update),
) -> Result<()> {
    request.validate()?;
    check(cancel)?;
    let mut update = Update {
        stage: "resolve",
        ..Default::default()
    };
    report(&update);
    let api = Api::new(request.ipv6_only)?;
    let plan = match link::parse(&request.url)? {
        link::Link::Favorites(id) => {
            let s = session.ok_or(crate::api::LoginNeeded)?;
            let folder = api.own_folder(s, id)?;
            let mut urls = Vec::new();
            let mut seen = std::collections::HashSet::new();
            let mut unavailable = 0;
            let mut page = 1;
            loop {
                check(cancel)?;
                update.title = format!("{} · 读取第 {page} 页", folder.title);
                report(&update);
                let data = api.favorite_page(s, &folder, page)?;
                for v in data.videos {
                    if let Some(url) = v.url {
                        if seen.insert(url.clone()) {
                            urls.push(url);
                        }
                    } else {
                        unavailable += 1;
                    }
                }
                if !data.more {
                    break;
                }
                ensure!(page < 10000, "收藏夹页数超出范围");
                page += 1;
            }
            if unavailable > 0 {
                outcome
                    .warnings
                    .push(format!("已跳过 {unavailable} 项失效或非视频内容"))
            }
            ensure!(!urls.is_empty(), "收藏夹中没有可下载的视频");
            Plan::Favorites(urls)
        }
        _ => {
            let c = api.catalog(&request.url, session)?;
            let pages = catalog::selection(&c, request.pages.as_deref(), request.count)?;
            Plan::Episodes(c, pages)
        }
    };
    let options = Options {
        ipv6_only: request.ipv6_only,
        threads: request.threads,
        mode: request.mode,
        limit_kib: request.limit_kib,
    };
    let folder = prepare_directory(root)?;
    let choice = request.choice();
    update.count = match &plan {
        Plan::Episodes(_, pages) => pages.len(),
        Plan::Favorites(urls) => urls.len(),
    };
    let mut sidecars = extras::Batch::default();
    run_batch(update.count, cancel, outcome, |i, outcome| {
        let current;
        let (c, page) = match &plan {
            Plan::Episodes(c, pages) => (c, pages[i]),
            Plan::Favorites(urls) => {
                update = Update {
                    stage: "resolve",
                    title: urls[i].clone(),
                    index: i + 1,
                    count: urls.len(),
                    ..Default::default()
                };
                report(&update);
                current = api.catalog(&urls[i], session)?;
                (&current, current.selected)
            }
        };
        let e = &c.entries[page - 1];
        update.index = i + 1;
        update.stage = "resolve";
        update.title = if e.title.is_empty() || e.title == c.title {
            c.title.clone()
        } else {
            format!("{} · {}", c.title, e.title)
        };
        update.done = 0;
        update.total = None;
        update.format.clear();
        report(&update);
        let streams = api.streams(e, session)?;
        let selected = streams.select(
            &choice,
            options.mode == Mode::Silent,
            options.mode == Mode::Audio,
        )?;
        update.format = if request.mode == Mode::Audio {
            if selected.audio_bps > 0 {
                format!("AAC {} kbps", selected.audio_bps / 1000)
            } else {
                "M4A".into()
            }
        } else {
            format!(
                "{} · {}",
                selected.format.quality,
                selected.format.codec.to_uppercase()
            )
        };
        let quality = if request.mode == Mode::Audio {
            update.format.clone()
        } else {
            let mut label = format!(
                "{} {}",
                selected.format.quality,
                selected.format.codec.to_uppercase()
            );
            if request.mode == Mode::Video && selected.audio_bps > 0 {
                label.push_str(&format!(" {}k", selected.audio_bps / 1000));
            }
            label
        };
        let dest = folder.join(filename(c, e, request, &quality));
        let mut progress = |p: Progress| {
            update.stage = p.stage;
            update.done = p.done;
            update.total = p.total;
            report(&update)
        };
        check(cancel)?;
        match fs::symlink_metadata(&dest) {
            Ok(info) => {
                ensure!(
                    info.file_type().is_file(),
                    "同名路径不是普通文件，请更换保存目录"
                );
                transfer::verify_existing(
                    &dest,
                    request.mode,
                    selected.media.duration_ms,
                    cancel,
                    &mut progress,
                )
                .context("已有同名文件未通过完整性检查，请移走该文件或修改命名模板")?;
                outcome.skipped.push(dest.clone());
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                transfer::save(&selected.media, &dest, &options, cancel, &mut progress)?;
                outcome.saved.push(dest.clone());
            }
            Err(_) => bail!("无法检查同名文件，请核对目录权限"),
        }
        check(cancel)?;
        let extras = &request.extras;
        if extras.cover || extras.danmaku || extras.subtitle.is_some() || extras.nfo {
            update.stage = "extras";
            update.done = 0;
            update.total = None;
            report(&update);
            let details = Details {
                bvid: &e.bvid,
                cid: e.cid,
                title: &c.title,
                part: &e.title,
                author: &c.author,
                cover_url: &e.cover_url,
                duration_ms: e.duration_ms,
                page: e.page,
                ep_id: e.ep_id,
            };
            let files = sidecars.save(&api, session, &details, extras, &dest, cancel);
            outcome.extras.extend(files.paths);
            outcome.warnings.extend(files.warnings);
        }
        check(cancel)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn batch_continues_past_one_bad_item_but_stops_for_login_or_backoff() {
        let mut out = Outcome::default();
        let cancel = AtomicBool::default();
        let mut visited = Vec::new();
        let result = run_batch(4, &cancel, &mut out, |i, _| {
            visited.push(i);
            ensure!(i != 1, "失效视频");
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(visited, vec![0, 1, 2, 3]);
        assert_eq!(out.warnings.len(), 1);
        let login = run_batch(3, &cancel, &mut out, |i, _| {
            assert_eq!(i, 0);
            Err(crate::api::LoginNeeded.into())
        });
        assert!(login.unwrap_err().is::<crate::api::LoginNeeded>());
        let busy = run_batch(3, &cancel, &mut out, |i, _| {
            assert_eq!(i, 0);
            Err(crate::api::Backoff.into())
        });
        assert!(busy.unwrap_err().is::<crate::api::Backoff>());
    }

    #[test]
    fn windows_and_macos_names_are_safe() {
        for (raw, safe) in [
            ("../a/b:c?", "_a_b_c_"),
            ("CON.txt", "_CON.txt"),
            ("aux.", "_aux"),
            ("Lpt³", "_Lpt³"),
            ("...", "video"),
            ("中文 A", "中文 A"),
        ] {
            assert_eq!(safe_filename(raw), safe);
        }
        let mut req = Request {
            url: "av10".into(),
            ..Default::default()
        };
        for bad in ["../{title}", "d:\\tmp", "{bad}", "{title}/abc"] {
            req.pattern = bad.into();
            assert!(req.validate().is_err())
        }
    }
    #[test]
    fn metadata_does_not_change_template_or_directory() {
        let c = catalog::parse_video(
            &json!({"bvid":"BV1UT4y1Q7GV","title":"{page}/a:b",
            "pages":[{"cid":2,"part":"../hi"},{"cid":3,"part":"P2"}]}),
            1,
        )
        .unwrap();
        let mut req = Request {
            pattern: "{title} {part}".into(),
            ..Default::default()
        };
        let a = filename(&c, &c.entries[0], &req, "720");
        assert_eq!(Path::new(&a).components().count(), 1);
        assert!(a.starts_with("{page}"));
        assert!(a.contains("P1"));
        req.mode = Mode::Silent;
        assert!(filename(&c, &c.entries[0], &req, "720").ends_with(".silent.mp4"));
    }
}
