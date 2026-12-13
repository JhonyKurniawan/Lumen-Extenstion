use lumen_ext_sdk::host;
use lumen_ext_sdk::html::unescape_html;
use lumen_model::{StreamKind, Subtitle, VideoSource};
use regex::Regex;
use serde_json::Value;

/// Resolves an embed/player URL into one or more directly playable `VideoSource`s.
pub fn resolve_embed(
    embed_url: &str,
    referer: &str,
    server: &str,
    quality: Option<String>,
) -> Vec<VideoSource> {
    let trimmed = embed_url.trim();
    let lower = trimmed.to_ascii_lowercase();

    // Fast-path: if the embed URL is ALREADY a direct video file/playlist (e.g.
    // `https://s0.wibufile.com/video01/...mp4`), never download it as HTML!
    if is_direct_media_file_url(&lower) {
        let inferred_q = quality.or_else(|| detect_quality_label(trimmed));
        return vec![make_source(
            trimmed.to_string(),
            server,
            &inferred_q,
            &[],
            Vec::new(),
        )];
    }

    if lower.contains("pixeldrain.com/u/") || lower.contains("pixeldrain.com/l/") {
        if let Some(src) = resolve_pixeldrain(trimmed, server, quality.clone()) {
            return vec![src];
        }
    }

    let headers = vec![("Referer".to_string(), referer.to_string())];
    let Ok(resp) = host::http_get(trimmed, headers) else {
        return Vec::new();
    };
    if resp.status >= 400 || resp.body.is_empty() {
        return Vec::new();
    }

    let mut sources = extract_from_html(&resp.body, &resp.final_url, server, quality.clone());

    // Wibufile embed pages load their MP4 URL via an AJAX call to `//api.wibufile.com/api/?...`.
    if sources.is_empty() && resp.final_url.to_ascii_lowercase().contains("wibufile.com") {
        sources = resolve_wibufile_api(&resp.body, &resp.final_url, server, &quality);
    }

    sources
}

/// Pure parser usable both at runtime (inside WASM) and in offline fixture tests.
pub fn extract_from_html(
    html: &str,
    page_url: &str,
    server: &str,
    quality: Option<String>,
) -> Vec<VideoSource> {
    let mut results = Vec::new();
    let origin = url_origin(page_url);
    let mut play_headers = Vec::new();
    if let Some(ref orig) = origin {
        play_headers.push(("Referer".to_string(), format!("{orig}/")));
        play_headers.push(("Origin".to_string(), orig.clone()));
    }

    // 1. Icefile-style inline JSON `"sources":[{"url":"/api/v1/media/...","res":"1920 × 1080",...}]`
    extract_icefile_sources(
        html,
        origin.as_deref(),
        server,
        &quality,
        &play_headers,
        &mut results,
    );

    // 2. Filedon-style Inertia `data-page="..."` JSON with signed R2/S3 `props.url`
    if results.is_empty() {
        extract_filedon_sources(html, server, &quality, &mut results);
    }

    // 3. Direct <source src="..."> (otakuwatch7, desustream blogger wrapper, mp4upload)
    if results.is_empty() {
        if let Ok(re) = Regex::new(r#"(?i)<source[^>]+src=["']([^"']+)["']"#) {
            for cap in re.captures_iter(html) {
                if let Some(raw) = cap.get(1) {
                    let url = unescape_html(raw.as_str()).trim().to_string();
                    if is_playable_url(&url) {
                        push_unique(
                            &mut results,
                            make_source(url, server, &quality, &play_headers, Vec::new()),
                        );
                    }
                }
            }
        }
    }

    // 3b. Blogger (`blogger.com/video.g`) unicode-escaped `googlevideo.com/videoplayback` streams
    if results.is_empty() {
        extract_blogger_sources(html, server, &quality, &mut results);
    }

    // 4. Direct JS file:"..." / src:"..." or variable assignment `const videoURL = "..."`
    //    (odstream/arcg archive.org, odcdn/odcloud lazy player, jwplayer, mp4upload)
    if results.is_empty() {
        if let Ok(re) = Regex::new(
            r#"(?i)(?:video_?url|stream_?url|mp4_?url|hls_?url|file|src)\s*[:=]\s*["'](https?://[^"'\s]+(?:\.m3u8|\.mp4|\.mkv|videoplayback)[^"'\s]*)["']"#,
        ) {
            for cap in re.captures_iter(html) {
                if let Some(raw) = cap.get(1) {
                    let url = unescape_html(raw.as_str()).trim().to_string();
                    let inferred_q = quality.clone().or_else(|| detect_quality_label(&url));
                    push_unique(
                        &mut results,
                        make_source(url, server, &inferred_q, &play_headers, Vec::new()),
                    );
                }
            }
        }
    }

    // 5. Packed Dean Edwards JS (vidhide / odvidhide / morencius / filelions / streamwish / earnvids)
    if results.is_empty() {
        if let Some(unpacked) = unpack_packer_script(html) {
            extract_urls_from_unpacked(
                &unpacked,
                origin.as_deref(),
                server,
                &quality,
                &play_headers,
                &mut results,
            );
        }
    }

    results
}

