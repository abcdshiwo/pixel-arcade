use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, FromRequest, Multipart, Path, Request, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use bytes::Bytes;
use chrono::{DateTime, SecondsFormat, Utc};
use futures_util::StreamExt;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri, header};
use pa_core::platforms::is_valid_png_magic;
use pa_storage::{BlobStore, StorageError};
use rand::RngCore;
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, QueryBuilder};

use crate::auth;
use crate::error::{AppError, AppResult};
use crate::query::{DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT, escape_ilike_pattern};
use crate::routes::roms_list::{build_search_spec, push_search_predicates_for_alias};
use crate::state::{AppState, AuthenticatedUser, map_sqlx_error};

pub const SRAM_SLOT: i16 = -1;
pub const MIN_STATE_SLOT: i16 = 0;
pub const MAX_STATE_SLOT: i16 = 5;
pub const MAX_THUMBNAIL_BYTES: usize = 2 * 1024 * 1024;
const MULTIPART_OVERHEAD_BYTES: u64 = 1024 * 1024;
const THUMBNAIL_MULTIPART_OVERHEAD_BYTES: u64 = 256 * 1024;
const MAX_MULTIPART_FIELDS: usize = 16;
const MAX_TEXT_FIELD_BYTES: usize = 64;
const MAX_PNG_DIMENSION: u32 = 8192;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveView {
    pub id: i64,
    pub rom_id: i64,
    pub rom_build_id: i64,
    pub build_fingerprint: String,
    pub core_artifact_fingerprint: String,
    pub content_manifest_sha256: String,
    pub slot: i16,
    pub size: i64,
    pub revision: i64,
    pub updated_at: String,
    pub has_thumbnail: bool,
    pub thumbnail_url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MineSaveView {
    pub id: i64,
    pub rom_id: i64,
    pub rom_build_id: i64,
    pub rom_title: String,
    pub platform: String,
    pub version_label: Option<String>,
    pub core_name: String,
    pub core_version: String,
    pub active_build_id: Option<i64>,
    pub is_current_build: bool,
    pub rom_available: bool,
    pub build_fingerprint: String,
    pub core_artifact_fingerprint: String,
    pub content_manifest_sha256: String,
    pub slot: i16,
    pub size: i64,
    pub revision: i64,
    pub updated_at: String,
    pub deleted_at: Option<String>,
    pub has_thumbnail: bool,
    pub thumbnail_url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveSlotView {
    pub id: i64,
    pub rom_id: i64,
    pub rom_build_id: i64,
    pub build_fingerprint: String,
    pub core_artifact_fingerprint: String,
    pub content_manifest_sha256: String,
    pub slot: i16,
    pub size: i64,
    pub revision: i64,
    pub updated_at: String,
    pub deleted_at: Option<String>,
    pub has_thumbnail: bool,
    pub thumbnail_url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SramSummary {
    pub exists: bool,
    pub size: Option<i64>,
    pub revision: Option<i64>,
    pub updated_at: Option<String>,
    pub deleted_at: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct MineSavesResponse {
    saves: Vec<MineSaveView>,
    total: i64,
    page: i64,
    limit: i64,
    has_more: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SlotsResponse {
    slots: Vec<SaveSlotView>,
    sram: SramSummary,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PutThumbnailResponse {
    ok: bool,
    slot: i16,
    revision: i64,
    updated_at: String,
    thumbnail_url: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct DeleteSaveResponse {
    ok: bool,
    revision: i64,
    deleted_at: Option<String>,
}

#[derive(Debug, Clone)]
struct ResolvedBuildIdentity {
    rom_id: i64,
    rom_build_id: i64,
    build_fingerprint: String,
    core_artifact_fingerprint: String,
    content_manifest_sha256: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct ExistingSaveRow {
    id: i64,
    status: i16,
    revision: i64,
    file_path: String,
    file_size: i64,
    thumbnail_path: Option<String>,
    thumbnail_size: i64,
    updated_at: DateTime<Utc>,
    deleted_at: Option<DateTime<Utc>>,
}

#[derive(Debug, sqlx::FromRow)]
struct SlotListRow {
    id: i64,
    rom_id: i64,
    rom_build_id: i64,
    build_fingerprint: String,
    core_artifact_fingerprint: String,
    content_manifest_sha256: String,
    slot: i16,
    file_size: i64,
    revision: i64,
    status: i16,
    thumbnail_path: Option<String>,
    updated_at: DateTime<Utc>,
    deleted_at: Option<DateTime<Utc>>,
    thumbnail_updated_at: Option<DateTime<Utc>>,
}

struct CommittedSaveWrite {
    id: i64,
    saved_size: i64,
    revision: i64,
    updated_at: DateTime<Utc>,
    thumbnail_updated_at: Option<DateTime<Utc>>,
    old_file_path: Option<String>,
    old_thumb_path: Option<String>,
}

struct CommittedThumbWrite {
    revision: i64,
    updated_at: DateTime<Utc>,
    thumb_updated_at: DateTime<Utc>,
    old_thumb_path: Option<String>,
}

#[derive(Debug, sqlx::FromRow)]
struct MineSaveRow {
    id: i64,
    rom_id: i64,
    rom_build_id: i64,
    rom_title: String,
    rom_platform: String,
    rom_version_label: Option<String>,
    rom_active_build_id: Option<i64>,
    rom_status: i16,
    rom_is_public: bool,
    rom_owner_id: i64,
    core_name: String,
    core_display_version: String,
    build_fingerprint: String,
    core_artifact_fingerprint: String,
    content_manifest_sha256: String,
    slot: i16,
    file_size: i64,
    revision: i64,
    updated_at: DateTime<Utc>,
    deleted_at: Option<DateTime<Utc>>,
    thumbnail_path: Option<String>,
    thumbnail_updated_at: Option<DateTime<Utc>>,
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/saves/mine", get(list_my_saves))
        .route("/api/saves/{romId}/slots", get(list_rom_slots))
        .route(
            "/api/saves/{romId}/thumbnail",
            get(get_slot_thumbnail)
                .put(put_slot_thumbnail)
                .post(put_slot_thumbnail)
                .layer(DefaultBodyLimit::max(
                    MAX_THUMBNAIL_BYTES + THUMBNAIL_MULTIPART_OVERHEAD_BYTES as usize,
                )),
        )
        .route(
            "/api/saves/{romId}",
            get(get_save_data)
                .post(post_save_data)
                .delete(delete_save_slot),
        )
}

pub fn parse_save_slot(raw: Option<&str>, allow_sram: bool) -> AppResult<i16> {
    let Some(raw_str) = raw else {
        return Ok(0);
    };
    if raw_str.is_empty() {
        return Ok(0);
    }
    let trimmed = raw_str.trim();
    let is_neg = trimmed.starts_with('-');
    let digits = trimmed.strip_prefix('-').unwrap_or(trimmed);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AppError::BadRequest("无效的存档槽位".into()));
    }
    let parsed = trimmed
        .parse::<i16>()
        .map_err(|_| AppError::BadRequest("无效的存档槽位".into()))?;
    if is_neg && parsed == 0 {
        return Err(AppError::BadRequest("无效的存档槽位".into()));
    }
    let min_slot = if allow_sram {
        SRAM_SLOT
    } else {
        MIN_STATE_SLOT
    };
    if !(min_slot..=MAX_STATE_SLOT).contains(&parsed) {
        return Err(AppError::BadRequest("无效的存档槽位".into()));
    }
    Ok(parsed)
}

pub fn parse_build_id(raw: Option<&str>) -> AppResult<i64> {
    let trimmed = raw
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| AppError::BadRequest("缺少有效的游戏版本信息".into()))?;
    trimmed
        .parse::<i64>()
        .ok()
        .filter(|&v| v > 0)
        .ok_or_else(|| AppError::BadRequest("缺少有效的游戏版本信息".into()))
}

fn parse_rom_id(raw: &str) -> AppResult<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AppError::NotFound("ROM 不存在".into()));
    }
    trimmed
        .parse::<i64>()
        .ok()
        .filter(|&v| v > 0)
        .ok_or_else(|| AppError::NotFound("ROM 不存在".into()))
}

fn parse_base_revision(raw: Option<&str>) -> AppResult<Option<i64>> {
    let Some(s) = raw else {
        return Ok(None);
    };
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AppError::BadRequest("无效的存档版本号".into()));
    }
    let parsed = trimmed
        .parse::<i64>()
        .map_err(|_| AppError::BadRequest("无效的存档版本号".into()))?;
    Ok(Some(parsed))
}

