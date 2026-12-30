mod render;
mod text;

#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::response::Response;
use axum::routing::get;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use moka::future::Cache;
use pa_core::canonical::sha256_hex;
use pa_core::fingerprint::compute_compatibility_status;
use pa_core::policy::{PublicationInputs, is_manual_build_details, publication_mode};
use serde_json::Value;
use sqlx::types::Json as SqlxJson;
use tokio::sync::Semaphore;

use crate::error::{AppError, AppResult};
use crate::state::{AppState, AppStateInner, map_sqlx_error};

use self::render::{
    RoomPosterSpec, decode_thumbnail_rgba_bounded, encode_png_bytes, render_rom_poster,
    render_rom_square_poster, render_room_poster, render_room_square_poster, render_site_poster,
    render_site_square_poster,
};
use self::text::system_fonts;

const STATUS_NORMAL: i16 = 1;
const MAX_OG_THUMBNAIL_BYTES: usize = 5 * 1024 * 1024;
const MAX_CONCURRENT_OG_RENDERS: usize = 4;
const MAX_CONCURRENT_UNTRUSTED_OG_RENDERS: usize = 1;
const MAX_UNTRUSTED_ORIGINS_PER_WINDOW: usize = 16;
const UNTRUSTED_ORIGIN_WINDOW: Duration = Duration::from_secs(60);

// Byte-weighted memory caps across caches (no unbounded per-entry growth)
const STATIC_OG_CACHE_MAX_BYTES: u64 = 32 * 1024 * 1024; // 32 MiB
const ROOM_OG_CACHE_MAX_BYTES: u64 = 32 * 1024 * 1024; // 32 MiB
const UNTRUSTED_ROOM_OG_CACHE_MAX_BYTES: u64 = 4 * 1024 * 1024; // 4 MiB
const SITEMAP_CACHE_MAX_BYTES: u64 = 16 * 1024 * 1024; // 16 MiB

/// Standard sitemaps.org protocol limit per `<urlset>` file.
pub const SITEMAP_SHARD_SIZE: usize = 50_000;

#[derive(Clone)]
enum CachedSitemapData {
    PreRendered(Bytes),
    Index {
        shard_count: usize,
    },
    Urlset {
        include_static: bool,
        entries: Arc<Vec<SitemapRomRow>>,
    },
}

impl CachedSitemapData {
    fn estimated_bytes(&self) -> usize {
        match self {
            Self::PreRendered(b) => b.len(),
            Self::Index { .. } => 256,
            Self::Urlset { entries, .. } => {
                256 + entries.len() * std::mem::size_of::<SitemapRomRow>()
            }
        }
    }

    fn render_for_origin(&self, origin: &str) -> Bytes {
        match self {
            Self::PreRendered(b) => b.clone(),
            Self::Index { shard_count } => Bytes::from(format_sitemap_index(origin, *shard_count)),
            Self::Urlset {
                include_static,
                entries,
            } => Bytes::from(format_sitemap_urlset(origin, *include_static, entries)),
        }
    }
}

struct UntrustedOriginBudget {
    window_start: std::time::Instant,
    seen: std::collections::HashSet<String>,
}

impl UntrustedOriginBudget {
    fn new() -> Self {
        Self {
            window_start: std::time::Instant::now(),
            seen: std::collections::HashSet::new(),
        }
    }

    fn allow(&mut self, origin: &str) -> bool {
        if self.window_start.elapsed() >= UNTRUSTED_ORIGIN_WINDOW {
            self.window_start = std::time::Instant::now();
            self.seen.clear();
        }
        if self.seen.contains(origin) {
            return true;
        }
        if self.seen.len() >= MAX_UNTRUSTED_ORIGINS_PER_WINDOW {
            return false;
        }
        self.seen.insert(origin.to_string());
        true
    }
}

struct OgCaches {
    static_og: Cache<String, Bytes>,
    room_og: Cache<String, Bytes>,
    untrusted_room_og: Cache<String, Bytes>,
    sitemap: Cache<String, CachedSitemapData>,
    render_sem: Arc<Semaphore>,
    untrusted_render_sem: Arc<Semaphore>,
    untrusted_origin_budget: Mutex<UntrustedOriginBudget>,
}

impl OgCaches {
    fn new() -> Self {
        let byte_weigher = |_k: &String, v: &Bytes| v.len().min(u32::MAX as usize).max(1) as u32;
        let sitemap_weigher = |_k: &String, v: &CachedSitemapData| {
            v.estimated_bytes().min(u32::MAX as usize).max(1) as u32
        };
        Self {
            static_og: Cache::builder()
                .weigher(byte_weigher)
                .max_capacity(STATIC_OG_CACHE_MAX_BYTES)
                .time_to_live(Duration::from_secs(300))
                .build(),
            room_og: Cache::builder()
                .weigher(byte_weigher)
                .max_capacity(ROOM_OG_CACHE_MAX_BYTES)
                .time_to_live(Duration::from_secs(60))
                .build(),
            untrusted_room_og: Cache::builder()
                .weigher(byte_weigher)
                .max_capacity(UNTRUSTED_ROOM_OG_CACHE_MAX_BYTES)
                .time_to_live(Duration::from_secs(60))
                .build(),
            sitemap: Cache::builder()
                .weigher(sitemap_weigher)
                .max_capacity(SITEMAP_CACHE_MAX_BYTES)
                .time_to_live(Duration::from_secs(300))
                .build(),
            render_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_OG_RENDERS)),
            untrusted_render_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_UNTRUSTED_OG_RENDERS)),
            untrusted_origin_budget: Mutex::new(UntrustedOriginBudget::new()),
        }
    }

    fn allow_untrusted_origin(&self, normalized_origin: &str) -> bool {
        let mut guard = self
            .untrusted_origin_budget
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.allow(normalized_origin)
    }
}

fn normalize_origin_for_cache(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if let Ok(parsed) = url::Url::parse(trimmed)
        && let Some(host) = parsed.host_str()
    {
        let scheme = parsed.scheme().to_ascii_lowercase();
        let host_lower = host.to_ascii_lowercase();
        return match parsed.port() {
            Some(port) => format!("{scheme}://{host_lower}:{port}"),
            None => format!("{scheme}://{host_lower}"),
        };
    }
    trimmed.to_ascii_lowercase()
}

fn is_loopback_origin(normalized_origin: &str) -> bool {
    let Ok(parsed) = url::Url::parse(normalized_origin) else {
        return false;
    };
    matches!(
        parsed.host_str().map(|h| h.to_ascii_lowercase()).as_deref(),
        Some("127.0.0.1") | Some("localhost") | Some("[::1]") | Some("::1")
    )
}

fn is_trusted_room_og_origin(state: &AppState, normalized_origin: &str) -> bool {
    let cfg = state.config();
    if cfg.public_origin.is_some() {
        return true;
    }
    if cfg
        .allowed_origins
        .iter()
        .any(|o| normalize_origin_for_cache(o) == normalized_origin)
    {
        return true;
    }
    is_loopback_origin(normalized_origin)
}

