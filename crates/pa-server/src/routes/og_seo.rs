use std::io::Cursor;
use std::sync::OnceLock;
use std::time::Duration;

use ab_glyph::{Font, FontVec, PxScale, ScaleFont, point};
use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::response::Response;
use axum::routing::get;
use bytes::Bytes;
use chrono::{DateTime, SecondsFormat, Utc};
use futures_util::StreamExt;
use http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use moka::future::Cache;
use pa_core::canonical::sha256_hex;
use pa_core::fingerprint::compute_compatibility_status;
use pa_core::policy::{PublicationInputs, is_manual_build_details, publication_mode};
use qrcode::{Color as QrColor, QrCode};
use serde_json::Value;
use sqlx::types::Json as SqlxJson;

use crate::error::{AppError, AppResult};
use crate::state::{AppState, map_sqlx_error};

const OG_WIDTH: u32 = 1200;
const OG_HEIGHT: u32 = 630;
const STATUS_NORMAL: i16 = 1;
const MAX_OG_THUMBNAIL_BYTES: usize = 5 * 1024 * 1024;
const SITEMAP_ROM_LIMIT: usize = 5000;

static STATIC_OG_CACHE: OnceLock<Cache<String, Bytes>> = OnceLock::new();
static ROOM_OG_CACHE: OnceLock<Cache<String, Bytes>> = OnceLock::new();
static OG_FONT: OnceLock<Option<FontVec>> = OnceLock::new();

fn static_og_cache() -> &'static Cache<String, Bytes> {
    STATIC_OG_CACHE.get_or_init(|| {
        Cache::builder()
            .max_capacity(512)
            .time_to_live(Duration::from_secs(300))
            .build()
    })
}

fn room_og_cache() -> &'static Cache<String, Bytes> {
    ROOM_OG_CACHE.get_or_init(|| {
        Cache::builder()
            .max_capacity(512)
            .time_to_live(Duration::from_secs(30))
            .build()
    })
}

fn system_font() -> Option<&'static FontVec> {
    OG_FONT.get_or_init(load_system_font).as_ref()
}

fn load_system_font() -> Option<FontVec> {
    let mut candidates: Vec<String> = Vec::new();
    if let Ok(custom) = std::env::var("OG_FONT_PATH") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            candidates.push(trimmed.to_string());
        }
    }

    for path in [
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\msyhbd.ttc",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\Deng.ttf",
        r"C:\Windows\Fonts\arial.ttf",
        "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    ] {
        candidates.push(path.to_string());
    }

    for path in candidates {
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if let Ok(font) = FontVec::try_from_vec_and_index(bytes, 0) {
            return Some(font);
        }
    }
    None
}

// ============================================================================
// Router
// ============================================================================

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/og/site.png", get(og_site_png_handler))
        .route("/api/og/rom/{file}", get(og_rom_png_handler))
        .route("/api/og/room/{file}", get(og_room_png_handler))
        .route("/robots.txt", get(robots_txt_handler))
        .route("/sitemap.xml", get(sitemap_xml_handler))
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

fn is_valid_host_authority(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 255
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b':' | b'-' | b'[' | b']'))
}

pub fn resolve_origin(state: &AppState, headers: &HeaderMap) -> String {
    if let Ok(raw_env) = std::env::var("PUBLIC_BASE_URL") {
        let trimmed = raw_env.trim().trim_end_matches('/');
        if !trimmed.is_empty() && !trimmed.chars().any(char::is_control) {
            return trimmed.to_string();
        }
    }

    let host_header = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|h| is_valid_host_authority(h));

    if state.config().trust_proxy_headers {
        let proto = headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .and_then(|raw| raw.split(',').next())
            .map(str::trim)
            .map(|p| {
                if p.eq_ignore_ascii_case("https") {
                    "https"
                } else {
                    "http"
                }
            })
            .unwrap_or("http");

        let forwarded_host = headers
            .get("x-forwarded-host")
            .and_then(|v| v.to_str().ok())
            .and_then(|raw| raw.split(',').next())
            .map(str::trim)
            .filter(|h| is_valid_host_authority(h));

        if let Some(host) = forwarded_host.or(host_header) {
            return format!("{proto}://{host}");
        }
    } else if let Some(host) = host_header {
        return format!("http://{host}");
    }

    format!("http://127.0.0.1:{}", state.config().port)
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
    updated_at: DateTime<Utc>,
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
    updated_at: DateTime<Utc>,
    thumbnail_file_path: Option<String>,
    thumbnail_sha256: Option<String>,
}

fn candidate_is_publicly_visible(row: &PublicRomCandidateRow, experimental_enabled: bool) -> bool {
    if row.archive_layout == "split"
        && row.runtime_parent_build_id.is_some()
        && !row.parent_archive_valid
    {
        return false;
    }

    let Ok(compat_status) =
        compute_compatibility_status(&row.static_status, row.accepted_result.as_deref())
    else {
        return false;
    };

    let is_manual = is_manual_build_details(row.static_failure_details_json.as_ref().map(|j| &j.0));

    publication_mode(PublicationInputs {
        rom_is_public: true,
        static_status: &row.static_status,
        compat_status,
        has_batch_reference: row.has_batch_ref,
        is_manual_build: is_manual,
        experimental_enabled,
    })
    .is_some()
}

