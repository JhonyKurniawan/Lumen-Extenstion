use lumen_ext_sdk::base64::Engine;
use lumen_ext_sdk::host;
use lumen_ext_sdk::html::{attr_of, parse_document, select, select_in, text_of};
use lumen_ext_sdk::regex::Regex;
use lumen_ext_sdk::serde::Deserialize;
use lumen_ext_sdk::serde_json;
use lumen_model::{ExtensionError, ExtensionErrorKind, VideoSource};

const DEFAULT_NONCE_ACTION: &str = "aa1208d27f29ca340c92c66d1926f13f";
const DEFAULT_EMBED_ACTION: &str = "2a3505c93b0035d3f455df82bf976b84";
const KV_NONCE_KEY: &str = "otakudesu_ajax_nonce";

#[derive(Debug, Clone)]
pub struct MirrorItem {
    pub quality: String,
    pub server: String,
    pub data_content: String,
    pub is_default: bool,
}

#[derive(Deserialize)]
struct MirrorPayload {
    id: u64,
    i: u64,
    q: String,
}

#[derive(Deserialize)]
struct AjaxResponse {
    data: Option<String>,
}

pub fn extract_episode_videos(
    html: &str,
    base_url: &str,
    episode_url: &str,
) -> Result<Vec<VideoSource>, ExtensionError> {
    let mut sources = Vec::new();
    let doc = parse_document(html);

    let default_iframe = select(
        &doc,
        "div#pembed iframe, div.responsive-embed-stream iframe",
    )
    .into_iter()
    .next()
    .and_then(|el| attr_of(el, "src").map(str::to_string));

    let mirrors = parse_mirrors(html);
    let default_meta = mirrors.iter().find(|m| m.is_default);

    // 1. Resolve the already-embedded default iframe without an extra AJAX round-trip.
    if let Some(iframe_url) = default_iframe {
        let server = default_meta.map(|m| m.server.as_str()).unwrap_or("default");
        let quality = default_meta.map(|m| m.quality.clone());
        sources.extend(lumen_resolvers::resolve_embed(
            &iframe_url,
            episode_url,
            server,
            quality,
        ));
    }

    // 2. Resolve prioritized mirrorstream options via WordPress admin-ajax.php.
    let (nonce_action, embed_action) = extract_ajax_actions(html);
    let mut candidates: Vec<&MirrorItem> = mirrors
        .iter()
        .filter(|m| !m.is_default && is_supported_mirror(&m.server))
        .collect();
    // Prefer higher quality (720p -> 480p -> 360p), and within each tier prefer
    // reliable non-IP-locked mirrors (odcdn, filedon, vidhide) over googlevideo.
    candidates.sort_by_key(|a| {
        (
            std::cmp::Reverse(quality_rank(&a.quality)),
            std::cmp::Reverse(mirror_reliability_rank(&a.server)),
        )
    });

    if !candidates.is_empty() {
        let ajax_url = format!("{}/wp-admin/admin-ajax.php", base_url.trim_end_matches('/'));
        if let Some((mut nonce, mut from_cache)) =
            fetch_or_cached_nonce(&ajax_url, episode_url, &nonce_action)
        {
            for mirror in candidates.into_iter().take(8) {
                let mut iframe_url =
                    fetch_mirror_iframe(&ajax_url, episode_url, &embed_action, &nonce, mirror);
                // WordPress nonces expire after 12-24h; if a cached nonce fails,
                // refresh it once and retry the mirror request.
                if iframe_url.is_none() && from_cache {
                    from_cache = false;
                    if let Some(fresh) = fetch_fresh_nonce(&ajax_url, episode_url, &nonce_action) {
                        nonce = fresh;
                        iframe_url = fetch_mirror_iframe(
                            &ajax_url,
                            episode_url,
                            &embed_action,
                            &nonce,
                            mirror,
                        );
                    }
                }
                if let Some(iframe_url) = iframe_url {
                    let resolved = lumen_resolvers::resolve_embed(
                        &iframe_url,
                        episode_url,
                        &mirror.server,
                        Some(mirror.quality.clone()),
                    );
                    for src in resolved {
                        if !sources.iter().any(|existing| existing.url == src.url) {
                            sources.push(src);
                        }
                    }
                }
            }
        }
    }

    if sources.is_empty() {
        return Err(ExtensionError::new(
            ExtensionErrorKind::Parse,
            "tidak ada sumber video yang dapat diputar untuk episode ini",
        ));
    }

    // Place non-IP-locked streams (odcloud/filedon/vidhide/archive) ahead of
    // IP-bound googlevideo URLs within the same quality tier so playback succeeds
    // immediately on first open.
    sources.sort_by_key(|s| {
        (
            std::cmp::Reverse(quality_rank(s.quality.as_deref().unwrap_or(""))),
            std::cmp::Reverse(stream_reliability_rank(s)),
        )
    });
    Ok(sources)
}