/// Per-`AppState` cache registry keyed by `Weak<AppStateInner>` so isolated
/// instances (e.g., parallel tests) never collide and never store `database_url`
/// credentials inside cache keys. Dead entries are pruned automatically.
type OgCacheRegistry = Vec<(Weak<AppStateInner>, Arc<OgCaches>)>;

static OG_CACHE_REGISTRY: OnceLock<Mutex<OgCacheRegistry>> = OnceLock::new();

fn caches_for(state: &AppState) -> Arc<OgCaches> {
    let registry = OG_CACHE_REGISTRY.get_or_init(|| Mutex::new(Vec::new()));
    let mut guard = registry
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.retain(|(weak, _)| weak.strong_count() > 0);
    for (weak, caches) in guard.iter() {
        if std::ptr::eq(weak.as_ptr(), Arc::as_ptr(&state.inner)) {
            return Arc::clone(caches);
        }
    }
    let caches = Arc::new(OgCaches::new());
    guard.push((Arc::downgrade(&state.inner), Arc::clone(&caches)));
    caches
}

// ============================================================================
// Router
// ============================================================================

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/og/site.png", get(og_site_png_handler))
        .route("/api/og/site-square.png", get(og_site_square_png_handler))
        .route("/api/og/rom/{file}", get(og_rom_png_handler))
        .route("/api/og/room/{file}", get(og_room_png_handler))
        .route("/robots.txt", get(robots_txt_handler))
        .route("/sitemap.xml", get(sitemap_xml_handler))
        .route("/sitemaps/{file}", get(sitemap_shard_xml_handler))
}

// ============================================================================
// Origin Resolution & HTML / XML Escaping
// ============================================================================

pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn parse_canonical_positive_id(raw: &str) -> Option<i64> {
    if raw.is_empty() || raw.starts_with('0') || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<i64>().ok().filter(|&id| id > 0)
}

fn sanitize_room_code(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.len() > 16 || !raw.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    Some(raw.to_ascii_uppercase())
}

// ============================================================================
// Database Lookups & Privacy Guards
// ============================================================================

#[derive(Debug, Clone, sqlx::FromRow)]
struct PublicRomCandidateRow {
    id: i64,
    title: String,
    platform: String,
    set_name_normalized: String,
    static_status: String,
    static_failure_details_json: Option<SqlxJson<Value>>,
    accepted_result: Option<String>,
    has_batch_ref: bool,
    archive_layout: String,
    runtime_parent_build_id: Option<i64>,
    parent_archive_valid: bool,
    thumbnail_file_path: Option<String>,
    thumbnail_sha256: Option<String>,
}

