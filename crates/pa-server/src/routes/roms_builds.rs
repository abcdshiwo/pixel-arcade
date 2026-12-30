use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::extract::{FromRequest, Multipart, Path, Query, Request, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use http::{HeaderMap, StatusCode, header};
use pa_core::canonical::hash_canonical_library_json;
use pa_core::fingerprint::{
    BuildIdentity, compute_build_fingerprint, compute_compatibility_status,
};
use pa_core::platforms::{
    append_set_name_suffix, canonical_set_name, detect_thumbnail_mime,
    is_allowed_extension_for_platform, is_allowed_platform, platform_archive_extension,
    platform_default_core, sanitize_hardware_family, sanitize_runtime_archive_file_name,
};
use pa_core::policy::{
    PublicationInputs, can_publish_manual_rom, effective_user_quota_bytes, is_manual_build_details,
    publication_mode,
};
use pa_storage::{
    AssetRow, ByteStream, StorageError, StoredCasBlob, ensure_asset_record, lock_asset_xact,
    recompute_user_used_bytes,
};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::types::Json as SqlxJson;

use crate::auth;
use crate::blob_http::{self, ServeBlobOptions};
use crate::error::{AppError, AppResult};
use crate::state::{AppState, AuthenticatedUser, map_sqlx_error};

const STATUS_DELETED: i16 = 0;
const STATUS_NORMAL: i16 = 1;
const MAX_THUMBNAIL_BYTES: usize = 5 * 1024 * 1024; // 5 MiB = 5,242,880 B
const MAX_THUMBNAIL_INPUT_DIM: u32 = 4096;
const MAX_THUMBNAIL_ALLOC_BYTES: u64 = 64 * 1024 * 1024;
const MAX_THUMBNAIL_OUTPUT_WIDTH: u32 = 640;
const MAX_THUMBNAIL_OUTPUT_HEIGHT: u32 = 640;
const MAX_ZIP_ENTRIES: usize = 2000;
const MAX_ZIP_UNCOMPRESSED_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_ZIP_BOMB_THRESHOLD_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ZIP_BOMB_RATIO: u64 = 100;
const MAX_TEXT_FIELD_BYTES: usize = 16 * 1024;

/// Exact ECMAScript `encodeURIComponent` escape set (leaves `A-Za-z0-9 - _ . ! ~ * ' ( )` unescaped).
const URI_COMPONENT_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

fn encode_uri_component(input: &str) -> String {
    utf8_percent_encode(input, URI_COMPONENT_ENCODE_SET).to_string()
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/roms/public", get(list_public_roms))
        .route("/api/roms/mine", get(list_my_roms))
        .route("/api/roms/trash", get(list_trashed_roms))
        .route("/api/roms/favorites", get(list_favorite_roms))
        .route("/api/roms/upload", post(upload_rom))
        .route(
            "/api/roms/{id}",
            get(get_rom_detail).patch(update_rom).delete(delete_rom),
        )
        .route("/api/roms/{id}/restore", post(restore_rom))
        .route("/api/roms/{id}/versions", get(list_rom_versions))
        .route(
            "/api/roms/{id}/favorite",
            post(add_favorite).delete(remove_favorite),
        )
        .route(
            "/api/roms/{id}/thumbnail",
            get(get_rom_thumbnail).post(upload_rom_thumbnail),
        )
        .route(
            "/api/roms/{id}/thumbnail/{sha}",
            get(get_rom_thumbnail_by_path),
        )
        .route("/api/rom-builds/{buildId}", get(get_rom_build))
        .route(
            "/api/rom-builds/{buildId}/file/{name}",
            get(get_rom_build_file),
        )
        .route("/api/admin/roms", get(list_admin_roms))
}

// ============================================================================
// Database Row Models
// ============================================================================

#[derive(Debug, Clone, sqlx::FromRow)]
struct RomRow {
    id: i64,
    user_id: i64,
    title: String,
    platform: String,
    #[allow(dead_code)]
    file_name: String,
    #[allow(dead_code)]
    file_path: String,
    #[allow(dead_code)]
    file_size: i64,
    is_public: bool,
    parent_rom_id: Option<i64>,
    set_name_normalized: String,
    variant_kind: Option<String>,
    dat_parent_set_name: Option<String>,
    family_root_set_name: Option<String>,
    version_label: Option<String>,
    active_build_id: Option<i64>,
    active_thumbnail_ref_id: Option<i64>,
    status: i16,
    removed_by_admin_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct RomWithOwnerRow {
    #[sqlx(flatten)]
    rom: RomRow,
    owner_username: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct RomBuildRow {
    id: i64,
    rom_id: i64,
    core_artifact_id: i64,
    archive_asset_id: Option<i64>,
    archive_sha256: Option<String>,
    content_manifest_sha256: String,
    build_fingerprint: String,
    static_status: String,
    #[allow(dead_code)]
    static_failure_code: Option<String>,
    static_failure_details_json: Option<SqlxJson<Value>>,
    archive_layout: String,
    runtime_parent_build_id: Option<i64>,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct CoreArtifactRow {
    id: i64,
    core_name: String,
    display_version: String,
    #[allow(dead_code)]
    source_commit: Option<String>,
    #[allow(dead_code)]
    js_asset_id: i64,
    js_sha256: String,
    #[allow(dead_code)]
    wasm_asset_id: i64,
    wasm_sha256: String,
    #[allow(dead_code)]
    dat_asset_id: Option<i64>,
    dat_sha256: Option<String>,
    #[allow(dead_code)]
    bios_asset_id: Option<i64>,
    bios_manifest_sha256: Option<String>,
    artifact_fingerprint: String,
    provenance_json: Option<SqlxJson<Value>>,
    #[allow(dead_code)]
    is_enabled: bool,
    #[allow(dead_code)]
    created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct RomAssetRefRow {
    id: i64,
    #[allow(dead_code)]
    rom_id: i64,
    asset_id: i64,
    match_kind: String,
    source_set_name: Option<String>,
    #[allow(dead_code)]
    source_file_sha256: Option<String>,
    #[allow(dead_code)]
    import_batch_id: Option<String>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct ThumbnailResourceRow {
    owner_id: i64,
    rom_status: i16,
    is_public: bool,
    build_id: Option<i64>,
    asset_kind: String,
    asset_file_path: String,
    asset_mime_type: Option<String>,
    asset_sha256: String,
    build_static_status: Option<String>,
    build_static_failure_details_json: Option<SqlxJson<Value>>,
    accepted_result: Option<String>,
}

// ============================================================================
// Serialized API View Models
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct OwnerView {
    pub id: i64,
    pub username: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CoreBiosMemberView {
    #[serde(rename = "fileName")]
    pub file_name: String,
    pub sha256: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CoreArtifactView {
    pub id: i64,
    pub name: String,
    pub version: String,
    #[serde(rename = "artifactFingerprint")]
    pub artifact_fingerprint: String,
    #[serde(rename = "jsSha256")]
    pub js_sha256: String,
    #[serde(rename = "wasmSha256")]
    pub wasm_sha256: String,
    #[serde(rename = "datSha256")]
    pub dat_sha256: Option<String>,
    #[serde(rename = "biosManifestSha256")]
    pub bios_manifest_sha256: Option<String>,
    #[serde(rename = "jsUrl")]
    pub js_url: String,
    #[serde(rename = "wasmUrl")]
    pub wasm_url: String,
    #[serde(rename = "datUrl")]
    pub dat_url: Option<String>,
    pub bios: Vec<CoreBiosMemberView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ArchiveView {
    #[serde(rename = "buildId")]
    pub build_id: i64,
    pub role: String,
    #[serde(rename = "fileName")]
    pub file_name: String,
    pub sha256: String,
    #[serde(rename = "fileSize")]
    pub file_size: i64,
    pub url: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct BuildView {
    pub id: i64,
    #[serde(rename = "romId")]
    pub rom_id: i64,
    pub fingerprint: String,
    #[serde(rename = "contentManifestSha256")]
    pub content_manifest_sha256: String,
    #[serde(rename = "compatStatus")]
    pub compat_status: String,
    #[serde(rename = "publicationMode")]
    pub publication_mode: Option<String>,
    #[serde(rename = "archiveLayout")]
    pub archive_layout: String,
    #[serde(rename = "runtimeParentBuildId")]
    pub runtime_parent_build_id: Option<i64>,
    pub core: CoreArtifactView,
    pub archives: Vec<ArchiveView>,
    #[serde(rename = "createdAt")]
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
struct HydratedBuild {
    view: BuildView,
    build: RomBuildRow,
    rom: RomRow,
    archive_assets: HashMap<i64, AssetRow>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RomView {
    pub id: i64,
    pub title: String,
    pub platform: String,
    #[serde(rename = "hardwareFamily")]
    pub hardware_family: Option<String>,
    #[serde(rename = "setName")]
    pub set_name: String,
    #[serde(rename = "setNameNormalized")]
    pub set_name_normalized: String,
    #[serde(rename = "variantKind")]
    pub variant_kind: Option<String>,
    #[serde(rename = "datParentSetName")]
    pub dat_parent_set_name: Option<String>,
    #[serde(rename = "familyRootSetName")]
    pub family_root_set_name: Option<String>,
    #[serde(rename = "versionLabel")]
    pub version_label: Option<String>,
    #[serde(rename = "isPublic")]
    pub is_public: bool,
    #[serde(rename = "userId")]
    pub user_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<OwnerView>,
    #[serde(rename = "parentRomId")]
    pub parent_rom_id: Option<i64>,
    #[serde(rename = "versionCount", skip_serializing_if = "Option::is_none")]
    pub version_count: Option<i64>,
    #[serde(rename = "isFavorite")]
    pub is_favorite: bool,
    #[serde(rename = "buildId")]
    pub build_id: Option<i64>,
    #[serde(rename = "coreName")]
    pub core_name: Option<String>,
    #[serde(rename = "coreVersion")]
    pub core_version: Option<String>,
    #[serde(rename = "coreArtifactFingerprint")]
    pub core_artifact_fingerprint: Option<String>,
    #[serde(rename = "compatStatus")]
    pub compat_status: Option<String>,
    #[serde(rename = "publicationMode")]
    pub publication_mode: Option<String>,
    #[serde(rename = "archiveLayout")]
    pub archive_layout: Option<String>,
    #[serde(rename = "activeBuild")]
    pub active_build: Option<BuildView>,
    #[serde(rename = "thumbnailUrl")]
    pub thumbnail_url: Option<String>,
    #[serde(rename = "thumbnailMatchKind")]
    pub thumbnail_match_kind: Option<String>,
    #[serde(rename = "thumbnailSourceSetName")]
    pub thumbnail_source_set_name: Option<String>,
    #[serde(rename = "fileName")]
    pub file_name: Option<String>,
    #[serde(rename = "fileSize")]
    pub file_size: Option<i64>,
    #[serde(rename = "createdAt")]
    pub created_at: DateTime<Utc>,
    #[serde(rename = "updatedAt")]
    pub updated_at: DateTime<Utc>,
    #[serde(rename = "removedByAdminAt", skip_serializing_if = "Option::is_none")]
    pub removed_by_admin_at: Option<DateTime<Utc>>,
}

fn is_public_rom_view(rom: &RomView) -> bool {
    rom.is_public && rom.publication_mode.is_some()
}

fn is_public_hydrated_build(build: &HydratedBuild) -> bool {
    build.rom.status == STATUS_NORMAL
        && build.rom.is_public
        && build.view.publication_mode.is_some()
}

fn parse_positive_id(raw: &str) -> Option<i64> {
    raw.trim().parse::<i64>().ok().filter(|&id| id > 0)
}

fn trim_opt_char64(opt: &Option<String>) -> Option<String> {
    opt.as_ref().map(|s| s.trim().to_string())
}

// ============================================================================
// Hydration & Serialization Helpers
// ============================================================================

fn extract_bios_members(core: &CoreArtifactRow, fingerprint: &str) -> Vec<CoreBiosMemberView> {
    let Some(ref provenance) = core.provenance_json else {
        return Vec::new();
    };
    let Some(members) = provenance
        .0
        .get("bios")
        .and_then(|b| b.get("members"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for member in members {
        let Some(_asset_id) = member.get("assetId").and_then(Value::as_i64) else {
            continue;
        };
        let Some(file_name) = member.get("fileName").and_then(Value::as_str) else {
            continue;
        };
        let Some(raw_sha) = member.get("sha256").and_then(Value::as_str) else {
            continue;
        };
        let sha_lower = raw_sha.trim().to_ascii_lowercase();
        if !pa_core::is_valid_sha256_hex(&sha_lower) {
            continue;
        }
        out.push(CoreBiosMemberView {
            file_name: file_name.to_string(),
            url: format!(
                "/api/bios/{}/{}/{}",
                fingerprint,
                sha_lower,
                encode_uri_component(file_name)
            ),
            sha256: sha_lower,
        });
    }
    out
}

fn serialize_core_artifact(core: &CoreArtifactRow) -> CoreArtifactView {
    let fingerprint = core.artifact_fingerprint.trim().to_string();
    let core_name = core.core_name.clone();
    let encoded_name = encode_uri_component(&core_name);
    let js_sha = core.js_sha256.trim().to_string();
    let wasm_sha = core.wasm_sha256.trim().to_string();
    let dat_sha = trim_opt_char64(&core.dat_sha256);
    let bios_manifest_sha = trim_opt_char64(&core.bios_manifest_sha256);
    let root = format!("/api/cores/{fingerprint}");

    let js_url = format!("{root}/{js_sha}/{encoded_name}.js");
    let wasm_url = format!("{root}/{wasm_sha}/{encoded_name}.wasm");
    let dat_url = dat_sha
        .as_ref()
        .map(|d_sha| format!("{root}/{d_sha}/{encoded_name}.dat"));
    let bios = extract_bios_members(core, &fingerprint);

    CoreArtifactView {
        id: core.id,
        name: core_name,
        version: core.display_version.clone(),
        artifact_fingerprint: fingerprint,
        js_sha256: js_sha,
        wasm_sha256: wasm_sha,
        dat_sha256: dat_sha,
        bios_manifest_sha256: bios_manifest_sha,
        js_url,
        wasm_url,
        dat_url,
        bios,
    }
}

fn build_hardware_family(build: Option<&HydratedBuild>) -> Option<String> {
    build
        .and_then(|b| b.build.static_failure_details_json.as_ref())
        .and_then(|j| j.0.get("hardwareFamily"))
        .and_then(Value::as_str)
        .and_then(sanitize_hardware_family)
}

fn resolve_archive_file_name(build: &RomBuildRow, rom: &RomRow) -> String {
    if let Some(stored) = build
        .static_failure_details_json
        .as_ref()
        .and_then(|j| j.0.get("runtimeArchiveFileName"))
        .and_then(Value::as_str)
        .and_then(sanitize_runtime_archive_file_name)
    {
        return stored;
    }
    let ext = platform_archive_extension(&rom.platform);
    format!("{}{}", rom.set_name_normalized, ext)
}

async fn hydrate_builds(
    state: &AppState,
    build_ids: &[i64],
) -> AppResult<HashMap<i64, HydratedBuild>> {
    let mut unique_ids: Vec<i64> = build_ids.iter().copied().filter(|&id| id > 0).collect();
    unique_ids.sort_unstable();
    unique_ids.dedup();
    if unique_ids.is_empty() {
        return Ok(HashMap::new());
    }

    let pool = state.pool();
    let root_builds: Vec<RomBuildRow> =
        sqlx::query_as("SELECT * FROM rom_builds WHERE id = ANY($1)")
            .bind(&unique_ids)
            .fetch_all(pool)
            .await
            .map_err(map_sqlx_error)?;

    if root_builds.is_empty() {
        return Ok(HashMap::new());
    }

    let root_id_set: HashSet<i64> = root_builds.iter().map(|b| b.id).collect();
    let mut parent_ids: Vec<i64> = root_builds
        .iter()
        .filter_map(|b| b.runtime_parent_build_id)
        .filter(|id| !root_id_set.contains(id))
        .collect();
    parent_ids.sort_unstable();
    parent_ids.dedup();

    let parent_builds: Vec<RomBuildRow> = if parent_ids.is_empty() {
        Vec::new()
    } else {
        sqlx::query_as("SELECT * FROM rom_builds WHERE id = ANY($1)")
            .bind(&parent_ids)
            .fetch_all(pool)
            .await
            .map_err(map_sqlx_error)?
    };

    let mut build_by_id: HashMap<i64, RomBuildRow> =
        HashMap::with_capacity(root_builds.len() + parent_builds.len());
    for b in parent_builds {
        build_by_id.insert(b.id, b);
    }
    for b in &root_builds {
        build_by_id.insert(b.id, b.clone());
    }

    let mut rom_ids: Vec<i64> = build_by_id.values().map(|b| b.rom_id).collect();
    rom_ids.sort_unstable();
    rom_ids.dedup();

    let rom_rows: Vec<RomRow> = sqlx::query_as("SELECT * FROM roms WHERE id = ANY($1)")
        .bind(&rom_ids)
        .fetch_all(pool)
        .await
        .map_err(map_sqlx_error)?;
    let rom_by_id: HashMap<i64, RomRow> = rom_rows.into_iter().map(|r| (r.id, r)).collect();

    let mut core_ids: Vec<i64> = root_builds.iter().map(|b| b.core_artifact_id).collect();
    core_ids.sort_unstable();
    core_ids.dedup();

    let core_rows: Vec<CoreArtifactRow> =
        sqlx::query_as("SELECT * FROM core_artifacts WHERE id = ANY($1)")
            .bind(&core_ids)
            .fetch_all(pool)
            .await
            .map_err(map_sqlx_error)?;
    let core_by_id: HashMap<i64, CoreArtifactRow> =
        core_rows.into_iter().map(|c| (c.id, c)).collect();

    let mut asset_ids: Vec<i64> = build_by_id
        .values()
        .filter_map(|b| b.archive_asset_id)
        .collect();
    asset_ids.sort_unstable();
    asset_ids.dedup();

    let asset_rows: Vec<AssetRow> = if asset_ids.is_empty() {
        Vec::new()
    } else {
        sqlx::query_as("SELECT * FROM assets WHERE id = ANY($1)")
            .bind(&asset_ids)
            .fetch_all(pool)
            .await
            .map_err(map_sqlx_error)?
    };
    let asset_by_id: HashMap<i64, AssetRow> = asset_rows
        .into_iter()
        .map(|mut a| {
            a.sha256 = a.sha256.trim().to_string();
            (a.id, a)
        })
        .collect();

    let validation_rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT rom_build_id, result
         FROM build_validation_runs
         WHERE rom_build_id = ANY($1) AND acceptance = 'accepted'",
    )
    .bind(&unique_ids)
    .fetch_all(pool)
    .await
    .map_err(map_sqlx_error)?;
    let validation_by_build: HashMap<i64, String> = validation_rows.into_iter().collect();

    let batch_rows: Vec<(i64,)> = sqlx::query_as(
        "SELECT DISTINCT rom_build_id FROM batch_build_refs WHERE rom_build_id = ANY($1)",
    )
    .bind(&unique_ids)
    .fetch_all(pool)
    .await
    .map_err(map_sqlx_error)?;
    let imported_build_ids: HashSet<i64> = batch_rows.into_iter().map(|(id,)| id).collect();

    let experimental_enabled = state.config().experimental_unverified_enabled;
    let mut out = HashMap::with_capacity(root_builds.len());

    for root in root_builds {
        let Some(rom) = rom_by_id.get(&root.rom_id) else {
            continue;
        };
        let Some(core) = core_by_id.get(&root.core_artifact_id) else {
            continue;
        };
        let accepted_res = validation_by_build.get(&root.id).map(String::as_str);
        let Ok(compat_status) = compute_compatibility_status(&root.static_status, accepted_res)
        else {
            continue;
        };

        let has_batch_ref = imported_build_ids.contains(&root.id);
        let is_manual =
            is_manual_build_details(root.static_failure_details_json.as_ref().map(|j| &j.0));
        let mode = publication_mode(PublicationInputs {
            rom_is_public: rom.is_public,
            static_status: &root.static_status,
            compat_status,
            has_batch_reference: has_batch_ref,
            is_manual_build: is_manual,
            experimental_enabled,
        });

        let mut chain: Vec<(&RomBuildRow, &'static str)> = Vec::with_capacity(2);
        if root.archive_layout == "split"
            && let Some(parent) = root
                .runtime_parent_build_id
                .and_then(|pid| build_by_id.get(&pid))
        {
            chain.push((parent, "parent"));
        }
        chain.push((&root, "primary"));

        let mut valid_chain = true;
        let mut archives = Vec::with_capacity(chain.len());
        let mut archive_assets = HashMap::with_capacity(chain.len());

        for (b, role) in &chain {
            let Some(asset_id) = b.archive_asset_id else {
                valid_chain = false;
                break;
            };
            let Some(asset) = asset_by_id.get(&asset_id) else {
                valid_chain = false;
                break;
            };
            let expected_sha = b.archive_sha256.as_deref().map(str::trim);
            if expected_sha != Some(asset.sha256.as_str()) || asset.file_size < 0 {
                valid_chain = false;
                break;
            }
            let Some(archive_rom) = rom_by_id.get(&b.rom_id) else {
                valid_chain = false;
                break;
            };

            let file_name = resolve_archive_file_name(b, archive_rom);
            let url = format!(
                "/api/rom-builds/{}/file/{}?forBuild={}",
                b.id,
                encode_uri_component(&file_name),
                root.id
            );
            archives.push(ArchiveView {
                build_id: b.id,
                role: (*role).to_string(),
                file_name,
                sha256: asset.sha256.clone(),
                file_size: asset.file_size,
                url,
            });
            archive_assets.insert(b.id, asset.clone());
        }

        if !valid_chain {
            continue;
        }

        let view = BuildView {
            id: root.id,
            rom_id: root.rom_id,
            fingerprint: root.build_fingerprint.trim().to_string(),
            content_manifest_sha256: root.content_manifest_sha256.trim().to_string(),
            compat_status: compat_status.to_string(),
            publication_mode: mode.map(str::to_string),
            archive_layout: root.archive_layout.clone(),
            runtime_parent_build_id: root.runtime_parent_build_id,
            core: serialize_core_artifact(core),
            archives,
            created_at: root.created_at,
        };

        out.insert(
            root.id,
            HydratedBuild {
                view,
                rom: rom.clone(),
                build: root,
                archive_assets,
            },
        );
    }

    Ok(out)
}

async fn exact_build(state: &AppState, build_id: i64) -> AppResult<Option<HydratedBuild>> {
    let mut map = hydrate_builds(state, &[build_id]).await?;
    Ok(map.remove(&build_id))
}

async fn thumbnail_details(
    pool: &PgPool,
    rom_rows: &[RomRow],
) -> AppResult<(HashMap<i64, RomAssetRefRow>, HashMap<i64, AssetRow>)> {
    let mut ref_ids: Vec<i64> = rom_rows
        .iter()
        .filter_map(|r| r.active_thumbnail_ref_id)
        .filter(|&id| id > 0)
        .collect();
    ref_ids.sort_unstable();
    ref_ids.dedup();

    if ref_ids.is_empty() {
        return Ok((HashMap::new(), HashMap::new()));
    }

    let refs: Vec<RomAssetRefRow> =
        sqlx::query_as("SELECT id, rom_id, asset_id, match_kind, source_set_name, source_file_sha256, import_batch_id FROM rom_asset_refs WHERE id = ANY($1)")
            .bind(&ref_ids)
            .fetch_all(pool)
            .await
            .map_err(map_sqlx_error)?;

    let mut asset_ids: Vec<i64> = refs.iter().map(|r| r.asset_id).collect();
    asset_ids.sort_unstable();
    asset_ids.dedup();

    let assets: Vec<AssetRow> = if asset_ids.is_empty() {
        Vec::new()
    } else {
        sqlx::query_as("SELECT * FROM assets WHERE id = ANY($1)")
            .bind(&asset_ids)
            .fetch_all(pool)
            .await
            .map_err(map_sqlx_error)?
    };

    let ref_by_id = refs.into_iter().map(|r| (r.id, r)).collect();
    let asset_by_id = assets
        .into_iter()
        .map(|mut a| {
            a.sha256 = a.sha256.trim().to_string();
            (a.id, a)
        })
        .collect();

    Ok((ref_by_id, asset_by_id))
}

#[derive(Default)]
struct SerializeRomContext {
    owner_by_id: HashMap<i64, OwnerView>,
    favorite_ids: HashSet<i64>,
    version_counts: HashMap<i64, i64>,
}

async fn serialize_rom_rows(
    state: &AppState,
    rom_rows: &[RomRow],
    ctx: SerializeRomContext,
) -> AppResult<Vec<RomView>> {
    if rom_rows.is_empty() {
        return Ok(Vec::new());
    }

    let build_ids: Vec<i64> = rom_rows.iter().filter_map(|r| r.active_build_id).collect();
    let builds = hydrate_builds(state, &build_ids).await?;
    let (ref_by_id, asset_by_id) = thumbnail_details(state.pool(), rom_rows).await?;

    let mut views = Vec::with_capacity(rom_rows.len());
    for rom in rom_rows {
        let build = rom.active_build_id.and_then(|bid| builds.get(&bid));
        let primary_archive =
            build.and_then(|b| b.view.archives.iter().find(|a| a.role == "primary"));

        let candidate_ref = rom
            .active_thumbnail_ref_id
            .and_then(|rid| ref_by_id.get(&rid));
        let candidate_asset = candidate_ref.and_then(|r| asset_by_id.get(&r.asset_id));
        let thumbnail_asset = candidate_asset.filter(|a| a.kind == "thumbnail");
        let thumbnail_ref = if thumbnail_asset.is_some() {
            candidate_ref
        } else {
            None
        };

        views.push(RomView {
            id: rom.id,
            title: rom.title.clone(),
            platform: rom.platform.clone(),
            hardware_family: build_hardware_family(build),
            set_name: rom.set_name_normalized.clone(),
            set_name_normalized: rom.set_name_normalized.clone(),
            variant_kind: rom.variant_kind.clone(),
            dat_parent_set_name: rom.dat_parent_set_name.clone(),
            family_root_set_name: rom.family_root_set_name.clone(),
            version_label: rom.version_label.clone(),
            is_public: rom.is_public,
            user_id: rom.user_id,
            owner: ctx.owner_by_id.get(&rom.user_id).cloned(),
            parent_rom_id: rom.parent_rom_id,
            version_count: ctx.version_counts.get(&rom.id).copied(),
            is_favorite: ctx.favorite_ids.contains(&rom.id),
            build_id: build.map(|b| b.view.id),
            core_name: build.map(|b| b.view.core.name.clone()),
            core_version: build.map(|b| b.view.core.version.clone()),
            core_artifact_fingerprint: build.map(|b| b.view.core.artifact_fingerprint.clone()),
            compat_status: build.map(|b| b.view.compat_status.clone()),
            publication_mode: build.and_then(|b| b.view.publication_mode.clone()),
            archive_layout: build.map(|b| b.view.archive_layout.clone()),
            active_build: build.map(|b| b.view.clone()),
            thumbnail_url: thumbnail_asset
                .map(|a| format!("/api/roms/{}/thumbnail?v={}", rom.id, a.sha256)),
            thumbnail_match_kind: thumbnail_ref.map(|r| r.match_kind.clone()),
            thumbnail_source_set_name: thumbnail_ref.and_then(|r| r.source_set_name.clone()),
            file_name: primary_archive.map(|a| a.file_name.clone()),
            file_size: primary_archive.map(|a| a.file_size),
            created_at: rom.created_at,
            updated_at: rom.updated_at,
            removed_by_admin_at: rom.removed_by_admin_at,
        });
    }

    Ok(views)
}

async fn serialize_rom_by_id(state: &AppState, id: i64) -> AppResult<Option<RomView>> {
    let row: Option<RomRow> = sqlx::query_as("SELECT * FROM roms WHERE id = $1 LIMIT 1")
        .bind(id)
        .fetch_optional(state.pool())
        .await
        .map_err(map_sqlx_error)?;
    let Some(rom) = row else {
        return Ok(None);
    };
    let mut views = serialize_rom_rows(state, &[rom], SerializeRomContext::default()).await?;
    Ok(views.pop())
}

async fn child_counts_for(pool: &PgPool, parent_ids: &[i64]) -> AppResult<HashMap<i64, i64>> {
    if parent_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT parent_rom_id, COUNT(*)::BIGINT
         FROM roms
         WHERE status = $1 AND parent_rom_id = ANY($2)
         GROUP BY parent_rom_id",
    )
    .bind(STATUS_NORMAL)
    .bind(parent_ids)
    .fetch_all(pool)
    .await
    .map_err(map_sqlx_error)?;
    Ok(rows.into_iter().collect())
}

async fn favorite_set_for(
    pool: &PgPool,
    user: Option<&AuthenticatedUser>,
    rom_ids: &[i64],
) -> AppResult<HashSet<i64>> {
    let Some(u) = user else {
        return Ok(HashSet::new());
    };
    if rom_ids.is_empty() {
        return Ok(HashSet::new());
    }
    let rows: Vec<(i64,)> =
        sqlx::query_as("SELECT rom_id FROM favorites WHERE user_id = $1 AND rom_id = ANY($2)")
            .bind(u.id)
            .bind(rom_ids)
            .fetch_all(pool)
            .await
            .map_err(map_sqlx_error)?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

fn escape_ilike_pattern(raw: &str) -> String {
    let mut escaped = String::with_capacity(raw.len() + 4);
    for ch in raw.chars() {
        match ch {
            '\\' | '%' | '_' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            _ => escaped.push(ch),
        }
    }
    escaped
}

// ============================================================================
// Route 1: GET /api/roms/public
// ============================================================================

#[derive(Debug, Default, Deserialize)]
struct PublicRomsQuery {
    q: Option<String>,
    platform: Option<String>,
}

async fn list_public_roms(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<PublicRomsQuery>,
) -> AppResult<Json<Value>> {
    let q_trimmed = query.q.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let platform_norm = query
        .platform
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
        .map(str::to_ascii_lowercase);

    let ilike_pattern = q_trimmed.map(|q| format!("%{}%", escape_ilike_pattern(q)));

    let rows: Vec<RomWithOwnerRow> = match (ilike_pattern.as_deref(), platform_norm.as_deref()) {
        (None, None) => sqlx::query_as(
            "SELECT r.*, u.username AS owner_username
             FROM roms r
             INNER JOIN users u ON u.id = r.user_id
             WHERE r.status = $1 AND r.is_public = TRUE
             ORDER BY r.created_at DESC, r.id DESC",
        )
        .bind(STATUS_NORMAL)
        .fetch_all(state.pool())
        .await
        .map_err(map_sqlx_error)?,
        (Some(pattern), None) => sqlx::query_as(
            "SELECT r.*, u.username AS owner_username
             FROM roms r
             INNER JOIN users u ON u.id = r.user_id
             WHERE r.status = $1 AND r.is_public = TRUE
               AND (r.title ILIKE $2 OR r.set_name_normalized ILIKE $2)
             ORDER BY r.created_at DESC, r.id DESC",
        )
        .bind(STATUS_NORMAL)
        .bind(pattern)
        .fetch_all(state.pool())
        .await
        .map_err(map_sqlx_error)?,
        (None, Some(plat)) => sqlx::query_as(
            "SELECT r.*, u.username AS owner_username
             FROM roms r
             INNER JOIN users u ON u.id = r.user_id
             WHERE r.status = $1 AND r.is_public = TRUE
               AND r.platform = $2
             ORDER BY r.created_at DESC, r.id DESC",
        )
        .bind(STATUS_NORMAL)
        .bind(plat)
        .fetch_all(state.pool())
        .await
        .map_err(map_sqlx_error)?,
        (Some(pattern), Some(plat)) => sqlx::query_as(
            "SELECT r.*, u.username AS owner_username
             FROM roms r
             INNER JOIN users u ON u.id = r.user_id
             WHERE r.status = $1 AND r.is_public = TRUE
               AND r.platform = $2
               AND (r.title ILIKE $3 OR r.set_name_normalized ILIKE $3)
             ORDER BY r.created_at DESC, r.id DESC",
        )
        .bind(STATUS_NORMAL)
        .bind(plat)
        .bind(pattern)
        .fetch_all(state.pool())
        .await
        .map_err(map_sqlx_error)?,
    };

    let me = auth::optional_user(&state, &headers).await?;
    let mut owner_by_id = HashMap::new();
    let mut rom_rows = Vec::with_capacity(rows.len());
    for row in rows {
        owner_by_id
            .entry(row.rom.user_id)
            .or_insert_with(|| OwnerView {
                id: row.rom.user_id,
                username: row.owner_username,
            });
        rom_rows.push(row.rom);
    }

    let all_ids: Vec<i64> = rom_rows.iter().map(|r| r.id).collect();
    let root_ids: Vec<i64> = rom_rows
        .iter()
        .filter(|r| r.parent_rom_id.is_none())
        .map(|r| r.id)
        .collect();

    let favorite_ids = favorite_set_for(state.pool(), me.as_ref(), &all_ids).await?;
    let version_counts = child_counts_for(state.pool(), &root_ids).await?;

    let serialized = serialize_rom_rows(
        &state,
        &rom_rows,
        SerializeRomContext {
            owner_by_id,
            favorite_ids,
            version_counts,
        },
    )
    .await?;

    let filtered: Vec<RomView> = serialized.into_iter().filter(is_public_rom_view).collect();
    Ok(Json(json!({ "roms": filtered })))
}

// ============================================================================
// Route 2: GET /api/roms/mine
// ============================================================================

async fn list_my_roms(State(state): State<AppState>, headers: HeaderMap) -> AppResult<Json<Value>> {
    let me = auth::require_user(&state, &headers).await?;

    let user_quota_row: Option<(i64, Option<i64>, String)> =
        sqlx::query_as("SELECT used_bytes, quota_bytes, role FROM users WHERE id = $1 LIMIT 1")
            .bind(me.id)
            .fetch_optional(state.pool())
            .await
            .map_err(map_sqlx_error)?;

    let (fresh_used_bytes, fresh_quota_bytes, fresh_role) =
        user_quota_row.unwrap_or((me.used_bytes, me.quota_bytes, me.role.clone()));
    let default_quota = state.effective_default_user_quota_bytes().await?;
    let effective_quota =
        effective_user_quota_bytes(&fresh_role, fresh_quota_bytes, default_quota).unwrap_or(0);

    let rom_rows: Vec<RomRow> = sqlx::query_as(
        "SELECT * FROM roms
         WHERE status = $1 AND user_id = $2
         ORDER BY created_at DESC, id DESC",
    )
    .bind(STATUS_NORMAL)
    .bind(me.id)
    .fetch_all(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let all_ids: Vec<i64> = rom_rows.iter().map(|r| r.id).collect();
    let root_ids: Vec<i64> = rom_rows
        .iter()
        .filter(|r| r.parent_rom_id.is_none())
        .map(|r| r.id)
        .collect();

    let favorite_ids = favorite_set_for(state.pool(), Some(&me), &all_ids).await?;
    let version_counts = child_counts_for(state.pool(), &root_ids).await?;

    let views = serialize_rom_rows(
        &state,
        &rom_rows,
        SerializeRomContext {
            owner_by_id: HashMap::new(),
            favorite_ids,
            version_counts,
        },
    )
    .await?;

    Ok(Json(json!({
        "roms": views,
        "usedBytes": fresh_used_bytes,
        "quotaBytes": effective_quota,
    })))
}

// ============================================================================
// Route 3: GET /api/roms/trash
// ============================================================================

async fn list_trashed_roms(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> AppResult<Json<Value>> {
    let me = auth::require_user(&state, &headers).await?;
    let rom_rows: Vec<RomRow> = sqlx::query_as(
        "SELECT * FROM roms
         WHERE status = $1 AND user_id = $2
         ORDER BY updated_at DESC, id DESC",
    )
    .bind(STATUS_DELETED)
    .bind(me.id)
    .fetch_all(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let views = serialize_rom_rows(&state, &rom_rows, SerializeRomContext::default()).await?;
    Ok(Json(json!({ "roms": views })))
}

// ============================================================================
// Route 4: POST /api/roms/{id}/restore
// ============================================================================

async fn restore_rom(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
) -> AppResult<Response> {
    let me = auth::require_user(&state, &headers).await?;
    let id = parse_positive_id(&raw_id).ok_or_else(|| AppError::NotFound("不存在".into()))?;

    let mut tx = state.pool().begin().await.map_err(map_sqlx_error)?;

    let rom: Option<RomRow> = sqlx::query_as("SELECT * FROM roms WHERE id = $1 FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

    let Some(rom) = rom else {
        return Err(AppError::NotFound("不存在".into()));
    };
    if rom.user_id != me.id && me.role != "admin" {
        return Err(AppError::Forbidden("forbidden".into()));
    }

    if rom.status != STATUS_NORMAL {
        if rom.removed_by_admin_at.is_some() && me.role != "admin" {
            return Ok((
                StatusCode::FORBIDDEN,
                Json(json!({
                    "error": "该游戏已被管理员下架，无法自行恢复",
                    "code": "removed_by_admin",
                })),
            )
                .into_response());
        }

        let existing_active: Option<(i64, String, String, bool)> = sqlx::query_as(
            "SELECT id, title, file_name, is_public
             FROM roms
             WHERE user_id = $1 AND platform = $2 AND set_name_normalized = $3
               AND status = $4 AND id <> $5
             LIMIT 1",
        )
        .bind(rom.user_id)
        .bind(&rom.platform)
        .bind(&rom.set_name_normalized)
        .bind(STATUS_NORMAL)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

        if let Some((eid, etitle, efile_name, eis_public)) = existing_active {
            return Ok((
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "已存在同名在架游戏，无法恢复",
                    "code": "rom_exists",
                    "existing": {
                        "id": eid,
                        "title": etitle,
                        "fileName": efile_name,
                        "isPublic": eis_public,
                    }
                })),
            )
                .into_response());
        }

        sqlx::query(
            "UPDATE roms
             SET status = $1, removed_by_admin_at = NULL, updated_at = NOW()
             WHERE id = $2",
        )
        .bind(STATUS_NORMAL)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
    }

    tx.commit().await.map_err(map_sqlx_error)?;
    Ok((StatusCode::OK, Json(json!({ "ok": true }))).into_response())
}

// ============================================================================
// Route 5: GET /api/roms/{id}/versions
// ============================================================================

async fn list_rom_versions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
) -> AppResult<Json<Value>> {
    let Some(id) = parse_positive_id(&raw_id) else {
        return Ok(Json(json!({ "versions": [] })));
    };

    let seed: Option<RomRow> =
        sqlx::query_as("SELECT * FROM roms WHERE id = $1 AND status = $2 LIMIT 1")
            .bind(id)
            .bind(STATUS_NORMAL)
            .fetch_optional(state.pool())
            .await
            .map_err(map_sqlx_error)?;

    let Some(seed) = seed else {
        return Ok(Json(json!({ "versions": [] })));
    };

    let parent_id = seed.parent_rom_id.unwrap_or(seed.id);
    let rows: Vec<RomWithOwnerRow> = sqlx::query_as(
        "SELECT r.*, u.username AS owner_username
         FROM roms r
         INNER JOIN users u ON u.id = r.user_id
         WHERE r.status = $1 AND (r.id = $2 OR r.parent_rom_id = $2)
         ORDER BY r.id ASC",
    )
    .bind(STATUS_NORMAL)
    .bind(parent_id)
    .fetch_all(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let me = auth::optional_user(&state, &headers).await?;
    let mut owner_by_id = HashMap::new();
    let mut rom_rows = Vec::with_capacity(rows.len());
    for row in rows {
        owner_by_id
            .entry(row.rom.user_id)
            .or_insert_with(|| OwnerView {
                id: row.rom.user_id,
                username: row.owner_username,
            });
        rom_rows.push(row.rom);
    }

    let serialized = serialize_rom_rows(
        &state,
        &rom_rows,
        SerializeRomContext {
            owner_by_id,
            ..Default::default()
        },
    )
    .await?;

    let is_admin = me.as_ref().is_some_and(|u| u.role == "admin");
    let me_id = me.as_ref().map(|u| u.id);
    let versions: Vec<RomView> = serialized
        .into_iter()
        .filter(|rom| is_admin || Some(rom.user_id) == me_id || is_public_rom_view(rom))
        .collect();

    Ok(Json(json!({
        "parentId": parent_id,
        "versions": versions,
    })))
}

// ============================================================================
// Route 6, 7, 8: Favorites
// ============================================================================

async fn list_favorite_roms(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> AppResult<Json<Value>> {
    let me = auth::require_user(&state, &headers).await?;
    let rows: Vec<RomWithOwnerRow> = sqlx::query_as(
        "SELECT r.*, u.username AS owner_username
         FROM favorites f
         INNER JOIN roms r ON r.id = f.rom_id
         INNER JOIN users u ON u.id = r.user_id
         WHERE f.user_id = $1 AND r.status = $2
         ORDER BY f.created_at DESC, r.id DESC",
    )
    .bind(me.id)
    .bind(STATUS_NORMAL)
    .fetch_all(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let mut owner_by_id = HashMap::new();
    let mut favorite_ids = HashSet::with_capacity(rows.len());
    let mut rom_rows = Vec::with_capacity(rows.len());
    for row in rows {
        favorite_ids.insert(row.rom.id);
        owner_by_id
            .entry(row.rom.user_id)
            .or_insert_with(|| OwnerView {
                id: row.rom.user_id,
                username: row.owner_username,
            });
        rom_rows.push(row.rom);
    }

    let serialized = serialize_rom_rows(
        &state,
        &rom_rows,
        SerializeRomContext {
            owner_by_id,
            favorite_ids,
            ..Default::default()
        },
    )
    .await?;

    let is_admin = me.role == "admin";
    let filtered: Vec<RomView> = serialized
        .into_iter()
        .filter(|rom| is_admin || rom.user_id == me.id || is_public_rom_view(rom))
        .collect();

    Ok(Json(json!({ "roms": filtered })))
}

async fn add_favorite(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
) -> AppResult<Json<Value>> {
    let me = auth::require_user(&state, &headers).await?;
    let id = parse_positive_id(&raw_id).ok_or_else(|| AppError::NotFound("不存在".into()))?;

    let live_exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM roms WHERE id = $1 AND status = $2)")
            .bind(id)
            .bind(STATUS_NORMAL)
            .fetch_one(state.pool())
            .await
            .map_err(map_sqlx_error)?;

    if !live_exists {
        return Err(AppError::NotFound("不存在".into()));
    }

    let Some(rom_view) = serialize_rom_by_id(&state, id).await? else {
        return Err(AppError::NotFound("不存在".into()));
    };

    if me.role != "admin" && rom_view.user_id != me.id && !is_public_rom_view(&rom_view) {
        return Err(AppError::Forbidden("forbidden".into()));
    }

    sqlx::query(
        "INSERT INTO favorites (user_id, rom_id)
         VALUES ($1, $2)
         ON CONFLICT (user_id, rom_id) DO NOTHING",
    )
    .bind(me.id)
    .bind(id)
    .execute(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    Ok(Json(json!({ "ok": true, "isFavorite": true })))
}

async fn remove_favorite(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
) -> AppResult<Json<Value>> {
    let me = auth::require_user(&state, &headers).await?;
    if let Some(id) = parse_positive_id(&raw_id) {
        sqlx::query("DELETE FROM favorites WHERE user_id = $1 AND rom_id = $2")
            .bind(me.id)
            .bind(id)
            .execute(state.pool())
            .await
            .map_err(map_sqlx_error)?;
    }
    Ok(Json(json!({ "ok": true, "isFavorite": false })))
}

// ============================================================================
// Route 9: POST /api/roms/upload (True 64 KiB Streaming Multipart + Quota)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConflictPolicy {
    Ask,
    Overwrite,
    Rename,
}

impl ConflictPolicy {
    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "ask" => Some(Self::Ask),
            "overwrite" => Some(Self::Overwrite),
            "rename" => Some(Self::Rename),
            _ => None,
        }
    }
}

enum UploadOutcome {
    Created(Box<RomView>),
    ConflictExists {
        id: i64,
        title: String,
        file_name: String,
        is_public: bool,
    },
}

struct UploadedCasFile {
    stored: StoredCasBlob,
    file_name: String,
}

fn format_max_upload_limit_msg(max_upload_bytes: u64) -> String {
    let mb = (max_upload_bytes as f64 / (1024.0 * 1024.0))
        .round()
        .max(1.0) as u64;
    format!("文件超过 {mb}MB")
}

fn has_zip_extension(file_name: &str) -> bool {
    let base = file_name.rsplit(['/', '\\']).next().unwrap_or(file_name);
    base.rfind('.')
        .is_some_and(|idx| idx > 0 && base[idx..].eq_ignore_ascii_case(".zip"))
}

fn validate_zip_archive_path(path: std::path::PathBuf) -> AppResult<()> {
    let file = std::fs::File::open(&path)
        .map_err(|_| AppError::BadRequest("压缩包无法读取或已损坏".into()))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|_| AppError::BadRequest("无效或已损坏的 ZIP 压缩包".into()))?;
    let count = archive.len();
    if count == 0 {
        return Err(AppError::BadRequest("ZIP 压缩包内没有文件".into()));
    }
    if count > MAX_ZIP_ENTRIES {
        return Err(AppError::BadRequest("ZIP 压缩包内文件数量过多".into()));
    }

    let mut total_uncompressed: u64 = 0;
    let mut total_compressed: u64 = 0;
    for i in 0..count {
        let entry = archive
            .by_index_raw(i)
            .map_err(|_| AppError::BadRequest("ZIP 压缩包结构损坏".into()))?;
        let name = entry.name();
        if name.starts_with('/')
            || name.starts_with('\\')
            || name.contains(':')
            || name.split(['/', '\\']).any(|seg| seg == "..")
        {
            return Err(AppError::BadRequest("ZIP 压缩包包含不安全路径".into()));
        }
        let uncomp = entry.size();
        let comp = entry.compressed_size();
        total_uncompressed = total_uncompressed
            .checked_add(uncomp)
            .ok_or_else(|| AppError::BadRequest("ZIP 压缩包解压体积超限".into()))?;
        total_compressed = total_compressed.saturating_add(comp);
        if total_uncompressed > MAX_ZIP_UNCOMPRESSED_BYTES {
            return Err(AppError::BadRequest("ZIP 压缩包解压后超过 2GB 上限".into()));
        }
    }

    if total_uncompressed > MAX_ZIP_BOMB_THRESHOLD_BYTES
        && total_compressed > 0
        && total_uncompressed / total_compressed > MAX_ZIP_BOMB_RATIO
    {
        return Err(AppError::BadRequest(
            "ZIP 压缩包解压比例异常，已拒绝上传".into(),
        ));
    }

    Ok(())
}

async fn validate_uploaded_zip(state: &AppState, stored: &StoredCasBlob) -> AppResult<()> {
    if stored.size < 4 {
        return Err(AppError::BadRequest("无效或已损坏的 ZIP 压缩包".into()));
    }
    if let Some(local_path) = state.blob_store().local_path(&stored.key) {
        return tokio::task::spawn_blocking(move || validate_zip_archive_path(local_path))
            .await
            .map_err(|e| AppError::Internal(format!("zip validation task join error: {e}")))?;
    }

    // Object-store fallback (S3): verify ZIP local file header magic bytes via Range read
    let slice = state
        .blob_store()
        .open_range(&stored.key, Some("bytes=0-3"))
        .await
        .map_err(AppError::from)?;
    use futures_util::StreamExt as _;
    let mut header_bytes = Vec::with_capacity(4);
    let mut s = slice.stream;
    while let Some(chunk) = s.next().await {
        let b = chunk.map_err(|e| AppError::Internal(format!("failed to read zip header: {e}")))?;
        header_bytes.extend_from_slice(&b);
        if header_bytes.len() >= 4 {
            break;
        }
    }
    let valid_magic = header_bytes.starts_with(b"PK\x03\x04")
        || header_bytes.starts_with(b"PK\x05\x06")
        || header_bytes.starts_with(b"PK\x07\x08");
    if !valid_magic {
        return Err(AppError::BadRequest("无效或已损坏的 ZIP 压缩包".into()));
    }
    Ok(())
}

async fn read_bounded_text_field(
    field: &mut axum::extract::multipart::Field<'_>,
    max_bytes: usize,
) -> Result<String, AppError> {
    let mut buf = Vec::new();
    while let Some(chunk) = field
        .chunk()
        .await
        .map_err(|e| AppError::BadRequest(format!("无效的上传字段: {e}")))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(AppError::BadRequest("表单文本字段过长".into()));
        }
        buf.extend_from_slice(&chunk);
    }
    String::from_utf8(buf).map_err(|_| AppError::BadRequest("表单字段不是有效的 UTF-8 文本".into()))
}

async fn stream_multipart_file_to_cas(
    state: &AppState,
    mut field: axum::extract::multipart::Field<'_>,
    max_allowed_stream_bytes: u64,
    max_upload_bytes: u64,
    quota_capped: bool,
) -> AppResult<UploadedCasFile> {
    let Some(raw_file_name) = field
        .file_name()
        .map(str::to_string)
        .filter(|s| !s.trim().is_empty())
    else {
        return Err(AppError::BadRequest("未收到文件".into()));
    };

    if sanitize_runtime_archive_file_name(&raw_file_name).is_none() {
        return Err(AppError::BadRequest("文件名过长或包含非法字符".into()));
    }

    // Never trust client-supplied Content-Type for ROM archives
    let mime_type = "application/octet-stream";

    let (tx, mut rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(2);
    let byte_stream: ByteStream =
        Box::pin(futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx)));
    let blob_store = Arc::clone(state.blob_store());

    let mut multipart_err: Option<axum::extract::multipart::MultipartError> = None;
    let put_fut = blob_store.put_cas_stream(byte_stream, max_allowed_stream_bytes, Some(mime_type));
    tokio::pin!(put_fut);

    let stored_res = {
        let pump_fut = async {
            loop {
                match field.chunk().await {
                    Ok(Some(chunk)) => {
                        if tx.send(Ok(chunk)).await.is_err() {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(err) => {
                        let msg = err.to_string();
                        multipart_err = Some(err);
                        let _ = tx.send(Err(std::io::Error::other(msg))).await;
                        break;
                    }
                }
            }
            drop(tx);
        };
        tokio::pin!(pump_fut);

        let mut pump_done = false;
        loop {
            tokio::select! {
                res = &mut put_fut => {
                    break res;
                }
                () = &mut pump_fut, if !pump_done => {
                    pump_done = true;
                }
            }
        }
    };

    match stored_res {
        Ok(stored) => Ok(UploadedCasFile {
            stored,
            file_name: raw_file_name,
        }),
        Err(StorageError::PayloadTooLarge { .. }) => {
            if quota_capped {
                Err(AppError::PayloadTooLarge("超出剩余存储配额".into()))
            } else {
                Err(AppError::PayloadTooLarge(format_max_upload_limit_msg(
                    max_upload_bytes,
                )))
            }
        }
        Err(other_err) => {
            if let Some(m_err) = multipart_err {
                if m_err.status() == StatusCode::PAYLOAD_TOO_LARGE {
                    if quota_capped {
                        return Err(AppError::PayloadTooLarge("超出剩余存储配额".into()));
                    }
                    return Err(AppError::PayloadTooLarge(format_max_upload_limit_msg(
                        max_upload_bytes,
                    )));
                }
                return Err(AppError::BadRequest(format!("无效的上传请求: {m_err}")));
            }
            Err(AppError::from(other_err))
        }
    }
}

async fn default_enabled_core_for(
    pool: &PgPool,
    platform: &str,
) -> AppResult<Option<CoreArtifactRow>> {
    let Some(core_name) = platform_default_core(platform) else {
        return Ok(None);
    };
    let core: Option<CoreArtifactRow> = sqlx::query_as(
        "SELECT * FROM core_artifacts
         WHERE core_name = $1 AND is_enabled = TRUE
         ORDER BY created_at DESC, id DESC
         LIMIT 1",
    )
    .bind(core_name)
    .fetch_optional(pool)
    .await
    .map_err(map_sqlx_error)?;
    Ok(core)
}

async fn upload_rom(State(state): State<AppState>, req: Request) -> AppResult<Response> {
    let me = auth::require_user(&state, req.headers()).await?;
    if let Err(retry_after_secs) = state.inner.upload_limiter.check(&format!("user:{}", me.id)) {
        return Err(AppError::RateLimited { retry_after_secs });
    }

    let user_row: Option<(i64, Option<i64>, String)> =
        sqlx::query_as("SELECT used_bytes, quota_bytes, role FROM users WHERE id = $1 LIMIT 1")
            .bind(me.id)
            .fetch_optional(state.pool())
            .await
            .map_err(map_sqlx_error)?;
    let (fresh_used, fresh_quota, fresh_role) =
        user_row.unwrap_or((me.used_bytes, me.quota_bytes, me.role.clone()));

    let max_upload_bytes = state.config().max_upload_bytes;
    let default_quota = state.effective_default_user_quota_bytes().await?;
    let effective_quota = effective_user_quota_bytes(&fresh_role, fresh_quota, default_quota);

    let mut multipart = Multipart::from_request(req, &state)
        .await
        .map_err(|e| AppError::BadRequest(format!("无效的上传请求: {e}")))?;

    let mut platform_raw: Option<String> = None;
    let mut title_raw: Option<String> = None;
    let mut parent_rom_id_raw: Option<String> = None;
    let mut version_label_raw: Option<String> = None;
    let mut is_public_raw: Option<String> = None;
    let mut on_conflict = ConflictPolicy::Ask;
    let mut uploaded_file: Option<UploadedCasFile> = None;

    loop {
        let next_field = match multipart.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(m_err) => {
                if m_err.status() == StatusCode::PAYLOAD_TOO_LARGE {
                    if let Some(limit) = effective_quota {
                        let remaining = limit - fresh_used;
                        if remaining <= 0 {
                            return Err(AppError::PayloadTooLarge("存储配额已满".into()));
                        }
                        if (remaining as u64) < max_upload_bytes {
                            return Err(AppError::PayloadTooLarge("超出剩余存储配额".into()));
                        }
                    }
                    return Err(AppError::PayloadTooLarge(format_max_upload_limit_msg(
                        max_upload_bytes,
                    )));
                }
                return Err(AppError::BadRequest(format!("无效的上传请求: {m_err}")));
            }
        };

        let mut field = next_field;
        let field_name = field.name().unwrap_or_default().to_string();

        match field_name.as_str() {
            "file" => {
                if uploaded_file.is_some() {
                    return Err(AppError::BadRequest("每次只能上传一个文件".into()));
                }
                let (max_allowed_stream_bytes, quota_capped) = if let Some(limit) = effective_quota
                {
                    let remaining = limit - fresh_used;
                    if remaining <= 0 {
                        return Err(AppError::PayloadTooLarge("存储配额已满".into()));
                    }
                    let rem_u64 = remaining as u64;
                    if rem_u64 < max_upload_bytes {
                        (rem_u64, true)
                    } else {
                        (max_upload_bytes, false)
                    }
                } else {
                    (max_upload_bytes, false)
                };

                let up = stream_multipart_file_to_cas(
                    &state,
                    field,
                    max_allowed_stream_bytes,
                    max_upload_bytes,
                    quota_capped,
                )
                .await?;
                uploaded_file = Some(up);
            }
            "onConflict" => {
                if uploaded_file.is_some() {
                    return Err(AppError::BadRequest(
                        "onConflict 字段必须排在 file 字段之前".into(),
                    ));
                }
                let v = read_bounded_text_field(&mut field, MAX_TEXT_FIELD_BYTES).await?;
                on_conflict = ConflictPolicy::parse(&v)
                    .ok_or_else(|| AppError::BadRequest("无效的冲突处理方式".into()))?;
            }
            "platform" => {
                platform_raw =
                    Some(read_bounded_text_field(&mut field, MAX_TEXT_FIELD_BYTES).await?);
            }
            "title" => {
                title_raw = Some(read_bounded_text_field(&mut field, MAX_TEXT_FIELD_BYTES).await?);
            }
            "parentRomId" => {
                parent_rom_id_raw =
                    Some(read_bounded_text_field(&mut field, MAX_TEXT_FIELD_BYTES).await?);
            }
            "versionLabel" => {
                version_label_raw =
                    Some(read_bounded_text_field(&mut field, MAX_TEXT_FIELD_BYTES).await?);
            }
            "isPublic" => {
                is_public_raw =
                    Some(read_bounded_text_field(&mut field, MAX_TEXT_FIELD_BYTES).await?);
            }
            _ => {}
        }
    }

    let Some(up) = uploaded_file else {
        return Err(AppError::BadRequest("未收到文件".into()));
    };

    let outcome = finalize_rom_upload(
        &state,
        &me,
        &up,
        platform_raw.as_deref().unwrap_or(""),
        title_raw.as_deref().unwrap_or(""),
        parent_rom_id_raw.as_deref(),
        version_label_raw.as_deref(),
        is_public_raw.as_deref(),
        on_conflict,
        default_quota,
    )
    .await?;

    match outcome {
        UploadOutcome::Created(rom_view) => Ok((StatusCode::OK, Json(rom_view)).into_response()),
        UploadOutcome::ConflictExists {
            id,
            title,
            file_name,
            is_public,
        } => Ok((
            StatusCode::CONFLICT,
            Json(json!({
                "error": "已存在同名游戏",
                "code": "rom_exists",
                "existing": {
                    "id": id,
                    "title": title,
                    "fileName": file_name,
                    "isPublic": is_public,
                }
            })),
        )
            .into_response()),
    }
}

#[allow(clippy::too_many_arguments)]
async fn finalize_rom_upload(
    state: &AppState,
    me: &AuthenticatedUser,
    up: &UploadedCasFile,
    platform_raw: &str,
    title_raw: &str,
    parent_rom_id_raw: Option<&str>,
    version_label_raw: Option<&str>,
    is_public_raw: Option<&str>,
    on_conflict: ConflictPolicy,
    default_quota: i64,
) -> AppResult<UploadOutcome> {
    let platform = platform_raw.trim();
    if !is_allowed_platform(platform) {
        return Err(AppError::BadRequest("不支持的平台".into()));
    }

    if up.stored.size == 0 {
        return Err(AppError::BadRequest("不能上传空文件".into()));
    }

    if !is_allowed_extension_for_platform(platform, &up.file_name) {
        return Err(AppError::BadRequest("文件扩展名与所选平台不匹配".into()));
    }

    if has_zip_extension(&up.file_name) {
        validate_uploaded_zip(state, &up.stored).await?;
    }

    let mut core = default_enabled_core_for(state.pool(), platform)
        .await?
        .ok_or_else(|| AppError::Conflict("该平台尚未配置可用核心".into()))?;

    let explicit_title = {
        let t = title_raw.trim();
        if t.is_empty() { None } else { Some(t) }
    };
    let title_candidate = explicit_title.unwrap_or(up.file_name.as_str());
    let title_char_len = title_candidate.chars().count();
    if !(1..=128).contains(&title_char_len) {
        return Err(AppError::BadRequest("标题格式不正确".into()));
    }
    let title = title_candidate.to_string();

    let mut parent_rom_id: Option<i64> = None;
    let mut version_label: Option<String> = None;
    let mut runtime_parent_build: Option<RomBuildRow> = None;
    let mut dat_parent_set_name: Option<String> = None;
    let mut family_root_set_name: Option<String> = None;

    if let Some(raw_pid) = parent_rom_id_raw
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "0" && !s.eq_ignore_ascii_case("null"))
    {
        let pid = raw_pid
            .parse::<i64>()
            .ok()
            .filter(|&n| n > 0)
            .ok_or_else(|| AppError::BadRequest("父 ROM 不存在".into()))?;

        let parent: Option<RomRow> =
            sqlx::query_as("SELECT * FROM roms WHERE id = $1 AND status = $2 LIMIT 1")
                .bind(pid)
                .bind(STATUS_NORMAL)
                .fetch_optional(state.pool())
                .await
                .map_err(map_sqlx_error)?;

        let Some(parent) = parent else {
            return Err(AppError::BadRequest("父 ROM 不存在".into()));
        };
        if parent.platform != platform {
            return Err(AppError::BadRequest("父 ROM 平台不匹配".into()));
        }
        // Only the owner or an admin may attach variants to a game
        if parent.user_id != me.id && me.role != "admin" {
            return Err(AppError::Forbidden("不能将变体挂到他人的游戏下".into()));
        }
        if parent.parent_rom_id.is_some() {
            return Err(AppError::BadRequest("不支持嵌套版本".into()));
        }

        let p_build: Option<RomBuildRow> = match parent.active_build_id {
            Some(bid) => sqlx::query_as("SELECT * FROM rom_builds WHERE id = $1 LIMIT 1")
                .bind(bid)
                .fetch_optional(state.pool())
                .await
                .map_err(map_sqlx_error)?,
            None => None,
        };
        let Some(p_build) = p_build.filter(|b| b.rom_id == parent.id) else {
            return Err(AppError::Conflict("父 ROM 尚未配置可运行构建".into()));
        };

        let p_core: Option<CoreArtifactRow> =
            sqlx::query_as("SELECT * FROM core_artifacts WHERE id = $1 LIMIT 1")
                .bind(p_build.core_artifact_id)
                .fetch_optional(state.pool())
                .await
                .map_err(map_sqlx_error)?;
        let Some(p_core) = p_core else {
            return Err(AppError::Conflict("父 ROM 的核心构建不存在".into()));
        };

        core = p_core;
        parent_rom_id = Some(parent.id);
        runtime_parent_build = Some(p_build);
        dat_parent_set_name = Some(parent.set_name_normalized.clone());
        family_root_set_name = Some(
            parent
                .family_root_set_name
                .unwrap_or_else(|| parent.set_name_normalized.clone()),
        );
        let raw_vlabel = version_label_raw.unwrap_or("").trim();
        let truncated_vlabel: String = raw_vlabel.chars().take(64).collect();
        version_label = Some(if truncated_vlabel.is_empty() {
            "变体".to_string()
        } else {
            truncated_vlabel
        });
    }

    let explicit_is_public = is_public_raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s == "1" || s.eq_ignore_ascii_case("true"));
    let allow_setting = state.get_setting("allowUserPublicUpload").await?;
    let allow_public = allow_setting == "1" || allow_setting.eq_ignore_ascii_case("true");
    let can_publish = can_publish_manual_rom(&me.role, allow_public);

    let base_set_name = canonical_set_name(&up.file_name);
    let runtime_parent_fp = runtime_parent_build
        .as_ref()
        .map(|b| b.build_fingerprint.trim().to_string());

    let content_manifest_sha256 = hash_canonical_library_json(&json!({
        "schemaVersion": 1,
        "kind": "manual-opaque-v1",
        "archiveName": up.file_name,
        "archiveSize": up.stored.size,
        "archiveSha256": up.stored.sha256,
        "runtimeParentBuildFingerprint": runtime_parent_fp,
    }));

    let mut tx = state.pool().begin().await.map_err(map_sqlx_error)?;

    sqlx::query(
        "SET CONSTRAINTS roms_active_build_ownership_fk, roms_active_thumbnail_ownership_fk DEFERRED",
    )
    .execute(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;

    let (locked_used, locked_quota, locked_role): (i64, Option<i64>, String) =
        sqlx::query_as("SELECT used_bytes, quota_bytes, role FROM users WHERE id = $1 FOR UPDATE")
            .bind(me.id)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;

    // Acquire per-asset advisory lock and confirm the blob still exists before registering references
    lock_asset_xact(&mut *tx, &up.stored.sha256)
        .await
        .map_err(AppError::from)?;
    if !state
        .blob_store()
        .key_exists(&up.stored.key)
        .await
        .map_err(AppError::from)?
    {
        return Err(AppError::Conflict("上传的文件已失效，请重新上传".into()));
    }

    let existing_active: Option<RomRow> = sqlx::query_as(
        "SELECT * FROM roms
         WHERE user_id = $1 AND platform = $2 AND set_name_normalized = $3 AND status = $4
         FOR UPDATE",
    )
    .bind(me.id)
    .bind(platform)
    .bind(&base_set_name)
    .bind(STATUS_NORMAL)
    .fetch_optional(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;

    let mut set_name = base_set_name.clone();
    let (rom, is_overwrite) = match (existing_active, on_conflict) {
        (Some(existing), ConflictPolicy::Ask) => {
            return Ok(UploadOutcome::ConflictExists {
                id: existing.id,
                title: existing.title,
                file_name: existing.file_name,
                is_public: existing.is_public,
            });
        }
        (Some(existing), ConflictPolicy::Overwrite) => {
            if existing.parent_rom_id != parent_rom_id {
                return Err(AppError::Conflict("同名 ROM 已存在且版本归属不同".into()));
            }
            (existing, true)
        }
        (Some(_), ConflictPolicy::Rename) => {
            let mut chosen = None;
            for n in 2..=999 {
                let candidate = append_set_name_suffix(&base_set_name, &format!("_{n}"));
                let taken: bool = sqlx::query_scalar(
                    "SELECT EXISTS(
                        SELECT 1 FROM roms
                        WHERE user_id = $1 AND platform = $2 AND set_name_normalized = $3 AND status = $4
                    )",
                )
                .bind(me.id)
                .bind(platform)
                .bind(&candidate)
                .bind(STATUS_NORMAL)
                .fetch_one(&mut *tx)
                .await
                .map_err(map_sqlx_error)?;
                if !taken {
                    chosen = Some(candidate);
                    break;
                }
            }
            let unique_set_name = chosen.unwrap_or_else(|| {
                let suffix = format!("_{}", hex::encode(rand::random::<[u8; 4]>()));
                append_set_name_suffix(&base_set_name, &suffix)
            });
            set_name = unique_set_name;
            let root_set = family_root_set_name
                .clone()
                .unwrap_or_else(|| set_name.clone());
            let initial_is_public = explicit_is_public.unwrap_or(false) && can_publish;
            let inserted = sqlx::query_as::<_, RomRow>(
                "INSERT INTO roms (
                    user_id, title, platform, file_name, file_path, file_size,
                    is_public, parent_rom_id, set_name_normalized,
                    dat_parent_set_name, family_root_set_name, version_label, status
                 )
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
                 RETURNING *",
            )
            .bind(me.id)
            .bind(&title)
            .bind(platform)
            .bind(&up.file_name)
            .bind(&up.stored.key)
            .bind(up.stored.size as i64)
            .bind(initial_is_public)
            .bind(parent_rom_id)
            .bind(&set_name)
            .bind(&dat_parent_set_name)
            .bind(&root_set)
            .bind(&version_label)
            .bind(STATUS_NORMAL)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;
            (inserted, false)
        }
        (None, _) => {
            let root_set = family_root_set_name
                .clone()
                .unwrap_or_else(|| set_name.clone());
            let initial_is_public = explicit_is_public.unwrap_or(false) && can_publish;
            let inserted = sqlx::query_as::<_, RomRow>(
                "INSERT INTO roms (
                    user_id, title, platform, file_name, file_path, file_size,
                    is_public, parent_rom_id, set_name_normalized,
                    dat_parent_set_name, family_root_set_name, version_label, status
                 )
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
                 RETURNING *",
            )
            .bind(me.id)
            .bind(&title)
            .bind(platform)
            .bind(&up.file_name)
            .bind(&up.stored.key)
            .bind(up.stored.size as i64)
            .bind(initial_is_public)
            .bind(parent_rom_id)
            .bind(&set_name)
            .bind(&dat_parent_set_name)
            .bind(&root_set)
            .bind(&version_label)
            .bind(STATUS_NORMAL)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;
            (inserted, false)
        }
    };

    if let Some(ref p_build) = runtime_parent_build {
        let current_parent_build_id: Option<Option<i64>> =
            sqlx::query_scalar("SELECT active_build_id FROM roms WHERE id = $1")
                .bind(parent_rom_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_sqlx_error)?;
        if current_parent_build_id.flatten() != Some(p_build.id) {
            return Err(AppError::Conflict("父 ROM 的活动构建已更新，请重试".into()));
        }
    }

    let asset = ensure_asset_record(
        &mut *tx,
        "rom",
        up.stored.storage_backend,
        &up.stored.key,
        Some("application/octet-stream"),
        up.stored.size as i64,
        &up.stored.sha256,
    )
    .await?;

    let archive_layout = if runtime_parent_build.is_some() {
        "split"
    } else {
        "standalone"
    };
    let build_fingerprint = compute_build_fingerprint(&BuildIdentity {
        logical_rom_scope: format!("manual:rom:{}", rom.id),
        set_name_normalized: set_name.clone(),
        core_artifact_fingerprint: core.artifact_fingerprint.trim().to_string(),
        archive_sha256: Some(up.stored.sha256.clone()),
        content_manifest_sha256: content_manifest_sha256.clone(),
        archive_layout: archive_layout.to_string(),
        runtime_parent_build_fingerprint: runtime_parent_fp,
        bios_manifest_sha256: trim_opt_char64(&core.bios_manifest_sha256),
    })?;

    let existing_build: Option<RomBuildRow> =
        sqlx::query_as("SELECT * FROM rom_builds WHERE build_fingerprint = $1 LIMIT 1")
            .bind(&build_fingerprint)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;

    let build = if let Some(b) = existing_build {
        b
    } else {
        let details = json!({
            "sourceKind": "manual",
            "runtimeArchiveFileName": sanitize_runtime_archive_file_name(&up.file_name),
        });
        sqlx::query_as::<_, RomBuildRow>(
            "INSERT INTO rom_builds (
                rom_id, core_artifact_id, archive_asset_id, archive_sha256,
                content_manifest_sha256, build_fingerprint, static_status,
                static_failure_details_json, archive_layout, runtime_parent_build_id
             )
             VALUES ($1, $2, $3, $4, $5, $6, 'complete', $7, $8, $9)
             RETURNING *",
        )
        .bind(rom.id)
        .bind(core.id)
        .bind(asset.id)
        .bind(&up.stored.sha256)
        .bind(&content_manifest_sha256)
        .bind(&build_fingerprint)
        .bind(SqlxJson(details))
        .bind(archive_layout)
        .bind(runtime_parent_build.as_ref().map(|b| b.id))
        .fetch_one(&mut *tx)
        .await
        .map_err(map_sqlx_error)?
    };

    let build_is_manual =
        is_manual_build_details(build.static_failure_details_json.as_ref().map(|j| &j.0));
    let effective_is_public = if is_overwrite {
        match explicit_is_public {
            Some(want_pub) => want_pub && can_publish && build_is_manual,
            None => rom.is_public && build_is_manual,
        }
    } else {
        explicit_is_public.unwrap_or(false) && can_publish && build_is_manual
    };
    let next_title = if is_overwrite && explicit_title.is_none() {
        &rom.title
    } else {
        &title
    };
    let next_version_label = if parent_rom_id.is_some() {
        version_label
    } else {
        rom.version_label.clone()
    };

    sqlx::query(
        "UPDATE roms
         SET title = $1,
             file_name = $2,
             file_path = $3,
             file_size = $4,
             version_label = $5,
             is_public = $6,
             active_build_id = $7,
             status = $8,
             updated_at = NOW()
         WHERE id = $9",
    )
    .bind(next_title)
    .bind(&up.file_name)
    .bind(&up.stored.key)
    .bind(up.stored.size as i64)
    .bind(&next_version_label)
    .bind(effective_is_public)
    .bind(build.id)
    .bind(STATUS_NORMAL)
    .bind(rom.id)
    .execute(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;

    let recomputed_used_bytes = recompute_user_used_bytes(&mut tx, me.id)
        .await
        .map_err(AppError::from)?;

    if let Some(limit) = effective_user_quota_bytes(&locked_role, locked_quota, default_quota)
        && recomputed_used_bytes > limit
    {
        if locked_used >= limit {
            return Err(AppError::PayloadTooLarge("存储配额已满".into()));
        }
        return Err(AppError::PayloadTooLarge("超出剩余存储配额".into()));
    }

    tx.commit().await.map_err(map_sqlx_error)?;
    auth::invalidate_cached_user_state(state, me.id).await;

    let view = serialize_rom_by_id(state, rom.id)
        .await?
        .ok_or_else(|| AppError::NotFound("不存在".into()))?;
    Ok(UploadOutcome::Created(Box::new(view)))
}

// ============================================================================
// Route 10: GET & PATCH /api/roms/{id}
// ============================================================================

async fn get_rom_detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
) -> AppResult<Json<RomView>> {
    let id = parse_positive_id(&raw_id).ok_or_else(|| AppError::NotFound("不存在".into()))?;
    let row: Option<RomWithOwnerRow> = sqlx::query_as(
        "SELECT r.*, u.username AS owner_username
         FROM roms r
         INNER JOIN users u ON u.id = r.user_id
         WHERE r.id = $1 AND r.status = $2
         LIMIT 1",
    )
    .bind(id)
    .bind(STATUS_NORMAL)
    .fetch_optional(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let Some(row) = row else {
        return Err(AppError::NotFound("不存在".into()));
    };

    let me = auth::optional_user(&state, &headers).await?;
    let mut owner_by_id = HashMap::new();
    owner_by_id.insert(
        row.rom.user_id,
        OwnerView {
            id: row.rom.user_id,
            username: row.owner_username,
        },
    );
    let favorite_ids = favorite_set_for(state.pool(), me.as_ref(), &[id]).await?;
    let version_counts = if row.rom.parent_rom_id.is_none() {
        child_counts_for(state.pool(), &[id]).await?
    } else {
        HashMap::new()
    };

    let mut views = serialize_rom_rows(
        &state,
        &[row.rom],
        SerializeRomContext {
            owner_by_id,
            favorite_ids,
            version_counts,
        },
    )
    .await?;
    let view = views
        .pop()
        .ok_or_else(|| AppError::NotFound("不存在".into()))?;

    let is_owner_or_admin = me
        .as_ref()
        .is_some_and(|u| u.role == "admin" || u.id == view.user_id);
    if !is_owner_or_admin && !is_public_rom_view(&view) {
        return if me.is_some() {
            Err(AppError::Forbidden("forbidden".into()))
        } else {
            Err(AppError::Unauthorized("请先登录".into()))
        };
    }

    Ok(Json(view))
}

async fn update_rom(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
    body_bytes: Bytes,
) -> AppResult<Json<RomView>> {
    let me = auth::require_user(&state, &headers).await?;
    let id = parse_positive_id(&raw_id).ok_or_else(|| AppError::NotFound("不存在".into()))?;

    let rom: Option<RomRow> =
        sqlx::query_as("SELECT * FROM roms WHERE id = $1 AND status = $2 LIMIT 1")
            .bind(id)
            .bind(STATUS_NORMAL)
            .fetch_optional(state.pool())
            .await
            .map_err(map_sqlx_error)?;

    let Some(rom) = rom else {
        return Err(AppError::NotFound("不存在".into()));
    };
    if rom.user_id != me.id && me.role != "admin" {
        return Err(AppError::Forbidden("forbidden".into()));
    }

    let payload: Value = serde_json::from_slice(&body_bytes)
        .map_err(|_| AppError::BadRequest("请求体不是有效的 JSON".into()))?;

    let mut next_title: Option<String> = None;
    if let Some(raw_title) = payload.get("title").and_then(Value::as_str) {
        let trimmed = raw_title.trim();
        if !trimmed.is_empty() {
            next_title = Some(trimmed.chars().take(128).collect());
        }
    }

    let mut next_is_public: Option<bool> = None;
    if let Some(want_public) = payload.get("isPublic").and_then(Value::as_bool) {
        if want_public {
            let current_view = serialize_rom_by_id(&state, id)
                .await?
                .ok_or_else(|| AppError::NotFound("不存在".into()))?;
            if current_view.compat_status.as_deref() != Some("ready") {
                if current_view.publication_mode.as_deref() == Some("manual") {
                    let allow_setting = state.get_setting("allowUserPublicUpload").await?;
                    let allow = allow_setting == "1" || allow_setting.eq_ignore_ascii_case("true");
                    if !can_publish_manual_rom(&me.role, allow) {
                        return Err(AppError::Forbidden(
                            "当前仅管理员可公开未验证的手动上传 ROM".into(),
                        ));
                    }
                } else {
                    return Err(AppError::Conflict("构建尚未通过验证，不能公开".into()));
                }
            }
        }
        next_is_public = Some(want_public);
    }

    if next_title.is_some() || next_is_public.is_some() {
        sqlx::query(
            "UPDATE roms
             SET title = COALESCE($1, title),
                 is_public = COALESCE($2, is_public),
                 updated_at = NOW()
             WHERE id = $3",
        )
        .bind(&next_title)
        .bind(next_is_public)
        .bind(id)
        .execute(state.pool())
        .await
        .map_err(map_sqlx_error)?;
    }

    let updated = serialize_rom_by_id(&state, id)
        .await?
        .ok_or_else(|| AppError::NotFound("不存在".into()))?;
    Ok(Json(updated))
}

// ============================================================================
// Route 11: POST /api/roms/{id}/thumbnail
// ============================================================================

async fn read_thumbnail_body(state: &AppState, req: Request) -> AppResult<Bytes> {
    let is_multipart = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("multipart/form-data"));

    if is_multipart {
        let mut multipart = Multipart::from_request(req, state)
            .await
            .map_err(|e| AppError::BadRequest(format!("无效的上传请求: {e}")))?;

        while let Some(mut field) = multipart.next_field().await.map_err(|e| {
            if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
                AppError::PayloadTooLarge("封面图片不能超过 5MB".into())
            } else {
                AppError::BadRequest(format!("无效的上传请求: {e}"))
            }
        })? {
            if field.name() != Some("file") {
                continue;
            }
            if field.file_name().is_none() && field.content_type().is_none() {
                return Err(AppError::BadRequest("未收到封面文件".into()));
            }
            let mut buf = Vec::new();
            while let Some(chunk) = field.chunk().await.map_err(|e| {
                if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
                    AppError::PayloadTooLarge("封面图片不能超过 5MB".into())
                } else {
                    AppError::BadRequest(format!("无效的上传请求: {e}"))
                }
            })? {
                if buf.len().saturating_add(chunk.len()) > MAX_THUMBNAIL_BYTES {
                    return Err(AppError::PayloadTooLarge("封面图片不能超过 5MB".into()));
                }
                buf.extend_from_slice(&chunk);
            }
            if buf.is_empty() {
                return Err(AppError::BadRequest("未收到封面文件".into()));
            }
            return Ok(Bytes::from(buf));
        }

        Err(AppError::BadRequest("未收到封面文件".into()))
    } else {
        let mut data_stream = req.into_body().into_data_stream();
        let mut buf = Vec::new();
        while let Some(chunk_res) = data_stream.next().await {
            let chunk =
                chunk_res.map_err(|e| AppError::BadRequest(format!("读取封面数据失败: {e}")))?;
            if buf.len().saturating_add(chunk.len()) > MAX_THUMBNAIL_BYTES {
                return Err(AppError::PayloadTooLarge("封面图片不能超过 5MB".into()));
            }
            buf.extend_from_slice(&chunk);
        }
        if buf.is_empty() {
            return Err(AppError::BadRequest("未收到封面数据".into()));
        }
        Ok(Bytes::from(buf))
    }
}

fn transcode_thumbnail_to_webp(raw: Bytes) -> AppResult<Bytes> {
    use std::io::Cursor;

    let mut reader = image::ImageReader::new(Cursor::new(raw.as_ref()))
        .with_guessed_format()
        .map_err(|_| AppError::BadRequest("仅支持 PNG、JPG 或 WebP 格式图片".into()))?;

    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_THUMBNAIL_INPUT_DIM);
    limits.max_image_height = Some(MAX_THUMBNAIL_INPUT_DIM);
    limits.max_alloc = Some(MAX_THUMBNAIL_ALLOC_BYTES);
    reader.limits(limits);

    let (w, h) = reader
        .into_dimensions()
        .map_err(|_| AppError::BadRequest("图片尺寸超过限制或格式无效".into()))?;
    if w == 0 || h == 0 || w > MAX_THUMBNAIL_INPUT_DIM || h > MAX_THUMBNAIL_INPUT_DIM {
        return Err(AppError::BadRequest(format!(
            "图片尺寸不能超过 {MAX_THUMBNAIL_INPUT_DIM}×{MAX_THUMBNAIL_INPUT_DIM}"
        )));
    }

    let mut decode_reader = image::ImageReader::new(Cursor::new(raw.as_ref()))
        .with_guessed_format()
        .map_err(|_| AppError::BadRequest("仅支持 PNG、JPG 或 WebP 格式图片".into()))?;
    let mut decode_limits = image::Limits::default();
    decode_limits.max_image_width = Some(MAX_THUMBNAIL_INPUT_DIM);
    decode_limits.max_image_height = Some(MAX_THUMBNAIL_INPUT_DIM);
    decode_limits.max_alloc = Some(MAX_THUMBNAIL_ALLOC_BYTES);
    decode_reader.limits(decode_limits);

    let img = decode_reader
        .decode()
        .map_err(|_| AppError::BadRequest("无法解码图片，请检查文件是否损坏".into()))?;

    let resized =
        if img.width() > MAX_THUMBNAIL_OUTPUT_WIDTH || img.height() > MAX_THUMBNAIL_OUTPUT_HEIGHT {
            img.resize(
                MAX_THUMBNAIL_OUTPUT_WIDTH,
                MAX_THUMBNAIL_OUTPUT_HEIGHT,
                image::imageops::FilterType::Triangle,
            )
        } else {
            img
        };

    let mut out = Vec::new();
    let mut cursor = Cursor::new(&mut out);
    resized
        .write_to(&mut cursor, image::ImageFormat::WebP)
        .map_err(|e| AppError::Internal(format!("webp encode failed: {e}")))?;

    Ok(Bytes::from(out))
}

async fn upload_rom_thumbnail(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    req: Request,
) -> AppResult<Json<RomView>> {
    let me = auth::require_user(&state, req.headers()).await?;
    if let Err(retry_after_secs) = state.inner.upload_limiter.check(&format!("user:{}", me.id)) {
        return Err(AppError::RateLimited { retry_after_secs });
    }

    let id = parse_positive_id(&raw_id).ok_or_else(|| AppError::NotFound("不存在".into()))?;
    let rom: Option<RomRow> =
        sqlx::query_as("SELECT * FROM roms WHERE id = $1 AND status = $2 LIMIT 1")
            .bind(id)
            .bind(STATUS_NORMAL)
            .fetch_optional(state.pool())
            .await
            .map_err(map_sqlx_error)?;

    let Some(rom) = rom else {
        return Err(AppError::NotFound("不存在".into()));
    };
    if rom.user_id != me.id && me.role != "admin" {
        return Err(AppError::Forbidden("forbidden".into()));
    }

    let raw_bytes = read_thumbnail_body(&state, req).await?;
    if detect_thumbnail_mime(&raw_bytes).is_none() {
        return Err(AppError::BadRequest(
            "仅支持 PNG、JPG 或 WebP 格式图片".into(),
        ));
    }

    let webp_bytes = tokio::task::spawn_blocking(move || transcode_thumbnail_to_webp(raw_bytes))
        .await
        .map_err(|e| AppError::Internal(format!("thumbnail transcode join error: {e}")))??;

    let mime_type = "image/webp";
    let stored = state
        .blob_store()
        .put_cas_bytes(webp_bytes, None, Some(mime_type))
        .await?;

    let default_quota = state.effective_default_user_quota_bytes().await?;
    let owner_user_id = rom.user_id;
    let actor_is_admin = me.role == "admin";

    let mut tx = state.pool().begin().await.map_err(map_sqlx_error)?;

    sqlx::query(
        "SET CONSTRAINTS roms_active_build_ownership_fk, roms_active_thumbnail_ownership_fk DEFERRED",
    )
    .execute(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;

    let (locked_used, locked_quota, locked_role): (i64, Option<i64>, String) =
        sqlx::query_as("SELECT used_bytes, quota_bytes, role FROM users WHERE id = $1 FOR UPDATE")
            .bind(owner_user_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;

    lock_asset_xact(&mut *tx, &stored.sha256)
        .await
        .map_err(AppError::from)?;
    if !state
        .blob_store()
        .key_exists(&stored.key)
        .await
        .map_err(AppError::from)?
    {
        return Err(AppError::Conflict(
            "上传的封面文件已失效，请重新上传".into(),
        ));
    }

    let current_rom: Option<(String, Option<i64>)> = sqlx::query_as(
        "SELECT set_name_normalized, active_thumbnail_ref_id
         FROM roms
         WHERE id = $1 AND status = $2
         FOR UPDATE",
    )
    .bind(id)
    .bind(STATUS_NORMAL)
    .fetch_optional(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;

    let Some((set_name_normalized, active_thumb_ref_id)) = current_rom else {
        return Err(AppError::NotFound("不存在".into()));
    };

    let existing_asset_kind: Option<(i64, String)> =
        sqlx::query_as("SELECT id, kind FROM assets WHERE sha256 = $1 LIMIT 1")
            .bind(&stored.sha256)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;

    if let Some((_, ref kind)) = existing_asset_kind
        && kind != "thumbnail"
    {
        return Err(AppError::Conflict(
            "该图片内容与已有游戏文件重复，请换一张图片".into(),
        ));
    }

    let asset = ensure_asset_record(
        &mut *tx,
        "thumbnail",
        stored.storage_backend,
        &stored.key,
        Some(mime_type),
        stored.size as i64,
        &stored.sha256,
    )
    .await
    .map_err(|e| match e {
        StorageError::Conflict(_) => {
            AppError::Conflict("该图片内容与已有游戏文件重复，请换一张图片".into())
        }
        other => AppError::from(other),
    })?;

    let old_manual_refs: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT id, asset_id
         FROM rom_asset_refs
         WHERE rom_id = $1 AND import_batch_id IS NULL",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;

    let existing_same_ref_id = old_manual_refs
        .iter()
        .find(|&&(ref_id, ref_asset_id)| {
            Some(ref_id) == active_thumb_ref_id && ref_asset_id == asset.id
        })
        .map(|&(ref_id, _)| ref_id);

    let active_ref_id = if let Some(same_id) = existing_same_ref_id {
        same_id
    } else {
        sqlx::query_scalar::<_, i64>(
            "INSERT INTO rom_asset_refs (
                rom_id, asset_id, match_kind, source_set_name, source_file_sha256, import_batch_id
             )
             VALUES ($1, $2, 'exact', $3, $4, NULL)
             RETURNING id",
        )
        .bind(id)
        .bind(asset.id)
        .bind(&set_name_normalized)
        .bind(&stored.sha256)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_sqlx_error)?
    };

    sqlx::query(
        "UPDATE roms
         SET active_thumbnail_ref_id = $1, updated_at = NOW()
         WHERE id = $2",
    )
    .bind(active_ref_id)
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;

    let superseded_ref_ids: Vec<i64> = old_manual_refs
        .into_iter()
        .filter_map(|(old_ref_id, _)| (old_ref_id != active_ref_id).then_some(old_ref_id))
        .collect();

    if !superseded_ref_ids.is_empty() {
        sqlx::query("DELETE FROM rom_asset_refs WHERE id = ANY($1)")
            .bind(&superseded_ref_ids)
            .execute(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;
    }

    let recomputed_used_bytes = recompute_user_used_bytes(&mut tx, owner_user_id)
        .await
        .map_err(AppError::from)?;

    if !actor_is_admin
        && let Some(limit) = effective_user_quota_bytes(&locked_role, locked_quota, default_quota)
        && recomputed_used_bytes > limit
        && recomputed_used_bytes > locked_used
    {
        if locked_used >= limit {
            return Err(AppError::PayloadTooLarge("存储配额已满".into()));
        }
        return Err(AppError::PayloadTooLarge("超出剩余存储配额".into()));
    }

    tx.commit().await.map_err(map_sqlx_error)?;
    auth::invalidate_cached_user_state(&state, owner_user_id).await;

    let updated = serialize_rom_by_id(&state, id)
        .await?
        .ok_or_else(|| AppError::NotFound("不存在".into()))?;
    Ok(Json(updated))
}

// ============================================================================
// Route 12: DELETE /api/roms/{id} (Soft Delete & Hard Delete with 8 Blockers)
// ============================================================================

#[derive(Debug, Default, Deserialize)]
struct DeleteRomQuery {
    permanent: Option<String>,
}

async fn import_history_references_builds<'e, E>(
    executor: E,
    builds: &[RomBuildRow],
) -> AppResult<bool>
where
    E: sqlx::PgExecutor<'e>,
{
    let build_id_strs: Vec<String> = builds.iter().map(|b| b.id.to_string()).collect();
    let build_fingerprints: Vec<String> = builds
        .iter()
        .map(|b| b.build_fingerprint.trim().to_string())
        .collect();

    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT 1 FROM import_operation_build_refs
            WHERE (ref_kind = 'id' AND ref_value = ANY($1))
               OR (ref_kind = 'fingerprint' AND ref_value = ANY($2))
        )",
    )
    .bind(&build_id_strs)
    .bind(&build_fingerprints)
    .fetch_one(executor)
    .await
    .map_err(map_sqlx_error)?;

    Ok(exists)
}

async fn hard_delete_blocker(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    rom_id: i64,
    builds: &[RomBuildRow],
    skip_rooms_and_saves: bool,
) -> AppResult<Option<&'static str>> {
    // 1. Child version ROMs
    let has_child_rom: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM roms WHERE parent_rom_id = $1)")
            .bind(rom_id)
            .fetch_one(&mut **tx)
            .await
            .map_err(map_sqlx_error)?;
    if has_child_rom {
        return Ok(Some("存在引用该 ROM 的版本"));
    }

    if builds.is_empty() {
        return Ok(None);
    }

    // 2. Import or rollback operation history (indexed lookup via import_operation_build_refs)
    if import_history_references_builds(&mut **tx, builds).await? {
        return Ok(Some("存在引用该构建的导入或回滚历史"));
    }

    let build_ids: Vec<i64> = builds.iter().map(|b| b.id).collect();

    // 3..=8. Remaining build reference checks in exact contract order
    let table_checks: &[(&str, &str, bool)] = &[
        (
            "SELECT EXISTS(SELECT 1 FROM rooms WHERE rom_build_id = ANY($1))",
            "存在引用该构建的房间",
            true,
        ),
        (
            "SELECT EXISTS(SELECT 1 FROM save_states WHERE rom_build_id = ANY($1))",
            "存在引用该构建的存档",
            true,
        ),
        (
            "SELECT EXISTS(SELECT 1 FROM rom_builds WHERE runtime_parent_build_id = ANY($1))",
            "存在引用该构建的运行时子构建",
            false,
        ),
        (
            "SELECT EXISTS(SELECT 1 FROM batch_build_refs WHERE rom_build_id = ANY($1))",
            "存在引用该构建的导入批次",
            false,
        ),
        (
            "SELECT EXISTS(SELECT 1 FROM build_source_members WHERE rom_build_id = ANY($1))",
            "存在引用该构建的来源历史",
            false,
        ),
        (
            "SELECT EXISTS(SELECT 1 FROM build_validation_runs WHERE rom_build_id = ANY($1))",
            "存在引用该构建的验证历史",
            false,
        ),
    ];

    for &(sql, msg, skippable) in table_checks {
        if skip_rooms_and_saves && skippable {
            continue;
        }
        let exists: bool = sqlx::query_scalar(sql)
            .bind(&build_ids)
            .fetch_one(&mut **tx)
            .await
            .map_err(map_sqlx_error)?;
        if exists {
            return Ok(Some(msg));
        }
    }

    Ok(None)
}

fn map_delete_fk_error(err: sqlx::Error) -> AppError {
    if let sqlx::Error::Database(ref db_err) = err
        && db_err.code().as_deref() == Some("23503")
    {
        return AppError::Conflict("该游戏仍被其他记录引用，请稍后重试".into());
    }
    map_sqlx_error(err)
}

async fn delete_rom(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
    Query(query): Query<DeleteRomQuery>,
) -> AppResult<Json<Value>> {
    let me = auth::require_user(&state, &headers).await?;
    let id = parse_positive_id(&raw_id).ok_or_else(|| AppError::NotFound("不存在".into()))?;
    let permanent = query
        .permanent
        .as_deref()
        .map(str::trim)
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let is_admin = me.role == "admin";

    if !permanent {
        let mut tx = state.pool().begin().await.map_err(map_sqlx_error)?;
        let rom: Option<RomRow> =
            sqlx::query_as("SELECT * FROM roms WHERE id = $1 AND status = $2 FOR UPDATE")
                .bind(id)
                .bind(STATUS_NORMAL)
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_sqlx_error)?;
        let Some(rom) = rom else {
            return Err(AppError::NotFound("不存在".into()));
        };
        if rom.user_id != me.id && !is_admin {
            return Err(AppError::Forbidden("forbidden".into()));
        }

        // Admin deleting another user's game is a takedown: unpublish and prevent self-restore
        let is_takedown = is_admin && rom.user_id != me.id;
        if is_takedown {
            sqlx::query(
                "UPDATE roms
                 SET status = $1, is_public = FALSE, removed_by_admin_at = NOW(), updated_at = NOW()
                 WHERE id = $2",
            )
            .bind(STATUS_DELETED)
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;
        } else {
            sqlx::query("UPDATE roms SET status = $1, updated_at = NOW() WHERE id = $2")
                .bind(STATUS_DELETED)
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(map_sqlx_error)?;
        }

        let closed_codes: Vec<(String,)> = sqlx::query_as(
            "UPDATE rooms
             SET status = 0, closed_at = NOW(), updated_at = NOW()
             WHERE rom_id = $1 AND status = 1 AND closed_at IS NULL
             RETURNING code",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

        tx.commit().await.map_err(map_sqlx_error)?;

        for (code,) in closed_codes {
            state.notify_room_closed(&code);
        }

        return Ok(Json(json!({
            "ok": true,
            "mode": "soft",
            "takenDown": is_takedown,
        })));
    }

    let mut tx = state.pool().begin().await.map_err(map_sqlx_error)?;

    let rom: Option<RomRow> = sqlx::query_as("SELECT * FROM roms WHERE id = $1 FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
    let Some(rom) = rom else {
        return Err(AppError::NotFound("不存在".into()));
    };
    if rom.user_id != me.id && !is_admin {
        return Err(AppError::Forbidden("forbidden".into()));
    }

    let builds: Vec<RomBuildRow> =
        sqlx::query_as("SELECT * FROM rom_builds WHERE rom_id = $1 FOR UPDATE")
            .bind(id)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;

    if let Some(blocker_msg) = hard_delete_blocker(&mut tx, rom.id, &builds, is_admin).await? {
        return Err(AppError::Conflict(blocker_msg.into()));
    }

    let mut closed_room_codes: Vec<String> = Vec::new();
    let mut save_blob_keys: Vec<String> = Vec::new();

    if is_admin {
        let deleted_rooms: Vec<(String,)> =
            sqlx::query_as("DELETE FROM rooms WHERE rom_id = $1 RETURNING code")
                .bind(id)
                .fetch_all(&mut *tx)
                .await
                .map_err(map_sqlx_error)?;
        closed_room_codes = deleted_rooms.into_iter().map(|(c,)| c).collect();

        let deleted_saves: Vec<(String, Option<String>)> = sqlx::query_as(
            "DELETE FROM save_states WHERE rom_id = $1 RETURNING file_path, thumbnail_path",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
        for (fp, tp) in deleted_saves {
            save_blob_keys.push(fp);
            if let Some(t) = tp {
                save_blob_keys.push(t);
            }
        }
    }

    let purged_count = builds.len();
    let owner_user_id = rom.user_id;

    sqlx::query("SELECT id FROM users WHERE id = $1 FOR UPDATE")
        .bind(owner_user_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

    sqlx::query(
        "UPDATE roms
         SET active_build_id = NULL, active_thumbnail_ref_id = NULL
         WHERE id = $1",
    )
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(map_delete_fk_error)?;

    sqlx::query("DELETE FROM rom_asset_refs WHERE rom_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(map_delete_fk_error)?;

    sqlx::query("DELETE FROM rom_builds WHERE rom_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(map_delete_fk_error)?;

    sqlx::query("DELETE FROM roms WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(map_delete_fk_error)?;

    recompute_user_used_bytes(&mut tx, owner_user_id)
        .await
        .map_err(AppError::from)?;

    tx.commit().await.map_err(map_delete_fk_error)?;
    auth::invalidate_cached_user_state(&state, owner_user_id).await;

    for code in closed_room_codes {
        state.notify_room_closed(&code);
    }

    // Best-effort cleanup of non-CAS save slot objects after commit; CAS assets are ONLY deleted
    // by `pa_storage::gc`.
    for key in save_blob_keys {
        if key.starts_with("saves/") {
            let _ = state.blob_store().delete_key(&key).await;
        }
    }

    Ok(Json(json!({
        "ok": true,
        "mode": "permanent",
        "purgedCount": purged_count,
    })))
}

// ============================================================================
// Route 13: GET /api/roms/{id}/thumbnail
// ============================================================================

#[derive(Debug, Default, Deserialize)]
struct ThumbnailQuery {
    v: Option<String>,
}

async fn get_rom_thumbnail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
    Query(query): Query<ThumbnailQuery>,
) -> AppResult<Response> {
    serve_rom_thumbnail_version(&state, &headers, &raw_id, query.v.as_deref().unwrap_or("")).await
}

async fn get_rom_thumbnail_by_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((raw_id, raw_sha)): Path<(String, String)>,
) -> AppResult<Response> {
    serve_rom_thumbnail_version(&state, &headers, &raw_id, &raw_sha).await
}

async fn serve_rom_thumbnail_version(
    state: &AppState,
    headers: &HeaderMap,
    raw_id: &str,
    raw_version: &str,
) -> AppResult<Response> {
    let id = parse_positive_id(raw_id).ok_or_else(|| AppError::NotFound("not found".into()))?;
    let version = raw_version.trim().to_ascii_lowercase();
    if !pa_core::is_valid_sha256_hex(&version) {
        return Err(AppError::NotFound("not found".into()));
    }

    let resource: Option<ThumbnailResourceRow> = sqlx::query_as(
        "SELECT
            r.user_id AS owner_id,
            r.status AS rom_status,
            r.is_public,
            rb.id AS build_id,
            a.kind AS asset_kind,
            a.file_path AS asset_file_path,
            a.mime_type AS asset_mime_type,
            a.sha256 AS asset_sha256,
            rb.static_status AS build_static_status,
            rb.static_failure_details_json AS build_static_failure_details_json,
            bvr.result AS accepted_result
         FROM roms r
         INNER JOIN rom_asset_refs rar
             ON rar.id = r.active_thumbnail_ref_id AND rar.rom_id = r.id
         INNER JOIN assets a
             ON a.id = rar.asset_id
         LEFT JOIN rom_builds rb
             ON rb.id = r.active_build_id AND rb.rom_id = r.id
         LEFT JOIN build_validation_runs bvr
             ON bvr.rom_build_id = rb.id AND bvr.acceptance = 'accepted'
         WHERE r.id = $1
         LIMIT 1",
    )
    .bind(id)
    .fetch_optional(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let Some(res) = resource else {
        return Err(AppError::NotFound("not found".into()));
    };
    let asset_sha = res.asset_sha256.trim();
    if res.asset_kind != "thumbnail" || asset_sha != version {
        return Err(AppError::NotFound("not found".into()));
    }

    let compat_status = match res.build_static_status.as_deref() {
        Some(st) => compute_compatibility_status(st, res.accepted_result.as_deref()).ok(),
        None => None,
    };
    let is_manual_build =
        is_manual_build_details(res.build_static_failure_details_json.as_ref().map(|j| &j.0));
    let experimental_enabled = state.config().experimental_unverified_enabled;

    let has_batch_reference = if compat_status == Some("unverified")
        && res.is_public
        && res.build_id.is_some()
        && (is_manual_build || experimental_enabled)
    {
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM batch_build_refs WHERE rom_build_id = $1)",
        )
        .bind(res.build_id)
        .fetch_one(state.pool())
        .await
        .map_err(map_sqlx_error)?
    } else {
        false
    };

    let mode = match (res.build_static_status.as_deref(), compat_status) {
        (Some(st), Some(cs)) => publication_mode(PublicationInputs {
            rom_is_public: res.is_public,
            static_status: st,
            compat_status: cs,
            has_batch_reference,
            is_manual_build,
            experimental_enabled,
        }),
        _ => None,
    };

    let publicly_readable = res.rom_status == STATUS_NORMAL && res.is_public && mode.is_some();
    if !publicly_readable {
        let user = auth::optional_principal(state, headers).await?;
        match user {
            None => return Err(AppError::Unauthorized("unauthorized".into())),
            Some(ref u) if u.role != "admin" && u.id != res.owner_id => {
                return Err(AppError::Forbidden("forbidden".into()));
            }
            Some(_) => {}
        }
    }

    let cache_control = if publicly_readable {
        "public, max-age=31536000, immutable"
    } else {
        "private, no-store"
    };

    blob_http::serve_blob_asset(
        state.blob_store().as_ref(),
        headers,
        ServeBlobOptions {
            key: &res.asset_file_path,
            content_type: res.asset_mime_type.as_deref().unwrap_or("image/webp"),
            etag_sha256: Some(asset_sha),
            cache_control,
            inline_filename: None,
            attachment: false,
            allow_public_cdn: publicly_readable,
            nosniff: true,
            extra_headers: Vec::new(),
        },
        false,
    )
    .await
    .map_err(|err| match err {
        AppError::NotFound(_) | AppError::BadRequest(_) => AppError::NotFound("not found".into()),
        other => other,
    })
}

// ============================================================================
// Route 14: GET /api/rom-builds/{buildId} & /api/rom-builds/{buildId}/file/{name}
// ============================================================================

async fn room_host_can_read(
    pool: &PgPool,
    user: Option<&AuthenticatedUser>,
    build_id: i64,
) -> AppResult<bool> {
    let Some(u) = user else {
        return Ok(false);
    };
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT 1 FROM rooms
            WHERE rom_build_id = $1
              AND host_user_id = $2
              AND status = $3
              AND closed_at IS NULL
        )",
    )
    .bind(build_id)
    .bind(u.id)
    .bind(STATUS_NORMAL)
    .fetch_one(pool)
    .await
    .map_err(map_sqlx_error)?;
    Ok(exists)
}

async fn authorize_build(
    state: &AppState,
    headers: &HeaderMap,
    build: &HydratedBuild,
) -> AppResult<()> {
    // Step 1: Admin always allowed
    let user = auth::optional_user(state, headers).await?;
    if user.as_ref().is_some_and(|u| u.role == "admin") {
        return Ok(());
    }

    // Step 2: ROM must be live (status == 1) — deleted/taken-down games revoke even room-host reads
    if build.rom.status != STATUS_NORMAL {
        return Err(AppError::NotFound("not found".into()));
    }

    let is_owner = user.as_ref().is_some_and(|u| u.id == build.rom.user_id);

    // Step 3: Live open room host can read exact locked build (even if retired by a newer build),
    // provided the game is still live and either owned by the host or still public.
    if room_host_can_read(state.pool(), user.as_ref(), build.view.id).await?
        && (is_owner || is_public_hydrated_build(build))
    {
        return Ok(());
    }

    // Step 4: Must be the ROM's active build
    if build.rom.active_build_id != Some(build.view.id) {
        return Err(AppError::NotFound("not found".into()));
    }

    // Step 5: ROM owner allowed
    if is_owner {
        return Ok(());
    }

    // Step 6: Must be a publicly playable build
    if !is_public_hydrated_build(build) {
        return if user.is_some() {
            Err(AppError::Forbidden("forbidden".into()))
        } else {
            Err(AppError::Unauthorized("请先登录".into()))
        };
    }

    // Step 7: Any authenticated user can read a public build
    if user.is_some() {
        return Ok(());
    }

    // Step 8: Anonymous guest requires guestPlayEnabled == "1"
    let guest_play = state.get_setting("guestPlayEnabled").await?;
    if guest_play == "1" || guest_play.eq_ignore_ascii_case("true") {
        return Ok(());
    }
    Err(AppError::Unauthorized("请先登录".into()))
}

async fn get_rom_build(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(raw_build_id): Path<String>,
) -> AppResult<Json<Value>> {
    let build_id =
        parse_positive_id(&raw_build_id).ok_or_else(|| AppError::NotFound("not found".into()))?;
    let mut build = exact_build(&state, build_id)
        .await?
        .ok_or_else(|| AppError::NotFound("not found".into()))?;

    authorize_build(&state, &headers, &build).await?;

    // Hide parent archive metadata in split builds if caller cannot read the parent ROM
    if let Some(parent_build_id) = build.view.runtime_parent_build_id {
        let parent_readable = match exact_build(&state, parent_build_id).await? {
            Some(parent_build) => authorize_build(&state, &headers, &parent_build)
                .await
                .is_ok(),
            None => false,
        };
        if !parent_readable {
            build
                .view
                .archives
                .retain(|a| a.build_id != parent_build_id);
        }
    }

    Ok(Json(json!({ "build": build.view })))
}

#[derive(Debug, Default, Deserialize)]
struct BuildFileQuery {
    #[serde(rename = "forBuild")]
    for_build: Option<String>,
}

async fn get_rom_build_file(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((raw_build_id, name)): Path<(String, String)>,
    Query(query): Query<BuildFileQuery>,
) -> AppResult<Response> {
    let requested_build_id =
        parse_positive_id(&raw_build_id).ok_or_else(|| AppError::NotFound("not found".into()))?;
    let root_build_id = match query.for_build.as_deref().map(str::trim) {
        None | Some("") => requested_build_id,
        Some(raw_root) => {
            parse_positive_id(raw_root).ok_or_else(|| AppError::NotFound("not found".into()))?
        }
    };

    let root = exact_build(&state, root_build_id)
        .await?
        .ok_or_else(|| AppError::NotFound("not found".into()))?;

    authorize_build(&state, &headers, &root).await?;

    // Split archive download must ALSO authorize the parent ROM/build itself
    if requested_build_id != root_build_id {
        let parent = exact_build(&state, requested_build_id)
            .await?
            .ok_or_else(|| AppError::NotFound("not found".into()))?;
        authorize_build(&state, &headers, &parent).await?;
    }

    let archive = root
        .view
        .archives
        .iter()
        .find(|candidate| candidate.build_id == requested_build_id)
        .filter(|a| a.file_name == name)
        .ok_or_else(|| AppError::NotFound("not found".into()))?;

    let asset = root
        .archive_assets
        .get(&requested_build_id)
        .ok_or_else(|| AppError::NotFound("not found".into()))?;

    blob_http::serve_blob_asset(
        state.blob_store().as_ref(),
        &headers,
        ServeBlobOptions {
            key: &asset.file_path,
            content_type: "application/octet-stream",
            etag_sha256: Some(asset.sha256.trim()),
            cache_control: "private, max-age=31536000, immutable",
            inline_filename: Some(&archive.file_name),
            attachment: true,
            allow_public_cdn: false,
            nosniff: true,
            extra_headers: Vec::new(),
        },
        false,
    )
    .await
    .map_err(|err| match err {
        AppError::NotFound(_) | AppError::BadRequest(_) => AppError::NotFound("not found".into()),
        other => other,
    })
}

// ============================================================================
// Route 15: GET /api/admin/roms
// ============================================================================

async fn list_admin_roms(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> AppResult<Json<Value>> {
    let _admin = auth::require_admin(&state, &headers).await?;

    let rows: Vec<RomWithOwnerRow> = sqlx::query_as(
        "SELECT r.*, u.username AS owner_username
         FROM roms r
         INNER JOIN users u ON u.id = r.user_id
         WHERE r.status = $1
         ORDER BY r.created_at DESC, r.id DESC",
    )
    .bind(STATUS_NORMAL)
    .fetch_all(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let mut owner_by_id = HashMap::new();
    let mut rom_rows = Vec::with_capacity(rows.len());
    for row in rows {
        owner_by_id
            .entry(row.rom.user_id)
            .or_insert_with(|| OwnerView {
                id: row.rom.user_id,
                username: row.owner_username,
            });
        rom_rows.push(row.rom);
    }

    let views = serialize_rom_rows(
        &state,
        &rom_rows,
        SerializeRomContext {
            owner_by_id,
            ..Default::default()
        },
    )
    .await?;

    Ok(Json(json!({ "roms": views })))
}
