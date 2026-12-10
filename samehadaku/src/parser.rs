use lumen_ext_sdk::html::{attr_of, parse_document, select, select_in, text_of, unescape_html};
use lumen_ext_sdk::regex::Regex;
use lumen_model::{
    Episode, ExtensionError, ExtensionErrorKind, FilterDef, FilterKind, FilterOption, MediaDetails,
    MediaKind, MediaRef, Page, ScheduleDay, SearchInput,
};

pub const SOURCE_ID: &str = "samehadaku";

pub fn extract_slug(href: &str, segment: &str) -> Option<String> {
    let cleaned = href.split(['?', '#']).next()?;
    if segment.is_empty() {
        let slug = cleaned.trim_end_matches('/').rsplit('/').next()?;
        if slug.is_empty() || slug.contains('.') {
            return None;
        }
        return Some(slug.to_string());
    }
    let needle = format!("/{segment}/");
    let rest = cleaned.split(&needle).nth(1)?;
    let slug = rest.trim_matches('/').split('/').next()?;
    if slug.is_empty() {
        return None;
    }
    Some(slug.to_string())
}

pub fn clean_text(raw: &str) -> String {
    unescape_html(raw)
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn clean_title(raw: &str) -> String {
    let cleaned = clean_text(raw);
    for suffix in [" Subtitle Indonesia", " Sub Indo"] {
        if let Some(stripped) = cleaned.strip_suffix(suffix) {
            return stripped.trim().to_string();
        }
    }
    cleaned
}

pub fn slice_window<'a>(html: &'a str, start_markers: &[&str], end_markers: &[&str]) -> &'a str {
    let start = start_markers
        .iter()
        .find_map(|m| html.find(m))
        .map(|pos| html[..pos].rfind('<').unwrap_or(pos));
    let Some(start_idx) = start else {
        return html;
    };
    let tail = &html[start_idx..];
    let end_rel = end_markers
        .iter()
        .filter_map(|m| tail.find(m))
        .filter(|&rel| rel > 0)
        .min()
        .unwrap_or(tail.len());
    &tail[..end_rel]
}