#[derive(Debug, Clone)]
struct PublicOgRom {
    id: i64,
    title: String,
    platform: String,
    set_name_normalized: String,
    thumbnail_file_path: Option<String>,
    thumbnail_sha256: Option<String>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct SitemapRomRow {
    id: i64,
    updated_at: DateTime<Utc>,
}

#[allow(clippy::too_many_arguments)]
fn build_is_publicly_visible(
    rom_is_public: bool,
    static_status: &str,
    static_failure_details_json: Option<&Value>,
    accepted_result: Option<&str>,
    has_batch_ref: bool,
    archive_layout: &str,
    runtime_parent_build_id: Option<i64>,
    parent_archive_valid: bool,
    experimental_enabled: bool,
) -> bool {
    if !rom_is_public {
        return false;
    }
    if archive_layout == "split" && runtime_parent_build_id.is_some() && !parent_archive_valid {
        return false;
    }

    let Ok(compat_status) = compute_compatibility_status(static_status, accepted_result) else {
        return false;
    };

    let is_manual = is_manual_build_details(static_failure_details_json);

    publication_mode(PublicationInputs {
        rom_is_public,
        static_status,
        compat_status,
        has_batch_reference: has_batch_ref,
        is_manual_build: is_manual,
        experimental_enabled,
    })
    .is_some()
}

fn row_into_public_og_rom(
    row: PublicRomCandidateRow,
    experimental_enabled: bool,
) -> Option<PublicOgRom> {
    if !build_is_publicly_visible(
        true,
        &row.static_status,
        row.static_failure_details_json.as_ref().map(|j| &j.0),
        row.accepted_result.as_deref(),
        row.has_batch_ref,
        &row.archive_layout,
        row.runtime_parent_build_id,
        row.parent_archive_valid,
        experimental_enabled,
    ) {
        return None;
    }
    Some(PublicOgRom {
        id: row.id,
        title: row.title,
        platform: row.platform,
        set_name_normalized: row.set_name_normalized,
        thumbnail_file_path: row.thumbnail_file_path,
        thumbnail_sha256: row.thumbnail_sha256.map(|s| s.trim().to_string()),
    })
}

async fn load_public_rom_for_og(state: &AppState, rom_id: i64) -> AppResult<Option<PublicOgRom>> {
    if rom_id <= 0 {
        return Ok(None);
    }

    let row: Option<PublicRomCandidateRow> = sqlx::query_as(
        r#"
        SELECT
            r.id,
            r.title,
            r.platform,
            r.set_name_normalized,
            rb.static_status,
            rb.static_failure_details_json,
            bvr.result AS accepted_result,
            EXISTS(
                SELECT 1 FROM batch_build_refs bbr WHERE bbr.rom_build_id = rb.id
            ) AS has_batch_ref,
            rb.archive_layout,
            rb.runtime_parent_build_id,
            (paa.id IS NOT NULL) AS parent_archive_valid,
            ta.file_path AS thumbnail_file_path,
            ta.sha256 AS thumbnail_sha256
        FROM roms r
        INNER JOIN rom_builds rb
            ON rb.id = r.active_build_id AND rb.rom_id = r.id
        INNER JOIN core_artifacts ca
            ON ca.id = rb.core_artifact_id
        INNER JOIN assets aa
            ON aa.id = rb.archive_asset_id
           AND rb.archive_sha256 = aa.sha256
           AND aa.file_size >= 0
        LEFT JOIN build_validation_runs bvr
            ON bvr.rom_build_id = rb.id AND bvr.acceptance = 'accepted'
        LEFT JOIN rom_builds prb
            ON prb.id = rb.runtime_parent_build_id
        LEFT JOIN assets paa
            ON paa.id = prb.archive_asset_id
           AND prb.archive_sha256 = paa.sha256
           AND paa.file_size >= 0
        LEFT JOIN rom_asset_refs rar
            ON rar.id = r.active_thumbnail_ref_id AND rar.rom_id = r.id
        LEFT JOIN assets ta
            ON ta.id = rar.asset_id AND ta.kind = 'thumbnail'
        WHERE r.id = $1
          AND r.status = $2
          AND r.is_public = TRUE
        LIMIT 1
        "#,
    )
    .bind(rom_id)
    .bind(STATUS_NORMAL)
    .fetch_optional(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let experimental = state.config().experimental_unverified_enabled;
    Ok(row.and_then(|r| row_into_public_og_rom(r, experimental)))
}

/// Uses trigger-maintained `roms.public_mode` (backed by `idx_roms_sitemap`) so sitemap
/// queries stay a single-table index-only scan matching `/api/roms/public`.
async fn list_public_roms_for_sitemap_page(
    state: &AppState,
    offset: i64,
    limit: i64,
) -> AppResult<Vec<SitemapRomRow>> {
    let experimental = state.config().experimental_unverified_enabled;
    let sql = if experimental {
        "SELECT r.id, r.updated_at
         FROM roms r
         WHERE r.status = $1
           AND r.is_public = TRUE
           AND r.public_mode IN ('verified', 'manual', 'experimental')
         ORDER BY r.updated_at DESC, r.id DESC
         LIMIT $2 OFFSET $3"
    } else {
        "SELECT r.id, r.updated_at
         FROM roms r
         WHERE r.status = $1
           AND r.is_public = TRUE
           AND r.public_mode IN ('verified', 'manual')
         ORDER BY r.updated_at DESC, r.id DESC
         LIMIT $2 OFFSET $3"
    };
    sqlx::query_as(sql)
        .bind(STATUS_NORMAL)
        .bind(limit.max(0))
        .bind(offset.max(0))
        .fetch_all(state.pool())
        .await
        .map_err(map_sqlx_error)
}

async fn count_public_roms_for_sitemap(state: &AppState) -> AppResult<i64> {
    let experimental = state.config().experimental_unverified_enabled;
    let sql = if experimental {
        "SELECT COUNT(*)::BIGINT
         FROM roms r
         WHERE r.status = $1
           AND r.is_public = TRUE
           AND r.public_mode IN ('verified', 'manual', 'experimental')"
    } else {
        "SELECT COUNT(*)::BIGINT
         FROM roms r
         WHERE r.status = $1
           AND r.is_public = TRUE
           AND r.public_mode IN ('verified', 'manual')"
    };
    let count: i64 = sqlx::query_scalar(sql)
        .bind(STATUS_NORMAL)
        .fetch_one(state.pool())
        .await
        .map_err(map_sqlx_error)?;
    Ok(count.max(0))
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct LiveRoomOgRow {
    code: String,
    allow_play: bool,
    room_is_public: bool,
    has_password: bool,
    host_username: String,
    rom_id: i64,
    rom_is_public: bool,
    rom_title: String,
    rom_platform: String,
    rom_set_name: String,
    static_status: Option<String>,
    static_failure_details_json: Option<SqlxJson<Value>>,
    accepted_result: Option<String>,
    has_batch_ref: bool,
    archive_layout: Option<String>,
    runtime_parent_build_id: Option<i64>,
    parent_archive_valid: bool,
    thumbnail_file_path: Option<String>,
    thumbnail_sha256: Option<String>,
}

/// Sanitized room metadata for OG/HTML previews. Sensitive fields are cleared
/// at construction time whenever the room is password-protected, private, or
/// references a non-public/unverified ROM.
#[derive(Debug, Clone)]
struct LiveRoomOg {
    code: String,
    rom_id: i64,
    allow_play: bool,
    has_password: bool,
    is_protected: bool,
    host_username: String,
    rom_title: String,
    rom_platform: String,
    rom_set_name: String,
    thumbnail_file_path: Option<String>,
    thumbnail_sha256: Option<String>,
}

async fn load_live_room_for_og(state: &AppState, raw_code: &str) -> AppResult<Option<LiveRoomOg>> {
    let Some(code) = sanitize_room_code(raw_code) else {
        return Ok(None);
    };

    let row: Option<LiveRoomOgRow> = sqlx::query_as(
        r#"
        SELECT
            rm.code,
            rm.allow_play,
            rm.is_public AS room_is_public,
            (rm.password_hash IS NOT NULL) AS has_password,
            u.username AS host_username,
            r.id AS rom_id,
            r.is_public AS rom_is_public,
            r.title AS rom_title,
            r.platform AS rom_platform,
            r.set_name_normalized AS rom_set_name,
            rb.static_status,
            rb.static_failure_details_json,
            bvr.result AS accepted_result,
            COALESCE(EXISTS(
                SELECT 1 FROM batch_build_refs bbr WHERE bbr.rom_build_id = rb.id
            ), FALSE) AS has_batch_ref,
            rb.archive_layout,
            rb.runtime_parent_build_id,
            (paa.id IS NOT NULL) AS parent_archive_valid,
            ta.file_path AS thumbnail_file_path,
            ta.sha256 AS thumbnail_sha256
        FROM rooms rm
        INNER JOIN users u
            ON u.id = rm.host_user_id AND u.status = $2
        INNER JOIN roms r
            ON r.id = rm.rom_id AND r.status = $2
        LEFT JOIN rom_builds rb
            ON rb.id = r.active_build_id AND rb.rom_id = r.id
        LEFT JOIN build_validation_runs bvr
            ON bvr.rom_build_id = rb.id AND bvr.acceptance = 'accepted'
        LEFT JOIN rom_builds prb
            ON prb.id = rb.runtime_parent_build_id
        LEFT JOIN assets paa
            ON paa.id = prb.archive_asset_id
           AND prb.archive_sha256 = paa.sha256
           AND paa.file_size >= 0
        LEFT JOIN rom_asset_refs rar
            ON rar.id = r.active_thumbnail_ref_id AND rar.rom_id = r.id
        LEFT JOIN assets ta
            ON ta.id = rar.asset_id AND ta.kind = 'thumbnail'
        WHERE rm.code = UPPER($1)
          AND rm.status = $2
          AND rm.closed_at IS NULL
        LIMIT 1
        "#,
    )
    .bind(&code)
    .bind(STATUS_NORMAL)
    .fetch_optional(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let Some(r) = row else {
        return Ok(None);
    };

    let experimental = state.config().experimental_unverified_enabled;
    let rom_publicly_visible = match (r.static_status.as_deref(), r.archive_layout.as_deref()) {
        (Some(static_status), Some(archive_layout)) => build_is_publicly_visible(
            r.rom_is_public,
            static_status,
            r.static_failure_details_json.as_ref().map(|j| &j.0),
            r.accepted_result.as_deref(),
            r.has_batch_ref,
            archive_layout,
            r.runtime_parent_build_id,
            r.parent_archive_valid,
            experimental,
        ),
        _ => false,
    };

    let is_protected = r.has_password || !r.room_is_public || !rom_publicly_visible;
    if is_protected {
        return Ok(Some(LiveRoomOg {
            code: r.code,
            rom_id: r.rom_id,
            allow_play: false,
            has_password: r.has_password,
            is_protected: true,
            host_username: String::new(),
            rom_title: String::new(),
            rom_platform: String::new(),
            rom_set_name: String::new(),
            thumbnail_file_path: None,
            thumbnail_sha256: None,
        }));
    }

    Ok(Some(LiveRoomOg {
        code: r.code,
        rom_id: r.rom_id,
        allow_play: r.allow_play,
        has_password: false,
        is_protected: false,
        host_username: r.host_username,
        rom_title: r.rom_title,
        rom_platform: r.rom_platform,
        rom_set_name: r.rom_set_name,
        thumbnail_file_path: r.thumbnail_file_path,
        thumbnail_sha256: r.thumbnail_sha256.map(|s| s.trim().to_string()),
    }))
}

async fn count_open_public_rooms(state: &AppState) -> AppResult<i64> {
    let count: i64 = sqlx::query_scalar(
        r#"
        SELECT COUNT(*)::BIGINT
        FROM rooms rm
        INNER JOIN users u ON u.id = rm.host_user_id AND u.status = 1
        INNER JOIN roms r ON r.id = rm.rom_id AND r.status = 1 AND r.is_public = TRUE
        WHERE rm.status = 1
          AND rm.closed_at IS NULL
          AND rm.is_public = TRUE
        "#,
    )
    .fetch_one(state.pool())
    .await
    .map_err(map_sqlx_error)?;
    Ok(count.max(0))
}

async fn site_title_and_subtitle(state: &AppState) -> (String, String) {
    let settings = match state.get_all_settings().await {
        Ok(map) => map,
        Err(err) => {
            tracing::warn!(error = %err, "failed to load settings for OG/SEO metadata, using defaults");
            Default::default()
        }
    };
    let title = settings
        .get("siteTitle")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("像素游戏厅")
        .to_string();
    let subtitle = settings
        .get("siteSubtitle")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("Pixel Arcade 在线怀旧游戏厅")
        .to_string();
    (title, subtitle)
}

// ============================================================================
// Dynamic SPA HTML OpenGraph / Twitter / QQ / WeChat Meta Injector
// ============================================================================

struct SpaPageMeta {
    status: StatusCode,
    cache_control: &'static str,
    noindex: bool,
    site_name: String,
    title: String,
    description: String,
    og_image: String,
    og_square_image: String,
    og_image_alt: String,
    canonical: Option<String>,
}

fn build_room_spa_meta(
    state: &AppState,
    origin: &str,
    site_title: &str,
    room_opt: Option<LiveRoomOg>,
) -> SpaPageMeta {
    let Some(room) = room_opt else {
        return SpaPageMeta {
            status: StatusCode::NOT_FOUND,
            cache_control: "private, no-store",
            noindex: true,
            site_name: site_title.to_string(),
            title: format!("房间已结束 · {site_title}"),
            description: format!(
                "该联机房间已结束，前往{site_title}大厅看看其他正在在线双打一起玩的公开房间吧！"
            ),
            og_image: format!("{origin}/api/og/site.png"),
            og_square_image: format!("{origin}/api/og/site-square.png"),
            og_image_alt: format!("{site_title} 分享封面"),
            canonical: None,
        };
    };

    if room.is_protected {
        let title = format!("好友邀你一起玩 · 房间 {} | {site_title}", room.code);
        let description = format!(
            "好友邀你进入{site_title}一起玩（房间码 {}），点开链接或输入密码即可加入！",
            room.code
        );
        return SpaPageMeta {
            status: StatusCode::OK,
            cache_control: "private, no-store",
            noindex: true,
            site_name: site_title.to_string(),
            title,
            description,
            og_image: format!("{origin}/api/og/room/{}.png", room.code),
            og_square_image: format!("{origin}/api/og/room/{}-square.png", room.code),
            og_image_alt: format!("好友邀你一起玩 · 房间 {}", room.code),
            canonical: Some(format!("{origin}/join/{}", room.code)),
        };
    }

    let host_online = state.room_hub().is_host_online(&room.code);
    let online_count = state.room_hub().get_online_peer_count(&room.code);
    let seat_hint = if !host_online {
        "房主暂离 · 等候重连"
    } else if !room.allow_play {
        "围观联机"
    } else if online_count < 2 {
        "缺 2P · 来一起玩"
    } else {
        "多人同房游玩中"
    };
    let title = format!(
        "一起来玩《{}》 · 房间 {} | {site_title}",
        room.rom_title, room.code
    );
    let description = format!(
        "房主 @{} 正在《{}》等你一起玩（{} · 房间码 {}），免装客户端点开直接进房！",
        room.host_username, room.rom_title, seat_hint, room.code
    );
    let og_image = format!("{origin}/api/og/room/{}.png", room.code);
    let og_square_image = format!("{origin}/api/og/room/{}-square.png", room.code);
    let og_image_alt = format!("《{}》联机房间 {} 邀请卡片", room.rom_title, room.code);
    SpaPageMeta {
        status: StatusCode::OK,
        cache_control: "no-cache, must-revalidate",
        noindex: false,
        site_name: site_title.to_string(),
        title,
        description,
        og_image,
        og_square_image,
        og_image_alt,
        canonical: Some(format!("{origin}/join/{}", room.code)),
    }
}

fn default_site_spa_meta(
    origin: &str,
    site_title: &str,
    site_subtitle: &str,
    status: StatusCode,
    cache_control: &'static str,
    noindex: bool,
    canonical: Option<String>,
) -> SpaPageMeta {
    SpaPageMeta {
        status,
        cache_control,
        noindex,
        site_name: site_title.to_string(),
        title: format!("{site_title} · {site_subtitle}"),
        description: format!(
            "{site_title} — 支持街机、FC、SFC、GBA、MD、PS1 等 14 大平台，免装客户端浏览器即点即玩，一键开房和朋友双打一起玩。"
        ),
        og_image: format!("{origin}/api/og/site.png"),
        og_square_image: format!("{origin}/api/og/site-square.png"),
        og_image_alt: format!("{site_title} · {site_subtitle}"),
        canonical,
    }
}

fn extract_room_query_param(query: Option<&str>) -> Option<String> {
    let raw_query = query?;
    for (k, v) in url::form_urlencoded::parse(raw_query.as_bytes()) {
        if k == "room" {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Build the full SPA HTML response with accurate HTTP status code (200 or 404),
/// appropriate `Cache-Control`, and escaped OpenGraph / Twitter / QQ / WeChat meta tags.
pub async fn render_spa_index_response(
    state: &AppState,
    headers: &HeaderMap,
    uri: &Uri,
    template_html: &str,
) -> Response {
    let origin = state.public_origin(headers);
    let (site_title, site_subtitle) = site_title_and_subtitle(state).await;

    let raw_path = uri.path();
    let trimmed_path = if raw_path.len() > 1 {
        raw_path.trim_end_matches('/')
    } else {
        raw_path
    };

    let meta = if trimmed_path == "/" {
        default_site_spa_meta(
            &origin,
            &site_title,
            &site_subtitle,
            StatusCode::OK,
            "no-cache, must-revalidate",
            false,
            Some(format!("{origin}/")),
        )
    } else if trimmed_path == "/rooms" {
        let open_count = match count_open_public_rooms(state).await {
            Ok(c) => c,
            Err(err) => {
                tracing::warn!(error = %err, "failed to count open public rooms for /rooms meta");
                0
            }
        };
        SpaPageMeta {
            status: StatusCode::OK,
            cache_control: "no-cache, must-revalidate",
            noindex: false,
            site_name: site_title.clone(),
            title: format!("联机对战大厅 · {site_title}"),
            description: format!(
                "当前 {open_count} 个公开房间在线，输入房间码或点链接即可和朋友双打一起玩《合金弹头》《恐龙快打》《魂斗罗》等经典游戏。"
            ),
            og_image: format!("{origin}/api/og/site.png"),
            og_square_image: format!("{origin}/api/og/site-square.png"),
            og_image_alt: format!("联机对战大厅 · {site_title}"),
            canonical: Some(format!("{origin}/rooms")),
        }
    } else if matches!(trimmed_path, "/auth" | "/my" | "/admin") {
        default_site_spa_meta(
            &origin,
            &site_title,
            &site_subtitle,
            StatusCode::OK,
            "private, no-store",
            true,
            None,
        )
    } else if let Some(code_seg) = trimmed_path.strip_prefix("/join/") {
        if !code_seg.is_empty() && !code_seg.contains('/') {
            let room_opt = match load_live_room_for_og(state, code_seg).await {
                Ok(r) => r,
                Err(err) => {
                    tracing::warn!(error = %err, code = %code_seg, "failed to load room for /join meta");
                    None
                }
            };
            build_room_spa_meta(state, &origin, &site_title, room_opt)
        } else {
            default_site_spa_meta(
                &origin,
                &site_title,
                &site_subtitle,
                StatusCode::NOT_FOUND,
                "private, no-store",
                true,
                None,
            )
        }
    } else if let Some(id_seg) = trimmed_path.strip_prefix("/play/") {
        if !id_seg.contains('/')
            && let Some(rom_id) = parse_canonical_positive_id(id_seg)
        {
            if let Some(room_code) = extract_room_query_param(uri.query()) {
                let room_opt = match load_live_room_for_og(state, &room_code).await {
                    Ok(r) => r.filter(|room| room.rom_id == rom_id),
                    Err(err) => {
                        tracing::warn!(error = %err, code = %room_code, "failed to load room for /play?room meta");
                        None
                    }
                };
                build_room_spa_meta(state, &origin, &site_title, room_opt)
            } else {
                let rom_opt = match load_public_rom_for_og(state, rom_id).await {
                    Ok(r) => r,
                    Err(err) => {
                        tracing::warn!(error = %err, rom_id, "failed to load ROM for /play meta");
                        None
                    }
                };
                if let Some(rom) = rom_opt {
                    let plat_upper = rom.platform.to_ascii_uppercase();
                    SpaPageMeta {
                        status: StatusCode::OK,
                        cache_control: "no-cache, must-revalidate",
                        noindex: false,
                        site_name: site_title.clone(),
                        title: format!("{} ({plat_upper}) · 在线游玩 | {site_title}", rom.title),
                        description: format!(
                            "在{site_title}打开浏览器即点即玩《{}》，支持云存档、手柄与好友双人联机一起玩。",
                            rom.title
                        ),
                        og_image: format!("{origin}/api/og/rom/{}.png", rom.id),
                        og_square_image: format!("{origin}/api/og/rom/{}-square.png", rom.id),
                        og_image_alt: format!("《{}》({plat_upper}) 游戏封面", rom.title),
                        canonical: Some(format!("{origin}/play/{}", rom.id)),
                    }
                } else {
                    default_site_spa_meta(
                        &origin,
                        &site_title,
                        &site_subtitle,
                        StatusCode::NOT_FOUND,
                        "private, no-store",
                        true,
                        None,
                    )
                }
            }
        } else {
            default_site_spa_meta(
                &origin,
                &site_title,
                &site_subtitle,
                StatusCode::NOT_FOUND,
                "private, no-store",
                true,
                None,
            )
        }
    } else {
        default_site_spa_meta(
            &origin,
            &site_title,
            &site_subtitle,
            StatusCode::NOT_FOUND,
            "private, no-store",
            true,
            None,
        )
    };

    let html = inject_meta_into_html(template_html, &meta);
    let mut resp = Response::new(Body::from(html));
    *resp.status_mut() = meta.status;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(meta.cache_control),
    );
    resp
}

fn find_ascii_case_insensitive(haystack: &str, needle_lower: &str) -> Option<usize> {
    let n_bytes = needle_lower.as_bytes();
    if n_bytes.is_empty() || haystack.len() < n_bytes.len() {
        return None;
    }
    haystack
        .as_bytes()
        .windows(n_bytes.len())
        .position(|w| w.eq_ignore_ascii_case(n_bytes))
}

fn inject_meta_into_html(template_html: &str, meta: &SpaPageMeta) -> String {
    let esc_site_name = escape_html(&meta.site_name);
    let esc_title = escape_html(&meta.title);
    let esc_desc = escape_html(&meta.description);
    let esc_image = escape_html(&meta.og_image);
    let esc_square_image = escape_html(&meta.og_square_image);
    let esc_image_alt = escape_html(&meta.og_image_alt);

    let title_tag = format!("<title>{esc_title}</title>");
    let (with_title, replaced_title) = if let Some(t_start) =
        find_ascii_case_insensitive(template_html, "<title>")
    {
        let after_open = t_start + "<title>".len();
        if let Some(rel_end) = find_ascii_case_insensitive(&template_html[after_open..], "</title>")
        {
            let t_end = after_open + rel_end + "</title>".len();
            let mut buf = String::with_capacity(template_html.len() + title_tag.len());
            buf.push_str(&template_html[..t_start]);
            buf.push_str(&title_tag);
            buf.push_str(&template_html[t_end..]);
            (buf, true)
        } else {
            (template_html.to_string(), false)
        }
    } else {
        (template_html.to_string(), false)
    };

    let mut injected = String::with_capacity(1400);
    if !replaced_title {
        injected.push_str("  ");
        injected.push_str(&title_tag);
        injected.push('\n');
    }
    injected.push_str(&format!(
        "  <meta name=\"description\" content=\"{esc_desc}\">\n"
    ));
    if meta.noindex {
        injected.push_str("  <meta name=\"robots\" content=\"noindex\">\n");
    }
    if let Some(canonical) = &meta.canonical {
        let esc_canonical = escape_html(canonical);
        injected.push_str(&format!(
            "  <link rel=\"canonical\" href=\"{esc_canonical}\">\n"
        ));
        injected.push_str(&format!(
            "  <meta property=\"og:url\" content=\"{esc_canonical}\">\n"
        ));
    }
    injected.push_str(&format!(
        "  <meta itemprop=\"name\" content=\"{esc_title}\">\n\
         \x20 <meta itemprop=\"description\" content=\"{esc_desc}\">\n\
         \x20 <meta itemprop=\"image\" content=\"{esc_square_image}\">\n\
         \x20 <link rel=\"image_src\" href=\"{esc_square_image}\">\n\
         \x20 <meta property=\"og:type\" content=\"website\">\n\
         \x20 <meta property=\"og:locale\" content=\"zh_CN\">\n\
         \x20 <meta property=\"og:site_name\" content=\"{esc_site_name}\">\n\
         \x20 <meta property=\"og:title\" content=\"{esc_title}\">\n\
         \x20 <meta property=\"og:description\" content=\"{esc_desc}\">\n\
         \x20 <meta property=\"og:image\" content=\"{esc_image}\">\n\
         \x20 <meta property=\"og:image:type\" content=\"image/png\">\n\
         \x20 <meta property=\"og:image:width\" content=\"1200\">\n\
         \x20 <meta property=\"og:image:height\" content=\"630\">\n\
         \x20 <meta property=\"og:image:alt\" content=\"{esc_image_alt}\">\n\
         \x20 <meta name=\"twitter:card\" content=\"summary_large_image\">\n\
         \x20 <meta name=\"twitter:title\" content=\"{esc_title}\">\n\
         \x20 <meta name=\"twitter:description\" content=\"{esc_desc}\">\n\
         \x20 <meta name=\"twitter:image\" content=\"{esc_image}\">\n\
         \x20 <meta name=\"twitter:image:alt\" content=\"{esc_image_alt}\">\n"
    ));

    if let Some(head_close) = find_ascii_case_insensitive(&with_title, "</head>") {
        let mut out = String::with_capacity(with_title.len() + injected.len());
        out.push_str(&with_title[..head_close]);
        out.push_str(&injected);
        out.push_str(&with_title[head_close..]);
        out
    } else {
        format!("{injected}{with_title}")
    }
}

// ============================================================================
// HTTP Handlers: /robots.txt, /sitemap.xml, /sitemaps/{page}.xml
// ============================================================================

async fn robots_txt_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let origin = state.public_origin(&headers);
    let body = format!(
        "User-agent: *\n\
         Allow: /\n\
         Allow: /rooms\n\
         Allow: /play/\n\
         Allow: /join/\n\
         Allow: /api/og/\n\
         Disallow: /api/admin\n\
         Disallow: /api/auth\n\
         Disallow: /api/saves\n\
         Disallow: /admin\n\
         Disallow: /my\n\
         Sitemap: {origin}/sitemap.xml\n"
    );

    let mut resp = Response::new(Body::from(body));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=300"),
    );
    resp
}

fn etag_matches(if_none_match: &str, quoted_etag: &str) -> bool {
    let trimmed = if_none_match.trim();
    if trimmed == "*" {
        return true;
    }
    trimmed.split(',').any(|c| {
        let c = c.trim().trim_start_matches("W/");
        c == quoted_etag
    })
}

fn build_cached_bytes_response(
    req_headers: &HeaderMap,
    payload: Bytes,
    content_type: &'static str,
    max_age_secs: u32,
) -> Response {
    let hash = sha256_hex(&payload);
    let quoted_etag = format!("\"{}\"", &hash[..32]);
    let cache_control = format!("public, max-age={max_age_secs}");

    if let Some(inm) = req_headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        && etag_matches(inm, &quoted_etag)
    {
        let mut resp = Response::new(Body::empty());
        *resp.status_mut() = StatusCode::NOT_MODIFIED;
        if let Ok(hv) = HeaderValue::from_str(&quoted_etag) {
            resp.headers_mut().insert(header::ETAG, hv);
        }
        if let Ok(hv) = HeaderValue::from_str(&cache_control) {
            resp.headers_mut().insert(header::CACHE_CONTROL, hv);
        }
        return resp;
    }

    let len = payload.len();
    let mut resp = Response::new(Body::from(payload));
    *resp.status_mut() = StatusCode::OK;
    let headers = resp.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if let Ok(hv) = HeaderValue::from_str(&len.to_string()) {
        headers.insert(header::CONTENT_LENGTH, hv);
    }
    if let Ok(hv) = HeaderValue::from_str(&cache_control) {
        headers.insert(header::CACHE_CONTROL, hv);
    }
    if let Ok(hv) = HeaderValue::from_str(&quoted_etag) {
        headers.insert(header::ETAG, hv);
    }
    resp
}

fn format_sitemap_urlset(origin: &str, include_static: bool, roms: &[SitemapRomRow]) -> String {
    let escaped_origin = escape_xml(origin);
    let mut xml = String::with_capacity(512 + roms.len() * (escaped_origin.len() + 128));
    xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str("<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n");

    if include_static {
        use std::fmt::Write as _;
        let _ = write!(
            xml,
            "  <url>\n    <loc>{escaped_origin}/</loc>\n    <changefreq>daily</changefreq>\n    <priority>1.0</priority>\n  </url>\n\
             \x20 <url>\n    <loc>{escaped_origin}/rooms</loc>\n    <changefreq>always</changefreq>\n    <priority>0.9</priority>\n  </url>\n"
        );
    }

    use std::fmt::Write as _;
    for rom in roms {
        let lastmod = rom.updated_at.format("%Y-%m-%dT%H:%M:%SZ");
        let _ = write!(
            xml,
            "  <url>\n    <loc>{escaped_origin}/play/{}</loc>\n    <lastmod>{lastmod}</lastmod>\n    <changefreq>weekly</changefreq>\n    <priority>0.8</priority>\n  </url>\n",
            rom.id
        );
    }

    xml.push_str("</urlset>\n");
    xml
}

fn format_sitemap_index(origin: &str, shard_count: usize) -> String {
    let escaped_origin = escape_xml(origin);
    let mut xml = String::with_capacity(256 + shard_count * (escaped_origin.len() + 64));
    xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str("<sitemapindex xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n");
    use std::fmt::Write as _;
    for page in 1..=shard_count {
        let _ = write!(
            xml,
            "  <sitemap>\n    <loc>{escaped_origin}/sitemaps/{page}.xml</loc>\n  </sitemap>\n"
        );
    }
    xml.push_str("</sitemapindex>\n");
    xml
}

fn sitemap_shard_count(total_roms: usize, shard_size: usize) -> usize {
    let total_urls = total_roms.saturating_add(2);
    total_urls.div_ceil(shard_size.max(3))
}

async fn load_sitemap_root_data(
    state: &AppState,
    fixed_origin: Option<&str>,
    shard_size: usize,
) -> AppResult<CachedSitemapData> {
    let first_page_rom_cap = shard_size.saturating_sub(2);
    let probe_limit = first_page_rom_cap.saturating_add(1) as i64;
    let roms = list_public_roms_for_sitemap_page(state, 0, probe_limit).await?;

    let data = if roms.len() <= first_page_rom_cap {
        CachedSitemapData::Urlset {
            include_static: true,
            entries: Arc::new(roms),
        }
    } else {
        let total_roms = count_public_roms_for_sitemap(state).await? as usize;
        let shard_count = sitemap_shard_count(total_roms, shard_size);
        CachedSitemapData::Index { shard_count }
    };

    Ok(match fixed_origin {
        Some(origin) => CachedSitemapData::PreRendered(data.render_for_origin(origin)),
        None => data,
    })
}

async fn load_sitemap_shard_data(
    state: &AppState,
    fixed_origin: Option<&str>,
    page: usize,
    shard_size: usize,
) -> AppResult<CachedSitemapData> {
    let shard_size = shard_size.max(3);
    let total_roms = count_public_roms_for_sitemap(state).await? as usize;
    let shard_count = sitemap_shard_count(total_roms, shard_size);
    if page == 0 || page > shard_count {
        return Err(AppError::NotFoundText);
    }

    let first_page_rom_cap = shard_size - 2;
    let (include_static, offset, limit) = if page == 1 {
        (true, 0i64, first_page_rom_cap as i64)
    } else {
        let off = first_page_rom_cap + (page - 2) * shard_size;
        (false, off as i64, shard_size as i64)
    };
    let roms = list_public_roms_for_sitemap_page(state, offset, limit).await?;
    let data = CachedSitemapData::Urlset {
        include_static,
        entries: Arc::new(roms),
    };
    Ok(match fixed_origin {
        Some(origin) => CachedSitemapData::PreRendered(data.render_for_origin(origin)),
        None => data,
    })
}

async fn sitemap_xml_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let fixed_origin = state.config().public_origin.clone();
    let origin = state.public_origin(&headers);
    let caches = caches_for(&state);
    // When PUBLIC_ORIGIN is unset, cache origin-independent data and format with the
    // request origin at response time so untrusted Host headers can never poison or bloat the cache.
    let cache_key = "sitemap:root".to_string();
    let state_cl = state.clone();
    let cached = caches
        .sitemap
        .try_get_with(cache_key, async move {
            load_sitemap_root_data(&state_cl, fixed_origin.as_deref(), SITEMAP_SHARD_SIZE).await
        })
        .await
        .map_err(|e| (*e).clone())?;

    let xml_bytes = cached.render_for_origin(&origin);
    Ok(build_cached_bytes_response(
        &headers,
        xml_bytes,
        "application/xml; charset=utf-8",
        300,
    ))
}

async fn sitemap_shard_xml_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(file): Path<String>,
) -> AppResult<Response> {
    let raw_page = file.strip_suffix(".xml").ok_or(AppError::NotFoundText)?;
    let page = parse_canonical_positive_id(raw_page).ok_or(AppError::NotFoundText)? as usize;

    let fixed_origin = state.config().public_origin.clone();
    let origin = state.public_origin(&headers);
    let caches = caches_for(&state);
    let cache_key = format!("sitemap:shard:{page}");
    let state_cl = state.clone();
    let cached = caches
        .sitemap
        .try_get_with(cache_key, async move {
            load_sitemap_shard_data(&state_cl, fixed_origin.as_deref(), page, SITEMAP_SHARD_SIZE)
                .await
        })
        .await
        .map_err(|e| (*e).clone())?;

    let xml_bytes = cached.render_for_origin(&origin);
    Ok(build_cached_bytes_response(
        &headers,
        xml_bytes,
        "application/xml; charset=utf-8",
        300,
    ))
}

// ============================================================================
// HTTP Handlers: /api/og/*.png (1200x630 & 600x600 square)
// ============================================================================

async fn fetch_thumbnail_bytes(state: &AppState, file_path: Option<&str>) -> Option<Vec<u8>> {
    let key = file_path?.trim();
    if key.is_empty() {
        return None;
    }
    let slice = state.blob_store().open_range(key, None).await.ok()?;
    if slice.content_length > MAX_OG_THUMBNAIL_BYTES as u64 {
        return None;
    }

    let mut buf = Vec::with_capacity((slice.content_length as usize).min(MAX_OG_THUMBNAIL_BYTES));
    let mut stream = slice.stream;
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.ok()?;
        if buf.len().saturating_add(chunk.len()) > MAX_OG_THUMBNAIL_BYTES {
            return None;
        }
        buf.extend_from_slice(&chunk);
    }
    Some(buf)
}

async fn run_og_render<F>(render_sem: Arc<Semaphore>, job: F) -> AppResult<Bytes>
where
    F: FnOnce() -> AppResult<Bytes> + Send + 'static,
{
    let _permit = render_sem
        .acquire_owned()
        .await
        .map_err(|_| AppError::ServiceUnavailable("分享图渲染队列已关闭".into()))?;
    tokio::task::spawn_blocking(job)
        .await
        .map_err(|e| AppError::Internal(format!("OG render join error: {e}")))?
}

async fn og_site_png_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let (site_title, site_subtitle) = site_title_and_subtitle(&state).await;
    let footer_text = state
        .config()
        .public_origin
        .clone()
        .unwrap_or_else(|| "在线怀旧游戏厅 · PIXEL ARCADE".to_string());
    // Cache key intentionally excludes origin and database_url.
    let cache_key = format!("site:{site_title}:{site_subtitle}");
    let caches = caches_for(&state);
    let sem = Arc::clone(&caches.render_sem);

