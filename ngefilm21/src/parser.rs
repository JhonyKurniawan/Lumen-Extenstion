use lumen_ext_sdk::html::{attr_of, parse_document, select, select_in, text_of, unescape_html};
use lumen_ext_sdk::regex::Regex;
use lumen_model::{
    ExtensionError, FilterDef, FilterKind, FilterOption, MediaDetails, MediaKind, MediaRef, Page,
    SearchInput,
};

pub const SOURCE_ID: &str = "ngefilm21";

pub fn extract_movie_slug(href: &str) -> Option<String> {
    let cleaned = href.split(['?', '#']).next()?.trim_end_matches('/');
    if cleaned.contains("/tv/")
        || cleaned.contains("/series/")
        || cleaned.contains("/genre/")
        || cleaned.contains("/Genre/")
        || cleaned.contains("/year/")
        || cleaned.contains("/country/")
        || cleaned.contains("/quality/")
        || cleaned.contains("/page/")
    {
        return None;
    }
    let slug = cleaned.rsplit('/').next()?;
    if slug.is_empty() || slug.contains('.') || slug == "www" {
        return None;
    }
    Some(slug.to_string())
}

pub fn resolve_url(raw: &str, base_url: &str) -> String {
    let trimmed = unescape_html(raw.trim());
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed
    } else if trimmed.starts_with("//") {
        format!("https:{trimmed}")
    } else if trimmed.starts_with('/') {
        format!("{}{trimmed}", base_url.trim_end_matches('/'))
    } else {
        format!("{}/{trimmed}", base_url.trim_end_matches('/'))
    }
}

