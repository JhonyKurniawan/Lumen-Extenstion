mod parser;

use lumen_ext_sdk::host;
use lumen_ext_sdk::serde_json;
use lumen_ext_sdk::{lumen_extension, ExtResult, Extension};
use lumen_model::{
    Episode, ExtensionCapabilities, ExtensionError, ExtensionErrorKind, ExtensionManifest,
    ExtensionSettingDef, FilterDef, FilterOption, HomeSection, HttpResponse, MediaDetails,
    MediaKind, MediaRef, Page, SearchInput, SettingFieldKind, VideoSource,
};

const DEFAULT_BASE_URL: &str = "https://new39.ngefilm.site";
const KV_FILTERS_KEY: &str = "ngefilm21_filters_v1";

#[derive(Default)]
pub struct Ngefilm21;

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct CachedFilters {
    genres: Vec<FilterOption>,
    years: Vec<FilterOption>,
    countries: Vec<FilterOption>,
    qualities: Vec<FilterOption>,
}

impl Ngefilm21 {
    fn base_url(&self) -> String {
        host::setting_get("base_url")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string())
            .trim_end_matches('/')
            .to_string()
    }

    fn fetch_page(&self, url: &str) -> ExtResult<String> {
        let resp = host::http_get(
            url,
            vec![
                (
                    "Accept".to_string(),
                    "text/html,application/xhtml+xml,*/*;q=0.8".to_string(),
                ),
                (
                    "Accept-Language".to_string(),
                    "id-ID,id;q=0.9,en;q=0.8".to_string(),
                ),
            ],
        )?;
        if is_challenge_response(&resp) {
            return Err(ExtensionError::new(
                ExtensionErrorKind::Challenge,
                "situs meminta verifikasi anti-bot; selesaikan challenge di browser/WebView lalu coba lagi",
            ));
        }
        if resp.status == 404 {
            return Err(ExtensionError::new(
                ExtensionErrorKind::NotFound,
                format!("halaman tidak ditemukan: {url}"),
            ));
        }
        if resp.status >= 400 {
            return Err(ExtensionError::new(
                ExtensionErrorKind::Network,
                format!("HTTP {} saat memuat {url}", resp.status),
            ));
        }
        Ok(resp.body)
    }

    fn fetch_ordered(&self, orderby: &str, page: u32) -> ExtResult<Page<MediaRef>> {
        let base = self.base_url();
        let page_seg = if page > 1 {
            format!("/page/{page}/")
        } else {
            "/".to_string()
        };
        let url = format!("{base}{page_seg}?s=&search=advanced&post_type=movie&orderby={orderby}");
        match self.fetch_page(&url) {
            Ok(html) => parser::parse_movie_list(&html, &base),
            Err(err) if page > 1 && err.kind == ExtensionErrorKind::NotFound => Ok(Page {
                items: Vec::new(),
                has_next: false,
            }),
            Err(err) => Err(err),
        }
    }
}

fn is_challenge_response(resp: &HttpResponse) -> bool {
    if resp.status != 403 && resp.status != 503 {
        return false;
    }
    let has_cf = resp.headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("cf-mitigated") && v.to_ascii_lowercase().contains("challenge")
    });
    if has_cf {
        return true;
    }
    let lower = resp.body.to_ascii_lowercase();
    lower.contains("cloudflare") && lower.contains("just a moment")
}

fn server_name_from_url(url: &str, tab_idx: usize) -> String {
    if let Some(rest) = url.split("://").nth(1) {
        if let Some(host) = rest.split('/').next() {
            let short = host
                .trim_start_matches("www.")
                .split('.')
                .next()
                .unwrap_or(host);
            if !short.is_empty() {
                let mut chars = short.chars();
                if let Some(first) = chars.next() {
                    return format!("{}{}", first.to_ascii_uppercase(), chars.as_str());
                }
            }
        }
    }
    format!("Server {tab_idx}")
}

impl Extension for Ngefilm21 {
    fn manifest(&self) -> ExtensionManifest {
        ExtensionManifest {
            id: parser::SOURCE_ID.to_string(),
            name: "Ngefilm21".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            lang: "id".to_string(),
            kinds: vec![MediaKind::Film],
            capabilities: ExtensionCapabilities {
                filters: true,
                ..ExtensionCapabilities::default()
            },
            default_base_url: DEFAULT_BASE_URL.to_string(),
            icon_url: Some(
                "https://new39.ngefilm.site/wp-content/uploads/2023/08/cropped-imageedit_8_4481000408.png"
                    .to_string(),
            ),
            settings: vec![ExtensionSettingDef {
                key: "base_url".to_string(),
                label: "Alamat situs (base URL)".to_string(),
                description: Some(
                    "Ubah domain apabila alamat Ngefilm21 berpindah.".to_string(),
                ),
                default_value: DEFAULT_BASE_URL.to_string(),
                kind: SettingFieldKind::Url,
            }],
        }
    }

