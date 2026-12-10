use lumen_ext_sdk::html::{attr_of, parse_document, select, select_in, text_of, unescape_html};
use lumen_ext_sdk::regex::Regex;
use lumen_model::{
    Episode, ExtensionError, ExtensionErrorKind, FilterOption, HomeSection, MediaDetails,
    MediaKind, MediaRef, Page, ScheduleDay,
};

pub const SOURCE_ID: &str = "otakudesu";

pub fn extract_slug(url: &str, segment: &str) -> Option<String> {
    let marker = format!("/{segment}/");
    let rest = url.split(&marker).nth(1)?;
    let slug = rest.trim_matches('/').split('/').next()?;
    if slug.is_empty() {
        None
    } else {
        Some(slug.to_string())
    }
}

pub fn parse_home(html: &str) -> Result<Vec<HomeSection>, ExtensionError> {
    let doc = parse_document(html);
    let lists = select(&doc, "div.venz");
    if lists.is_empty() {
        return Err(ExtensionError::new(
            ExtensionErrorKind::Parse,
            "struktur beranda Otakudesu tidak ditemukan",
        ));
    }

    let titles = ["On-going Terbaru", "Tamat Populer"];
    let mut sections = Vec::new();
    for (idx, venz) in lists.into_iter().enumerate() {
        let items = parse_venz_cards(venz);
        if !items.is_empty() {
            let title = titles.get(idx).copied().unwrap_or("Lainnya").to_string();
            sections.push(HomeSection { title, items });
        }
    }

    if sections.is_empty() {
        return Err(ExtensionError::new(
            ExtensionErrorKind::Parse,
            "tidak ada anime ditemukan di beranda",
        ));
    }
    Ok(sections)
}

pub fn parse_list_page(html: &str) -> Result<Page<MediaRef>, ExtensionError> {
    let doc = parse_document(html);
    let mut items = Vec::new();
    for venz in select(&doc, "div.venz") {
        items.extend(parse_venz_cards(venz));
    }
    if items.is_empty() {
        return Err(ExtensionError::new(
            ExtensionErrorKind::Parse,
            "daftar anime tidak ditemukan pada halaman",
        ));
    }
    let has_next = !select(&doc, "a.next.page-numbers").is_empty();
    Ok(Page { items, has_next })
}

pub fn parse_search(html: &str) -> Result<Page<MediaRef>, ExtensionError> {
    let doc = parse_document(html);
    let mut items = Vec::new();
    for li in select(&doc, "ul.chivsrc li") {
        let Some(link) = select_in(li, "h2 a").into_iter().next() else {
            continue;
        };
        let Some(url) = attr_of(link, "href") else {
            continue;
        };
        let Some(id) = extract_slug(url, "anime") else {
            continue;
        };
        let title = clean_title(&text_of(link));
        let cover_url = select_in(li, "img")
            .into_iter()
            .next()
            .and_then(|img| attr_of(img, "src").map(str::to_string));

        items.push(MediaRef {
            source_id: SOURCE_ID.to_string(),
            id,
            kind: MediaKind::Anime,
            title,
            cover_url,
            url: url.to_string(),
            duration: None,
        });
    }
    Ok(Page {
        items,
        has_next: false,
    })
}

pub fn parse_details(
    html: &str,
    slug: &str,
    page_url: &str,
) -> Result<MediaDetails, ExtensionError> {
    let doc = parse_document(html);
    let mut title = String::new();
    let mut status = None;
    let mut rating = None;
    let mut year = None;
    let mut duration = None;
    let mut genres = Vec::new();

    for p in select(&doc, "div.infozingle p") {
        let raw = text_of(p);
        if let Some((label, value)) = raw.split_once(':') {
            let key = label.trim().to_ascii_lowercase();
            let val = value.trim();
            match key.as_str() {
                "judul" if !val.is_empty() => title = clean_title(val),
                "status" if !val.is_empty() => status = Some(val.to_string()),
                "skor" => rating = val.parse::<f32>().ok(),
                "durasi" if !val.is_empty() => duration = Some(val.to_string()),
                "tanggal rilis" => year = extract_year(val),
                "genre" => {
                    genres = select_in(p, "a")
                        .into_iter()
                        .map(text_of)
                        .filter(|g| !g.is_empty())
                        .collect();
                }
                _ => {}
            }
        }
    }

    if title.is_empty() {
        title = select(&doc, "div.jdlrx h1")
            .into_iter()
            .next()
            .map(|el| clean_title(&text_of(el)))
            .unwrap_or_default();
    }
    if title.is_empty() {
        return Err(ExtensionError::new(
            ExtensionErrorKind::Parse,
            "judul detail anime tidak ditemukan",
        ));
    }

    let cover_url = select(&doc, "div.fotoanime img")
        .into_iter()
        .next()
        .and_then(|img| attr_of(img, "src").map(str::to_string));

    let paragraphs: Vec<String> = select(&doc, "div.sinopc p")
        .into_iter()
        .map(text_of)
        .filter(|s| !s.is_empty())
        .collect();
    let synopsis = if paragraphs.is_empty() {
        None
    } else {
        Some(paragraphs.join("\n\n"))
    };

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
    let doc = parse_document(html);
    let mut episodes = Vec::new();
    let ep_re = Regex::new(r"(?i)episode\s+(\d+(?:\.\d+)?)").ok();

    for a in select(&doc, "div.episodelist ul li a") {
        let Some(href) = attr_of(a, "href") else {
            continue;
        };
        if !href.contains("/episode/") {
            continue;
        }
        let Some(id) = extract_slug(href, "episode") else {
            continue;
        };
        if episodes.iter().any(|e: &Episode| e.id == id) {
            continue;
        }
        let title_text = unescape_html(&text_of(a));
        let number = ep_re
            .as_ref()
            .and_then(|re| re.captures(&title_text))
            .and_then(|c| c.get(1))
            .and_then(|m| m.as_str().parse::<f32>().ok())
            .unwrap_or((episodes.len() + 1) as f32);

        episodes.push(Episode {
            id,
            number,
            title: Some(title_text),
            released_at: None,
        });
    }

    if episodes.is_empty() {
        return Err(ExtensionError::new(
            ExtensionErrorKind::Parse,
            "daftar episode tidak ditemukan",
        ));
    }

    episodes.sort_by(|a, b| a.number.total_cmp(&b.number));
    Ok(episodes)
}