    let png_bytes = caches
        .static_og
        .try_get_with(cache_key, async move {
            run_og_render(sem, move || {
                let img =
                    render_site_poster(system_fonts(), &site_title, &site_subtitle, &footer_text);
                encode_png_bytes(&img)
            })
            .await
        })
        .await
        .map_err(|e| (*e).clone())?;

    Ok(build_cached_bytes_response(
        &headers,
        png_bytes,
        "image/png",
        300,
    ))
}

async fn og_site_square_png_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let (site_title, site_subtitle) = site_title_and_subtitle(&state).await;
    let cache_key = format!("site_sq:{site_title}:{site_subtitle}");
    let caches = caches_for(&state);
    let sem = Arc::clone(&caches.render_sem);

    let png_bytes = caches
        .static_og
        .try_get_with(cache_key, async move {
            run_og_render(sem, move || {
                let img = render_site_square_poster(system_fonts(), &site_title, &site_subtitle);
                encode_png_bytes(&img)
            })
            .await
        })
        .await
        .map_err(|e| (*e).clone())?;

    Ok(build_cached_bytes_response(
        &headers,
        png_bytes,
        "image/png",
        300,
    ))
}

fn parse_og_target(file: &str) -> Option<(&str, bool)> {
    let stem = file.strip_suffix(".png")?;
    if let Some(base) = stem.strip_suffix("-square") {
        Some((base, true))
    } else {
        Some((stem, false))
    }
}

