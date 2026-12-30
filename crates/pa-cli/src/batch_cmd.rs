use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow, bail};
use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures_util::stream::{self, StreamExt, TryStreamExt};
use pa_core::canonical::{canonicalize_lf_bytes, hash_canonical_library_json, sha256_hex};
use pa_core::fingerprint::{BuildIdentity, compute_build_fingerprint};
use pa_core::normalize_sha256;
use pa_core::platforms::detect_thumbnail_mime;
use pa_core::titles::{SEARCH_TEXT_VERSION, build_search_corpus};
use pa_storage::{
    AssetRow, BlobStore, cas_key_for_sha256, count_asset_references, recompute_user_used_bytes,
    run_migrations,
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::types::Json;

use crate::legacy_sqlite::bfs_topological_sort;
use crate::manifest::{
    CoreArtifactFileContract, CoreContractEntry, ImportBatchManifest, ManifestArchiveRecord,
    parse_and_verify_manifest,
};
use crate::zip_det::{normalize_crc32_hex, verify_manifest_archives_parallel};

const BLOB_UPLOAD_CONCURRENCY: usize = 8;
const CLI_PUBLISH_HARNESS_VERSION: &str = "pixel-arcade-cli-v1";
const CLI_PUBLISH_POLICY_VERSION: &str = "w165-cli-publish-v1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyBatchReport {
    pub ok: bool,
    pub kind: String,
    pub batch_id: String,
    pub manifest_sha256: String,
    pub candidate_rows: usize,
    pub verified_archives: usize,
    pub verified_thumbnails: usize,
    pub blocked: usize,
    pub unsupported: usize,
    pub contracts_verified: bool,
}

