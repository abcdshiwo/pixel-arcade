use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, FromRequest, Multipart, Path, Request, State};
use axum::response::Response;
use axum::routing::get;
use bytes::Bytes;
use chrono::{DateTime, SecondsFormat, Utc};
use futures_util::StreamExt;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri, header};
use pa_core::platforms::is_valid_png_magic;
use pa_storage::{BlobStore, StorageError};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::PgPool;

use crate::auth;
use crate::error::{AppError, AppResult};
use crate::state::{AppState, AuthenticatedUser, map_sqlx_error};

pub const SRAM_SLOT: i16 = -1;
pub const MIN_STATE_SLOT: i16 = 0;
pub const MAX_STATE_SLOT: i16 = 5;
pub const MAX_THUMBNAIL_BYTES: usize = 2 * 1024 * 1024;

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
    pub updated_at: String,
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
    pub updated_at: String,
    pub has_thumbnail: bool,
    pub thumbnail_url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SramSummary {
    pub exists: bool,
    pub size: Option<i64>,
    pub updated_at: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct MineSavesResponse {
    saves: Vec<SaveView>,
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
    thumbnail_url: String,
}

#[derive(Debug, Serialize)]
struct OkResponse {
    ok: bool,
}

#[derive(Debug, Clone)]
struct ResolvedBuildIdentity {
    rom_id: i64,
    rom_build_id: i64,
    build_fingerprint: String,
    core_artifact_fingerprint: String,
    content_manifest_sha256: String,
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/saves/mine", get(list_my_saves))
        .route("/api/saves/{romId}/slots", get(list_rom_slots))
        .route(
            "/api/saves/{romId}/thumbnail",
            get(get_slot_thumbnail)
                .put(put_slot_thumbnail)
                .post(put_slot_thumbnail),
        )
        .route(
            "/api/saves/{romId}",
            get(get_save_data)
                .post(post_save_data)
                .delete(delete_save_slot),
        )
        .layer(DefaultBodyLimit::disable())
}

pub fn parse_save_slot(raw: Option<&str>, allow_sram: bool) -> AppResult<i16> {
    let Some(raw_str) = raw else {
        return Ok(0);
    };
    if raw_str.is_empty() {
        return Ok(0);
    }
    let trimmed = raw_str.trim();
    let digits = trimmed.strip_prefix('-').unwrap_or(trimmed);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AppError::BadRequest("无效的存档槽位".into()));
    }
    let parsed = trimmed
        .parse::<i16>()
        .map_err(|_| AppError::BadRequest("无效的存档槽位".into()))?;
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
        .ok_or_else(|| AppError::BadRequest("缺少有效的 buildId".into()))?;
    trimmed
        .parse::<i64>()
        .ok()
        .filter(|&v| v > 0)
        .ok_or_else(|| AppError::BadRequest("缺少有效的 buildId".into()))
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

