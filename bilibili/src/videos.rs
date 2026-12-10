use std::collections::HashMap;

use lumen_ext_sdk::serde_json::Value;
use lumen_model::{ExtensionError, ExtensionErrorKind, StreamKind, Subtitle, VideoSource};

const LUMEN_AUDIO_URL_HEADER: &str = "X-Lumen-Audio-Url";

pub fn parse_subtitles(val: &Value) -> Vec<Subtitle> {
    let mut out = Vec::new();
    let Some(list) = val
        .pointer("/data/video_subtitle")
        .and_then(Value::as_array)
    else {
        return out;
    };
    for item in list {
        let ass_url = item
            .pointer("/ass/url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let srt_url = item
            .pointer("/srt/url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let (url, format) = if let Some(u) = ass_url {
            (u, "ass")
        } else if let Some(u) = srt_url {
            let path = u.split(['?', '#']).next().unwrap_or(u).to_ascii_lowercase();
            let fmt = if path.ends_with(".json") {
                "json"
            } else if path.ends_with(".vtt") {
                "vtt"
            } else {
                "srt"
            };
            (u, fmt)
        } else {
            continue;
        };
        let lang = item
            .get("lang_key")
            .and_then(Value::as_str)
            .unwrap_or("id")
            .to_string();
        let label = item
            .get("lang")
            .and_then(Value::as_str)
            .unwrap_or(&lang)
            .to_string();
        out.push(Subtitle {
            url: url.to_string(),
            lang,
            label,
            format: format.to_string(),
        });
    }
    // Prefer Indonesian subtitles first.
    out.sort_by_key(|s| match s.lang.as_str() {
        "id" => 0,
        "en" => 1,
        _ => 2,
    });
    out
}

pub fn parse_playurl(
    val: &Value,
    base_url: &str,
    user_agent: &str,
    subtitles: Vec<Subtitle>,
) -> Result<Vec<VideoSource>, ExtensionError> {
    let playurl = val.pointer("/data/playurl").ok_or_else(|| {
        ExtensionError::new(
            ExtensionErrorKind::NotFound,
            "Bilibili tidak mengembalikan sumber video",
        )
    })?;

    let (primary_audio, backup_audio) = pick_best_audio(playurl);
    let Some(video_list) = playurl.get("video").and_then(Value::as_array) else {
        return Err(ExtensionError::new(
            ExtensionErrorKind::NotFound,
            "daftar stream video Bilibili kosong",
        ));
    };

    // Deduplicate by quality integer, preferring H.264/AVC (`codec_id == 7`) for
    // broadest hardware decode compatibility on Windows & Android.
    let mut by_quality: HashMap<u64, (u64, String, String, Option<String>)> = HashMap::new();
    for entry in video_list {
        let Some(res) = entry.get("video_resource") else {
            continue;
        };
        let primary = res
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let backup = first_non_empty_backup(res.get("backup_url"));
        let chosen_url = if !primary.is_empty() {
            primary.to_string()
        } else if let Some(b) = backup.clone() {
            b
        } else {
            continue;
        };
        let q = entry
            .pointer("/stream_info/quality")
            .and_then(Value::as_u64)
            .or_else(|| res.get("quality").and_then(Value::as_u64))
            .unwrap_or(0);
        let codec_id = res.get("codec_id").and_then(Value::as_u64).unwrap_or(0);
        let label = entry
            .pointer("/stream_info/desc_words")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| quality_label(q).to_string());

        let replace = match by_quality.get(&q) {
            None => true,
            Some((existing_codec, _, _, _)) => codec_id == 7 && *existing_codec != 7,
        };
        if replace {
            let alt = backup.filter(|b| b != &chosen_url);
            by_quality.insert(q, (codec_id, label, chosen_url, alt));
        }
    }

    let mut ranked: Vec<(u64, String, String, Option<String>)> = by_quality
        .into_iter()
        .map(|(q, (_, label, url, alt))| (q, label, url, alt))
        .collect();
    ranked.sort_by_key(|a| std::cmp::Reverse(a.0));

    let referer = format!("{}/", base_url.trim_end_matches('/'));
    let origin = base_url.trim_end_matches('/').to_string();
    let mut sources = Vec::new();
    let mut backup_candidate: Option<(String, String)> = None;

    for (_, label, url, alt) in ranked {
        let mut headers = vec![
            ("Referer".to_string(), referer.clone()),
            ("Origin".to_string(), origin.clone()),
            ("User-Agent".to_string(), user_agent.to_string()),
        ];
        if let Some(audio) = primary_audio.as_ref() {
            headers.push((LUMEN_AUDIO_URL_HEADER.to_string(), audio.clone()));
        }
        sources.push(VideoSource {
            url,
            kind: StreamKind::Mp4,
            quality: Some(label.clone()),
            server: "Bilibili".to_string(),
            headers,
            subtitles: subtitles.clone(),
        });
        if backup_candidate.is_none() {
            if let Some(alt_url) = alt {
                backup_candidate = Some((label, alt_url));
            }
        }
    }

    if let Some((label, alt_url)) = backup_candidate {
        let mut headers = vec![
            ("Referer".to_string(), referer),
            ("Origin".to_string(), origin),
            ("User-Agent".to_string(), user_agent.to_string()),
        ];
        if let Some(audio) = backup_audio.as_ref().or(primary_audio.as_ref()) {
            headers.push((LUMEN_AUDIO_URL_HEADER.to_string(), audio.clone()));
        }
        sources.push(VideoSource {
            url: alt_url,
            kind: StreamKind::Mp4,
            quality: Some(label),
            server: "Bilibili (Cadangan)".to_string(),
            headers,
            subtitles,
        });
    }

    if sources.is_empty() {
        return Err(ExtensionError::new(
            ExtensionErrorKind::NotFound,
            "tidak ada stream video Bilibili yang dapat diputar tanpa login",
        ));
    }
    Ok(sources)
}

