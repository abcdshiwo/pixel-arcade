use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

const RAW_CATALOG_JSON: &str = include_str!("../data/arcade-title-catalog.json");

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalizedTitle {
    pub zh: String,
    pub en: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogEntry {
    pub key: String,
    pub title_zh: String,
    pub title_en: String,
    #[serde(default)]
    pub aliases: Vec<String>,
}

static CATALOG_BY_KEY: OnceLock<HashMap<String, CatalogEntry>> = OnceLock::new();

fn catalog() -> &'static HashMap<String, CatalogEntry> {
    CATALOG_BY_KEY.get_or_init(|| {
        let rows: Vec<CatalogEntry> = serde_json::from_str(RAW_CATALOG_JSON)
            .expect("embedded arcade-title-catalog.json must be valid JSON");
        let mut map = HashMap::with_capacity(rows.len());
        for mut row in rows {
            row.key = row.key.trim().to_lowercase();
            if !row.key.is_empty() {
                map.insert(row.key.clone(), row);
            }
        }
        map
    })
}

/// Builds the catalog lookup key matching `web/src/utils/arcadeTitles.js`:
/// `"{core_lower}:{set_lower}"`, or `None` if either component is empty.
pub fn arcade_title_key(core_name: Option<&str>, set_name: &str) -> Option<String> {
    let core = core_name.map(str::trim).filter(|s| !s.is_empty())?;
    let set = set_name.trim();
    if set.is_empty() {
        return None;
    }
    Some(format!("{}:{}", core.to_lowercase(), set.to_lowercase()))
}

/// Returns the embedded arcade catalog entry matching `(core_name, set_name)`.
pub fn lookup_catalog_entry(
    core_name: Option<&str>,
    set_name: &str,
) -> Option<&'static CatalogEntry> {
    let key = arcade_title_key(core_name, set_name)?;
    catalog().get(&key)
}

/// Returns `{ zh, en }` for known arcade titles, or `None` when not in the catalog.
pub fn lookup_localized_title(core_name: Option<&str>, set_name: &str) -> Option<LocalizedTitle> {
    let entry = lookup_catalog_entry(core_name, set_name)?;
    Some(LocalizedTitle {
        zh: entry.title_zh.clone(),
        en: entry.title_en.clone(),
    })
}

/// Builds a normalized, lowercased, space-separated search corpus covering:
/// `title`, `set_name`, `core_name`, and any matching catalog Chinese/English titles and aliases.
pub fn build_search_text(title: &str, set_name: &str, core_name: Option<&str>) -> String {
    let mut seen: HashSet<String> = HashSet::new();
    let mut parts: Vec<String> = Vec::new();

    let mut push_unique = |raw: &str| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        let lower = trimmed.to_lowercase();
        if seen.insert(lower.clone()) {
            parts.push(lower);
        }
    };

    push_unique(title);
    push_unique(set_name);
    if let Some(core) = core_name {
        push_unique(core);
    }

    if let Some(entry) = lookup_catalog_entry(core_name, set_name) {
        push_unique(&entry.title_zh);
        push_unique(&entry.title_en);
        for alias in &entry.aliases {
            push_unique(alias);
        }
    }

    parts.join(" ")
}

/// Returns the number of entries in the embedded arcade title catalog.
pub fn catalog_len() -> usize {
    catalog().len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_embedded_catalog_and_matches_keys() {
        assert_eq!(catalog_len(), 656);

        assert_eq!(
            arcade_title_key(Some("  FBAlpha2012 "), " 3WondersR1 "),
            Some("fbalpha2012:3wondersr1".to_string())
        );
        assert_eq!(arcade_title_key(None, "3wondersr1"), None);
        assert_eq!(arcade_title_key(Some("  "), "3wondersr1"), None);
        assert_eq!(arcade_title_key(Some("fbneo"), "   "), None);

        let hit = lookup_localized_title(Some("FBALPHA2012"), "3WONDERSR1")
            .expect("catalog entry should exist");
        assert!(hit.zh.contains("三奇迹"));
        assert!(hit.en.contains("Three Wonders"));

        assert_eq!(lookup_localized_title(Some("fceumm"), "unknown_game"), None);
        assert_eq!(lookup_localized_title(None, "3wondersr1"), None);
    }

    #[test]
    fn builds_deduplicated_lowercase_search_text() {
        let with_catalog = build_search_text("Three Wonders", "3wondersr1", Some("fbalpha2012"));
        assert!(with_catalog.contains("three wonders"));
        assert!(with_catalog.contains("3wondersr1"));
        assert!(with_catalog.contains("fbalpha2012"));
        assert!(with_catalog.contains("三奇迹"));
        assert!(with_catalog.contains("3wonders"));
        // Deduplicated exact entry check
        assert_eq!(
            with_catalog
                .split(' ')
                .filter(|t| *t == "fbalpha2012")
                .count(),
            1
        );

        let without_catalog = build_search_text("超级马力欧兄弟", "super_mario_bros", None);
        assert_eq!(without_catalog, "超级马力欧兄弟 super_mario_bros");

        let custom_core = build_search_text("Contra", "contra_nes", Some("FCEUMM"));
        assert_eq!(custom_core, "contra contra_nes fceumm");
    }
}