fn parse_force_flag(raw: Option<&str>) -> bool {
    raw.map(str::trim)
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

fn parse_pagination(uri: &Uri) -> AppResult<(i64, i64)> {
    let page = match query_param(uri, "page") {
        None => 1,
        Some(raw) if raw.trim().is_empty() => 1,
        Some(raw) => {
            let t = raw.trim();
            if !t.bytes().all(|b| b.is_ascii_digit()) {
                return Err(AppError::BadRequest("无效的页码".into()));
            }
            t.parse::<i64>()
                .map_err(|_| AppError::BadRequest("无效的页码".into()))?
                .max(1)
        }
    };
    let limit = match query_param(uri, "limit") {
        None => DEFAULT_PAGE_LIMIT,
        Some(raw) if raw.trim().is_empty() => DEFAULT_PAGE_LIMIT,
        Some(raw) => {
            let t = raw.trim();
            if !t.bytes().all(|b| b.is_ascii_digit()) {
                return Err(AppError::BadRequest("无效的分页大小".into()));
            }
            t.parse::<i64>()
                .map_err(|_| AppError::BadRequest("无效的分页大小".into()))?
                .clamp(1, MAX_PAGE_LIMIT)
        }
    };
    Ok((page, limit))
}

fn parse_optional_positive_id(raw: Option<&str>, err_msg: &str) -> AppResult<Option<i64>> {
    let Some(s) = raw else {
        return Ok(None);
    };
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AppError::BadRequest(err_msg.into()));
    }
    let parsed = trimmed
        .parse::<i64>()
        .ok()
        .filter(|&v| v > 0)
        .ok_or_else(|| AppError::BadRequest(err_msg.into()))?;
    Ok(Some(parsed))
}

fn is_valid_png_payload(bytes: &[u8]) -> bool {
    if !is_valid_png_magic(bytes) || bytes.len() < 33 {
        return false;
    }
    // First chunk must be IHDR with exact length 13
    let ihdr_len = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if ihdr_len != 13 || &bytes[12..16] != b"IHDR" {
        return false;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    let color_type = bytes[25];
    if width == 0
        || height == 0
        || width > MAX_PNG_DIMENSION
        || height > MAX_PNG_DIMENSION
        || !matches!(color_type, 0 | 2 | 3 | 4 | 6)
    {
        return false;
    }

    // Walk chunk framing to verify IEND termination without trailing garbage
    let mut offset: usize = 8;
    let mut saw_iend = false;
    while offset.checked_add(12).is_some_and(|end| end <= bytes.len()) {
        let len = u32::from_be_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as usize;
        let chunk_type = &bytes[offset + 4..offset + 8];
        let Some(next) = offset.checked_add(12).and_then(|v| v.checked_add(len)) else {
            return false;
        };
        if next > bytes.len() {
            return false;
        }
        if chunk_type == b"IEND" {
            if len != 0 || next != bytes.len() {
                return false;
            }
            saw_iend = true;
            break;
        }
        offset = next;
    }
    saw_iend
}

fn query_param(uri: &Uri, key: &str) -> Option<String> {
    let query = uri.query()?;
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

fn format_iso_millis(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn build_thumbnail_url(rom_id: i64, build_id: i64, slot: i16, ts: DateTime<Utc>) -> String {
    let v = ts.timestamp_millis();
    format!("/api/saves/{rom_id}/thumbnail?buildId={build_id}&slot={slot}&v={v}")
}

fn random_hex_nonce() -> String {
    let mut buf = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut buf);
    hex::encode(buf)
}

fn new_save_data_key(user_id: i64, build_fingerprint: &str, slot: i16) -> String {
    let ts_ms = Utc::now().timestamp_millis();
    let nonce = random_hex_nonce();
    let file_name = if slot == SRAM_SLOT {
        format!("sram-{ts_ms}-{nonce}.sav")
    } else {
        format!("slot-{slot}-{ts_ms}-{nonce}.state")
    };
    format!("saves/{user_id}/{build_fingerprint}/{file_name}")
}

fn new_save_thumbnail_key(user_id: i64, build_fingerprint: &str, slot: i16) -> Option<String> {
    if slot < MIN_STATE_SLOT {
        None
    } else {
        let ts_ms = Utc::now().timestamp_millis();
        let nonce = random_hex_nonce();
        Some(format!(
            "saves/{user_id}/{build_fingerprint}/slot-{slot}-{ts_ms}-{nonce}.png"
        ))
    }
}

fn user_quota_advisory_lock_key(user_id: i64) -> i64 {
    let mut hasher = Sha256::new();
    hasher.update(b"pa_save_user_quota_v1:");
    hasher.update(user_id.to_be_bytes());
    let digest = hasher.finalize();
    let mut buf = [0u8; 8];
    buf.copy_from_slice(&digest[..8]);
    i64::from_be_bytes(buf)
}

fn slot_advisory_lock_key(user_id: i64, build_fingerprint: &str, slot: i16) -> i64 {
    let mut hasher = Sha256::new();
    hasher.update(b"pa_save_slot_v1:");
    hasher.update(user_id.to_be_bytes());
    hasher.update(b":");
    hasher.update(build_fingerprint.as_bytes());
    hasher.update(b":");
    hasher.update(slot.to_be_bytes());
    let digest = hasher.finalize();
    let mut buf = [0u8; 8];
    buf.copy_from_slice(&digest[..8]);
    i64::from_be_bytes(buf)
}

fn check_save_rate_limit(state: &AppState, user_id: i64) -> AppResult<()> {
    let key = format!("save:{user_id}");
    if let Err(retry_after_secs) = state.inner.save_limiter.check(&key) {
        return Err(AppError::RateLimited { retry_after_secs });
    }
    Ok(())
}

fn check_content_length_limit(
    headers: &HeaderMap,
    max_bytes: u64,
    too_large_msg: impl FnOnce() -> String,
) -> AppResult<()> {
    if let Some(val) = headers.get(header::CONTENT_LENGTH)
        && let Ok(s) = val.to_str()
        && let Ok(len) = s.trim().parse::<u64>()
        && len > max_bytes
    {
        return Err(AppError::PayloadTooLarge(too_large_msg()));
    }
    Ok(())
}

fn save_conflict_response(
    revision: i64,
    updated_at: DateTime<Utc>,
    size: i64,
    deleted_at: Option<DateTime<Utc>>,
) -> Response {
    let msg = if deleted_at.is_some() {
        "该槽位已在其他设备删除，请确认是否覆盖"
    } else {
        "云端存档已更新，请先确认要保留哪一份"
    };
    (
        StatusCode::CONFLICT,
        Json(json!({
            "error": msg,
            "code": "save_conflict",
            "current": {
                "revision": revision,
                "updatedAt": format_iso_millis(updated_at),
                "size": size,
                "deletedAt": deleted_at.map(format_iso_millis),
            }
        })),
    )
        .into_response()
}

fn save_quota_exceeded_error(limit_bytes: i64) -> AppError {
    let mb = (limit_bytes as f64 / 1_048_576.0).round().max(1.0) as u64;
    AppError::PayloadTooLarge(format!("云存档空间已达上限（{mb}MB），请先删除部分旧存档"))
}

fn format_state_too_large(max_state_bytes: u64) -> String {
    let mb = (max_state_bytes as f64 / 1_048_576.0).round().max(1.0) as u64;
    format!("存档超过 {mb}MB")
}

async fn resolve_build_identity_inner(
    pool: &PgPool,
    rom_id: i64,
    build_id: i64,
    user: &AuthenticatedUser,
    allow_own_existing_save: bool,
) -> AppResult<ResolvedBuildIdentity> {
    let rom_row: Option<(i64, bool, i16)> =
        sqlx::query_as("SELECT user_id, is_public, status FROM roms WHERE id = $1")
            .bind(rom_id)
            .fetch_optional(pool)
            .await
            .map_err(map_sqlx_error)?;

    let Some((rom_owner_id, is_public, rom_status)) = rom_row else {
        return Err(AppError::NotFound("ROM 不存在".into()));
    };

    let normal_access =
        rom_status == 1 && (rom_owner_id == user.id || is_public || user.role == "admin");

    if !normal_access {
        let has_own_save = if allow_own_existing_save {
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(
                    SELECT 1 FROM save_states
                    WHERE user_id = $1 AND rom_id = $2 AND rom_build_id = $3
                )",
            )
            .bind(user.id)
            .bind(rom_id)
            .bind(build_id)
            .fetch_one(pool)
            .await
            .map_err(map_sqlx_error)?
        } else {
            false
        };

        if !has_own_save {
            if rom_status != 1 {
                return Err(AppError::NotFound("ROM 不存在".into()));
            }
            return Err(AppError::Forbidden("无权为该 ROM 存档".into()));
        }
    }

    let build_row: Option<(i64, i64, i64, String, String)> = sqlx::query_as(
        "SELECT id, rom_id, core_artifact_id, build_fingerprint, content_manifest_sha256
         FROM rom_builds
         WHERE id = $1",
    )
    .bind(build_id)
    .fetch_optional(pool)
    .await
    .map_err(map_sqlx_error)?;

    let Some((
        resolved_build_id,
        build_rom_id,
        core_artifact_id,
        build_fingerprint,
        content_manifest_sha256,
    )) = build_row
    else {
        return Err(AppError::Conflict("构建与 ROM 不匹配".into()));
    };

    if build_rom_id != rom_id {
        return Err(AppError::Conflict("构建与 ROM 不匹配".into()));
    }

    let core_row: Option<(String,)> =
        sqlx::query_as("SELECT artifact_fingerprint FROM core_artifacts WHERE id = $1")
            .bind(core_artifact_id)
            .fetch_optional(pool)
            .await
            .map_err(map_sqlx_error)?;

    let Some((core_artifact_fingerprint,)) = core_row else {
        return Err(AppError::Conflict("构建核心不存在".into()));
    };

    Ok(ResolvedBuildIdentity {
        rom_id,
        rom_build_id: resolved_build_id,
        build_fingerprint: build_fingerprint.trim().to_string(),
        core_artifact_fingerprint: core_artifact_fingerprint.trim().to_string(),
        content_manifest_sha256: content_manifest_sha256.trim().to_string(),
    })
}

async fn resolve_build_identity_for_write(
    pool: &PgPool,
    rom_id: i64,
    build_id: i64,
    user: &AuthenticatedUser,
) -> AppResult<ResolvedBuildIdentity> {
    resolve_build_identity_inner(pool, rom_id, build_id, user, false).await
}

async fn resolve_build_identity_for_own_save(
    pool: &PgPool,
    rom_id: i64,
    build_id: i64,
    user: &AuthenticatedUser,
) -> AppResult<ResolvedBuildIdentity> {
    resolve_build_identity_inner(pool, rom_id, build_id, user, true).await
}

async fn collect_body_bounded(
    body: Body,
    max_bytes: usize,
    too_large_msg: impl FnOnce() -> String,
) -> AppResult<Bytes> {
    let mut stream = body.into_data_stream();
    let mut buf = Vec::new();
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|e| {
            tracing::warn!(error = %e, "failed reading save request body");
            AppError::BadRequest("读取请求数据失败，请重试".into())
        })?;
        if chunk.is_empty() {
            continue;
        }
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(AppError::PayloadTooLarge(too_large_msg()));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(buf))
}

