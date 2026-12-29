use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow, bail};
use bytes::Bytes;
use futures_util::stream::{self, StreamExt, TryStreamExt};
use pa_core::canonical::sha256_hex;
use pa_core::normalize_sha256;
use pa_storage::{BlobStore, cas_key_for_sha256, run_migrations};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use sqlx::types::Json;

use crate::legacy_sqlite::{
    LegacyAsset, ResolvedLegacySaveState, load_legacy_snapshot, resolve_legacy_asset_path,
};
use crate::zip_det::normalize_crc32_hex;

pub const BIGSERIAL_TABLES: [&str; 11] = [
    "users",
    "sessions",
    "assets",
    "core_artifacts",
    "roms",
    "rom_builds",
    "rom_asset_refs",
    "rooms",
    "save_states",
    "build_validation_runs",
    "import_operations",
];

const BLOB_UPLOAD_CONCURRENCY: usize = 8;

#[derive(Debug, Clone)]
pub struct MigrateLegacyOptions {
    pub sqlite_path: PathBuf,
    pub assets_root: PathBuf,
    pub saves_root: PathBuf,
    pub dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MigratedTableCounts {
    pub settings: usize,
    pub users: usize,
    pub sessions: usize,
    pub assets: usize,
    pub core_artifacts: usize,
    pub import_batches: usize,
    pub roms: usize,
    pub rom_builds: usize,
    pub rom_asset_refs: usize,
    pub favorites: usize,
    pub rooms: usize,
    pub save_states: usize,
    pub deduplicated_save_states_dropped: usize,
    pub build_validation_runs: usize,
    pub batch_build_refs: usize,
    pub build_source_members: usize,
    pub import_operations: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrateLegacyReport {
    pub ok: bool,
    pub kind: String,
    pub dry_run: bool,
    pub storage_backend: String,
    pub tables: MigratedTableCounts,
    pub asset_blobs_transferred: usize,
    pub asset_bytes_transferred: u64,
    pub save_blobs_transferred: usize,
    pub save_companion_pngs_transferred: usize,
    pub save_bytes_transferred: u64,
    pub total_blob_bytes_transferred: u64,
    pub sequences_reset: Vec<String>,
}

struct VerifiedLegacyAsset {
    row: LegacyAsset,
    normalized_sha256: String,
    cas_key: String,
    bytes: Bytes,
}

struct VerifiedSaveUpload {
    resolved: ResolvedLegacySaveState,
    save_bytes: Option<Bytes>,
    companion_png_bytes: Option<Bytes>,
}

fn ensure_regular_dir(path: &Path, label: &str) -> anyhow::Result<()> {
    let meta = fs::symlink_metadata(path)
        .with_context(|| format!("{label} directory is missing: {}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        bail!(
            "{label} must be a regular non-symlink directory: {}",
            path.display()
        );
    }
    Ok(())
}

fn parse_optional_json(
    raw: &Option<String>,
    label: &str,
) -> anyhow::Result<Option<Json<Value>>> {
    match raw {
        None => Ok(None),
        Some(text) if text.trim().is_empty() => Ok(None),
        Some(text) => {
            let parsed: Value = serde_json::from_str(text)
                .with_context(|| format!("failed to parse JSONB column for {label}"))?;
            Ok(Some(Json(parsed)))
        }
    }
}

fn norm_sha_field(value: &str, label: &str) -> anyhow::Result<String> {
    normalize_sha256(value, label).map_err(|e| anyhow!("{label}: {e}"))
}

fn norm_opt_sha_field(value: &Option<String>, label: &str) -> anyhow::Result<Option<String>> {
    match value {
        None => Ok(None),
        Some(s) if s.trim().is_empty() => Ok(None),
        Some(s) => Ok(Some(norm_sha_field(s, label)?)),
    }
}

/// Deduplicates legacy `save_states` rows by `(user_id, rom_build_id, slot)` to satisfy
/// PostgreSQL's `save_states_user_build_slot_unique` constraint, preferring live (`status == 1`)
/// rows over soft-deleted (`status == 0`) rows, then latest `updated_at`, then highest `id`.
pub fn deduplicate_resolved_save_states(
    resolved_rows: Vec<ResolvedLegacySaveState>,
) -> (Vec<ResolvedLegacySaveState>, usize) {
    let total = resolved_rows.len();
    let mut winners: BTreeMap<(i64, i64, i32), ResolvedLegacySaveState> = BTreeMap::new();

    for candidate in resolved_rows {
        let key = (
            candidate.row.user_id,
            candidate.row.rom_build_id,
            candidate.row.slot,
        );
        match winners.get(&key) {
            None => {
                winners.insert(key, candidate);
            }
            Some(incumbent) => {
                let cand_rank = (
                    candidate.is_active,
                    candidate.row.updated_at,
                    candidate.row.id,
                );
                let inc_rank = (
                    incumbent.is_active,
                    incumbent.row.updated_at,
                    incumbent.row.id,
                );
                if cand_rank > inc_rank {
                    winners.insert(key, candidate);
                }
            }
        }
    }

    let mut deduped: Vec<ResolvedLegacySaveState> = winners.into_values().collect();
    deduped.sort_by_key(|s| s.row.id);
    let dropped = total.saturating_sub(deduped.len());
    (deduped, dropped)
}

async fn verify_legacy_assets_on_disk(
    assets_root: &Path,
    assets: &[LegacyAsset],
) -> anyhow::Result<Vec<VerifiedLegacyAsset>> {
    ensure_regular_dir(assets_root, "legacy assets_root")?;

    let mut out = Vec::with_capacity(assets.len());
    let mut seen_sha: HashMap<String, i64> = HashMap::with_capacity(assets.len());

    for asset in assets {
        if asset.file_size < 0 {
            bail!(
                "legacy asset {} has negative file_size {}",
                asset.id,
                asset.file_size
            );
        }
        let normalized_sha256 =
            norm_sha_field(&asset.sha256, &format!("assets[id={}].sha256", asset.id))?;
        if let Some(prev_id) = seen_sha.insert(normalized_sha256.clone(), asset.id) {
            bail!(
                "legacy assets table contains duplicate sha256 {} on ids {} and {}",
                normalized_sha256,
                prev_id,
                asset.id
            );
        }

        let disk_path = resolve_legacy_asset_path(assets_root, asset)?;
        let meta = fs::symlink_metadata(&disk_path).with_context(|| {
            format!(
                "legacy asset {} file is missing on disk: {}",
                asset.id,
                disk_path.display()
            )
        })?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            bail!(
                "legacy asset {} must be a regular non-symlink file: {}",
                asset.id,
                disk_path.display()
            );
        }
        if meta.len() != asset.file_size as u64 {
            bail!(
                "legacy asset {} size mismatch on disk ({}): DB says {}, disk has {}",
                asset.id,
                disk_path.display(),
                asset.file_size,
                meta.len()
            );
        }

        let raw = tokio::fs::read(&disk_path).await.with_context(|| {
            format!(
                "failed to read legacy asset {} from {}",
                asset.id,
                disk_path.display()
            )
        })?;
        if raw.len() as i64 != asset.file_size {
            bail!(
                "legacy asset {} changed size while reading {}",
                asset.id,
                disk_path.display()
            );
        }
        let actual_sha = sha256_hex(&raw);
        if actual_sha != normalized_sha256 {
            bail!(
                "legacy asset {} SHA-256 mismatch ({}): expected {}, got {}",
                asset.id,
                disk_path.display(),
                normalized_sha256,
                actual_sha
            );
        }

        let cas_key = cas_key_for_sha256(&normalized_sha256)
            .map_err(|e| anyhow!("invalid CAS key for asset {}: {e}", asset.id))?;

        out.push(VerifiedLegacyAsset {
            row: asset.clone(),
            normalized_sha256,
            cas_key,
            bytes: Bytes::from(raw),
        });
    }

    Ok(out)
}

async fn verify_deduped_saves_on_disk(
    saves_root: &Path,
    deduped_saves: Vec<ResolvedLegacySaveState>,
) -> anyhow::Result<Vec<VerifiedSaveUpload>> {
    ensure_regular_dir(saves_root, "legacy saves_root")?;

    let mut out = Vec::with_capacity(deduped_saves.len());
    for resolved in deduped_saves {
        if !(resolved.row.slot >= -1 && resolved.row.slot <= 5) {
            bail!(
                "save_states {} slot {} is outside PostgreSQL range [-1, 5]",
                resolved.row.id,
                resolved.row.slot
            );
        }

        if resolved.is_active {
            let expected_size = resolved.source_file_size.ok_or_else(|| {
                anyhow!(
                    "live save_states {} is missing resolved source_file_size",
                    resolved.row.id
                )
            })?;
            let expected_sha = resolved.source_sha256.as_ref().ok_or_else(|| {
                anyhow!(
                    "live save_states {} is missing resolved source_sha256",
                    resolved.row.id
                )
            })?;

            let raw = tokio::fs::read(&resolved.source_path)
                .await
                .with_context(|| {
                    format!(
                        "failed to read live save_states {} file {}",
                        resolved.row.id,
                        resolved.source_path.display()
                    )
                })?;
            if raw.len() as u64 != expected_size || &sha256_hex(&raw) != expected_sha {
                bail!(
                    "live save_states {} modified concurrently during migration: {}",
                    resolved.row.id,
                    resolved.source_path.display()
                );
            }

            let companion_png_bytes = if let Some(png) = &resolved.companion_png {
                let png_raw = tokio::fs::read(&png.source_path).await.with_context(|| {
                    format!(
                        "failed to read companion PNG for save_states {}: {}",
                        resolved.row.id,
                        png.source_path.display()
                    )
                })?;
                if png_raw.len() as u64 != png.file_size || sha256_hex(&png_raw) != png.sha256 {
                    bail!(
                        "companion PNG for save_states {} modified concurrently: {}",
                        resolved.row.id,
                        png.source_path.display()
                    );
                }
                Some(Bytes::from(png_raw))
            } else {
                None
            };

            out.push(VerifiedSaveUpload {
                resolved,
                save_bytes: Some(Bytes::from(raw)),
                companion_png_bytes,
            });
        } else {
            out.push(VerifiedSaveUpload {
                resolved,
                save_bytes: None,
                companion_png_bytes: None,
            });
        }
    }

    Ok(out)
}

/// Migrates a contracted legacy `childhood-arcade` SQLite database (`app.db`), CAS `library-assets`
/// directory, and `saves` directory into PostgreSQL 17 and `BlobStore`.
pub async fn migrate_legacy(
    pool: &PgPool,
    blob_store: &dyn BlobStore,
    options: &MigrateLegacyOptions,
) -> anyhow::Result<MigrateLegacyReport> {
    run_migrations(pool)
        .await
        .context("failed to apply PostgreSQL 17 schema migrations")?;

    // Fail closed before transferring any blobs if target PostgreSQL already contains application data
    // (while permitting a freshly booted DB that only holds first-boot `ensure_initial_admin` / `seed_builtin_cores` rows).
    let has_live_app_data: bool = sqlx::query_scalar(
        "SELECT (
            EXISTS(SELECT 1 FROM roms) OR
            EXISTS(SELECT 1 FROM rom_builds) OR
            EXISTS(SELECT 1 FROM rom_asset_refs) OR
            EXISTS(SELECT 1 FROM import_batches) OR
            EXISTS(SELECT 1 FROM import_operations) OR
            EXISTS(SELECT 1 FROM batch_build_refs) OR
            EXISTS(SELECT 1 FROM build_source_members) OR
            EXISTS(SELECT 1 FROM build_validation_runs) OR
            EXISTS(SELECT 1 FROM favorites) OR
            EXISTS(SELECT 1 FROM rooms) OR
            EXISTS(SELECT 1 FROM save_states) OR
            (SELECT COUNT(*) FROM users) > 1 OR
            EXISTS(SELECT 1 FROM users WHERE role <> 'admin')
        )",
    )
    .fetch_one(pool)
    .await
    .context("failed to inspect target PostgreSQL database state before legacy migration")?;

