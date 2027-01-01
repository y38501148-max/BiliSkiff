use super::{Api, Details, Download, MIB, Result, Session, Sidecar, cdn_url, check};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt::Write;

pub(super) fn fetch(
    download: &Download<'_>,
    api: &Api,
    session: Option<&Session>,
    details: &Details<'_>,
    format: &str,
    language: Option<&str>,
) -> Result<Sidecar> {
    if !matches!(format, "srt" | "ass" | "json" | "txt") {
        return Err("不支持的字幕格式");
    }
    check(download.cancel)?;
    let cid = details.cid.to_string();
    let data = api
        .api_json(
            "x/player/v2",
            &[("bvid", details.bvid), ("cid", &cid)],
            session,
        )
        .map_err(|_| "无法获取字幕列表")?;
    let (lang, url) = select(&data, language)?;
    let bytes = download.get(cdn_url(url, false)?, 4 * MIB)?;
    check(download.cancel)?;
    Ok((format!("{lang}.{format}"), render(&bytes, format)?))
}

pub(super) fn select<'a>(data: &'a Value, language: Option<&str>) -> Result<(String, &'a str)> {
    let requested = language
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
        .map(|s| s.to_ascii_lowercase().replace('_', "-"));
    let entries = data["subtitle"]["subtitles"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let selected = entries
        .iter()
        .filter_map(|item| {
            let code = item["lan"].as_str()?.to_ascii_lowercase().replace('_', "-");
            let url = item["subtitle_url"].as_str()?;
            if url.is_empty()
                || code.len() > 32
                || code
                    .split('-')
                    .any(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_alphanumeric()))
            {
                return None;
            }
            let plain = code.strip_prefix("ai-").unwrap_or(&code);
            let rank = if let Some(want) = requested.as_deref() {
                if code == want
                    || item["lan_doc"]
                        .as_str()
                        .is_some_and(|label| label.eq_ignore_ascii_case(want))
                {
                    0
                } else if plain == want || plain.split('-').next() == Some(want) {
                    1 + u8::from(code.starts_with("ai-"))
                } else {
                    return None;
                }
            } else if plain == "zh" || plain.starts_with("zh-") {
                u8::from(code.starts_with("ai-"))
            } else {
                2
            };
            Some((rank, code, url))
        })
        .min_by_key(|entry| entry.0);
    match selected {
        Some((_, code, url)) => Ok((code, url)),
        None if data["need_login_subtitle"] == true => Err("B 站要求登录后查看字幕"),
        None if requested.is_some() && !entries.is_empty() => Err("未找到所选语言的字幕"),
        None => Err("该视频没有可用字幕"),
    }
}

#[derive(Deserialize, Serialize)]
struct Subtitles {
    body: Vec<Cue>,
}

#[derive(Deserialize, Serialize)]
struct Cue {
    from: f64,
    to: f64,
    content: String,
}

fn timestamp(ticks: u64, ass: bool) -> String {
    let unit = if ass { 100 } else { 1000 };
    let secs = ticks / unit;
    let (h, m, s, f) = (secs / 3600, secs / 60 % 60, secs % 60, ticks % unit);
    if ass {
        format!("{h}:{m:02}:{s:02}.{f:02}")
    } else {
        format!("{h:02}:{m:02}:{s:02},{f:03}")
    }
}

const ASS_HEADER: &str = "[Script Info]
ScriptType: v4.00+
PlayResX: 1920
PlayResY: 1080

[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,Arial,54,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,0,0,0,0,100,100,0,0,1,2,1,2,40,40,40,1

[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
";

pub(super) fn render(bytes: &[u8], format: &str) -> Result<Vec<u8>> {
    let invalid = "字幕数据无效";
    let subs: Subtitles = serde_json::from_slice(bytes).map_err(|_| invalid)?;
    if subs.body.is_empty()
        || subs.body.len() > 50_000
        || subs.body.iter().any(|c| {
            !(c.from >= 0. && c.to > c.from && c.to <= 360_000.) || c.content.trim().is_empty()
        })
    {
        return Err(invalid);
    }
    // Project only cue fields, never the original envelope with any CDN information.
    if format == "json" {
        return serde_json::to_vec(&subs).map_err(|_| invalid);
    }
    let ass = format == "ass";
    let mut out = String::from(if ass { ASS_HEADER } else { "" });
    for (i, c) in subs.body.iter().enumerate() {
        let scale = if ass { 100. } else { 1000. };
        let start = (c.from * scale).round() as u64;
        let end = ((c.to * scale).round() as u64).max(start + 1);
        let text = c
            .content
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let (from, to) = (timestamp(start, ass), timestamp(end, ass));
        match format {
            "srt" => writeln!(out, "{}\n{from} --> {to}\n{text}\n", i + 1),
            "txt" => writeln!(out, "{text}"),
            "ass" => {
                let escaped = text
                    .replace('\\', "＼")
                    .replace('{', "｛")
                    .replace('}', "｝")
                    .replace('\n', r"\N")
                    .replace('\r', "");
                writeln!(out, "Dialogue: 0,{from},{to},Default,,0,0,0,,{escaped}")
            }
            _ => return Err("不支持的字幕格式"),
        }
        .map_err(|_| invalid)?;
    }
    Ok(out.into_bytes())
}
