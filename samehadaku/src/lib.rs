mod parser;

use lumen_ext_sdk::host;
use lumen_ext_sdk::serde_json;
use lumen_ext_sdk::{lumen_extension, ExtResult, Extension};
use lumen_model::{
    Episode, ExtensionCapabilities, ExtensionError, ExtensionErrorKind, ExtensionManifest,
    ExtensionSettingDef, FilterDef, FilterOption, HomeSection, HttpResponse, MediaDetails,
    MediaKind, MediaRef, Page, ScheduleDay, SearchInput, SettingFieldKind, VideoSource,
};

const DEFAULT_BASE_URL: &str = "https://v2.samehadaku.how";
const KV_GENRES_KEY: &str = "samehadaku_genres_v2";

#[derive(Default)]
pub struct Samehadaku;

impl Samehadaku {
    fn base_url(&self) -> String {
        host::setting_get("base_url")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string())
            .trim_end_matches('/')
            .to_string()
    }

    fn fetch_page_with_url(&self, url: &str) -> ExtResult<(String, String)> {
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
        let final_url = if resp.final_url.trim().is_empty() {
            url.to_string()
        } else {
            resp.final_url
        };
        Ok((resp.body, final_url))
    }

    fn fetch_page(&self, url: &str) -> ExtResult<String> {
        self.fetch_page_with_url(url).map(|(body, _)| body)
    }

    fn fetch_ordered(&self, order: &str, page: u32) -> ExtResult<Page<MediaRef>> {
        let base = self.base_url();
        let url = if page <= 1 {
            format!("{base}/daftar-anime-2/?order={order}")
        } else {
            format!("{base}/daftar-anime-2/page/{page}/?order={order}")
        };
        match self.fetch_page(&url) {
            Ok(html) => parser::parse_anime_list(&html),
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

fn detect_quality_from_label(label: &str) -> Option<String> {
    let lower = label.to_ascii_lowercase();
    for tag in ["2160p", "1440p", "1080p", "720p", "480p", "360p"] {
        if lower.contains(tag) {
            return Some(tag.to_string());
        }
    }
    if lower.contains("fullhd") || lower.contains("fhd") {
        return Some("1080p".to_string());
    }
    if lower.contains("mp4hd") {
        return Some("720p".to_string());
    }
    None
}

fn stream_reliability_rank(src: &VideoSource) -> u32 {
    let u = src.url.to_ascii_lowercase();
    if u.contains("wibufile.com") {
        5
    } else if u.contains("r2.cloudflarestorage.com") {
        4
    } else if u.contains("googlevideo.com") {
        3
    } else if u.contains("pixeldrain.com") {
        1
    } else {
        2
    }
}

fn quality_rank(q: Option<&str>) -> u32 {
    match q.unwrap_or("").to_ascii_lowercase().as_str() {
        "2160p" => 2160,
        "1080p" => 1080,
        "720p" => 720,
        "480p" => 480,
        "360p" => 360,
        _ => 500,
    }
}

impl Extension for Samehadaku {
    fn manifest(&self) -> ExtensionManifest {
        ExtensionManifest {
            id: parser::SOURCE_ID.to_string(),
            name: "Samehadaku".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            lang: "id".to_string(),
            kinds: vec![MediaKind::Anime],
            capabilities: ExtensionCapabilities {
                schedule: true,
                filters: true,
                ..ExtensionCapabilities::default()
            },
            default_base_url: DEFAULT_BASE_URL.to_string(),
            icon_url: Some(
                "https://v2.samehadaku.how/wp-content/uploads/2020/04/cropped-download-1-192x192.jpg"
                    .to_string(),
            ),
            settings: vec![ExtensionSettingDef {
                key: "base_url".to_string(),
                label: "Alamat situs (base URL)".to_string(),
                description: Some(
                    "Ubah domain apabila alamat Samehadaku berpindah.".to_string(),
                ),
                default_value: DEFAULT_BASE_URL.to_string(),
                kind: SettingFieldKind::Url,
            }],
        }
    }

    fn filters(&self) -> ExtResult<Vec<FilterDef>> {
        let fetched = if let Some(cached) = host::kv_get(KV_GENRES_KEY) {
            serde_json::from_str::<Vec<FilterOption>>(&cached).unwrap_or_default()
        } else {
            let url = format!("{}/daftar-anime-2/", self.base_url());
            let genres = self
                .fetch_page(&url)
                .map(|html| parser::parse_genres(&html))
                .unwrap_or_default();
            if !genres.is_empty() {
                if let Ok(json) = serde_json::to_string(&genres) {
                    host::kv_set(KV_GENRES_KEY, &json);
                }
            }
            genres
        };
        Ok(parser::build_filter_defs(fetched))
    }

    fn home(&self, page: u32) -> ExtResult<Vec<HomeSection>> {
        let latest = self.latest(page)?;
        let mut sections = vec![HomeSection {
            title: "Update Terbaru".to_string(),
            items: latest.items,
        }];
        if page <= 1 {
            if let Ok(pop) = self.popular(1) {
                if !pop.items.is_empty() {
                    sections.push(HomeSection {
                        title: "Populer".to_string(),
                        items: pop.items,
                    });
                }
            }
        }
        Ok(sections)
    }

    fn popular(&self, page: u32) -> ExtResult<Page<MediaRef>> {
        self.fetch_ordered("popular", page)
    }

    fn latest(&self, page: u32) -> ExtResult<Page<MediaRef>> {
        self.fetch_ordered("update", page)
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
            Ok(html) => parser::parse_anime_list(&html),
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
        let url = format!("{base}/anime/{slug}/");
        let html = self.fetch_page(&url)?;
        parser::parse_details(&html, slug, &url)
    }

    fn episodes(&self, id: &str) -> ExtResult<Vec<Episode>> {
        let slug = id.trim_matches('/');
        let base = self.base_url();
        let url = format!("{base}/anime/{slug}/");
        let html = self.fetch_page(&url)?;
        parser::parse_episodes(&html)
    }

    fn videos(&self, episode_id: &str) -> ExtResult<Vec<VideoSource>> {
        let slug = episode_id.trim_matches('/');
        let base = self.base_url();
        let url = format!("{base}/{slug}/");
        let (html, final_url) = self.fetch_page_with_url(&url)?;

        let embeds = parser::parse_embed_buttons(&html);
        let mut sources: Vec<VideoSource> = Vec::new();

        for (label, embed_url) in embeds {
            let lower = embed_url.to_ascii_lowercase();
            // Skip hosts that require browser-side chunk decryption (mega.nz) or non-playable pages.
            if lower.contains("mega.nz") {
                continue;
            }
            let quality = detect_quality_from_label(&label);
            let resolved = lumen_resolvers::resolve_embed(&embed_url, &final_url, &label, quality);
            for src in resolved {
                if !sources.iter().any(|s| s.url == src.url) {
                    sources.push(src);
                }
            }
        }

        if sources.is_empty() {
            return Err(ExtensionError::new(
                ExtensionErrorKind::Parse,
                "tidak ada server video Samehadaku yang dapat diputar",
            ));
        }

        sources.sort_by_key(|a| {
            (
                std::cmp::Reverse(quality_rank(a.quality.as_deref())),
                std::cmp::Reverse(stream_reliability_rank(a)),
            )
        });
        Ok(sources)
    }

    fn schedule(&self) -> ExtResult<Vec<ScheduleDay>> {
        let url = format!("{}/jadwal-rilis/", self.base_url());
        let html = self.fetch_page(&url)?;
        parser::parse_schedule(&html)
    }
}

lumen_extension!(Samehadaku);

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_ext_sdk::host::mock::{with_host, NativeHostBridge};
    use lumen_model::{HttpRequest, StreamKind};
    use std::collections::BTreeMap;

    const FIX_LIST: &str = r#"
<main>
  <article class="animepost"><div class="animposx">
    <a href="https://v2.samehadaku.how/anime/frieren-s2/" title="Frieren Season 2">
      <img src="https://v2.samehadaku.how/wp-content/uploads/frieren.jpg" />
      <div class="title"><h2>Frieren Season 2 Sub Indo</h2></div>
    </a>
  </div></article>
  <a href="https://v2.samehadaku.how/genre/action/">Action</a>
  <label><input type="checkbox" name="genre[]" value="love-polygon" /> Love Polygon</label>
  <a class="next page-numbers" href="https://v2.samehadaku.how/daftar-anime-2/page/2/">Next</a>
</main>
"#;

    const FIX_DETAIL: &str = r#"
<html><head><meta property="og:image" content="https://v2.samehadaku.how/wp-content/uploads/frieren.jpg"></head>
<body><main>
  <h1>Frieren Season 2 Sub Indo</h1>
  <div class="entry-content-single"><p>Petualangan penyihir elf menuju utara berlanjut bersama Fern dan Stark.</p></div>
  <span class="score">8.95</span>
  <span>Status</span><span>Currently Airing</span>
  <span>Released</span><span>2026</span>
  <a href="https://v2.samehadaku.how/genre/fantasy/">Fantasy</a>
  <a href="https://v2.samehadaku.how/frieren-s2-episode-2/">Episode 2</a>
  <a href="https://v2.samehadaku.how/frieren-s2-episode-1/">Episode 1</a>
</main></body></html>
"#;

    const FIX_EPISODE: &str = r#"
<div class="player-server-btn" data-embed="&lt;iframe src=&quot;https://filedon.co/embed/abc&quot;&gt;&lt;/iframe&gt;">VIP STREAMING</div>
<div class="player-server-btn" data-embed="&lt;iframe src=&quot;https://icefile.biz.id/embed/xyz&quot;&gt;&lt;/iframe&gt;">VIP HD</div>
"#;

    const FIX_SCHEDULE: &str = r#"
<div @click="activeDay === 'monday'">Senin</div>
<div @click="activeDay === 'tuesday'">Selasa</div>
<div x-show="activeDay === 'monday'">
  <a href="https://v2.samehadaku.how/anime/frieren-s2/" title="Frieren Season 2"><img src="https://v2.samehadaku.how/wp-content/uploads/frieren.jpg" /></a>
</div>
<div x-show="activeDay === 'tuesday'"></div>
"#;

    struct FixtureHost;
    impl NativeHostBridge for FixtureHost {
        fn http_fetch(&self, req: &HttpRequest) -> Result<HttpResponse, String> {
            let body = if req.url.contains("filedon.co/embed/") {
                r#"<div data-page="{&quot;props&quot;:{&quot;url&quot;:&quot;https://r2.example.test/frieren-01-1080p.mkv&quot;,&quot;files&quot;:{&quot;name&quot;:&quot;Frieren-01-1080p.mkv&quot;}}}"></div>"#
            } else if req.url.contains("icefile.biz.id/embed/") {
                r#"<script>const x={"sources":[{"url":"\/api\/v1\/media\/xyz\/file.mp4","res":"1280 × 720","label":"720p"}]};</script>"#
            } else if req.url.contains("/jadwal-rilis/") {
                FIX_SCHEDULE
            } else if req.url.contains("/anime/frieren-s2/") {
                FIX_DETAIL
            } else if req.url.contains("frieren-s2-episode-") {
                FIX_EPISODE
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
            Ok(String::new())
        }
        fn setting_get(&self, _key: &str) -> Option<String> {
            None
        }
    }

    #[test]
    fn parses_samehadaku_end_to_end() {
        with_host(FixtureHost, || {
            let m = Samehadaku.manifest();
            assert_eq!(m.id, "samehadaku");
            assert_eq!(m.kinds, vec![MediaKind::Anime]);
            assert!(m.capabilities.filters);
            assert!(m.capabilities.schedule);

            let pop = Samehadaku.popular(1).expect("popular");
            assert_eq!(pop.items.len(), 1);
            assert!(pop.has_next);
            assert_eq!(pop.items[0].title, "Frieren Season 2");

            let defs = Samehadaku.filters().expect("filters");
            let genre_def = defs.iter().find(|f| f.key == "genre").expect("genre filter");
            assert!(genre_def.options.iter().any(|o| o.value == "love-polygon"));

            let mut f = BTreeMap::new();
            f.insert("genre".into(), "love-polygon".into());
            let built_url = parser::build_search_url(
                DEFAULT_BASE_URL,
                &SearchInput {
                    query: String::new(),
                    filters: f.clone(),
                    page: 1,
                },
            );
            assert_eq!(
                built_url.as_deref(),
                Some("https://v2.samehadaku.how/genre/love-polygon/")
            );
            let res = Samehadaku
                .search(SearchInput {
                    query: String::new(),
                    filters: f,
                    page: 1,
                })
                .expect("filtered");
            assert_eq!(res.items.len(), 1);

            let det = Samehadaku.details("frieren-s2").expect("details");
            assert_eq!(det.reference.title, "Frieren Season 2");
            assert_eq!(det.status.as_deref(), Some("Currently Airing"));
            assert_eq!(det.year, Some(2026));
            assert_eq!(det.rating, Some(8.95));

            let eps = Samehadaku.episodes("frieren-s2").expect("episodes");
            assert_eq!(eps.len(), 2);
            assert_eq!(eps[0].number, 1.0);
            assert_eq!(eps[1].number, 2.0);

            let vids = Samehadaku.videos("frieren-s2-episode-1").expect("videos");
            assert_eq!(vids.len(), 2);
            assert_eq!(vids[0].quality.as_deref(), Some("1080p"));
            assert_eq!(vids[0].kind, StreamKind::Mp4);
            assert_eq!(vids[1].quality.as_deref(), Some("720p"));

            let sched = Samehadaku.schedule().expect("schedule");
            assert_eq!(sched.len(), 1);
            assert_eq!(sched[0].weekday, "Senin");
        });
    }
}