    fn filters(&self) -> ExtResult<Vec<FilterDef>> {
        let cached = if let Some(raw) = host::kv_get(KV_FILTERS_KEY) {
            serde_json::from_str::<CachedFilters>(&raw).unwrap_or_default()
        } else {
            let url = format!("{}/?s=&search=advanced&post_type=movie", self.base_url());
            let parsed = self
                .fetch_page(&url)
                .map(|html| {
                    let mut years = parser::parse_select_options(&html, "movieyear");
                    years.reverse(); // Newest years first
                    CachedFilters {
                        genres: parser::parse_select_options(&html, "genre"),
                        years,
                        countries: parser::parse_select_options(&html, "country"),
                        qualities: parser::parse_select_options(&html, "quality"),
                    }
                })
                .unwrap_or_default();
            if !parsed.genres.is_empty() {
                if let Ok(json) = serde_json::to_string(&parsed) {
                    host::kv_set(KV_FILTERS_KEY, &json);
                }
            }
            parsed
        };
        Ok(parser::build_filter_defs(
            cached.genres,
            cached.years,
            cached.countries,
            cached.qualities,
        ))
    }

    fn home(&self, page: u32) -> ExtResult<Vec<HomeSection>> {
        let latest = self.latest(page)?;
        let mut sections = vec![HomeSection {
            title: "Film Terbaru".to_string(),
            items: latest.items,
        }];
        if page <= 1 {
            if let Ok(pop) = self.popular(1) {
                if !pop.items.is_empty() {
                    sections.push(HomeSection {
                        title: "Rating Tertinggi".to_string(),
                        items: pop.items,
                    });
                }
            }
        }
        Ok(sections)
    }

    fn popular(&self, page: u32) -> ExtResult<Page<MediaRef>> {
        self.fetch_ordered("rating", page)
    }

    fn latest(&self, page: u32) -> ExtResult<Page<MediaRef>> {
        self.fetch_ordered("date", page)
    }

    fn search(&self, input: SearchInput) -> ExtResult<Page<MediaRef>> {
        let base = self.base_url();
        let Some(url) = parser::build_search_url(&base, &input) else {
            return Ok(Page {
                items: Vec::new(),
                has_next: false,
            });
        };
        match self.fetch_page(&url) {
            Ok(html) => parser::parse_movie_list(&html, &base),
            Err(err) if input.page > 1 && err.kind == ExtensionErrorKind::NotFound => Ok(Page {
                items: Vec::new(),
                has_next: false,
            }),
            Err(err) => Err(err),
        }
    }

    fn details(&self, id: &str) -> ExtResult<MediaDetails> {
        let slug = id.trim_matches('/');
        let base = self.base_url();
        let url = format!("{base}/{slug}/");
        let html = self.fetch_page(&url)?;
        parser::parse_details(&html, slug, &url, &base)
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

    fn videos(&self, episode_id: &str) -> ExtResult<Vec<VideoSource>> {
        let slug = episode_id.trim_matches('/');
        let base = self.base_url();
        let first_url = format!("{base}/{slug}/");
        let first_html = self.fetch_page(&first_url)?;

        let mut tab_pages: Vec<(String, String)> = vec![(first_url.clone(), first_html.clone())];
        for tab_url in parser::extract_player_tabs(&first_html, &base)
            .into_iter()
            .take(4)
        {
            if tab_url != first_url {
                if let Ok(tab_html) = self.fetch_page(&tab_url) {
                    tab_pages.push((tab_url, tab_html));
                }
            }
        }

        let mut sources: Vec<VideoSource> = Vec::new();
        for (idx, (tab_url, tab_html)) in tab_pages.iter().enumerate() {
            for embed_url in parser::extract_embed_iframes(tab_html, &base) {
                let server = server_name_from_url(&embed_url, idx + 1);
                let resolved = lumen_resolvers::resolve_embed(&embed_url, tab_url, &server, None);
                for src in resolved {
                    if !sources.iter().any(|s| s.url == src.url) {
                        sources.push(src);
                    }
                }
            }
        }

        if sources.is_empty() {
            return Err(ExtensionError::new(
                ExtensionErrorKind::Parse,
                "tidak ada server film Ngefilm21 yang dapat diputar",
            ));
        }

        Ok(sources)
    }
}

lumen_extension!(Ngefilm21);

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_ext_sdk::host::mock::{with_host, NativeHostBridge};
    use lumen_model::{HttpRequest, StreamKind};
    use std::collections::BTreeMap;