fn pick_best_audio(playurl: &Value) -> (Option<String>, Option<String>) {
    let Some(list) = playurl.get("audio_resource").and_then(Value::as_array) else {
        return (None, None);
    };
    let mut best: Option<(u64, String, Option<String>)> = None;
    for item in list {
        let q = item.get("quality").and_then(Value::as_u64).unwrap_or(0);
        let url = item
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let backup = first_non_empty_backup(item.get("backup_url"));
        let primary = if !url.is_empty() {
            url.to_string()
        } else if let Some(b) = backup.clone() {
            b
        } else {
            continue;
        };
        if best.as_ref().is_none_or(|(bq, _, _)| q > *bq) {
            best = Some((q, primary, backup));
        }
    }
    match best {
        Some((_, primary, backup)) => (Some(primary), backup),
        None => (None, None),
    }
}

fn first_non_empty_backup(val: Option<&Value>) -> Option<String> {
    val.and_then(Value::as_array)?.iter().find_map(|v| {
        v.as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    })
}

fn quality_label(q: u64) -> &'static str {
    match q {
        112 | 80 => "1080p",
        64 => "720p",
        32 => "480p",
        16 => "360p",
        6 => "240p",
        5 => "144p",
        _ => "auto",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_ext_sdk::serde_json::json;

    #[test]
    fn parses_playurl_skips_empty_1080p_prefers_avc_and_attaches_audio_header() {
        let body = json!({
            "code": 0,
            "data": {
                "playurl": {
                    "video": [
                        {
                            "video_resource": { "url": "", "quality": 80, "codec_id": 7 },
                            "stream_info": { "quality": 80, "desc_words": "1080P" }
                        },
                        {
                            "video_resource": { "url": "https://cdn.test/720-hevc.m4s", "quality": 64, "codec_id": 12 },
                            "stream_info": { "quality": 64, "desc_words": "720P" }
                        },
                        {
                            "video_resource": {
                                "url": "https://cdn.test/720-avc.m4s",
                                "backup_url": ["https://mirror.test/720-avc.m4s"],
                                "quality": 64,
                                "codec_id": 7
                            },
                            "stream_info": { "quality": 64, "desc_words": "720P" }
                        },
                        {
                            "video_resource": { "url": "https://cdn.test/480.m4s", "quality": 32, "codec_id": 7 },
                            "stream_info": { "quality": 32, "desc_words": "480P" }
                        }
                    ],
                    "audio_resource": [
                        { "quality": 30216, "url": "https://cdn.test/audio-low.m4s" },
                        { "quality": 30280, "url": "https://cdn.test/audio-hi.m4s", "backup_url": ["https://mirror.test/audio-hi.m4s"] }
                    ]
                }
            }
        });
        let subs = vec![Subtitle {
            url: "https://p.bstarstatic.com/sub.srt".into(),
            lang: "id".into(),
            label: "Bahasa Indonesia".into(),
            format: "srt".into(),
        }];
        let sources = parse_playurl(&body, "https://www.bilibili.tv", "UA", subs).expect("sources");
        assert_eq!(sources.len(), 3); // 720p, 480p, 720p backup
        assert_eq!(sources[0].url, "https://cdn.test/720-avc.m4s");
        assert_eq!(sources[0].quality.as_deref(), Some("720p"));
        assert!(sources[0]
            .headers
            .iter()
            .any(|(k, v)| k == LUMEN_AUDIO_URL_HEADER && v == "https://cdn.test/audio-hi.m4s"));
        assert_eq!(sources[0].subtitles.len(), 1);
        assert_eq!(sources[2].server, "Bilibili (Cadangan)");
        assert_eq!(sources[2].url, "https://mirror.test/720-avc.m4s");
    }

    #[test]
    fn parses_srt_subtitles_and_prioritizes_indonesian() {
        let body = json!({
            "code": 0,
            "data": {
                "video_subtitle": [
                    { "lang": "English", "lang_key": "en", "srt": { "url": "https://p.bstarstatic.com/en.srt" } },
                    { "lang": "Bahasa Indonesia", "lang_key": "id", "srt": { "url": "https://p.bstarstatic.com/id.srt" } }
                ]
            }
        });
        let subs = parse_subtitles(&body);
        assert_eq!(subs.len(), 2);
        assert_eq!(subs[0].lang, "id");
        assert_eq!(subs[0].format, "srt");
    }
}
