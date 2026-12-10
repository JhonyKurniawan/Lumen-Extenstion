mod api;
mod filters;
mod videos;

use std::collections::HashSet;

use lumen_ext_sdk::host;
use lumen_ext_sdk::serde_json::Value;
use lumen_ext_sdk::{lumen_extension, ExtResult, Extension};
use lumen_model::{
    Episode, ExtensionCapabilities, ExtensionError, ExtensionErrorKind, ExtensionManifest,
    ExtensionSettingDef, FilterDef, HomeSection, HttpResponse, MediaDetails, MediaKind, MediaRef,
    Page, SearchInput, SettingFieldKind, VideoSource,
};

const DEFAULT_BASE_URL: &str = "https://www.bilibili.tv";
const DEFAULT_API_BASE: &str = "https://api.bilibili.tv/intl/gateway/web";
const DEFAULT_LOCALE: &str = "id_ID";
const SOURCE_ID: &str = "bilibili";
const KV_SESSION_READY: &str = "bilibili_session_bootstrapped_v1";
const PLAYBACK_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[derive(Default)]
pub struct Bilibili;

impl Bilibili {
    fn base_url(&self) -> String {
        host::setting_get("base_url")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string())
            .trim_end_matches('/')
            .to_string()
    }

    fn locale(&self) -> String {
        host::setting_get("locale")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_LOCALE.to_string())
    }

    fn lang_prefix(&self) -> &'static str {
        match self.locale().split('_').next().unwrap_or("id") {
            "en" => "en",
            "th" => "th",
            "vi" => "vi",
            _ => "id",
        }
    }

    fn api_headers(&self, referer: &str) -> Vec<(String, String)> {
        vec![
            (
                "Accept".to_string(),
                "application/json, text/plain, */*".to_string(),
            ),
            ("Origin".to_string(), self.base_url()),
            ("Referer".to_string(), referer.to_string()),
            (
                "Accept-Language".to_string(),
                "id-ID,id;q=0.9,en;q=0.8".to_string(),
            ),
        ]
    }

    fn fetch_json(&self, url: &str, referer: &str) -> ExtResult<Value> {
        let resp = host::http_get(url, self.api_headers(referer))?;
        check_http_error(&resp, url)?;
        let val: Value = lumen_ext_sdk::serde_json::from_str(&resp.body).map_err(|e| {
            ExtensionError::new(
                ExtensionErrorKind::Parse,
                format!("respons JSON Bilibili tidak valid: {e}"),
            )
        })?;
        let code = val.get("code").and_then(Value::as_i64).unwrap_or(0);
        if code != 0 {
            let msg = val
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("API error");
            return Err(ExtensionError::new(
                if code == -404 {
                    ExtensionErrorKind::NotFound
                } else {
                    ExtensionErrorKind::Network
                },
                format!("Bilibili API error ({code}): {msg}"),
            ));
        }
        Ok(val)
    }

    fn ensure_session_cookie(&self) {
        if host::kv_get(KV_SESSION_READY).is_some() {
            return;
        }
        let home_url = format!("{}/{}", self.base_url(), self.lang_prefix());
        let headers = vec![
            (
                "Accept".to_string(),
                "text/html,application/xhtml+xml,*/*;q=0.8".to_string(),
            ),
            (
                "Accept-Language".to_string(),
                "id-ID,id;q=0.9,en;q=0.8".to_string(),
            ),
        ];
        if host::http_get(&home_url, headers).is_ok() {
            host::kv_set(KV_SESSION_READY, "1");
        }
    }

    fn fetch_recommend_page(&self, page: u32) -> ExtResult<Page<MediaRef>> {
        self.ensure_session_cookie();
        let base = self.base_url();
        let lang = self.lang_prefix();
        let locale = self.locale();
        let referer = format!("{base}/{lang}");
        let url = format!(
            "{DEFAULT_API_BASE}/v2/home/recommend?s_locale={locale}&platform=web&pn={}&ps=30",
            page.max(1)
        );
        match self.fetch_json(&url, &referer) {
            Ok(val) => Ok(api::parse_recommend_page(&val, &base, lang)),
            Err(_) => {
                // Retry once after refreshing session cookie in case cookie expired.
                let _ = host::http_get(&referer, Vec::new());
                match self.fetch_json(&url, &referer) {
                    Ok(val) => Ok(api::parse_recommend_page(&val, &base, lang)),
                    Err(_) => self.fetch_home_popular_fallback(page),
                }
            }
        }
    }

    fn fetch_home_popular_fallback(&self, page: u32) -> ExtResult<Page<MediaRef>> {
        let base = self.base_url();
        let lang = self.lang_prefix();
        let locale = self.locale();
        let referer = format!("{base}/{lang}");
        let url = format!(
            "{DEFAULT_API_BASE}/v2/home/popular?s_locale={locale}&platform=web&pn={}&ps=20",
            page.max(1)
        );
        let val = self.fetch_json(&url, &referer)?;
        let items = api::parse_cards_array(&val, &base, lang);
        Ok(Page {
            has_next: !items.is_empty() && page < 5,
            items,
        })
    }

    fn fetch_trending_all(&self) -> ExtResult<Vec<MediaRef>> {
        let base = self.base_url();
        let lang = self.lang_prefix();
        let locale = self.locale();
        let referer = format!("{base}/{lang}");
        let url =
            format!("{DEFAULT_API_BASE}/v2/trending/ugc/detail?s_locale={locale}&platform=web");
        let val = self.fetch_json(&url, &referer)?;
        let mut items = api::parse_cards_array(&val, &base, lang);
        if items.is_empty() {
            let fallback = self.fetch_home_popular_fallback(1)?;
            items = fallback.items;
        }
        Ok(items)
    }
}