fn query_param(uri: &Uri, key: &str) -> Option<String> {
    let query = uri.query()?;
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

fn format_iso_millis(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn save_data_key(user_id: i64, build_fingerprint: &str, slot: i16) -> String {
    let file_name = if slot == SRAM_SLOT {
        "sram.sav".to_string()
    } else {
        format!("slot-{slot}.state")
    };
    format!("saves/{user_id}/{build_fingerprint}/{file_name}")
}

fn save_thumbnail_key(user_id: i64, build_fingerprint: &str, slot: i16) -> Option<String> {
    if slot < MIN_STATE_SLOT {
        None
    } else {
        Some(format!(
            "saves/{user_id}/{build_fingerprint}/slot-{slot}.png"
        ))
    }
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

async fn resolve_build_identity(
    pool: &PgPool,
    rom_id: i64,
    build_id: i64,
    user: &AuthenticatedUser,
) -> AppResult<ResolvedBuildIdentity> {
    let rom_row: Option<(i64, bool)> =
        sqlx::query_as("SELECT user_id, is_public FROM roms WHERE id = $1 AND status = 1")
            .bind(rom_id)
            .fetch_optional(pool)
            .await
            .map_err(map_sqlx_error)?;

    let Some((rom_owner_id, is_public)) = rom_row else {
        return Err(AppError::NotFound("ROM 不存在".into()));
    };

    if rom_owner_id != user.id && !is_public && user.role != "admin" {
        return Err(AppError::Forbidden("无权为该 ROM 存档".into()));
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

async fn collect_body_bounded(
    body: Body,
    max_bytes: usize,
    too_large_msg: impl FnOnce() -> String,
) -> AppResult<Bytes> {
    let mut stream = body.into_data_stream();
    let mut buf = Vec::new();
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|e| AppError::BadRequest(format!("读取请求体失败: {e}")))?;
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

async fn delete_key_resilient(blob_store: &dyn BlobStore, key: &str) -> AppResult<()> {
    let mut last_err = None;
    for attempt in 0..5 {
        match blob_store.delete_key(key).await {
            Ok(()) => return Ok(()),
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

async fn list_my_saves(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> AppResult<Json<MineSavesResponse>> {
    let me = auth::require_user(&state, &headers).await?;

    let rows: Vec<(
        i64,
        i64,
        i64,
        String,
        String,
        String,
        i16,
        i64,
        DateTime<Utc>,
    )> = sqlx::query_as(
        "SELECT id, rom_id, rom_build_id, build_fingerprint, core_artifact_fingerprint,
                content_manifest_sha256, slot, file_size, updated_at
         FROM save_states
         WHERE user_id = $1 AND status = 1 AND slot >= 0
         ORDER BY updated_at DESC, id DESC",
    )
    .bind(me.id)
    .fetch_all(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let saves = rows
        .into_iter()
        .map(
            |(
                id,
                rom_id,
                rom_build_id,
                build_fingerprint,
                core_artifact_fingerprint,
                content_manifest_sha256,
                slot,
                file_size,
                updated_at,
            )| SaveView {
                id,
                rom_id,
                rom_build_id,
                build_fingerprint: build_fingerprint.trim().to_string(),
                core_artifact_fingerprint: core_artifact_fingerprint.trim().to_string(),
                content_manifest_sha256: content_manifest_sha256.trim().to_string(),
                slot,
                size: file_size,
                updated_at: format_iso_millis(updated_at),
            },
        )
        .collect();

    Ok(Json(MineSavesResponse { saves }))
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
    let _identity = resolve_build_identity(state.pool(), rom_id, build_id, &me).await?;

    let rows: Vec<(
        i64,
        i64,
        i64,
        String,
        String,
        String,
        i16,
        String,
        i64,
        Option<String>,
        DateTime<Utc>,
    )> = sqlx::query_as(
        "SELECT id, rom_id, rom_build_id, build_fingerprint, core_artifact_fingerprint,
                content_manifest_sha256, slot, file_path, file_size, thumbnail_path, updated_at
         FROM save_states
         WHERE user_id = $1 AND rom_build_id = $2 AND status = 1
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
        updated_at: None,
    };
    let mut slots = Vec::new();

    for (
        id,
        row_rom_id,
        rom_build_id,
        build_fingerprint,
        core_artifact_fingerprint,
        content_manifest_sha256,
        slot,
        file_path,
        file_size,
        thumbnail_path,
        updated_at,
    ) in rows
    {
        if !state.blob_store().key_exists(&file_path).await? {
            continue;
        }

        if slot == SRAM_SLOT {
            sram = SramSummary {
                exists: true,
                size: Some(file_size),
                updated_at: Some(format_iso_millis(updated_at)),
            };
        } else if (MIN_STATE_SLOT..=MAX_STATE_SLOT).contains(&slot) {
            let has_thumbnail = match thumbnail_path.as_deref().filter(|s| !s.is_empty()) {
                Some(tp) => state.blob_store().key_exists(tp).await?,
                None => false,
            };
            let v = updated_at.timestamp_millis();
            let thumbnail_url = if has_thumbnail {
                Some(format!(
                    "/api/saves/{rom_id}/thumbnail?buildId={build_id}&slot={slot}&v={v}"
                ))
            } else {
                None
            };

            slots.push(SaveSlotView {
                id,
                rom_id: row_rom_id,
                rom_build_id,
                build_fingerprint: build_fingerprint.trim().to_string(),
                core_artifact_fingerprint: core_artifact_fingerprint.trim().to_string(),
                content_manifest_sha256: content_manifest_sha256.trim().to_string(),
                slot,
                size: file_size,
                updated_at: format_iso_millis(updated_at),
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
    state_bytes: Bytes,
    thumbnail_bytes: Option<Bytes>,
}

async fn read_save_upload_payload(
    state: &AppState,
    req: Request,
    max_state_bytes: u64,
) -> AppResult<ParsedSaveUpload> {
    let max_usize = usize::try_from(max_state_bytes).unwrap_or(usize::MAX - 1);
    let state_too_large = || {
        let mb = (max_state_bytes as f64 / 1_048_576.0).round().max(1.0) as u64;
        format!("存档超过 {mb}MB")
    };

    if is_multipart_content_type(req.headers()) {
        let mut multipart = Multipart::from_request(req, state)
            .await
            .map_err(|e| AppError::BadRequest(format!("无效的上传请求: {e}")))?;

        let mut build_id_override = None;
        let mut slot_override = None;
        let mut state_bytes: Option<Bytes> = None;
        let mut thumbnail_bytes: Option<Bytes> = None;

        while let Some(mut field) = multipart
            .next_field()
            .await
            .map_err(|e| AppError::BadRequest(format!("读取上传字段失败: {e}")))?
        {
            match field.name().unwrap_or_default() {
                "file" | "state" => {
                    let mut buf = Vec::new();
                    while let Some(chunk) = field
                        .chunk()
                        .await
                        .map_err(|e| AppError::BadRequest(format!("读取存档数据失败: {e}")))?
                    {
                        if buf.len().saturating_add(chunk.len()) > max_usize {
                            return Err(AppError::PayloadTooLarge(state_too_large()));
                        }
                        buf.extend_from_slice(&chunk);
                    }
                    state_bytes = Some(Bytes::from(buf));
                }
                "thumbnail" => {
                    let mut buf = Vec::new();
                    while let Some(chunk) = field
                        .chunk()
                        .await
                        .map_err(|e| AppError::BadRequest(format!("读取缩略图失败: {e}")))?
                    {
                        if buf.len().saturating_add(chunk.len()) > MAX_THUMBNAIL_BYTES {
                            return Err(AppError::PayloadTooLarge("缩略图超过 2MB 上限".into()));
                        }
                        buf.extend_from_slice(&chunk);
                    }
                    if !buf.is_empty() {
                        thumbnail_bytes = Some(Bytes::from(buf));
                    }
                }
                "buildId" => {
                    if let Ok(txt) = field.text().await {
                        build_id_override = Some(txt);
                    }
                }
                "slot" => {
                    if let Ok(txt) = field.text().await {
                        slot_override = Some(txt);
                    }
                }
                _ => {}
            }
        }

        Ok(ParsedSaveUpload {
            build_id_override,
            slot_override,
            state_bytes: state_bytes.unwrap_or_default(),
            thumbnail_bytes,
        })
    } else {
        let bytes = collect_body_bounded(req.into_body(), max_usize, state_too_large).await?;
        Ok(ParsedSaveUpload {
            build_id_override: None,
            slot_override: None,
            state_bytes: bytes,
            thumbnail_bytes: None,
        })
    }
}

async fn read_slot_thumbnail_payload(state: &AppState, req: Request) -> AppResult<Bytes> {
    if is_multipart_content_type(req.headers()) {
        let mut multipart = Multipart::from_request(req, state)
            .await
            .map_err(|e| AppError::BadRequest(format!("无效的上传请求: {e}")))?;
        while let Some(mut field) = multipart
            .next_field()
            .await
            .map_err(|e| AppError::BadRequest(format!("读取上传字段失败: {e}")))?
        {
            if matches!(field.name(), Some("file" | "thumbnail")) {
                let mut buf = Vec::new();
                while let Some(chunk) = field
                    .chunk()
                    .await
                    .map_err(|e| AppError::BadRequest(format!("读取缩略图失败: {e}")))?
                {
                    if buf.len().saturating_add(chunk.len()) > MAX_THUMBNAIL_BYTES {
                        return Err(AppError::PayloadTooLarge("缩略图超过 2MB 上限".into()));
                    }
                    buf.extend_from_slice(&chunk);
                }
                return Ok(Bytes::from(buf));
            }
        }
        Ok(Bytes::new())
    } else {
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
) -> AppResult<Json<SaveView>> {
    let me = auth::require_user(&state, req.headers()).await?;
    let uri = req.uri().clone();
    let q_build_id = query_param(&uri, "buildId");
    let q_slot = query_param(&uri, "slot");

    let max_state_bytes = state.config().max_state_bytes;
    let parsed_upload = read_save_upload_payload(&state, req, max_state_bytes).await?;

    let raw_build_id = q_build_id
        .as_deref()
        .or(parsed_upload.build_id_override.as_deref());
    let raw_slot = q_slot.as_deref().or(parsed_upload.slot_override.as_deref());

    let build_id = parse_build_id(raw_build_id)?;
    let slot = parse_save_slot(raw_slot, true)?;
    let rom_id = parse_rom_id(&raw_rom_id)?;
    let identity = resolve_build_identity(state.pool(), rom_id, build_id, &me).await?;

    let bytes = parsed_upload.state_bytes;
    if bytes.is_empty() {
        return Err(AppError::BadRequest("空存档".into()));
    }

    if let Some(ref thumb_bytes) = parsed_upload.thumbnail_bytes {
        if slot < MIN_STATE_SLOT {
            return Err(AppError::BadRequest("无效的存档槽位".into()));
        }
        if !is_valid_png_magic(thumb_bytes) {
            return Err(AppError::BadRequest("缩略图必须为有效的 PNG 图像".into()));
        }
    }

    let file_size = i64::try_from(bytes.len())
        .map_err(|_| AppError::PayloadTooLarge("存档体积超出范围".into()))?;
    let data_key = save_data_key(me.id, &identity.build_fingerprint, slot);
    let thumb_key = save_thumbnail_key(me.id, &identity.build_fingerprint, slot);
    let storage_backend = state.blob_store().backend_name();
    let lock_key = slot_advisory_lock_key(me.id, &identity.build_fingerprint, slot);

    let mut tx = state.pool().begin().await.map_err(map_sqlx_error)?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(lock_key)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

    put_keyed_bytes_resilient(
        state.blob_store().as_ref(),
        &data_key,
        bytes,
        Some("application/octet-stream"),
    )
    .await?;

    let next_thumbnail_path: Option<String> = match (&parsed_upload.thumbnail_bytes, &thumb_key) {
        (Some(tb), Some(tk)) => {
            put_keyed_bytes_resilient(
                state.blob_store().as_ref(),
                tk,
                tb.clone(),
                Some("image/png"),
            )
            .await?;
            Some(tk.clone())
        }
        (None, Some(tk)) => {
            delete_key_resilient(state.blob_store().as_ref(), tk).await?;
            None
        }
        _ => None,
    };

    let (id, saved_size, updated_at): (i64, i64, DateTime<Utc>) = sqlx::query_as(
        "INSERT INTO save_states
           (user_id, rom_id, rom_build_id, build_fingerprint, core_artifact_fingerprint,
            content_manifest_sha256, slot, storage_backend, file_path, file_size,
            thumbnail_path, status, updated_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, 1, NOW())
         ON CONFLICT (user_id, rom_build_id, slot) DO UPDATE SET
           rom_id = EXCLUDED.rom_id,
           build_fingerprint = EXCLUDED.build_fingerprint,
           core_artifact_fingerprint = EXCLUDED.core_artifact_fingerprint,
           content_manifest_sha256 = EXCLUDED.content_manifest_sha256,
           storage_backend = EXCLUDED.storage_backend,
           file_path = EXCLUDED.file_path,
           file_size = EXCLUDED.file_size,
           thumbnail_path = EXCLUDED.thumbnail_path,
           status = 1,
           updated_at = NOW()
         RETURNING id, file_size, updated_at",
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
    .bind(next_thumbnail_path.as_deref())
    .fetch_one(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;

    tx.commit().await.map_err(map_sqlx_error)?;

    Ok(Json(SaveView {
        id,
        rom_id: identity.rom_id,
        rom_build_id: identity.rom_build_id,
        build_fingerprint: identity.build_fingerprint,
        core_artifact_fingerprint: identity.core_artifact_fingerprint,
        content_manifest_sha256: identity.content_manifest_sha256,
        slot,
        size: saved_size,
        updated_at: format_iso_millis(updated_at),
    }))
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
    let identity = resolve_build_identity(state.pool(), rom_id, build_id, &me).await?;

    let row: Option<(String, DateTime<Utc>)> = sqlx::query_as(
        "SELECT file_path, updated_at
         FROM save_states
         WHERE user_id = $1 AND rom_build_id = $2 AND slot = $3 AND status = 1",
    )
    .bind(me.id)
    .bind(identity.rom_build_id)
    .bind(slot)
    .fetch_optional(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let Some((file_path, updated_at)) = row else {
        return Err(AppError::NotFound("无存档".into()));
    };

    let Some(bytes) = state.blob_store().get_keyed_bytes(&file_path).await? else {
        return Err(AppError::NotFound("存档文件缺失".into()));
    };

    let len_str = bytes.len().to_string();
    let updated_ts_str = updated_at.timestamp().to_string();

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
    if let Ok(hv) = HeaderValue::from_str(&updated_ts_str) {
        resp_headers.insert(HeaderName::from_static("x-save-updated-at"), hv);
    }
    Ok(resp)
}

async fn put_slot_thumbnail(
    State(state): State<AppState>,
    Path(raw_rom_id): Path<String>,
    req: Request,
) -> AppResult<Json<PutThumbnailResponse>> {
    let me = auth::require_user(&state, req.headers()).await?;
    let uri = req.uri().clone();
    let build_id = parse_build_id(query_param(&uri, "buildId").as_deref())?;
    let slot = parse_save_slot(query_param(&uri, "slot").as_deref(), false)?;
    let rom_id = parse_rom_id(&raw_rom_id)?;
    let identity = resolve_build_identity(state.pool(), rom_id, build_id, &me).await?;

    let bytes = read_slot_thumbnail_payload(&state, req).await?;

    if !is_valid_png_magic(&bytes) {
        return Err(AppError::BadRequest("缩略图必须为有效的 PNG 图像".into()));
    }

    let thumb_key = save_thumbnail_key(me.id, &identity.build_fingerprint, slot)
        .ok_or_else(|| AppError::BadRequest("无效的存档槽位".into()))?;
    let lock_key = slot_advisory_lock_key(me.id, &identity.build_fingerprint, slot);

    let mut tx = state.pool().begin().await.map_err(map_sqlx_error)?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(lock_key)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

    let existing: Option<(i64,)> = sqlx::query_as(
        "SELECT id
         FROM save_states
         WHERE user_id = $1 AND rom_build_id = $2 AND slot = $3 AND status = 1",
    )
    .bind(me.id)
    .bind(identity.rom_build_id)
    .bind(slot)
    .fetch_optional(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;

    let Some((save_id,)) = existing else {
        return Err(AppError::NotFound("请先保存该槽位状态再上传缩略图".into()));
    };

    put_keyed_bytes_resilient(
        state.blob_store().as_ref(),
        &thumb_key,
        bytes,
        Some("image/png"),
    )
    .await?;

    sqlx::query("UPDATE save_states SET thumbnail_path = $1 WHERE id = $2")
        .bind(&thumb_key)
        .bind(save_id)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

    tx.commit().await.map_err(map_sqlx_error)?;

    let v = Utc::now().timestamp_millis();
    Ok(Json(PutThumbnailResponse {
        ok: true,
        slot,
        thumbnail_url: format!(
            "/api/saves/{rom_id}/thumbnail?buildId={build_id}&slot={slot}&v={v}"
        ),
    }))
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
    let identity = resolve_build_identity(state.pool(), rom_id, build_id, &me).await?;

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

    let Some((thumbnail_path,)) = row else {
        return Err(AppError::NotFound("无存档缩略图".into()));
    };

    let default_thumb_key = save_thumbnail_key(me.id, &identity.build_fingerprint, slot)
        .ok_or_else(|| AppError::BadRequest("无效的存档槽位".into()))?;
    let key_to_fetch = thumbnail_path
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(&default_thumb_key);

    let Some(bytes) = state.blob_store().get_keyed_bytes(key_to_fetch).await? else {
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
) -> AppResult<Json<OkResponse>> {
    let me = auth::require_user(&state, &headers).await?;
    let build_id = parse_build_id(query_param(&uri, "buildId").as_deref())?;
    let slot = parse_save_slot(query_param(&uri, "slot").as_deref(), true)?;
    let rom_id = parse_rom_id(&raw_rom_id)?;
    let identity = resolve_build_identity(state.pool(), rom_id, build_id, &me).await?;

    let data_key = save_data_key(me.id, &identity.build_fingerprint, slot);
    let thumb_key = save_thumbnail_key(me.id, &identity.build_fingerprint, slot);
    let lock_key = slot_advisory_lock_key(me.id, &identity.build_fingerprint, slot);

    let mut tx = state.pool().begin().await.map_err(map_sqlx_error)?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(lock_key)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

    let existing_paths: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT file_path, thumbnail_path
         FROM save_states
         WHERE user_id = $1 AND rom_build_id = $2 AND slot = $3",
    )
    .bind(me.id)
    .bind(identity.rom_build_id)
    .bind(slot)
    .fetch_optional(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;

    delete_key_resilient(state.blob_store().as_ref(), &data_key).await?;
    if let Some(ref tk) = thumb_key {
        delete_key_resilient(state.blob_store().as_ref(), tk).await?;
    }
    if let Some((old_file_path, old_thumb_path)) = existing_paths {
        if !old_file_path.is_empty() && old_file_path != data_key {
            delete_key_resilient(state.blob_store().as_ref(), &old_file_path).await?;
        }
        if let Some(tp) = old_thumb_path.filter(|s| !s.is_empty())
            && thumb_key.as_deref() != Some(tp.as_str())
        {
            delete_key_resilient(state.blob_store().as_ref(), &tp).await?;
        }
    }

    sqlx::query(
        "UPDATE save_states
         SET status = 0, thumbnail_path = NULL, updated_at = NOW()
         WHERE user_id = $1 AND rom_build_id = $2 AND slot = $3",
    )
    .bind(me.id)
    .bind(identity.rom_build_id)
    .bind(slot)
    .execute(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;

    tx.commit().await.map_err(map_sqlx_error)?;

    Ok(Json(OkResponse { ok: true }))
}
