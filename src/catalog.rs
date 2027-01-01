use crate::{api::LoginNeeded, auth::Session, link::valid_bv};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Clone, Debug, Serialize)]
pub struct Catalog {
    pub title: String,
    pub author: String,
    pub selected: usize,
    pub entries: Vec<Entry>,
    #[serde(skip)]
    pub cover_url: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Entry {
    pub page: usize,
    pub title: String,
    pub bvid: String,
    pub cid: u64,
    pub ep_id: Option<u64>,
    pub duration_ms: u64,
    pub badge: String,
    pub vip: bool,
    pub restricted: bool,
    #[serde(skip)]
    pub cover_url: String,
}

impl Entry {
    pub fn access(&self, session: Option<&Session>) -> Result<()> {
        ensure!(
            !self.restricted,
            "该视频未开放下载、存在地区限制或包含受保护的内容"
        );
        if self.vip {
            let session = session.ok_or(LoginNeeded)?;
            ensure!(session.vip, "该分集需要有效的大会员下载权限");
        }
        Ok(())
    }
    pub fn id(&self) -> String {
        if let Some(ep) = self.ep_id {
            format!("ep{ep}")
        } else {
            format!("{}-P{}", self.bvid, self.page)
        }
    }
}

pub fn clean_text(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() && !matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
        .take(300)
        .collect::<String>()
        .trim()
        .to_string()
}

fn text(field: &Value) -> String {
    clean_text(field.as_str().unwrap_or_default())
}

fn id(field: &Value) -> Result<u64> {
    field
        .as_u64()
        .filter(|n| *n > 0)
        .context("视频缺少资源编号")
}

pub fn parse_video(data: &Value, page: usize) -> Result<Catalog> {
    ensure!(
        data["rights"]["is_stein_gate"] != 1,
        "互动视频包含分支，暂不支持下载"
    );
    ensure!(
        data["redirect_url"].as_str().is_none_or(str::is_empty),
        "请使用该视频的番剧播放页链接"
    );
    let bvid = text(&data["bvid"]);
    ensure!(valid_bv(&bvid), "没有获得正确的 BV 编号");
    let title = text(&data["title"]);
    let cover_url = text(&data["pic"]);
    let pages = data["pages"].as_array().context("没有找到分 P 列表")?;
    ensure!(
        (1..=pages.len()).contains(&page),
        "分 P 编号超出范围，共 {} P",
        pages.len()
    );
    let entries = pages
        .iter()
        .enumerate()
        .map(|(i, p)| {
            Ok(Entry {
                page: i + 1,
                title: text(&p["part"]),
                bvid: bvid.clone(),
                cid: id(&p["cid"])?,
                ep_id: None,
                duration_ms: p["duration"].as_u64().unwrap_or(0).saturating_mul(1000),
                badge: String::new(),
                vip: false,
                restricted: data["rights"]["download"] == 0
                    || data["rights"]["ugc_pay_preview"] == 1,
                cover_url: cover_url.clone(),
            })
        })
        .collect::<Result<_>>()?;
    Ok(Catalog {
        title,
        author: text(&data["owner"]["name"]),
        selected: page,
        entries,
        cover_url,
    })
}

pub fn parse_season(data: &Value, requested: Option<u64>) -> Result<Catalog> {
    let episodes = data["episodes"].as_array().context("没有找到正片列表")?;
    ensure!(!episodes.is_empty(), "当前番剧没有可用分集");
    let selected = match requested {
        Some(ep) => {
            episodes
                .iter()
                .position(|e| e["id"] == ep)
                .context("所选分集不在本季的正片列表中")?
                + 1
        }
        None => 1,
    };
    let cover_url = text(&data["cover"]);
    let entries = episodes
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let label = text(&e["title"]);
            let label = if label.parse::<usize>().is_ok() {
                format!("第 {label} 集")
            } else {
                label
            };
            let title = format!("{label} {}", text(&e["long_title"]))
                .trim()
                .to_owned();
            let mut cover = text(&e["cover"]);
            if cover.is_empty() {
                cover.clone_from(&cover_url)
            }
            let badge = text(&e["badge"]);
            let vip = data["rights"]["only_vip_download"] == 1
                || badge.contains("会员")
                || e["status"] == 13;
            Ok(Entry {
                page: i + 1,
                title,
                bvid: text(&e["bvid"]),
                cid: e["cid"].as_u64().unwrap_or(0),
                ep_id: Some(id(&e["id"])?),
                duration_ms: e["duration"].as_u64().unwrap_or(0),
                badge,
                vip,
                restricted: data["rights"]["allow_download"] == 0
                    || e["rights"]["allow_download"] == 0
                    || e["rights"]["area_limit"] == 1
                    || e["is_preview"] == 1
                    || e["is_preview"] == true
                    || e["is_drm"] == true
                    || e["cid"].as_u64().unwrap_or(0) == 0,
                cover_url: cover,
            })
        })
        .collect::<Result<_>>()?;
    Ok(Catalog {
        title: text(&data["title"]),
        author: text(&data["up_info"]["uname"]),
        selected,
        entries,
        cover_url,
    })
}