    const FIX_LIST: &str = r#"
<main id="primary">
  <select name="genre"><option value="">Semua</option><option value="action">Action</option></select>
  <select name="movieyear"><option value="">Semua</option><option value="2025">2025</option><option value="2026">2026</option></select>
  <select name="country"><option value="">Semua</option><option value="indonesia">Indonesia</option></select>
  <select name="quality"><option value="">Semua</option><option value="bluray">BluRay</option></select>
  <div id="gmr-main-load">
    <article class="item">
      <div class="gmr-box-content">
        <a href="https://new39.ngefilm.site/the-odyssey-2026/" itemprop="url">
          <img data-src="https://new39.ngefilm.site/poster.jpg" src="data:image/gif;base64,AA==" />
        </a>
        <h2 class="entry-title"><a href="https://new39.ngefilm.site/the-odyssey-2026/">The Odyssey (2026)</a></h2>
      </div>
    </article>
  </div>
  <a class="next page-numbers" href="https://new39.ngefilm.site/page/2/?s=">Next</a>
</main>
"#;

    const FIX_DETAIL: &str = r#"
<main id="primary">
  <h1 class="entry-title">The Odyssey (2026)</h1>
  <figure class="pull-left"><img src="https://new39.ngefilm.site/poster.jpg" /></figure>
  <div class="entry-content"><p>Perjalanan epik melintasi samudra penuh bahaya demi pulang ke rumah setelah perang panjang.</p></div>
  <a href="https://new39.ngefilm.site/Genre/action/" rel="category tag">Action</a>
  <a href="https://new39.ngefilm.site/year/2026/">2026</a>
  <a href="https://new39.ngefilm.site/quality/bluray/">BluRay</a>
  <span property="duration">173 Min</span>
  <span itemprop="ratingValue">8.4</span>
  <ul class="muvipro-player-tabs"><li><a href="/the-odyssey-2026/?player=2">Server 2</a></li></ul>
  <iframe src="https://morencius.com/embed/demo123"></iframe>
</main>
"#;

    struct FixtureHost;
    impl NativeHostBridge for FixtureHost {
        fn http_fetch(&self, req: &HttpRequest) -> Result<HttpResponse, String> {
            let body = if req.url.contains("morencius.com/embed/") {
                r#"<script>eval(function(p,a,c,k,e,d){return p}('packed',1,1,['a'],0,{}));</script>"#
            } else if req.url.contains("/the-odyssey-2026/") {
                FIX_DETAIL
            } else {
                FIX_LIST
            };
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: body.to_string(),
                body_base64: None,
                final_url: req.url.clone(),
            })
        }
        fn js_eval(&self, _code: &str, _input: &str) -> Result<String, String> {
            Ok(r#"var links={"hls2":"https://cdn.example.test/odyssey/master.m3u8"};"#.into())
        }
        fn setting_get(&self, _key: &str) -> Option<String> {
            None
        }
    }

    #[test]
    fn parses_ngefilm21_list_filters_details_and_videos() {
        with_host(FixtureHost, || {
            let m = Ngefilm21.manifest();
            assert_eq!(m.id, "ngefilm21");
            assert_eq!(m.kinds, vec![MediaKind::Film]);
            assert!(m.capabilities.filters);
            assert!(m.icon_url.is_some());

            let lat = Ngefilm21.latest(1).expect("latest");
            assert_eq!(lat.items.len(), 1);
            assert!(lat.has_next);
            assert_eq!(lat.items[0].id, "the-odyssey-2026");

            let defs = Ngefilm21.filters().expect("filters");
            assert!(defs.iter().any(|f| f.key == "genre"));
            assert!(defs.iter().any(|f| f.key == "movieyear"));
            assert!(defs.iter().any(|f| f.key == "country"));
            assert!(defs.iter().any(|f| f.key == "quality"));

            let mut f = BTreeMap::new();
            f.insert("genre".into(), "action".into());
            let filtered = Ngefilm21
                .search(SearchInput {
                    query: String::new(),
                    filters: f,
                    page: 1,
                })
                .expect("filtered");
            assert_eq!(filtered.items.len(), 1);

            let det = Ngefilm21.details("the-odyssey-2026").expect("details");
            assert_eq!(det.reference.title, "The Odyssey (2026)");
            assert_eq!(det.year, Some(2026));
            assert_eq!(det.duration.as_deref(), Some("173 Min"));
            assert_eq!(det.rating, Some(8.4));
            assert_eq!(det.status.as_deref(), Some("BluRay"));

            let vids = Ngefilm21.videos("the-odyssey-2026").expect("videos");
            assert_eq!(vids.len(), 1);
            assert_eq!(vids[0].kind, StreamKind::Hls);
            assert_eq!(vids[0].server, "Morencius");
        });
    }
}
