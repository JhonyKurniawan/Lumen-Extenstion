use lumen_ext_sdk::serde_json::Value;
use lumen_model::{ExtensionError, ExtensionErrorKind, MediaDetails, MediaKind, MediaRef, Page};

use crate::SOURCE_ID;

pub fn normalize_aid(raw: &str) -> Result<String, ExtensionError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ExtensionError::new(
            ExtensionErrorKind::Parse,
            "ID video Bilibili kosong",
        ));
    }
    if trimmed.chars().all(|c| c.is_ascii_digit()) {
        return Ok(trimmed.to_string());
    }
    // Accept full URLs like https://www.bilibili.tv/id/video/4801720334425088
    if let Some(pos) = trimmed.find("/video/") {
        let tail = &trimmed[pos + 7..];
        let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() {
            return Ok(digits);
        }
    }
    Err(ExtensionError::new(
        ExtensionErrorKind::Parse,
        format!("ID video Bilibili tidak valid: {trimmed}"),
    ))
}

pub fn parse_cards_array(val: &Value, base_url: &str, lang: &str) -> Vec<MediaRef> {
    let Some(cards) = val.pointer("/data/cards").and_then(Value::as_array) else {
        return Vec::new();
    };
    cards
        .iter()
        .filter_map(|card| parse_ugc_card(card, base_url, lang))
        .collect()
}

pub fn parse_recommend_page(val: &Value, base_url: &str, lang: &str) -> Page<MediaRef> {
    let items = parse_cards_array(val, base_url, lang);
    let is_end = val
        .pointer("/data/is_end")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Page {
        has_next: !is_end && !items.is_empty(),
        items,
    }
}

pub fn parse_search_page(val: &Value, base_url: &str, lang: &str) -> Page<MediaRef> {
    let mut items = Vec::new();
    if let Some(modules) = val.pointer("/data/modules").and_then(Value::as_array) {
        for module in modules {
            let mtype = module
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !mtype.is_empty() && mtype != "ugc" {
                continue;
            }
            if let Some(arr) = module.get("items").and_then(Value::as_array) {
                for item in arr {
                    if let Some(m) = parse_ugc_card(item, base_url, lang) {
                        items.push(m);
                    }
                }
            }
        }
    }
    let has_next = val
        .pointer("/data/has_next")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        && !items.is_empty();
    Page { items, has_next }
}

fn parse_ugc_card(card: &Value, base_url: &str, lang: &str) -> Option<MediaRef> {
    if let Some(card_type) = card.get("type").and_then(Value::as_str) {
        if !card_type.is_empty() && card_type != "ugc" {
            return None;
        }
    }
    if card
        .get("unavailable")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return None;
    }
    let aid = value_as_id(card.get("aid")?)?;
    if aid.is_empty() || !aid.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let title = card
        .get("title")
        .and_then(Value::as_str)
        .map(clean_title)
        .filter(|s| !s.is_empty())?;
    let cover_url = card
        .get("cover")
        .and_then(Value::as_str)
        .map(normalize_image_url)
        .filter(|s| !s.is_empty());
    let duration = card.get("duration").and_then(|v| {
        if let Some(s) = v.as_str() {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        } else {
            v.as_u64().and_then(format_duration_secs)
        }
    });

    Some(MediaRef {
        source_id: SOURCE_ID.to_string(),
        id: aid.clone(),
        kind: MediaKind::Video,
        title,
        cover_url,
        url: format!("{base_url}/{lang}/video/{aid}"),
        duration,
    })
}