fn check_http_error(resp: &HttpResponse, url: &str) -> ExtResult<()> {
    if resp.status == 403 || resp.status == 503 {
        let lower = resp.body.to_ascii_lowercase();
        let has_cf = resp.headers.iter().any(|(k, v)| {
            k.eq_ignore_ascii_case("cf-mitigated") && v.to_ascii_lowercase().contains("challenge")
        });
        if has_cf || lower.contains("cloudflare") || lower.contains("captcha") {
            return Err(ExtensionError::new(
                ExtensionErrorKind::Challenge,
                "situs meminta verifikasi anti-bot; selesaikan challenge di WebView lalu coba lagi",
            ));
        }
    }
    if resp.status == 404 {
        return Err(ExtensionError::new(
            ExtensionErrorKind::NotFound,
            format!("konten tidak ditemukan: {url}"),
        ));
    }
    if resp.status >= 400 {
        return Err(ExtensionError::new(
            ExtensionErrorKind::Network,
            format!("HTTP {} saat memuat {url}", resp.status),
        ));
    }
    Ok(())
}

impl Extension for Bilibili {
    fn manifest(&self) -> ExtensionManifest {
        ExtensionManifest {
            id: SOURCE_ID.to_string(),
            name: "Bilibili".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            lang: "id".to_string(),
            kinds: vec![MediaKind::Video],
            capabilities: ExtensionCapabilities {
                related: true,
                filters: true,
                ..ExtensionCapabilities::default()
            },
            default_base_url: DEFAULT_BASE_URL.to_string(),
            icon_url: Some(
                "https://play-lh.googleusercontent.com/qFtim49LDuuxWOrL9isvvwYAaPjdxOybw-7e_3dfGYe74XC8gtS9rfbo8m2gqJ4_2ip9aqnDHu7TlEJCBpnuglQ=s256"
                    .to_string(),
            ),
            settings: vec![
                ExtensionSettingDef {
                    key: "base_url".to_string(),
                    label: "Alamat situs (base URL)".to_string(),
                    description: Some(
                        "Domain utama Bilibili.tv untuk halaman video dan Referer.".to_string(),
                    ),
                    default_value: DEFAULT_BASE_URL.to_string(),
                    kind: SettingFieldKind::Url,
                },
                ExtensionSettingDef {
                    key: "locale".to_string(),
                    label: "Bahasa / Locale".to_string(),
                    description: Some(
                        "Kode locale Bilibili (mis. id_ID, en_US, th_TH, vi_VN).".to_string(),
                    ),
                    default_value: DEFAULT_LOCALE.to_string(),
                    kind: SettingFieldKind::Text,
                },
            ],
        }
    }

    fn filters(&self) -> ExtResult<Vec<FilterDef>> {
        Ok(filters::build_filter_defs())
    }

    fn home(&self, page: u32) -> ExtResult<Vec<HomeSection>> {
        let popular = self.popular(page)?;
        let mut sections = vec![HomeSection {
            title: "Populer".to_string(),
            items: popular.items,
        }];
        if page <= 1 {
            if let Ok(latest) = self.latest(1) {
                if !latest.items.is_empty() {
                    sections.push(HomeSection {
                        title: "Rekomendasi".to_string(),
                        items: latest.items,
                    });
                }
            }
        }
        Ok(sections)
    }

    fn popular(&self, page: u32) -> ExtResult<Page<MediaRef>> {
        let p = page.max(1);
        const PAGE_SIZE: usize = 24;
        if p <= 2 {
            let all = self.fetch_trending_all()?;
            let start = ((p - 1) as usize) * PAGE_SIZE;
            if start < all.len() {
                let end = (start + PAGE_SIZE).min(all.len());
                return Ok(Page {
                    items: all[start..end].to_vec(),
                    has_next: true,
                });
            }
        }
        self.fetch_recommend_page(p.saturating_sub(2).max(1))
    }

    fn latest(&self, page: u32) -> ExtResult<Page<MediaRef>> {
        self.fetch_recommend_page(page.max(1))
    }

