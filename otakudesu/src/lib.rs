mod parser;
mod videos;

use lumen_ext_sdk::host;
use lumen_ext_sdk::serde_json;
use lumen_ext_sdk::{lumen_extension, ExtResult, Extension};
use lumen_model::{
    Episode, ExtensionCapabilities, ExtensionError, ExtensionErrorKind, ExtensionManifest,
    ExtensionSettingDef, FilterDef, FilterKind, FilterOption, HomeSection, MediaDetails, MediaKind,
    MediaRef, Page, ScheduleDay, SearchInput, SettingFieldKind, VideoSource,
};

const DEFAULT_BASE_URL: &str = "https://otakudesu.show";
const KV_GENRES_KEY: &str = "otakudesu_genres_v1";
const FALLBACK_GENRES: &[(&str, &str)] = &[
    ("action", "Action"),
    ("adventure", "Adventure"),
    ("comedy", "Comedy"),
    ("drama", "Drama"),
    ("fantasy", "Fantasy"),
    ("romance", "Romance"),
    ("sci-fi", "Sci-Fi"),
    ("shounen", "Shounen"),
    ("slice-of-life", "Slice of Life"),
    ("supernatural", "Supernatural"),
];

#[derive(Default)]
pub struct Otakudesu;

impl Otakudesu {
    fn base_url(&self) -> String {
        host::setting_get("base_url")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string())
            .trim_end_matches('/')
            .to_string()
    }

    fn fetch_page_with_url(&self, url: &str) -> ExtResult<(String, String)> {
        let resp = host::http_get(url, Vec::new())?;
        if resp.status == 403 && resp.body.to_ascii_lowercase().contains("cloudflare") {
            return Err(ExtensionError::new(
                ExtensionErrorKind::Challenge,
                "situs meminta verifikasi Cloudflare; buka WebView untuk melanjutkan",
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
}

impl Extension for Otakudesu {
    fn manifest(&self) -> ExtensionManifest {
        ExtensionManifest {
            id: parser::SOURCE_ID.to_string(),
            name: "Otakudesu".to_string(),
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
                "https://otakudesu.show/wp-content/uploads/2017/06/Logo-1.png".to_string(),
            ),
            settings: vec![ExtensionSettingDef {
                key: "base_url".to_string(),
                label: "Alamat situs (base URL)".to_string(),
                description: Some("Ubah domain apabila alamat Otakudesu berpindah.".to_string()),
                default_value: DEFAULT_BASE_URL.to_string(),
                kind: SettingFieldKind::Url,
            }],
        }
    }

    fn home(&self, _page: u32) -> ExtResult<Vec<HomeSection>> {
        let url = format!("{}/", self.base_url());
        let html = self.fetch_page(&url)?;
        parser::parse_home(&html)
    }

    fn popular(&self, page: u32) -> ExtResult<Page<MediaRef>> {
        let base = self.base_url();
        let url = if page <= 1 {
            format!("{base}/complete-anime/")
        } else {
            format!("{base}/complete-anime/page/{page}/")
        };
        let html = self.fetch_page(&url)?;
        parser::parse_list_page(&html)
    }

    fn latest(&self, page: u32) -> ExtResult<Page<MediaRef>> {
        let base = self.base_url();
        let url = if page <= 1 {
            format!("{base}/ongoing-anime/")
        } else {
            format!("{base}/ongoing-anime/page/{page}/")
        };
        let html = self.fetch_page(&url)?;
        parser::parse_list_page(&html)
    }

    fn filters(&self) -> ExtResult<Vec<FilterDef>> {
        let fetched = if let Some(cached) = host::kv_get(KV_GENRES_KEY) {
            serde_json::from_str::<Vec<FilterOption>>(&cached).unwrap_or_default()
        } else {
            let url = format!("{}/genre-list/", self.base_url());
            let list = self
                .fetch_page(&url)
                .map(|html| parser::parse_genre_list(&html))
                .unwrap_or_default();
            if !list.is_empty() {
                if let Ok(json) = serde_json::to_string(&list) {
                    host::kv_set(KV_GENRES_KEY, &json);
                }
            }
            list
        };

        let mut genres = vec![FilterOption {
            value: String::new(),
            label: "Semua genre".to_string(),
        }];
        if fetched.is_empty() {
            for (val, label) in FALLBACK_GENRES {
                genres.push(FilterOption {
                    value: (*val).to_string(),
                    label: (*label).to_string(),
                });
            }
        } else {
            genres.extend(fetched);
        }

        Ok(vec![
            FilterDef {
                key: "genre".to_string(),
                label: "Genre".to_string(),
                kind: FilterKind::Select,
                options: genres,
                default_value: String::new(),
                placeholder: Some("Cari genre...".to_string()),
            },
            FilterDef {
                key: "status".to_string(),
                label: "Status".to_string(),
                kind: FilterKind::Select,
                options: vec![
                    FilterOption {
                        value: String::new(),
                        label: "Semua status".to_string(),
                    },
                    FilterOption {
                        value: "ongoing".to_string(),
                        label: "On-going".to_string(),
                    },
                    FilterOption {
                        value: "complete".to_string(),
                        label: "Tamat".to_string(),
                    },
                ],
                default_value: String::new(),
                placeholder: None,
            },
        ])
    }

    fn search(&self, input: SearchInput) -> ExtResult<Page<MediaRef>> {
        let query = input.query.trim();
        if !query.is_empty() {
            let encoded = lumen_ext_sdk::urlencoding::encode(query);
            let url = format!("{}/?s={encoded}&post_type=anime", self.base_url());
            let html = self.fetch_page(&url)?;
            return parser::parse_search(&html);
        }

        let genre = input
            .filters
            .get("genre")
            .map(|s| s.trim().trim_matches('/'))
            .unwrap_or("");
        if !genre.is_empty() {
            let base = self.base_url();
            let page = input.page.max(1);
            let url = if page <= 1 {
                format!("{base}/genres/{genre}/")
            } else {
                format!("{base}/genres/{genre}/page/{page}/")
            };
            return match self.fetch_page(&url) {
                Ok(html) => parser::parse_genre_page(&html),
                Err(err) if page > 1 && err.kind == ExtensionErrorKind::NotFound => Ok(Page {
                    items: Vec::new(),
                    has_next: false,
                }),
                Err(err) => Err(err),
            };
        }

        match input.filters.get("status").map(|s| s.trim()) {
            Some("ongoing") => self.latest(input.page),
            Some("complete") => self.popular(input.page),
            _ => Ok(Page {
                items: Vec::new(),
                has_next: false,
            }),
        }
    }

    fn details(&self, id: &str) -> ExtResult<MediaDetails> {
        let slug = id.trim_matches('/');
        let url = format!("{}/anime/{slug}/", self.base_url());
        let html = self.fetch_page(&url)?;
        parser::parse_details(&html, slug, &url)
    }

    fn episodes(&self, id: &str) -> ExtResult<Vec<Episode>> {
        let slug = id.trim_matches('/');
        let url = format!("{}/anime/{slug}/", self.base_url());
        let html = self.fetch_page(&url)?;
        parser::parse_episodes(&html)
    }

    fn videos(&self, episode_id: &str) -> ExtResult<Vec<VideoSource>> {
        let slug = episode_id.trim_matches('/');
        let base = self.base_url();
        let url = format!("{base}/episode/{slug}/");
        let (html, final_url) = self.fetch_page_with_url(&url)?;
        // Use the post-redirect origin (e.g. otakudesu.blog -> otakudesu.show) so
        // WordPress admin-ajax.php POST requests never get downgraded to GET by HTTP 301.
        let effective_base = origin_of(&final_url).unwrap_or(base);
        videos::extract_episode_videos(&html, &effective_base, &final_url)
    }

    fn schedule(&self) -> ExtResult<Vec<ScheduleDay>> {
        let url = format!("{}/jadwal-rilis/", self.base_url());
        let html = self.fetch_page(&url)?;
        parser::parse_schedule(&html)
    }
}

lumen_extension!(Otakudesu);

fn origin_of(url: &str) -> Option<String> {
    let scheme_end = url.find("://")?;
    let rest = &url[scheme_end + 3..];
    let host_end = rest.find('/').unwrap_or(rest.len());
    if host_end == 0 {
        return None;
    }
    Some(format!("{}{}", &url[..scheme_end + 3], &rest[..host_end]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_ext_sdk::base64::Engine;
    use lumen_ext_sdk::host::mock::{with_host, NativeHostBridge};
    use lumen_model::{HttpRequest, HttpResponse, StreamKind};
    use std::collections::BTreeMap;

    const FIX_HOME: &str = include_str!("../fixtures/home.html");
    const FIX_ONGOING: &str = include_str!("../fixtures/ongoing.html");
    const FIX_COMPLETE: &str = include_str!("../fixtures/complete.html");
    const FIX_SEARCH: &str = include_str!("../fixtures/search.html");
    const FIX_DETAIL: &str = include_str!("../fixtures/detail.html");
    const FIX_EPISODE: &str = include_str!("../fixtures/episode.html");
    const FIX_SCHEDULE: &str = include_str!("../fixtures/schedule.html");
    const FIX_GENRE_LIST: &str = include_str!("../fixtures/genre_list.html");
    const FIX_GENRE_ACTION: &str = include_str!("../fixtures/genre_action.html");

    struct FixtureHost {
        custom_base_url: Option<String>,
    }

    impl NativeHostBridge for FixtureHost {
        fn http_fetch(&self, req: &HttpRequest) -> Result<HttpResponse, String> {
            let url = req.url.as_str();
            let body = if url.ends_with("/ongoing-anime/") {
                FIX_ONGOING.to_string()
            } else if url.ends_with("/complete-anime/") {
                FIX_COMPLETE.to_string()
            } else if url.contains("/?s=") {
                FIX_SEARCH.to_string()
            } else if url.contains("/anime/") {
                FIX_DETAIL.to_string()
            } else if url.contains("/episode/") {
                FIX_EPISODE.to_string()
            } else if url.contains("/jadwal-rilis/") {
                FIX_SCHEDULE.to_string()
            } else if url.contains("/genre-list/") {
                FIX_GENRE_LIST.to_string()
            } else if url.contains("/genres/action/") {
                FIX_GENRE_ACTION.to_string()
            } else if url.contains("admin-ajax.php") {
                let req_body = req.body.as_deref().unwrap_or("");
                if req_body.contains("aa1208d27f29ca340c92c66d1926f13f") {
                    r#"{"data":"mocknonce123"}"#.to_string()
                } else {
                    let iframe = r#"<iframe src="https://desustream.net/dstream/arcg/?id=mock720"></iframe>"#;
                    let b64 =
                        lumen_ext_sdk::base64::engine::general_purpose::STANDARD.encode(iframe);
                    format!(r#"{{"data":"{b64}"}}"#)
                }
            } else if url.contains("desustream.com/dstream/otakuwatch7") {
                r#"<video><source src="https://rr2---sn.googlevideo.com/videoplayback?id=1&amp;mime=video/mp4" type="video/mp4"></video>"#.to_string()
            } else if url.contains("desustream.net/dstream/arcg") {
                r#"<script>jwplayer("p").setup({file:"https://archive.org/download/mock/ep12-720p.mp4"});</script>"#.to_string()
            } else if url.trim_end_matches('/').ends_with("otakudesu.blog")
                || url.trim_end_matches('/').ends_with("otakudesu.show")
                || url.trim_end_matches('/').ends_with("otakudesu.custom")
            {
                FIX_HOME.to_string()
            } else {
                return Err(format!("URL fixture tidak dikenal: {url}"));
            };

            Ok(HttpResponse {
                status: 200,
                headers: Vec::new(),
                body,
                body_base64: None,
                final_url: req.url.clone(),
            })
        }

        fn js_eval(&self, _code: &str, _input: &str) -> Result<String, String> {
            Ok(String::new())
        }

        fn setting_get(&self, key: &str) -> Option<String> {
            if key == "base_url" {
                self.custom_base_url.clone()
            } else {
                None
            }
        }
    }

    #[test]
    fn fixture_manifest_and_custom_base_url() {
        let ext = Otakudesu;
        let m = ext.manifest();
        assert_eq!(m.id, "otakudesu");
        assert_eq!(m.kinds, vec![MediaKind::Anime]);
        assert!(m.capabilities.schedule);
        assert!(m.settings.iter().any(|s| s.key == "base_url"));

        with_host(
            FixtureHost {
                custom_base_url: Some("https://otakudesu.custom/".into()),
            },
            || {
                let home = ext.home(1).expect("home with custom base_url");
                assert!(!home.is_empty());
            },
        );
    }

    #[test]
    fn fixture_home_popular_latest_search() {
        let ext = Otakudesu;
        with_host(
            FixtureHost {
                custom_base_url: None,
            },
            || {
                let sections = ext.home(1).expect("home");
                assert_eq!(sections.len(), 2);
                assert!(!sections[0].items.is_empty());
                assert!(!sections[1].items.is_empty());

                let popular = ext.popular(1).expect("popular");
                assert!(!popular.items.is_empty());
                assert!(popular.has_next);

                let latest = ext.latest(1).expect("latest");
                assert!(!latest.items.is_empty());
                assert!(latest.has_next);

                let search = ext
                    .search(SearchInput {
                        query: "naruto".into(),
                        filters: BTreeMap::new(),
                        page: 1,
                    })
                    .expect("search");
                assert!(!search.items.is_empty());
                assert!(search
                    .items
                    .iter()
                    .any(|m| m.title.to_ascii_lowercase().contains("naruto")));
            },
        );
    }

    #[test]
    fn fixture_details_episodes_videos_schedule() {
        let ext = Otakudesu;
        with_host(
            FixtureHost {
                custom_base_url: None,
            },
            || {
                let details = ext.details("sayonara-lara-sub-indo").expect("details");
                assert_eq!(details.reference.title, "Sayonara Lara");
                assert_eq!(details.status.as_deref(), Some("Completed"));
                assert_eq!(details.year, Some(2026));
                assert!(details.synopsis.is_some());
                assert!(!details.genres.is_empty());

                let episodes = ext.episodes("sayonara-lara-sub-indo").expect("episodes");
                assert_eq!(episodes.len(), 12);
                assert_eq!(episodes[0].number, 1.0);
                assert_eq!(episodes[11].number, 12.0);

                let vids = ext.videos("syrnrla-episode-12-sub-indo").expect("videos");
                assert!(vids.len() >= 2, "expected multiple resolved mirrors");
                assert!(vids.iter().any(|v| v.kind == StreamKind::Mp4));
                assert!(vids.iter().any(|v| v.url.contains("googlevideo.com")));
                assert!(vids.iter().any(|v| v.url.contains("archive.org")));

                let schedule = ext.schedule().expect("schedule");
                assert!(schedule.len() >= 7);
                assert!(schedule.iter().any(|d| d.weekday == "Senin"));

                let defs = ext.filters().expect("filters");
                assert_eq!(defs.len(), 2);
                assert_eq!(defs[0].key, "genre");
                assert!(defs[0].options.iter().any(|o| o.value == "action"));

                let mut f_genre = BTreeMap::new();
                f_genre.insert("genre".into(), "action".into());
                let genre_res = ext
                    .search(SearchInput {
                        query: String::new(),
                        filters: f_genre,
                        page: 1,
                    })
                    .expect("genre search");
                assert_eq!(genre_res.items.len(), 2);
                assert!(genre_res.has_next);

                let mut f_status = BTreeMap::new();
                f_status.insert("status".into(), "ongoing".into());
                let status_res = ext
                    .search(SearchInput {
                        query: String::new(),
                        filters: f_status,
                        page: 1,
                    })
                    .expect("status search");
                assert!(!status_res.items.is_empty());
            },
        );
    }
}