pub fn parse_genre_list(html: &str) -> Vec<FilterOption> {
    let doc = parse_document(html);
    let mut out = Vec::new();
    for a in select(&doc, "a[href*='/genres/']") {
        let Some(href) = attr_of(a, "href") else {
            continue;
        };
        let Some(slug) = extract_slug(href, "genres") else {
            continue;
        };
        if out.iter().any(|o: &FilterOption| o.value == slug) {
            continue;
        }
        let label = clean_title(&text_of(a));
        if label.is_empty() {
            continue;
        }
        out.push(FilterOption { value: slug, label });
    }
    out
}

pub fn parse_genre_page(html: &str) -> Result<Page<MediaRef>, ExtensionError> {
    let doc = parse_document(html);
    let mut items = Vec::new();
    for card in select(&doc, "div.col-anime") {
        let Some(link) = select_in(card, "div.col-anime-title a, a[href*='/anime/']")
            .into_iter()
            .next()
        else {
            continue;
        };
        let Some(url) = attr_of(link, "href") else {
            continue;
        };
        let Some(id) = extract_slug(url, "anime") else {
            continue;
        };
        if items.iter().any(|existing: &MediaRef| existing.id == id) {
            continue;
        }
        let title = clean_title(&text_of(link));
        let cover_url = select_in(card, "div.col-anime-cover img, img")
            .into_iter()
            .next()
            .and_then(|img| attr_of(img, "src").map(str::to_string));
        items.push(MediaRef {
            source_id: SOURCE_ID.to_string(),
            id,
            kind: MediaKind::Anime,
            title,
            cover_url,
            url: url.to_string(),
            duration: None,
        });
    }
    let has_next = !items.is_empty() && !select(&doc, "a.next.page-numbers").is_empty();
    Ok(Page { items, has_next })
}

pub fn parse_schedule(html: &str) -> Result<Vec<ScheduleDay>, ExtensionError> {
    let doc = parse_document(html);
    let mut days = Vec::new();

    for block in select(&doc, "div.kglist321") {
        let Some(h2) = select_in(block, "h2").into_iter().next() else {
            continue;
        };
        let weekday = text_of(h2);
        if weekday.is_empty() {
            continue;
        }
        let mut items = Vec::new();
        for a in select_in(block, "ul li a") {
            let Some(href) = attr_of(a, "href") else {
                continue;
            };
            let Some(id) = extract_slug(href, "anime") else {
                continue;
            };
            let title = clean_title(&text_of(a));
            items.push(MediaRef {
                source_id: SOURCE_ID.to_string(),
                id,
                kind: MediaKind::Anime,
                title,
                cover_url: None,
                url: href.to_string(),
                duration: None,
            });
        }
        if !items.is_empty() {
            days.push(ScheduleDay { weekday, items });
        }
    }

    if days.is_empty() {
        return Err(ExtensionError::new(
            ExtensionErrorKind::Parse,
            "jadwal rilis tidak ditemukan",
        ));
    }
    Ok(days)
}

fn parse_venz_cards(venz: lumen_ext_sdk::scraper::ElementRef<'_>) -> Vec<MediaRef> {
    let mut items = Vec::new();
    for li in select_in(venz, "ul li") {
        let Some(link) = select_in(li, "div.thumb a").into_iter().next() else {
            continue;
        };
        let Some(url) = attr_of(link, "href") else {
            continue;
        };
        let Some(id) = extract_slug(url, "anime") else {
            continue;
        };
        let title = select_in(li, "h2.jdlflm")
            .into_iter()
            .next()
            .map(|el| clean_title(&text_of(el)))
            .unwrap_or_else(|| id.clone());
        let cover_url = select_in(li, "img")
            .into_iter()
            .next()
            .and_then(|img| attr_of(img, "src").map(str::to_string));

        items.push(MediaRef {
            source_id: SOURCE_ID.to_string(),
            id,
            kind: MediaKind::Anime,
            title,
            cover_url,
            url: url.to_string(),
            duration: None,
        });
    }
    items
}

fn clean_title(raw: &str) -> String {
    let unescaped = unescape_html(raw);
    let trimmed = unescaped.trim();
    for suffix in ["Subtitle Indonesia", "Sub Indo"] {
        if let Some(stripped) = trimmed.strip_suffix(suffix) {
            return stripped.trim().to_string();
        }
    }
    trimmed.to_string()
}

fn extract_year(raw: &str) -> Option<u16> {
    let re = Regex::new(r"\b(19\d{2}|20\d{2})\b").ok()?;
    re.find(raw)?.as_str().parse::<u16>().ok()
}