pub fn parse_details(
    val: &Value,
    aid: &str,
    page_url: &str,
) -> Result<MediaDetails, ExtensionError> {
    let archive = val.pointer("/data/archive").ok_or_else(|| {
        ExtensionError::new(
            ExtensionErrorKind::NotFound,
            format!("detail video Bilibili tidak ditemukan: {aid}"),
        )
    })?;

    let title = archive
        .get("title")
        .and_then(Value::as_str)
        .map(clean_title)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("Video Bilibili {aid}"));
    let cover_url = archive
        .get("cover")
        .and_then(Value::as_str)
        .map(normalize_image_url)
        .filter(|s| !s.is_empty());
    let duration = archive
        .get("duration")
        .and_then(Value::as_u64)
        .and_then(format_duration_secs);
    let uploader = archive
        .pointer("/uploader/name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let year = archive
        .get("formatted_pub_date")
        .and_then(Value::as_str)
        .and_then(|s| s.get(0..4))
        .and_then(|y| y.parse::<u16>().ok());

    let desc = archive
        .get("desc")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let views = archive
        .pointer("/stat/views")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let pub_date = archive
        .get("pub_date")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");

    let mut meta_parts = Vec::new();
    if !views.is_empty() {
        meta_parts.push(views.to_string());
    }
    if !pub_date.is_empty() {
        meta_parts.push(format!("Dirilis {pub_date}"));
    }
    let meta_line = meta_parts.join(" · ");
    let synopsis = match (desc.is_empty(), meta_line.is_empty()) {
        (false, false) => Some(format!("{desc}\n\n{meta_line}")),
        (false, true) => Some(desc.to_string()),
        (true, false) => Some(meta_line),
        (true, true) => None,
    };

    Ok(MediaDetails {
        reference: MediaRef {
            source_id: SOURCE_ID.to_string(),
            id: aid.to_string(),
            kind: MediaKind::Video,
            title,
            cover_url,
            url: page_url.to_string(),
            duration: duration.clone(),
        },
        synopsis,
        genres: Vec::new(),
        status: None,
        year,
        rating: None,
        duration,
        uploader,
        schedule_hint: None,
    })
}

pub fn extract_uploader_mid(val: &Value) -> Option<String> {
    val.pointer("/data/archive/uploader/mid")
        .and_then(value_as_id)
        .filter(|s| !s.is_empty())
}

pub fn format_duration_secs(total_secs: u64) -> Option<String> {
    if total_secs == 0 {
        return None;
    }
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        Some(format!("{hours}:{mins:02}:{secs:02}"))
    } else {
        Some(format!("{mins}:{secs:02}"))
    }
}

pub fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => {
                use std::fmt::Write;
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

fn value_as_id(v: &Value) -> Option<String> {
    if let Some(s) = v.as_str() {
        Some(s.trim().to_string())
    } else if let Some(n) = v.as_u64() {
        Some(n.to_string())
    } else {
        v.as_i64().map(|n| n.to_string())
    }
}

fn clean_title(raw: &str) -> String {
    raw.replace("<em class=\"keyword\">", "")
        .replace("</em>", "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn normalize_image_url(raw: &str) -> String {
    let t = raw.trim();
    if t.starts_with("//") {
        format!("https:{t}")
    } else {
        t.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_ext_sdk::serde_json::json;

    #[test]
    fn parses_ugc_cards_and_skips_ogv_entries() {
        let body = json!({
            "code": 0,
            "data": {
                "is_end": false,
                "cards": [
                    { "type": "ogv", "season_id": "37976", "title": "One Piece" },
                    {
                        "type": "ugc",
                        "aid": "4801720334425088",
                        "title": "Men in Black SUB INDO",
                        "cover": "//pic.bstarstatic.com/ugc/test.jpg",
                        "duration": "1:54:50"
                    }
                ]
            }
        });
        let page = parse_recommend_page(&body, "https://www.bilibili.tv", "id");
        assert!(page.has_next);
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].id, "4801720334425088");
        assert_eq!(
            page.items[0].cover_url.as_deref(),
            Some("https://pic.bstarstatic.com/ugc/test.jpg")
        );
        assert_eq!(page.items[0].duration.as_deref(), Some("1:54:50"));
    }

    #[test]
    fn parses_archive_details_and_uploader_mid() {
        let body = json!({
            "code": 0,
            "data": {
                "archive": {
                    "aid": "4801720334425088",
                    "title": "Film Keren",
                    "cover": "https://pic.bstarstatic.com/ugc/a.jpg",
                    "desc": "Sinopsis singkat",
                    "duration": 3665,
                    "pub_date": "28/11/2026",
                    "formatted_pub_date": "2026-11-28T11:00:24Z",
                    "uploader": { "mid": "1780044866", "name": "Earth Film" },
                    "stat": { "views": "1.2K Ditonton" }
                }
            }
        });
        let d = parse_details(
            &body,
            "4801720334425088",
            "https://www.bilibili.tv/id/video/4801720334425088",
        )
        .expect("details");
        assert_eq!(d.reference.title, "Film Keren");
        assert_eq!(d.duration.as_deref(), Some("1:01:05"));
        assert_eq!(d.uploader.as_deref(), Some("Earth Film"));
        assert_eq!(d.year, Some(2026));
        assert!(d
            .synopsis
            .as_deref()
            .unwrap_or("")
            .contains("Sinopsis singkat"));
        assert_eq!(extract_uploader_mid(&body).as_deref(), Some("1780044866"));
    }
}