async fn og_rom_png_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(file): Path<String>,
) -> AppResult<Response> {
    let (raw_id, is_square) = parse_og_target(&file).ok_or(AppError::NotFoundText)?;
    let rom_id = parse_canonical_positive_id(raw_id).ok_or(AppError::NotFoundText)?;

    let rom = load_public_rom_for_og(&state, rom_id)
        .await?
        .ok_or(AppError::NotFoundText)?;

    let (site_title, _) = site_title_and_subtitle(&state).await;
    let variant = if is_square { "sq" } else { "og" };
    // Includes every mutable rendered field; excludes origin and database_url.
    let cache_key = format!(
        "rom:{variant}:{}:{}:{}:{}:{}:{}",
        rom.id,
        rom.title,
        rom.platform,
        rom.set_name_normalized,
        rom.thumbnail_sha256.as_deref().unwrap_or("none"),
        site_title
    );

    let caches = caches_for(&state);
    let sem = Arc::clone(&caches.render_sem);
    let state_cl = state.clone();

    let png_bytes = caches
        .static_og
        .try_get_with(cache_key, async move {
            let thumb_bytes =
                fetch_thumbnail_bytes(&state_cl, rom.thumbnail_file_path.as_deref()).await;
            run_og_render(sem, move || {
                let thumbnail = thumb_bytes
                    .as_deref()
                    .and_then(decode_thumbnail_rgba_bounded);
                let img = if is_square {
                    render_rom_square_poster(
                        system_fonts(),
                        &site_title,
                        &rom.title,
                        &rom.platform,
                        thumbnail.as_ref(),
                    )
                } else {
                    render_rom_poster(
                        system_fonts(),
                        &site_title,
                        &rom.title,
                        &rom.platform,
                        &rom.set_name_normalized,
                        thumbnail.as_ref(),
                    )
                };
                encode_png_bytes(&img)
            })
            .await
        })
        .await
        .map_err(|e| (*e).clone())?;

    Ok(build_cached_bytes_response(
        &headers,
        png_bytes,
        "image/png",
        300,
    ))
}