fn extract_icefile_sources(
    html: &str,
    origin: Option<&str>,
    server: &str,
    default_quality: &Option<String>,
    headers: &[(String, String)],
    out: &mut Vec<VideoSource>,
) {
    let Some(pos) = html.find("\"sources\":[") else {
        return;
    };
    let tail = &html[pos + "\"sources\":".len()..];
    let Some(arr_slice) = extract_balanced_array(tail) else {
        return;
    };
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(arr_slice) else {
        return;
    };

    for item in items {
        let Some(raw_url) = item.get("url").and_then(Value::as_str) else {
            continue;
        };
        let url = if raw_url.starts_with('/') {
            let Some(orig) = origin else {
                continue;
            };
            format!("{orig}{raw_url}")
        } else {
            raw_url.to_string()
        };
        if !is_playable_url(&url) {
            continue;
        }
        let quality = item
            .get("res")
            .and_then(Value::as_str)
            .and_then(detect_quality_label)
            .or_else(|| {
                item.get("label")
                    .and_then(Value::as_str)
                    .and_then(detect_quality_label)
            })
            .or_else(|| default_quality.clone())
            .or_else(|| {
                item.get("label")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            });
        push_unique(out, make_source(url, server, &quality, headers, Vec::new()));
    }
}

fn extract_filedon_sources(
    html: &str,
    server: &str,
    default_quality: &Option<String>,
    out: &mut Vec<VideoSource>,
) {
    let Some(pos) = html.find("data-page=\"") else {
        return;
    };
    let rest = &html[pos + "data-page=\"".len()..];
    let Some(end) = rest.find('"') else {
        return;
    };
    let decoded = unescape_html(&rest[..end]);
    let Ok(val) = serde_json::from_str::<Value>(&decoded) else {
        return;
    };
    let Some(props) = val.get("props") else {
        return;
    };
    let Some(url) = props.get("url").and_then(Value::as_str) else {
        return;
    };
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return;
    }
    let quality = props
        .get("files")
        .and_then(|f| f.get("name"))
        .and_then(Value::as_str)
        .and_then(detect_quality_label)
        .or_else(|| detect_quality_label(url))
        .or_else(|| default_quality.clone());

    push_unique(
        out,
        VideoSource {
            url: url.to_string(),
            kind: if url.to_ascii_lowercase().contains(".m3u8") {
                StreamKind::Hls
            } else {
                StreamKind::Mp4
            },
            quality,
            server: server.to_string(),
            headers: Vec::new(),
            subtitles: Vec::new(),
        },
    );
}