    fn search(&self, input: SearchInput) -> ExtResult<Page<MediaRef>> {
        let base = self.base_url();
        let lang = self.lang_prefix();
        let locale = self.locale();
        let referer = format!("{base}/{lang}");
        let page = input.page.max(1);

        match filters::plan_search(&input) {
            filters::SearchPlan::ApiSearch {
                keyword,
                sort,
                duration_type,
            } => {
                let encoded_q = api::percent_encode(&keyword);
                let url = format!(
                    "{DEFAULT_API_BASE}/v2/search_v2?s_locale={locale}&platform=web&keyword={encoded_q}&highlight=0&pn={page}&ps=20&sort={sort}&duration_type={duration_type}"
                );
                let val = self.fetch_json(&url, &referer)?;
                Ok(api::parse_search_page(&val, &base, lang))
            }
            filters::SearchPlan::FilterTrending {
                duration_type,
                sort,
            } => {
                if page > 1 {
                    return Ok(Page {
                        items: Vec::new(),
                        has_next: false,
                    });
                }
                let mut items = self.fetch_trending_all()?;
                if sort == 2 {
                    if let Ok(rec) = self.fetch_recommend_page(1) {
                        let mut seen: HashSet<String> = HashSet::new();
                        let mut combined = Vec::new();
                        for it in rec.items.into_iter().chain(items) {
                            if seen.insert(it.id.clone()) {
                                combined.push(it);
                            }
                        }
                        items = combined;
                    }
                }
                let filtered = filters::apply_local_duration_filter(items, duration_type);
                Ok(Page {
                    items: filtered,
                    has_next: false,
                })
            }
        }
    }

    fn details(&self, id: &str) -> ExtResult<MediaDetails> {
        let aid = api::normalize_aid(id)?;
        let base = self.base_url();
        let lang = self.lang_prefix();
        let locale = self.locale();
        let page_url = format!("{base}/{lang}/video/{aid}");
        let url =
            format!("{DEFAULT_API_BASE}/v2/ugc/play/info?s_locale={locale}&platform=web&aid={aid}");
        let val = self.fetch_json(&url, &page_url)?;
        api::parse_details(&val, &aid, &page_url)
    }

    fn episodes(&self, id: &str) -> ExtResult<Vec<Episode>> {
        let details = self.details(id)?;
        Ok(vec![Episode {
            id: details.reference.id,
            number: 1.0,
            title: Some(details.reference.title),
            released_at: None,
        }])
    }

    fn videos(&self, id: &str) -> ExtResult<Vec<VideoSource>> {
        let aid = api::normalize_aid(id)?;
        let base = self.base_url();
        let lang = self.lang_prefix();
        let locale = self.locale();
        let page_url = format!("{base}/{lang}/video/{aid}");

        let play_url = format!(
            "{DEFAULT_API_BASE}/playurl?s_locale={locale}&platform=web&aid={aid}&qn=80&type=0&device=wap&tf=0&spm_id=bstar-web.ugc-video-detail.0.0&from_spm_id="
        );
        let play_val = self.fetch_json(&play_url, &page_url)?;

        let sub_url =
            format!("{DEFAULT_API_BASE}/v2/subtitle?s_locale={locale}&platform=web&aid={aid}");
        let subtitles = self
            .fetch_json(&sub_url, &page_url)
            .map(|v| videos::parse_subtitles(&v))
            .unwrap_or_default();

        videos::parse_playurl(&play_val, &base, PLAYBACK_USER_AGENT, subtitles)
    }

    fn related(&self, id: &str) -> ExtResult<Vec<MediaRef>> {
        let aid = api::normalize_aid(id)?;
        let base = self.base_url();
        let lang = self.lang_prefix();
        let locale = self.locale();
        let page_url = format!("{base}/{lang}/video/{aid}");

        let mut out = Vec::new();
        let mut seen = HashSet::new();
        seen.insert(aid.clone());

        // 1. Videos from the same uploader when `mid` is available.
        let info_url =
            format!("{DEFAULT_API_BASE}/v2/ugc/play/info?s_locale={locale}&platform=web&aid={aid}");
        if let Ok(info_val) = self.fetch_json(&info_url, &page_url) {
            if let Some(mid) = api::extract_uploader_mid(&info_val) {
                let arch_url = format!(
                    "{DEFAULT_API_BASE}/v2/user/archives?s_locale={locale}&platform=web&mid={mid}&pn=1&ps=12"
                );
                if let Ok(arch_val) = self.fetch_json(&arch_url, &page_url) {
                    for item in api::parse_cards_array(&arch_val, &base, lang) {
                        if seen.insert(item.id.clone()) {
                            out.push(item);
                        }
                    }
                }
            }
        }

        // 2. Supplement with UGC recommendations so related list is always populated.
        if out.len() < 12 {
            if let Ok(rec) = self.fetch_recommend_page(1) {
                for item in rec.items {
                    if seen.insert(item.id.clone()) {
                        out.push(item);
                        if out.len() >= 16 {
                            break;
                        }
                    }
                }
            }
        }
        Ok(out)
    }
}

lumen_extension!(Bilibili);