fn row_into_public_og_rom(
    row: PublicRomCandidateRow,
    experimental_enabled: bool,
) -> Option<PublicOgRom> {
    if !candidate_is_publicly_visible(&row, experimental_enabled) {
        return None;
    }
    Some(PublicOgRom {
        id: row.id,
        title: row.title,
        platform: row.platform,
        set_name_normalized: row.set_name_normalized,
        updated_at: row.updated_at,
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
            r.updated_at,
            rb.static_status,
            rb.static_failure_details_json,
            (SELECT bvr.result
             FROM build_validation_runs bvr
             WHERE bvr.rom_build_id = rb.id AND bvr.acceptance = 'accepted'
             LIMIT 1) AS accepted_result,
            EXISTS(
                SELECT 1 FROM batch_build_refs bbr WHERE bbr.rom_build_id = rb.id
            ) AS has_batch_ref,
            rb.archive_layout,
            rb.runtime_parent_build_id,
            COALESCE((
                SELECT TRUE
                FROM rom_builds prb
                INNER JOIN assets paa ON paa.id = prb.archive_asset_id
                WHERE prb.id = rb.runtime_parent_build_id
                  AND TRIM(prb.archive_sha256) = TRIM(paa.sha256)
                  AND paa.file_size >= 0
                LIMIT 1
            ), FALSE) AS parent_archive_valid,
            ta.file_path AS thumbnail_file_path,
            ta.sha256 AS thumbnail_sha256
        FROM roms r
        INNER JOIN rom_builds rb
            ON rb.id = r.active_build_id AND rb.rom_id = r.id
        INNER JOIN core_artifacts ca
            ON ca.id = rb.core_artifact_id
        INNER JOIN assets aa
            ON aa.id = rb.archive_asset_id
           AND TRIM(rb.archive_sha256) = TRIM(aa.sha256)
           AND aa.file_size >= 0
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

async fn list_public_roms_for_sitemap(state: &AppState) -> AppResult<Vec<PublicOgRom>> {
    let rows: Vec<PublicRomCandidateRow> = sqlx::query_as(
        r#"
        SELECT
            r.id,
            r.title,
            r.platform,
            r.set_name_normalized,
            r.updated_at,
            rb.static_status,
            rb.static_failure_details_json,
            (SELECT bvr.result
             FROM build_validation_runs bvr
             WHERE bvr.rom_build_id = rb.id AND bvr.acceptance = 'accepted'
             LIMIT 1) AS accepted_result,
            EXISTS(
                SELECT 1 FROM batch_build_refs bbr WHERE bbr.rom_build_id = rb.id
            ) AS has_batch_ref,
            rb.archive_layout,
            rb.runtime_parent_build_id,
            COALESCE((
                SELECT TRUE
                FROM rom_builds prb
                INNER JOIN assets paa ON paa.id = prb.archive_asset_id
                WHERE prb.id = rb.runtime_parent_build_id
                  AND TRIM(prb.archive_sha256) = TRIM(paa.sha256)
                  AND paa.file_size >= 0
                LIMIT 1
            ), FALSE) AS parent_archive_valid,
            NULL::TEXT AS thumbnail_file_path,
            NULL::CHAR(64) AS thumbnail_sha256
        FROM roms r
        INNER JOIN rom_builds rb
            ON rb.id = r.active_build_id AND rb.rom_id = r.id
        INNER JOIN core_artifacts ca
            ON ca.id = rb.core_artifact_id
        INNER JOIN assets aa
            ON aa.id = rb.archive_asset_id
           AND TRIM(rb.archive_sha256) = TRIM(aa.sha256)
           AND aa.file_size >= 0
        WHERE r.status = $1
          AND r.is_public = TRUE
        ORDER BY r.updated_at DESC, r.id DESC
        LIMIT 5500
        "#,
    )
    .bind(STATUS_NORMAL)
    .fetch_all(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let experimental = state.config().experimental_unverified_enabled;
    let out = rows
        .into_iter()
        .filter_map(|r| row_into_public_og_rom(r, experimental))
        .take(SITEMAP_ROM_LIMIT)
        .collect();
    Ok(out)
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct LiveRoomOgRow {
    code: String,
    allow_play: bool,
    has_password: bool,
    host_username: String,
    rom_title: String,
    rom_platform: String,
    rom_set_name: String,
    thumbnail_file_path: Option<String>,
    thumbnail_sha256: Option<String>,
}

fn sanitize_room_code(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 16
        || !trimmed.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return None;
    }
    Some(trimmed.to_ascii_uppercase())
}

async fn load_live_room_for_og(
    state: &AppState,
    raw_code: &str,
) -> AppResult<Option<LiveRoomOgRow>> {
    let Some(code) = sanitize_room_code(raw_code) else {
        return Ok(None);
    };

    let row: Option<LiveRoomOgRow> = sqlx::query_as(
        r#"
        SELECT
            rm.code,
            rm.allow_play,
            (rm.password_hash IS NOT NULL) AS has_password,
            u.username AS host_username,
            r.title AS rom_title,
            r.platform AS rom_platform,
            r.set_name_normalized AS rom_set_name,
            ta.file_path AS thumbnail_file_path,
            ta.sha256 AS thumbnail_sha256
        FROM rooms rm
        INNER JOIN users u
            ON u.id = rm.host_user_id
        INNER JOIN roms r
            ON r.id = rm.rom_id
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

    Ok(row)
}

async fn count_open_public_rooms(state: &AppState) -> AppResult<i64> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::BIGINT FROM rooms WHERE status = 1 AND closed_at IS NULL AND is_public = TRUE",
    )
    .fetch_one(state.pool())
    .await
    .map_err(map_sqlx_error)?;
    Ok(count.max(0))
}

async fn site_title_and_subtitle(state: &AppState) -> (String, String) {
    let settings = state.get_all_settings().await.unwrap_or_default();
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
// Dynamic SPA HTML OpenGraph & Twitter Meta Injector
// ============================================================================

struct SpaPageMeta {
    site_name: String,
    title: String,
    description: String,
    og_image: String,
    canonical: String,
}

fn build_room_spa_meta(
    state: &AppState,
    origin: &str,
    site_title: &str,
    room_opt: Option<LiveRoomOgRow>,
) -> SpaPageMeta {
    if let Some(room) = room_opt {
        let _host_online = state.room_hub().is_host_online(&room.code);
        let online_count = state.room_hub().get_online_peer_count(&room.code);
        let seat_hint = if !room.allow_play {
            "围观联机"
        } else if online_count < 2 {
            "缺 2P · 来一起玩"
        } else {
            "多人同房游玩中"
        };
        let title = format!(
            "一起来玩《{}》 · 房间 {} | {}",
            room.rom_title, room.code, site_title
        );
        let description = format!(
            "房主 @{} 正在《{}》等你一起玩（{} · 房间码 {}），免装客户端点开直接进房！",
            room.host_username, room.rom_title, seat_hint, room.code
        );
        let og_image = format!("{origin}/api/og/room/{}.png", room.code);
        let canonical = format!("{origin}/join/{}", room.code);
        SpaPageMeta {
            site_name: site_title.to_string(),
            title,
            description,
            og_image,
            canonical,
        }
    } else {
        SpaPageMeta {
            site_name: site_title.to_string(),
            title: format!("房间已结束 · {site_title}"),
            description: format!(
                "该联机房间已结束，前往{site_title}大厅看看其他正在在线双打一起玩的公开房间吧！"
            ),
            og_image: format!("{origin}/api/og/site.png"),
            canonical: format!("{origin}/rooms"),
        }
    }
}

fn default_site_spa_meta(origin: &str, site_title: &str, site_subtitle: &str) -> SpaPageMeta {
    SpaPageMeta {
        site_name: site_title.to_string(),
        title: format!("{site_title} · {site_subtitle}"),
        description: format!(
            "{site_title} — 支持街机、FC、SFC、GBA、MD、PS1 等 14 大平台，免装客户端浏览器即点即玩，一键开房和朋友双打一起玩。"
        ),
        og_image: format!("{origin}/api/og/site.png"),
        canonical: format!("{origin}/"),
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

pub async fn render_spa_index_html(
    state: &AppState,
    headers: &HeaderMap,
    uri: &Uri,
    template_html: &str,
) -> String {
    let origin = resolve_origin(state, headers);
    let (site_title, site_subtitle) = site_title_and_subtitle(state).await;

    let raw_path = uri.path();
    let trimmed_path = if raw_path.len() > 1 {
        raw_path.trim_end_matches('/')
    } else {
        raw_path
    };

    let meta = if let Some(code_seg) = trimmed_path.strip_prefix("/join/") {
        if !code_seg.is_empty() && !code_seg.contains('/') {
            let room_opt = load_live_room_for_og(state, code_seg).await.unwrap_or(None);
            build_room_spa_meta(state, &origin, &site_title, room_opt)
        } else {
            default_site_spa_meta(&origin, &site_title, &site_subtitle)
        }
    } else if let Some(id_seg) = trimmed_path.strip_prefix("/play/") {
        if !id_seg.is_empty() && !id_seg.contains('/') {
            if let Some(room_code) = extract_room_query_param(uri.query()) {
                let room_opt = load_live_room_for_og(state, &room_code)
                    .await
                    .unwrap_or(None);
                build_room_spa_meta(state, &origin, &site_title, room_opt)
            } else if let Some(rom_id) = id_seg.parse::<i64>().ok().filter(|&id| id > 0) {
                if let Ok(Some(rom)) = load_public_rom_for_og(state, rom_id).await {
                    let plat_upper = rom.platform.to_ascii_uppercase();
                    SpaPageMeta {
                        site_name: site_title.clone(),
                        title: format!(
                            "{} ({}) · 在线游玩 | {}",
                            rom.title, plat_upper, site_title
                        ),
                        description: format!(
                            "在{}打开浏览器即点即玩《{}》，支持云存档、手柄与好友双人联机一起玩。",
                            site_title, rom.title
                        ),
                        og_image: format!("{origin}/api/og/rom/{}.png", rom.id),
                        canonical: format!("{origin}/play/{}", rom.id),
                    }
                } else {
                    default_site_spa_meta(&origin, &site_title, &site_subtitle)
                }
            } else {
                default_site_spa_meta(&origin, &site_title, &site_subtitle)
            }
        } else {
            default_site_spa_meta(&origin, &site_title, &site_subtitle)
        }
    } else if trimmed_path == "/rooms" {
        let open_count = count_open_public_rooms(state).await.unwrap_or(0);
        SpaPageMeta {
            site_name: site_title.clone(),
            title: format!("联机对战大厅 · {site_title}"),
            description: format!(
                "当前 {open_count} 个公开房间在线，输入房间码或点链接即可和朋友双打一起玩《合金弹头》《恐龙快打》《魂斗罗》等经典游戏。"
            ),
            og_image: format!("{origin}/api/og/site.png"),
            canonical: format!("{origin}/rooms"),
        }
    } else {
        default_site_spa_meta(&origin, &site_title, &site_subtitle)
    };

    inject_meta_into_html(template_html, &meta)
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
    let esc_canonical = escape_html(&meta.canonical);
    let esc_image = escape_html(&meta.og_image);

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

    let mut injected = String::with_capacity(1024);
    if !replaced_title {
        injected.push_str("  ");
        injected.push_str(&title_tag);
        injected.push('\n');
    }
    injected.push_str(&format!(
        "  <meta name=\"description\" content=\"{esc_desc}\">\n\
         \x20 <link rel=\"canonical\" href=\"{esc_canonical}\">\n\
         \x20 <meta property=\"og:type\" content=\"website\">\n\
         \x20 <meta property=\"og:site_name\" content=\"{esc_site_name}\">\n\
         \x20 <meta property=\"og:title\" content=\"{esc_title}\">\n\
         \x20 <meta property=\"og:description\" content=\"{esc_desc}\">\n\
         \x20 <meta property=\"og:url\" content=\"{esc_canonical}\">\n\
         \x20 <meta property=\"og:image\" content=\"{esc_image}\">\n\
         \x20 <meta property=\"og:image:type\" content=\"image/png\">\n\
         \x20 <meta property=\"og:image:width\" content=\"1200\">\n\
         \x20 <meta property=\"og:image:height\" content=\"630\">\n\
         \x20 <meta name=\"twitter:card\" content=\"summary_large_image\">\n\
         \x20 <meta name=\"twitter:title\" content=\"{esc_title}\">\n\
         \x20 <meta name=\"twitter:description\" content=\"{esc_desc}\">\n\
         \x20 <meta name=\"twitter:image\" content=\"{esc_image}\">\n"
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
// HTTP Handlers: /robots.txt, /sitemap.xml & /api/og/*.png
// ============================================================================

async fn robots_txt_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let origin = resolve_origin(&state, &headers);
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

async fn sitemap_xml_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let origin = resolve_origin(&state, &headers);
    let public_roms = list_public_roms_for_sitemap(&state).await?;

    let mut xml = String::with_capacity(512 + public_roms.len() * 140);
    xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str("<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n");

    let home_loc = escape_xml(&format!("{origin}/"));
    xml.push_str(&format!(
        "  <url>\n    <loc>{home_loc}</loc>\n    <changefreq>daily</changefreq>\n    <priority>1.0</priority>\n  </url>\n"
    ));

    let rooms_loc = escape_xml(&format!("{origin}/rooms"));
    xml.push_str(&format!(
        "  <url>\n    <loc>{rooms_loc}</loc>\n    <changefreq>always</changefreq>\n    <priority>0.9</priority>\n  </url>\n"
    ));

    for rom in public_roms {
        let loc = escape_xml(&format!("{origin}/play/{}", rom.id));
        let lastmod = rom.updated_at.to_rfc3339_opts(SecondsFormat::Secs, true);
        xml.push_str(&format!(
            "  <url>\n    <loc>{loc}</loc>\n    <lastmod>{lastmod}</lastmod>\n    <changefreq>weekly</changefreq>\n    <priority>0.8</priority>\n  </url>\n"
        ));
    }

    xml.push_str("</urlset>\n");

    let mut resp = Response::new(Body::from(xml));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=300"),
    );
    Ok(resp)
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

fn build_png_response(req_headers: &HeaderMap, png_bytes: Bytes, max_age_secs: u32) -> Response {
    let hash = sha256_hex(&png_bytes);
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

    let len = png_bytes.len();
    let mut resp = Response::new(Body::from(png_bytes));
    *resp.status_mut() = StatusCode::OK;
    let headers = resp.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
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

async fn fetch_thumbnail_rgba(state: &AppState, file_path: Option<&str>) -> Option<RgbaImage> {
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

    image::load_from_memory(&buf).ok().map(|img| img.to_rgba8())
}

fn encode_png_bytes(img: &RgbaImage) -> AppResult<Bytes> {
    let mut buf = Vec::with_capacity(128 * 1024);
    img.write_to(&mut Cursor::new(&mut buf), ImageFormat::Png)
        .map_err(|e| AppError::Internal(format!("encode OG PNG error: {e}")))?;
    Ok(Bytes::from(buf))
}

async fn og_site_png_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let origin = resolve_origin(&state, &headers);
    let (site_title, site_subtitle) = site_title_and_subtitle(&state).await;
    let cache_key = format!(
        "site:{}:{}:{}:{}",
        state.config().database_url,
        site_title,
        site_subtitle,
        origin
    );

    if let Some(cached) = static_og_cache().get(&cache_key).await {
        return Ok(build_png_response(&headers, cached, 300));
    }

    let png_bytes = tokio::task::spawn_blocking(move || {
        let img = render_site_poster(system_font(), &site_title, &site_subtitle, &origin);
        encode_png_bytes(&img)
    })
    .await
    .map_err(|e| AppError::Internal(format!("OG render join error: {e}")))??;

    static_og_cache().insert(cache_key, png_bytes.clone()).await;
    Ok(build_png_response(&headers, png_bytes, 300))
}

async fn og_rom_png_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(file): Path<String>,
) -> AppResult<Response> {
    let raw_id = file.strip_suffix(".png").ok_or(AppError::NotFoundText)?;
    let rom_id = raw_id
        .trim()
        .parse::<i64>()
        .ok()
        .filter(|&id| id > 0)
        .ok_or(AppError::NotFoundText)?;

    let rom = load_public_rom_for_og(&state, rom_id)
        .await?
        .ok_or(AppError::NotFoundText)?;

    let (site_title, _) = site_title_and_subtitle(&state).await;
    let cache_key = format!(
        "rom:{}:{}:{}:{}:{}:{}",
        state.config().database_url,
        rom.id,
        rom.title,
        rom.platform,
        rom.thumbnail_sha256.as_deref().unwrap_or("none"),
        site_title
    );

    if let Some(cached) = static_og_cache().get(&cache_key).await {
        return Ok(build_png_response(&headers, cached, 300));
    }

    let thumbnail = fetch_thumbnail_rgba(&state, rom.thumbnail_file_path.as_deref()).await;
    let png_bytes = tokio::task::spawn_blocking(move || {
        let img = render_rom_poster(
            system_font(),
            &site_title,
            &rom.title,
            &rom.platform,
            &rom.set_name_normalized,
            thumbnail.as_ref(),
        );
        encode_png_bytes(&img)
    })
    .await
    .map_err(|e| AppError::Internal(format!("OG render join error: {e}")))??;

    static_og_cache().insert(cache_key, png_bytes.clone()).await;
    Ok(build_png_response(&headers, png_bytes, 300))
}

async fn og_room_png_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(file): Path<String>,
) -> AppResult<Response> {
    let raw_code = file.strip_suffix(".png").ok_or(AppError::NotFoundText)?;
    let room = load_live_room_for_og(&state, raw_code)
        .await?
        .ok_or(AppError::NotFoundText)?;

    let origin = resolve_origin(&state, &headers);
    let (site_title, _) = site_title_and_subtitle(&state).await;
    let host_online = state.room_hub().is_host_online(&room.code);
    let online_count = state.room_hub().get_online_peer_count(&room.code);

    let cache_key = format!(
        "room:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}",
        state.config().database_url,
        room.code,
        room.rom_title,
        room.rom_platform,
        room.host_username,
        room.allow_play,
        room.has_password,
        host_online,
        online_count.min(99),
        room.thumbnail_sha256.as_deref().unwrap_or("none"),
        origin
    );

    if let Some(cached) = room_og_cache().get(&cache_key).await {
        return Ok(build_png_response(&headers, cached, 60));
    }

    let thumbnail = fetch_thumbnail_rgba(&state, room.thumbnail_file_path.as_deref()).await;
    let join_url = format!("{origin}/join/{}", room.code);
    let png_bytes = tokio::task::spawn_blocking(move || {
        let img = render_room_poster(
            system_font(),
            &RoomPosterSpec {
                site_title: &site_title,
                room_code: &room.code,
                rom_title: &room.rom_title,
                rom_platform: &room.rom_platform,
                rom_set_name: &room.rom_set_name,
                host_username: &room.host_username,
                allow_play: room.allow_play,
                has_password: room.has_password,
                online_count,
                join_url: &join_url,
                thumbnail: thumbnail.as_ref(),
            },
        );
        encode_png_bytes(&img)
    })
    .await
    .map_err(|e| AppError::Internal(format!("OG render join error: {e}")))??;

    room_og_cache().insert(cache_key, png_bytes.clone()).await;
    Ok(build_png_response(&headers, png_bytes, 60))
}

// ============================================================================
// Pure-Rust 1200×630 PNG OG Poster Renderer
// ============================================================================

struct RoomPosterSpec<'a> {
    site_title: &'a str,
    room_code: &'a str,
    rom_title: &'a str,
    rom_platform: &'a str,
    rom_set_name: &'a str,
    host_username: &'a str,
    allow_play: bool,
    has_password: bool,
    online_count: usize,
    join_url: &'a str,
    thumbnail: Option<&'a RgbaImage>,
}

fn platform_theme_color(platform: &str) -> [u8; 3] {
    match platform.to_ascii_lowercase().as_str() {
        "arcade" => [245, 158, 11],                        // Amber arcade neon
        "nes" | "fc" => [239, 68, 68],                     // Famicom crimson
        "snes" | "sfc" => [139, 92, 246],                  // Super Famicom violet
        "gba" | "gb" | "gbc" => [59, 130, 246],            // Game Boy cobalt
        "md" | "genesis" | "sms" | "gg" => [14, 165, 233], // Mega Drive sky
        "psx" | "ps1" => [99, 102, 241],                   // PlayStation indigo
        "nds" => [16, 185, 129],                           // Dual-screen emerald
        "pce" | "ngp" | "ws" => [236, 72, 153],            // Retro magenta
        _ => [99, 102, 241],                               // Default indigo
    }
}

#[inline]
fn blend_pixel(img: &mut RgbaImage, x: i32, y: i32, color: [u8; 4]) {
    if x < 0 || y < 0 || x >= img.width() as i32 || y >= img.height() as i32 {
        return;
    }
    let alpha = color[3] as u32;
    if alpha == 0 {
        return;
    }
    let px = img.get_pixel_mut(x as u32, y as u32);
    if alpha >= 255 {
        *px = Rgba([color[0], color[1], color[2], 255]);
        return;
    }
    let inv = 255 - alpha;
    let r = ((color[0] as u32 * alpha + px[0] as u32 * inv + 127) / 255) as u8;
    let g = ((color[1] as u32 * alpha + px[1] as u32 * inv + 127) / 255) as u8;
    let b = ((color[2] as u32 * alpha + px[2] as u32 * inv + 127) / 255) as u8;
    *px = Rgba([r, g, b, 255]);
}

fn fill_rect(img: &mut RgbaImage, x0: i32, y0: i32, w: i32, h: i32, color: [u8; 4]) {
    if w <= 0 || h <= 0 {
        return;
    }
    let sx = x0.max(0);
    let sy = y0.max(0);
    let ex = (x0 + w).min(img.width() as i32);
    let ey = (y0 + h).min(img.height() as i32);
    for y in sy..ey {
        for x in sx..ex {
            blend_pixel(img, x, y, color);
        }
    }
}

fn point_rounded_rect_alpha(px: i32, py: i32, x0: i32, y0: i32, w: i32, h: i32, r: i32) -> f32 {
    if px < x0 || py < y0 || px >= x0 + w || py >= y0 + h {
        return 0.0;
    }
    if r <= 0 {
        return 1.0;
    }
    let r = r.min(w / 2).min(h / 2);
    let cx = if px < x0 + r {
        (x0 + r) as f32 - 0.5
    } else if px >= x0 + w - r {
        (x0 + w - r) as f32 - 0.5
    } else {
        return 1.0;
    };
    let cy = if py < y0 + r {
        (y0 + r) as f32 - 0.5
    } else if py >= y0 + h - r {
        (y0 + h - r) as f32 - 0.5
    } else {
        return 1.0;
    };
    let dx = px as f32 - cx;
    let dy = py as f32 - cy;
    let dist = (dx * dx + dy * dy).sqrt();
    let edge = r as f32;
    (edge + 0.5 - dist).clamp(0.0, 1.0)
}

fn fill_rounded_rect(
    img: &mut RgbaImage,
    x0: i32,
    y0: i32,
    w: i32,
    h: i32,
    radius: i32,
    color: [u8; 4],
) {
    if w <= 0 || h <= 0 {
        return;
    }
    let sx = x0.max(0);
    let sy = y0.max(0);
    let ex = (x0 + w).min(img.width() as i32);
    let ey = (y0 + h).min(img.height() as i32);
    for y in sy..ey {
        for x in sx..ex {
            let cov = point_rounded_rect_alpha(x, y, x0, y0, w, h, radius);
            if cov > 0.0 {
                let a = ((color[3] as f32) * cov).round() as u8;
                blend_pixel(img, x, y, [color[0], color[1], color[2], a]);
            }
        }
    }
}

fn stroke_rounded_rect(
    img: &mut RgbaImage,
    x0: i32,
    y0: i32,
    w: i32,
    h: i32,
    radius: i32,
    thickness: i32,
    color: [u8; 4],
) {
    if w <= 0 || h <= 0 || thickness <= 0 {
        return;
    }
    let sx = x0.max(0);
    let sy = y0.max(0);
    let ex = (x0 + w).min(img.width() as i32);
    let ey = (y0 + h).min(img.height() as i32);
    let inner_r = (radius - thickness).max(0);
    for y in sy..ey {
        for x in sx..ex {
            let outer = point_rounded_rect_alpha(x, y, x0, y0, w, h, radius);
            if outer <= 0.0 {
                continue;
            }
            let inner = point_rounded_rect_alpha(
                x,
                y,
                x0 + thickness,
                y0 + thickness,
                w - thickness * 2,
                h - thickness * 2,
                inner_r,
            );
            let ring = (outer - inner).clamp(0.0, 1.0);
            if ring > 0.0 {
                let a = ((color[3] as f32) * ring).round() as u8;
                blend_pixel(img, x, y, [color[0], color[1], color[2], a]);
            }
        }
    }
}

fn render_arcade_background(img: &mut RgbaImage, accent: [u8; 3], secondary: [u8; 3]) {
    let w = img.width() as f32;
    let h = img.height() as f32;

    // Base slate gradient (#0B1020 -> #151C33) with dual soft neon ambient glows
    for y in 0..img.height() {
        let fy = y as f32 / h;
        for x in 0..img.width() {
            let fx = x as f32 / w;
            let t = (fx * 0.55 + fy * 0.45).clamp(0.0, 1.0);

            let mut r = 11.0 + (21.0 - 11.0) * t;
            let mut g = 16.0 + (28.0 - 16.0) * t;
            let mut b = 32.0 + (51.0 - 32.0) * t;

            // Left showcase glow
            let dx1 = (x as f32 - 276.0) / 380.0;
            let dy1 = (y as f32 - 315.0) / 320.0;
            let d1 = (1.0 - (dx1 * dx1 + dy1 * dy1)).max(0.0);
            let glow1 = d1 * d1 * 0.22;
            r += accent[0] as f32 * glow1;
            g += accent[1] as f32 * glow1;
            b += accent[2] as f32 * glow1;

            // Top-right corner glow
            let dx2 = (x as f32 - 1040.0) / 460.0;
            let dy2 = (y as f32 - 90.0) / 340.0;
            let d2 = (1.0 - (dx2 * dx2 + dy2 * dy2)).max(0.0);
            let glow2 = d2 * d2 * 0.16;
            r += secondary[0] as f32 * glow2;
            g += secondary[1] as f32 * glow2;
            b += secondary[2] as f32 * glow2;

            img.put_pixel(
                x,
                y,
                Rgba([
                    r.clamp(0.0, 255.0) as u8,
                    g.clamp(0.0, 255.0) as u8,
                    b.clamp(0.0, 255.0) as u8,
                    255,
                ]),
            );
        }
    }

    // Subtle pixel grid lines every 24px
    for x in (0..OG_WIDTH as i32).step_by(24) {
        fill_rect(img, x, 0, 1, OG_HEIGHT as i32, [148, 163, 184, 13]);
    }
    for y in (0..OG_HEIGHT as i32).step_by(24) {
        fill_rect(img, 0, y, OG_WIDTH as i32, 1, [148, 163, 184, 13]);
    }

    // Outer card container
    fill_rounded_rect(img, 24, 24, 1152, 582, 24, [13, 19, 36, 218]);
    stroke_rounded_rect(
        img,
        24,
        24,
        1152,
        582,
        24,
        2,
        [accent[0], accent[1], accent[2], 145],
    );

    // Glowing top accent bar across the card header
    for x in 40..1160 {
        let ratio = (x - 40) as f32 / 1120.0;
        let cr = (accent[0] as f32 * (1.0 - ratio) + secondary[0] as f32 * ratio) as u8;
        let cg = (accent[1] as f32 * (1.0 - ratio) + secondary[1] as f32 * ratio) as u8;
        let cb = (accent[2] as f32 * (1.0 - ratio) + secondary[2] as f32 * ratio) as u8;
        fill_rect(img, x, 24, 1, 5, [cr, cg, cb, 245]);
        fill_rect(img, x, 29, 1, 4, [cr, cg, cb, 65]);
    }
}

fn draw_crt_showcase_panel(
    img: &mut RgbaImage,
    font_opt: Option<&FontVec>,
    accent: [u8; 3],
    platform_label: &str,
    sub_code: &str,
    thumbnail: Option<&RgbaImage>,
) {
    // Left Showcase Panel: x: 56..496 (w=440), y: 76..554 (h=478)
    let px = 56;
    let py = 76;
    let pw = 440;
    let ph = 478;

    fill_rounded_rect(img, px, py, pw, ph, 20, [7, 11, 22, 245]);
    stroke_rounded_rect(
        img,
        px,
        py,
        pw,
        ph,
        20,
        2,
        [accent[0], accent[1], accent[2], 120],
    );

    // Inner CRT viewport: x: 74..478 (w=404), y: 94..502 (h=408)
    let sx = 74;
    let sy = 94;
    let sw = 404;
    let sh = 408;

    fill_rounded_rect(img, sx, sy, sw, sh, 12, [12, 18, 34, 255]);

    if let Some(thumb) = thumbnail
        && thumb.width() > 0
        && thumb.height() > 0
    {
        blit_thumbnail_in_crt(img, thumb, sx, sy, sw as u32, sh as u32);
    } else {
        draw_stylized_pixel_crt_art(img, font_opt, sx, sy, sw, sh, accent, platform_label);
    }

    // Subtle CRT scanlines across the screen
    for y in (sy..(sy + sh)).step_by(3) {
        fill_rect(img, sx, y, sw, 1, [5, 8, 18, 34]);
    }
    // Subtle top CRT glass sheen
    fill_rounded_rect(img, sx + 6, sy + 6, sw - 12, 32, 8, [255, 255, 255, 14]);
    stroke_rounded_rect(img, sx, sy, sw, sh, 12, 1, [148, 163, 184, 70]);

    // Bottom CRT bezel status bar (y: 516..540)
    fill_rounded_rect(
        img,
        sx + 4,
        520,
        12,
        12,
        6,
        [accent[0], accent[1], accent[2], 240],
    );
    fill_rounded_rect(img, sx + 7, 523, 6, 6, 3, [255, 255, 255, 200]);

    let footer_label = format!("{} // {}", platform_label, sub_code);
    draw_text_line(
        img,
        font_opt,
        sx + 24,
        516,
        16.0,
        sw - 30,
        [148, 163, 184, 225],
        &footer_label,
    );
}

fn blit_thumbnail_in_crt(
    canvas: &mut RgbaImage,
    thumb: &RgbaImage,
    sx: i32,
    sy: i32,
    sw: u32,
    sh: u32,
) {
    let tw = thumb.width() as f32;
    let th = thumb.height() as f32;
    let target_w = sw as f32;
    let target_h = sh as f32;

    // 1. Cover-cropped darkened ambient backdrop so any aspect ratio looks rich without harsh black bars
    let cover_scale = (target_w / tw).max(target_h / th);
    let bg_w = ((tw * cover_scale).round() as u32).max(sw);
    let bg_h = ((th * cover_scale).round() as u32).max(sh);
    let bg_resized =
        DynamicImage::ImageRgba8(thumb.clone()).resize_exact(bg_w, bg_h, FilterType::Nearest);
    let bg_rgba = bg_resized.to_rgba8();
    let bg_ox = (bg_w.saturating_sub(sw)) / 2;
    let bg_oy = (bg_h.saturating_sub(sh)) / 2;

    for dy in 0..sh {
        for dx in 0..sw {
            if point_rounded_rect_alpha(
                sx + dx as i32,
                sy + dy as i32,
                sx,
                sy,
                sw as i32,
                sh as i32,
                12,
            ) <= 0.0
            {
                continue;
            }
            let p = bg_rgba.get_pixel(bg_ox + dx, bg_oy + dy);
            // Dimmed ambient backdrop
            let r = (p[0] as u32 * 38 / 100) as u8;
            let g = (p[1] as u32 * 38 / 100) as u8;
            let b = (p[2] as u32 * 44 / 100) as u8;
            canvas.put_pixel(
                (sx + dx as i32) as u32,
                (sy + dy as i32) as u32,
                Rgba([r, g, b, 255]),
            );
        }
    }

    // 2. Crisp aspect-fitted foreground artwork centered inside viewport
    let fit_scale = (target_w / tw).min(target_h / th);
    let fg_w = ((tw * fit_scale).round() as u32).clamp(1, sw);
    let fg_h = ((th * fit_scale).round() as u32).clamp(1, sh);
    // Use Nearest for crisp low-res pixel art screenshots, Triangle for high-res covers
    let filter = if thumb.width() <= 384 && thumb.height() <= 384 {
        FilterType::Nearest
    } else {
        FilterType::Triangle
    };
    let fg_rgba = DynamicImage::ImageRgba8(thumb.clone())
        .resize_exact(fg_w, fg_h, filter)
        .to_rgba8();

    let ox = sx + ((sw - fg_w) / 2) as i32;
    let oy = sy + ((sh - fg_h) / 2) as i32;

    for dy in 0..fg_h {
        for dx in 0..fg_w {
            let px = ox + dx as i32;
            let py = oy + dy as i32;
            let mask = point_rounded_rect_alpha(px, py, sx, sy, sw as i32, sh as i32, 12);
            if mask <= 0.0 {
                continue;
            }
            let src = fg_rgba.get_pixel(dx, dy);
            let a = ((src[3] as f32) * mask).round() as u8;
            blend_pixel(canvas, px, py, [src[0], src[1], src[2], a]);
        }
    }
}

fn draw_stylized_pixel_crt_art(
    img: &mut RgbaImage,
    font_opt: Option<&FontVec>,
    sx: i32,
    sy: i32,
    sw: i32,
    sh: i32,
    accent: [u8; 3],
    platform_label: &str,
) {
    // Deep arcade radial glow inside the CRT screen
    for dy in 0..sh {
        for dx in 0..sw {
            if point_rounded_rect_alpha(sx + dx, sy + dy, sx, sy, sw, sh, 12) <= 0.0 {
                continue;
            }
            let nx = (dx as f32 - sw as f32 * 0.5) / (sw as f32 * 0.55);
            let ny = (dy as f32 - sh as f32 * 0.45) / (sh as f32 * 0.55);
            let glow = (1.0 - (nx * nx + ny * ny)).max(0.0);
            let g2 = glow * glow * 0.34;
            let r = (13.0 + accent[0] as f32 * g2).clamp(0.0, 255.0) as u8;
            let g = (20.0 + accent[1] as f32 * g2).clamp(0.0, 255.0) as u8;
            let b = (38.0 + accent[2] as f32 * g2).clamp(0.0, 255.0) as u8;
            img.put_pixel((sx + dx) as u32, (sy + dy) as u32, Rgba([r, g, b, 255]));
        }
    }

    // Starfield arcade pixels
    for &(px_off, py_off, sz, alpha) in &[
        (42, 46, 4, 150u8),
        (340, 58, 4, 170),
        (78, 320, 4, 130),
        (332, 304, 6, 160),
        (195, 36, 4, 140),
        (56, 180, 4, 120),
        (356, 190, 4, 135),
    ] {
        fill_rect(
            img,
            sx + px_off,
            sy + py_off,
            sz,
            sz,
            [accent[0], accent[1], accent[2], alpha],
        );
    }

    // Stylized retro game cartridge + pixel gamepad artwork
    let cart_x = sx + 102;
    let cart_y = sy + 68;
    let cart_w = 200;
    let cart_h = 186;

    // Cartridge shell
    fill_rounded_rect(img, cart_x, cart_y, cart_w, cart_h, 14, [24, 34, 58, 250]);
    fill_rect(
        img,
        cart_x + 22,
        cart_y - 10,
        cart_w - 44,
        14,
        [30, 42, 70, 250],
    );
    stroke_rounded_rect(
        img,
        cart_x,
        cart_y,
        cart_w,
        cart_h,
        14,
        2,
        [accent[0], accent[1], accent[2], 210],
    );

    // Cartridge grip ridges
    for ry in (cart_y + 18..cart_y + 42).step_by(8) {
        fill_rect(img, cart_x + 22, ry, cart_w - 44, 3, [15, 23, 42, 220]);
    }

    // Cartridge sticker label
    let lbl_x = cart_x + 22;
    let lbl_y = cart_y + 52;
    let lbl_w = cart_w - 44;
    let lbl_h = 108;
    fill_rounded_rect(
        img,
        lbl_x,
        lbl_y,
        lbl_w,
        lbl_h,
        10,
        [accent[0], accent[1], accent[2], 52],
    );
    stroke_rounded_rect(
        img,
        lbl_x,
        lbl_y,
        lbl_w,
        lbl_h,
        10,
        1,
        [accent[0], accent[1], accent[2], 170],
    );

    // 16x10 pixel gamepad sprite inside the cartridge sticker (scale 6px -> 96x60)
    const PAD_SPRITE: [&str; 10] = [
        "....########....",
        "..############..",
        ".##############.",
        "###.+..####.A###",
        "##.+++.####..###",
        "###.+..###B..###",
        "################",
        "#####......#####",
        ".###........###.",
        "..##........##..",
    ];
    let ps = 6;
    let pad_ox = lbl_x + (lbl_w - 16 * ps) / 2;
    let pad_oy = lbl_y + (lbl_h - 10 * ps) / 2;
    for (row_idx, row_str) in PAD_SPRITE.iter().enumerate() {
        for (col_idx, ch) in row_str.chars().enumerate() {
            let color = match ch {
                '#' => Some([226, 232, 240, 245]),
                '+' => Some([accent[0], accent[1], accent[2], 255]),
                'A' => Some([244, 63, 94, 255]),
                'B' => Some([16, 185, 129, 255]),
                _ => None,
            };
            if let Some(c) = color {
                fill_rect(
                    img,
                    pad_ox + (col_idx as i32) * ps,
                    pad_oy + (row_idx as i32) * ps,
                    ps,
                    ps,
                    c,
                );
            }
        }
    }

    // Platform & 1P+2P badge below cartridge inside CRT
    let pill_w = 180;
    let pill_x = sx + (sw - pill_w) / 2;
    let pill_y = sy + 286;
    fill_rounded_rect(
        img,
        pill_x,
        pill_y,
        pill_w,
        38,
        10,
        [accent[0], accent[1], accent[2], 48],
    );
    stroke_rounded_rect(
        img,
        pill_x,
        pill_y,
        pill_w,
        38,
        10,
        1,
        [accent[0], accent[1], accent[2], 200],
    );
    draw_text_centered(
        img,
        font_opt,
        pill_x,
        pill_y + 8,
        pill_w,
        21.0,
        [248, 250, 252, 245],
        platform_label,
    );

    draw_text_centered(
        img,
        font_opt,
        sx + 20,
        sy + 344,
        sw - 40,
        18.0,
        [148, 163, 184, 230],
        "PIXEL ARCADE 1P + 2P",
    );
}

fn draw_pill_badge(
    img: &mut RgbaImage,
    font_opt: Option<&FontVec>,
    x: i32,
    y: i32,
    px_size: f32,
    bg_rgb: [u8; 3],
    fg_rgba: [u8; 4],
    text: &str,
) -> i32 {
    let text_w = measure_text_width(font_opt, text, px_size).ceil() as i32;
    let pad_x = 16;
    let h = (px_size * 1.65).round() as i32;
    let w = (text_w + pad_x * 2).max(56);

    fill_rounded_rect(
        img,
        x,
        y,
        w,
        h,
        h / 2,
        [bg_rgb[0], bg_rgb[1], bg_rgb[2], 42],
    );
    stroke_rounded_rect(
        img,
        x,
        y,
        w,
        h,
        h / 2,
        1,
        [bg_rgb[0], bg_rgb[1], bg_rgb[2], 195],
    );

    let text_y = y + ((h as f32 - px_size) * 0.45).round() as i32;
    draw_text_line(img, font_opt, x + pad_x, text_y, px_size, w, fg_rgba, text);
    w
}

fn draw_qr_code_box(img: &mut RgbaImage, box_x: i32, box_y: i32, box_size: i32, url: &str) {
    // Crisp white quiet-zone box (136x136 px)
    fill_rounded_rect(
        img,
        box_x,
        box_y,
        box_size,
        box_size,
        12,
        [255, 255, 255, 255],
    );
    stroke_rounded_rect(
        img,
        box_x,
        box_y,
        box_size,
        box_size,
        12,
        2,
        [16, 185, 129, 220],
    );

    let Ok(qr) = QrCode::new(url.as_bytes()) else {
        return;
    };
    let modules = qr.width() as i32;
    if modules <= 0 {
        return;
    }
    let colors = qr.to_colors();

    let quiet_margin = 10;
    let available = (box_size - quiet_margin * 2).max(modules);
    let module_px = (available / modules).max(1);
    let total_px = modules * module_px;
    let start_x = box_x + (box_size - total_px) / 2;
    let start_y = box_y + (box_size - total_px) / 2;

    for row in 0..modules {
        for col in 0..modules {
            if colors[(row * modules + col) as usize] == QrColor::Dark {
                fill_rect(
                    img,
                    start_x + col * module_px,
                    start_y + row * module_px,
                    module_px,
                    module_px,
                    [11, 16, 32, 255],
                );
            }
        }
    }
}

// ============================================================================
// Poster Variants: Site / Public ROM / Live Co-op Room
// ============================================================================

fn render_site_poster(
    font_opt: Option<&FontVec>,
    site_title: &str,
    site_subtitle: &str,
    origin: &str,
) -> RgbaImage {
    let mut img = RgbaImage::new(OG_WIDTH, OG_HEIGHT);
    let accent = [99, 102, 241]; // Indigo #6366F1
    let secondary = [16, 185, 129]; // Emerald #10B981

    render_arcade_background(&mut img, accent, secondary);
    draw_crt_showcase_panel(&mut img, font_opt, accent, "14 PLATFORMS", "ONLINE", None);

    // Right Info Panel: x: 536..1144 (width = 608)
    let rx = 536;
    let rw = 608;

    let mut bx = rx;
    bx += draw_pill_badge(
        &mut img,
        font_opt,
        bx,
        84,
        19.0,
        accent,
        [224, 231, 255, 255],
        "PIXEL ARCADE",
    ) + 12;
    draw_pill_badge(
        &mut img,
        font_opt,
        bx,
        84,
        19.0,
        secondary,
        [209, 250, 229, 255],
        "1P + 2P 在线双打",
    );

    let after_title_y = draw_wrapped_text(
        &mut img,
        font_opt,
        rx,
        152,
        52.0,
        rw,
        2,
        [248, 250, 252, 255],
        site_title,
    );

    draw_text_line(
        &mut img,
        font_opt,
        rx,
        after_title_y + 14,
        27.0,
        rw,
        [165, 180, 252, 245],
        site_subtitle,
    );

    draw_text_line(
        &mut img,
        font_opt,
        rx,
        326,
        23.0,
        rw,
        [203, 213, 225, 240],
        "支持街机 · FC · SFC · GBA · MD · PS1 等 14 大经典平台",
    );
    draw_text_line(
        &mut img,
        font_opt,
        rx,
        362,
        23.0,
        rw,
        [203, 213, 225, 240],
        "免装客户端即点即玩 · 一键开房和朋友一起来玩",
    );

    // Platform mini-chips
    let mut cx = rx;
    for &(label, rgb) in &[
        ("ARCADE", [245, 158, 11]),
        ("NES", [239, 68, 68]),
        ("SNES", [139, 92, 246]),
        ("GBA", [59, 130, 246]),
        ("MD", [14, 165, 233]),
        ("PS1", [99, 102, 241]),
    ] {
        let used = draw_pill_badge(
            &mut img,
            font_opt,
            cx,
            422,
            17.0,
            rgb,
            [241, 245, 249, 245],
            label,
        );
        cx += used + 10;
        if cx > 1070 {
            break;
        }
    }

    // Footer divider & origin
    fill_rect(&mut img, rx, 496, rw, 1, [148, 163, 184, 55]);
    draw_text_line(
        &mut img,
        font_opt,
        rx,
        516,
        20.0,
        rw,
        [148, 163, 184, 230],
        origin,
    );

    img
}

fn render_rom_poster(
    font_opt: Option<&FontVec>,
    site_title: &str,
    rom_title: &str,
    rom_platform: &str,
    rom_set_name: &str,
    thumbnail: Option<&RgbaImage>,
) -> RgbaImage {
    let mut img = RgbaImage::new(OG_WIDTH, OG_HEIGHT);
    let accent = platform_theme_color(rom_platform);
    let secondary = [99, 102, 241];
    let plat_upper = rom_platform.to_ascii_uppercase();

    render_arcade_background(&mut img, accent, secondary);
    draw_crt_showcase_panel(
        &mut img,
        font_opt,
        accent,
        &plat_upper,
        &rom_set_name.to_ascii_uppercase(),
        thumbnail,
    );

    let rx = 536;
    let rw = 608;

    let mut bx = rx;
    bx += draw_pill_badge(
        &mut img,
        font_opt,
        bx,
        84,
        19.0,
        accent,
        [248, 250, 252, 255],
        &plat_upper,
    ) + 12;
    draw_pill_badge(
        &mut img,
        font_opt,
        bx,
        84,
        19.0,
        [16, 185, 129],
        [209, 250, 229, 255],
        "在线游玩 · INSTANT PLAY",
    );

    let after_title_y = draw_wrapped_text(
        &mut img,
        font_opt,
        rx,
        154,
        48.0,
        rw,
        2,
        [248, 250, 252, 255],
        rom_title,
    );

    draw_text_line(
        &mut img,
        font_opt,
        rx,
        (after_title_y + 20).max(292),
        24.0,
        rw,
        [203, 213, 225, 240],
        "免装客户端浏览器即点即玩 · 支持手柄、云存档与双人联机",
    );

    // Feature badges
    let mut cx = rx;
    for &(label, rgb) in &[
        ("云端存档", [99, 102, 241]),
        ("手柄即插即用", [14, 165, 233]),
        ("一起来玩 · 在线双打", [16, 185, 129]),
    ] {
        let used = draw_pill_badge(
            &mut img,
            font_opt,
            cx,
            378,
            19.0,
            rgb,
            [241, 245, 249, 245],
            label,
        );
        cx += used + 12;
    }

    fill_rect(&mut img, rx, 482, rw, 1, [148, 163, 184, 55]);
    let brand_line = format!("{site_title} · PIXEL ARCADE");
    draw_text_line(
        &mut img,
        font_opt,
        rx,
        506,
        22.0,
        rw,
        [226, 232, 240, 240],
        &brand_line,
    );

    img
}

fn render_room_poster(font_opt: Option<&FontVec>, spec: &RoomPosterSpec<'_>) -> RgbaImage {
    let mut img = RgbaImage::new(OG_WIDTH, OG_HEIGHT);
    let accent = [16, 185, 129]; // Co-op Emerald #10B981
    let plat_color = platform_theme_color(spec.rom_platform);
    let plat_upper = spec.rom_platform.to_ascii_uppercase();

    render_arcade_background(&mut img, accent, plat_color);
    draw_crt_showcase_panel(
        &mut img,
        font_opt,
        accent,
        &plat_upper,
        &spec.rom_set_name.to_ascii_uppercase(),
        spec.thumbnail,
    );

    // Right Info Panel: x: 536..1144 (width = 608)
    let rx = 536;
    let rw = 608;

    // Top badges row
    let mut bx = rx;
    bx += draw_pill_badge(
        &mut img,
        font_opt,
        bx,
        82,
        19.0,
        accent,
        [209, 250, 229, 255],
        "一起来玩 · CO-OP",
    ) + 10;
    bx += draw_pill_badge(
        &mut img,
        font_opt,
        bx,
        82,
        19.0,
        plat_color,
        [248, 250, 252, 255],
        &plat_upper,
    ) + 10;

    if spec.has_password {
        draw_pill_badge(
            &mut img,
            font_opt,
            bx,
            82,
            19.0,
            [245, 158, 11],
            [254, 243, 199, 255],
            "需密码 / PRIVATE",
        );
    }

    // Game Title (up to 2 lines)
    let after_title_y = draw_wrapped_text(
        &mut img,
        font_opt,
        rx,
        146,
        45.0,
        rw,
        2,
        [248, 250, 252, 255],
        spec.rom_title,
    );

    // Host & Seat status block
    let info_y = (after_title_y + 16).clamp(264, 304);
    let host_line = format!("房主 @{} · HOST", spec.host_username);
    draw_text_line(
        &mut img,
        font_opt,
        rx,
        info_y,
        25.0,
        rw,
        [226, 232, 240, 245],
        &host_line,
    );

    let (seat_badge, seat_rgb) = if !spec.allow_play {
        ("游玩中 · 可围观", [14, 165, 233])
    } else if spec.online_count < 2 {
        ("缺 2P · 来一起玩", [16, 185, 129])
    } else {
        ("在线双打 · 多人同房游玩中", [99, 102, 241])
    };
    draw_pill_badge(
        &mut img,
        font_opt,
        rx,
        info_y + 42,
        20.0,
        seat_rgb,
        [240, 253, 244, 255],
        seat_badge,
    );

    // Bottom Left: Room Code Card (x: 536..986, y: 410..546 -> 450 x 136)
    let code_box_w = 450;
    let code_box_h = 136;
    let code_box_y = 410;
    fill_rounded_rect(
        &mut img,
        rx,
        code_box_y,
        code_box_w,
        code_box_h,
        14,
        [15, 23, 42, 235],
    );
    stroke_rounded_rect(
        &mut img,
        rx,
        code_box_y,
        code_box_w,
        code_box_h,
        14,
        2,
        [16, 185, 129, 175],
    );

    draw_text_line(
        &mut img,
        font_opt,
        rx + 22,
        code_box_y + 14,
        17.0,
        code_box_w - 44,
        [148, 163, 184, 230],
        "房间码 · ROOM CODE",
    );

    let spaced_code: String = spec
        .room_code
        .chars()
        .map(|c| c.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    draw_text_line(
        &mut img,
        font_opt,
        rx + 22,
        code_box_y + 42,
        44.0,
        code_box_w - 44,
        [52, 211, 153, 255],
        &spaced_code,
    );

    let footer_hint = format!("{} · 点链接或扫码即刻进房", spec.site_title);
    draw_text_line(
        &mut img,
        font_opt,
        rx + 22,
        code_box_y + 102,
        17.0,
        code_box_w - 44,
        [148, 163, 184, 220],
        &footer_hint,
    );

    // Bottom Right: Crisp 136x136 white quiet-zone QR Code box (x: 1008..1144, y: 410..546)
    draw_qr_code_box(&mut img, 1008, code_box_y, 136, spec.join_url);

    img
}

// ============================================================================
// Typography Engine: TrueType/CJK (ab_glyph) + Built-in 5x7 ASCII Bitmap Font
// ============================================================================

fn font_has_glyph(font: &FontVec, ch: char) -> bool {
    font.glyph_id(ch).0 != 0
}

fn char_advance(font_opt: Option<&FontVec>, ch: char, px_size: f32) -> f32 {
    if ch == ' ' {
        return (px_size * 0.34).max(4.0);
    }
    if let Some(font) = font_opt
        && font_has_glyph(font, ch)
    {
        let scaled = font.as_scaled(PxScale::from(px_size));
        return scaled.h_advance(font.glyph_id(ch));
    }
    if bitmap_glyph_5x7(ch).is_some() {
        let scale = (px_size / 8.5).round().max(1.0);
        return 6.0 * scale;
    }
    0.0
}

fn measure_text_width(font_opt: Option<&FontVec>, text: &str, px_size: f32) -> f32 {
    let mut width = 0.0f32;
    let mut prev_id = None;
    for ch in text.chars() {
        if let Some(font) = font_opt
            && font_has_glyph(font, ch)
        {
            let scaled = font.as_scaled(PxScale::from(px_size));
            let gid = font.glyph_id(ch);
            if let Some(prev) = prev_id {
                width += scaled.kern(prev, gid);
            }
            width += scaled.h_advance(gid);
            prev_id = Some(gid);
        } else {
            prev_id = None;
            width += char_advance(None, ch, px_size);
        }
    }
    width
}

fn ellipsize_to_width(
    font_opt: Option<&FontVec>,
    text: &str,
    px_size: f32,
    max_width: f32,
) -> String {
    if measure_text_width(font_opt, text, px_size) <= max_width {
        return text.to_string();
    }
    let dots = "...";
    let dots_w = measure_text_width(font_opt, dots, px_size);
    let budget = (max_width - dots_w).max(0.0);

    let mut out = String::new();
    let mut acc = 0.0f32;
    for ch in text.chars() {
        let adv = char_advance(font_opt, ch, px_size);
        if acc + adv > budget {
            break;
        }
        out.push(ch);
        acc += adv;
    }
    out.push_str(dots);
    out
}

fn draw_wrapped_text(
    img: &mut RgbaImage,
    font_opt: Option<&FontVec>,
    x: i32,
    y: i32,
    px_size: f32,
    max_width: i32,
    max_lines: usize,
    color: [u8; 4],
    text: &str,
) -> i32 {
    let max_w = max_width as f32;
    let line_step = (px_size * 1.24).round() as i32;
    let chars: Vec<char> = text.chars().collect();

    let mut lines: Vec<String> = Vec::new();
    let mut idx = 0;
    while idx < chars.len() && lines.len() < max_lines {
        if lines.len() + 1 == max_lines {
            let rem: String = chars[idx..].iter().collect();
            lines.push(ellipsize_to_width(
                font_opt,
                rem.trim_start(),
                px_size,
                max_w,
            ));
            break;
        }

        let mut line = String::new();
        let mut width = 0.0f32;
        while idx < chars.len() {
            let ch = chars[idx];
            if line.is_empty() && ch == ' ' {
                idx += 1;
                continue;
            }
            let adv = char_advance(font_opt, ch, px_size);
            if !line.is_empty() && width + adv > max_w {
                break;
            }
            line.push(ch);
            width += adv;
            idx += 1;
        }
        lines.push(line);
    }

    let mut cur_y = y;
    for line in &lines {
        draw_raw_text(img, font_opt, x, cur_y, px_size, color, line);
        cur_y += line_step;
    }
    cur_y
}

fn draw_text_centered(
    img: &mut RgbaImage,
    font_opt: Option<&FontVec>,
    x: i32,
    y: i32,
    box_width: i32,
    px_size: f32,
    color: [u8; 4],
    text: &str,
) {
    let fitted = ellipsize_to_width(font_opt, text, px_size, box_width as f32);
    let w = measure_text_width(font_opt, &fitted, px_size).round() as i32;
    let start_x = x + ((box_width - w).max(0) / 2);
    draw_raw_text(img, font_opt, start_x, y, px_size, color, &fitted);
}

fn draw_text_line(
    img: &mut RgbaImage,
    font_opt: Option<&FontVec>,
    x: i32,
    y: i32,
    px_size: f32,
    max_width: i32,
    color: [u8; 4],
    text: &str,
) {
    let fitted = ellipsize_to_width(font_opt, text, px_size, max_width as f32);
    draw_raw_text(img, font_opt, x, y, px_size, color, &fitted);
}

fn draw_raw_text(
    img: &mut RgbaImage,
    font_opt: Option<&FontVec>,
    x: i32,
    y: i32,
    px_size: f32,
    color: [u8; 4],
    text: &str,
) {
    let mut caret_x = x as f32;
    let mut prev_id = None;
    let bmp_scale = (px_size / 8.5).round().max(1.0) as i32;
    let bmp_y = y + ((px_size - (7 * bmp_scale) as f32) * 0.5).max(0.0).round() as i32;

    for ch in text.chars() {
        if ch == ' ' {
            prev_id = None;
            caret_x += (px_size * 0.34).max(4.0);
            continue;
        }

        if let Some(font) = font_opt
            && font_has_glyph(font, ch)
        {
            let scale = PxScale::from(px_size);
            let scaled = font.as_scaled(scale);
            let gid = font.glyph_id(ch);
            if let Some(prev) = prev_id {
                caret_x += scaled.kern(prev, gid);
            }
            let baseline_y = y as f32 + scaled.ascent();
            let glyph = gid.with_scale_and_position(scale, point(caret_x, baseline_y));
            if let Some(outlined) = font.outline_glyph(glyph) {
                let bounds = outlined.px_bounds();
                outlined.draw(|gx, gy, cov| {
                    if cov > 0.01 {
                        let px = bounds.min.x as i32 + gx as i32;
                        let py = bounds.min.y as i32 + gy as i32;
                        let a = ((color[3] as f32) * cov.clamp(0.0, 1.0)).round() as u8;
                        blend_pixel(img, px, py, [color[0], color[1], color[2], a]);
                    }
                });
            }
            caret_x += scaled.h_advance(gid);
            prev_id = Some(gid);
            continue;
        }

        prev_id = None;
        if let Some(rows) = bitmap_glyph_5x7(ch) {
            draw_bitmap_glyph_5x7(img, caret_x.round() as i32, bmp_y, bmp_scale, color, rows);
            caret_x += (6 * bmp_scale) as f32;
        }
    }
}

fn draw_bitmap_glyph_5x7(
    img: &mut RgbaImage,
    x0: i32,
    y0: i32,
    scale: i32,
    color: [u8; 4],
    rows: [u8; 7],
) {
    for (r_idx, row_bits) in rows.iter().enumerate() {
        for col in 0..5 {
            if (row_bits >> (4 - col)) & 1 == 1 {
                fill_rect(
                    img,
                    x0 + col * scale,
                    y0 + (r_idx as i32) * scale,
                    scale,
                    scale,
                    color,
                );
            }
        }
    }
}

fn bitmap_glyph_5x7(ch: char) -> Option<[u8; 7]> {
    let c = ch.to_ascii_uppercase();
    let rows = match c {
        'A' => [
            0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'B' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110,
        ],
        'C' => [
            0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110,
        ],
        'D' => [
            0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110,
        ],
        'E' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
        ],
        'F' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'G' => [
            0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01111,
        ],
        'H' => [
            0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'I' => [
            0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        'J' => [
            0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100,
        ],
        'K' => [
            0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001,
        ],
        'L' => [
            0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111,
        ],
        'M' => [
            0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001,
        ],
        'N' => [
            0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001,
        ],
        'O' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'P' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'Q' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101,
        ],
        'R' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001,
        ],
        'S' => [
            0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        'T' => [
            0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'U' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'V' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100,
        ],
        'W' => [
            0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001,
        ],
        'X' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001,
        ],
        'Y' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'Z' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111,
        ],
        '0' => [
            0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
        '1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        '2' => [
            0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111,
        ],
        '3' => [
            0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        '4' => [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
        '5' => [
            0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
        ],
        '6' => [
            0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
        ],
        '7' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
        '8' => [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
        '9' => [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
        ],
        '@' => [
            0b01110, 0b10001, 0b10111, 0b10101, 0b10111, 0b10000, 0b01110,
        ],
        ':' => [
            0b00000, 0b00100, 0b00100, 0b00000, 0b00100, 0b00100, 0b00000,
        ],
        '-' => [
            0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000,
        ],
        '_' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b11111,
        ],
        '.' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100,
        ],
        ',' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00100, 0b00100, 0b01000,
        ],
        '/' => [
            0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000,
        ],
        '+' => [
            0b00000, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0b00000,
        ],
        '#' => [
            0b01010, 0b01010, 0b11111, 0b01010, 0b11111, 0b01010, 0b01010,
        ],
        '(' | '[' => [
            0b00110, 0b01000, 0b01000, 0b01000, 0b01000, 0b01000, 0b00110,
        ],
        ')' | ']' => [
            0b01100, 0b00010, 0b00010, 0b00010, 0b00010, 0b00010, 0b01100,
        ],
        '|' => [
            0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        '!' => [
            0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00000, 0b00100,
        ],
        '?' => [
            0b01110, 0b10001, 0b00001, 0b00110, 0b00100, 0b00000, 0b00100,
        ],
        '·' | '*' => [
            0b00000, 0b00000, 0b00100, 0b01110, 0b00100, 0b00000, 0b00000,
        ],
        _ => return None,
    };
    Some(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_all_html_special_characters() {
        assert_eq!(
            escape_html(r#""><script>alert('xss' & 1)</script>"#),
            "&quot;&gt;&lt;script&gt;alert(&#39;xss&#39; &amp; 1)&lt;/script&gt;"
        );
    }

    #[test]
    fn bitmap_fallback_renders_full_1200x630_posters_without_system_font() {
        let site = render_site_poster(None, "像素游戏厅", "Pixel Arcade", "https://arcade.test");
        assert_eq!(site.dimensions(), (1200, 630));

        let room = render_room_poster(
            None,
            &RoomPosterSpec {
                site_title: "像素游戏厅",
                room_code: "AB23CD",
                rom_title: "METAL SLUG X",
                rom_platform: "arcade",
                rom_set_name: "mslugx",
                host_username: "player1",
                allow_play: true,
                has_password: true,
                online_count: 1,
                join_url: "https://arcade.test/join/AB23CD",
                thumbnail: None,
            },
        );
        assert_eq!(room.dimensions(), (1200, 630));
    }
}