/// Page numbers always refer to the displayed order. Episode IDs need not be consecutive.
pub fn selection(catalog: &Catalog, pages: Option<&str>, count: usize) -> Result<Vec<usize>> {
    let total = catalog.entries.len();
    if let Some(pages) = pages {
        ensure!(count == 1, "分集列表与连续集数只能选一项");
        if pages == "all" {
            return Ok((1..=total).collect());
        }
        let mut items = BTreeSet::new();
        let read = |s: &str| -> Result<usize> {
            let n = s
                .trim()
                .parse::<usize>()
                .context("分集格式应为 1,3-5 或 all")?;
            ensure!((1..=total).contains(&n), "分集编号须在 1 到 {total} 之间");
            Ok(n)
        };
        for term in pages.split(',') {
            match term.split_once('-') {
                Some((a, b)) => {
                    let (a, b) = (read(a)?, read(b)?);
                    ensure!(a <= b, "分集范围应从小到大");
                    items.extend(a..=b);
                }
                None => {
                    items.insert(read(term)?);
                }
            }
        }
        return Ok(items.into_iter().collect());
    }
    if !(1..=total - catalog.selected + 1).contains(&count) {
        bail!("连续集数超出剩余范围")
    }
    Ok((catalog.selected..catalog.selected + count).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn season() -> Value {
        json!({"title":"演示","episodes":[{"id":42,"title":"1","cid":3},{"id":98,"title":"2","cid":4},{"id":218,"title":"3","cid":5}]})
    }
    #[test]
    fn selection_uses_exact_episode_order() {
        let c = parse_season(&season(), Some(98)).unwrap();
        let pages = selection(&c, None, 2).unwrap();
        assert_eq!(pages, vec![2, 3]);
        assert_eq!(c.entries[pages[1] - 1].id(), "ep218");
        assert!(parse_season(&season(), Some(43)).is_err());
        assert_eq!(selection(&c, Some("2,1-2,3"), 1).unwrap(), vec![1, 2, 3]);
        for input in ["", "0", "3-1", "1-999999999", "2,", "all,2"] {
            assert!(selection(&c, Some(input), 1).is_err());
        }
        assert!(selection(&c, None, usize::MAX).is_err());
    }
    #[test]
    fn permission_checks_precede_stream_requests() {
        let mut data = season();
        data["rights"] = json!({"only_vip_download":1});
        data["episodes"][2]["rights"] = json!({"allow_download":0});
        let c = parse_season(&data, None).unwrap();
        assert!(c.entries[0].access(None).unwrap_err().is::<LoginNeeded>());
        assert!(!c.entries[2].access(None).unwrap_err().is::<LoginNeeded>());
    }
    #[test]
    fn video_uses_correct_cid_and_duration() {
        let data = json!({"bvid":"BV1UT4y1Q7GV","pages":[{"cid":54,"duration":4},{"cid":77,"duration":72}]});
        let c = parse_video(&data, 2).unwrap();
        assert_eq!(c.entries[1].cid, 77);
        assert_eq!(c.entries[1].duration_ms, 72000);
        assert!(parse_video(&data, 3).is_err());
    }
}
