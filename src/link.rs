use anyhow::{Context, Result, bail, ensure};
use url::Url;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    Video { id: String, page: usize },
    Episode(u64),
    Season(u64),
    Favorites(u64),
    Short(Url),
}

fn number(input: &str) -> Result<u64> {
    ensure!(
        !input.is_empty() && input.bytes().all(|v| v.is_ascii_digit()),
        "编号应为正整数"
    );
    let id = input.parse().context("编号过大")?;
    ensure!(id > 0, "编号必须大于零");
    Ok(id)
}

pub fn valid_bv(input: &str) -> bool {
    input.len() == 12 && input.starts_with("BV") && input.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn by_id(input: &str, page: usize) -> Result<Link> {
    if let Some(id) = input.strip_prefix("ml") {
        return Ok(Link::Favorites(number(id)?));
    }
    if let Some(tail) = input.strip_prefix("ep") {
        return Ok(Link::Episode(number(tail)?));
    }
    if let Some(tail) = input.strip_prefix("ss") {
        return Ok(Link::Season(number(tail)?));
    }
    if let Some(tail) = input.strip_prefix("av") {
        number(tail)?;
    } else {
        ensure!(valid_bv(input), "请输入完整的 BV、av、ep 或 ss 编号");
    }
    Ok(Link::Video {
        id: input.into(),
        page,
    })
}

pub fn parse(raw: &str) -> Result<Link> {
    let raw = raw.trim();
    ensure!(
        !raw.is_empty() && raw.len() <= 4096,
        "请输入有效的 B 站链接"
    );
    let input = raw
        .split_whitespace()
        .find(|s| s.starts_with("https://") || s.starts_with("http://"))
        .unwrap_or(raw);
    let mut url = if input.starts_with("https://") || input.starts_with("http://") {
        Url::parse(input)
    } else if input.contains('/') {
        Url::parse(&format!("https://{input}"))
    } else {
        return by_id(input, 1);
    }
    .context("链接格式有误")?;
    ensure!(
        url.port().is_none() && url.username().is_empty() && url.password().is_none(),
        "链接中不能包含账号或自定义端口"
    );
    let _ = url.set_scheme("https");
    url.set_fragment(None);
    let path = url.path().trim_matches('/');
    let parts: Vec<_> = path.split('/').collect();
    match url.host_str() {
        Some("b23.tv" | "bili2233.cn") => {
            ensure!(
                parts.len() == 1
                    && !path.is_empty()
                    && path.len() <= 48
                    && path
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)),
                "短链接格式有误"
            );
            url.set_query(None);
            Ok(Link::Short(url))
        }
        Some("space.bilibili.com")
            if matches!(parts.as_slice(), [_, "favlist"] | [_, "favlist", "video"]) =>
        {
            number(parts[0])?;
            let id = url
                .query_pairs()
                .find(|(k, _)| k == "fid")
                .context("链接缺少收藏夹编号")?
                .1;
            Ok(Link::Favorites(number(&id)?))
        }
        Some("www.bilibili.com" | "bilibili.com" | "m.bilibili.com") => {
            let page = url
                .query_pairs()
                .find(|(k, _)| k == "p")
                .map(|(_, v)| number(&v).and_then(|n| usize::try_from(n).context("分 P 编号过大")))
                .transpose()?
                .unwrap_or(1);
            match parts.as_slice() {
                ["medialist", "play", id] if id.starts_with("ml") => by_id(id, 1),
                ["bangumi", "media", _] => bail!("请使用番剧播放页的 ep 或 ss 链接"),
                ["video", id] if id.starts_with("av") || id.starts_with("BV") => by_id(id, page),
                ["bangumi", "play", id] if id.starts_with("ep") || id.starts_with("ss") => {
                    by_id(id, 1)
                }
                _ => bail!("请粘贴视频或番剧的播放页链接"),
            }
        }
        _ => bail!("仅支持 bilibili.com 的播放页和 B 站短链接"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_keep_only_identity() {
        let v = Link::Video {
            id: "BV1UT4y1Q7GV".into(),
            page: 2,
        };
        for text in [
            "https://www.bilibili.com/video/BV1UT4y1Q7GV/?p=2&share_source=copy#x",
            "m.bilibili.com/video/BV1UT4y1Q7GV?p=2",
        ] {
            assert_eq!(parse(text).unwrap(), v);
        }
        assert_eq!(
            parse("http://www.bilibili.com/bangumi/play/ep42/").unwrap(),
            Link::Episode(42)
        );
        assert_eq!(parse("ml91").unwrap(), Link::Favorites(91));
        assert_eq!(
            parse("https://space.bilibili.com/345/favlist?fid=102").unwrap(),
            Link::Favorites(102)
        );
        assert_eq!(parse("ss30").unwrap(), Link::Season(30));
        assert_eq!(
            parse("av23").unwrap(),
            Link::Video {
                id: "av23".into(),
                page: 1
            }
        );
        let Link::Short(url) = parse("【测试】 https://b23.tv/ab-c?x=123 分享").unwrap()
        else {
            panic!()
        };
        assert_eq!(url.as_str(), "https://b23.tv/ab-c");
    }

    #[test]
    fn arbitrary_destinations_and_zero_pages_are_rejected() {
        for text in [
            "",
            "av0",
            "ep-1",
            "ep+5",
            "BV1",
            "https://b23.tv.local/xx",
            "https://b23.tv:3000/xx",
            "https://u@www.bilibili.com/video/av41",
            "https://127.0.0.1/video/av4",
            "https://b23.tv/%2f",
            "https://b23.tv/hi/extra",
            "file:///x",
            "bilibili.com/video/av123?p=0",
            "https://www.bilibili.com/video/av123/unexpected",
            "av9999999999999999999999999",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
    }
}