    if has_live_app_data {
        bail!(
            "target PostgreSQL database already contains application data (roms, builds, batches, saves, rooms, or non-bootstrap users); migrate-legacy requires a fresh database"
        );
    }

    let snapshot = load_legacy_snapshot(&options.sqlite_path, &options.saves_root)
        .context("failed to load legacy SQLite snapshot")?;

    let verified_assets = verify_legacy_assets_on_disk(&options.assets_root, &snapshot.assets)
        .await
        .context("legacy asset verification failed")?;

    let (deduped_saves, deduplicated_save_states_dropped) =
        deduplicate_resolved_save_states(snapshot.resolved_save_states);
    let verified_saves = verify_deduped_saves_on_disk(&options.saves_root, deduped_saves)
        .await
        .context("legacy save_states verification failed")?;

    let storage_backend = blob_store.backend_name().to_string();

    let asset_blobs_transferred = verified_assets.len();
    let asset_bytes_transferred: u64 = verified_assets
        .iter()
        .map(|a| a.bytes.len() as u64)
        .sum();

    let mut save_blobs_transferred = 0usize;
    let mut save_companion_pngs_transferred = 0usize;
    let mut save_bytes_transferred = 0u64;
    for item in &verified_saves {
        if let Some(sb) = &item.save_bytes {
            save_blobs_transferred += 1;
            save_bytes_transferred += sb.len() as u64;
        }
        if let Some(pb) = &item.companion_png_bytes {
            save_companion_pngs_transferred += 1;
            save_bytes_transferred += pb.len() as u64;
        }
    }

