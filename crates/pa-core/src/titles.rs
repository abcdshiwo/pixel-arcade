use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use pinyin::{ToPinyin, ToPinyinMulti};
use serde::{Deserialize, Serialize};

const RAW_CATALOG_JSON: &str = include_str!("../data/arcade-title-catalog.json");

/// Current schema/algorithm version for `roms.search_text`, `roms.search_base_text`,
/// and `roms.search_initials`. Bump this whenever `build_search_corpus` changes so
/// existing rows are recomputed once in the background.
pub const SEARCH_TEXT_VERSION: i16 = 1;

const MAX_FULL_VARIANTS: usize = 8;
const MAX_INITIAL_VARIANTS: usize = 8;
const MAX_READINGS_PER_CHAR: usize = 3;
const MAX_PINYIN_BYTES: usize = 512;
const MAX_PINYIN_SOURCES: usize = 6;
const MIN_INITIALS_LEN: usize = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchCorpus {
    /// Combined lowercase search text (base text + full pinyin + initials).
    /// Also returned directly by `build_search_text`.
    pub search_text: String,
    /// Base lowercase search text WITHOUT generated pinyin or initials
    /// (title, set_name, core_name, catalog zh/en/aliases).
    pub base_text: String,
    /// Space-separated lowercase pinyin initials (each >= 2 chars).
    pub initials: String,
}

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

fn normalize_pinyin_syllable(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            'ü' | 'Ü' => out.push('v'),
            c if c.is_ascii_alphanumeric() => out.push(c.to_ascii_lowercase()),
            _ => {}
        }
    }
    out
}

fn has_han_for_pinyin(s: &str) -> bool {
    s.chars().any(|c| c.to_pinyin().is_some())
}

