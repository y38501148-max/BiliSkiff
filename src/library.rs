//! Public search and the signed-in user's own video favorites.
use crate::{
    api::{Api, LoginNeeded},
    auth::Session,
    catalog::clean_text,
    link::valid_bv,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Deserialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Videos,
    Authors,
    Folders,
    Favorites,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Query {
    pub kind: Kind,
    #[serde(default)]
    pub keyword: String,
    #[serde(default)]
    pub folder: u64,
    pub page: u32,
}

#[derive(Clone, Serialize)]
pub struct Video {
    pub title: String,
    pub author: String,
    pub url: Option<String>,
    pub duration_ms: u64,
    #[serde(skip)]
    pub cover: String,
}

#[derive(Serialize)]
pub struct Author {
    pub name: String,
    pub followers: u64,
    pub count: u64,
    pub recent: Vec<Video>,
}

#[derive(Clone, Serialize)]
pub struct Folder {
    pub id: u64,
    pub title: String,
    pub count: u64,
}

#[derive(Default, Serialize)]
pub struct Page {
    pub page: u32,
    pub total: u64,
    pub more: bool,
    pub videos: Vec<Video>,
    pub authors: Vec<Author>,
    pub folders: Vec<Folder>,
}

fn number(v: &Value) -> u64 {
    v.as_u64()
        .or_else(|| v.as_str()?.parse().ok())
        .unwrap_or_default()
}

fn plain(v: &Value) -> String {
    let text = v.as_str().unwrap_or_default();
    clean_text(
        &text
            .replace("<em class=\"keyword\">", "")
            .replace("<em class='keyword'>", "")
            .replace("</em>", "")
            .replace("&quot;", "\"")
            .replace("&#39;", "'")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&"),
    )
}

fn duration(v: &Value) -> u64 {
    if let Some(s) = v.as_str() {
        s.split(':')
            .try_fold(0u64, |n, x| {
                n.checked_mul(60)?.checked_add(x.parse::<u64>().ok()?)
            })
            .unwrap_or_default()
            .saturating_mul(1000)
    } else {
        number(v).saturating_mul(1000)
    }
}

fn video(row: &Value, favorite: bool) -> Video {
    let title = plain(&row["title"]);
    let bvid = row["bvid"]
        .as_str()
        .or_else(|| row["bv_id"].as_str())
        .unwrap_or_default();
    let aid = number(&row[if favorite { "id" } else { "aid" }]);
    let valid = !favorite
        || (number(&row["type"]) == 2
            && number(&row["attr"]) != 9
            && !matches!(title.as_str(), "已失效视频" | "该视频已失效"));
    let url = if !valid {
        None
    } else if valid_bv(bvid) {
        Some(bvid.to_owned())
    } else if aid > 0 {
        Some(format!("av{aid}"))
    } else {
        None
    };
    let cover = plain(&row[if favorite { "cover" } else { "pic" }]);
    Video {
        title,
        url,
        author: if favorite {
            plain(&row["upper"]["name"])
        } else {
            plain(&row["author"])
        },
        duration_ms: duration(&row["duration"]),
        cover: if cover.starts_with("//") {
            format!("https:{cover}")
        } else {
            cover
        },
    }
}

fn search_page(data: &Value, page: u32, authors: bool) -> Page {
    let mut out = Page {
        page,
        total: number(&data["numResults"]),
        more: u64::from(page) < number(&data["numPages"]),
        ..Default::default()
    };
    for row in data["result"].as_array().into_iter().flatten() {
        if authors {
            let name = plain(&row["uname"]);
            if name.is_empty() {
                continue;
            }
            let recent = row["res"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|r| {
                    let mut v = video(r, false);
                    v.author = name.clone();
                    v
                })
                .filter(|v| v.url.is_some())
                .collect();
            out.authors.push(Author {
                name,
                followers: number(&row["fans"]),
                count: number(&row["videos"]),
                recent,
            });
        } else {
            let item = video(row, false);
            if item.url.is_some() {
                out.videos.push(item)
            }
        }
    }
    out
}

fn parse_folders(data: &Value) -> Vec<Folder> {
    data["list"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| {
            let id = number(&f["id"]);
            (id > 0).then(|| Folder {
                id,
                title: plain(&f["title"]),
                count: number(&f["media_count"]),
            })
        })
        .collect()
}

fn favorite_page(data: &Value, page: u32) -> Page {
    let total = number(&data["info"]["media_count"]);
    let videos: Vec<_> = data["medias"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| video(v, true))
        .collect();
    let more = !videos.is_empty()
        && data["has_more"]
            .as_bool()
            .unwrap_or_else(|| u64::from(page) * 20 < total);
    Page {
        page,
        total,
        more,
        videos,
        ..Default::default()
    }
}

impl Api {
    pub fn folders(&self, session: &Session) -> Result<Vec<Folder>> {
        let data = self.api_json(
            "x/v3/fav/folder/created/list-all",
            &[("up_mid", &session.mid.to_string())],
            Some(session),
        )?;
        Ok(parse_folders(&data))
    }

    pub(crate) fn own_folder(&self, session: &Session, id: u64) -> Result<Folder> {
        self.folders(session)?
            .into_iter()
            .find(|f| f.id == id)
            .context("当前账号中没有这个收藏夹")
    }

    pub(crate) fn favorite_page(
        &self,
        session: &Session,
        folder: &Folder,
        page: u32,
    ) -> Result<Page> {
        let data = self.api_json(
            "x/v3/fav/resource/list",
            &[
                ("media_id", &folder.id.to_string()),
                ("pn", &page.to_string()),
                ("ps", "20"),
                ("platform", "web"),
                ("order", "mtime"),
                ("type", "0"),
                ("tid", "0"),
            ],
            Some(session),
        )?;
        ensure!(
            number(&data["info"]["id"]) == folder.id,
            "收藏夹信息已变化，请刷新"
        );
        Ok(favorite_page(&data, page))
    }

    pub fn browse(&self, q: &Query, session: Option<&Session>) -> Result<Page> {
        ensure!((1..=10000).contains(&q.page), "页码超出范围");
        match q.kind {
            Kind::Videos | Kind::Authors => {
                let keyword = q.keyword.trim();
                ensure!(
                    !keyword.is_empty()
                        && keyword.chars().count() <= 100
                        && !keyword.chars().any(char::is_control),
                    "搜索词应为 1 到 100 个字符"
                );
                ensure!(
                    !keyword.to_ascii_lowercase().contains("sessdata="),
                    "请在登录窗口输入登录信息"
                );
                let authors = q.kind == Kind::Authors;
                let data = self.api_json(
                    "x/web-interface/wbi/search/type",
                    &[
                        ("search_type", if authors { "bili_user" } else { "video" }),
                        ("keyword", keyword),
                        ("page", &q.page.to_string()),
                    ],
                    session,
                )?;
                Ok(search_page(&data, q.page, authors))
            }
            Kind::Folders => {
                let folders = self.folders(session.ok_or(LoginNeeded)?)?;
                Ok(Page {
                    page: 1,
                    total: folders.len() as u64,
                    folders,
                    ..Default::default()
                })
            }
            Kind::Favorites => {
                let s = session.ok_or(LoginNeeded)?;
                let folder = self.own_folder(s, q.folder)?;
                self.favorite_page(s, &folder, q.page)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn search_keeps_data_as_text_and_matches_recent_author_videos() {
        let row = json!({"title":"<em class=\"keyword\">春天</em> &amp; 海","bvid":"BV1UT4y1Q7GV","duration":"1:02:03","pic":"//i0.hdslb.com/bfs/a.png"});
        let p = search_page(
            &json!({"numResults":45,"numPages":3,"result":[row.clone()]}),
            1,
            false,
        );
        assert_eq!(p.videos[0].title, "春天 & 海");
        assert_eq!(p.videos[0].duration_ms, 3723000);
        assert!(p.more);
        assert!(!serde_json::to_string(&p).unwrap().contains("hdslb"));
        let p = search_page(
            &json!({"result":[{"uname":"某位作者","fans":800,"res":[row]}]}),
            1,
            true,
        );
        assert_eq!(p.authors[0].recent[0].author, "某位作者");
        assert_eq!(p.authors[0].recent[0].url.as_deref(), Some("BV1UT4y1Q7GV"));
    }
    #[test]
    fn favorites_only_offer_valid_video_ids() {
        let f = parse_folders(&json!({"list":[{"id":72,"title":"配乐","media_count":4},{"id":0}]}));
        assert_eq!(f.len(), 1);
        let p = favorite_page(
            &json!({"info":{"media_count":30},"has_more":true,"medias":[
                {"type":2,"title":"一","bvid":"BV1UT4y1Q7GV","upper":{"name":"作者"},"duration":65},
                {"type":2,"id":100,"title":"二"},
                {"type":2,"attr":9,"bvid":"BV1UT4y1Q7GV","title":"已失效视频"},
                {"type":12,"id":149,"title":"音频"},
                {"type":2,"title":"三","bvid":"https://invalid.example/"}
            ]}),
            1,
        );
        assert!(p.more);
        assert_eq!(p.videos[0].author, "作者");
        assert_eq!(p.videos[0].duration_ms, 65000);
        assert_eq!(p.videos[1].url.as_deref(), Some("av100"));
        assert!(p.videos[2..].iter().all(|v| v.url.is_none()));
        assert!(!favorite_page(&json!({"medias":null,"has_more":true}), 2).more);
    }
    #[test]
    fn favorites_require_login_before_any_request() {
        let api = Api::new(false).unwrap();
        for kind in [Kind::Folders, Kind::Favorites] {
            let q = Query {
                kind,
                keyword: "".into(),
                folder: 1,
                page: 1,
            };
            assert!(api.browse(&q, None).err().unwrap().is::<LoginNeeded>());
        }
    }
}