async fn put_keyed_bytes_resilient(
    blob_store: &dyn BlobStore,
    key: &str,
    bytes: Bytes,
    content_type: Option<&str>,
) -> AppResult<u64> {
    let mut last_err = None;
    for attempt in 0..5 {
        match blob_store
            .put_keyed_bytes(key, bytes.clone(), content_type)
            .await
        {
            Ok(size) => return Ok(size),
            Err(StorageError::Io(e))
                if attempt < 4
                    && matches!(
                        e.kind(),
                        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::Other
                    ) =>
            {
                last_err = Some(StorageError::Io(e));
                tokio::time::sleep(std::time::Duration::from_millis(5 * (attempt + 1))).await;
            }
            Err(e) => return Err(AppError::from(e)),
        }
    }
    Err(AppError::from(last_err.expect("retry loop captured error")))
}

async fn delete_key_best_effort(blob_store: &dyn BlobStore, key: &str) {
    if key.is_empty() {
        return;
    }
    for attempt in 0..5 {
        match blob_store.delete_key(key).await {
            Ok(()) => return,
            Err(StorageError::Io(e))
                if attempt < 4
                    && matches!(
                        e.kind(),
                        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::Other
                    ) =>
            {
                tokio::time::sleep(std::time::Duration::from_millis(5 * (attempt + 1))).await;
            }
            Err(e) => {
                tracing::warn!(key, error = %e, "best-effort save blob cleanup failed");
                return;
            }
        }
    }
}

async fn fetch_existing_save<'e, E>(
    executor: E,
    user_id: i64,
    rom_build_id: i64,
    slot: i16,
) -> AppResult<Option<ExistingSaveRow>>
where
    E: sqlx::PgExecutor<'e>,
{
    sqlx::query_as::<_, ExistingSaveRow>(
        "SELECT id, status, revision, file_path, file_size, thumbnail_path,
                thumbnail_size, updated_at, deleted_at
         FROM save_states
         WHERE user_id = $1 AND rom_build_id = $2 AND slot = $3",
    )
    .bind(user_id)
    .bind(rom_build_id)
    .bind(slot)
    .fetch_optional(executor)
    .await
    .map_err(map_sqlx_error)
}

async fn fetch_user_active_save_bytes<'e, E>(executor: E, user_id: i64) -> AppResult<i64>
where
    E: sqlx::PgExecutor<'e>,
{
    sqlx::query_scalar::<_, i64>(
        "SELECT COALESCE(SUM(file_size + thumbnail_size), 0)::BIGINT
         FROM save_states
         WHERE user_id = $1 AND status = 1",
    )
    .bind(user_id)
    .fetch_one(executor)
    .await
    .map_err(map_sqlx_error)
}

fn effective_save_quota_limit(state: &AppState, user: &AuthenticatedUser) -> Option<i64> {
    if user.role == "admin" {
        return None;
    }
    let cfg_limit = state.config().max_user_save_quota_bytes;
    if cfg_limit > 0 { Some(cfg_limit) } else { None }
}

fn check_save_quota_projection(
    limit: Option<i64>,
    current_total: i64,
    old_active_bytes: i64,
    new_bytes: i64,
) -> AppResult<()> {
    if let Some(limit_bytes) = limit {
        let base = current_total.saturating_sub(old_active_bytes).max(0);
        let projected = base.saturating_add(new_bytes);
        if projected > limit_bytes {
            return Err(save_quota_exceeded_error(limit_bytes));
        }
    }
    Ok(())
}