/// Strips parenthetical metadata like `（940520 欧洲版）` or `(Japan)` so arcade region/bootleg
/// tags do not pollute pinyin/initials across hundreds of games.
/// Falls back to the original text if stripping leaves no Han characters.
fn strip_parenthetical_metadata(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut depth: usize = 0;
    for ch in input.chars() {
        match ch {
            '(' | '（' => depth = depth.saturating_add(1),
            ')' | '）' => {
                depth = depth.saturating_sub(1);
            }
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    let trimmed = out.trim();
    if !trimmed.is_empty() && has_han_for_pinyin(trimmed) {
        trimmed.to_string()
    } else {
        input.trim().to_string()
    }
}

/// Preferred common readings for frequent game-title polyphones so rare/archaic readings
/// never crowd out the pronunciation players actually type.
fn preferred_readings(ch: char) -> &'static [&'static str] {
    match ch {
        '重' => &["zhong", "chong"],
        '弹' => &["dan", "tan"],
        '传' => &["chuan", "zhuan"],
        '乐' => &["le", "yue"],
        '长' => &["chang", "zhang"],
        '行' => &["xing", "hang"],
        '都' => &["du", "dou"],
        '奇' => &["qi"],
        '将' => &["jiang"],
        '大' => &["da"],
        '卡' => &["ka"],
        '陆' => &["lu"],
        '斗' => &["dou"],
        '角' => &["jiao", "jue"],
        '血' => &["xue", "xie"],
        '解' => &["jie", "xie"],
        '降' => &["jiang", "xiang"],
        '朝' => &["chao", "zhao"],
        '藏' => &["cang", "zang"],
        '调' => &["tiao", "diao"],
        '落' => &["luo"],
        '色' => &["se"],
        '数' => &["shu"],
        '少' => &["shao"],
        '觉' => &["jue", "jiao"],
        '模' => &["mo", "mu"],
        '暴' => &["bao"],
        '龟' => &["gui"],
        '绿' => &["lv", "lu"],
        '女' => &["nv"],
        '率' => &["lv", "shuai"],
        '参' => &["can", "shen"],
        '宿' => &["su", "xiu"],
        '露' => &["lu", "lou"],
        '冠' => &["guan"],
        '发' => &["fa"],
        '空' => &["kong"],
        '背' => &["bei"],
        '处' => &["chu"],
        '切' => &["qie"],
        '干' => &["gan"],
        '差' => &["cha", "chai"],
        '系' => &["xi", "ji"],
        '转' => &["zhuan"],
        '圈' => &["quan"],
        '丧' => &["sang"],
        '强' => &["qiang"],
        '假' => &["jia"],
        '量' => &["liang"],
        '没' => &["mei", "mo"],
        '还' => &["hai", "huan"],
        '得' => &["de", "dei"],
        '着' => &["zhe", "zhao"],
        '地' => &["di", "de"],
        '的' => &["de", "di"],
        '折' => &["zhe", "she"],
        '壳' => &["ke", "qiao"],
        '爪' => &["zhua", "zhao"],
        '混' => &["hun"],
        '坏' => &["huai"],
        '啊' => &["a"],
        '阿' => &["a"],
        _ => &[],
    }
}

fn push_reading_unique(readings: &mut Vec<String>, raw: &str) -> bool {
    if readings.len() >= MAX_READINGS_PER_CHAR {
        return false;
    }
    let norm = normalize_pinyin_syllable(raw);
    if !norm.is_empty() && !readings.contains(&norm) {
        readings.push(norm);
    }
    readings.len() < MAX_READINGS_PER_CHAR
}

fn char_pinyin_readings(ch: char) -> Option<Vec<String>> {
    let primary = ch.to_pinyin()?;
    let mut readings: Vec<String> = Vec::with_capacity(MAX_READINGS_PER_CHAR);

    let preferred = preferred_readings(ch);
    if !preferred.is_empty() {
        for p in preferred {
            if !push_reading_unique(&mut readings, p) {
                break;
            }
        }
        return (!readings.is_empty()).then_some(readings);
    }

    push_reading_unique(&mut readings, primary.plain());
    if let Some(multi) = ch.to_pinyin_multi() {
        for p in multi {
            if !push_reading_unique(&mut readings, p.plain()) {
                break;
            }
        }
    }
    (!readings.is_empty()).then_some(readings)
}

enum PinyinSlot {
    Han(Vec<String>),
    Ascii(char),
}

fn build_slots(text: &str) -> Vec<PinyinSlot> {
    let mut slots = Vec::new();
    for ch in text.chars() {
        if let Some(readings) = char_pinyin_readings(ch) {
            slots.push(PinyinSlot::Han(readings));
        } else if ch.is_ascii_alphanumeric() {
            slots.push(PinyinSlot::Ascii(ch.to_ascii_lowercase()));
        }
    }
    slots
}

fn render_slots(
    slots: &[PinyinSlot],
    override_slot: Option<(usize, usize)>,
    initials: bool,
) -> String {
    let mut out = String::with_capacity(if initials {
        slots.len()
    } else {
        slots.len().saturating_mul(4)
    });
    for (idx, slot) in slots.iter().enumerate() {
        match slot {
            PinyinSlot::Han(readings) => {
                let pick = match override_slot {
                    Some((oi, ri)) if oi == idx && ri < readings.len() => ri,
                    _ => 0,
                };
                let syllable = &readings[pick];
                if initials {
                    if let Some(first) = syllable.chars().next() {
                        out.push(first);
                    }
                } else {
                    out.push_str(syllable);
                }
            }
            PinyinSlot::Ascii(c) => out.push(*c),
        }
    }
    out
}

fn extract_pinyin_sources(raw: &str) -> Vec<String> {
    let cleaned = strip_parenthetical_metadata(raw);
    if !has_han_for_pinyin(&cleaned) {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push_src = |s: &str| {
        let t = s.trim();
        if t.is_empty() || !has_han_for_pinyin(t) || out.len() >= MAX_PINYIN_SOURCES {
            return;
        }
        let key = t.to_lowercase();
        if seen.insert(key) {
            out.push(t.to_string());
        }
    };

    // Keep the full cleaned main title first (e.g. "街头霸王 2：冠军版" -> "jietoubawang2guanjunban").
    push_src(&cleaned);

    // Also index separator-delimited segments (e.g. "名将 / Captain Commando" -> "名将").
    for seg in cleaned.split(|c: char| {
        matches!(
            c,
            ':' | '：' | '/' | '／' | '-' | '—' | '–' | '·' | '|' | '、'
        )
    }) {
        push_src(seg);
    }

    out
}

fn push_full_token(
    full_tokens: &mut Vec<String>,
    seen_all: &mut HashSet<String>,
    total_bytes: &mut usize,
    tok: String,
) {
    if tok.is_empty() || full_tokens.len() >= MAX_FULL_VARIANTS {
        return;
    }
    let cost = tok.len().saturating_add(1);
    if total_bytes.saturating_add(cost) > MAX_PINYIN_BYTES {
        return;
    }
    if seen_all.insert(tok.clone()) {
        *total_bytes = total_bytes.saturating_add(cost);
        full_tokens.push(tok);
    }
}

fn push_initial_token(
    initial_tokens: &mut Vec<String>,
    seen_all: &mut HashSet<String>,
    seen_initials: &mut HashSet<String>,
    total_bytes: &mut usize,
    tok: String,
) {
    if tok.len() < MIN_INITIALS_LEN || initial_tokens.len() >= MAX_INITIAL_VARIANTS {
        return;
    }
    let cost = tok.len().saturating_add(1);
    if total_bytes.saturating_add(cost) > MAX_PINYIN_BYTES {
        return;
    }
    seen_all.insert(tok.clone());
    if seen_initials.insert(tok.clone()) {
        *total_bytes = total_bytes.saturating_add(cost);
        initial_tokens.push(tok);
    }
}

/// Generates bounded full-pinyin and initial-letter tokens for all Han-containing sources.
/// Uses primary reading first, then single-character alternates (Hamming distance 1) so
/// every polyphone gets its alternate reading represented without Cartesian explosion.
fn generate_pinyin_tokens(
    sources: &[String],
    seen_all: &mut HashSet<String>,
) -> (Vec<String>, Vec<String>) {
    let mut full_tokens: Vec<String> = Vec::new();
    let mut initial_tokens: Vec<String> = Vec::new();
    let mut seen_initials: HashSet<String> = HashSet::new();
    let mut total_bytes: usize = 0;

    // Pass 1: primary reading for every source (ensures every segment has its default reading).
    let mut slot_lists: Vec<Vec<PinyinSlot>> = Vec::with_capacity(sources.len());
    for src in sources {
        let slots = build_slots(src);
        if slots.is_empty() {
            continue;
        }
        push_full_token(
            &mut full_tokens,
            seen_all,
            &mut total_bytes,
            render_slots(&slots, None, false),
        );
        push_initial_token(
            &mut initial_tokens,
            seen_all,
            &mut seen_initials,
            &mut total_bytes,
            render_slots(&slots, None, true),
        );
        slot_lists.push(slots);
    }

    // Pass 2: single-character alternates for polyphones (reading index 1, then 2).
    for reading_idx in 1..MAX_READINGS_PER_CHAR {
        if full_tokens.len() >= MAX_FULL_VARIANTS && initial_tokens.len() >= MAX_INITIAL_VARIANTS {
            break;
        }
        for slots in &slot_lists {
            for (slot_idx, slot) in slots.iter().enumerate() {
                let PinyinSlot::Han(readings) = slot else {
                    continue;
                };
                if reading_idx >= readings.len() {
                    continue;
                }
                if full_tokens.len() < MAX_FULL_VARIANTS {
                    push_full_token(
                        &mut full_tokens,
                        seen_all,
                        &mut total_bytes,
                        render_slots(slots, Some((slot_idx, reading_idx)), false),
                    );
                }
                if initial_tokens.len() < MAX_INITIAL_VARIANTS {
                    push_initial_token(
                        &mut initial_tokens,
                        seen_all,
                        &mut seen_initials,
                        &mut total_bytes,
                        render_slots(slots, Some((slot_idx, reading_idx)), true),
                    );
                }
                if total_bytes >= MAX_PINYIN_BYTES {
                    return (full_tokens, initial_tokens);
                }
            }
        }
    }

    (full_tokens, initial_tokens)
}

/// Builds the full structured search corpus for a ROM:
/// - `base_text`: normalized lowercase `title`, `set_name`, `core_name`, catalog Chinese/English
///   titles and aliases (NO generated pinyin/initials).
/// - `initials`: space-separated lowercase pinyin initials (each >= 2 chars).
/// - `search_text`: `base_text` plus full pinyin (concatenated) and initials.
pub fn build_search_corpus(title: &str, set_name: &str, core_name: Option<&str>) -> SearchCorpus {
    let mut seen: HashSet<String> = HashSet::new();
    let mut base_parts: Vec<String> = Vec::new();
    let mut pinyin_sources: Vec<String> = Vec::new();
    let mut seen_sources: HashSet<String> = HashSet::new();

    let mut push_unique = |raw: &str| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        let lower = trimmed.to_lowercase();
        if seen.insert(lower.clone()) {
            base_parts.push(lower);
        }
    };

    let mut push_pinyin_src = |raw: &str| {
        for src in extract_pinyin_sources(raw) {
            if pinyin_sources.len() >= MAX_PINYIN_SOURCES {
                break;
            }
            let key = src.to_lowercase();
            if seen_sources.insert(key) {
                pinyin_sources.push(src);
            }
        }
    };

    push_unique(title);
    push_unique(set_name);
    if let Some(core) = core_name {
        push_unique(core);
    }
    push_pinyin_src(title);

    if let Some(entry) = lookup_catalog_entry(core_name, set_name) {
        push_unique(&entry.title_zh);
        push_unique(&entry.title_en);
        push_pinyin_src(&entry.title_zh);
        for alias in &entry.aliases {
            push_unique(alias);
        }
    }

    let base_text = base_parts.join(" ");
    let (full_tokens, initial_tokens) = generate_pinyin_tokens(&pinyin_sources, &mut seen);

    let mut combined = base_parts;
    combined.extend(full_tokens);
    combined.extend(initial_tokens.iter().cloned());

    SearchCorpus {
        search_text: combined.join(" "),
        base_text,
        initials: initial_tokens.join(" "),
    }
}

/// Builds a normalized, lowercased, space-separated search corpus covering:
/// `title`, `set_name`, `core_name`, catalog Chinese/English titles and aliases,
/// plus concatenated full pinyin and pinyin initials (>= 2 chars).
pub fn build_search_text(title: &str, set_name: &str, core_name: Option<&str>) -> String {
    build_search_corpus(title, set_name, core_name).search_text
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
        assert!(without_catalog.starts_with("超级马力欧兄弟 super_mario_bros "));
        assert!(without_catalog.contains("chaojimaliouxiongdi"));
        assert!(without_catalog.contains("cjmloxd"));

        let custom_core = build_search_text("Contra", "contra_nes", Some("FCEUMM"));
        assert_eq!(custom_core, "contra contra_nes fceumm");
    }

    #[test]
    fn generates_pinyin_initials_digits_and_polyphones_with_bounds() {
        let kof = build_search_corpus("拳皇97", "kof97", Some("fbneo"));
        assert!(kof.search_text.contains("quanhuang97"));
        assert!(kof.search_text.contains("qh97"));
        assert!(!kof.base_text.contains("quanhuang97"));
        assert!(kof.initials.split(' ').any(|t| t == "qh97"));

        let contra = build_search_corpus("魂斗罗", "contra", Some("fceumm"));
        assert!(contra.search_text.contains("hundouluo"));
        assert!(contra.initials.split(' ').any(|t| t == "hdl"));
        assert!(!contra.base_text.contains("hundouluo"));

        let metal_slug = build_search_corpus("合金弹头 X", "mslugx", Some("fbneo"));
        assert!(metal_slug.search_text.contains("hejindantoux"));
        assert!(metal_slug.search_text.contains("hejintantoux"));
        assert!(metal_slug.initials.split(' ').any(|t| t == "hjdtx"));
        assert!(metal_slug.initials.split(' ').any(|t| t == "hjttx"));

        let metal_max = build_search_corpus("重装机兵", "metal_max", Some("fceumm"));
        assert!(metal_max.search_text.contains("zhongzhuangjibing"));
        assert!(metal_max.search_text.contains("chongzhuangjibing"));
        assert!(metal_max.initials.split(' ').any(|t| t == "zzjb"));
        assert!(metal_max.initials.split(' ').any(|t| t == "czjb"));

        let ninja = build_search_corpus("忍者龙剑传", "ninja_gaiden", Some("fceumm"));
        assert!(ninja.search_text.contains("renzhelongjianchuan"));
        assert!(ninja.search_text.contains("renzhelongjianzhuan"));
        assert!(ninja.initials.split(' ').any(|t| t == "rzljc"));
        assert!(ninja.initials.split(' ').any(|t| t == "rzljz"));

        let green_beret = build_search_corpus("绿色兵团", "rush_n_attack", Some("fceumm"));
        assert!(green_beret.search_text.contains("lvsebingtuan"));
        assert!(green_beret.initials.split(' ').any(|t| t == "lsbt"));

        // Single Han char emits full pinyin only (no 1-letter initial)
        let single = build_search_corpus("龙", "dragon", Some("fceumm"));
        assert!(single.search_text.contains("long"));
        assert!(single.initials.is_empty());

        // Catalog parenthetical region/bootleg tags must NOT pollute pinyin
        let sf2 = build_search_corpus("Street Fighter II", "sf2ceja", Some("fbalpha2012_cps1"));
        assert!(sf2.search_text.contains("jietoubawang2guanjunban"));
        assert!(sf2.search_text.contains("jietoubawang2"));
        assert!(sf2.search_text.contains("guanjunban"));
        assert!(sf2.initials.split(' ').any(|t| t == "jtbw2gjb"));
        assert!(sf2.initials.split(' ').any(|t| t == "jtbw2"));
        assert!(sf2.initials.split(' ').any(|t| t == "gjb"));
        assert!(!sf2.search_text.contains("ribenban"));
        assert!(!sf2.initials.split(' ').any(|t| t == "rbb"));

        // Long string full of polyphones stays strictly bounded
        let many_poly = "重弹传乐长行都重弹传乐长行都重弹传乐长行都";
        let bounded = build_search_corpus(many_poly, "poly_test", None);
        let extra_len = bounded
            .search_text
            .len()
            .saturating_sub(bounded.base_text.len());
        assert!(
            extra_len <= MAX_PINYIN_BYTES + 4,
            "pinyin overflowed bound: extra_len={extra_len}"
        );
    }

    #[test]
    fn catalog_and_fc_titles_cover_all_entries_without_unbounded_growth() {
        let mut max_extra = 0usize;
        let mut total_extra = 0usize;
        for entry in catalog().values() {
            let core = entry.key.split(':').next();
            let set = entry.key.split(':').nth(1).unwrap_or("");
            let c = build_search_corpus(&entry.title_en, set, core);
            let extra = c.search_text.len().saturating_sub(c.base_text.len());
            max_extra = max_extra.max(extra);
            total_extra += extra;
            assert!(
                extra <= MAX_PINYIN_BYTES + 4,
                "entry {} overflowed pinyin bound: {extra}",
                entry.key
            );
            assert!(
                c.initials
                    .split_whitespace()
                    .all(|tok| tok.len() >= MIN_INITIALS_LEN),
                "entry {} emitted 1-char initial: {:?}",
                entry.key,
                c.initials
            );
        }
        assert!(total_extra > 0);
        assert!(max_extra <= MAX_PINYIN_BYTES + 4);
    }
}
