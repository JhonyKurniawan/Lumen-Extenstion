use lumen_model::{FilterDef, FilterKind, FilterOption, MediaRef, SearchInput};

pub enum SearchPlan {
    ApiSearch {
        keyword: String,
        sort: u8,
        duration_type: u8,
    },
    FilterTrending {
        duration_type: u8,
        sort: u8,
    },
}

pub fn build_filter_defs() -> Vec<FilterDef> {
    vec![
        FilterDef {
            key: "sort".to_string(),
            label: "Urutkan".to_string(),
            kind: FilterKind::Select,
            options: vec![
                opt("", "Relevan (default)"),
                opt("2", "Terbaru"),
                opt("3", "Paling banyak ditonton"),
            ],
            default_value: String::new(),
            placeholder: None,
        },
        FilterDef {
            key: "duration".to_string(),
            label: "Durasi".to_string(),
            kind: FilterKind::Select,
            options: vec![
                opt("", "Semua durasi"),
                opt("1", "Di bawah 5 menit"),
                opt("2", "5–20 menit"),
                opt("3", "Lebih dari 20 menit"),
            ],
            default_value: String::new(),
            placeholder: None,
        },
        FilterDef {
            key: "category".to_string(),
            label: "Kategori".to_string(),
            kind: FilterKind::Select,
            options: vec![
                opt("", "Semua kategori"),
                opt("anime", "Anime"),
                opt("film sub indo", "Film"),
                opt("gaming", "Gaming"),
                opt("musik", "Musik"),
                opt("hiburan", "Hiburan"),
                opt("vlog", "Vlog"),
                opt("tutorial", "Tutorial"),
                opt("komedi", "Komedi"),
                opt("olahraga", "Olahraga"),
                opt("teknologi", "Teknologi"),
            ],
            default_value: String::new(),
            placeholder: Some("Cari kategori...".to_string()),
        },
    ]
}

pub fn plan_search(input: &SearchInput) -> SearchPlan {
    let query = input.query.trim();
    let category = filter_value(input, "category").trim();
    let sort = match filter_value(input, "sort").trim() {
        "2" => 2,
        "3" => 3,
        _ => 0,
    };
    let duration_type = match filter_value(input, "duration").trim() {
        "1" => 1,
        "2" => 2,
        "3" => 3,
        _ => 0,
    };

    if !query.is_empty() {
        let keyword = if category.is_empty() {
            query.to_string()
        } else {
            format!("{query} {category}")
        };
        return SearchPlan::ApiSearch {
            keyword,
            sort,
            duration_type,
        };
    }

    if !category.is_empty() {
        return SearchPlan::ApiSearch {
            keyword: category.to_string(),
            sort,
            duration_type,
        };
    }

    SearchPlan::FilterTrending {
        duration_type,
        sort,
    }
}

pub fn apply_local_duration_filter(items: Vec<MediaRef>, duration_type: u8) -> Vec<MediaRef> {
    if duration_type == 0 {
        return items;
    }
    items
        .into_iter()
        .filter(
            |m| match m.duration.as_deref().and_then(parse_duration_secs) {
                Some(secs) => match duration_type {
                    1 => secs < 5 * 60,
                    2 => (5 * 60..=20 * 60).contains(&secs),
                    3 => secs > 20 * 60,
                    _ => true,
                },
                None => false,
            },
        )
        .collect()
}

pub fn parse_duration_secs(text: &str) -> Option<u64> {
    let parts: Vec<u64> = text
        .trim()
        .split(':')
        .map(|p| p.trim().parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?;
    match parts.as_slice() {
        [m, s] => Some(m * 60 + s),
        [h, m, s] => Some(h * 3600 + m * 60 + s),
        _ => None,
    }
}

fn filter_value<'a>(input: &'a SearchInput, key: &str) -> &'a str {
    input.filters.get(key).map(String::as_str).unwrap_or("")
}

fn opt(value: &str, label: &str) -> FilterOption {
    FilterOption {
        value: value.to_string(),
        label: label.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_model::MediaKind;
    use std::collections::BTreeMap;

    #[test]
    fn supports_empty_query_with_category_or_duration_filters() {
        let with_cat = SearchInput {
            query: String::new(),
            filters: BTreeMap::from([
                ("category".to_string(), "gaming".to_string()),
                ("sort".to_string(), "2".to_string()),
                ("duration".to_string(), "2".to_string()),
            ]),
            page: 1,
        };
        match plan_search(&with_cat) {
            SearchPlan::ApiSearch {
                keyword,
                sort,
                duration_type,
            } => {
                assert_eq!(keyword, "gaming");
                assert_eq!(sort, 2);
                assert_eq!(duration_type, 2);
            }
            SearchPlan::FilterTrending { .. } => panic!("expected ApiSearch"),
        }

        let only_dur = SearchInput {
            query: String::new(),
            filters: BTreeMap::from([("duration".to_string(), "1".to_string())]),
            page: 1,
        };
        assert!(matches!(
            plan_search(&only_dur),
            SearchPlan::FilterTrending {
                duration_type: 1,
                ..
            }
        ));
    }

    #[test]
    fn filters_items_by_parsed_duration_buckets() {
        let sample = vec![
            MediaRef {
                source_id: "bilibili".into(),
                id: "1".into(),
                kind: MediaKind::Video,
                title: "Short".into(),
                cover_url: None,
                url: String::new(),
                duration: Some("2:30".into()),
            },
            MediaRef {
                source_id: "bilibili".into(),
                id: "2".into(),
                kind: MediaKind::Video,
                title: "Medium".into(),
                cover_url: None,
                url: String::new(),
                duration: Some("12:00".into()),
            },
            MediaRef {
                source_id: "bilibili".into(),
                id: "3".into(),
                kind: MediaKind::Video,
                title: "Long".into(),
                cover_url: None,
                url: String::new(),
                duration: Some("1:15:00".into()),
            },
        ];
        assert_eq!(apply_local_duration_filter(sample.clone(), 1).len(), 1);
        assert_eq!(apply_local_duration_filter(sample.clone(), 2).len(), 1);
        assert_eq!(apply_local_duration_filter(sample, 3).len(), 1);
    }
}