async fn list_my_saves(
    State(state): State<AppState>,
    uri: Uri,
    headers: HeaderMap,
) -> AppResult<Json<MineSavesResponse>> {
    let me = auth::require_user(&state, &headers).await?;
    let (page, limit) = parse_pagination(&uri)?;
    let offset = (page - 1).saturating_mul(limit);

    let rom_id_filter =
        parse_optional_positive_id(query_param(&uri, "romId").as_deref(), "无效的 romId")?;
    let platform_filter = query_param(&uri, "platform")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let raw_q = query_param(&uri, "q")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let q_filter = raw_q
        .as_deref()
        .map(|s| format!("%{}%", escape_ilike_pattern(s)));
    let search_spec = build_search_spec(raw_q.as_deref());

    let push_save_filters = |qb: &mut QueryBuilder<'_, Postgres>| {
        qb.push(" WHERE s.user_id = ");
        qb.push_bind(me.id);
        qb.push(" AND s.status = 1 AND s.slot >= 0");
        if let Some(rid) = rom_id_filter {
            qb.push(" AND s.rom_id = ");
            qb.push_bind(rid);
        }
        if let Some(ref plat) = platform_filter {
            qb.push(" AND LOWER(r.platform) = ");
            qb.push_bind(plat.clone());
        }
        if let Some(ref pat) = q_filter {
            qb.push(" AND (r.title ILIKE ");
            qb.push_bind(pat.clone());
            qb.push(" ESCAPE '\\'");
            if !search_spec.is_empty() {
                qb.push(" OR (TRUE");
                push_search_predicates_for_alias(qb, "r", &search_spec);
                qb.push(")");
            }
            qb.push(")");
        }
    };

    let mut count_qb = QueryBuilder::<Postgres>::new(
        "SELECT COUNT(*)::BIGINT
         FROM save_states s
         INNER JOIN roms r ON r.id = s.rom_id",
    );
    push_save_filters(&mut count_qb);
    let total: i64 = count_qb
        .build_query_scalar()
        .fetch_one(state.pool())
        .await
        .map_err(map_sqlx_error)?;

    let mut rows_qb = QueryBuilder::<Postgres>::new(
        "SELECT s.id, s.rom_id, s.rom_build_id,
                r.title AS rom_title,
                r.platform AS rom_platform,
                r.version_label AS rom_version_label,
                r.active_build_id AS rom_active_build_id,
                r.status AS rom_status,
                r.is_public AS rom_is_public,
                r.user_id AS rom_owner_id,
                ca.core_name AS core_name,
                ca.display_version AS core_display_version,
                s.build_fingerprint, s.core_artifact_fingerprint,
                s.content_manifest_sha256, s.slot, s.file_size,
                s.revision, s.updated_at, s.deleted_at,
                s.thumbnail_path, s.thumbnail_updated_at
         FROM save_states s
         INNER JOIN roms r ON r.id = s.rom_id
         INNER JOIN rom_builds rb ON rb.id = s.rom_build_id
         INNER JOIN core_artifacts ca ON ca.id = rb.core_artifact_id",
    );
    push_save_filters(&mut rows_qb);
    rows_qb.push(" ORDER BY s.updated_at DESC, s.id DESC LIMIT ");
    rows_qb.push_bind(limit);
    rows_qb.push(" OFFSET ");
    rows_qb.push_bind(offset);
    let rows: Vec<MineSaveRow> = rows_qb
        .build_query_as()
        .fetch_all(state.pool())
        .await
        .map_err(map_sqlx_error)?;

    let saves: Vec<MineSaveView> = rows
        .into_iter()
        .map(|row| {
            let has_thumbnail = row.thumbnail_path.as_deref().is_some_and(|s| !s.is_empty());
            let thumb_ts = row.thumbnail_updated_at.unwrap_or(row.updated_at);
            let thumbnail_url = has_thumbnail
                .then(|| build_thumbnail_url(row.rom_id, row.rom_build_id, row.slot, thumb_ts));
            let is_current_build = row.rom_active_build_id == Some(row.rom_build_id);
            let rom_available = row.rom_status == 1
                && (row.rom_is_public || row.rom_owner_id == me.id || me.role == "admin");

            MineSaveView {
                id: row.id,
                rom_id: row.rom_id,
                rom_build_id: row.rom_build_id,
                rom_title: row.rom_title,
                platform: row.rom_platform,
                version_label: row.rom_version_label,
                core_name: row.core_name,
                core_version: row.core_display_version,
                active_build_id: row.rom_active_build_id,
                is_current_build,
                rom_available,
                build_fingerprint: row.build_fingerprint.trim().to_string(),
                core_artifact_fingerprint: row.core_artifact_fingerprint.trim().to_string(),
                content_manifest_sha256: row.content_manifest_sha256.trim().to_string(),
                slot: row.slot,
                size: row.file_size,
                revision: row.revision,
                updated_at: format_iso_millis(row.updated_at),
                deleted_at: row.deleted_at.map(format_iso_millis),
                has_thumbnail,
                thumbnail_url,
            }
        })
        .collect();

    let has_more = offset.saturating_add(saves.len() as i64) < total;

    Ok(Json(MineSavesResponse {
        saves,
        total,
        page,
        limit,
        has_more,
    }))
}