#[derive(Debug, Clone)]
pub struct ImportBatchOptions {
    pub batch_dir: PathBuf,
    pub owner_user_id: i64,
    pub contracts_dir: Option<PathBuf>,
    pub repo_root: Option<PathBuf>,
    pub publish: bool,
    pub dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportBatchReport {
    pub kind: String,
    pub batch_id: String,
    pub manifest_sha256: String,
    pub status: String,
    pub noop: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dry_run: Option<bool>,
    pub writes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imported_candidates: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub planned_assets: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub planned_candidates: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct RollbackBatchOptions {
    pub batch_id: String,
    pub dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreservedEntity {
    pub entity_type: String,
    pub entity_key: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackBatchReport {
    pub kind: String,
    pub batch_id: String,
    pub manifest_sha256: String,
    pub status: String,
    pub noop: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dry_run: Option<bool>,
    pub writes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub planned_operations: Option<usize>,
    #[serde(default)]
    pub deleted_blobs: usize,
    #[serde(default)]
    pub unreferenced_blobs: usize,
    pub preserved: Vec<PreservedEntity>,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
struct ImportBatchDbRow {
    id: String,
    owner_user_id: i64,
    cold_source_sha256: String,
    manifest_sha256: String,
    planned_count: i32,
    actual_count: i32,
    total_bytes: i64,
    status: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    published_at: Option<DateTime<Utc>>,
    rolled_back_at: Option<DateTime<Utc>>,
}

impl ImportBatchDbRow {
    fn normalized(mut self) -> Self {
        self.cold_source_sha256 = self.cold_source_sha256.trim().to_string();
        self.manifest_sha256 = self.manifest_sha256.trim().to_string();
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
struct CoreArtifactDbRow {
    id: i64,
    core_name: String,
    display_version: String,
    source_commit: Option<String>,
    js_asset_id: i64,
    js_sha256: String,
    wasm_asset_id: i64,
    wasm_sha256: String,
    dat_asset_id: Option<i64>,
    dat_sha256: Option<String>,
    bios_asset_id: Option<i64>,
    bios_manifest_sha256: Option<String>,
    artifact_fingerprint: String,
    provenance_json: Option<Json<Value>>,
    is_enabled: bool,
    created_at: DateTime<Utc>,
}

impl CoreArtifactDbRow {
    fn normalized(mut self) -> Self {
        self.js_sha256 = self.js_sha256.trim().to_string();
        self.wasm_sha256 = self.wasm_sha256.trim().to_string();
        self.dat_sha256 = self.dat_sha256.map(|s| s.trim().to_string());
        self.bios_manifest_sha256 = self.bios_manifest_sha256.map(|s| s.trim().to_string());
        self.artifact_fingerprint = self.artifact_fingerprint.trim().to_string();
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
struct RomDbRow {
    id: i64,
    user_id: i64,
    title: String,
    platform: String,
    file_name: String,
    file_path: String,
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

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
struct RomBuildDbRow {
    id: i64,
    rom_id: i64,
    core_artifact_id: i64,
    archive_asset_id: Option<i64>,
    archive_sha256: Option<String>,
    content_manifest_sha256: String,
    build_fingerprint: String,
    static_status: String,
    static_failure_code: Option<String>,
    static_failure_details_json: Option<Json<Value>>,
    archive_layout: String,
    runtime_parent_build_id: Option<i64>,
    created_at: DateTime<Utc>,
}

impl RomBuildDbRow {
    fn normalized(mut self) -> Self {
        self.archive_sha256 = self.archive_sha256.map(|s| s.trim().to_string());
        self.content_manifest_sha256 = self.content_manifest_sha256.trim().to_string();
        self.build_fingerprint = self.build_fingerprint.trim().to_string();
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
struct RomAssetRefDbRow {
    id: i64,
    rom_id: i64,
    asset_id: i64,
    match_kind: String,
    source_set_name: Option<String>,
    source_file_sha256: Option<String>,
    import_batch_id: Option<String>,
    created_at: DateTime<Utc>,
}

impl RomAssetRefDbRow {
    fn normalized(mut self) -> Self {
        self.source_file_sha256 = self.source_file_sha256.map(|s| s.trim().to_string());
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
struct BatchBuildRefDbRow {
    import_batch_id: String,
    rom_build_id: i64,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
struct BuildSourceMemberDbRow {
    import_batch_id: String,
    rom_build_id: i64,
    source_archive_path: String,
    member_name: String,
    member_role: String,
    member_order: i32,
    member_size: i64,
    crc32: String,
    sha256: String,
    created_at: DateTime<Utc>,
}

impl BuildSourceMemberDbRow {
    fn normalized(mut self) -> Self {
        self.crc32 = self.crc32.trim().to_string();
        self.sha256 = self.sha256.trim().to_string();
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
struct BuildValidationRunDbRow {
    id: i64,
    rom_build_id: i64,
    browser_sha256: String,
    harness_version: String,
    core_artifact_fingerprint: String,
    bios_manifest_sha256: Option<String>,
    result: String,
    failure_code: Option<String>,
    log_asset_id: Option<i64>,
    frame_asset_id: Option<i64>,
    acceptance: String,
    accepted_at: Option<DateTime<Utc>>,
    accepted_by: Option<i64>,
    policy_version: Option<String>,
    created_at: DateTime<Utc>,
}

impl BuildValidationRunDbRow {
    fn normalized(mut self) -> Self {
        self.browser_sha256 = self.browser_sha256.trim().to_string();
        self.core_artifact_fingerprint = self.core_artifact_fingerprint.trim().to_string();
        self.bios_manifest_sha256 = self.bios_manifest_sha256.map(|s| s.trim().to_string());
        self
    }
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct ImportOperationDbRow {
    id: i64,
    #[allow(dead_code)]
    import_batch_id: String,
    sequence: i32,
    operation_kind: String,
    entity_type: String,
    entity_key: String,
    before_json: Option<Json<Value>>,
    after_json: Option<Json<Value>>,
    reverted_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
struct ThumbnailVerificationTarget {
    asset_path: String,
    full_path: PathBuf,
    expected_sha256: String,
    expected_size: u64,
}

#[derive(Debug, Clone)]
struct PlannedCoreArtifactFile {
    kind: &'static str,
    mime_type: &'static str,
    contract_path: String,
    hash_mode: String,
    raw_sha256: String,
    raw_size: u64,
    sha256: String,
    file_size: u64,
    bytes: Bytes,
}

#[derive(Debug, Clone)]
struct PlannedCoreContract {
    contract_id: String,
    entry: CoreContractEntry,
    core_name: String,
    display_version: String,
    source_commit: String,
    dat_sha256: Option<String>,
    bios_manifest_sha256: Option<String>,
    artifact_fingerprint: String,
    is_enabled: bool,
    existing_row: Option<CoreArtifactDbRow>,
    new_files: Vec<PlannedCoreArtifactFile>,
}

#[derive(Debug, Clone)]
enum AssetByteSource {
    DiskPath(PathBuf),
    InMemory(Bytes),
}

#[derive(Debug, Clone)]
struct PlannedCasAsset {
    kind: &'static str,
    mime_type: &'static str,
    sha256: String,
    file_size: u64,
    cas_key: String,
    source: AssetByteSource,
}

fn ensure_regular_non_symlink_dir(path: &Path, label: &str) -> anyhow::Result<()> {
    crate::fs_safe::ensure_regular_non_symlink_dir(path, label)
}

fn resolve_safe_subpath(root: &Path, rel_posix: &str, label: &str) -> anyhow::Result<PathBuf> {
    crate::fs_safe::resolve_non_symlink_subpath(root, rel_posix, label)
}

fn scan_for_forbidden_nvram_files(dir: &Path) -> anyhow::Result<()> {
    let entries = fs::read_dir(dir)
        .with_context(|| format!("failed to scan batch directory {}", dir.display()))?;
    for entry_res in entries {
        let entry = entry_res?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if crate::fs_safe::is_symlink_or_reparse(&meta) {
            bail!("批次目录内禁止包含符号链接或目录联接：{}", path.display());
        }
        if meta.is_dir() {
            scan_for_forbidden_nvram_files(&path)?;
        } else if meta.is_file()
            && let Some(ext) = path.extension().and_then(|e| e.to_str())
            && (ext.eq_ignore_ascii_case("fs") || ext.eq_ignore_ascii_case("nv"))
        {
            bail!("批次目录内禁止包含运行时 NVRAM 文件：{}", path.display());
        }
    }
    Ok(())
}

fn verify_single_thumbnail_target(target: &ThumbnailVerificationTarget) -> anyhow::Result<()> {
    let meta = crate::fs_safe::ensure_regular_non_symlink_file(
        &target.full_path,
        &format!("thumbnail {}", target.asset_path),
    )?;
    if meta.len() != target.expected_size {
        bail!(
            "thumbnail {} size mismatch: expected {}, got {}",
            target.asset_path,
            target.expected_size,
            meta.len()
        );
    }

    let bytes = fs::read(&target.full_path).with_context(|| {
        format!(
            "failed to read thumbnail {}: {}",
            target.asset_path,
            target.full_path.display()
        )
    })?;
    if bytes.len() as u64 != target.expected_size {
        bail!(
            "thumbnail {} file size changed during read",
            target.asset_path
        );
    }
    if detect_thumbnail_mime(&bytes) != Some("image/webp") {
        bail!(
            "thumbnail {} is not a valid RIFF/WEBP image",
            target.asset_path
        );
    }
    let actual_sha = sha256_hex(&bytes);
    if actual_sha != target.expected_sha256 {
        bail!(
            "thumbnail {} SHA-256 mismatch: expected {}, got {}",
            target.asset_path,
            target.expected_sha256,
            actual_sha
        );
    }
    Ok(())
}

pub fn verify_manifest_thumbnails_parallel(
    batch_dir: &Path,
    manifest: &ImportBatchManifest,
) -> anyhow::Result<usize> {
    let mut targets_by_path: BTreeMap<String, ThumbnailVerificationTarget> = BTreeMap::new();

    if !manifest.thumbnail_sources.is_empty() {
        let mut source_by_basename = HashMap::with_capacity(manifest.thumbnail_sources.len());
        for src in &manifest.thumbnail_sources {
            let key = src.basename.trim().to_ascii_lowercase();
            if key.is_empty() {
                bail!("thumbnailSources basename must be non-empty");
            }
            if source_by_basename.insert(key.clone(), src).is_some() {
                bail!("duplicate thumbnailSources basename: {}", src.basename);
            }
            let sha = normalize_sha256(
                &src.sha256,
                &format!("thumbnailSources[{}].sha256", src.basename),
            )
            .map_err(|e| anyhow!(e))?;
            let expected_asset_path = format!("thumbnails/sha256/{}/{}.webp", &sha[..2], sha);
            if src.asset_path != expected_asset_path {
                bail!(
                    "thumbnailSources[{}] assetPath mismatch: expected {}, got {}",
                    src.basename,
                    expected_asset_path,
                    src.asset_path
                );
            }
            let full_path = resolve_safe_subpath(
                batch_dir,
                &src.asset_path,
                &format!("thumbnailSource {}", src.basename),
            )?;
            targets_by_path.insert(
                src.asset_path.clone(),
                ThumbnailVerificationTarget {
                    asset_path: src.asset_path.clone(),
                    full_path,
                    expected_sha256: sha,
                    expected_size: src.file_size,
                },
            );
        }

        for thumb in &manifest.thumbnails {
            let source_key = thumb.source_set_name.to_ascii_lowercase();
            match (source_by_basename.get(&source_key), &thumb.sha256) {
                (None, None) => {}
                (Some(src), Some(t_sha)) => {
                    let norm_t_sha =
                        normalize_sha256(t_sha, "thumbnail.sha256").map_err(|e| anyhow!(e))?;
                    let norm_src_sha = normalize_sha256(&src.sha256, "thumbnailSource.sha256")
                        .map_err(|e| anyhow!(e))?;
                    if norm_t_sha != norm_src_sha
                        || thumb.file_size != src.file_size
                        || thumb.asset_path.as_deref() != Some(src.asset_path.as_str())
                    {
                        bail!(
                            "thumbnail record for {} disagrees with thumbnailSources[{}]",
                            thumb.candidate_id,
                            src.basename
                        );
                    }
                }
                _ => {
                    bail!(
                        "thumbnail record for {} does not match thumbnailSources presence for {}",
                        thumb.candidate_id,
                        thumb.source_set_name
                    );
                }
            }
        }
    }

    for thumb in &manifest.thumbnails {
        match (&thumb.sha256, &thumb.asset_path) {
            (None, None) => continue,
            (Some(_), None) | (None, Some(_)) => {
                bail!(
                    "thumbnail for {} must specify both sha256 and assetPath or neither",
                    thumb.candidate_id
                );
            }
            (Some(raw_sha), Some(asset_path)) => {
                let sha = normalize_sha256(
                    raw_sha,
                    &format!("thumbnail sha256 for {}", thumb.candidate_id),
                )
                .map_err(|e| anyhow!(e))?;
                if thumb.file_size == 0 {
                    bail!(
                        "thumbnail for {} has sha256 but zero fileSize",
                        thumb.candidate_id
                    );
                }
                let full_path = resolve_safe_subpath(
                    batch_dir,
                    asset_path,
                    &format!("thumbnail {}", thumb.candidate_id),
                )?;
                if let Some(existing) = targets_by_path.get(asset_path) {
                    if existing.expected_sha256 != sha || existing.expected_size != thumb.file_size
                    {
                        bail!(
                            "conflicting thumbnail sha256/fileSize metadata for {}",
                            asset_path
                        );
                    }
                } else {
                    targets_by_path.insert(
                        asset_path.clone(),
                        ThumbnailVerificationTarget {
                            asset_path: asset_path.clone(),
                            full_path,
                            expected_sha256: sha,
                            expected_size: thumb.file_size,
                        },
                    );
                }
            }
        }
    }

    let targets: Vec<ThumbnailVerificationTarget> = targets_by_path.into_values().collect();
    let count = targets.len();
    targets
        .par_iter()
        .try_for_each(verify_single_thumbnail_target)?;
    Ok(count)
}

fn parse_and_verify_full_batch(
    batch_dir: &Path,
    contracts_dir: Option<&Path>,
) -> anyhow::Result<(ImportBatchManifest, VerifyBatchReport)> {
    ensure_regular_non_symlink_dir(batch_dir, "batch_dir")?;
    scan_for_forbidden_nvram_files(batch_dir)?;

    let manifest_path = batch_dir.join("manifest.json");
    let manifest = parse_and_verify_manifest(&manifest_path, contracts_dir)?;
    let verified_archives = verify_manifest_archives_parallel(batch_dir, &manifest)?;
    let verified_thumbnails = verify_manifest_thumbnails_parallel(batch_dir, &manifest)?;

    let blocked = manifest
        .candidate_resolutions
        .iter()
        .filter(|r| r.state == "blocked")
        .count();
    let unsupported = manifest
        .candidate_resolutions
        .iter()
        .filter(|r| r.state == "unsupported")
        .count();

    let report = VerifyBatchReport {
        ok: true,
        kind: "w165-import-batch-verification-v1".to_string(),
        batch_id: manifest.batch_id.clone(),
        manifest_sha256: manifest.manifest_sha256.clone(),
        candidate_rows: manifest.candidate_resolutions.len(),
        verified_archives,
        verified_thumbnails,
        blocked,
        unsupported,
        contracts_verified: contracts_dir.is_some(),
    };
    Ok((manifest, report))
}

/// Verifies `manifest.json` (plus optional `contracts_dir`), verifies all prepared ROM ZIP
/// archives across all CPU cores, and verifies all WebP thumbnail objects on disk.
pub fn verify_batch(
    batch_dir: &Path,
    contracts_dir: Option<&Path>,
) -> anyhow::Result<VerifyBatchReport> {
    let (_manifest, report) = parse_and_verify_full_batch(batch_dir, contracts_dir)?;
    Ok(report)
}

pub fn normalize_batch_platform(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "" | "cps1" | "cps2" | "neogeo" => "arcade".to_string(),
        _ => lower,
    }
}

fn variant_kind_for_relation(relation_kind: &str) -> &'static str {
    match relation_kind {
        "hack" => "hack",
        "bootleg" => "bootleg",
        _ => "official",
    }
}

fn is_valid_canonical_set_name(set_name: &str) -> bool {
    !set_name.is_empty()
        && set_name
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_'))
}

fn canonicalize_core_file_bytes(raw: &[u8], hash_mode: Option<&str>) -> anyhow::Result<Vec<u8>> {
    match hash_mode.unwrap_or("raw") {
        "raw" => Ok(raw.to_vec()),
        "lf-normalized-text" => {
            canonicalize_lf_bytes(raw).map_err(|e| anyhow!("LF text canonicalization failed: {e}"))
        }
        other => bail!("unsupported core artifact hashMode: {other:?}"),
    }
}

fn load_core_artifact_file_from_root(
    root: &Path,
    core_id: &str,
    kind: &'static str,
    mime_type: &'static str,
    contract: &CoreArtifactFileContract,
) -> anyhow::Result<PlannedCoreArtifactFile> {
    let expected_sha = normalize_sha256(
        &contract.sha256,
        &format!("core {core_id} {kind} expected sha256"),
    )
    .map_err(|e| anyhow!(e))?;
    let source_path =
        resolve_safe_subpath(root, &contract.path, &format!("core {core_id} {kind}"))?;
    crate::fs_safe::ensure_regular_non_symlink_file(
        &source_path,
        &format!("core {core_id} {kind}"),
    )?;

    let raw_bytes = fs::read(&source_path).with_context(|| {
        format!(
            "failed to read core {core_id} {kind}: {}",
            source_path.display()
        )
    })?;
    let raw_sha256 = sha256_hex(&raw_bytes);
    let raw_size = raw_bytes.len() as u64;

    let hash_mode = contract.hash_mode.as_deref().unwrap_or("raw").to_string();
    let canonical = canonicalize_core_file_bytes(&raw_bytes, Some(&hash_mode))?;
    let canonical_sha = sha256_hex(&canonical);
    if canonical_sha != expected_sha {
        bail!(
            "core {core_id} {kind} SHA-256 mismatch at {}: expected {expected_sha}, got {canonical_sha}",
            source_path.display()
        );
    }

    Ok(PlannedCoreArtifactFile {
        kind,
        mime_type,
        contract_path: contract.path.clone(),
        hash_mode,
        raw_sha256,
        raw_size,
        sha256: canonical_sha,
        file_size: canonical.len() as u64,
        bytes: Bytes::from(canonical),
    })
}

async fn verify_existing_asset_in_blob_store(
    pool: &PgPool,
    blob_store: &dyn BlobStore,
    asset_id: i64,
    expected_kind: Option<&str>,
    expected_sha256: Option<&str>,
) -> anyhow::Result<AssetRow> {
    let mut asset: AssetRow = sqlx::query_as(
        "SELECT id, kind, storage_backend, file_path, mime_type, file_size, sha256, created_at
         FROM assets WHERE id = $1",
    )
    .bind(asset_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| anyhow!("referenced asset id {asset_id} is missing from PostgreSQL"))?;
    asset.sha256 = asset.sha256.trim().to_string();

    if let Some(kind) = expected_kind
        && asset.kind != kind
    {
        bail!(
            "asset {} kind mismatch: expected {}, got {}",
            asset.id,
            kind,
            asset.kind
        );
    }
    if let Some(exp_sha) = expected_sha256
        && asset.sha256 != exp_sha
    {
        bail!(
            "asset {} sha256 mismatch: expected {}, got {}",
            asset.id,
            exp_sha,
            asset.sha256
        );
    }
    let expected_key = cas_key_for_sha256(&asset.sha256)?;
    if asset.file_path != expected_key {
        bail!(
            "asset {} has non-canonical CAS file_path {:?} (expected {:?})",
            asset.id,
            asset.file_path,
            expected_key
        );
    }
    if asset.storage_backend != blob_store.backend_name() {
        bail!(
            "资产 id={} 的存储后端不匹配：数据库记录为 {:?}，当前环境为 {:?}",
            asset.id,
            asset.storage_backend,
            blob_store.backend_name()
        );
    }
    if !blob_store.key_exists(&asset.file_path).await? {
        bail!(
            "asset {} blob {} is missing from BlobStore ({})",
            asset.id,
            asset.file_path,
            blob_store.backend_name()
        );
    }
    Ok(asset)
}

async fn plan_core_contracts(
    pool: &PgPool,
    blob_store: Option<&dyn BlobStore>,
    manifest: &ImportBatchManifest,
    repo_root: Option<&Path>,
    batch_dir: &Path,
) -> anyhow::Result<BTreeMap<String, PlannedCoreContract>> {
    let mut plans = BTreeMap::new();

    for core in &manifest.cores {
        let display_version = core
            .effective_display_version()
            .ok_or_else(|| anyhow!("core {} lacks runtimeVersion/displayVersion", core.id))?
            .to_string();
        let source_commit = core
            .effective_source_commit()
            .ok_or_else(|| anyhow!("core {} lacks source.commit/sourceCommit", core.id))?
            .to_string();
        let js_sha = normalize_sha256(
            &core.artifacts.js.sha256,
            &format!("core {} js.sha256", core.id),
        )
        .map_err(|e| anyhow!(e))?;
        let wasm_sha = normalize_sha256(
            &core.artifacts.wasm.sha256,
            &format!("core {} wasm.sha256", core.id),
        )
        .map_err(|e| anyhow!(e))?;
        let dat_sha256 = match core.contract.as_ref().and_then(|c| c.sha256.as_deref()) {
            Some(s) => Some(
                normalize_sha256(s, &format!("core {} contract.sha256", core.id))
                    .map_err(|e| anyhow!(e))?,
            ),
            None => None,
        };
        let bios_manifest_sha256 = match core.bios_manifest_sha256.as_deref() {
            Some(s) => Some(
                normalize_sha256(s, &format!("core {} biosManifestSha256", core.id))
                    .map_err(|e| anyhow!(e))?,
            ),
            None => None,
        };
        let artifact_fingerprint = core.compute_expected_fingerprint()?;

        let existing_opt: Option<CoreArtifactDbRow> = sqlx::query_as(
            "SELECT id, core_name, display_version, source_commit,
                    js_asset_id, js_sha256, wasm_asset_id, wasm_sha256,
                    dat_asset_id, dat_sha256, bios_asset_id, bios_manifest_sha256,
                    artifact_fingerprint, provenance_json, is_enabled, created_at
             FROM core_artifacts WHERE artifact_fingerprint = $1",
        )
        .bind(&artifact_fingerprint)
        .fetch_optional(pool)
        .await?
        .map(CoreArtifactDbRow::normalized);

        if let Some(existing) = existing_opt {
            if existing.core_name != core.core_name
                || existing.display_version != display_version
                || existing.source_commit.as_deref() != Some(source_commit.as_str())
                || existing.js_sha256 != js_sha
                || existing.wasm_sha256 != wasm_sha
                || existing.dat_sha256 != dat_sha256
            {
                bail!(
                    "immutable core_artifact {} in PostgreSQL conflicts with manifest contract {}",
                    artifact_fingerprint,
                    core.id
                );
            }
            if let Some(store) = blob_store {
                verify_existing_asset_in_blob_store(
                    pool,
                    store,
                    existing.js_asset_id,
                    Some("core_js"),
                    Some(&js_sha),
                )
                .await?;
                verify_existing_asset_in_blob_store(
                    pool,
                    store,
                    existing.wasm_asset_id,
                    Some("core_wasm"),
                    Some(&wasm_sha),
                )
                .await?;
            }

            plans.insert(
                core.id.clone(),
                PlannedCoreContract {
                    contract_id: core.id.clone(),
                    entry: core.clone(),
                    core_name: core.core_name.clone(),
                    display_version,
                    source_commit,
                    dat_sha256,
                    bios_manifest_sha256,
                    artifact_fingerprint,
                    is_enabled: core.contract_enabled,
                    existing_row: Some(existing),
                    new_files: Vec::new(),
                },
            );
            continue;
        }

        // Not yet registered in `core_artifacts`: load JS & WASM from `repo_root` (or `batch_dir` if present there).
        let effective_root = if let Some(rr) = repo_root {
            ensure_regular_non_symlink_dir(rr, "repo_root")?;
            Some(rr)
        } else {
            let candidate_in_batch =
                resolve_safe_subpath(batch_dir, &core.artifacts.js.path, "core js probe")?;
            if candidate_in_batch.is_file() {
                Some(batch_dir)
            } else {
                None
            }
        };

        let Some(source_root) = effective_root else {
            bail!(
                "core artifact contract {} ({}) is not registered in PostgreSQL and --repo-root was not supplied",
                core.id,
                artifact_fingerprint
            );
        };

        let js_file = load_core_artifact_file_from_root(
            source_root,
            &core.id,
            "core_js",
            "text/javascript",
            &core.artifacts.js,
        )?;
        let wasm_file = load_core_artifact_file_from_root(
            source_root,
            &core.id,
            "core_wasm",
            "application/wasm",
            &core.artifacts.wasm,
        )?;

        plans.insert(
            core.id.clone(),
            PlannedCoreContract {
                contract_id: core.id.clone(),
                entry: core.clone(),
                core_name: core.core_name.clone(),
                display_version,
                source_commit,
                dat_sha256,
                bios_manifest_sha256,
                artifact_fingerprint,
                is_enabled: core.contract_enabled,
                existing_row: None,
                new_files: vec![js_file, wasm_file],
            },
        );
    }

    Ok(plans)
}

fn plan_batch_cas_assets(
    manifest: &ImportBatchManifest,
    batch_dir: &Path,
    core_plans: &BTreeMap<String, PlannedCoreContract>,
) -> anyhow::Result<Vec<PlannedCasAsset>> {
    let resolution_by_id: HashMap<&str, &str> = manifest
        .candidate_resolutions
        .iter()
        .map(|r| (r.candidate_id.as_str(), r.state.as_str()))
        .collect();

    let mut by_sha: BTreeMap<String, PlannedCasAsset> = BTreeMap::new();

    let mut register = |candidate: PlannedCasAsset| -> anyhow::Result<()> {
        if let Some(existing) = by_sha.get(&candidate.sha256) {
            if existing.kind != candidate.kind || existing.file_size != candidate.file_size {
                bail!(
                    "conflicting planned asset metadata for sha256 {}: ({}, {}) vs ({}, {})",
                    candidate.sha256,
                    existing.kind,
                    existing.file_size,
                    candidate.kind,
                    candidate.file_size
                );
            }
            return Ok(());
        }
        by_sha.insert(candidate.sha256.clone(), candidate);
        Ok(())
    };

    for archive in &manifest.archives {
        let state = resolution_by_id
            .get(archive.candidate_id.as_str())
            .copied()
            .unwrap_or("blocked");
        if matches!(state, "blocked" | "unsupported") {
            continue;
        }
        let sha = normalize_sha256(
            archive
                .archive_sha256
                .as_deref()
                .ok_or_else(|| anyhow!("missing archiveSha256 for {}", archive.candidate_id))?,
            &format!("archiveSha256 for {}", archive.candidate_id),
        )
        .map_err(|e| anyhow!(e))?;
        let cas_key = cas_key_for_sha256(&sha)?;
        let disk_path =
            resolve_safe_subpath(batch_dir, &archive.archive_path, &archive.candidate_id)?;

        register(PlannedCasAsset {
            kind: "rom",
            mime_type: "application/zip",
            sha256: sha,
            file_size: archive.archive_size,
            cas_key,
            source: AssetByteSource::DiskPath(disk_path),
        })?;
    }

    for plan in core_plans.values() {
        for file in &plan.new_files {
            let cas_key = cas_key_for_sha256(&file.sha256)?;
            register(PlannedCasAsset {
                kind: file.kind,
                mime_type: file.mime_type,
                sha256: file.sha256.clone(),
                file_size: file.file_size,
                cas_key,
                source: AssetByteSource::InMemory(file.bytes.clone()),
            })?;
        }
    }

    for thumb in &manifest.thumbnails {
        let Some(raw_sha) = &thumb.sha256 else {
            continue;
        };
        let asset_path = thumb.asset_path.as_deref().ok_or_else(|| {
            anyhow!(
                "thumbnail {} has sha256 without assetPath",
                thumb.candidate_id
            )
        })?;
        let sha = normalize_sha256(
            raw_sha,
            &format!("thumbnail sha256 for {}", thumb.candidate_id),
        )
        .map_err(|e| anyhow!(e))?;
        let cas_key = cas_key_for_sha256(&sha)?;
        let disk_path = resolve_safe_subpath(batch_dir, asset_path, &thumb.candidate_id)?;

        register(PlannedCasAsset {
            kind: "thumbnail",
            mime_type: "image/webp",
            sha256: sha,
            file_size: thumb.file_size,
            cas_key,
            source: AssetByteSource::DiskPath(disk_path),
        })?;
    }

    Ok(by_sha.into_values().collect())
}

async fn assert_existing_batch_integrity(
    pool: &PgPool,
    blob_store: Option<&dyn BlobStore>,
    batch_row: &ImportBatchDbRow,
    manifest: &ImportBatchManifest,
) -> anyhow::Result<()> {
    let operations: Vec<ImportOperationDbRow> = sqlx::query_as(
        "SELECT id, import_batch_id, sequence, operation_kind, entity_type,
                entity_key, before_json, after_json, reverted_at
         FROM import_operations
         WHERE import_batch_id = $1
         ORDER BY sequence ASC",
    )
    .bind(&manifest.batch_id)
    .fetch_all(pool)
    .await?;

    if operations.is_empty()
        || operations
            .iter()
            .enumerate()
            .any(|(idx, op)| op.sequence != (idx as i32) + 1)
    {
        bail!(
            "existing batch {} operation ledger sequence integrity check failed",
            manifest.batch_id
        );
    }

    let expected_resolutions: HashMap<&str, Value> = manifest
        .candidate_resolutions
        .iter()
        .map(|r| {
            Ok((
                r.candidate_id.as_str(),
                serde_json::to_value(r).context("serialize resolution")?,
            ))
        })
        .collect::<anyhow::Result<_>>()?;

    let res_ops: Vec<&ImportOperationDbRow> = operations
        .iter()
        .filter(|op| op.entity_type == "candidate_resolution" && op.reverted_at.is_none())
        .collect();
    if res_ops.len() != expected_resolutions.len() {
        bail!(
            "existing batch {} resolution ledger count mismatch",
            manifest.batch_id
        );
    }
    for op in res_ops {
        let Some(exp_val) = expected_resolutions.get(op.entity_key.as_str()) else {
            bail!(
                "existing batch {} has unexpected candidate_resolution {}",
                manifest.batch_id,
                op.entity_key
            );
        };
        let actual_val = op
            .after_json
            .as_ref()
            .map(|j| &j.0)
            .ok_or_else(|| anyhow!("missing after_json on candidate_resolution"))?;
        if op.operation_kind != "record" || op.before_json.is_some() || actual_val != exp_val {
            bail!(
                "existing batch {} candidate_resolution {} drifted from manifest",
                manifest.batch_id,
                op.entity_key
            );
        }
    }

    let expected_buildable: HashSet<&str> = manifest
        .candidate_resolutions
        .iter()
        .filter(|r| !matches!(r.state.as_str(), "blocked" | "unsupported"))
        .map(|r| r.candidate_id.as_str())
        .collect();

    let batch_builds: Vec<RomBuildDbRow> = sqlx::query_as(
        "SELECT b.id, b.rom_id, b.core_artifact_id, b.archive_asset_id, b.archive_sha256,
                b.content_manifest_sha256, b.build_fingerprint, b.static_status,
                b.static_failure_code, b.static_failure_details_json,
                b.archive_layout, b.runtime_parent_build_id, b.created_at
         FROM rom_builds b
         JOIN batch_build_refs r ON r.rom_build_id = b.id
         WHERE r.import_batch_id = $1",
    )
    .bind(&manifest.batch_id)
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(RomBuildDbRow::normalized)
    .collect();

    if batch_builds.len() != expected_buildable.len()
        || batch_row.actual_count as usize != expected_buildable.len()
    {
        bail!(
            "existing batch {} build count mismatch against manifest",
            manifest.batch_id
        );
    }

    let mut actual_candidates = HashSet::with_capacity(batch_builds.len());
    let mut asset_ids = HashSet::new();

    for build in &batch_builds {
        let candidate_id = build
            .static_failure_details_json
            .as_ref()
            .and_then(|j| j.0.get("candidateId"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                anyhow!(
                    "existing batch {} build {} lacks candidateId evidence",
                    manifest.batch_id,
                    build.id
                )
            })?;
        if !expected_buildable.contains(candidate_id) || !actual_candidates.insert(candidate_id) {
            bail!(
                "existing batch {} build candidate coverage mismatch at {}",
                manifest.batch_id,
                candidate_id
            );
        }
        if let Some(aid) = build.archive_asset_id {
            asset_ids.insert(aid);
        }
        let core = sqlx::query_as::<_, CoreArtifactDbRow>(
            "SELECT id, core_name, display_version, source_commit,
                    js_asset_id, js_sha256, wasm_asset_id, wasm_sha256,
                    dat_asset_id, dat_sha256, bios_asset_id, bios_manifest_sha256,
                    artifact_fingerprint, provenance_json, is_enabled, created_at
             FROM core_artifacts WHERE id = $1",
        )
        .bind(build.core_artifact_id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| anyhow!("missing core_artifact {}", build.core_artifact_id))?
        .normalized();
        asset_ids.insert(core.js_asset_id);
        asset_ids.insert(core.wasm_asset_id);
        if let Some(did) = core.dat_asset_id {
            asset_ids.insert(did);
        }
        if let Some(bid) = core.bios_asset_id {
            asset_ids.insert(bid);
        }
    }

    let thumb_asset_ids: Vec<i64> =
        sqlx::query_scalar("SELECT asset_id FROM rom_asset_refs WHERE import_batch_id = $1")
            .bind(&manifest.batch_id)
            .fetch_all(pool)
            .await?;
    asset_ids.extend(thumb_asset_ids);

    if let Some(store) = blob_store {
        for asset_id in asset_ids {
            verify_existing_asset_in_blob_store(pool, store, asset_id, None, None).await?;
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn write_operation(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    batch_id: &str,
    seq: &mut i32,
    operation_kind: &str,
    entity_type: &str,
    entity_key: &str,
    before: Option<Value>,
    after: Option<Value>,
) -> anyhow::Result<()> {
    *seq += 1;
    sqlx::query(
        "INSERT INTO import_operations (
            import_batch_id, sequence, operation_kind, entity_type,
            entity_key, before_json, after_json
         )
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(batch_id)
    .bind(*seq)
    .bind(operation_kind)
    .bind(entity_type)
    .bind(entity_key)
    .bind(before.map(Json))
    .bind(after.map(Json))
    .execute(&mut **tx)
    .await
    .with_context(|| {
        format!(
            "failed to write import_operation seq={} ({} {} {})",
            *seq, operation_kind, entity_type, entity_key
        )
    })?;
    Ok(())
}

async fn recompute_user_used_bytes_pg(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    user_id: i64,
) -> anyhow::Result<()> {
    recompute_user_used_bytes(tx, user_id)
        .await
        .with_context(|| format!("failed to recompute used_bytes for user {user_id}"))?;
    Ok(())
}

async fn publish_existing_private_batch(
    pool: &PgPool,
    manifest: &ImportBatchManifest,
    owner_user_id: i64,
    dry_run: bool,
) -> anyhow::Result<ImportBatchReport> {
    let mut tx = pool.begin().await?;
    let batch = sqlx::query_as::<_, ImportBatchDbRow>(
        "SELECT id, owner_user_id, cold_source_sha256, manifest_sha256,
                planned_count, actual_count, total_bytes, status,
                created_at, updated_at, published_at, rolled_back_at
         FROM import_batches WHERE id = $1 FOR UPDATE",
    )
    .bind(&manifest.batch_id)
    .fetch_one(&mut *tx)
    .await?
    .normalized();

    if batch.manifest_sha256 != manifest.manifest_sha256 {
        bail!(
            "批次 {} 已存在但 manifest_sha256 不一致（已有 {}，本次 {}）",
            manifest.batch_id,
            batch.manifest_sha256,
            manifest.manifest_sha256
        );
    }
    if batch.status == "published" {
        tx.rollback().await?;
        return Ok(ImportBatchReport {
            kind: "w165-import-commit-evidence-v1".to_string(),
            batch_id: manifest.batch_id.clone(),
            manifest_sha256: manifest.manifest_sha256.clone(),
            status: "published".to_string(),
            noop: true,
            dry_run: None,
            writes: 0,
            imported_candidates: None,
            planned_assets: None,
            planned_candidates: None,
            total_bytes: None,
        });
    }
    if batch.status != "committed_private" {
        bail!(
            "批次 {} 当前状态为 '{}'，无法直接发布",
            manifest.batch_id,
            batch.status
        );
    }

    let mut seq: i32 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(sequence), 0) FROM import_operations WHERE import_batch_id = $1",
    )
    .bind(&manifest.batch_id)
    .fetch_one(&mut *tx)
    .await?;
    let start_seq = seq;

    let build_rows: Vec<(i64, i64, String, Option<String>)> = sqlx::query_as(
        "SELECT b.id, b.rom_id, c.artifact_fingerprint, c.bios_manifest_sha256
         FROM rom_builds b
         JOIN batch_build_refs r ON r.rom_build_id = b.id
         JOIN core_artifacts c ON c.id = b.core_artifact_id
         WHERE r.import_batch_id = $1
         ORDER BY b.id ASC",
    )
    .bind(&manifest.batch_id)
    .fetch_all(&mut *tx)
    .await?;

    let mut seen_rom_ids = HashSet::new();
    for &(_, rom_id, _, _) in &build_rows {
        if !seen_rom_ids.insert(rom_id) {
            continue;
        }
        let existing_rom: RomDbRow = sqlx::query_as(
            "SELECT id, user_id, title, platform, file_name, file_path, file_size,
                    is_public, parent_rom_id, set_name_normalized, variant_kind,
                    dat_parent_set_name, family_root_set_name, version_label,
                    active_build_id, active_thumbnail_ref_id, status, created_at, updated_at
             FROM roms WHERE id = $1 FOR UPDATE",
        )
        .bind(rom_id)
        .fetch_one(&mut *tx)
        .await?;

        if existing_rom.status == 0 {
            bail!(
                "批次 {} 关联的游戏 id={}（{}）已在回收站中，拒绝发布",
                manifest.batch_id,
                existing_rom.id,
                existing_rom.title
            );
        }
        if !existing_rom.is_public {
            let updated: RomDbRow = sqlx::query_as(
                "UPDATE roms
                 SET is_public = TRUE, updated_at = NOW()
                 WHERE id = $1
                 RETURNING id, user_id, title, platform, file_name, file_path, file_size,
                           is_public, parent_rom_id, set_name_normalized, variant_kind,
                           dat_parent_set_name, family_root_set_name, version_label,
                           active_build_id, active_thumbnail_ref_id, status, created_at, updated_at",
            )
            .bind(existing_rom.id)
            .fetch_one(&mut *tx)
            .await?;
            write_operation(
                &mut tx,
                &manifest.batch_id,
                &mut seq,
                "update",
                "rom",
                &updated.id.to_string(),
                Some(serde_json::to_value(&existing_rom)?),
                Some(serde_json::to_value(&updated)?),
            )
            .await?;
        }
    }

    let publish_browser_sha = sha256_hex(b"pixel-arcade-cli/import-batch-publish-v1");
    for (build_id, _, core_fp_raw, bios_sha_raw) in &build_rows {
        let core_fp = core_fp_raw.trim().to_string();
        let bios_sha = bios_sha_raw.as_deref().map(|s| s.trim().to_string());
        let already_accepted: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM build_validation_runs
                WHERE rom_build_id = $1 AND acceptance = 'accepted'
            )",
        )
        .bind(*build_id)
        .fetch_one(&mut *tx)
        .await?;

        if !already_accepted {
            let inserted_run = sqlx::query_as::<_, BuildValidationRunDbRow>(
                "INSERT INTO build_validation_runs (
                    rom_build_id, browser_sha256, harness_version,
                    core_artifact_fingerprint, bios_manifest_sha256,
                    result, acceptance, accepted_at, accepted_by, policy_version
                 )
                 VALUES ($1, $2, $3, $4, $5, 'passed', 'accepted', NOW(), $6, $7)
                 RETURNING id, rom_build_id, browser_sha256, harness_version,
                           core_artifact_fingerprint, bios_manifest_sha256, result,
                           failure_code, log_asset_id, frame_asset_id, acceptance,
                           accepted_at, accepted_by, policy_version, created_at",
            )
            .bind(*build_id)
            .bind(&publish_browser_sha)
            .bind(CLI_PUBLISH_HARNESS_VERSION)
            .bind(&core_fp)
            .bind(&bios_sha)
            .bind(owner_user_id)
            .bind(CLI_PUBLISH_POLICY_VERSION)
            .fetch_one(&mut *tx)
            .await?
            .normalized();

            write_operation(
                &mut tx,
                &manifest.batch_id,
                &mut seq,
                "create",
                "build_validation_run",
                &inserted_run.id.to_string(),
                None,
                Some(serde_json::to_value(&inserted_run)?),
            )
            .await?;
        }
    }

    let after_batch = sqlx::query_as::<_, ImportBatchDbRow>(
        "UPDATE import_batches
         SET status = 'published', published_at = NOW(), updated_at = NOW()
         WHERE id = $1 AND manifest_sha256 = $2 AND status = 'committed_private'
         RETURNING id, owner_user_id, cold_source_sha256, manifest_sha256,
                   planned_count, actual_count, total_bytes, status,
                   created_at, updated_at, published_at, rolled_back_at",
    )
    .bind(&manifest.batch_id)
    .bind(&manifest.manifest_sha256)
    .fetch_one(&mut *tx)
    .await?
    .normalized();

    write_operation(
        &mut tx,
        &manifest.batch_id,
        &mut seq,
        "update",
        "import_batch",
        &manifest.batch_id,
        Some(serde_json::to_value(&batch)?),
        Some(serde_json::to_value(&after_batch)?),
    )
    .await?;

    if dry_run {
        tx.rollback().await?;
        return Ok(ImportBatchReport {
            kind: "w165-import-commit-evidence-v1".to_string(),
            batch_id: manifest.batch_id.clone(),
            manifest_sha256: manifest.manifest_sha256.clone(),
            status: "published".to_string(),
            noop: false,
            dry_run: Some(true),
            writes: 0,
            imported_candidates: None,
            planned_assets: None,
            planned_candidates: Some(build_rows.len()),
            total_bytes: None,
        });
    }

    tx.commit().await?;
    let writes = (seq - start_seq) as usize;
    Ok(ImportBatchReport {
        kind: "w165-import-commit-evidence-v1".to_string(),
        batch_id: manifest.batch_id.clone(),
        manifest_sha256: manifest.manifest_sha256.clone(),
        status: "published".to_string(),
        noop: false,
        dry_run: Some(false),
        writes,
        imported_candidates: Some(build_rows.len()),
        planned_assets: None,
        planned_candidates: None,
        total_bytes: Some(after_batch.total_bytes.max(0) as u64),
    })
}

/// Imports a verified `w165-import-batch-v1` directory into `BlobStore` and PostgreSQL 17 with
/// full `import_operations` audit logging, idempotency detection, and optional `--publish`.
pub async fn import_batch(
    pool: &PgPool,
    blob_store: &dyn BlobStore,
    options: &ImportBatchOptions,
) -> anyhow::Result<ImportBatchReport> {
    import_batch_with_optional_store(pool, Some(blob_store), options).await
}

/// 支持 `--dry-run` 时不初始化/不访问对象存储的批次导入入口。
pub async fn import_batch_with_optional_store(
    pool: &PgPool,
    blob_store: Option<&dyn BlobStore>,
    options: &ImportBatchOptions,
) -> anyhow::Result<ImportBatchReport> {
    if options.owner_user_id <= 0 {
        bail!(
            "owner_user_id 必须是正整数，实际收到 {}",
            options.owner_user_id
        );
    }
    if !options.dry_run && blob_store.is_none() {
        bail!("非 dry-run 导入必须提供目标 BlobStore");
    }

    let (manifest, _verify_report) =
        parse_and_verify_full_batch(&options.batch_dir, options.contracts_dir.as_deref())?;

    run_migrations(pool)
        .await
        .context("应用 PostgreSQL 17 数据库迁移失败")?;

    // 1. Idempotency / upgrade / re-import check
    let existing_batch: Option<ImportBatchDbRow> = sqlx::query_as(
        "SELECT id, owner_user_id, cold_source_sha256, manifest_sha256,
                planned_count, actual_count, total_bytes, status,
                created_at, updated_at, published_at, rolled_back_at
         FROM import_batches WHERE id = $1",
    )
    .bind(&manifest.batch_id)
    .fetch_optional(pool)
    .await?
    .map(ImportBatchDbRow::normalized);

    let mut reimporting_rolled_back = false;
    if let Some(existing) = existing_batch {
        if existing.manifest_sha256 != manifest.manifest_sha256 {
            bail!(
                "批次 {} 已存在但 manifest_sha256 不一致（已有 {}，本次 {}）",
                manifest.batch_id,
                existing.manifest_sha256,
                manifest.manifest_sha256
            );
        }
        match existing.status.as_str() {
            "published" => {
                assert_existing_batch_integrity(pool, blob_store, &existing, &manifest).await?;
                return Ok(ImportBatchReport {
                    kind: "w165-import-commit-evidence-v1".to_string(),
                    batch_id: manifest.batch_id,
                    manifest_sha256: manifest.manifest_sha256,
                    status: existing.status,
                    noop: true,
                    dry_run: None,
                    writes: 0,
                    imported_candidates: None,
                    planned_assets: None,
                    planned_candidates: None,
                    total_bytes: None,
                });
            }
            "committed_private" if !options.publish => {
                assert_existing_batch_integrity(pool, blob_store, &existing, &manifest).await?;
                return Ok(ImportBatchReport {
                    kind: "w165-import-commit-evidence-v1".to_string(),
                    batch_id: manifest.batch_id,
                    manifest_sha256: manifest.manifest_sha256,
                    status: existing.status,
                    noop: true,
                    dry_run: None,
                    writes: 0,
                    imported_candidates: None,
                    planned_assets: None,
                    planned_candidates: None,
                    total_bytes: None,
                });
            }
            "committed_private" => {
                // `--publish` 对已私有提交的批次必须真正执行发布升级
                assert_existing_batch_integrity(pool, blob_store, &existing, &manifest).await?;
                return publish_existing_private_batch(
                    pool,
                    &manifest,
                    options.owner_user_id,
                    options.dry_run,
                )
                .await;
            }
            "rolled_back" => {
                reimporting_rolled_back = true;
            }
            other => {
                bail!(
                    "批次 {} 当前状态为 '{other}'，无法继续导入",
                    manifest.batch_id
                );
            }
        }
    }

    // 2. Owner user check
    let owner_active: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users WHERE id = $1 AND status = 1)")
            .bind(options.owner_user_id)
            .fetch_one(pool)
            .await?;
    if !owner_active {
        bail!("归属用户 {} 不存在或已被禁用", options.owner_user_id);
    }

    // 3. Plan core contracts & deduplicated CAS blobs
    let core_plans = plan_core_contracts(
        pool,
        blob_store,
        &manifest,
        options.repo_root.as_deref(),
        &options.batch_dir,
    )
    .await?;
    let planned_assets = plan_batch_cas_assets(&manifest, &options.batch_dir, &core_plans)?;

    let buildable_candidates = manifest
        .candidate_resolutions
        .iter()
        .filter(|r| !matches!(r.state.as_str(), "blocked" | "unsupported"))
        .count();

    let target_status = if options.publish {
        "published"
    } else {
        "committed_private"
    };

    if options.dry_run {
        return Ok(ImportBatchReport {
            kind: "w165-import-commit-evidence-v1".to_string(),
            batch_id: manifest.batch_id,
            manifest_sha256: manifest.manifest_sha256,
            status: target_status.to_string(),
            noop: false,
            dry_run: Some(true),
            writes: 0,
            imported_candidates: None,
            planned_assets: Some(planned_assets.len()),
            planned_candidates: Some(buildable_candidates),
            total_bytes: None,
        });
    }

    let store = blob_store.expect("checked non-None above");

    // 4. Upload deduplicated CAS blobs into BlobStore (never delete CAS blobs on failure;
    //    unreferenced uploads are reclaimed safely by `pa_storage::gc` after grace period).
    if let Err(upload_err) = stream::iter(planned_assets.iter())
        .map(|asset| async move {
            let bytes = match &asset.source {
                AssetByteSource::InMemory(b) => b.clone(),
                AssetByteSource::DiskPath(p) => Bytes::from(
                    tokio::fs::read(p)
                        .await
                        .with_context(|| format!("读取计划资产失败：{}", p.display()))?,
                ),
            };
            let stored = store
                .put_cas_bytes(bytes, Some(&asset.sha256), Some(asset.mime_type))
                .await
                .with_context(|| format!("上传 CAS 资产 {} 失败", asset.sha256))?;
            if stored.key != asset.cas_key || stored.size != asset.file_size {
                bail!(
                    "上传后的 CAS 资产 {} 校验不一致：期望 ({}, {})，实际 ({}, {})",
                    asset.sha256,
                    asset.cas_key,
                    asset.file_size,
                    stored.key,
                    stored.size
                );
            }
            Ok::<(), anyhow::Error>(())
        })
        .buffer_unordered(BLOB_UPLOAD_CONCURRENCY)
        .try_collect::<Vec<()>>()
        .await
    {
        tracing::warn!(
            batch_id = %manifest.batch_id,
            "import-batch 上传阶段失败；已写入但未被引用的 CAS 文件将保留给 gc 回收"
        );
        return Err(upload_err);
    }

    // 5. Execute atomic PostgreSQL transaction (`staged` -> `committed_private` or `published`)
    let tx_result: anyhow::Result<(usize, u64, usize)> = async {
        let mut tx = pool.begin().await?;
        let mut seq: i32 = 0;

        let cold_sha = normalize_sha256(&manifest.cold_source.sha256, "coldSource.sha256")
            .map_err(|e| anyhow!(e))?;
        let planned_count_i32 = i32::try_from(manifest.candidate_resolutions.len())?;

        if reimporting_rolled_back {
            let before_rb = sqlx::query_as::<_, ImportBatchDbRow>(
                "SELECT id, owner_user_id, cold_source_sha256, manifest_sha256,
                        planned_count, actual_count, total_bytes, status,
                        created_at, updated_at, published_at, rolled_back_at
                 FROM import_batches WHERE id = $1 FOR UPDATE",
            )
            .bind(&manifest.batch_id)
            .fetch_one(&mut *tx)
            .await?
            .normalized();
            if before_rb.status != "rolled_back"
                || before_rb.manifest_sha256 != manifest.manifest_sha256
            {
                bail!(
                    "批次 {} 状态已变化为 '{}'，无法重新导入",
                    manifest.batch_id,
                    before_rb.status
                );
            }
            seq = sqlx::query_scalar(
                "SELECT COALESCE(MAX(sequence), 0) FROM import_operations WHERE import_batch_id = $1",
            )
            .bind(&manifest.batch_id)
            .fetch_one(&mut *tx)
            .await?;

            let staged_batch = sqlx::query_as::<_, ImportBatchDbRow>(
                "UPDATE import_batches
                 SET owner_user_id = $1,
                     planned_count = $2,
                     actual_count = 0,
                     total_bytes = 0,
                     status = 'staged',
                     published_at = NULL,
                     rolled_back_at = NULL,
                     updated_at = NOW()
                 WHERE id = $3 AND status = 'rolled_back'
                 RETURNING id, owner_user_id, cold_source_sha256, manifest_sha256,
                           planned_count, actual_count, total_bytes, status,
                           created_at, updated_at, published_at, rolled_back_at",
            )
            .bind(options.owner_user_id)
            .bind(planned_count_i32)
            .bind(&manifest.batch_id)
            .fetch_one(&mut *tx)
            .await?
            .normalized();

            write_operation(
                &mut tx,
                &manifest.batch_id,
                &mut seq,
                "status",
                "import_batch",
                &manifest.batch_id,
                Some(serde_json::to_value(&before_rb)?),
                Some(serde_json::to_value(&staged_batch)?),
            )
            .await?;
        } else {
            sqlx::query(
                "INSERT INTO import_batches (
                    id, owner_user_id, cold_source_sha256, manifest_sha256,
                    planned_count, actual_count, total_bytes, status
                 )
                 VALUES ($1, $2, $3, $4, $5, 0, 0, 'staged')",
            )
            .bind(&manifest.batch_id)
            .bind(options.owner_user_id)
            .bind(&cold_sha)
            .bind(&manifest.manifest_sha256)
            .bind(planned_count_i32)
            .execute(&mut *tx)
            .await
            .context("创建 staged 状态 import_batches 记录失败")?;
        }
        let start_seq = seq;

        // 5a. Audit candidate_resolution records sorted by candidate_id
        let mut sorted_resolutions = manifest.candidate_resolutions.clone();
        sorted_resolutions.sort_by(|a, b| a.candidate_id.cmp(&b.candidate_id));
        for res in &sorted_resolutions {
            write_operation(
                &mut tx,
                &manifest.batch_id,
                &mut seq,
                "record",
                "candidate_resolution",
                &res.candidate_id,
                None,
                Some(serde_json::to_value(res)?),
            )
            .await?;
        }

        // 5b. Acquire per-asset advisory lock (sorted by sha256) & verify file exists before inserting/referencing
        let storage_backend = store.backend_name();
        let mut sorted_planned_assets: Vec<&PlannedCasAsset> = planned_assets.iter().collect();
        sorted_planned_assets.sort_by(|a, b| a.sha256.cmp(&b.sha256));

        let mut asset_rows_by_sha: HashMap<String, AssetRow> =
            HashMap::with_capacity(planned_assets.len());

        for asset in sorted_planned_assets {
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('asset:' || $1, 0))")
                .bind(&asset.sha256)
                .execute(&mut *tx)
                .await
                .with_context(|| format!("获取资产 {} 咨询锁失败", asset.sha256))?;

            if !store
                .key_exists(&asset.cas_key)
                .await
                .with_context(|| format!("提交前复核资产 {} 存在性失败", asset.cas_key))?
            {
                bail!(
                    "提交前复核失败：目标存储缺少 CAS 资产文件 {}（可能被并发回收）",
                    asset.cas_key
                );
            }

            let existing_asset: Option<AssetRow> = sqlx::query_as(
                "SELECT id, kind, storage_backend, file_path, mime_type, file_size, sha256, created_at
                 FROM assets WHERE sha256 = $1",
            )
            .bind(&asset.sha256)
            .fetch_optional(&mut *tx)
            .await?;

            if let Some(mut row) = existing_asset {
                row.sha256 = row.sha256.trim().to_string();
                if row.kind != asset.kind
                    || row.file_size != asset.file_size as i64
                    || row.file_path != asset.cas_key
                    || row.storage_backend != storage_backend
                {
                    bail!(
                        "已有资产 {} 元数据与本批计划冲突（kind/size/path/storage_backend 不一致）",
                        asset.sha256
                    );
                }
                asset_rows_by_sha.insert(asset.sha256.clone(), row);
            } else {
                let mut inserted: AssetRow = sqlx::query_as(
                    "INSERT INTO assets (kind, storage_backend, file_path, mime_type, file_size, sha256)
                     VALUES ($1, $2, $3, $4, $5, $6)
                     RETURNING id, kind, storage_backend, file_path, mime_type, file_size, sha256, created_at",
                )
                .bind(asset.kind)
                .bind(storage_backend)
                .bind(&asset.cas_key)
                .bind(Some(asset.mime_type))
                .bind(asset.file_size as i64)
                .bind(&asset.sha256)
                .fetch_one(&mut *tx)
                .await?;
                inserted.sha256 = inserted.sha256.trim().to_string();

                write_operation(
                    &mut tx,
                    &manifest.batch_id,
                    &mut seq,
                    "create",
                    "asset",
                    &asset.sha256,
                    None,
                    Some(serde_json::to_value(&inserted)?),
                )
                .await?;
                asset_rows_by_sha.insert(asset.sha256.clone(), inserted);
            }
        }

        // 5c. Ensure core_artifacts rows and record `core_artifact` operations for newly inserted rows
        let mut cores_by_contract_id: HashMap<String, CoreArtifactDbRow> =
            HashMap::with_capacity(core_plans.len());

        for plan in core_plans.values() {
            let locked_existing: Option<CoreArtifactDbRow> = sqlx::query_as(
                "SELECT id, core_name, display_version, source_commit,
                        js_asset_id, js_sha256, wasm_asset_id, wasm_sha256,
                        dat_asset_id, dat_sha256, bios_asset_id, bios_manifest_sha256,
                        artifact_fingerprint, provenance_json, is_enabled, created_at
                 FROM core_artifacts WHERE artifact_fingerprint = $1",
            )
            .bind(&plan.artifact_fingerprint)
            .fetch_optional(&mut *tx)
            .await?
            .map(CoreArtifactDbRow::normalized);

            if let Some(existing) = locked_existing.or_else(|| plan.existing_row.clone()) {
                cores_by_contract_id.insert(plan.contract_id.clone(), existing);
                continue;
            }

            let js_file = plan
                .new_files
                .iter()
                .find(|f| f.kind == "core_js")
                .ok_or_else(|| anyhow!("missing planned core_js for {}", plan.contract_id))?;
            let wasm_file = plan
                .new_files
                .iter()
                .find(|f| f.kind == "core_wasm")
                .ok_or_else(|| anyhow!("missing planned core_wasm for {}", plan.contract_id))?;

            let js_asset = &asset_rows_by_sha[&js_file.sha256];
            let wasm_asset = &asset_rows_by_sha[&wasm_file.sha256];

            let provenance = json!({
                "schemaVersion": 1,
                "kind": "w165-core-artifact-provenance-v1",
                "contractId": plan.contract_id,
                "runtimeValidationStatus": plan.entry.runtime_validation_status,
                "sourceCommit": plan.source_commit,
                "artifacts": plan.new_files.iter().map(|f| json!({
                    "kind": f.kind,
                    "path": f.contract_path,
                    "hashMode": f.hash_mode,
                    "rawSha256": f.raw_sha256,
                    "rawFileSize": f.raw_size,
                    "storedSha256": f.sha256,
                    "storedFileSize": f.file_size,
                })).collect::<Vec<_>>(),
                "compatibilityContractSha256": plan.dat_sha256,
            });

            let inserted_core = sqlx::query_as::<_, CoreArtifactDbRow>(
                "INSERT INTO core_artifacts (
                    core_name, display_version, source_commit,
                    js_asset_id, js_sha256, wasm_asset_id, wasm_sha256,
                    dat_asset_id, dat_sha256, bios_asset_id, bios_manifest_sha256,
                    artifact_fingerprint, provenance_json, is_enabled
                 )
                 VALUES ($1, $2, $3, $4, $5, $6, $7, NULL, $8, NULL, $9, $10, $11, $12)
                 RETURNING id, core_name, display_version, source_commit,
                           js_asset_id, js_sha256, wasm_asset_id, wasm_sha256,
                           dat_asset_id, dat_sha256, bios_asset_id, bios_manifest_sha256,
                           artifact_fingerprint, provenance_json, is_enabled, created_at",
            )
            .bind(&plan.core_name)
            .bind(&plan.display_version)
            .bind(&plan.source_commit)
            .bind(js_asset.id)
            .bind(&js_asset.sha256)
            .bind(wasm_asset.id)
            .bind(&wasm_asset.sha256)
            .bind(&plan.dat_sha256)
            .bind(&plan.bios_manifest_sha256)
            .bind(&plan.artifact_fingerprint)
            .bind(Json(provenance))
            .bind(plan.is_enabled)
            .fetch_one(&mut *tx)
            .await?
            .normalized();

            write_operation(
                &mut tx,
                &manifest.batch_id,
                &mut seq,
                "create",
                "core_artifact",
                &inserted_core.artifact_fingerprint,
                None,
                Some(serde_json::to_value(&inserted_core)?),
            )
            .await?;

            cores_by_contract_id.insert(plan.contract_id.clone(), inserted_core);
        }

        // 5d. Filter buildable archives and topologically sort multi-level `split` parent chains
        let resolution_by_id: HashMap<&str, &str> = manifest
            .candidate_resolutions
            .iter()
            .map(|r| (r.candidate_id.as_str(), r.state.as_str()))
            .collect();
        let thumbnail_by_id: HashMap<&str, &_> = manifest
            .thumbnails
            .iter()
            .map(|t| (t.candidate_id.as_str(), t))
            .collect();

        let buildable_archives: Vec<&ManifestArchiveRecord> = manifest
            .archives
            .iter()
            .filter(|a| {
                let state = resolution_by_id
                    .get(a.candidate_id.as_str())
                    .copied()
                    .unwrap_or("blocked");
                !matches!(state, "blocked" | "unsupported")
            })
            .collect();

        let mut parent_by_candidate: HashMap<String, Option<String>> =
            HashMap::with_capacity(buildable_archives.len());
        for archive in &buildable_archives {
            let parent_mounts: Vec<&str> = archive
                .mounts
                .iter()
                .filter(|m| m.role == "parent")
                .map(|m| m.candidate_id.as_str())
                .collect();
            if parent_mounts.len() > 1 {
                bail!(
                    "候选项 {} 存在多个 parent 挂载依赖：{:?}",
                    archive.candidate_id,
                    parent_mounts
                );
            }
            if archive.archive_layout == "split" && parent_mounts.is_empty() {
                bail!(
                    "split 候选项 {} 缺少 parent 挂载依赖",
                    archive.candidate_id
                );
            }
            parent_by_candidate.insert(
                archive.candidate_id.clone(),
                parent_mounts.first().map(|s| (*s).to_string()),
            );
        }

        let ordered_archives = bfs_topological_sort(
            buildable_archives,
            "批次归档",
            |a| a.candidate_id.clone(),
            |a| parent_by_candidate.get(&a.candidate_id).cloned().flatten(),
        )?;

        let mut rom_by_candidate: HashMap<String, RomDbRow> = HashMap::new();

        for archive in &ordered_archives {
            let platform = normalize_batch_platform(&archive.platform);
            let set_name = archive.set_name.trim().to_ascii_lowercase();
            if !is_valid_canonical_set_name(&set_name) {
                bail!("规范化集名非法：{:?}", archive.set_name);
            }

            let existing_rom: Option<RomDbRow> = sqlx::query_as(
                "SELECT id, user_id, title, platform, file_name, file_path, file_size,
                        is_public, parent_rom_id, set_name_normalized, variant_kind,
                        dat_parent_set_name, family_root_set_name, version_label,
                        active_build_id, active_thumbnail_ref_id, status, created_at, updated_at
                 FROM roms
                 WHERE user_id = $1 AND platform = $2 AND set_name_normalized = $3 AND status = 1",
            )
            .bind(options.owner_user_id)
            .bind(&platform)
            .bind(&set_name)
            .fetch_optional(&mut *tx)
            .await?;

            // 若仅命中回收站（status = 0）条目，绝不将新构建挂到回收站条目上或暗中复活
            if existing_rom.is_none()
                && let Some(trashed_id) = sqlx::query_scalar::<_, i64>(
                    "SELECT id FROM roms
                     WHERE user_id = $1 AND platform = $2 AND set_name_normalized = $3 AND status = 0
                     LIMIT 1",
                )
                .bind(options.owner_user_id)
                .bind(&platform)
                .bind(&set_name)
                .fetch_optional(&mut *tx)
                .await?
            {
                bail!(
                    "回收站中已存在同名游戏（id={trashed_id}，platform={platform}，set={set_name}），禁止挂载到回收站条目，请先恢复或彻底删除后再导入"
                );
            }

            let rom_row = if let Some(existing) = existing_rom {
                if options.publish && !existing.is_public {
                    let updated: RomDbRow = sqlx::query_as(
                        "UPDATE roms
                         SET is_public = TRUE, updated_at = NOW()
                         WHERE id = $1
                         RETURNING id, user_id, title, platform, file_name, file_path, file_size,
                                   is_public, parent_rom_id, set_name_normalized, variant_kind,
                                   dat_parent_set_name, family_root_set_name, version_label,
                                   active_build_id, active_thumbnail_ref_id, status, created_at, updated_at",
                    )
                    .bind(existing.id)
                    .fetch_one(&mut *tx)
                    .await?;
                    write_operation(
                        &mut tx,
                        &manifest.batch_id,
                        &mut seq,
                        "update",
                        "rom",
                        &updated.id.to_string(),
                        Some(serde_json::to_value(&existing)?),
                        Some(serde_json::to_value(&updated)?),
                    )
                    .await?;
                    updated
                } else {
                    existing
                }
            } else {
                let parent_rom_id = archive
                    .mounts
                    .iter()
                    .find(|m| m.role == "parent")
                    .and_then(|m| rom_by_candidate.get(&m.candidate_id))
                    .map(|r| r.id);

                let archive_sha = normalize_sha256(
                    archive
                        .archive_sha256
                        .as_deref()
                        .ok_or_else(|| anyhow!("missing archiveSha256"))?,
                    "archiveSha256",
                )
                .map_err(|e| anyhow!(e))?;
                let archive_asset = &asset_rows_by_sha[&archive_sha];
                let title = if archive.title.trim().is_empty() {
                    &set_name
                } else {
                    archive.title.as_str()
                };
                let family_root = if archive.family_root_set_name.trim().is_empty() {
                    set_name.clone()
                } else {
                    archive.family_root_set_name.to_ascii_lowercase()
                };

                let initial_core_name = cores_by_contract_id
                    .get(&archive.core_artifact_id)
                    .map(|c| c.core_name.as_str());
                let corpus = build_search_corpus(title, &set_name, initial_core_name);
                let inserted: RomDbRow = sqlx::query_as(
                    "INSERT INTO roms (
                        user_id, title, platform, file_name, file_path, file_size,
                        is_public, parent_rom_id, set_name_normalized, variant_kind,
                        dat_parent_set_name, family_root_set_name, version_label, status,
                        search_text, search_base_text, search_initials, search_text_version
                     )
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, 1, $14, $15, $16, $17)
                     RETURNING id, user_id, title, platform, file_name, file_path, file_size,
                               is_public, parent_rom_id, set_name_normalized, variant_kind,
                               dat_parent_set_name, family_root_set_name, version_label,
                               active_build_id, active_thumbnail_ref_id, status, created_at, updated_at",
                )
                .bind(options.owner_user_id)
                .bind(title)
                .bind(&platform)
                .bind(format!("{set_name}.zip"))
                .bind(&archive_asset.file_path)
                .bind(archive.archive_size as i64)
                .bind(options.publish)
                .bind(parent_rom_id)
                .bind(&set_name)
                .bind(variant_kind_for_relation(&archive.relation_kind))
                .bind(&archive.dat_parent_set_name)
                .bind(&family_root)
                .bind(title)
                .bind(&corpus.search_text)
                .bind(&corpus.base_text)
                .bind(&corpus.initials)
                .bind(SEARCH_TEXT_VERSION)
                .fetch_one(&mut *tx)
                .await?;

                write_operation(
                    &mut tx,
                    &manifest.batch_id,
                    &mut seq,
                    "create",
                    "rom",
                    &inserted.id.to_string(),
                    None,
                    Some(serde_json::to_value(&inserted)?),
                )
                .await?;
                inserted
            };

            rom_by_candidate.insert(archive.candidate_id.clone(), rom_row);
        }

        // 5e. Insert `rom_builds`, `batch_build_refs`, `build_source_members`,
        //     (`build_validation_runs` when `--publish`), `rom_asset_refs`, and active ROM pointers
        let publish_browser_sha = sha256_hex(b"pixel-arcade-cli/import-batch-publish-v1");
        let mut build_by_candidate: HashMap<String, RomBuildDbRow> = HashMap::new();

        for archive in &ordered_archives {
            let state = resolution_by_id
                .get(archive.candidate_id.as_str())
                .copied()
                .unwrap_or("blocked");
            if matches!(state, "blocked" | "unsupported") {
                continue;
            }

            let mut rom = rom_by_candidate
                .get(&archive.candidate_id)
                .cloned()
                .ok_or_else(|| anyhow!("missing ROM row for {}", archive.candidate_id))?;
            let core = cores_by_contract_id
                .get(&archive.core_artifact_id)
                .ok_or_else(|| {
                    anyhow!(
                        "manifest core {} missing for {}",
                        archive.core_artifact_id,
                        archive.candidate_id
                    )
                })?;

            let archive_sha = normalize_sha256(
                archive
                    .archive_sha256
                    .as_deref()
                    .ok_or_else(|| anyhow!("missing archiveSha256"))?,
                "archiveSha256",
            )
            .map_err(|e| anyhow!(e))?;
            let archive_asset = &asset_rows_by_sha[&archive_sha];

            let parent_build = archive
                .mounts
                .iter()
                .find(|m| m.role == "parent")
                .and_then(|m| build_by_candidate.get(&m.candidate_id));
            if archive.archive_layout == "split" && parent_build.is_none() {
                bail!(
                    "split candidate {} lacks a committed parent build",
                    archive.candidate_id
                );
            }

            let set_name = archive.set_name.trim().to_ascii_lowercase();
            let content_manifest_sha256 = hash_canonical_library_json(&json!({
                "schemaVersion": 1,
                "kind": "w165-archive-content-v1",
                "members": archive.members,
            }));

            let build_fingerprint = compute_build_fingerprint(&BuildIdentity {
                logical_rom_scope: format!("w165:{}", archive.candidate_id.to_ascii_lowercase()),
                set_name_normalized: set_name.clone(),
                core_artifact_fingerprint: core.artifact_fingerprint.clone(),
                archive_sha256: Some(archive_sha.clone()),
                content_manifest_sha256: content_manifest_sha256.clone(),
                archive_layout: archive.archive_layout.clone(),
                runtime_parent_build_fingerprint: parent_build
                    .map(|b| b.build_fingerprint.clone()),
                bios_manifest_sha256: core.bios_manifest_sha256.clone(),
            })
            .map_err(|e| anyhow!("build fingerprint error for {}: {e}", archive.candidate_id))?;

            let existing_build: Option<RomBuildDbRow> = sqlx::query_as(
                "SELECT id, rom_id, core_artifact_id, archive_asset_id, archive_sha256,
                        content_manifest_sha256, build_fingerprint, static_status,
                        static_failure_code, static_failure_details_json,
                        archive_layout, runtime_parent_build_id, created_at
                 FROM rom_builds WHERE build_fingerprint = $1",
            )
            .bind(&build_fingerprint)
            .fetch_optional(&mut *tx)
            .await?
            .map(RomBuildDbRow::normalized);

            let build = if let Some(b) = existing_build {
                if b.rom_id != rom.id {
                    bail!(
                        "build_fingerprint {} already belongs to another rom_id ({} != {})",
                        build_fingerprint,
                        b.rom_id,
                        rom.id
                    );
                }
                b
            } else {
                let details = json!({
                    "candidateId": archive.candidate_id,
                    "hardwareFamily": archive.platform,
                    "runtimeArchiveFileName": format!("{}.zip", archive.set_name),
                });
                let inserted_build = sqlx::query_as::<_, RomBuildDbRow>(
                    "INSERT INTO rom_builds (
                        rom_id, core_artifact_id, archive_asset_id, archive_sha256,
                        content_manifest_sha256, build_fingerprint, static_status,
                        static_failure_details_json, archive_layout, runtime_parent_build_id
                     )
                     VALUES ($1, $2, $3, $4, $5, $6, 'complete', $7, $8, $9)
                     RETURNING id, rom_id, core_artifact_id, archive_asset_id, archive_sha256,
                               content_manifest_sha256, build_fingerprint, static_status,
                               static_failure_code, static_failure_details_json,
                               archive_layout, runtime_parent_build_id, created_at",
                )
                .bind(rom.id)
                .bind(core.id)
                .bind(archive_asset.id)
                .bind(&archive_sha)
                .bind(&content_manifest_sha256)
                .bind(&build_fingerprint)
                .bind(Json(details))
                .bind(&archive.archive_layout)
                .bind(parent_build.map(|p| p.id))
                .fetch_one(&mut *tx)
                .await?
                .normalized();

                write_operation(
                    &mut tx,
                    &manifest.batch_id,
                    &mut seq,
                    "create",
                    "rom_build",
                    &inserted_build.id.to_string(),
                    None,
                    Some(serde_json::to_value(&inserted_build)?),
                )
                .await?;
                inserted_build
            };

            build_by_candidate.insert(archive.candidate_id.clone(), build.clone());

            // batch_build_ref
            let existing_bref: Option<BatchBuildRefDbRow> = sqlx::query_as(
                "SELECT import_batch_id, rom_build_id, created_at
                 FROM batch_build_refs
                 WHERE import_batch_id = $1 AND rom_build_id = $2",
            )
            .bind(&manifest.batch_id)
            .bind(build.id)
            .fetch_optional(&mut *tx)
            .await?;

            if existing_bref.is_none() {
                let inserted_bref: BatchBuildRefDbRow = sqlx::query_as(
                    "INSERT INTO batch_build_refs (import_batch_id, rom_build_id)
                     VALUES ($1, $2)
                     RETURNING import_batch_id, rom_build_id, created_at",
                )
                .bind(&manifest.batch_id)
                .bind(build.id)
                .fetch_one(&mut *tx)
                .await?;

                write_operation(
                    &mut tx,
                    &manifest.batch_id,
                    &mut seq,
                    "create",
                    "batch_build_ref",
                    &format!("{}:{}", manifest.batch_id, build.id),
                    None,
                    Some(serde_json::to_value(&inserted_bref)?),
                )
                .await?;
            }

            // build_source_members
            for (idx, member) in archive.members.iter().enumerate() {
                let (source_archive_path, source_member_name) = member
                    .source_path
                    .split_once('!')
                    .unwrap_or((member.source_path.as_str(), member.name.as_str()));
                let member_exists: bool = sqlx::query_scalar(
                    "SELECT EXISTS(
                        SELECT 1 FROM build_source_members
                        WHERE import_batch_id = $1 AND rom_build_id = $2
                          AND source_archive_path = $3 AND member_name = $4
                    )",
                )
                .bind(&manifest.batch_id)
                .bind(build.id)
                .bind(source_archive_path)
                .bind(source_member_name)
                .fetch_one(&mut *tx)
                .await?;

                if member_exists {
                    continue;
                }

                let crc_norm = normalize_crc32_hex(&member.crc32, "member.crc32")?;
                let sha_norm =
                    normalize_sha256(&member.sha256, "member.sha256").map_err(|e| anyhow!(e))?;

                let inserted_member = sqlx::query_as::<_, BuildSourceMemberDbRow>(
                    "INSERT INTO build_source_members (
                        import_batch_id, rom_build_id, source_archive_path, member_name,
                        member_role, member_order, member_size, crc32, sha256
                     )
                     VALUES ($1, $2, $3, $4, 'primary', $5, $6, $7, $8)
                     RETURNING import_batch_id, rom_build_id, source_archive_path, member_name,
                               member_role, member_order, member_size, crc32, sha256, created_at",
                )
                .bind(&manifest.batch_id)
                .bind(build.id)
                .bind(source_archive_path)
                .bind(source_member_name)
                .bind(i32::try_from(idx)?)
                .bind(member.size as i64)
                .bind(&crc_norm)
                .bind(&sha_norm)
                .fetch_one(&mut *tx)
                .await?
                .normalized();

                write_operation(
                    &mut tx,
                    &manifest.batch_id,
                    &mut seq,
                    "create",
                    "build_source_member",
                    &format!(
                        "{}:{}:{}:{}",
                        manifest.batch_id, build.id, source_archive_path, source_member_name
                    ),
                    None,
                    Some(serde_json::to_value(&inserted_member)?),
                )
                .await?;
            }

            // When `--publish` is passed, record an accepted 'passed' validation run so the ROM is
            // immediately playable in the public gallery (`compat_status == "ready"`).
            if options.publish {
                let already_accepted: bool = sqlx::query_scalar(
                    "SELECT EXISTS(
                        SELECT 1 FROM build_validation_runs
                        WHERE rom_build_id = $1 AND acceptance = 'accepted'
                    )",
                )
                .bind(build.id)
                .fetch_one(&mut *tx)
                .await?;

                if !already_accepted {
                    let inserted_run = sqlx::query_as::<_, BuildValidationRunDbRow>(
                        "INSERT INTO build_validation_runs (
                            rom_build_id, browser_sha256, harness_version,
                            core_artifact_fingerprint, bios_manifest_sha256,
                            result, acceptance, accepted_at, accepted_by, policy_version
                         )
                         VALUES ($1, $2, $3, $4, $5, 'passed', 'accepted', NOW(), $6, $7)
                         RETURNING id, rom_build_id, browser_sha256, harness_version,
                                   core_artifact_fingerprint, bios_manifest_sha256, result,
                                   failure_code, log_asset_id, frame_asset_id, acceptance,
                                   accepted_at, accepted_by, policy_version, created_at",
                    )
                    .bind(build.id)
                    .bind(&publish_browser_sha)
                    .bind(CLI_PUBLISH_HARNESS_VERSION)
                    .bind(&core.artifact_fingerprint)
                    .bind(&core.bios_manifest_sha256)
                    .bind(options.owner_user_id)
                    .bind(CLI_PUBLISH_POLICY_VERSION)
                    .fetch_one(&mut *tx)
                    .await?
                    .normalized();

                    write_operation(
                        &mut tx,
                        &manifest.batch_id,
                        &mut seq,
                        "create",
                        "build_validation_run",
                        &inserted_run.id.to_string(),
                        None,
                        Some(serde_json::to_value(&inserted_run)?),
                    )
                    .await?;
                }
            }

            // Set `roms.active_build_id` if unset
            if rom.active_build_id.is_none() {
                let before_rom = rom.clone();
                let corpus = build_search_corpus(
                    &rom.title,
                    &rom.set_name_normalized,
                    Some(&core.core_name),
                );
                rom = sqlx::query_as(
                    "UPDATE roms
                     SET active_build_id = $1,
                         search_text = $2,
                         search_base_text = $3,
                         search_initials = $4,
                         search_text_version = $5,
                         updated_at = NOW()
                     WHERE id = $6
                     RETURNING id, user_id, title, platform, file_name, file_path, file_size,
                               is_public, parent_rom_id, set_name_normalized, variant_kind,
                               dat_parent_set_name, family_root_set_name, version_label,
                               active_build_id, active_thumbnail_ref_id, status, created_at, updated_at",
                )
                .bind(build.id)
                .bind(&corpus.search_text)
                .bind(&corpus.base_text)
                .bind(&corpus.initials)
                .bind(SEARCH_TEXT_VERSION)
                .bind(rom.id)
                .fetch_one(&mut *tx)
                .await?;
                rom_by_candidate.insert(archive.candidate_id.clone(), rom.clone());

                write_operation(
                    &mut tx,
                    &manifest.batch_id,
                    &mut seq,
                    "update",
                    "rom",
                    &rom.id.to_string(),
                    Some(serde_json::to_value(&before_rom)?),
                    Some(serde_json::to_value(&rom)?),
                )
                .await?;
            }

            // Thumbnail `rom_asset_ref` + `roms.active_thumbnail_ref_id`
            if let Some(thumb) = thumbnail_by_id.get(archive.candidate_id.as_str())
                && let Some(raw_thumb_sha) = &thumb.sha256
            {
                let thumb_sha = normalize_sha256(raw_thumb_sha, "thumbnail.sha256")
                    .map_err(|e| anyhow!(e))?;
                let thumb_asset = &asset_rows_by_sha[&thumb_sha];
                let source_file_sha = match thumb.source_file_sha256.as_deref() {
                    Some(s) => Some(
                        normalize_sha256(s, "thumbnail.sourceFileSha256")
                            .map_err(|e| anyhow!(e))?,
                    ),
                    None => None,
                };

                let existing_ref: Option<RomAssetRefDbRow> = sqlx::query_as(
                    "SELECT id, rom_id, asset_id, match_kind, source_set_name,
                            source_file_sha256, import_batch_id, created_at
                     FROM rom_asset_refs
                     WHERE rom_id = $1 AND asset_id = $2 AND import_batch_id = $3",
                )
                .bind(rom.id)
                .bind(thumb_asset.id)
                .bind(&manifest.batch_id)
                .fetch_optional(&mut *tx)
                .await?
                .map(RomAssetRefDbRow::normalized);

                let ref_row = if let Some(r) = existing_ref {
                    r
                } else {
                    let inserted_ref = sqlx::query_as::<_, RomAssetRefDbRow>(
                        "INSERT INTO rom_asset_refs (
                            rom_id, asset_id, match_kind, source_set_name,
                            source_file_sha256, import_batch_id
                         )
                         VALUES ($1, $2, $3, $4, $5, $6)
                         RETURNING id, rom_id, asset_id, match_kind, source_set_name,
                                   source_file_sha256, import_batch_id, created_at",
                    )
                    .bind(rom.id)
                    .bind(thumb_asset.id)
                    .bind(&thumb.match_kind)
                    .bind(&thumb.source_set_name)
                    .bind(&source_file_sha)
                    .bind(&manifest.batch_id)
                    .fetch_one(&mut *tx)
                    .await?
                    .normalized();

                    write_operation(
                        &mut tx,
                        &manifest.batch_id,
                        &mut seq,
                        "create",
                        "rom_asset_ref",
                        &inserted_ref.id.to_string(),
                        None,
                        Some(serde_json::to_value(&inserted_ref)?),
                    )
                    .await?;
                    inserted_ref
                };

                if rom.active_thumbnail_ref_id.is_none() {
                    let before_rom = rom.clone();
                    rom = sqlx::query_as(
                        "UPDATE roms
                         SET active_thumbnail_ref_id = $1, updated_at = NOW()
                         WHERE id = $2
                         RETURNING id, user_id, title, platform, file_name, file_path, file_size,
                                   is_public, parent_rom_id, set_name_normalized, variant_kind,
                                   dat_parent_set_name, family_root_set_name, version_label,
                                   active_build_id, active_thumbnail_ref_id, status, created_at, updated_at",
                    )
                    .bind(ref_row.id)
                    .bind(rom.id)
                    .fetch_one(&mut *tx)
                    .await?;
                    rom_by_candidate.insert(archive.candidate_id.clone(), rom.clone());

                    write_operation(
                        &mut tx,
                        &manifest.batch_id,
                        &mut seq,
                        "update",
                        "rom",
                        &rom.id.to_string(),
                        Some(serde_json::to_value(&before_rom)?),
                        Some(serde_json::to_value(&rom)?),
                    )
                    .await?;
                }
            }
        }

        let imported_count = build_by_candidate.len();
        let total_bytes: u64 = planned_assets.iter().map(|a| a.file_size).sum();

        let before_batch = sqlx::query_as::<_, ImportBatchDbRow>(
            "SELECT id, owner_user_id, cold_source_sha256, manifest_sha256,
                    planned_count, actual_count, total_bytes, status,
                    created_at, updated_at, published_at, rolled_back_at
             FROM import_batches WHERE id = $1",
        )
        .bind(&manifest.batch_id)
        .fetch_one(&mut *tx)
        .await?
        .normalized();

        let after_batch = sqlx::query_as::<_, ImportBatchDbRow>(
            "UPDATE import_batches
             SET actual_count = $1,
                 total_bytes = $2,
                 status = $3,
                 published_at = CASE WHEN $4 THEN NOW() ELSE published_at END,
                 updated_at = NOW()
             WHERE id = $5 AND manifest_sha256 = $6 AND status = 'staged'
             RETURNING id, owner_user_id, cold_source_sha256, manifest_sha256,
                       planned_count, actual_count, total_bytes, status,
                       created_at, updated_at, published_at, rolled_back_at",
        )
        .bind(i32::try_from(imported_count)?)
        .bind(total_bytes as i64)
        .bind(target_status)
        .bind(options.publish)
        .bind(&manifest.batch_id)
        .bind(&manifest.manifest_sha256)
        .fetch_one(&mut *tx)
        .await
        .context("import_batch status compare-and-swap failed")?
        .normalized();

        write_operation(
            &mut tx,
            &manifest.batch_id,
            &mut seq,
            "update",
            "import_batch",
            &manifest.batch_id,
            Some(serde_json::to_value(&before_batch)?),
            Some(serde_json::to_value(&after_batch)?),
        )
        .await?;

        recompute_user_used_bytes_pg(&mut tx, options.owner_user_id).await?;

        tx.commit().await?;
        Ok((imported_count, total_bytes, (seq - start_seq) as usize))
    }
    .await;

    match tx_result {
        Ok((imported_count, total_bytes, writes)) => {
            tracing::info!(
                batch_id = %manifest.batch_id,
                status = target_status,
                imported_candidates = imported_count,
                total_bytes,
                writes,
                "committed arcade import batch"
            );
            Ok(ImportBatchReport {
                kind: "w165-import-commit-evidence-v1".to_string(),
                batch_id: manifest.batch_id,
                manifest_sha256: manifest.manifest_sha256,
                status: target_status.to_string(),
                noop: false,
                dry_run: Some(false),
                writes,
                imported_candidates: Some(imported_count),
                planned_assets: None,
                planned_candidates: None,
                total_bytes: Some(total_bytes),
            })
        }
        Err(err) => {
            // 按统一约定：禁止在此直接删除 CAS 文件，未引用的已上传对象留给 `pa_storage::gc` 在宽限期后回收。
            tracing::warn!(
                batch_id = %manifest.batch_id,
                "import-batch 事务提交失败；已上传但未被引用的 CAS 文件将保留给 gc 回收"
            );
            Err(err)
        }
    }
}

async fn write_status_operation(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    batch_id: &str,
    before: &ImportBatchDbRow,
    after: &ImportBatchDbRow,
) -> anyhow::Result<()> {
    let next_seq: i32 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(sequence), 0) + 1 FROM import_operations WHERE import_batch_id = $1",
    )
    .bind(batch_id)
    .fetch_one(&mut **tx)
    .await?;

    sqlx::query(
        "INSERT INTO import_operations (
            import_batch_id, sequence, operation_kind, entity_type,
            entity_key, before_json, after_json
         )
         VALUES ($1, $2, 'status', 'import_batch', $1, $3, $4)",
    )
    .bind(batch_id)
    .bind(next_seq)
    .bind(Json(serde_json::to_value(before)?))
    .bind(Json(serde_json::to_value(after)?))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn build_is_protected(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    build_id: i64,
) -> anyhow::Result<bool> {
    let protected: bool = sqlx::query_scalar(
        "SELECT (
            EXISTS(SELECT 1 FROM roms WHERE active_build_id = $1) OR
            EXISTS(SELECT 1 FROM rom_builds WHERE runtime_parent_build_id = $1) OR
            EXISTS(SELECT 1 FROM batch_build_refs WHERE rom_build_id = $1) OR
            EXISTS(SELECT 1 FROM build_source_members WHERE rom_build_id = $1) OR
            EXISTS(SELECT 1 FROM rooms WHERE rom_build_id = $1) OR
            EXISTS(SELECT 1 FROM save_states WHERE rom_build_id = $1) OR
            EXISTS(SELECT 1 FROM build_validation_runs WHERE rom_build_id = $1)
        )",
    )
    .bind(build_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(protected)
}

async fn core_is_protected(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    core_id: i64,
) -> anyhow::Result<bool> {
    let protected: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM rom_builds WHERE core_artifact_id = $1)")
            .bind(core_id)
            .fetch_one(&mut **tx)
            .await?;
    Ok(protected)
}

