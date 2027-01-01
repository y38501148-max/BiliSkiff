use crate::{api::LoginNeeded, transfer::Media};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

pub const QUALITY: &[&str] = &[
    "best", "lowest", "360", "480", "720", "720p60", "1080", "1080+", "1080p60", "2160",
];
pub const CODEC: &[&str] = &["auto", "avc", "hevc"];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Choice {
    pub quality: String,
    pub codec: String,
    pub audio: String,
}

impl Default for Choice {
    fn default() -> Self {
        Self {
            quality: "best".into(),
            codec: "auto".into(),
            audio: "auto".into(),
        }
    }
}

impl Choice {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            QUALITY.contains(&self.quality.as_str()),
            "不支持这种画质，请选择 best、lowest、360、480、720、720p60、1080、1080+、1080p60 或 2160"
        );
        ensure!(
            CODEC.contains(&self.codec.as_str()),
            "视频编码应为 auto、avc 或 hevc"
        );
        ensure!(
            matches!(self.audio.as_str(), "auto" | "best" | "lowest"),
            "音质应为 auto、best 或 lowest"
        );
        Ok(())
    }
}

fn quality(id: u64) -> Option<&'static str> {
    match id {
        16 => Some("360"),
        32 => Some("480"),
        64 => Some("720"),
        74 => Some("720p60"),
        80 => Some("1080"),
        112 => Some("1080+"),
        116 => Some("1080p60"),
        120 => Some("2160"),
        _ => None,
    }
}

fn urls(track: &Value) -> Vec<String> {
    let base = ["baseUrl", "base_url", "url"]
        .iter()
        .find_map(|k| track[k].as_str());
    let backups = track["backupUrl"]
        .as_array()
        .or_else(|| track["backup_url"].as_array());
    let mut out = vec![];
    for src in base
        .into_iter()
        .chain(backups.into_iter().flatten().filter_map(Value::as_str))
        .take(12)
    {
        let url = match src.strip_prefix("http://") {
            Some(tail) => format!("https://{tail}"),
            None if src.starts_with("https://") => src.to_owned(),
            _ => continue,
        };
        if !out.contains(&url) {
            out.push(url)
        }
    }
    out
}

#[derive(Clone, Debug, Serialize)]
pub struct Format {
    pub quality: &'static str,
    pub codec: &'static str,
    pub width: u64,
    pub height: u64,
    pub video_bps: u64,
}

struct Track {
    format: Format,
    urls: Vec<String>,
    id: u64,
}

pub struct Streams {
    video: Vec<Track>,
    audio: Vec<(u64, Vec<String>)>,
    duration_ms: u64,
    advertised: BTreeSet<u64>,
    logged_in: bool,
}

pub struct Selected {
    pub media: Media,
    pub format: Format,
    pub audio_bps: u64,
}