fn extract_blogger_sources(
    html: &str,
    server: &str,
    default_quality: &Option<String>,
    out: &mut Vec<VideoSource>,
) {
    if !html.contains("googlevideo.com/videoplayback") {
        return;
    }
    let Ok(re) = Regex::new(r#"https://[^"'&\\\s<>]+googlevideo\.com/videoplayback[^"'&<>]+"#)
    else {
        return;
    };
    for m in re.find_iter(html) {
        let decoded = unescape_html(m.as_str())
            .replace("\\u003d", "=")
            .replace("\\u003D", "=")
            .replace("\\u0026", "&")
            .replace("\\u002f", "/")
            .replace("\\u002F", "/")
            .replace("\\/", "/");
        if !decoded.starts_with("https://")
            || decoded.len() < 40
            || !decoded.contains("mime=video/mp4")
        {
            continue;
        }
        let itag_q = if decoded.contains("itag=37") {
            Some("1080p".to_string())
        } else if decoded.contains("itag=22") {
            Some("720p".to_string())
        } else if decoded.contains("itag=18") {
            Some("360p".to_string())
        } else {
            None
        };
        let quality = default_quality.clone().or(itag_q);
        // Blogger repeats the same itag across multiple fallback arrays in the page JSON;
        // keep only one clean MP4 entry per (server, quality).
        if out
            .iter()
            .any(|s| s.server == server && s.quality == quality)
        {
            continue;
        }
        push_unique(
            out,
            VideoSource {
                url: decoded,
                kind: StreamKind::Mp4,
                quality,
                server: server.to_string(),
                headers: Vec::new(),
                subtitles: Vec::new(),
            },
        );
    }
}

fn resolve_wibufile_api(
    embed_html: &str,
    embed_url: &str,
    server: &str,
    default_quality: &Option<String>,
) -> Vec<VideoSource> {
    let Ok(re) = Regex::new(r#"url\s*:\s*["']((?:https?:)?//api\.wibufile\.com/api/\?[^"']+)["']"#)
    else {
        return Vec::new();
    };
    let Some(raw_api) = re
        .captures(embed_html)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().trim())
    else {
        return Vec::new();
    };
    let api_url = if raw_api.starts_with("//") {
        format!("https:{raw_api}")
    } else {
        raw_api.to_string()
    };
    let headers = vec![
        ("Referer".to_string(), embed_url.to_string()),
        ("X-Requested-With".to_string(), "XMLHttpRequest".to_string()),
    ];
    let Ok(resp) = host::http_get(&api_url, headers) else {
        return Vec::new();
    };
    if resp.status >= 400 || resp.body.is_empty() {
        return Vec::new();
    }
    extract_wibufile_api_json(&resp.body, server, default_quality)
}

fn extract_wibufile_api_json(
    json_body: &str,
    server: &str,
    default_quality: &Option<String>,
) -> Vec<VideoSource> {
    let Ok(val) = serde_json::from_str::<Value>(json_body) else {
        return Vec::new();
    };
    let Some(items) = val.get("sources").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let Some(raw_url) = item
            .get("file")
            .or_else(|| item.get("url"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let url = raw_url.trim().to_string();
        if !url.starts_with("http://") && !url.starts_with("https://") {
            continue;
        }
        let quality = item
            .get("label")
            .and_then(Value::as_str)
            .and_then(detect_quality_label)
            .or_else(|| detect_quality_label(&url))
            .or_else(|| default_quality.clone());
        push_unique(&mut out, make_source(url, server, &quality, &[], Vec::new()));
    }
    out
}

fn is_direct_media_file_url(lower_url: &str) -> bool {
    if !(lower_url.starts_with("http://") || lower_url.starts_with("https://")) {
        return false;
    }
    let path_only = lower_url.split(['?', '#']).next().unwrap_or("");
    path_only.ends_with(".mp4")
        || path_only.ends_with(".m3u8")
        || path_only.ends_with(".mkv")
        || path_only.ends_with(".webm")
}

fn unpack_packer_script(html: &str) -> Option<String> {
    let start = html.find("eval(function(p,a,c,k,e,d)")?;
    let tail = &html[start..];
    let end = tail.find("</script>").unwrap_or(tail.len());
    let script = tail[..end].trim();
    // Strip leading `eval(` and matching trailing `)` and wrap in `(...)` so JS parses it as an
    // expression (a bare `function(...)` statement is a SyntaxError in JS engines like Boa).
    let inner = script.strip_prefix("eval(")?;
    let trimmed = inner.trim_end().trim_end_matches(';').trim_end();
    let expr = trimmed.strip_suffix(')')?;
    let wrapped = format!("({expr})");
    host::js_eval(&wrapped, "").ok().filter(|s| !s.is_empty())
}

fn extract_urls_from_unpacked(
    unpacked: &str,
    origin: Option<&str>,
    server: &str,
    quality: &Option<String>,
    headers: &[(String, String)],
    out: &mut Vec<VideoSource>,
) {
    let subtitles = extract_subtitles_from_js(unpacked, origin);
    if let Ok(re) = Regex::new(r#"https?://[^"'\s\\]+(?:\.m3u8|\.mp4)[^"'\s\\]*"#) {
        for m in re.find_iter(unpacked) {
            let url = unescape_html(m.as_str());
            if !url.contains("thumb") && !url.contains("preview") && !url.ends_with(".vtt") {
                push_unique(
                    out,
                    make_source(url, server, quality, headers, subtitles.clone()),
                );
            }
        }
    }
    if let Some(orig) = origin {
        if let Ok(re) = Regex::new(r#"["'](/[^"'\s\\]+(?:\.m3u8|\.mp4)[^"'\s\\]*)["']"#) {
            for cap in re.captures_iter(unpacked) {
                if let Some(rel) = cap.get(1) {
                    let url = format!("{orig}{}", unescape_html(rel.as_str()));
                    push_unique(
                        out,
                        make_source(url, server, quality, headers, subtitles.clone()),
                    );
                }
            }
        }
    }
}

fn extract_subtitles_from_js(js: &str, origin: Option<&str>) -> Vec<Subtitle> {
    let mut subs = Vec::new();
    let Ok(re) = Regex::new(r#"(https?://[^"'\s\\]+\.(?:vtt|srt)[^"'\s\\]*)"#) else {
        return subs;
    };
    for cap in re.captures_iter(js) {
        let Some(m) = cap.get(1) else {
            continue;
        };
        let url = unescape_html(m.as_str());
        if url.contains("thumb")
            || url.contains("sprite")
            || subs.iter().any(|s: &Subtitle| s.url == url)
        {
            continue;
        }
        let fmt = if url.to_ascii_lowercase().contains(".srt") {
            "srt"
        } else {
            "vtt"
        };
        let (lang, label) = if url.to_ascii_lowercase().contains("ind") {
            ("id", "Indonesia")
        } else if url.to_ascii_lowercase().contains("eng") {
            ("en", "English")
        } else {
            ("und", "Subtitle")
        };
        subs.push(Subtitle {
            url,
            lang: lang.to_string(),
            label: label.to_string(),
            format: fmt.to_string(),
        });
    }
    if subs.is_empty() {
        if let Some(orig) = origin {
            if let Ok(rel_re) = Regex::new(r#"["'](/[^"'\s\\]+\.(?:vtt|srt)[^"'\s\\]*)["']"#) {
                for cap in rel_re.captures_iter(js) {
                    let Some(m) = cap.get(1) else {
                        continue;
                    };
                    let raw = unescape_html(m.as_str());
                    if raw.contains("thumb") || raw.contains("sprite") {
                        continue;
                    }
                    let url = format!("{orig}{raw}");
                    if subs.iter().any(|s| s.url == url) {
                        continue;
                    }
                    let fmt = if raw.to_ascii_lowercase().contains(".srt") {
                        "srt"
                    } else {
                        "vtt"
                    };
                    subs.push(Subtitle {
                        url,
                        lang: "id".to_string(),
                        label: "Subtitle".to_string(),
                        format: fmt.to_string(),
                    });
                }
            }
        }
    }
    subs
}

fn resolve_pixeldrain(url: &str, server: &str, quality: Option<String>) -> Option<VideoSource> {
    let id = url.split("/u/").nth(1)?.split(['?', '#', '/']).next()?;
    if id.is_empty() {
        return None;
    }
    Some(VideoSource {
        url: format!("https://pixeldrain.com/api/file/{id}"),
        kind: StreamKind::Mp4,
        quality,
        server: server.to_string(),
        headers: Vec::new(),
        subtitles: Vec::new(),
    })
}

fn make_source(
    url: String,
    server: &str,
    quality: &Option<String>,
    headers: &[(String, String)],
    subtitles: Vec<Subtitle>,
) -> VideoSource {
    let lower = url.to_ascii_lowercase();
    let kind = if lower.contains(".m3u8") {
        StreamKind::Hls
    } else {
        StreamKind::Mp4
    };
    let final_headers = if lower.contains("googlevideo.com")
        || lower.contains("archive.org")
        || lower.contains("r2.cloudflarestorage.com")
        || lower.contains("odcloud.net")
        || lower.contains("wibufile.com")
    {
        Vec::new()
    } else {
        headers.to_vec()
    };
    VideoSource {
        url,
        kind,
        quality: quality.clone(),
        server: server.to_string(),
        headers: final_headers,
        subtitles,
    }
}

fn is_playable_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://"))
        && (lower.contains(".mp4")
            || lower.contains(".m3u8")
            || lower.contains(".mkv")
            || lower.contains("/api/v1/media/")
            || lower.contains("videoplayback")
            || lower.contains("mime=video"))
}

fn detect_quality_label(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    for tag in ["2160p", "1440p", "1080p", "720p", "480p", "360p", "240p"] {
        if lower.contains(tag) {
            return Some(tag.to_string());
        }
    }
    for (needle, label) in [
        ("2160", "2160p"),
        ("1440", "1440p"),
        ("1080", "1080p"),
        ("fullhd", "1080p"),
        ("720", "720p"),
        ("mp4hd", "720p"),
        ("480", "480p"),
        ("360", "360p"),
    ] {
        if lower.contains(needle) {
            return Some(label.to_string());
        }
    }
    None
}

fn extract_balanced_array(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    if bytes.first() != Some(&b'[') {
        return None;
    }
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&s[..=i]);
                }
            }
            _ => {}
        }
    }
    None
}

