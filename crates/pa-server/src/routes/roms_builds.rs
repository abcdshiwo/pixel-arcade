use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::extract::{FromRequest, Multipart, Path, Query, Request, State};
use axum::response::Response;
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
    canonical_set_name, detect_thumbnail_mime, is_allowed_platform, platform_archive_extension,
    platform_default_core, sanitize_hardware_family, sanitize_runtime_archive_file_name,
};
use pa_core::policy::{
    PublicationInputs, can_publish_manual_rom, check_quota_allowance, effective_user_quota_bytes,
    is_manual_build_details, publication_mode,
};
use pa_storage::{
    AssetRow, ByteStream, StorageError, StoredCasBlob, count_asset_references, ensure_asset_record,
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
    thumbnail_import_batch_id: Option<String>,
    asset_kind: String,
    asset_file_path: String,
    asset_mime_type: Option<String>,
    asset_sha256: String,
    build_static_status: Option<String>,
    build_static_failure_details_json: Option<SqlxJson<Value>>,
    accepted_result: Option<String>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct ImportOperationRow {
    entity_type: String,
    entity_key: String,
    before_json: Option<SqlxJson<Value>>,
    after_json: Option<SqlxJson<Value>>,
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

    let batch_rows: Vec<(i64,)> =
        sqlx::query_as("SELECT DISTINCT rom_build_id FROM batch_build_refs WHERE rom_build_id = ANY($1)")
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
        let is_manual = is_manual_build_details(
            root.static_failure_details_json
                .as_ref()
                .map(|j| &j.0),
        );
        let mode = publication_mode(PublicationInputs {
            rom_is_public: rom.is_public,
            static_status: &root.static_status,
            compat_status,
            has_batch_reference: has_batch_ref,
            is_manual_build: is_manual,
            experimental_enabled,
        });

        let mut chain: Vec<(&RomBuildRow, &'static str)> = Vec::with_capacity(2);
        if root.archive_layout == "split" {
            if let Some(parent) = root
                .runtime_parent_build_id
                .and_then(|pid| build_by_id.get(&pid))
            {
                chain.push((parent, "parent"));
            }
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
        let primary_archive = build
            .and_then(|b| b.view.archives.iter().find(|a| a.role == "primary"));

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
    let rows: Vec<(i64,)> = sqlx::query_as(
        "SELECT rom_id FROM favorites WHERE user_id = $1 AND rom_id = ANY($2)",
    )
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
    let q_trimmed = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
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
) -> AppResult<Json<Value>> {
    let me = auth::require_user(&state, &headers).await?;
    let id = parse_positive_id(&raw_id).ok_or_else(|| AppError::NotFound("不存在".into()))?;

    let rom: Option<RomRow> = sqlx::query_as("SELECT * FROM roms WHERE id = $1 LIMIT 1")
        .bind(id)
        .fetch_optional(state.pool())
        .await
        .map_err(map_sqlx_error)?;

    let Some(rom) = rom else {
        return Err(AppError::NotFound("不存在".into()));
    };
    if rom.user_id != me.id && me.role != "admin" {
        return Err(AppError::Forbidden("forbidden".into()));
    }

    if rom.status != STATUS_NORMAL {
        sqlx::query("UPDATE roms SET status = $1, updated_at = NOW() WHERE id = $2")
            .bind(STATUS_NORMAL)
            .bind(id)
            .execute(state.pool())
            .await
            .map_err(map_sqlx_error)?;
    }

    Ok(Json(json!({ "ok": true })))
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

struct UploadedCasFile {
    stored: StoredCasBlob,
    file_name: String,
    mime_type: String,
}

fn format_max_upload_limit_msg(max_upload_bytes: u64) -> String {
    let mb = (max_upload_bytes as f64 / (1024.0 * 1024.0)).round().max(1.0) as u64;
    format!("文件超过 {mb}MB")
}

async fn cleanup_unreferenced_cas_blob(state: &AppState, stored: &StoredCasBlob) {
    let referenced_in_db: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM assets WHERE sha256 = $1)")
            .bind(&stored.sha256)
            .fetch_one(state.pool())
            .await
            .unwrap_or(true);
    if !referenced_in_db {
        let _ = state.blob_store().delete_key(&stored.key).await;
    }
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

    let mime_type = field
        .content_type()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("application/octet-stream")
        .to_string();

    let (tx, mut rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(2);
    let byte_stream: ByteStream =
        Box::pin(futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx)));
    let blob_store = Arc::clone(state.blob_store());
    let mime_for_put = mime_type.clone();

    let mut multipart_err: Option<axum::extract::multipart::MultipartError> = None;
    let put_fut = blob_store.put_cas_stream(
        byte_stream,
        max_allowed_stream_bytes,
        Some(mime_for_put.as_str()),
    );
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
            mime_type,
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

async fn upload_rom(State(state): State<AppState>, req: Request) -> AppResult<Json<RomView>> {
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
    let mut uploaded_file: Option<UploadedCasFile> = None;

    loop {
        let next_field = match multipart.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(m_err) => {
                if let Some(ref up) = uploaded_file {
                    cleanup_unreferenced_cas_blob(&state, &up.stored).await;
                }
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
                    continue;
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
            "platform" => {
                match read_bounded_text_field(&mut field, MAX_TEXT_FIELD_BYTES).await {
                    Ok(v) => platform_raw = Some(v),
                    Err(e) => {
                        if let Some(ref up) = uploaded_file {
                            cleanup_unreferenced_cas_blob(&state, &up.stored).await;
                        }
                        return Err(e);
                    }
                }
            }
            "title" => match read_bounded_text_field(&mut field, MAX_TEXT_FIELD_BYTES).await {
                Ok(v) => title_raw = Some(v),
                Err(e) => {
                    if let Some(ref up) = uploaded_file {
                        cleanup_unreferenced_cas_blob(&state, &up.stored).await;
                    }
                    return Err(e);
                }
            },
            "parentRomId" => {
                match read_bounded_text_field(&mut field, MAX_TEXT_FIELD_BYTES).await {
                    Ok(v) => parent_rom_id_raw = Some(v),
                    Err(e) => {
                        if let Some(ref up) = uploaded_file {
                            cleanup_unreferenced_cas_blob(&state, &up.stored).await;
                        }
                        return Err(e);
                    }
                }
            }
            "versionLabel" => {
                match read_bounded_text_field(&mut field, MAX_TEXT_FIELD_BYTES).await {
                    Ok(v) => version_label_raw = Some(v),
                    Err(e) => {
                        if let Some(ref up) = uploaded_file {
                            cleanup_unreferenced_cas_blob(&state, &up.stored).await;
                        }
                        return Err(e);
                    }
                }
            }
            "isPublic" => match read_bounded_text_field(&mut field, MAX_TEXT_FIELD_BYTES).await {
                Ok(v) => is_public_raw = Some(v),
                Err(e) => {
                    if let Some(ref up) = uploaded_file {
                        cleanup_unreferenced_cas_blob(&state, &up.stored).await;
                    }
                    return Err(e);
                }
            },
            _ => {}
        }
    }

    let Some(up) = uploaded_file else {
        return Err(AppError::BadRequest("未收到文件".into()));
    };

    let result = finalize_rom_upload(
        &state,
        &me,
        &up,
        platform_raw.as_deref().unwrap_or(""),
        title_raw.as_deref().unwrap_or(""),
        parent_rom_id_raw.as_deref(),
        version_label_raw.as_deref(),
        is_public_raw.as_deref(),
        default_quota,
    )
    .await;

    if result.is_err() {
        cleanup_unreferenced_cas_blob(&state, &up.stored).await;
    }

    let rom_view = result?;
    Ok(Json(rom_view))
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
    default_quota: i64,
) -> AppResult<RomView> {
    let platform = platform_raw.trim();
    if !is_allowed_platform(platform) {
        return Err(AppError::BadRequest("不支持的平台".into()));
    }

    let mut core = default_enabled_core_for(state.pool(), platform)
        .await?
        .ok_or_else(|| AppError::Conflict("该平台尚未配置可用核心".into()))?;

    let title_candidate = {
        let t = title_raw.trim();
        if t.is_empty() {
            up.file_name.as_str()
        } else {
            t
        }
    };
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
        if !parent.is_public && parent.user_id != me.id && me.role != "admin" {
            return Err(AppError::Forbidden("无权引用该父 ROM".into()));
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

    let requested_public = is_public_raw
        .map(str::trim)
        .is_some_and(|s| s == "1" || s.eq_ignore_ascii_case("true"));
    let allow_setting = state.get_setting("allowUserPublicUpload").await?;
    let allow_public = allow_setting == "1" || allow_setting.eq_ignore_ascii_case("true");
    let initial_is_public = requested_public && can_publish_manual_rom(&me.role, allow_public);

    let set_name = canonical_set_name(&up.file_name);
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

    let _guard = state
        .inner
        .mutation_lock
        .try_lock()
        .map_err(|_| AppError::ServiceUnavailable("内容库正在维护，请稍后重试".into()))?;

    let mut tx = state.pool().begin().await.map_err(map_sqlx_error)?;

    sqlx::query(
        "SET CONSTRAINTS roms_active_build_ownership_fk, roms_active_thumbnail_ownership_fk DEFERRED",
    )
    .execute(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;

    let (locked_used, locked_quota, locked_role): (i64, Option<i64>, String) = sqlx::query_as(
        "SELECT used_bytes, quota_bytes, role FROM users WHERE id = $1 FOR UPDATE",
    )
    .bind(me.id)
    .fetch_one(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;

    let existing_rom: Option<RomRow> = sqlx::query_as(
        "SELECT * FROM roms
         WHERE user_id = $1 AND platform = $2 AND set_name_normalized = $3
         FOR UPDATE",
    )
    .bind(me.id)
    .bind(platform)
    .bind(&set_name)
    .fetch_optional(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;

    let rom = if let Some(existing) = existing_rom {
        if existing.parent_rom_id != parent_rom_id {
            return Err(AppError::Conflict(
                "同名 ROM 已存在且版本归属不同".into(),
            ));
        }
        existing
    } else {
        let root_set = family_root_set_name
            .clone()
            .unwrap_or_else(|| set_name.clone());
        sqlx::query_as::<_, RomRow>(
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
        .map_err(map_sqlx_error)?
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
        Some(&up.mime_type),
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

    let effective_is_public = initial_is_public
        && is_manual_build_details(
            build
                .static_failure_details_json
                .as_ref()
                .map(|j| &j.0),
        );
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
    .bind(&title)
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

    let recomputed_used_bytes: i64 =
        sqlx::query_scalar("SELECT COALESCE(SUM(file_size), 0)::BIGINT FROM roms WHERE user_id = $1")
            .bind(me.id)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;

    if let Some(limit) = effective_user_quota_bytes(&locked_role, locked_quota, default_quota)
        && recomputed_used_bytes > limit
    {
        if locked_used >= limit {
            return Err(AppError::PayloadTooLarge("存储配额已满".into()));
        }
        return Err(AppError::PayloadTooLarge("超出剩余存储配额".into()));
    }

    sqlx::query("UPDATE users SET used_bytes = $1, updated_at = NOW() WHERE id = $2")
        .bind(recomputed_used_bytes)
        .bind(me.id)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

    tx.commit().await.map_err(map_sqlx_error)?;
    auth::invalidate_cached_user_state(state).await;

    serialize_rom_by_id(state, rom.id)
        .await?
        .ok_or_else(|| AppError::NotFound("不存在".into()))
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
    let view = views.pop().ok_or_else(|| AppError::NotFound("不存在".into()))?;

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

    let payload: Value = serde_json::from_slice(&body_bytes).unwrap_or_else(|_| json!({}));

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

    let bytes = read_thumbnail_body(&state, req).await?;
    let Some(mime_type) = detect_thumbnail_mime(&bytes) else {
        return Err(AppError::BadRequest(
            "仅支持 PNG、JPG 或 WebP 格式图片".into(),
        ));
    };

    let user_row: Option<(i64, Option<i64>, String)> =
        sqlx::query_as("SELECT used_bytes, quota_bytes, role FROM users WHERE id = $1 LIMIT 1")
            .bind(me.id)
            .fetch_optional(state.pool())
            .await
            .map_err(map_sqlx_error)?;
    let (fresh_used, fresh_quota, fresh_role) =
        user_row.unwrap_or((me.used_bytes, me.quota_bytes, me.role.clone()));
    let default_quota = state.effective_default_user_quota_bytes().await?;
    if let Err(exceeded) = check_quota_allowance(
        &fresh_role,
        fresh_used,
        fresh_quota,
        default_quota,
        bytes.len() as i64,
    ) {
        if exceeded.used_bytes >= exceeded.limit_bytes {
            return Err(AppError::PayloadTooLarge("存储配额已满".into()));
        }
        return Err(AppError::PayloadTooLarge("超出剩余存储配额".into()));
    }

    let _guard = state
        .inner
        .mutation_lock
        .try_lock()
        .map_err(|_| AppError::ServiceUnavailable("内容库正在维护，请稍后重试".into()))?;

    let stored = state
        .blob_store()
        .put_cas_bytes(bytes, None, Some(mime_type))
        .await?;

    let tx_outcome: AppResult<(i64, Vec<i64>)> = async {
        let mut tx = state.pool().begin().await.map_err(map_sqlx_error)?;

        sqlx::query(
            "SET CONSTRAINTS roms_active_build_ownership_fk, roms_active_thumbnail_ownership_fk DEFERRED",
        )
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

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
            return Err(AppError::Conflict("图片哈希与既有非封面资产冲突".into()));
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
                AppError::Conflict("图片哈希与既有非封面资产冲突".into())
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

        let mut superseded_ref_ids = Vec::new();
        let mut pruned_asset_ids = Vec::new();
        for (old_ref_id, old_asset_id) in old_manual_refs {
            if old_ref_id != active_ref_id {
                superseded_ref_ids.push(old_ref_id);
                if old_asset_id != asset.id && !pruned_asset_ids.contains(&old_asset_id) {
                    pruned_asset_ids.push(old_asset_id);
                }
            }
        }

        if !superseded_ref_ids.is_empty() {
            sqlx::query("DELETE FROM rom_asset_refs WHERE id = ANY($1)")
                .bind(&superseded_ref_ids)
                .execute(&mut *tx)
                .await
                .map_err(map_sqlx_error)?;
        }

        tx.commit().await.map_err(map_sqlx_error)?;
        Ok((asset.id, pruned_asset_ids))
    }
    .await;

    let (kept_asset_id, pruned_asset_ids) = match tx_outcome {
        Ok(res) => res,
        Err(err) => {
            cleanup_unreferenced_cas_blob(&state, &stored).await;
            return Err(err);
        }
    };

    for old_asset_id in pruned_asset_ids {
        if old_asset_id == kept_asset_id {
            continue;
        }
        if count_asset_references(state.pool(), old_asset_id).await? > 0 {
            continue;
        }
        let old_path: Option<(String,)> =
            sqlx::query_as("SELECT file_path FROM assets WHERE id = $1 LIMIT 1")
                .bind(old_asset_id)
                .fetch_optional(state.pool())
                .await
                .map_err(map_sqlx_error)?;
        if let Some((file_path,)) = old_path {
            let _ = sqlx::query("DELETE FROM assets WHERE id = $1")
                .bind(old_asset_id)
                .execute(state.pool())
                .await;
            let _ = state.blob_store().delete_key(&file_path).await;
        }
    }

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

const BUILD_ID_JSON_FIELDS: &[&str] = &[
    "activeBuildId",
    "active_build_id",
    "buildId",
    "build_id",
    "romBuildId",
    "rom_build_id",
    "runtimeParentBuildId",
    "runtime_parent_build_id",
];

const BUILD_FP_JSON_FIELDS: &[&str] = &[
    "buildFingerprint",
    "build_fingerprint",
    "runtimeParentBuildFingerprint",
    "runtime_parent_build_fingerprint",
];

fn value_as_i64(val: &Value) -> Option<i64> {
    val.as_i64()
        .or_else(|| val.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
}

fn is_build_entity_type(entity_type: &str) -> bool {
    let lower = entity_type.to_ascii_lowercase();
    lower.contains("rombuild") || lower.split(['_', '-']).any(|seg| seg == "build")
}

fn operation_payload_references_build(
    value: &Value,
    build_ids: &HashSet<i64>,
    build_fingerprints: &HashSet<String>,
    entity_is_build: bool,
) -> bool {
    match value {
        Value::Array(items) => items.iter().any(|item| {
            operation_payload_references_build(item, build_ids, build_fingerprints, entity_is_build)
        }),
        Value::Object(map) => map.iter().any(|(key, child)| {
            if BUILD_ID_JSON_FIELDS.contains(&key.as_str())
                && value_as_i64(child).is_some_and(|n| build_ids.contains(&n))
            {
                return true;
            }
            if BUILD_FP_JSON_FIELDS.contains(&key.as_str())
                && child
                    .as_str()
                    .is_some_and(|s| build_fingerprints.contains(s.trim()))
            {
                return true;
            }
            if entity_is_build
                && key == "id"
                && value_as_i64(child).is_some_and(|n| build_ids.contains(&n))
            {
                return true;
            }
            if entity_is_build
                && key == "fingerprint"
                && child
                    .as_str()
                    .is_some_and(|s| build_fingerprints.contains(s.trim()))
            {
                return true;
            }
            operation_payload_references_build(
                child,
                build_ids,
                build_fingerprints,
                entity_is_build,
            )
        }),
        _ => false,
    }
}

async fn import_history_references_builds(
    pool: &PgPool,
    builds: &[RomBuildRow],
) -> AppResult<bool> {
    let build_ids: HashSet<i64> = builds.iter().map(|b| b.id).collect();
    let build_fingerprints: HashSet<String> = builds
        .iter()
        .map(|b| b.build_fingerprint.trim().to_string())
        .collect();

    let operations: Vec<ImportOperationRow> = sqlx::query_as(
        "SELECT entity_type, entity_key, before_json, after_json FROM import_operations",
    )
    .fetch_all(pool)
    .await
    .map_err(map_sqlx_error)?;

    for op in operations {
        let entity_is_build = is_build_entity_type(&op.entity_type);
        let key = op.entity_key.trim();
        if entity_is_build
            && (build_fingerprints.contains(key)
                || build_ids.iter().any(|&id| {
                    let s = id.to_string();
                    key == s || key.ends_with(&format!(":{s}"))
                }))
        {
            return Ok(true);
        }

        for payload in [&op.before_json, &op.after_json].into_iter().flatten() {
            if operation_payload_references_build(
                &payload.0,
                &build_ids,
                &build_fingerprints,
                entity_is_build,
            ) {
                return Ok(true);
            }
        }
    }

    Ok(false)
}

async fn hard_delete_blocker(
    pool: &PgPool,
    rom_id: i64,
    builds: &[RomBuildRow],
) -> AppResult<Option<&'static str>> {
    // 1. Child version ROMs
    let has_child_rom: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM roms WHERE parent_rom_id = $1)")
            .bind(rom_id)
            .fetch_one(pool)
            .await
            .map_err(map_sqlx_error)?;
    if has_child_rom {
        return Ok(Some("存在引用该 ROM 的版本"));
    }

    if builds.is_empty() {
        return Ok(None);
    }

    // 2. Import or rollback operation history
    if import_history_references_builds(pool, builds).await? {
        return Ok(Some("存在引用该构建的导入或回滚历史"));
    }

    let build_ids: Vec<i64> = builds.iter().map(|b| b.id).collect();

    // 3..=8. Remaining 6 build reference checks in exact contract order
    let table_checks: &[(&str, &str)] = &[
        (
            "SELECT EXISTS(SELECT 1 FROM rooms WHERE rom_build_id = ANY($1))",
            "存在引用该构建的房间",
        ),
        (
            "SELECT EXISTS(SELECT 1 FROM save_states WHERE rom_build_id = ANY($1))",
            "存在引用该构建的存档",
        ),
        (
            "SELECT EXISTS(SELECT 1 FROM rom_builds WHERE runtime_parent_build_id = ANY($1))",
            "存在引用该构建的运行时子构建",
        ),
        (
            "SELECT EXISTS(SELECT 1 FROM batch_build_refs WHERE rom_build_id = ANY($1))",
            "存在引用该构建的导入批次",
        ),
        (
            "SELECT EXISTS(SELECT 1 FROM build_source_members WHERE rom_build_id = ANY($1))",
            "存在引用该构建的来源历史",
        ),
        (
            "SELECT EXISTS(SELECT 1 FROM build_validation_runs WHERE rom_build_id = ANY($1))",
            "存在引用该构建的验证历史",
        ),
    ];

    for &(sql, msg) in table_checks {
        let exists: bool = sqlx::query_scalar(sql)
            .bind(&build_ids)
            .fetch_one(pool)
            .await
            .map_err(map_sqlx_error)?;
        if exists {
            return Ok(Some(msg));
        }
    }

    Ok(None)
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

    let rom: Option<RomRow> = if permanent {
        sqlx::query_as("SELECT * FROM roms WHERE id = $1 LIMIT 1")
            .bind(id)
            .fetch_optional(state.pool())
            .await
            .map_err(map_sqlx_error)?
    } else {
        sqlx::query_as("SELECT * FROM roms WHERE id = $1 AND status = $2 LIMIT 1")
            .bind(id)
            .bind(STATUS_NORMAL)
            .fetch_optional(state.pool())
            .await
            .map_err(map_sqlx_error)?
    };

    let Some(rom) = rom else {
        return Err(AppError::NotFound("不存在".into()));
    };
    if rom.user_id != me.id && me.role != "admin" {
        return Err(AppError::Forbidden("forbidden".into()));
    }

    if !permanent {
        sqlx::query("UPDATE roms SET status = $1, updated_at = NOW() WHERE id = $2")
            .bind(STATUS_DELETED)
            .bind(id)
            .execute(state.pool())
            .await
            .map_err(map_sqlx_error)?;
        return Ok(Json(json!({ "ok": true, "mode": "soft" })));
    }

    let _guard = state
        .inner
        .mutation_lock
        .try_lock()
        .map_err(|_| AppError::ServiceUnavailable("内容库正在维护，请稍后重试".into()))?;

    let builds: Vec<RomBuildRow> =
        sqlx::query_as("SELECT * FROM rom_builds WHERE rom_id = $1")
            .bind(id)
            .fetch_all(state.pool())
            .await
            .map_err(map_sqlx_error)?;

    if let Some(blocker_msg) = hard_delete_blocker(state.pool(), rom.id, &builds).await? {
        return Err(AppError::Conflict(blocker_msg.into()));
    }

    let ref_asset_ids: Vec<(i64,)> =
        sqlx::query_as("SELECT asset_id FROM rom_asset_refs WHERE rom_id = $1")
            .bind(id)
            .fetch_all(state.pool())
            .await
            .map_err(map_sqlx_error)?;

    let mut candidate_asset_ids: Vec<i64> = builds
        .iter()
        .filter_map(|b| b.archive_asset_id)
        .chain(ref_asset_ids.into_iter().map(|(aid,)| aid))
        .collect();
    candidate_asset_ids.sort_unstable();
    candidate_asset_ids.dedup();

    let purged_count = builds.len();
    let owner_user_id = rom.user_id;

    let mut tx = state.pool().begin().await.map_err(map_sqlx_error)?;

    sqlx::query(
        "UPDATE roms
         SET active_build_id = NULL, active_thumbnail_ref_id = NULL
         WHERE id = $1",
    )
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;

    sqlx::query("DELETE FROM rom_asset_refs WHERE rom_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

    sqlx::query("DELETE FROM rom_builds WHERE rom_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

    sqlx::query("DELETE FROM roms WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

    sqlx::query(
        "UPDATE users
         SET used_bytes = COALESCE((SELECT SUM(file_size)::BIGINT FROM roms WHERE user_id = $1), 0),
             updated_at = NOW()
         WHERE id = $1",
    )
    .bind(owner_user_id)
    .execute(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;

    tx.commit().await.map_err(map_sqlx_error)?;
    auth::invalidate_cached_user_state(&state).await;

    for asset_id in candidate_asset_ids {
        if count_asset_references(state.pool(), asset_id).await? > 0 {
            continue;
        }
        let asset_path: Option<(String,)> =
            sqlx::query_as("SELECT file_path FROM assets WHERE id = $1 LIMIT 1")
                .bind(asset_id)
                .fetch_optional(state.pool())
                .await
                .map_err(map_sqlx_error)?;
        if let Some((file_path,)) = asset_path {
            let _ = state.blob_store().delete_key(&file_path).await;
            let _ = sqlx::query("DELETE FROM assets WHERE id = $1")
                .bind(asset_id)
                .execute(state.pool())
                .await;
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
            rar.import_batch_id AS thumbnail_import_batch_id,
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
    let is_manual_build = is_manual_build_details(
        res.build_static_failure_details_json
            .as_ref()
            .map(|j| &j.0),
    );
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

    let immutable_catalog_asset = publicly_readable && res.thumbnail_import_batch_id.is_some();
    let cache_control = if immutable_catalog_asset {
        "public, max-age=31536000, immutable"
    } else if publicly_readable {
        "public, max-age=0, must-revalidate"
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

    // Step 2: Live open room host can read exact locked build (even if retired)
    if room_host_can_read(state.pool(), user.as_ref(), build.view.id).await? {
        return Ok(());
    }

    // Step 3: Must be the ROM's active build
    if build.rom.active_build_id != Some(build.view.id) {
        return Err(AppError::NotFound("not found".into()));
    }

    // Step 4: ROM must be live (status == 1)
    if build.rom.status != STATUS_NORMAL {
        return Err(AppError::NotFound("not found".into()));
    }

    // Step 5: ROM owner allowed
    if user.as_ref().is_some_and(|u| u.id == build.rom.user_id) {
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
    let build = exact_build(&state, build_id)
        .await?
        .ok_or_else(|| AppError::NotFound("not found".into()))?;

    authorize_build(&state, &headers, &build).await?;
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
        Some(raw_root) => parse_positive_id(raw_root)
            .ok_or_else(|| AppError::NotFound("not found".into()))?,
    };

    let root = exact_build(&state, root_build_id)
        .await?
        .ok_or_else(|| AppError::NotFound("not found".into()))?;

    authorize_build(&state, &headers, &root).await?;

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
            content_type: asset
                .mime_type
                .as_deref()
                .unwrap_or("application/octet-stream"),
            etag_sha256: Some(asset.sha256.trim()),
            cache_control: "private, max-age=31536000, immutable",
            inline_filename: Some(&archive.file_name),
            nosniff: false,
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