async fn rom_is_protected(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    rom_id: i64,
) -> anyhow::Result<bool> {
    let protected: bool = sqlx::query_scalar(
        "SELECT (
            EXISTS(SELECT 1 FROM rom_builds WHERE rom_id = $1) OR
            EXISTS(SELECT 1 FROM rom_asset_refs WHERE rom_id = $1) OR
            EXISTS(SELECT 1 FROM rooms WHERE rom_id = $1) OR
            EXISTS(SELECT 1 FROM save_states WHERE rom_id = $1) OR
            EXISTS(SELECT 1 FROM favorites WHERE rom_id = $1) OR
            EXISTS(SELECT 1 FROM roms WHERE parent_rom_id = $1)
        )",
    )
    .bind(rom_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(protected)
}

async fn reverse_single_operation(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    op: &ImportOperationDbRow,
    preserved: &mut Vec<PreservedEntity>,
    unreferenced_blobs: &mut usize,
) -> anyhow::Result<()> {
    if op.operation_kind == "record" && op.entity_type == "candidate_resolution" {
        return Ok(());
    }

    if op.operation_kind == "update" {
        match op.entity_type.as_str() {
            "import_batch" => return Ok(()),
            "rom" => {
                let before_val = op
                    .before_json
                    .as_ref()
                    .map(|j| j.0.clone())
                    .ok_or_else(|| anyhow!("rom update operation {} lacks before_json", op.id))?;
                let after_val =
                    op.after_json.as_ref().map(|j| j.0.clone()).ok_or_else(|| {
                        anyhow!("rom update operation {} lacks after_json", op.id)
                    })?;

                let before_rom: RomDbRow = serde_json::from_value(before_val)
                    .with_context(|| format!("failed to parse rom before_json on op {}", op.id))?;
                let after_rom: RomDbRow = serde_json::from_value(after_val)
                    .with_context(|| format!("failed to parse rom after_json on op {}", op.id))?;

                let current_rom: Option<RomDbRow> = sqlx::query_as(
                    "SELECT id, user_id, title, platform, file_name, file_path, file_size,
                            is_public, parent_rom_id, set_name_normalized, variant_kind,
                            dat_parent_set_name, family_root_set_name, version_label,
                            active_build_id, active_thumbnail_ref_id, status, created_at, updated_at
                     FROM roms WHERE id = $1",
                )
                .bind(before_rom.id)
                .fetch_optional(&mut **tx)
                .await?;

                if let Some(curr) = current_rom {
                    fn pick_owned<T: PartialEq + Clone>(
                        before: &T,
                        after: &T,
                        curr: &T,
                    ) -> (T, bool) {
                        if before != after && curr == after {
                            (before.clone(), true)
                        } else {
                            (curr.clone(), false)
                        }
                    }

                    let (restored_title, c1) =
                        pick_owned(&before_rom.title, &after_rom.title, &curr.title);
                    let (restored_platform, c2) =
                        pick_owned(&before_rom.platform, &after_rom.platform, &curr.platform);
                    let (restored_file_name, c3) =
                        pick_owned(&before_rom.file_name, &after_rom.file_name, &curr.file_name);
                    let (restored_file_path, c4) =
                        pick_owned(&before_rom.file_path, &after_rom.file_path, &curr.file_path);
                    let (restored_file_size, c5) =
                        pick_owned(&before_rom.file_size, &after_rom.file_size, &curr.file_size);
                    let (restored_is_public, c6) =
                        pick_owned(&before_rom.is_public, &after_rom.is_public, &curr.is_public);
                    let (restored_parent_rom_id, c7) = pick_owned(
                        &before_rom.parent_rom_id,
                        &after_rom.parent_rom_id,
                        &curr.parent_rom_id,
                    );
                    let (restored_set_name, c8) = pick_owned(
                        &before_rom.set_name_normalized,
                        &after_rom.set_name_normalized,
                        &curr.set_name_normalized,
                    );
                    let (restored_variant_kind, c9) = pick_owned(
                        &before_rom.variant_kind,
                        &after_rom.variant_kind,
                        &curr.variant_kind,
                    );
                    let (restored_dat_parent, c10) = pick_owned(
                        &before_rom.dat_parent_set_name,
                        &after_rom.dat_parent_set_name,
                        &curr.dat_parent_set_name,
                    );
                    let (restored_family_root, c11) = pick_owned(
                        &before_rom.family_root_set_name,
                        &after_rom.family_root_set_name,
                        &curr.family_root_set_name,
                    );
                    let (restored_version_label, c12) = pick_owned(
                        &before_rom.version_label,
                        &after_rom.version_label,
                        &curr.version_label,
                    );
                    let (mut restored_active_build, c13) = pick_owned(
                        &before_rom.active_build_id,
                        &after_rom.active_build_id,
                        &curr.active_build_id,
                    );
                    if c13 && let Some(bid) = restored_active_build {
                        let build_exists: bool = sqlx::query_scalar(
                            "SELECT EXISTS(SELECT 1 FROM rom_builds WHERE id = $1 AND rom_id = $2)",
                        )
                        .bind(bid)
                        .bind(before_rom.id)
                        .fetch_one(&mut **tx)
                        .await?;
                        if !build_exists {
                            restored_active_build = None;
                        }
                    }
                    let (mut restored_active_thumb, c14) = pick_owned(
                        &before_rom.active_thumbnail_ref_id,
                        &after_rom.active_thumbnail_ref_id,
                        &curr.active_thumbnail_ref_id,
                    );
                    if c14 && let Some(rid) = restored_active_thumb {
                        let ref_exists: bool = sqlx::query_scalar(
                            "SELECT EXISTS(SELECT 1 FROM rom_asset_refs WHERE id = $1 AND rom_id = $2)",
                        )
                        .bind(rid)
                        .bind(before_rom.id)
                        .fetch_one(&mut **tx)
                        .await?;
                        if !ref_exists {
                            restored_active_thumb = None;
                        }
                    }
                    let (restored_status, c15) =
                        pick_owned(&before_rom.status, &after_rom.status, &curr.status);

                    let any_changed = c1
                        || c2
                        || c3
                        || c4
                        || c5
                        || c6
                        || c7
                        || c8
                        || c9
                        || c10
                        || c11
                        || c12
                        || c13
                        || c14
                        || c15;

                    if any_changed {
                        let restored_core_name: Option<String> = match restored_active_build {
                            Some(bid) => {
                                sqlx::query_scalar(
                                    "SELECT ca.core_name
                                     FROM rom_builds rb
                                     INNER JOIN core_artifacts ca ON ca.id = rb.core_artifact_id
                                     WHERE rb.id = $1
                                     LIMIT 1",
                                )
                                .bind(bid)
                                .fetch_optional(&mut **tx)
                                .await?
                            }
                            None => None,
                        };
                        let restored_corpus = build_search_corpus(
                            &restored_title,
                            &restored_set_name,
                            restored_core_name.as_deref(),
                        );
                        sqlx::query(
                            "UPDATE roms
                             SET title = $1,
                                 platform = $2,
                                 file_name = $3,
                                 file_path = $4,
                                 file_size = $5,
                                 is_public = $6,
                                 parent_rom_id = $7,
                                 set_name_normalized = $8,
                                 variant_kind = $9,
                                 dat_parent_set_name = $10,
                                 family_root_set_name = $11,
                                 version_label = $12,
                                 active_build_id = $13,
                                 active_thumbnail_ref_id = $14,
                                 status = $15,
                                 search_text = $16,
                                 search_base_text = $17,
                                 search_initials = $18,
                                 search_text_version = $19,
                                 updated_at = NOW()
                             WHERE id = $20",
                        )
                        .bind(&restored_title)
                        .bind(&restored_platform)
                        .bind(&restored_file_name)
                        .bind(&restored_file_path)
                        .bind(restored_file_size)
                        .bind(restored_is_public)
                        .bind(restored_parent_rom_id)
                        .bind(&restored_set_name)
                        .bind(&restored_variant_kind)
                        .bind(&restored_dat_parent)
                        .bind(&restored_family_root)
                        .bind(&restored_version_label)
                        .bind(restored_active_build)
                        .bind(restored_active_thumb)
                        .bind(restored_status)
                        .bind(&restored_corpus.search_text)
                        .bind(&restored_corpus.base_text)
                        .bind(&restored_corpus.initials)
                        .bind(SEARCH_TEXT_VERSION)
                        .bind(before_rom.id)
                        .execute(&mut **tx)
                        .await?;
                    }
                }
                return Ok(());
            }
            other => bail!("unsupported rollback update entity_type: {other}"),
        }
    }

    if op.operation_kind != "create" {
        bail!(
            "unsupported rollback operation_kind {:?} on op {}",
            op.operation_kind,
            op.id
        );
    }

    let after_val = op
        .after_json
        .as_ref()
        .map(|j| j.0.clone())
        .ok_or_else(|| anyhow!("create operation {} lacks after_json", op.id))?;

    match op.entity_type.as_str() {
        "build_source_member" => {
            let member: BuildSourceMemberDbRow = serde_json::from_value(after_val)?;
            sqlx::query(
                "DELETE FROM build_source_members
                 WHERE import_batch_id = $1 AND rom_build_id = $2
                   AND source_archive_path = $3 AND member_name = $4",
            )
            .bind(&member.import_batch_id)
            .bind(member.rom_build_id)
            .bind(&member.source_archive_path)
            .bind(&member.member_name)
            .execute(&mut **tx)
            .await?;
        }
        "batch_build_ref" => {
            let bref: BatchBuildRefDbRow = serde_json::from_value(after_val)?;
            sqlx::query(
                "DELETE FROM batch_build_refs
                 WHERE import_batch_id = $1 AND rom_build_id = $2",
            )
            .bind(&bref.import_batch_id)
            .bind(bref.rom_build_id)
            .execute(&mut **tx)
            .await?;
        }
        "build_validation_run" => {
            let run_id: i64 = op.entity_key.parse().or_else(|_| {
                after_val
                    .get("id")
                    .and_then(Value::as_i64)
                    .ok_or_else(|| anyhow!("invalid build_validation_run id"))
            })?;
            sqlx::query("DELETE FROM build_validation_runs WHERE id = $1")
                .bind(run_id)
                .execute(&mut **tx)
                .await?;
        }
        "rom_asset_ref" => {
            let ref_id: i64 = op.entity_key.parse().or_else(|_| {
                after_val
                    .get("id")
                    .and_then(Value::as_i64)
                    .ok_or_else(|| anyhow!("invalid rom_asset_ref id"))
            })?;
            let in_use: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM roms WHERE active_thumbnail_ref_id = $1)",
            )
            .bind(ref_id)
            .fetch_one(&mut **tx)
            .await?;
            if in_use {
                preserved.push(PreservedEntity {
                    entity_type: "rom_asset_ref".to_string(),
                    entity_key: ref_id.to_string(),
                    reason: "referenced".to_string(),
                });
            } else {
                sqlx::query("DELETE FROM rom_asset_refs WHERE id = $1")
                    .bind(ref_id)
                    .execute(&mut **tx)
                    .await?;
            }
        }
        "rom_build" => {
            let build_id: i64 = op.entity_key.parse().or_else(|_| {
                after_val
                    .get("id")
                    .and_then(Value::as_i64)
                    .ok_or_else(|| anyhow!("invalid rom_build id"))
            })?;
            if build_is_protected(tx, build_id).await? {
                preserved.push(PreservedEntity {
                    entity_type: "rom_build".to_string(),
                    entity_key: build_id.to_string(),
                    reason: "referenced".to_string(),
                });
            } else {
                sqlx::query("DELETE FROM rom_builds WHERE id = $1")
                    .bind(build_id)
                    .execute(&mut **tx)
                    .await?;
            }
        }
        "core_artifact" => {
            let fp = op.entity_key.trim();
            let core_id_opt: Option<i64> =
                sqlx::query_scalar("SELECT id FROM core_artifacts WHERE artifact_fingerprint = $1")
                    .bind(fp)
                    .fetch_optional(&mut **tx)
                    .await?;
            if let Some(core_id) = core_id_opt {
                if core_is_protected(tx, core_id).await? {
                    preserved.push(PreservedEntity {
                        entity_type: "core_artifact".to_string(),
                        entity_key: fp.to_string(),
                        reason: "referenced".to_string(),
                    });
                } else {
                    sqlx::query("DELETE FROM core_artifacts WHERE id = $1")
                        .bind(core_id)
                        .execute(&mut **tx)
                        .await?;
                }
            }
        }
        "rom" => {
            let rom_id: i64 = op.entity_key.parse().or_else(|_| {
                after_val
                    .get("id")
                    .and_then(Value::as_i64)
                    .ok_or_else(|| anyhow!("invalid rom id"))
            })?;
            if rom_is_protected(tx, rom_id).await? {
                preserved.push(PreservedEntity {
                    entity_type: "rom".to_string(),
                    entity_key: rom_id.to_string(),
                    reason: "referenced".to_string(),
                });
            } else {
                sqlx::query("DELETE FROM roms WHERE id = $1")
                    .bind(rom_id)
                    .execute(&mut **tx)
                    .await?;
            }
        }
        "asset" => {
            let sha = op.entity_key.trim();
            let asset_opt: Option<AssetRow> = sqlx::query_as(
                "SELECT id, kind, storage_backend, file_path, mime_type, file_size, sha256, created_at
                 FROM assets WHERE sha256 = $1",
            )
            .bind(sha)
            .fetch_optional(&mut **tx)
            .await?;
            if let Some(asset) = asset_opt {
                let refs = count_asset_references(&mut **tx, asset.id).await?;
                if refs > 0 {
                    preserved.push(PreservedEntity {
                        entity_type: "asset".to_string(),
                        entity_key: sha.to_string(),
                        reason: "referenced".to_string(),
                    });
                } else {
                    sqlx::query("DELETE FROM assets WHERE id = $1")
                        .bind(asset.id)
                        .execute(&mut **tx)
                        .await?;
                    *unreferenced_blobs += 1;
                }
            }
        }
        "import_batch" => {}
        other => bail!("unsupported rollback create entity_type: {other}"),
    }

    Ok(())
}