pub fn clean_text(raw: &str) -> String {
    unescape_html(raw)
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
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

pub fn parse_movie_list(html: &str, base_url: &str) -> Result<Page<MediaRef>, ExtensionError> {
    let window = slice_window(
        html,
        &[
            "id=\"gmr-main-load\"",
            "class=\"gmr-maincontent",
            "id=\"primary\"",
            "<main",
        ],
        &["<aside", "id=\"secondary\"", "<footer"],
    );
    let doc = parse_document(window);
    let mut items = Vec::new();

    for card in select(
        &doc,
        "article.item, div.gmr-box-content, article.item-infinite",
    ) {
        let Some(link) = select_in(card, "h2.entry-title a[href], a[itemprop='url']")
            .into_iter()
            .next()
        else {
            continue;
        };
        let Some(href) = attr_of(link, "href") else {
            continue;
        };
        let Some(id) = extract_movie_slug(href) else {
            continue;
        };
        if items.iter().any(|m: &MediaRef| m.id == id) {
            continue;
        }
        let title = select_in(card, "h2.entry-title a")
            .into_iter()
            .next()
            .map(|el| clean_text(&text_of(el)))
            .filter(|s| !s.is_empty())
            .or_else(|| {
                attr_of(link, "title")
                    .map(|t| clean_text(t.trim_start_matches("Permalink ke:")))
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| id.replace('-', " "));

        let cover_url = select_in(card, "img")
            .into_iter()
            .next()
            .and_then(|img| extract_img_src(img, base_url));

        items.push(MediaRef {
            source_id: SOURCE_ID.to_string(),
            id,
            kind: MediaKind::Film,
            title,
            cover_url,
            url: resolve_url(href, base_url),
            duration: None,
        });
    }

    let has_next =
        !items.is_empty() && !select(&doc, "a.next.page-numbers, a[rel='next']").is_empty();

    Ok(Page { items, has_next })
}

pub fn parse_details(
    html: &str,
    slug: &str,
    page_url: &str,
    base_url: &str,
) -> Result<MediaDetails, ExtensionError> {
    let window = slice_window(
        html,
        &["id=\"primary\"", "<main", "class=\"gmr-maincontent"],
        &["</article>", "id=\"comments\"", "<aside", "<footer"],
    );
    let doc = parse_document(window);

    let title = select(&doc, "h1.entry-title, h1")
        .into_iter()
        .map(|el| clean_text(&text_of(el)))
        .find(|s| !s.is_empty())
        .unwrap_or_else(|| slug.replace('-', " "));

    let cover_url = select(&doc, "figure.pull-left img, div.gmr-movie-data img")
        .into_iter()
        .next()
        .and_then(|img| extract_img_src(img, base_url))
        .or_else(|| extract_og_image(html));

    let paragraphs: Vec<String> = select(&doc, "div.entry-content p")
        .into_iter()
        .map(|p| clean_text(&text_of(p)))
        .filter(|s| {
            s.len() >= 20
                && !s.to_ascii_lowercase().contains("nonton ")
                && !s.to_ascii_lowercase().contains("download film")
        })
        .collect();
    let synopsis = if paragraphs.is_empty() {
        None
    } else {
        Some(paragraphs.join("\n\n"))
    };

    let mut genres = Vec::new();
    for a in select(
        &doc,
        "a[href*='/genre/'], a[href*='/Genre/'], a[rel='category tag']",
    ) {
        let t = clean_text(&text_of(a));
        if !t.is_empty()
            && t.len() <= 30
            && !genres.iter().any(|g: &String| g.eq_ignore_ascii_case(&t))
        {
            genres.push(t);
            if genres.len() >= 10 {
                break;
            }
        }
    }

    let duration = select(&doc, "span[property='duration']")
        .into_iter()
        .map(|el| clean_text(&text_of(el)))
        .find(|s| !s.is_empty());

    let year = select(&doc, "a[href*='/year/']")
        .into_iter()
        .find_map(|a| clean_text(&text_of(a)).parse::<u16>().ok())
        .or_else(|| extract_year_from_slug(slug));

    let rating = select(&doc, "span[itemprop='ratingValue']")
        .into_iter()
        .find_map(|el| clean_text(&text_of(el)).parse::<f32>().ok())
        .filter(|&r| r > 0.0 && r <= 10.0);

    let quality = select(&doc, "a[href*='/quality/']")
        .into_iter()
        .map(|el| clean_text(&text_of(el)))
        .find(|s| !s.is_empty());

    Ok(MediaDetails {
        reference: MediaRef {
            source_id: SOURCE_ID.to_string(),
            id: slug.to_string(),
            kind: MediaKind::Film,
            title,
            cover_url,
            url: page_url.to_string(),
            duration: None,
        },
        synopsis,
        genres,
        status: quality,
        year,
        rating,
        duration,
        uploader: None,
        schedule_hint: None,
    })
}

pub fn extract_player_tabs(html: &str, base_url: &str) -> Vec<String> {
    let doc = parse_document(html);
    let mut tabs = Vec::new();
    for a in select(
        &doc,
        "ul.muvipro-player-tabs a[href*='player='], a[href*='?player=']",
    ) {
        if let Some(href) = attr_of(a, "href") {
            let full = resolve_url(href, base_url);
            if !tabs.contains(&full) {
                tabs.push(full);
            }
        }
    }
    tabs
}

pub fn extract_embed_iframes(html: &str, base_url: &str) -> Vec<String> {
    let doc = parse_document(html);
    let mut out = Vec::new();
    for ifr in select(&doc, "iframe[src]") {
        let Some(raw) = attr_of(ifr, "src") else {
            continue;
        };
        let lower = raw.to_ascii_lowercase();
        if raw.trim().is_empty()
            || lower.contains("googletagmanager")
            || lower.contains("facebook.com")
            || lower.contains("youtube.com")
            || lower.contains("youtu.be")
        {
            continue;
        }
        let full = resolve_url(raw, base_url);
        if !out.contains(&full) {
            out.push(full);
        }
    }
    out
}

pub fn parse_select_options(html: &str, select_name: &str) -> Vec<FilterOption> {
    let needle = format!("name=\"{select_name}\"");
    let Some(pos) = html.find(&needle) else {
        return Vec::new();
    };
    let start = html[..pos].rfind("<select").unwrap_or(pos);
    let tail = &html[start..];
    let end = tail
        .find("</select>")
        .map(|p| p + 9)
        .unwrap_or_else(|| safe_char_boundary(tail, 20_000));
    let doc = parse_document(&tail[..end]);
    let mut out = Vec::new();
    for opt in select(&doc, "option[value]") {
        let Some(val) = attr_of(opt, "value").map(str::trim) else {
            continue;
        };
        if val.is_empty() || out.iter().any(|o: &FilterOption| o.value == val) {
            continue;
        }
        let label = clean_text(&text_of(opt));
        if label.is_empty() {
            continue;
        }
        out.push(FilterOption {
            value: val.to_string(),
            label,
        });
    }
    out
}

pub fn build_filter_defs(
    genres: Vec<FilterOption>,
    years: Vec<FilterOption>,
    countries: Vec<FilterOption>,
    qualities: Vec<FilterOption>,
) -> Vec<FilterDef> {
    let mut defs = vec![FilterDef {
        key: "orderby".to_string(),
        label: "Urutan".to_string(),
        kind: FilterKind::Select,
        options: vec![
            opt("date", "Terbaru"),
            opt("rating", "Rating tertinggi"),
            opt("title", "Judul A–Z"),
        ],
        default_value: "date".to_string(),
        placeholder: None,
    }];

    push_select(&mut defs, "genre", "Genre", "Semua genre", genres);
    push_select(&mut defs, "movieyear", "Tahun", "Semua tahun", years);
    push_select(&mut defs, "country", "Negara", "Semua negara", countries);
    push_select(
        &mut defs,
        "quality",
        "Kualitas",
        "Semua kualitas",
        qualities,
    );
    defs
}

fn push_select(
    defs: &mut Vec<FilterDef>,
    key: &str,
    label: &str,
    all_label: &str,
    items: Vec<FilterOption>,
) {
    if items.is_empty() {
        return;
    }
    let mut opts = Vec::with_capacity(items.len() + 1);
    opts.push(opt("", all_label));
    opts.extend(items);
    defs.push(FilterDef {
        key: key.to_string(),
        label: label.to_string(),
        kind: FilterKind::Select,
        options: opts,
        default_value: String::new(),
        placeholder: None,
    });
}

pub fn build_search_url(base_url: &str, input: &SearchInput) -> Option<String> {
    let base = base_url.trim_end_matches('/');
    let q = input.query.trim();
    let has_filter = input.filters.values().any(|v| !v.trim().is_empty());
    if q.is_empty() && !has_filter {
        return None;
    }

    let orderby = filter_val(input, "orderby").unwrap_or("date");
    let genre = filter_val(input, "genre").unwrap_or("");
    let year = filter_val(input, "movieyear").unwrap_or("");
    let country = filter_val(input, "country").unwrap_or("");
    let quality = filter_val(input, "quality").unwrap_or("");

    let page_seg = if input.page > 1 {
        format!("/page/{}/", input.page)
    } else {
        "/".to_string()
    };

    Some(format!(
        "{base}{page_seg}?s={}&search=advanced&post_type=movie&index=&orderby={}&genre={}&movieyear={}&country={}&quality={}",
        url_encode(q),
        url_encode(orderby),
        url_encode(genre),
        url_encode(year),
        url_encode(country),
        url_encode(quality),
    ))
}

fn extract_img_src(img: lumen_ext_sdk::scraper::ElementRef<'_>, base_url: &str) -> Option<String> {
    for attr in ["data-src", "data-lazy-src", "data-original", "src"] {
        if let Some(val) = attr_of(img, attr) {
            let trimmed = val.trim();
            if !trimmed.is_empty() && !trimmed.starts_with("data:") {
                return Some(resolve_url(trimmed, base_url));
            }
        }
    }
    None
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

fn extract_year_from_slug(slug: &str) -> Option<u16> {
    let last = slug.rsplit('-').next()?;
    if last.len() == 4 {
        last.parse::<u16>()
            .ok()
            .filter(|&y| (1900..=2099).contains(&y))
    } else {
        None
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