pub fn parse_anime_list(html: &str) -> Result<Page<MediaRef>, ExtensionError> {
    let window = slice_window(
        html,
        &["class=\"relat\"", "class=\"animepost", "<main", "id=\"main"],
        &["<aside", "id=\"sidebar", "<footer"],
    );
    let doc = parse_document(window);
    let mut items = Vec::new();

    for card in select(&doc, "article.animepost, div.animposx") {
        let Some(link) = select_in(card, "a[href*='/anime/']").into_iter().next() else {
            continue;
        };
        let Some(href) = attr_of(link, "href") else {
            continue;
        };
        let Some(id) = extract_slug(href, "anime") else {
            continue;
        };
        if items.iter().any(|m: &MediaRef| m.id == id) {
            continue;
        }
        let title = select_in(card, "div.title h2, h2.entry-title, h3, .title")
            .into_iter()
            .next()
            .map(|el| clean_title(&text_of(el)))
            .filter(|s| !s.is_empty())
            .or_else(|| {
                attr_of(link, "title")
                    .map(clean_title)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| id.replace('-', " "));

        let cover_url = select_in(card, "img").into_iter().next().and_then(|img| {
            for a in ["data-src", "data-lazy-src", "src"] {
                if let Some(v) = attr_of(img, a) {
                    let t = v.trim();
                    if !t.is_empty() && !t.starts_with("data:") {
                        return Some(t.to_string());
                    }
                }
            }
            None
        });

        items.push(MediaRef {
            source_id: SOURCE_ID.to_string(),
            id,
            kind: MediaKind::Anime,
            title,
            cover_url,
            url: href.to_string(),
            duration: None,
        });
    }

    let has_next = !items.is_empty()
        && !select(
            &doc,
            "a.next.page-numbers, i#nextpagination, a.arrow_pag[href*='/page/'], a[rel='next']",
        )
        .is_empty();

    Ok(Page { items, has_next })
}

pub fn parse_details(
    html: &str,
    slug: &str,
    page_url: &str,
) -> Result<MediaDetails, ExtensionError> {
    let window = slice_window(
        html,
        &["<h1", "<main", "id=\"main"],
        &[
            "Rekomendasi",
            "Anime Lainnya",
            "id=\"comments\"",
            "<aside",
            "<footer",
        ],
    );
    let doc = parse_document(window);

    let title = select(&doc, "h1")
        .into_iter()
        .map(|el| clean_title(&text_of(el)))
        .find(|s| !s.is_empty())
        .unwrap_or_else(|| slug.replace('-', " "));

    let cover_url = extract_og_image(html).or_else(|| {
        select(&doc, "img[src*='/wp-content/uploads/']")
            .into_iter()
            .next()
            .and_then(|img| attr_of(img, "src").map(str::to_string))
    });

    let paragraphs: Vec<String> = select(&doc, "div.entry-content-single p, div.entry-content p")
        .into_iter()
        .map(|p| clean_text(&text_of(p)))
        .filter(|s| s.len() >= 12)
        .collect();
    let synopsis = if paragraphs.is_empty() {
        None
    } else {
        Some(paragraphs.join("\n\n"))
    };

    let mut genres = Vec::new();
    for a in select(&doc, "a[href*='/genre/']") {
        let t = clean_text(&text_of(a));
        if !t.is_empty()
            && t.len() <= 30
            && !genres.iter().any(|g: &String| g.eq_ignore_ascii_case(&t))
        {
            genres.push(t);
            if genres.len() >= 12 {
                break;
            }
        }
    }

    let status = extract_info_value(window, &["Status"]);
    let duration = extract_info_value(window, &["Durasi", "Duration"]);
    let year = extract_info_value(window, &["Released", "Rilis"])
        .as_deref()
        .and_then(extract_year);
    let rating = select(&doc, "span[itemprop='ratingValue'], .score, .rtg")
        .into_iter()
        .find_map(|el| {
            let txt = clean_text(&text_of(el));
            let re = Regex::new(r"(\d(?:\.\d{1,2})?)").ok()?;
            re.captures(&txt)
                .and_then(|c| c.get(1))
                .and_then(|m| m.as_str().parse::<f32>().ok())
                .filter(|&v| v > 0.0 && v <= 10.0)
        });

    Ok(MediaDetails {
        reference: MediaRef {
            source_id: SOURCE_ID.to_string(),
            id: slug.to_string(),
            kind: MediaKind::Anime,
            title,
            cover_url,
            url: page_url.to_string(),
            duration: None,
        },
        synopsis,
        genres,
        status,
        year,
        rating,
        duration,
        uploader: None,
        schedule_hint: None,
    })
}

pub fn parse_episodes(html: &str) -> Result<Vec<Episode>, ExtensionError> {
    let window = slice_window(
        html,
        &["<h1", "<main", "id=\"main"],
        &[
            "Rekomendasi",
            "Anime Lainnya",
            "id=\"comments\"",
            "<aside",
            "<footer",
        ],
    );
    let doc = parse_document(window);
    let ep_re = Regex::new(r"(?i)episode[- ]+(\d+(?:\.\d+)?)").ok();
    let mut episodes: Vec<Episode> = Vec::new();

    for a in select(&doc, "a[href*='-episode-']") {
        let Some(href) = attr_of(a, "href") else {
            continue;
        };
        if href.contains("#comment") {
            continue;
        }
        let Some(id) = extract_slug(href, "") else {
            continue;
        };
        if !id.contains("-episode-") || episodes.iter().any(|e| e.id == id) {
            continue;
        }
        let link_text = clean_text(&text_of(a));
        let number = ep_re
            .as_ref()
            .and_then(|re| {
                re.captures(&id)
                    .or_else(|| re.captures(&link_text))
                    .and_then(|c| c.get(1))
                    .and_then(|m| m.as_str().parse::<f32>().ok())
            })
            .unwrap_or((episodes.len() + 1) as f32);

        let title = if link_text.len() > 4 && !link_text.bytes().all(|b| b.is_ascii_digit()) {
            Some(link_text)
        } else {
            Some(format!("Episode {}", format_ep_num(number)))
        };

        episodes.push(Episode {
            id,
            number,
            title,
            released_at: None,
        });
    }

    if episodes.is_empty() {
        return Err(ExtensionError::new(
            ExtensionErrorKind::Parse,
            "daftar episode Samehadaku tidak ditemukan",
        ));
    }
    episodes.sort_by(|a, b| a.number.total_cmp(&b.number));
    Ok(episodes)
}

/// Extracts `(server_label, embed_url)` pairs from `div.player-server-btn[data-embed]` elements.
pub fn parse_embed_buttons(html: &str) -> Vec<(String, String)> {
    let doc = parse_document(html);
    let src_re = Regex::new(r#"(?i)src=["']([^"']+)["']"#).ok();
    let mut out = Vec::new();

    for btn in select(
        &doc,
        "div.player-server-btn[data-embed], div.east_player_option[data-embed]",
    ) {
        let Some(raw_embed) = attr_of(btn, "data-embed") else {
            continue;
        };
        let decoded = unescape_html(raw_embed);
        let Some(url) = src_re
            .as_ref()
            .and_then(|re| re.captures(&decoded))
            .and_then(|c| c.get(1))
            .map(|m| unescape_html(m.as_str()).trim().to_string())
        else {
            continue;
        };
        if !url.starts_with("http://") && !url.starts_with("https://") {
            continue;
        }
        if out.iter().any(|(_, u): &(String, String)| u == &url) {
            continue;
        }
        let label = clean_text(&text_of(btn));
        let server = if label.is_empty() {
            "Server".to_string()
        } else {
            label
        };
        out.push((server, url));
    }

    // Fallback: initial active iframe if no data-embed buttons found.
    if out.is_empty() {
        for ifr in select(&doc, "iframe[src]") {
            if let Some(src) = attr_of(ifr, "src") {
                if src.starts_with("http") && !src.contains("googletagmanager") {
                    out.push(("Default".to_string(), src.to_string()));
                }
            }
        }
    }
    out
}

pub fn parse_schedule(html: &str) -> Result<Vec<ScheduleDay>, ExtensionError> {
    let day_map = [
        ("monday", "Senin"),
        ("tuesday", "Selasa"),
        ("wednesday", "Rabu"),
        ("thursday", "Kamis"),
        ("friday", "Jumat"),
        ("saturday", "Sabtu"),
        ("sunday", "Minggu"),
    ];
    let mut days = Vec::new();

    for (i, (key, label)) in day_map.iter().enumerate() {
        let marker = format!("activeDay === '{key}'");
        // Content panel is the second occurrence (first is the day tab button).
        let Some(first) = html.find(&marker) else {
            continue;
        };
        let Some(rel_second) = html[first + marker.len()..].find(&marker) else {
            continue;
        };
        let start = first + marker.len() + rel_second;
        let next_start = day_map
            .get(i + 1)
            .and_then(|(nk, _)| {
                let nm = format!("activeDay === '{nk}'");
                html[start + marker.len()..]
                    .find(&nm)
                    .map(|r| start + marker.len() + r)
            })
            .unwrap_or_else(|| safe_char_boundary(html, html.len().min(start + 35_000)));

        let doc = parse_document(&html[start..next_start]);
        let mut items = Vec::new();
        for a in select(&doc, "a[href*='/anime/']") {
            let Some(href) = attr_of(a, "href") else {
                continue;
            };
            let Some(id) = extract_slug(href, "anime") else {
                continue;
            };
            if items.iter().any(|m: &MediaRef| m.id == id) {
                continue;
            }
            let title = attr_of(a, "title")
                .map(clean_title)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    let t = clean_title(&text_of(a));
                    if t.is_empty() {
                        id.replace('-', " ")
                    } else {
                        t
                    }
                });
            let cover_url = select_in(a, "img")
                .into_iter()
                .next()
                .and_then(|img| attr_of(img, "src").map(str::to_string));
            items.push(MediaRef {
                source_id: SOURCE_ID.to_string(),
                id,
                kind: MediaKind::Anime,
                title,
                cover_url,
                url: href.to_string(),
                duration: None,
            });
        }
        if !items.is_empty() {
            days.push(ScheduleDay {
                weekday: (*label).to_string(),
                items,
            });
        }
    }

    if days.is_empty() {
        return Err(ExtensionError::new(
            ExtensionErrorKind::Parse,
            "jadwal rilis Samehadaku tidak ditemukan",
        ));
    }
    Ok(days)
}