async fn og_room_png_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(file): Path<String>,
) -> AppResult<Response> {
    let (raw_code, is_square) = parse_og_target(&file).ok_or(AppError::NotFoundText)?;
    let room = load_live_room_for_og(&state, raw_code)
        .await?
        .ok_or(AppError::NotFoundText)?;

    let raw_origin = state.public_origin(&headers);
    let normalized_origin = normalize_origin_for_cache(&raw_origin);
    let (site_title, _) = site_title_and_subtitle(&state).await;
    let host_online = state.room_hub().is_host_online(&room.code);
    let online_count = state.room_hub().get_online_peer_count(&room.code);
    let variant = if is_square { "sq" } else { "og" };
    let caches = caches_for(&state);

    // Choose cache tier & effective QR origin:
    // - Configured PUBLIC_ORIGIN: single fixed origin, origin-free cache key in room_og.
    // - Unset PUBLIC_ORIGIN + trusted origin (ALLOWED_ORIGINS / loopback): keyed by normalized
    //   origin in room_og so untrusted Host headers can never poison it.
    // - Unset PUBLIC_ORIGIN + untrusted Host: isolated tightly-bounded untrusted_room_og cache
    //   with a dedicated render permit and per-window distinct-origin budget; beyond budget, fall
    //   back to the loopback origin so rotating Host headers cannot bloat memory or amplify CPU.
    let (effective_origin, target_cache, sem, cache_key) = if state.config().public_origin.is_some()
    {
        let key = format!(
            "room:{variant}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}",
            room.code,
            room.is_protected,
            room.rom_title,
            room.rom_platform,
            room.rom_set_name,
            room.host_username,
            room.allow_play,
            room.has_password,
            host_online,
            online_count.min(99),
            room.thumbnail_sha256.as_deref().unwrap_or("none"),
            site_title
        );
        (
            normalized_origin,
            &caches.room_og,
            Arc::clone(&caches.render_sem),
            key,
        )
    } else if is_trusted_room_og_origin(&state, &normalized_origin) {
        let key = format!(
            "room:{normalized_origin}:{variant}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}",
            room.code,
            room.is_protected,
            room.rom_title,
            room.rom_platform,
            room.rom_set_name,
            room.host_username,
            room.allow_play,
            room.has_password,
            host_online,
            online_count.min(99),
            room.thumbnail_sha256.as_deref().unwrap_or("none"),
            site_title
        );
        (
            normalized_origin,
            &caches.room_og,
            Arc::clone(&caches.render_sem),
            key,
        )
    } else if caches.allow_untrusted_origin(&normalized_origin) {
        let key = format!(
            "room:{normalized_origin}:{variant}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}",
            room.code,
            room.is_protected,
            room.rom_title,
            room.rom_platform,
            room.rom_set_name,
            room.host_username,
            room.allow_play,
            room.has_password,
            host_online,
            online_count.min(99),
            room.thumbnail_sha256.as_deref().unwrap_or("none"),
            site_title
        );
        (
            normalized_origin,
            &caches.untrusted_room_og,
            Arc::clone(&caches.untrusted_render_sem),
            key,
        )
    } else {
        let fallback_origin = format!("http://127.0.0.1:{}", state.config().port);
        let key = format!(
            "room:{fallback_origin}:{variant}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}",
            room.code,
            room.is_protected,
            room.rom_title,
            room.rom_platform,
            room.rom_set_name,
            room.host_username,
            room.allow_play,
            room.has_password,
            host_online,
            online_count.min(99),
            room.thumbnail_sha256.as_deref().unwrap_or("none"),
            site_title
        );
        (
            fallback_origin,
            &caches.room_og,
            Arc::clone(&caches.render_sem),
            key,
        )
    };

    let state_cl = state.clone();
    let join_url = format!("{effective_origin}/join/{}", room.code);

    let png_bytes = target_cache
        .try_get_with(cache_key, async move {
            let thumb_bytes = if room.is_protected {
                None
            } else {
                fetch_thumbnail_bytes(&state_cl, room.thumbnail_file_path.as_deref()).await
            };
            run_og_render(sem, move || {
                let thumbnail = thumb_bytes
                    .as_deref()
                    .and_then(decode_thumbnail_rgba_bounded);
                let spec = RoomPosterSpec {
                    site_title: &site_title,
                    room_code: &room.code,
                    rom_title: &room.rom_title,
                    rom_platform: &room.rom_platform,
                    rom_set_name: &room.rom_set_name,
                    host_username: &room.host_username,
                    allow_play: room.allow_play,
                    has_password: room.has_password,
                    is_protected: room.is_protected,
                    host_online,
                    online_count,
                    join_url: &join_url,
                    thumbnail: thumbnail.as_ref(),
                };
                let img = if is_square {
                    render_room_square_poster(system_fonts(), &spec)
                } else {
                    render_room_poster(system_fonts(), &spec)
                };
                encode_png_bytes(&img)
            })
            .await
        })
        .await
        .map_err(|e| (*e).clone())?;

    Ok(build_cached_bytes_response(
        &headers,
        png_bytes,
        "image/png",
        60,
    ))
}