    if !options.dry_run {
        // Upload all verified CAS assets concurrently into BlobStore
        stream::iter(verified_assets.iter())
            .map(|asset| async move {
                let stored = blob_store
                    .put_cas_bytes(
                        asset.bytes.clone(),
                        Some(&asset.normalized_sha256),
                        asset.row.mime_type.as_deref(),
                    )
                    .await
                    .with_context(|| {
                        format!(
                            "failed to upload legacy asset {} ({}) to BlobStore",
                            asset.row.id, asset.normalized_sha256
                        )
                    })?;
                if stored.key != asset.cas_key || stored.size != asset.bytes.len() as u64 {
                    bail!(
                        "BlobStore CAS key/size mismatch for asset {}: got ({}, {})",
                        asset.row.id,
                        stored.key,
                        stored.size
                    );
                }
                Ok::<(), anyhow::Error>(())
            })
            .buffer_unordered(BLOB_UPLOAD_CONCURRENCY)
            .try_collect::<Vec<()>>()
            .await?;

        // Upload all live keyed save state & companion PNG blobs into BlobStore
        stream::iter(verified_saves.iter())
            .map(|item| async move {
                if let Some(save_bytes) = &item.save_bytes {
                    blob_store
                        .put_keyed_bytes(
                            &item.resolved.target_blob_key,
                            save_bytes.clone(),
                            Some("application/octet-stream"),
                        )
                        .await
                        .with_context(|| {
                            format!(
                                "failed to upload save_states {} blob {}",
                                item.resolved.row.id, item.resolved.target_blob_key
                            )
                        })?;
                }
                if let (Some(png_meta), Some(png_bytes)) =
                    (&item.resolved.companion_png, &item.companion_png_bytes)
                {
                    blob_store
                        .put_keyed_bytes(
                            &png_meta.target_blob_key,
                            png_bytes.clone(),
                            Some("image/png"),
                        )
                        .await
                        .with_context(|| {
                            format!(
                                "failed to upload companion PNG for save_states {} ({})",
                                item.resolved.row.id, png_meta.target_blob_key
                            )
                        })?;
                }
                Ok::<(), anyhow::Error>(())
            })
            .buffer_unordered(BLOB_UPLOAD_CONCURRENCY)
            .try_collect::<Vec<()>>()
            .await?;
    }