impl Streams {
    pub fn parse(data: &Value, expected_ms: u64, logged_in: bool) -> Result<Self> {
        let has = |key: &str| data[key] == true || data[key] == 1;
        ensure!(
            !has("is_drm") && !has("drm_tech_type") && !has("is_encrypted"),
            "内容受 DRM 保护，无法下载"
        );
        if has("is_preview")
            || has("isPreview")
            || data["type"] == "trial"
            || data["clip_info_list"]
                .as_array()
                .is_some_and(|clips| clips.iter().any(|c| c["clipType"] == "CLIP_TYPE_TRIAL"))
        {
            if !logged_in {
                return Err(LoginNeeded.into());
            }
            bail!("当前只能试看，未下载片段。请确认账号具有完整权限")
        }
        let mut duration_ms = data["timelength"]
            .as_u64()
            .filter(|t| *t > 0)
            .unwrap_or_else(|| {
                data["dash"]["duration"]
                    .as_u64()
                    .unwrap_or(0)
                    .saturating_mul(1000)
            });
        if duration_ms == 0 {
            duration_ms = expected_ms
        }
        if expected_ms > 0 && duration_ms.saturating_add(2500.max(expected_ms / 50)) < expected_ms {
            if !logged_in {
                return Err(LoginNeeded.into());
            }
            bail!("返回的时长短于正片，已停止下载，请确认观看权限");
        }
        let advertised = data["accept_quality"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .collect();
        let mut video = Vec::new();
        let mut audio = Vec::new();
        for v in data["dash"]["video"].as_array().into_iter().flatten() {
            let Some(id) = v["id"].as_u64() else { continue };
            let Some(quality) = quality(id) else { continue };
            let codecs = v["codecs"].as_str().unwrap_or("");
            let codec = if codecs.starts_with("avc") || v["codecid"] == 7 {
                "avc"
            } else if codecs.starts_with("hev") || codecs.starts_with("hvc") || v["codecid"] == 12 {
                "hevc"
            } else {
                continue;
            };
            let urls = urls(v);
            if urls.is_empty() {
                continue;
            }
            let format = Format {
                quality,
                codec,
                width: v["width"].as_u64().unwrap_or(0),
                height: v["height"].as_u64().unwrap_or(0),
                video_bps: v["bandwidth"].as_u64().unwrap_or(0),
            };
            video.push(Track { format, id, urls });
        }
        if video.is_empty() {
            let segments = data["durl"].as_array();
            if let Some(segments) = segments.filter(|s| !s.is_empty()) {
                ensure!(
                    segments.len() == 1,
                    "此视频使用了多个旧格式片段，暂不支持合并"
                );
                let urls = urls(&segments[0]);
                let id = data["quality"].as_u64().unwrap_or(0);
                if !urls.is_empty()
                    && let Some(quality) = quality(id)
                {
                    video.push(Track {
                        format: Format {
                            quality,
                            codec: "muxed",
                            width: 0,
                            height: 0,
                            video_bps: 0,
                        },
                        id,
                        urls,
                    })
                }
            }
        } else {
            for a in data["dash"]["audio"].as_array().into_iter().flatten() {
                if !a["codecs"].as_str().unwrap_or("mp4a").starts_with("mp4a") {
                    continue;
                }
                let urls = urls(a);
                if !urls.is_empty() {
                    audio.push((a["bandwidth"].as_u64().unwrap_or(0), urls))
                }
            }
            audio.sort_by_key(|(bandwidth, _)| *bandwidth);
        }
        if video.is_empty()
            && !logged_in
            && (data["has_paid"] == false || data["need_login"] == true)
        {
            return Err(LoginNeeded.into());
        }
        ensure!(
            !video.is_empty(),
            "当前没有可用的普通 MP4 视频流，请确认地区、登录和下载权限"
        );
        video.sort_by_key(|v| (v.id, v.format.codec != "avc"));
        Ok(Self {
            video,
            audio,
            duration_ms,
            advertised,
            logged_in,
        })
    }

    pub fn formats(&self) -> Vec<Format> {
        self.video.iter().map(|v| v.format.clone()).collect()
    }

    pub fn select(&self, choice: &Choice, silent: bool, audio_only: bool) -> Result<Selected> {
        choice.validate()?;
        let lowest = choice.quality == "lowest";
        let allowed =
            |v: &&Track| audio_only || choice.codec == "auto" || choice.codec == v.format.codec;
        let candidates = self.video.iter().filter(allowed);
        let video = if audio_only || lowest {
            candidates.min_by_key(|v| (v.id, v.format.video_bps))
        } else if choice.quality == "best" {
            candidates.max_by_key(|v| (v.id, v.format.codec == "avc"))
        } else {
            candidates
                .into_iter()
                .find(|v| v.format.quality == choice.quality)
        };
        let Some(video) = video else {
            if !self.logged_in
                && self
                    .advertised
                    .iter()
                    .any(|id| quality(*id) == Some(&choice.quality))
                && !self
                    .video
                    .iter()
                    .any(|v| v.format.quality == choice.quality)
            {
                return Err(LoginNeeded.into());
            }
            bail!("所选画质或编码不可用，请重新解析并选择可用规格");
        };
        let (audio_bps, audio) = if silent || video.format.codec == "muxed" {
            (0, vec![])
        } else {
            let low = choice.audio == "lowest" || (choice.audio == "auto" && lowest);
            if low {
                self.audio.first()
            } else {
                self.audio.last()
            }
            .context("没有可用的 AAC 音轨，可改选仅视频")?
            .clone()
        };
        Ok(Selected {
            media: Media {
                video: video.urls.clone(),
                audio,
                duration_ms: self.duration_ms,
            },
            format: video.format.clone(),
            audio_bps,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn data() -> Value {
        json!({"timelength":15000,"accept_quality":[16,32,80],"dash":{
            "video":[
                {"id":32,"codecs":"hvc1.1","baseUrl":"http://a.bilivideo.com/1","bandwidth":12},
                {"id":32,"codecs":"avc1","base_url":"https://a.bilivideo.com/2","backup_url":["https://b.bilivideo.com/2"]},
                {"id":16,"codecs":"avc1","baseUrl":"https://a.bilivideo.com/3"},
                {"id":80,"codecs":"av01","baseUrl":"https://a.bilivideo.com/4"}],
            "audio":[{"bandwidth":128,"baseUrl":"https://a.bilivideo.com/8"},{"bandwidth":64,"baseUrl":"https://a.bilivideo.com/9"}]
        }})
    }
    #[test]
    fn picks_available_streams_and_keeps_fallbacks() {
        let streams = Streams::parse(&data(), 15000, false).unwrap();
        let mut choice = Choice::default();
        let selected = streams.select(&choice, false, false).unwrap();
        assert_eq!(selected.format.quality, "480");
        assert_eq!(selected.format.codec, "avc");
        assert_eq!(selected.media.video.len(), 2);
        assert_eq!(selected.audio_bps, 128);
        choice.quality = "lowest".into();
        let selected = streams.select(&choice, false, false).unwrap();
        assert_eq!(selected.format.quality, "360");
        assert_eq!(selected.audio_bps, 64);
        choice.quality = "1080".into();
        assert!(matches!(streams.select(&choice,false,false),Err(e) if e.is::<LoginNeeded>()));
        choice.quality = "480".into();
        choice.codec = "hevc".into();
        let v = streams.select(&choice, true, false).unwrap();
        assert!(v.media.audio.is_empty());
        assert!(v.media.video[0].starts_with("https://"));
    }
    #[test]
    fn rejects_preview_protected_or_short_media() {
        let mut d = data();
        assert!(Streams::parse(&d, 300000, true).is_err());
        for flag in ["is_drm", "is_preview", "is_encrypted"] {
            d[flag] = json!(1);
            assert!(Streams::parse(&d, 15000, true).is_err());
            d[flag] = json!(0);
        }
        d["dash"]["audio"] = json!([]);
        let s = Streams::parse(&d, 15000, false).unwrap();
        assert!(s.select(&Choice::default(), false, false).is_err());
        assert!(s.select(&Choice::default(), true, false).is_ok());
    }
    #[test]
    fn legacy_durl_must_be_complete() {
        let mut d = json!({"quality":16,"durl":[{"url":"https://a.bilivideo.com/1"}]});
        let s = Streams::parse(&d, 5000, false).unwrap();
        assert!(
            s.select(&Choice::default(), false, false)
                .unwrap()
                .media
                .audio
                .is_empty()
        );
        d["durl"]
            .as_array_mut()
            .unwrap()
            .push(json!({"url":"https://a.bilivideo.com/2"}));
        assert!(Streams::parse(&d, 5000, false).is_err());
    }
}