async fn list_rom_slots(
    State(state): State<AppState>,
    Path(raw_rom_id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> AppResult<Json<SlotsResponse>> {
    let me = auth::require_user(&state, &headers).await?;
    let build_id = parse_build_id(query_param(&uri, "buildId").as_deref())?;
    let rom_id = parse_rom_id(&raw_rom_id)?;
    let _identity =
        resolve_build_identity_for_own_save(state.pool(), rom_id, build_id, &me).await?;

    let rows: Vec<SlotListRow> = sqlx::query_as(
        "SELECT id, rom_id, rom_build_id, build_fingerprint, core_artifact_fingerprint,
                content_manifest_sha256, slot, file_size, revision, status,
                thumbnail_path, updated_at, deleted_at, thumbnail_updated_at
         FROM save_states
         WHERE user_id = $1 AND rom_build_id = $2
         ORDER BY slot ASC",
    )
    .bind(me.id)
    .bind(build_id)
    .fetch_all(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let mut sram = SramSummary {
        exists: false,
        size: None,
        revision: None,
        updated_at: None,
        deleted_at: None,
    };
    let mut slots = Vec::new();

    for row in rows {
        let is_active = row.status == 1;
        let effective_deleted_at = if is_active {
            None
        } else {
            row.deleted_at.or(Some(row.updated_at))
        };

        if row.slot == SRAM_SLOT {
            sram = if is_active {
                SramSummary {
                    exists: true,
                    size: Some(row.file_size),
                    revision: Some(row.revision),
                    updated_at: Some(format_iso_millis(row.updated_at)),
                    deleted_at: None,
                }
            } else {
                SramSummary {
                    exists: false,
                    size: None,
                    revision: Some(row.revision),
                    updated_at: Some(format_iso_millis(row.updated_at)),
                    deleted_at: effective_deleted_at.map(format_iso_millis),
                }
            };
        } else if (MIN_STATE_SLOT..=MAX_STATE_SLOT).contains(&row.slot) {
            let has_thumbnail =
                is_active && row.thumbnail_path.as_deref().is_some_and(|s| !s.is_empty());
            let thumb_ts = row.thumbnail_updated_at.unwrap_or(row.updated_at);
            let thumbnail_url =
                has_thumbnail.then(|| build_thumbnail_url(rom_id, build_id, row.slot, thumb_ts));

            slots.push(SaveSlotView {
                id: row.id,
                rom_id: row.rom_id,
                rom_build_id: row.rom_build_id,
                build_fingerprint: row.build_fingerprint.trim().to_string(),
                core_artifact_fingerprint: row.core_artifact_fingerprint.trim().to_string(),
                content_manifest_sha256: row.content_manifest_sha256.trim().to_string(),
                slot: row.slot,
                size: if is_active { row.file_size } else { 0 },
                revision: row.revision,
                updated_at: format_iso_millis(row.updated_at),
                deleted_at: effective_deleted_at.map(format_iso_millis),
                has_thumbnail,
                thumbnail_url,
            });
        }
    }

    Ok(Json(SlotsResponse { slots, sram }))
}

fn is_multipart_content_type(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("multipart/form-data"))
}

struct ParsedSaveUpload {
    build_id_override: Option<String>,
    slot_override: Option<String>,
    base_revision_override: Option<String>,
    force_override: Option<String>,
    state_bytes: Bytes,
    thumbnail_bytes: Option<Bytes>,
}

async fn read_field_bounded(
    field: &mut axum::extract::multipart::Field<'_>,
    field_limit: usize,
    total_read: &mut u64,
    total_limit: u64,
    field_too_large_msg: impl FnOnce() -> String,
    total_too_large_msg: impl FnOnce() -> String,
) -> AppResult<Vec<u8>> {
    let mut buf = Vec::new();
    let mut too_large_fn = Some(field_too_large_msg);
    let mut total_too_large_fn = Some(total_too_large_msg);
    while let Some(chunk) = field.chunk().await.map_err(|e| {
        tracing::warn!(error = %e, "failed reading save upload field");
        AppError::BadRequest("读取上传数据失败，请重试".into())
    })? {
        let chunk_len = chunk.len() as u64;
        *total_read = total_read.saturating_add(chunk_len);
        if *total_read > total_limit {
            return Err(AppError::PayloadTooLarge(total_too_large_fn
                .take()
                .unwrap()()));
        }
        if buf.len().saturating_add(chunk.len()) > field_limit {
            return Err(AppError::PayloadTooLarge(too_large_fn.take().unwrap()()));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

async fn read_text_field_bounded(
    field: &mut axum::extract::multipart::Field<'_>,
    max_len: usize,
    total_read: &mut u64,
    total_limit: u64,
) -> AppResult<String> {
    let bytes = read_field_bounded(
        field,
        max_len,
        total_read,
        total_limit,
        || "表单字段过长".into(),
        || "上传请求体过大".into(),
    )
    .await?;
    String::from_utf8(bytes).map_err(|_| AppError::BadRequest("表单字段编码无效".into()))
}

async fn read_save_upload_payload(
    state: &AppState,
    req: Request,
    max_state_bytes: u64,
) -> AppResult<ParsedSaveUpload> {
    let max_usize = usize::try_from(max_state_bytes).unwrap_or(usize::MAX - 1);
    let state_too_large = || format_state_too_large(max_state_bytes);
    let total_limit = max_state_bytes
        .saturating_add(MAX_THUMBNAIL_BYTES as u64)
        .saturating_add(MULTIPART_OVERHEAD_BYTES);

    if is_multipart_content_type(req.headers()) {
        check_content_length_limit(req.headers(), total_limit, || {
            "上传请求体超过允许上限".into()
        })?;

        let mut multipart = Multipart::from_request(req, state).await.map_err(|e| {
            tracing::warn!(error = %e, "invalid save multipart request");
            AppError::BadRequest("无效的上传请求，请重试".into())
        })?;

        let mut build_id_override = None;
        let mut slot_override = None;
        let mut base_revision_override = None;
        let mut force_override = None;
        let mut state_bytes: Option<Bytes> = None;
        let mut thumbnail_bytes: Option<Bytes> = None;
        let mut total_read: u64 = 0;
        let mut field_count: usize = 0;

        while let Some(mut field) = multipart.next_field().await.map_err(|e| {
            tracing::warn!(error = %e, "failed reading save upload field");
            AppError::BadRequest("读取上传数据失败，请重试".into())
        })? {
            field_count += 1;
            if field_count > MAX_MULTIPART_FIELDS {
                return Err(AppError::BadRequest("上传字段数量过多".into()));
            }
            match field.name().unwrap_or_default() {
                "file" | "state" => {
                    if state_bytes.is_some() {
                        return Err(AppError::BadRequest("重复的存档字段".into()));
                    }
                    let buf = read_field_bounded(
                        &mut field,
                        max_usize,
                        &mut total_read,
                        total_limit,
                        state_too_large,
                        || "上传请求体超过允许上限".into(),
                    )
                    .await?;
                    state_bytes = Some(Bytes::from(buf));
                }
                "thumbnail" => {
                    if thumbnail_bytes.is_some() {
                        return Err(AppError::BadRequest("重复的缩略图字段".into()));
                    }
                    let buf = read_field_bounded(
                        &mut field,
                        MAX_THUMBNAIL_BYTES,
                        &mut total_read,
                        total_limit,
                        || "缩略图超过 2MB 上限".into(),
                        || "上传请求体超过允许上限".into(),
                    )
                    .await?;
                    if !buf.is_empty() {
                        thumbnail_bytes = Some(Bytes::from(buf));
                    }
                }
                "buildId" => {
                    if build_id_override.is_some() {
                        return Err(AppError::BadRequest("重复的游戏版本信息".into()));
                    }
                    build_id_override = Some(
                        read_text_field_bounded(
                            &mut field,
                            MAX_TEXT_FIELD_BYTES,
                            &mut total_read,
                            total_limit,
                        )
                        .await?,
                    );
                }
                "slot" => {
                    if slot_override.is_some() {
                        return Err(AppError::BadRequest("重复的存档槽位信息".into()));
                    }
                    slot_override = Some(
                        read_text_field_bounded(&mut field, 16, &mut total_read, total_limit)
                            .await?,
                    );
                }
                "baseRevision" => {
                    if base_revision_override.is_some() {
                        return Err(AppError::BadRequest("重复的存档版本号".into()));
                    }
                    base_revision_override = Some(
                        read_text_field_bounded(&mut field, 32, &mut total_read, total_limit)
                            .await?,
                    );
                }
                "force" => {
                    if force_override.is_some() {
                        return Err(AppError::BadRequest("重复的覆盖选项".into()));
                    }
                    force_override = Some(
                        read_text_field_bounded(&mut field, 16, &mut total_read, total_limit)
                            .await?,
                    );
                }
                _ => {
                    return Err(AppError::BadRequest("不支持的上传字段".into()));
                }
            }
        }

        Ok(ParsedSaveUpload {
            build_id_override,
            slot_override,
            base_revision_override,
            force_override,
            state_bytes: state_bytes.unwrap_or_default(),
            thumbnail_bytes,
        })
    } else {
        check_content_length_limit(req.headers(), max_state_bytes, state_too_large)?;
        let bytes = collect_body_bounded(req.into_body(), max_usize, state_too_large).await?;
        Ok(ParsedSaveUpload {
            build_id_override: None,
            slot_override: None,
            base_revision_override: None,
            force_override: None,
            state_bytes: bytes,
            thumbnail_bytes: None,
        })
    }
}

async fn read_slot_thumbnail_payload(state: &AppState, req: Request) -> AppResult<Bytes> {
    let total_limit =
        (MAX_THUMBNAIL_BYTES as u64).saturating_add(THUMBNAIL_MULTIPART_OVERHEAD_BYTES);
    if is_multipart_content_type(req.headers()) {
        check_content_length_limit(req.headers(), total_limit, || "缩略图超过 2MB 上限".into())?;
        let mut multipart = Multipart::from_request(req, state).await.map_err(|e| {
            tracing::warn!(error = %e, "invalid save multipart request");
            AppError::BadRequest("无效的上传请求，请重试".into())
        })?;
        let mut total_read: u64 = 0;
        let mut field_count: usize = 0;
        let mut thumb: Option<Bytes> = None;

        while let Some(mut field) = multipart.next_field().await.map_err(|e| {
            tracing::warn!(error = %e, "failed reading save upload field");
            AppError::BadRequest("读取上传数据失败，请重试".into())
        })? {
            field_count += 1;
            if field_count > 4 {
                return Err(AppError::BadRequest("上传字段数量过多".into()));
            }
            match field.name().unwrap_or_default() {
                "file" | "thumbnail" => {
                    if thumb.is_some() {
                        return Err(AppError::BadRequest("重复的缩略图字段".into()));
                    }
                    let buf = read_field_bounded(
                        &mut field,
                        MAX_THUMBNAIL_BYTES,
                        &mut total_read,
                        total_limit,
                        || "缩略图超过 2MB 上限".into(),
                        || "缩略图超过 2MB 上限".into(),
                    )
                    .await?;
                    thumb = Some(Bytes::from(buf));
                }
                _ => {
                    return Err(AppError::BadRequest("不支持的上传字段".into()));
                }
            }
        }
        Ok(thumb.unwrap_or_default())
    } else {
        check_content_length_limit(req.headers(), MAX_THUMBNAIL_BYTES as u64, || {
            "缩略图超过 2MB 上限".into()
        })?;
        collect_body_bounded(req.into_body(), MAX_THUMBNAIL_BYTES, || {
            "缩略图超过 2MB 上限".into()
        })
        .await
    }
}

async fn post_save_data(
    State(state): State<AppState>,
    Path(raw_rom_id): Path<String>,
    req: Request,
) -> Response {
    match post_save_data_inner(state, raw_rom_id, req).await {
        Ok(resp) => resp,
        Err(err) => err.into_response(),
    }
}

async fn post_save_data_inner(
    state: AppState,
    raw_rom_id: String,
    req: Request,
) -> AppResult<Response> {
    // 1. Auth & rate limit BEFORE reading any request body bytes
    let me = auth::require_user(&state, req.headers()).await?;
    check_save_rate_limit(&state, me.id)?;

    // 2. Validate path & query params BEFORE reading any request body bytes
    let rom_id = parse_rom_id(&raw_rom_id)?;
    let uri = req.uri().clone();
    let q_build_id = query_param(&uri, "buildId");
    let q_slot = query_param(&uri, "slot");
    let q_base_revision = query_param(&uri, "baseRevision");
    let q_force = query_param(&uri, "force");

    let is_mp = is_multipart_content_type(req.headers());
    if !is_mp && q_build_id.is_none() {
        return Err(AppError::BadRequest("缺少有效的游戏版本信息".into()));
    }
    let pre_build_id = match q_build_id.as_deref() {
        Some(raw) => Some(parse_build_id(Some(raw))?),
        None => None,
    };
    let pre_slot = match q_slot.as_deref() {
        Some(raw) => Some(parse_save_slot(Some(raw), true)?),
        None => None,
    };
    let pre_base_rev = parse_base_revision(q_base_revision.as_deref())?;
    let pre_force = parse_force_flag(q_force.as_deref());

    let pre_identity = match pre_build_id {
        Some(bid) => Some(resolve_build_identity_for_write(state.pool(), rom_id, bid, &me).await?),
        None => None,
    };

    // 3. Stream & validate bounded request payload
    let max_state_bytes = state.config().max_state_bytes;
    let parsed_upload = read_save_upload_payload(&state, req, max_state_bytes).await?;

    let build_id = match pre_build_id {
        Some(bid) => bid,
        None => parse_build_id(parsed_upload.build_id_override.as_deref())?,
    };
    let slot = match pre_slot {
        Some(s) => s,
        None => parse_save_slot(parsed_upload.slot_override.as_deref(), true)?,
    };
    let base_revision = match pre_base_rev {
        Some(r) => Some(r),
        None => parse_base_revision(parsed_upload.base_revision_override.as_deref())?,
    };
    let force = pre_force || parse_force_flag(parsed_upload.force_override.as_deref());

    let identity = match pre_identity {
        Some(id) => id,
        None => resolve_build_identity_for_write(state.pool(), rom_id, build_id, &me).await?,
    };

    let bytes = parsed_upload.state_bytes;
    if bytes.is_empty() {
        return Err(AppError::BadRequest("空存档".into()));
    }
    if let Some(ref thumb_bytes) = parsed_upload.thumbnail_bytes {
        if slot < MIN_STATE_SLOT {
            return Err(AppError::BadRequest("无效的存档槽位".into()));
        }
        if !is_valid_png_payload(thumb_bytes) {
            return Err(AppError::BadRequest("缩略图必须为有效的 PNG 图像".into()));
        }
    }

    let file_size = i64::try_from(bytes.len())
        .map_err(|_| AppError::PayloadTooLarge("存档体积超出范围".into()))?;
    let thumb_size = parsed_upload
        .thumbnail_bytes
        .as_ref()
        .map_or(0i64, |b| b.len() as i64);
    let new_entry_bytes = file_size.saturating_add(thumb_size);
    let quota_limit = effective_save_quota_limit(&state, &me);

    // 4. Fast read-only pre-check (no lock, no blob write yet) to reject obvious conflicts / quota errors early
    let pre_existing =
        fetch_existing_save(state.pool(), me.id, identity.rom_build_id, slot).await?;
    let pre_current_rev = pre_existing.as_ref().map_or(0, |e| e.revision);
    let expected_rev = base_revision.unwrap_or(0);
    if !force && expected_rev != pre_current_rev {
        if let Some(existing) = pre_existing {
            let is_active = existing.status == 1;
            return Ok(save_conflict_response(
                existing.revision,
                existing.updated_at,
                if is_active { existing.file_size } else { 0 },
                if is_active {
                    None
                } else {
                    existing.deleted_at.or(Some(existing.updated_at))
                },
            ));
        }
        return Ok(save_conflict_response(0, Utc::now(), 0, None));
    }
    if quota_limit.is_some() {
        let total_used = fetch_user_active_save_bytes(state.pool(), me.id).await?;
        let old_active_bytes = pre_existing
            .as_ref()
            .filter(|e| e.status == 1)
            .map_or(0, |e| e.file_size.saturating_add(e.thumbnail_size));
        check_save_quota_projection(quota_limit, total_used, old_active_bytes, new_entry_bytes)?;
    }

    // 5. Write NEW immutable object(s) OUTSIDE any DB transaction
    let data_key = new_save_data_key(me.id, &identity.build_fingerprint, slot);
    let storage_backend = state.blob_store().backend_name();

    put_keyed_bytes_resilient(
        state.blob_store().as_ref(),
        &data_key,
        bytes,
        Some("application/octet-stream"),
    )
    .await?;

    let new_thumb_key: Option<String> = match (
        &parsed_upload.thumbnail_bytes,
        new_save_thumbnail_key(me.id, &identity.build_fingerprint, slot),
    ) {
        (Some(tb), Some(tk)) => {
            if let Err(err) = put_keyed_bytes_resilient(
                state.blob_store().as_ref(),
                &tk,
                tb.clone(),
                Some("image/png"),
            )
            .await
            {
                delete_key_best_effort(state.blob_store().as_ref(), &data_key).await;
                return Err(err);
            }
            Some(tk)
        }
        _ => None,
    };

    // 6. Short DB transaction: lock in consistent order (user quota -> slot), re-verify revision & quota, UPSERT, commit
    let slot_lock = slot_advisory_lock_key(me.id, &identity.build_fingerprint, slot);
    let quota_lock = user_quota_advisory_lock_key(me.id);

    let db_outcome: AppResult<Result<CommittedSaveWrite, Response>> = async {
        let mut tx = state.pool().begin().await.map_err(map_sqlx_error)?;
        if quota_limit.is_some() {
            sqlx::query("SELECT pg_advisory_xact_lock($1)")
                .bind(quota_lock)
                .execute(&mut *tx)
                .await
                .map_err(map_sqlx_error)?;
        }
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(slot_lock)
            .execute(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;

        let existing = fetch_existing_save(&mut *tx, me.id, identity.rom_build_id, slot).await?;
        let current_rev = existing.as_ref().map_or(0, |e| e.revision);
        if !force && expected_rev != current_rev {
            let _ = tx.rollback().await;
            let resp = if let Some(e) = existing {
                let is_active = e.status == 1;
                save_conflict_response(
                    e.revision,
                    e.updated_at,
                    if is_active { e.file_size } else { 0 },
                    if is_active {
                        None
                    } else {
                        e.deleted_at.or(Some(e.updated_at))
                    },
                )
            } else {
                save_conflict_response(0, Utc::now(), 0, None)
            };
            return Ok(Err(resp));
        }

        if quota_limit.is_some() {
            let total_used = fetch_user_active_save_bytes(&mut *tx, me.id).await?;
            let old_active_bytes = existing
                .as_ref()
                .filter(|e| e.status == 1)
                .map_or(0, |e| e.file_size.saturating_add(e.thumbnail_size));
            check_save_quota_projection(
                quota_limit,
                total_used,
                old_active_bytes,
                new_entry_bytes,
            )?;
        }

        let old_file_path = existing.as_ref().map(|e| e.file_path.clone());
        let old_thumb_path = existing.as_ref().and_then(|e| e.thumbnail_path.clone());
        let thumb_updated_expr = new_thumb_key.is_some();

        let (id, saved_size, new_revision, updated_at, thumbnail_updated_at): (
            i64,
            i64,
            i64,
            DateTime<Utc>,
            Option<DateTime<Utc>>,
        ) = sqlx::query_as(
            "INSERT INTO save_states
               (user_id, rom_id, rom_build_id, build_fingerprint, core_artifact_fingerprint,
                content_manifest_sha256, slot, storage_backend, file_path, file_size,
                thumbnail_path, thumbnail_size, thumbnail_updated_at,
                status, revision, deleted_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10,
                     $11, $12, CASE WHEN $13 THEN NOW() ELSE NULL END,
                     1, 1, NULL, NOW())
             ON CONFLICT (user_id, rom_build_id, slot) DO UPDATE SET
               rom_id = EXCLUDED.rom_id,
               build_fingerprint = EXCLUDED.build_fingerprint,
               core_artifact_fingerprint = EXCLUDED.core_artifact_fingerprint,
               content_manifest_sha256 = EXCLUDED.content_manifest_sha256,
               storage_backend = EXCLUDED.storage_backend,
               file_path = EXCLUDED.file_path,
               file_size = EXCLUDED.file_size,
               thumbnail_path = EXCLUDED.thumbnail_path,
               thumbnail_size = EXCLUDED.thumbnail_size,
               thumbnail_updated_at = EXCLUDED.thumbnail_updated_at,
               status = 1,
               revision = save_states.revision + 1,
               deleted_at = NULL,
               updated_at = NOW()
             RETURNING id, file_size, revision, updated_at, thumbnail_updated_at",
        )
        .bind(me.id)
        .bind(identity.rom_id)
        .bind(identity.rom_build_id)
        .bind(&identity.build_fingerprint)
        .bind(&identity.core_artifact_fingerprint)
        .bind(&identity.content_manifest_sha256)
        .bind(slot)
        .bind(storage_backend)
        .bind(&data_key)
        .bind(file_size)
        .bind(new_thumb_key.as_deref())
        .bind(thumb_size)
        .bind(thumb_updated_expr)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

        tx.commit().await.map_err(map_sqlx_error)?;
        Ok(Ok(CommittedSaveWrite {
            id,
            saved_size,
            revision: new_revision,
            updated_at,
            thumbnail_updated_at,
            old_file_path,
            old_thumb_path,
        }))
    }
    .await;

    let committed = match db_outcome {
        Ok(Ok(row)) => row,
        Ok(Err(conflict_resp)) => {
            delete_key_best_effort(state.blob_store().as_ref(), &data_key).await;
            if let Some(ref tk) = new_thumb_key {
                delete_key_best_effort(state.blob_store().as_ref(), tk).await;
            }
            return Ok(conflict_resp);
        }
        Err(err) => {
            delete_key_best_effort(state.blob_store().as_ref(), &data_key).await;
            if let Some(ref tk) = new_thumb_key {
                delete_key_best_effort(state.blob_store().as_ref(), tk).await;
            }
            return Err(err);
        }
    };

    // 7. Post-commit best-effort cleanup of replaced immutable objects
    if let Some(old_fp) = committed.old_file_path
        && !old_fp.is_empty()
        && old_fp != data_key
    {
        delete_key_best_effort(state.blob_store().as_ref(), &old_fp).await;
    }
    if let Some(old_tp) = committed.old_thumb_path
        && !old_tp.is_empty()
        && new_thumb_key.as_deref() != Some(old_tp.as_str())
    {
        delete_key_best_effort(state.blob_store().as_ref(), &old_tp).await;
    }

    let has_thumbnail = new_thumb_key.is_some();
    let thumbnail_url = has_thumbnail.then(|| {
        build_thumbnail_url(
            identity.rom_id,
            identity.rom_build_id,
            slot,
            committed
                .thumbnail_updated_at
                .unwrap_or(committed.updated_at),
        )
    });

    Ok(Json(SaveView {
        id: committed.id,
        rom_id: identity.rom_id,
        rom_build_id: identity.rom_build_id,
        build_fingerprint: identity.build_fingerprint,
        core_artifact_fingerprint: identity.core_artifact_fingerprint,
        content_manifest_sha256: identity.content_manifest_sha256,
        slot,
        size: committed.saved_size,
        revision: committed.revision,
        updated_at: format_iso_millis(committed.updated_at),
        has_thumbnail,
        thumbnail_url,
    })
    .into_response())
}

async fn get_save_data(
    State(state): State<AppState>,
    Path(raw_rom_id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> AppResult<Response> {
    let me = auth::require_user(&state, &headers).await?;
    let build_id = parse_build_id(query_param(&uri, "buildId").as_deref())?;
    let slot = parse_save_slot(query_param(&uri, "slot").as_deref(), true)?;
    let rom_id = parse_rom_id(&raw_rom_id)?;
    let identity = resolve_build_identity_for_own_save(state.pool(), rom_id, build_id, &me).await?;

    let row: Option<(String, i64, DateTime<Utc>)> = sqlx::query_as(
        "SELECT file_path, revision, updated_at
         FROM save_states
         WHERE user_id = $1 AND rom_build_id = $2 AND slot = $3 AND status = 1",
    )
    .bind(me.id)
    .bind(identity.rom_build_id)
    .bind(slot)
    .fetch_optional(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let Some((file_path, revision, updated_at)) = row else {
        return Err(AppError::NotFound("无存档".into()));
    };

    let Some(bytes) = state.blob_store().get_keyed_bytes(&file_path).await? else {
        return Err(AppError::NotFound("存档文件缺失".into()));
    };

    let len_str = bytes.len().to_string();
    let updated_iso = format_iso_millis(updated_at);
    let rev_str = revision.to_string();
    let etag_str = format!("\"rev-{revision}\"");

    let mut resp = Response::new(Body::from(bytes));
    *resp.status_mut() = StatusCode::OK;
    let resp_headers = resp.headers_mut();
    resp_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Ok(hv) = HeaderValue::from_str(&len_str) {
        resp_headers.insert(header::CONTENT_LENGTH, hv);
    }
    if let Ok(hv) = HeaderValue::from_str(&updated_iso) {
        resp_headers.insert(HeaderName::from_static("x-save-updated-at"), hv);
    }
    if let Ok(hv) = HeaderValue::from_str(&rev_str) {
        resp_headers.insert(HeaderName::from_static("x-save-revision"), hv);
    }
    if let Ok(hv) = HeaderValue::from_str(&etag_str) {
        resp_headers.insert(header::ETAG, hv);
    }
    Ok(resp)
}

async fn put_slot_thumbnail(
    State(state): State<AppState>,
    Path(raw_rom_id): Path<String>,
    req: Request,
) -> Response {
    match put_slot_thumbnail_inner(state, raw_rom_id, req).await {
        Ok(resp) => resp,
        Err(err) => err.into_response(),
    }
}

async fn put_slot_thumbnail_inner(
    state: AppState,
    raw_rom_id: String,
    req: Request,
) -> AppResult<Response> {
    let me = auth::require_user(&state, req.headers()).await?;
    check_save_rate_limit(&state, me.id)?;

    let uri = req.uri().clone();
    let build_id = parse_build_id(query_param(&uri, "buildId").as_deref())?;
    let slot = parse_save_slot(query_param(&uri, "slot").as_deref(), false)?;
    let base_revision = parse_base_revision(query_param(&uri, "baseRevision").as_deref())?;
    let force = parse_force_flag(query_param(&uri, "force").as_deref());
    let rom_id = parse_rom_id(&raw_rom_id)?;
    let identity = resolve_build_identity_for_write(state.pool(), rom_id, build_id, &me).await?;

    let bytes = read_slot_thumbnail_payload(&state, req).await?;
    if !is_valid_png_payload(&bytes) {
        return Err(AppError::BadRequest("缩略图必须为有效的 PNG 图像".into()));
    }

    let thumb_key = new_save_thumbnail_key(me.id, &identity.build_fingerprint, slot)
        .ok_or_else(|| AppError::BadRequest("无效的存档槽位".into()))?;
    let new_thumb_size = bytes.len() as i64;
    let quota_limit = effective_save_quota_limit(&state, &me);

    // Fast read-only pre-check before writing blob
    let pre_existing =
        fetch_existing_save(state.pool(), me.id, identity.rom_build_id, slot).await?;
    let Some(pre_row) = pre_existing else {
        return Err(AppError::NotFound("请先保存该槽位状态再上传缩略图".into()));
    };
    if pre_row.status != 1 {
        return Err(AppError::NotFound("请先保存该槽位状态再上传缩略图".into()));
    }
    if !force
        && let Some(expected_rev) = base_revision
        && pre_row.revision != expected_rev
    {
        return Ok(save_conflict_response(
            pre_row.revision,
            pre_row.updated_at,
            pre_row.file_size,
            None,
        ));
    }
    if quota_limit.is_some() {
        let total_used = fetch_user_active_save_bytes(state.pool(), me.id).await?;
        check_save_quota_projection(
            quota_limit,
            total_used,
            pre_row.thumbnail_size,
            new_thumb_size,
        )?;
    }

    // Write new immutable thumbnail OUTSIDE any DB transaction
    put_keyed_bytes_resilient(
        state.blob_store().as_ref(),
        &thumb_key,
        bytes,
        Some("image/png"),
    )
    .await?;

    let slot_lock = slot_advisory_lock_key(me.id, &identity.build_fingerprint, slot);
    let quota_lock = user_quota_advisory_lock_key(me.id);

    let db_outcome: AppResult<Result<CommittedThumbWrite, Response>> = async {
        let mut tx = state.pool().begin().await.map_err(map_sqlx_error)?;
        if quota_limit.is_some() {
            sqlx::query("SELECT pg_advisory_xact_lock($1)")
                .bind(quota_lock)
                .execute(&mut *tx)
                .await
                .map_err(map_sqlx_error)?;
        }
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(slot_lock)
            .execute(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;

        let existing = fetch_existing_save(&mut *tx, me.id, identity.rom_build_id, slot).await?;
        let Some(row) = existing else {
            let _ = tx.rollback().await;
            return Err(AppError::NotFound("请先保存该槽位状态再上传缩略图".into()));
        };
        if row.status != 1 {
            let _ = tx.rollback().await;
            return Err(AppError::NotFound("请先保存该槽位状态再上传缩略图".into()));
        }
        if !force
            && let Some(expected_rev) = base_revision
            && row.revision != expected_rev
        {
            let _ = tx.rollback().await;
            return Ok(Err(save_conflict_response(
                row.revision,
                row.updated_at,
                row.file_size,
                None,
            )));
        }
        if quota_limit.is_some() {
            let total_used = fetch_user_active_save_bytes(&mut *tx, me.id).await?;
            check_save_quota_projection(
                quota_limit,
                total_used,
                row.thumbnail_size,
                new_thumb_size,
            )?;
        }

        let old_thumb_path = row.thumbnail_path;
        let (new_revision, updated_at, thumb_updated_at): (i64, DateTime<Utc>, DateTime<Utc>) =
            sqlx::query_as(
                "UPDATE save_states
                 SET thumbnail_path = $1,
                     thumbnail_size = $2,
                     thumbnail_updated_at = NOW(),
                     updated_at = NOW(),
                     revision = revision + 1
                 WHERE id = $3
                 RETURNING revision, updated_at, thumbnail_updated_at",
            )
            .bind(&thumb_key)
            .bind(new_thumb_size)
            .bind(row.id)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;

        tx.commit().await.map_err(map_sqlx_error)?;
        Ok(Ok(CommittedThumbWrite {
            revision: new_revision,
            updated_at,
            thumb_updated_at,
            old_thumb_path,
        }))
    }
    .await;

    let committed = match db_outcome {
        Ok(Ok(row)) => row,
        Ok(Err(conflict_resp)) => {
            delete_key_best_effort(state.blob_store().as_ref(), &thumb_key).await;
            return Ok(conflict_resp);
        }
        Err(err) => {
            delete_key_best_effort(state.blob_store().as_ref(), &thumb_key).await;
            return Err(err);
        }
    };

    if let Some(old_tp) = committed.old_thumb_path
        && !old_tp.is_empty()
        && old_tp != thumb_key
    {
        delete_key_best_effort(state.blob_store().as_ref(), &old_tp).await;
    }

    Ok(Json(PutThumbnailResponse {
        ok: true,
        slot,
        revision: committed.revision,
        updated_at: format_iso_millis(committed.updated_at),
        thumbnail_url: build_thumbnail_url(rom_id, build_id, slot, committed.thumb_updated_at),
    })
    .into_response())
}

async fn get_slot_thumbnail(
    State(state): State<AppState>,
    Path(raw_rom_id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> AppResult<Response> {
    let me = auth::require_user(&state, &headers).await?;
    let build_id = parse_build_id(query_param(&uri, "buildId").as_deref())?;
    let slot = parse_save_slot(query_param(&uri, "slot").as_deref(), false)?;
    let rom_id = parse_rom_id(&raw_rom_id)?;
    let identity = resolve_build_identity_for_own_save(state.pool(), rom_id, build_id, &me).await?;

    let row: Option<(Option<String>,)> = sqlx::query_as(
        "SELECT thumbnail_path
         FROM save_states
         WHERE user_id = $1 AND rom_build_id = $2 AND slot = $3 AND status = 1",
    )
    .bind(me.id)
    .bind(identity.rom_build_id)
    .bind(slot)
    .fetch_optional(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let Some((Some(thumbnail_path),)) = row else {
        return Err(AppError::NotFound("无存档缩略图".into()));
    };
    if thumbnail_path.is_empty() {
        return Err(AppError::NotFound("无存档缩略图".into()));
    }

    let Some(bytes) = state.blob_store().get_keyed_bytes(&thumbnail_path).await? else {
        return Err(AppError::NotFound("无存档缩略图".into()));
    };

    let len_str = bytes.len().to_string();
    let mut resp = Response::new(Body::from(bytes));
    *resp.status_mut() = StatusCode::OK;
    let resp_headers = resp.headers_mut();
    resp_headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
    if let Ok(hv) = HeaderValue::from_str(&len_str) {
        resp_headers.insert(header::CONTENT_LENGTH, hv);
    }
    resp_headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    Ok(resp)
}

async fn delete_save_slot(
    State(state): State<AppState>,
    Path(raw_rom_id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    match delete_save_slot_inner(state, raw_rom_id, uri, headers).await {
        Ok(resp) => resp,
        Err(err) => err.into_response(),
    }
}

async fn delete_save_slot_inner(
    state: AppState,
    raw_rom_id: String,
    uri: Uri,
    headers: HeaderMap,
) -> AppResult<Response> {
    let me = auth::require_user(&state, &headers).await?;
    check_save_rate_limit(&state, me.id)?;

    let build_id = parse_build_id(query_param(&uri, "buildId").as_deref())?;
    let slot = parse_save_slot(query_param(&uri, "slot").as_deref(), true)?;
    let base_revision = parse_base_revision(query_param(&uri, "baseRevision").as_deref())?;
    let force = parse_force_flag(query_param(&uri, "force").as_deref());
    if !force && base_revision.is_none() {
        return Err(AppError::bad_request_coded(
            "base_revision_required",
            "缺少存档版本号，请刷新后重试",
        ));
    }
    let rom_id = parse_rom_id(&raw_rom_id)?;
    let identity = resolve_build_identity_for_own_save(state.pool(), rom_id, build_id, &me).await?;

    let lock_key = slot_advisory_lock_key(me.id, &identity.build_fingerprint, slot);

    let mut tx = state.pool().begin().await.map_err(map_sqlx_error)?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(lock_key)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

    let existing = fetch_existing_save(&mut *tx, me.id, identity.rom_build_id, slot).await?;

    if !force && let Some(expected_rev) = base_revision {
        let current_rev = existing.as_ref().map_or(0, |e| e.revision);
        if current_rev != expected_rev {
            let _ = tx.rollback().await;
            let resp = if let Some(e) = existing {
                let is_active = e.status == 1;
                save_conflict_response(
                    e.revision,
                    e.updated_at,
                    if is_active { e.file_size } else { 0 },
                    if is_active {
                        None
                    } else {
                        e.deleted_at.or(Some(e.updated_at))
                    },
                )
            } else {
                save_conflict_response(0, Utc::now(), 0, None)
            };
            return Ok(resp);
        }
    }

    let Some(existing_row) = existing else {
        let _ = tx.commit().await;
        return Ok(Json(DeleteSaveResponse {
            ok: true,
            revision: 0,
            deleted_at: None,
        })
        .into_response());
    };

    if existing_row.status == 0 {
        let _ = tx.commit().await;
        let del_at = existing_row.deleted_at.or(Some(existing_row.updated_at));
        return Ok(Json(DeleteSaveResponse {
            ok: true,
            revision: existing_row.revision,
            deleted_at: del_at.map(format_iso_millis),
        })
        .into_response());
    }

    let (new_revision, deleted_at): (i64, DateTime<Utc>) = sqlx::query_as(
        "UPDATE save_states
         SET status = 0,
             deleted_at = NOW(),
             updated_at = NOW(),
             revision = revision + 1,
             file_size = 0,
             thumbnail_path = NULL,
             thumbnail_size = 0,
             thumbnail_updated_at = NULL
         WHERE id = $1
         RETURNING revision, deleted_at",
    )
    .bind(existing_row.id)
    .fetch_one(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;

    // Commit tombstone FIRST; only delete underlying blobs after durable commit
    tx.commit().await.map_err(map_sqlx_error)?;

    if !existing_row.file_path.is_empty() {
        delete_key_best_effort(state.blob_store().as_ref(), &existing_row.file_path).await;
    }
    if let Some(old_tp) = existing_row.thumbnail_path
        && !old_tp.is_empty()
    {
        delete_key_best_effort(state.blob_store().as_ref(), &old_tp).await;
    }

    Ok(Json(DeleteSaveResponse {
        ok: true,
        revision: new_revision,
        deleted_at: Some(format_iso_millis(deleted_at)),
    })
    .into_response())
}