    // Map any legacy asset relative path to its canonical BlobStore CAS key so `roms.file_path`
    // stays consistent even if a legacy row had a non-standard relative path.
    let old_to_cas_path: HashMap<&str, &str> = verified_assets
        .iter()
        .map(|a| (a.row.file_path.as_str(), a.cas_key.as_str()))
        .collect();

    let mut tx = pool
        .begin()
        .await
        .context("failed to begin PostgreSQL migration transaction")?;

    sqlx::query("SET CONSTRAINTS ALL DEFERRED")
        .execute(&mut *tx)
        .await
        .context("failed to defer constraints in migration transaction")?;

    // Re-verify freshness inside the transaction and clear any first-boot bootstrap seed rows
    // (`ensure_initial_admin` / `seed_builtin_cores`) so legacy primary keys migrate without conflict
    // and roll back cleanly when `--dry-run` is active.
    let has_live_app_data_tx: bool = sqlx::query_scalar(
        "SELECT (
            EXISTS(SELECT 1 FROM roms) OR
            EXISTS(SELECT 1 FROM rom_builds) OR
            EXISTS(SELECT 1 FROM rom_asset_refs) OR
            EXISTS(SELECT 1 FROM import_batches) OR
            EXISTS(SELECT 1 FROM import_operations) OR
            EXISTS(SELECT 1 FROM batch_build_refs) OR
            EXISTS(SELECT 1 FROM build_source_members) OR
            EXISTS(SELECT 1 FROM build_validation_runs) OR
            EXISTS(SELECT 1 FROM favorites) OR
            EXISTS(SELECT 1 FROM rooms) OR
            EXISTS(SELECT 1 FROM save_states) OR
            (SELECT COUNT(*) FROM users) > 1 OR
            EXISTS(SELECT 1 FROM users WHERE role <> 'admin')
        )",
    )
    .fetch_one(&mut *tx)
    .await?;
    if has_live_app_data_tx {
        bail!(
            "target PostgreSQL database already contains application data; migrate-legacy requires a fresh database"
        );
    }

    sqlx::query("DELETE FROM core_artifacts")
        .execute(&mut *tx)
        .await
        .context("failed to clear bootstrap core_artifacts before legacy migration")?;
    sqlx::query("DELETE FROM assets")
        .execute(&mut *tx)
        .await
        .context("failed to clear bootstrap assets before legacy migration")?;
    sqlx::query("DELETE FROM sessions")
        .execute(&mut *tx)
        .await
        .context("failed to clear bootstrap sessions before legacy migration")?;
    sqlx::query("DELETE FROM users")
        .execute(&mut *tx)
        .await
        .context("failed to clear bootstrap users before legacy migration")?;

    // 1. settings (ON CONFLICT (key) DO UPDATE)
    for setting in &snapshot.settings {
        sqlx::query(
            "INSERT INTO settings (key, value, updated_at)
             VALUES ($1, $2, $3)
             ON CONFLICT (key) DO UPDATE
             SET value = EXCLUDED.value, updated_at = EXCLUDED.updated_at",
        )
        .bind(&setting.key)
        .bind(&setting.value)
        .bind(setting.updated_at)
        .execute(&mut *tx)
        .await
        .with_context(|| format!("failed to insert setting {:?}", setting.key))?;
    }

    // 2. users
    for user in &snapshot.users {
        let status_i16 = i16::try_from(user.status)
            .with_context(|| format!("user {} has out-of-range status {}", user.id, user.status))?;
        sqlx::query(
            "INSERT INTO users (id, username, password_hash, role, status, used_bytes, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(user.id)
        .bind(&user.username)
        .bind(&user.password_hash)
        .bind(&user.role)
        .bind(status_i16)
        .bind(user.used_bytes)
        .bind(user.created_at)
        .bind(user.updated_at)
        .execute(&mut *tx)
        .await
        .with_context(|| format!("failed to insert user {} ({})", user.id, user.username))?;
    }

    // 3. sessions
    for sess in &snapshot.sessions {
        sqlx::query(
            "INSERT INTO sessions (id, user_id, token, ip, user_agent, expires_at, last_activity_at, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(sess.id)
        .bind(sess.user_id)
        .bind(&sess.token)
        .bind(&sess.ip)
        .bind(&sess.user_agent)
        .bind(sess.expires_at)
        .bind(sess.last_activity_at)
        .bind(sess.created_at)
        .execute(&mut *tx)
        .await
        .with_context(|| format!("failed to insert session {}", sess.id))?;
    }

    // 4. assets
    for asset in &verified_assets {
        sqlx::query(
            "INSERT INTO assets (id, kind, storage_backend, file_path, mime_type, file_size, sha256, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(asset.row.id)
        .bind(&asset.row.kind)
        .bind(&storage_backend)
        .bind(&asset.cas_key)
        .bind(&asset.row.mime_type)
        .bind(asset.row.file_size)
        .bind(&asset.normalized_sha256)
        .bind(asset.row.created_at)
        .execute(&mut *tx)
        .await
        .with_context(|| format!("failed to insert asset {}", asset.row.id))?;
    }

    // 5. core_artifacts
    for core in &snapshot.core_artifacts {
        let js_sha = norm_sha_field(
            &core.js_sha256,
            &format!("core_artifacts[id={}].js_sha256", core.id),
        )?;
        let wasm_sha = norm_sha_field(
            &core.wasm_sha256,
            &format!("core_artifacts[id={}].wasm_sha256", core.id),
        )?;
        let dat_sha = norm_opt_sha_field(
            &core.dat_sha256,
            &format!("core_artifacts[id={}].dat_sha256", core.id),
        )?;
        let bios_sha = norm_opt_sha_field(
            &core.bios_manifest_sha256,
            &format!("core_artifacts[id={}].bios_manifest_sha256", core.id),
        )?;
        let fp = norm_sha_field(
            &core.artifact_fingerprint,
            &format!("core_artifacts[id={}].artifact_fingerprint", core.id),
        )?;
        let provenance = parse_optional_json(
            &core.provenance_json,
            &format!("core_artifacts[id={}].provenance_json", core.id),
        )?;

        sqlx::query(
            "INSERT INTO core_artifacts (
                id, core_name, display_version, source_commit,
                js_asset_id, js_sha256, wasm_asset_id, wasm_sha256,
                dat_asset_id, dat_sha256, bios_asset_id, bios_manifest_sha256,
                artifact_fingerprint, provenance_json, is_enabled, created_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)",
        )
        .bind(core.id)
        .bind(&core.core_name)
        .bind(&core.display_version)
        .bind(&core.source_commit)
        .bind(core.js_asset_id)
        .bind(&js_sha)
        .bind(core.wasm_asset_id)
        .bind(&wasm_sha)
        .bind(core.dat_asset_id)
        .bind(&dat_sha)
        .bind(core.bios_asset_id)
        .bind(&bios_sha)
        .bind(&fp)
        .bind(provenance)
        .bind(core.is_enabled)
        .bind(core.created_at)
        .execute(&mut *tx)
        .await
        .with_context(|| format!("failed to insert core_artifact {}", core.id))?;
    }

    // 6. import_batches
    for batch in &snapshot.import_batches {
        let cold_sha = norm_sha_field(
            &batch.cold_source_sha256,
            &format!("import_batches[id={}].cold_source_sha256", batch.id),
        )?;
        let manifest_sha = norm_sha_field(
            &batch.manifest_sha256,
            &format!("import_batches[id={}].manifest_sha256", batch.id),
        )?;
        let planned_i32 = i32::try_from(batch.planned_count).with_context(|| {
            format!(
                "import_batch {} planned_count overflows i32: {}",
                batch.id, batch.planned_count
            )
        })?;
        let actual_i32 = i32::try_from(batch.actual_count).with_context(|| {
            format!(
                "import_batch {} actual_count overflows i32: {}",
                batch.id, batch.actual_count
            )
        })?;

        sqlx::query(
            "INSERT INTO import_batches (
                id, owner_user_id, cold_source_sha256, manifest_sha256,
                planned_count, actual_count, total_bytes, status,
                created_at, updated_at, published_at, rolled_back_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
        )
        .bind(&batch.id)
        .bind(batch.owner_user_id)
        .bind(&cold_sha)
        .bind(&manifest_sha)
        .bind(planned_i32)
        .bind(actual_i32)
        .bind(batch.total_bytes)
        .bind(&batch.status)
        .bind(batch.created_at)
        .bind(batch.updated_at)
        .bind(batch.published_at)
        .bind(batch.rolled_back_at)
        .execute(&mut *tx)
        .await
        .with_context(|| format!("failed to insert import_batch {}", batch.id))?;
    }

    // 7. roms Pass 1 (topological order on parent_rom_id, active_build_id = NULL, active_thumbnail_ref_id = NULL)
    for rom in &snapshot.roms {
        let status_i16 = i16::try_from(rom.status)
            .with_context(|| format!("rom {} has out-of-range status {}", rom.id, rom.status))?;
        let set_name_norm = rom.set_name_normalized.trim().to_ascii_lowercase();
        let dat_parent_norm = rom
            .dat_parent_set_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let family_root_norm = rom
            .family_root_set_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let file_path = old_to_cas_path
            .get(rom.file_path.as_str())
            .copied()
            .unwrap_or(rom.file_path.as_str());

        sqlx::query(
            "INSERT INTO roms (
                id, user_id, title, platform, file_name, file_path, file_size,
                is_public, parent_rom_id, set_name_normalized, variant_kind,
                dat_parent_set_name, family_root_set_name, version_label,
                active_build_id, active_thumbnail_ref_id, status, created_at, updated_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, NULL, NULL, $15, $16, $17)",
        )
        .bind(rom.id)
        .bind(rom.user_id)
        .bind(&rom.title)
        .bind(&rom.platform)
        .bind(&rom.file_name)
        .bind(file_path)
        .bind(rom.file_size)
        .bind(rom.is_public)
        .bind(rom.parent_rom_id)
        .bind(&set_name_norm)
        .bind(&rom.variant_kind)
        .bind(&dat_parent_norm)
        .bind(&family_root_norm)
        .bind(&rom.version_label)
        .bind(status_i16)
        .bind(rom.created_at)
        .bind(rom.updated_at)
        .execute(&mut *tx)
        .await
        .with_context(|| format!("failed to insert rom {} (pass 1)", rom.id))?;
    }

    // 8. rom_builds (topological order on runtime_parent_build_id)
    for build in &snapshot.rom_builds {
        let archive_sha = norm_opt_sha_field(
            &build.archive_sha256,
            &format!("rom_builds[id={}].archive_sha256", build.id),
        )?;
        let content_sha = norm_sha_field(
            &build.content_manifest_sha256,
            &format!("rom_builds[id={}].content_manifest_sha256", build.id),
        )?;
        let build_fp = norm_sha_field(
            &build.build_fingerprint,
            &format!("rom_builds[id={}].build_fingerprint", build.id),
        )?;
        let details_json = parse_optional_json(
            &build.static_failure_details_json,
            &format!("rom_builds[id={}].static_failure_details_json", build.id),
        )?;

        sqlx::query(
            "INSERT INTO rom_builds (
                id, rom_id, core_artifact_id, archive_asset_id, archive_sha256,
                content_manifest_sha256, build_fingerprint, static_status,
                static_failure_code, static_failure_details_json,
                archive_layout, runtime_parent_build_id, created_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
        )
        .bind(build.id)
        .bind(build.rom_id)
        .bind(build.core_artifact_id)
        .bind(build.archive_asset_id)
        .bind(&archive_sha)
        .bind(&content_sha)
        .bind(&build_fp)
        .bind(&build.static_status)
        .bind(&build.static_failure_code)
        .bind(details_json)
        .bind(&build.archive_layout)
        .bind(build.runtime_parent_build_id)
        .bind(build.created_at)
        .execute(&mut *tx)
        .await
        .with_context(|| format!("failed to insert rom_build {}", build.id))?;
    }

    // 9. rom_asset_refs
    for rref in &snapshot.rom_asset_refs {
        let source_sha = norm_opt_sha_field(
            &rref.source_file_sha256,
            &format!("rom_asset_refs[id={}].source_file_sha256", rref.id),
        )?;

        sqlx::query(
            "INSERT INTO rom_asset_refs (
                id, rom_id, asset_id, match_kind, source_set_name,
                source_file_sha256, import_batch_id, created_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(rref.id)
        .bind(rref.rom_id)
        .bind(rref.asset_id)
        .bind(&rref.match_kind)
        .bind(&rref.source_set_name)
        .bind(&source_sha)
        .bind(&rref.import_batch_id)
        .bind(rref.created_at)
        .execute(&mut *tx)
        .await
        .with_context(|| format!("failed to insert rom_asset_ref {}", rref.id))?;
    }

    // 10. roms Pass 2 (restore circular active_build_id & active_thumbnail_ref_id)
    for rom in &snapshot.roms {
        if rom.active_build_id.is_some() || rom.active_thumbnail_ref_id.is_some() {
            sqlx::query(
                "UPDATE roms
                 SET active_build_id = $1, active_thumbnail_ref_id = $2
                 WHERE id = $3",
            )
            .bind(rom.active_build_id)
            .bind(rom.active_thumbnail_ref_id)
            .bind(rom.id)
            .execute(&mut *tx)
            .await
            .with_context(|| format!("failed to update rom {} active pointers (pass 2)", rom.id))?;
        }
    }

    // 11. favorites
    for fav in &snapshot.favorites {
        sqlx::query(
            "INSERT INTO favorites (user_id, rom_id, created_at)
             VALUES ($1, $2, $3)",
        )
        .bind(fav.user_id)
        .bind(fav.rom_id)
        .bind(fav.created_at)
        .execute(&mut *tx)
        .await
        .with_context(|| {
            format!(
                "failed to insert favorite (user_id={}, rom_id={})",
                fav.user_id, fav.rom_id
            )
        })?;
    }

    // 12. rooms
    for room in &snapshot.rooms {
        let status_i16 = i16::try_from(room.status).with_context(|| {
            format!("room {} has out-of-range status {}", room.id, room.status)
        })?;
        sqlx::query(
            "INSERT INTO rooms (
                id, code, host_user_id, rom_id, rom_build_id, name,
                is_public, allow_play, password_hash, status,
                created_at, updated_at, closed_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
        )
        .bind(room.id)
        .bind(&room.code)
        .bind(room.host_user_id)
        .bind(room.rom_id)
        .bind(room.rom_build_id)
        .bind(&room.name)
        .bind(room.is_public)
        .bind(room.allow_play)
        .bind(&room.password_hash)
        .bind(status_i16)
        .bind(room.created_at)
        .bind(room.updated_at)
        .bind(room.closed_at)
        .execute(&mut *tx)
        .await
        .with_context(|| format!("failed to insert room {}", room.id))?;
    }

    // 13. save_states (deduplicated on (user_id, rom_build_id, slot))
    let migrated_save_states_count = verified_saves.len();
    for item in &verified_saves {
        let row = &item.resolved.row;
        let build_fp = norm_sha_field(
            &row.build_fingerprint,
            &format!("save_states[id={}].build_fingerprint", row.id),
        )?;
        let core_fp = norm_sha_field(
            &row.core_artifact_fingerprint,
            &format!("save_states[id={}].core_artifact_fingerprint", row.id),
        )?;
        let content_sha = norm_sha_field(
            &row.content_manifest_sha256,
            &format!("save_states[id={}].content_manifest_sha256", row.id),
        )?;
        let slot_i16 = i16::try_from(row.slot)
            .with_context(|| format!("save_states {} slot overflows i16", row.id))?;
        let status_i16 = i16::try_from(row.status)
            .with_context(|| format!("save_states {} status overflows i16", row.id))?;
        let file_size = item
            .resolved
            .source_file_size
            .map(|s| s as i64)
            .unwrap_or_else(|| row.file_size.max(0));
        let thumbnail_path = if item.resolved.is_active {
            item.resolved
                .companion_png
                .as_ref()
                .map(|p| p.target_blob_key.as_str())
        } else {
            None
        };

        sqlx::query(
            "INSERT INTO save_states (
                id, user_id, rom_id, rom_build_id, build_fingerprint,
                core_artifact_fingerprint, content_manifest_sha256,
                slot, storage_backend, file_path, file_size, thumbnail_path,
                status, updated_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
        )
        .bind(row.id)
        .bind(row.user_id)
        .bind(row.rom_id)
        .bind(row.rom_build_id)
        .bind(&build_fp)
        .bind(&core_fp)
        .bind(&content_sha)
        .bind(slot_i16)
        .bind(&storage_backend)
        .bind(&item.resolved.target_blob_key)
        .bind(file_size)
        .bind(thumbnail_path)
        .bind(status_i16)
        .bind(row.updated_at)
        .execute(&mut *tx)
        .await
        .with_context(|| format!("failed to insert save_state {}", row.id))?;
    }

    // 14. build_validation_runs
    for run in &snapshot.build_validation_runs {
        let browser_sha = norm_sha_field(
            &run.browser_sha256,
            &format!("build_validation_runs[id={}].browser_sha256", run.id),
        )?;
        let core_fp = norm_sha_field(
            &run.core_artifact_fingerprint,
            &format!(
                "build_validation_runs[id={}].core_artifact_fingerprint",
                run.id
            ),
        )?;
        let bios_sha = norm_opt_sha_field(
            &run.bios_manifest_sha256,
            &format!("build_validation_runs[id={}].bios_manifest_sha256", run.id),
        )?;

        sqlx::query(
            "INSERT INTO build_validation_runs (
                id, rom_build_id, browser_sha256, harness_version,
                core_artifact_fingerprint, bios_manifest_sha256, result,
                failure_code, log_asset_id, frame_asset_id, acceptance,
                accepted_at, accepted_by, policy_version, created_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
        )
        .bind(run.id)
        .bind(run.rom_build_id)
        .bind(&browser_sha)
        .bind(&run.harness_version)
        .bind(&core_fp)
        .bind(&bios_sha)
        .bind(&run.result)
        .bind(&run.failure_code)
        .bind(run.log_asset_id)
        .bind(run.frame_asset_id)
        .bind(&run.acceptance)
        .bind(run.accepted_at)
        .bind(run.accepted_by)
        .bind(&run.policy_version)
        .bind(run.created_at)
        .execute(&mut *tx)
        .await
        .with_context(|| format!("failed to insert build_validation_run {}", run.id))?;
    }

    // 15. batch_build_refs
    for bref in &snapshot.batch_build_refs {
        sqlx::query(
            "INSERT INTO batch_build_refs (import_batch_id, rom_build_id, created_at)
             VALUES ($1, $2, $3)",
        )
        .bind(&bref.import_batch_id)
        .bind(bref.rom_build_id)
        .bind(bref.created_at)
        .execute(&mut *tx)
        .await
        .with_context(|| {
            format!(
                "failed to insert batch_build_ref ({}, {})",
                bref.import_batch_id, bref.rom_build_id
            )
        })?;
    }

    // 16. build_source_members
    for member in &snapshot.build_source_members {
        let order_i32 = i32::try_from(member.member_order).with_context(|| {
            format!(
                "build_source_member {}!{} order overflows i32",
                member.source_archive_path, member.member_name
            )
        })?;
        let crc_norm = normalize_crc32_hex(
            &member.crc32,
            &format!(
                "build_source_members[build={}].crc32",
                member.rom_build_id
            ),
        )?;
        let sha_norm = norm_sha_field(
            &member.sha256,
            &format!(
                "build_source_members[build={}].sha256",
                member.rom_build_id
            ),
        )?;

        sqlx::query(
            "INSERT INTO build_source_members (
                import_batch_id, rom_build_id, source_archive_path, member_name,
                member_role, member_order, member_size, crc32, sha256, created_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(&member.import_batch_id)
        .bind(member.rom_build_id)
        .bind(&member.source_archive_path)
        .bind(&member.member_name)
        .bind(&member.member_role)
        .bind(order_i32)
        .bind(member.member_size)
        .bind(&crc_norm)
        .bind(&sha_norm)
        .bind(member.created_at)
        .execute(&mut *tx)
        .await
        .with_context(|| {
            format!(
                "failed to insert build_source_member ({}, {}, {}, {})",
                member.import_batch_id,
                member.rom_build_id,
                member.source_archive_path,
                member.member_name
            )
        })?;
    }

    // 17. import_operations
    for op in &snapshot.import_operations {
        let seq_i32 = i32::try_from(op.sequence).with_context(|| {
            format!(
                "import_operation {} sequence overflows i32: {}",
                op.id, op.sequence
            )
        })?;
        let before_json = parse_optional_json(
            &op.before_json,
            &format!("import_operations[id={}].before_json", op.id),
        )?;
        let after_json = parse_optional_json(
            &op.after_json,
            &format!("import_operations[id={}].after_json", op.id),
        )?;

        sqlx::query(
            "INSERT INTO import_operations (
                id, import_batch_id, sequence, operation_kind, entity_type,
                entity_key, before_json, after_json, reverted_at, created_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(op.id)
        .bind(&op.import_batch_id)
        .bind(seq_i32)
        .bind(&op.operation_kind)
        .bind(&op.entity_type)
        .bind(&op.entity_key)
        .bind(before_json)
        .bind(after_json)
        .bind(op.reverted_at)
        .bind(op.created_at)
        .execute(&mut *tx)
        .await
        .with_context(|| format!("failed to insert import_operation {}", op.id))?;
    }

    // Validate all deferred constraints immediately before committing (or rolling back dry-run)
    sqlx::query("SET CONSTRAINTS ALL IMMEDIATE")
        .execute(&mut *tx)
        .await
        .context("deferred foreign-key constraint verification failed")?;

    let mut sequences_reset = Vec::new();
    if options.dry_run {
        tx.rollback()
            .await
            .context("failed to rollback dry-run migration transaction")?;
    } else {
        for table in BIGSERIAL_TABLES {
            let sql = format!(
                "SELECT setval(
                    pg_get_serial_sequence('{table}', 'id'),
                    GREATEST(COALESCE((SELECT MAX(id) FROM {table}), 1), 1),
                    COALESCE((SELECT MAX(id) FROM {table}) >= 1, FALSE)
                )"
            );
            sqlx::query(&sql)
                .execute(&mut *tx)
                .await
                .with_context(|| format!("failed to reset BIGSERIAL sequence on {table}"))?;
            sequences_reset.push(table.to_string());
        }

        tx.commit()
            .await
            .context("failed to commit PostgreSQL legacy migration transaction")?;
    }

    let total_blob_bytes_transferred = asset_bytes_transferred + save_bytes_transferred;
    tracing::info!(
        dry_run = options.dry_run,
        storage_backend = %storage_backend,
        users = snapshot.users.len(),
        roms = snapshot.roms.len(),
        rom_builds = snapshot.rom_builds.len(),
        assets = verified_assets.len(),
        save_states = migrated_save_states_count,
        total_blob_bytes_transferred,
        "completed legacy SQLite to PostgreSQL 17 migration"
    );

    Ok(MigrateLegacyReport {
        ok: true,
        kind: "pixel-arcade-legacy-migration-v1".to_string(),
        dry_run: options.dry_run,
        storage_backend,
        tables: MigratedTableCounts {
            settings: snapshot.settings.len(),
            users: snapshot.users.len(),
            sessions: snapshot.sessions.len(),
            assets: verified_assets.len(),
            core_artifacts: snapshot.core_artifacts.len(),
            import_batches: snapshot.import_batches.len(),
            roms: snapshot.roms.len(),
            rom_builds: snapshot.rom_builds.len(),
            rom_asset_refs: snapshot.rom_asset_refs.len(),
            favorites: snapshot.favorites.len(),
            rooms: snapshot.rooms.len(),
            save_states: migrated_save_states_count,
            deduplicated_save_states_dropped,
            build_validation_runs: snapshot.build_validation_runs.len(),
            batch_build_refs: snapshot.batch_build_refs.len(),
            build_source_members: snapshot.build_source_members.len(),
            import_operations: snapshot.import_operations.len(),
        },
        asset_blobs_transferred: if options.dry_run {
            0
        } else {
            asset_blobs_transferred
        },
        asset_bytes_transferred: if options.dry_run {
            0
        } else {
            asset_bytes_transferred
        },
        save_blobs_transferred: if options.dry_run {
            0
        } else {
            save_blobs_transferred
        },
        save_companion_pngs_transferred: if options.dry_run {
            0
        } else {
            save_companion_pngs_transferred
        },
        save_bytes_transferred: if options.dry_run {
            0
        } else {
            save_bytes_transferred
        },
        total_blob_bytes_transferred: if options.dry_run {
            0
        } else {
            total_blob_bytes_transferred
        },
        sequences_reset,
    })
}