pub fn parse_mirrors(html: &str) -> Vec<MirrorItem> {
    let doc = parse_document(html);
    let mut mirrors = Vec::new();
    for (cls, quality) in [
        ("ul.m360p", "360p"),
        ("ul.m480p", "480p"),
        ("ul.m720p", "720p"),
    ] {
        for ul in select(&doc, cls) {
            for a in select_in(ul, "a[data-content]") {
                let Some(content) = attr_of(a, "data-content") else {
                    continue;
                };
                let server = text_of(a);
                if server.is_empty() {
                    continue;
                }
                let is_default = attr_of(a, "data-default") == Some("true");
                mirrors.push(MirrorItem {
                    quality: quality.to_string(),
                    server,
                    data_content: content.to_string(),
                    is_default,
                });
            }
        }
    }
    mirrors
}

fn extract_ajax_actions(html: &str) -> (String, String) {
    let Ok(re) = Regex::new(r#"action\s*:\s*["']([a-f0-9]{32})["']"#) else {
        return (
            DEFAULT_NONCE_ACTION.to_string(),
            DEFAULT_EMBED_ACTION.to_string(),
        );
    };
    let mut found: Vec<String> = Vec::new();
    for cap in re.captures_iter(html) {
        if let Some(m) = cap.get(1) {
            let val = m.as_str().to_string();
            if !found.contains(&val) {
                found.push(val);
            }
        }
    }
    if found.len() >= 2 {
        // In Otakudesu inline script, embed action appears first and nonce action second.
        (found[1].clone(), found[0].clone())
    } else {
        (
            DEFAULT_NONCE_ACTION.to_string(),
            DEFAULT_EMBED_ACTION.to_string(),
        )
    }
}

fn fetch_or_cached_nonce(ajax_url: &str, referer: &str, action: &str) -> Option<(String, bool)> {
    if let Some(cached) = host::kv_get(KV_NONCE_KEY) {
        if !cached.is_empty() {
            return Some((cached, true));
        }
    }
    fetch_fresh_nonce(ajax_url, referer, action).map(|n| (n, false))
}

fn fetch_fresh_nonce(ajax_url: &str, referer: &str, action: &str) -> Option<String> {
    let resp = host::http_post_form(
        ajax_url,
        &[("action", action)],
        vec![("Referer".to_string(), referer.to_string())],
    )
    .ok()?;
    let parsed: AjaxResponse = serde_json::from_str(&resp.body).ok()?;
    let nonce = parsed.data?;
    if !nonce.is_empty() {
        host::kv_set(KV_NONCE_KEY, &nonce);
        Some(nonce)
    } else {
        None
    }
}

fn fetch_mirror_iframe(
    ajax_url: &str,
    referer: &str,
    action: &str,
    nonce: &str,
    mirror: &MirrorItem,
) -> Option<String> {
    let raw_json = lumen_ext_sdk::base64::engine::general_purpose::STANDARD
        .decode(mirror.data_content.trim())
        .ok()?;
    let payload: MirrorPayload = serde_json::from_slice(&raw_json).ok()?;
    let id_str = payload.id.to_string();
    let i_str = payload.i.to_string();

    let resp = host::http_post_form(
        ajax_url,
        &[
            ("id", &id_str),
            ("i", &i_str),
            ("q", &payload.q),
            ("nonce", nonce),
            ("action", action),
        ],
        vec![("Referer".to_string(), referer.to_string())],
    )
    .ok()?;
    let parsed: AjaxResponse = serde_json::from_str(&resp.body).ok()?;
    let encoded_html = parsed.data?;
    let html_bytes = lumen_ext_sdk::base64::engine::general_purpose::STANDARD
        .decode(encoded_html.trim())
        .ok()?;
    let iframe_html = String::from_utf8(html_bytes).ok()?;
    let re = Regex::new(r#"(?i)src=["']([^"']+)["']"#).ok()?;
    re.captures(&iframe_html)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

fn is_supported_mirror(server: &str) -> bool {
    let s = server.to_ascii_lowercase();
    s.contains("odcdn")
        || s.contains("filedon")
        || s.contains("vidhide")
        || s.contains("pdrain")
        || s.contains("odstream")
        || s.contains("otaku")
        || s.contains("ondesu")
        || s.contains("mp4")
        || s.contains("desu")
}

fn mirror_reliability_rank(server: &str) -> u32 {
    let s = server.to_ascii_lowercase();
    if s.contains("odcdn") {
        5
    } else if s.contains("filedon") {
        4
    } else if s.contains("vidhide") || s.contains("pdrain") {
        3
    } else if s.contains("odstream") || s.contains("mp4") {
        2
    } else {
        1
    }
}

fn stream_reliability_rank(src: &VideoSource) -> u32 {
    let u = src.url.to_ascii_lowercase();
    if u.contains("odcloud.net") || u.contains("r2.cloudflarestorage.com") {
        4
    } else if u.contains("archive.org") || u.contains("pixeldrain.com") {
        3
    } else if u.contains("googlevideo.com") {
        // Blogger/GoogleVideo URLs extracted server-side are often IP-bound to the embed server.
        0
    } else {
        2
    }
}

fn quality_rank(q: &str) -> u32 {
    if q.contains("1080") {
        4
    } else if q.contains("720") {
        3
    } else if q.contains("480") {
        2
    } else if q.contains("360") {
        1
    } else {
        0
    }
}