const FALLBACK_GENRES: &[(&str, &str)] = &[
    ("action", "Action"),
    ("adventure", "Adventure"),
    ("comedy", "Comedy"),
    ("drama", "Drama"),
    ("fantasy", "Fantasy"),
    ("horror", "Horror"),
    ("isekai", "Isekai"),
    ("mystery", "Mystery"),
    ("romance", "Romance"),
    ("school", "School"),
    ("sci-fi", "Sci-Fi"),
    ("shounen", "Shounen"),
    ("slice-of-life", "Slice of Life"),
    ("sports", "Sports"),
    ("supernatural", "Supernatural"),
    ("thriller", "Thriller"),
];

fn humanize_slug(slug: &str) -> String {
    slug.split('-')
        .filter(|s| !s.is_empty())
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn push_genre_option(out: &mut Vec<FilterOption>, raw_slug: &str, raw_label: &str) {
    let slug = raw_slug.trim().trim_matches('/').to_ascii_lowercase();
    if slug.is_empty() || out.iter().any(|o| o.value == slug) {
        return;
    }
    let cleaned = clean_text(raw_label);
    let label = if cleaned.is_empty() || cleaned.len() > 40 {
        humanize_slug(&slug)
    } else {
        cleaned
    };
    if !label.is_empty() {
        out.push(FilterOption { value: slug, label });
    }
}

pub fn parse_genres(html: &str) -> Vec<FilterOption> {
    let doc = parse_document(html);
    let mut out = Vec::new();

    // 1. WordPress filter form checkboxes (`<label><input name="genre[]" value="love-polygon"> Love Polygon</label>`).
    for label_el in select(&doc, "label") {
        if let Some(inp) = select_in(label_el, "input[name='genre[]'], input[name='genre']")
            .into_iter()
            .next()
        {
            if let Some(val) = attr_of(inp, "value") {
                push_genre_option(&mut out, val, &text_of(label_el));
            }
        }
    }
    for inp in select(&doc, "input[name='genre[]'], input[name='genre']") {
        if let Some(val) = attr_of(inp, "value") {
            let lbl = attr_of(inp, "title").unwrap_or("");
            push_genre_option(&mut out, val, lbl);
        }
    }

    // 2. Select dropdown fallback (`<select name="genre">`).
    for option in select(&doc, "select[name='genre'] option, select[name='genre[]'] option") {
        if let Some(val) = attr_of(option, "value") {
            push_genre_option(&mut out, val, &text_of(option));
        }
    }

    // 3. Direct genre archive anchors (`<a href=".../genre/<slug>/">`).
    for a in select(&doc, "a[href*='/genre/']") {
        let Some(href) = attr_of(a, "href") else {
            continue;
        };
        let Some(slug) = extract_slug(href, "genre") else {
            continue;
        };
        push_genre_option(&mut out, &slug, &text_of(a));
    }

    out.sort_by(|a, b| {
        a.label
            .to_ascii_lowercase()
            .cmp(&b.label.to_ascii_lowercase())
    });
    out
}

pub fn build_filter_defs(genres: Vec<FilterOption>) -> Vec<FilterDef> {
    let mut defs = vec![
        FilterDef {
            key: "order".to_string(),
            label: "Urutan".to_string(),
            kind: FilterKind::Select,
            options: vec![
                opt("update", "Update terbaru"),
                opt("popular", "Populer"),
                opt("latest", "Rilis terbaru"),
                opt("title", "Judul A–Z"),
                opt("titlereverse", "Judul Z–A"),
            ],
            default_value: "update".to_string(),
            placeholder: None,
        },
        FilterDef {
            key: "status".to_string(),
            label: "Status".to_string(),
            kind: FilterKind::Select,
            options: vec![
                opt("", "Semua status"),
                opt("Currently Airing", "Ongoing"),
                opt("Finished Airing", "Tamat"),
            ],
            default_value: String::new(),
            placeholder: None,
        },
        FilterDef {
            key: "type".to_string(),
            label: "Tipe".to_string(),
            kind: FilterKind::Select,
            options: vec![
                opt("", "Semua tipe"),
                opt("TV", "TV"),
                opt("Movie", "Movie"),
                opt("OVA", "OVA"),
                opt("ONA", "ONA"),
                opt("Special", "Special"),
            ],
            default_value: String::new(),
            placeholder: None,
        },
    ];

    let mut genre_opts = Vec::with_capacity(genres.len().max(FALLBACK_GENRES.len()) + 1);
    genre_opts.push(opt("", "Semua genre"));
    if genres.is_empty() {
        for (val, label) in FALLBACK_GENRES {
            genre_opts.push(opt(val, label));
        }
    } else {
        genre_opts.extend(genres);
    }
    defs.push(FilterDef {
        key: "genre".to_string(),
        label: "Genre".to_string(),
        kind: FilterKind::Select,
        options: genre_opts,
        default_value: String::new(),
        placeholder: Some("Cari genre...".to_string()),
    });
    defs
}

pub fn build_search_url(base_url: &str, input: &SearchInput) -> Option<String> {
    let base = base_url.trim_end_matches('/');
    let q = input.query.trim();
    let order = filter_val(input, "order").unwrap_or("update");
    let status = filter_val(input, "status").unwrap_or("");
    let typ = filter_val(input, "type").unwrap_or("");
    let genre = filter_val(input, "genre").unwrap_or("");

    let has_filter = input.filters.values().any(|v| !v.trim().is_empty());
    if q.is_empty() && !has_filter {
        return None;
    }

    let page_seg = if input.page > 1 {
        format!("page/{}/", input.page)
    } else {
        String::new()
    };

    // Pure genre filter uses the canonical `/genre/<slug>/` archive route linked from anime details.
    if q.is_empty() && status.is_empty() && typ.is_empty() && order == "update" && !genre.is_empty()
    {
        return Some(format!("{base}/genre/{}/{page_seg}", url_encode(genre)));
    }

    let mut params = vec![
        format!("title={}", url_encode(q)),
        format!("status={}", url_encode(status)),
        format!("type={}", url_encode(typ)),
        format!("order={}", url_encode(order)),
    ];
    if !genre.is_empty() {
        params.push(format!("genre%5B%5D={}", url_encode(genre)));
    }
    Some(format!(
        "{base}/daftar-anime-2/{page_seg}?{}",
        params.join("&")
    ))
}

fn safe_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn extract_og_image(html: &str) -> Option<String> {
    let head = &html[..safe_char_boundary(html, 15_000)];
    let re = Regex::new(r#"(?i)property=["']og:image["'][^>]+content=["']([^"']+)["']"#).ok()?;
    re.captures(head)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().trim().to_string())
        .filter(|s| !s.is_empty())
}

fn extract_info_value(window: &str, labels: &[&str]) -> Option<String> {
    for label in labels {
        let pat = format!(
            r"(?is)>{}\s*</span>\s*<[^>]+>([^<]+)<",
            lumen_ext_sdk::regex::escape(label)
        );
        if let Ok(re) = Regex::new(&pat) {
            if let Some(val) = re
                .captures(window)
                .and_then(|c| c.get(1))
                .map(|m| clean_text(m.as_str()))
                .filter(|s| !s.is_empty())
            {
                return Some(val);
            }
        }
    }
    None
}

fn extract_year(raw: &str) -> Option<u16> {
    let re = Regex::new(r"\b(19\d{2}|20\d{2})\b").ok()?;
    re.find(raw)?.as_str().parse::<u16>().ok()
}

fn format_ep_num(n: f32) -> String {
    if (n - n.trunc()).abs() < f32::EPSILON {
        format!("{}", n as i64)
    } else {
        format!("{n:.1}")
    }
}

fn filter_val<'a>(input: &'a SearchInput, key: &str) -> Option<&'a str> {
    input
        .filters
        .get(key)
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn opt(value: &str, label: &str) -> FilterOption {
    FilterOption {
        value: value.to_string(),
        label: label.to_string(),
    }
}

fn url_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}