fn url_origin(url: &str) -> Option<String> {
    let scheme_end = url.find("://")?;
    let rest = &url[scheme_end + 3..];
    let host_end = rest.find('/').unwrap_or(rest.len());
    Some(format!("{}{}", &url[..scheme_end + 3], &rest[..host_end]))
}

fn push_unique(list: &mut Vec<VideoSource>, item: VideoSource) {
    if !list.iter().any(|existing| existing.url == item.url) {
        list.push(item);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_ext_sdk::host::mock::{with_host, NativeHostBridge};
    use lumen_model::{HttpRequest, HttpResponse};

    struct TestBridge;
    impl NativeHostBridge for TestBridge {
        fn http_fetch(&self, _req: &HttpRequest) -> Result<HttpResponse, String> {
            Err("no network in unit test".into())
        }
        fn js_eval(&self, _code: &str, _input: &str) -> Result<String, String> {
            Ok(r#"var links={"hls2":"https://cdn.vidhide.test/stream/master.m3u8?t=abc"};var tracks=[{"file":"https://cdn.vidhide.test/sub/ind.vtt","label":"Indonesian"}];"#.into())
        }
    }

    #[test]
    fn extracts_otakuwatch_blogger_mp4() {
        let html = r#"<video><source src="https://rr4---sn.googlevideo.com/videoplayback?id=1&amp;mime=video/mp4" type="video/mp4"></video>"#;
        let sources = extract_from_html(
            html,
            "https://desustream.com/dstream/otakuwatch7/new/hd/index.php?id=abc",
            "otakuwatch7hd",
            Some("720p".into()),
        );
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].kind, StreamKind::Mp4);
        assert_eq!(
            sources[0].url,
            "https://rr4---sn.googlevideo.com/videoplayback?id=1&mime=video/mp4"
        );
    }

    #[test]
    fn extracts_icefile_json_sources() {
        let html = r#"<script>const data={"sources":[{"kind":"ori","label":"Original","url":"\/api\/v1\/media\/abc\/123\/original\/1\/file.mkv","res":"1920 × 1080"},{"kind":"mp4","label":"720p","url":"\/api\/v1\/media\/abc\/123\/mp4\/720\/file.mp4","res":"1280 × 720"}]};</script>"#;
        let sources =
            extract_from_html(html, "https://icefile.biz.id/embed/abc/123", "VIP HD", None);
        assert_eq!(sources.len(), 2);
        assert_eq!(
            sources[0].url,
            "https://icefile.biz.id/api/v1/media/abc/123/original/1/file.mkv"
        );
        assert_eq!(sources[0].quality.as_deref(), Some("1080p"));
        assert_eq!(sources[1].quality.as_deref(), Some("720p"));
    }

    #[test]
    fn extracts_filedon_inertia_r2_source() {
        let html = r#"<div id="app" data-page="{&quot;props&quot;:{&quot;url&quot;:&quot;https://abc.r2.cloudflarestorage.com/filedon/ep09-1080p.mkv&quot;,&quot;files&quot;:{&quot;name&quot;:&quot;ANIME-09-1080p.mkv&quot;}}}"></div>"#;
        let sources =
            extract_from_html(html, "https://filedon.co/embed/xyz", "VIP STREAMING", None);
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].quality.as_deref(), Some("1080p"));
        assert_eq!(sources[0].kind, StreamKind::Mp4);
        assert!(sources[0].headers.is_empty());
    }

    #[test]
    fn extracts_odstream_archive_mp4() {
        let html = r#"<script>jwplayer("v").setup({file:"https://archive.org/download/test/ep12.mp4",type:"mp4"});</script>"#;
        let sources = extract_from_html(
            html,
            "https://desustream.net/dstream/arcg/?id=xyz",
            "odstreamhd",
            Some("720p".into()),
        );
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].url, "https://archive.org/download/test/ep12.mp4");
        assert_eq!(sources[0].kind, StreamKind::Mp4);
    }

    #[test]
    fn unpacks_vidhide_packed_js_with_subtitles() {
        let html =
            r#"<script>eval(function(p,a,c,k,e,d){return p}('packed',1,1,['a'],0,{}));</script>"#;
        let sources = with_host(TestBridge, || {
            extract_from_html(
                html,
                "https://morencius.com/embed/kf1msqgynjtj",
                "Morencius",
                Some("1080p".into()),
            )
        });
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].kind, StreamKind::Hls);
        assert_eq!(
            sources[0].url,
            "https://cdn.vidhide.test/stream/master.m3u8?t=abc"
        );
        assert_eq!(sources[0].subtitles.len(), 1);
        assert_eq!(sources[0].subtitles[0].lang, "id");
    }

    #[test]
    fn extracts_odcdn_multiline_video_url_assignment() {
        let html = r#"
<script>
const videoURL =
    "https://cdn.odcloud.net/anime/Otakudesu.io_TINC--12_End_720pv2.mp4";
</script>"#;
        let sources = extract_from_html(
            html,
            "https://desustream.net/dstream/odcdn/?id=abc123",
            "odcdn",
            None,
        );
        assert_eq!(sources.len(), 1);
        assert_eq!(
            sources[0].url,
            "https://cdn.odcloud.net/anime/Otakudesu.io_TINC--12_End_720pv2.mp4"
        );
        assert_eq!(sources[0].kind, StreamKind::Mp4);
        assert_eq!(sources[0].quality.as_deref(), Some("720p"));
        assert!(sources[0].headers.is_empty());
    }

    #[test]
    fn resolves_direct_wibufile_mp4_without_fetching_html() {
        let sources = resolve_embed(
            "https://s0.wibufile.com/video01/Gachiakuta-24-END-FULLHD-SAMEHADAKU.CARE.mp4",
            "https://v2.samehadaku.how/",
            "Wibufile 1080p",
            None,
        );
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].kind, StreamKind::Mp4);
        assert_eq!(sources[0].quality.as_deref(), Some("1080p"));
        assert!(sources[0].headers.is_empty());
    }

    #[test]
    fn extracts_blogger_unicode_escaped_googlevideo_stream() {
        let html = r#"&quot;https://rr2---sn-cp1oxu-2ahs.googlevideo.com/videoplayback?expire\u003d1797210488\u0026itag\u003d18\u0026mime\u003dvideo/mp4&quot;"#;
        let sources = extract_from_html(
            html,
            "https://www.blogger.com/video.g?token=abc",
            "Blogspot",
            None,
        );
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].quality.as_deref(), Some("360p"));
        assert!(sources[0].url.contains("expire=1797210488&itag=18&mime=video/mp4"));
    }

    #[test]
    fn extracts_wibufile_api_json_sources() {
        let json = r#"{"status":"ok","sources":[{"file":"https:\/\/s0.wibufile.com\/video01\/Ep-24-480p.mp4","type":"video\/mp4","label":"Original"}]}"#;
        let sources = extract_wibufile_api_json(json, "Wibufile 480p", &None);
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].url, "https://s0.wibufile.com/video01/Ep-24-480p.mp4");
        assert_eq!(sources[0].quality.as_deref(), Some("480p"));
    }

    #[test]
    fn resolves_pixeldrain_api_url() {
        let sources = resolve_embed(
            "https://pixeldrain.com/u/abcd1234",
            "https://otakudesu.blog/",
            "pdrain",
            Some("480p".into()),
        );
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].url, "https://pixeldrain.com/api/file/abcd1234");
    }
}