/// 回滚导入批次（仅允许 `committed_private` / `rollback_failed` / `rolling_back`）。
/// 按统一约定：回滚仅解除数据库引用，**不直接删除 CAS 文件**（未引用文件留给 `pa_storage::gc` 回收）。
pub async fn rollback_batch(
    pool: &PgPool,
    blob_store: &dyn BlobStore,
    options: &RollbackBatchOptions,
) -> anyhow::Result<RollbackBatchReport> {
    rollback_batch_with_optional_store(pool, Some(blob_store), options).await
}

/// 支持 `--dry-run` 时不初始化/不访问对象存储的批次回滚入口。
pub async fn rollback_batch_with_optional_store(
    pool: &PgPool,
    blob_store: Option<&dyn BlobStore>,
    options: &RollbackBatchOptions,
) -> anyhow::Result<RollbackBatchReport> {
    let batch_id = options.batch_id.trim();
    if batch_id.is_empty() {
        bail!("batch_id 不能为空");
    }
    if !options.dry_run && blob_store.is_none() {
        bail!("非 dry-run 回滚必须提供目标 BlobStore 以校验存储后端与目录");
    }

    run_migrations(pool)
        .await
        .context("应用 PostgreSQL 17 数据库迁移失败")?;

    let mut tx = pool.begin().await?;

    let batch_opt: Option<ImportBatchDbRow> = sqlx::query_as(
        "SELECT id, owner_user_id, cold_source_sha256, manifest_sha256,
                planned_count, actual_count, total_bytes, status,
                created_at, updated_at, published_at, rolled_back_at
         FROM import_batches WHERE id = $1 FOR UPDATE",
    )
    .bind(batch_id)
    .fetch_optional(&mut *tx)
    .await?
    .map(ImportBatchDbRow::normalized);

    let Some(batch) = batch_opt else {
        bail!("导入批次不存在：{batch_id}");
    };

    if batch.status == "rolled_back" {
        tx.rollback().await?;
        return Ok(RollbackBatchReport {
            kind: "w165-import-rollback-evidence-v1".to_string(),
            batch_id: batch.id,
            manifest_sha256: batch.manifest_sha256,
            status: "rolled_back".to_string(),
            noop: true,
            dry_run: None,
            writes: 0,
            planned_operations: None,
            deleted_blobs: 0,
            unreferenced_blobs: 0,
            preserved: Vec::new(),
        });
    }

    if batch.status == "published" {
        bail!("拒绝回滚已发布（published）批次 '{batch_id}'，请先取消发布");
    }

    if !matches!(
        batch.status.as_str(),
        "committed_private" | "rollback_failed" | "rolling_back"
    ) {
        bail!(
            "批次 '{batch_id}' 当前状态为 '{}'，无法执行回滚",
            batch.status
        );
    }

    let operations: Vec<ImportOperationDbRow> = sqlx::query_as(
        "SELECT id, import_batch_id, sequence, operation_kind, entity_type,
                entity_key, before_json, after_json, reverted_at
         FROM import_operations
         WHERE import_batch_id = $1
           AND operation_kind IN ('create', 'update', 'record')
         ORDER BY sequence DESC",
    )
    .bind(batch_id)
    .fetch_all(&mut *tx)
    .await?;

    if options.dry_run {
        let mut dry_preserved = Vec::new();
        let mut dry_unreferenced = 0usize;
        let mut planned_ops = 0usize;
        for op in &operations {
            if op.reverted_at.is_some() {
                continue;
            }
            reverse_single_operation(&mut tx, op, &mut dry_preserved, &mut dry_unreferenced)
                .await?;
            planned_ops += 1;
        }
        tx.rollback().await?;
        return Ok(RollbackBatchReport {
            kind: "w165-import-rollback-evidence-v1".to_string(),
            batch_id: batch.id,
            manifest_sha256: batch.manifest_sha256,
            status: "rolled_back".to_string(),
            noop: false,
            dry_run: Some(true),
            writes: 0,
            planned_operations: Some(planned_ops),
            deleted_blobs: 0,
            unreferenced_blobs: dry_unreferenced,
            preserved: dry_preserved,
        });
    }

    // 校验当前 STORAGE_BACKEND 与实际存储目录是否与该批次资产一致，避免在错误环境误标记 rolled_back
    let store = blob_store.expect("checked non-None above");
    let current_backend = store.backend_name();
    for op in &operations {
        if op.reverted_at.is_some() || op.operation_kind != "create" || op.entity_type != "asset" {
            continue;
        }
        let sha = op.entity_key.trim();
        let recorded_backend = op
            .after_json
            .as_ref()
            .and_then(|j| j.0.get("storage_backend"))
            .and_then(Value::as_str);
        if let Some(backend) = recorded_backend
            && backend != current_backend
        {
            bail!(
                "存储后端不匹配：批次资产 {sha} 记录在后端 {backend:?}，但当前环境为 {current_backend:?}；请修正 STORAGE_BACKEND 后重试"
            );
        }
        let db_asset: Option<(String, String)> =
            sqlx::query_as("SELECT storage_backend, file_path FROM assets WHERE sha256 = $1")
                .bind(sha)
                .fetch_optional(&mut *tx)
                .await?;
        let blob_key = if let Some((db_backend, db_path)) = db_asset {
            if db_backend != current_backend {
                bail!(
                    "存储后端不匹配：数据库资产 {sha} 位于后端 {db_backend:?}，但当前环境为 {current_backend:?}；请修正 STORAGE_BACKEND 后重试"
                );
            }
            db_path
        } else {
            op.after_json
                .as_ref()
                .and_then(|j| j.0.get("file_path"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| {
                    cas_key_for_sha256(sha)
                        .unwrap_or_else(|_| format!("sha256/{}/{}", &sha[..2], sha))
                })
        };
        if !store.key_exists(&blob_key).await? {
            bail!(
                "在当前存储（后端 {current_backend}）中找不到批次资产 {blob_key}；请检查 STORAGE_BACKEND 与 LIBRARY_ASSET_ROOT 是否指向正确目录"
            );
        }
    }

    // 校验本批次复用到的现有资产也匹配当前存储后端
    let referenced_backends: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT DISTINCT a.id, a.storage_backend, a.file_path
         FROM assets a
         WHERE a.id IN (
             SELECT rb.archive_asset_id FROM rom_builds rb
             JOIN batch_build_refs bbr ON bbr.rom_build_id = rb.id
             WHERE bbr.import_batch_id = $1 AND rb.archive_asset_id IS NOT NULL
             UNION
             SELECT rar.asset_id FROM rom_asset_refs rar
             WHERE rar.import_batch_id = $1
         )",
    )
    .bind(batch_id)
    .fetch_all(&mut *tx)
    .await?;
    for (aid, db_backend, db_path) in referenced_backends {
        if db_backend != current_backend {
            bail!(
                "存储后端不匹配：批次引用的资产 id={aid} 位于 {db_backend:?}，但当前环境为 {current_backend:?}；请修正 STORAGE_BACKEND 后重试"
            );
        }
        if !store.key_exists(&db_path).await? {
            bail!(
                "在当前存储（后端 {current_backend}）中找不到批次引用的资产 {db_path}；请检查 STORAGE_BACKEND 与 LIBRARY_ASSET_ROOT 是否指向正确目录"
            );
        }
    }

    let mut preserved = Vec::new();
    let mut unreferenced_blobs = 0usize;
    let mut writes = 0usize;
    for op in &operations {
        if op.reverted_at.is_some() {
            continue;
        }
        reverse_single_operation(&mut tx, op, &mut preserved, &mut unreferenced_blobs).await?;
        sqlx::query("UPDATE import_operations SET reverted_at = NOW() WHERE id = $1")
            .bind(op.id)
            .execute(&mut *tx)
            .await?;
        writes += 1;
    }

    recompute_user_used_bytes_pg(&mut tx, batch.owner_user_id).await?;

    let after_finish = sqlx::query_as::<_, ImportBatchDbRow>(
        "UPDATE import_batches
         SET status = 'rolled_back', rolled_back_at = NOW(), updated_at = NOW()
         WHERE id = $1 AND manifest_sha256 = $2
         RETURNING id, owner_user_id, cold_source_sha256, manifest_sha256,
                   planned_count, actual_count, total_bytes, status,
                   created_at, updated_at, published_at, rolled_back_at",
    )
    .bind(&batch.id)
    .bind(&batch.manifest_sha256)
    .fetch_one(&mut *tx)
    .await
    .context("更新批次状态为 rolled_back 失败")?
    .normalized();

    write_status_operation(&mut tx, &batch.id, &batch, &after_finish).await?;
    tx.commit().await?;
    writes += 1;

    tracing::info!(
        batch_id = %batch.id,
        writes,
        unreferenced_blobs,
        preserved = preserved.len(),
        "rolled back arcade import batch (DB unreferenced only; CAS blobs retained for gc)"
    );

    Ok(RollbackBatchReport {
        kind: "w165-import-rollback-evidence-v1".to_string(),
        batch_id: batch.id,
        manifest_sha256: batch.manifest_sha256,
        status: "rolled_back".to_string(),
        noop: false,
        dry_run: Some(false),
        writes,
        planned_operations: None,
        deleted_blobs: 0,
        unreferenced_blobs,
        preserved,
    })
}
