use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{PgExecutor, PgPool};

use crate::{
    blob::{BlobStore, cas_key_for_sha256},
    db::count_asset_references,
    error::StorageError,
};

/// Default grace period before unreferenced CAS objects or staging temp files are deleted.
pub const DEFAULT_GC_GRACE_PERIOD: Duration = Duration::from_secs(3600);

#[derive(Debug, Clone)]
pub struct GcOptions {
    pub grace_period: Duration,
    pub dry_run: bool,
}

impl Default for GcOptions {
    fn default() -> Self {
        Self {
            grace_period: DEFAULT_GC_GRACE_PERIOD,
            dry_run: false,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct GcReport {
    pub dry_run: bool,
    pub deleted_db_assets: u64,
    pub deleted_orphan_cas_files: u64,
    pub deleted_temp_files: u64,
    pub bytes_freed: u64,
    pub skipped_recent: u64,
    pub errors: Vec<String>,
}

/// Acquires the PostgreSQL transaction-scoped advisory lock guarding a CAS asset identified by
/// its SHA-256 hex digest. Both reference creators and GC deletion MUST hold this lock.
pub async fn lock_asset_xact<'e, E>(executor: E, sha256: &str) -> Result<(), StorageError>
where
    E: PgExecutor<'e>,
{
    let normalized = pa_core::normalize_sha256(sha256, "sha256")?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('asset:' || $1, 0))")
        .bind(&normalized)
        .execute(executor)
        .await?;
    Ok(())
}

/// Acquires advisory locks for multiple CAS SHA-256 digests in deterministic sorted order to
/// prevent deadlocks.
pub async fn lock_assets_xact(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    sha256s: &[String],
) -> Result<(), StorageError> {
    let mut normalized: Vec<String> = sha256s
        .iter()
        .map(|s| pa_core::normalize_sha256(s, "sha256"))
        .collect::<Result<_, _>>()?;
    normalized.sort_unstable();
    normalized.dedup();
    for sha in normalized {
        lock_asset_xact(&mut **tx, &sha).await?;
    }
    Ok(())
}

fn is_older_than_cutoff(mtime: SystemTime, cutoff: SystemTime) -> bool {
    mtime <= cutoff
}

/// Single authoritative exit point for deleting CAS asset files, unreferenced `assets` rows, and
/// stale `.tmp/` staging files.
pub async fn run_gc(
    pool: &PgPool,
    blob_store: &dyn BlobStore,
    options: &GcOptions,
) -> Result<GcReport, StorageError> {
    let now_sys = SystemTime::now();
    let cutoff_sys = now_sys
        .checked_sub(options.grace_period)
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let cutoff_utc: DateTime<Utc> = cutoff_sys.into();

    let mut report = GcReport {
        dry_run: options.dry_run,
        ..Default::default()
    };

    // Phase 1: Stale temp files in `.tmp/` / `S3_STAGING_DIR`
    match blob_store.list_temp_files().await {
        Ok(temp_files) => {
            for (path, mtime, size) in temp_files {
                if !is_older_than_cutoff(mtime, cutoff_sys) {
                    report.skipped_recent += 1;
                    continue;
                }
                if options.dry_run {
                    report.deleted_temp_files += 1;
                    report.bytes_freed += size;
                    continue;
                }
                match tokio::fs::remove_file(&path).await {
                    Ok(()) => {
                        report.deleted_temp_files += 1;
                        report.bytes_freed += size;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => {
                        let msg =
                            format!("failed to remove stale temp file {}: {e}", path.display());
                        tracing::warn!("{msg}");
                        report.errors.push(msg);
                    }
                }
            }
        }
        Err(e) => {
            let msg = format!("failed to enumerate temp files: {e}");
            tracing::warn!("{msg}");
            report.errors.push(msg);
        }
    }

    // Phase 2: Unreferenced `assets` rows older than the grace period
    let candidate_assets: Vec<(i64, String, String, i64)> = sqlx::query_as(
        "SELECT id, sha256, file_path, file_size
         FROM assets
         WHERE created_at <= $1
         ORDER BY sha256 ASC",
    )
    .bind(cutoff_utc)
    .fetch_all(pool)
    .await?;

    for (asset_id, raw_sha, file_path, file_size) in candidate_assets {
        let sha = raw_sha.trim().to_ascii_lowercase();
        let mut tx = pool.begin().await?;
        if let Err(e) = lock_asset_xact(&mut *tx, &sha).await {
            let _ = tx.rollback().await;
            report
                .errors
                .push(format!("failed to lock asset {sha}: {e}"));
            continue;
        }

        let refs = match count_asset_references(&mut *tx, asset_id).await {
            Ok(n) => n,
            Err(e) => {
                let _ = tx.rollback().await;
                report
                    .errors
                    .push(format!("failed to count refs for asset {asset_id}: {e}"));
                continue;
            }
        };
        if refs > 0 {
            let _ = tx.commit().await;
            continue;
        }

        // Respect dedup-hit mtime refresh; fail closed (skip delete) when mtime is unavailable
        // unless the object is confirmed absent from storage.
        match blob_store.key_mtime(&file_path).await {
            Ok(Some(mtime)) => {
                if !is_older_than_cutoff(mtime, cutoff_sys) {
                    report.skipped_recent += 1;
                    let _ = tx.commit().await;
                    continue;
                }
            }
            Ok(None) => match blob_store.key_exists(&file_path).await {
                Ok(false) => {
                    // Object already absent in storage; allow cleaning stale DB row.
                }
                Ok(true) => {
                    report.skipped_recent += 1;
                    let msg = format!(
                        "skipping GC delete for unreferenced asset {asset_id} ({file_path}): mtime unavailable"
                    );
                    tracing::warn!("{msg}");
                    report.errors.push(msg);
                    let _ = tx.commit().await;
                    continue;
                }
                Err(e) => {
                    let _ = tx.rollback().await;
                    let msg = format!(
                        "failed to verify existence/mtime for unreferenced asset {asset_id} ({file_path}): {e}"
                    );
                    tracing::warn!("{msg}");
                    report.errors.push(msg);
                    continue;
                }
            },
            Err(e) => {
                let _ = tx.rollback().await;
                let msg = format!(
                    "failed to read mtime for unreferenced asset {asset_id} ({file_path}): {e}"
                );
                tracing::warn!("{msg}");
                report.errors.push(msg);
                continue;
            }
        }

        if options.dry_run {
            report.deleted_db_assets += 1;
            report.bytes_freed += file_size.max(0) as u64;
            let _ = tx.commit().await;
            continue;
        }

        // Delete blob first while holding the per-asset advisory lock so no concurrent reference
        // creator can observe a missing file. If blob deletion fails, keep the DB row for retry.
        if let Err(e) = blob_store.delete_key(&file_path).await {
            let _ = tx.rollback().await;
            let msg = format!("failed to delete unreferenced blob {file_path}: {e}");
            tracing::warn!("{msg}");
            report.errors.push(msg);
            continue;
        }

        if let Err(e) = sqlx::query("DELETE FROM assets WHERE id = $1")
            .bind(asset_id)
            .execute(&mut *tx)
            .await
        {
            let _ = tx.rollback().await;
            let msg = format!("failed to delete unreferenced asset row {asset_id}: {e}");
            tracing::warn!("{msg}");
            report.errors.push(msg);
            continue;
        }

        if let Err(e) = tx.commit().await {
            let msg = format!("failed to commit GC delete for asset {asset_id}: {e}");
            tracing::warn!("{msg}");
            report.errors.push(msg);
            continue;
        }

        report.deleted_db_assets += 1;
        report.bytes_freed += file_size.max(0) as u64;
    }

    // Phase 3: Orphan CAS files on local disk not registered in `assets`
    match blob_store.list_cas_files().await {
        Ok(cas_files) => {
            for (sha, mtime, size) in cas_files {
                if !is_older_than_cutoff(mtime, cutoff_sys) {
                    report.skipped_recent += 1;
                    continue;
                }
                let Ok(key) = cas_key_for_sha256(&sha) else {
                    continue;
                };
                let mut tx = pool.begin().await?;
                if let Err(e) = lock_asset_xact(&mut *tx, &sha).await {
                    let _ = tx.rollback().await;
                    report
                        .errors
                        .push(format!("failed to lock orphan CAS {sha}: {e}"));
                    continue;
                }

                let registered: bool = match sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM assets WHERE sha256 = $1)",
                )
                .bind(&sha)
                .fetch_one(&mut *tx)
                .await
                {
                    Ok(b) => b,
                    Err(e) => {
                        let _ = tx.rollback().await;
                        report
                            .errors
                            .push(format!("failed to check assets table for {sha}: {e}"));
                        continue;
                    }
                };
                if registered {
                    let _ = tx.commit().await;
                    continue;
                }

                // Re-check mtime under lock in case a concurrent dedup hit refreshed it;
                // fail closed (do not delete) if mtime is missing or cannot be read.
                match blob_store.key_mtime(&key).await {
                    Ok(Some(fresh_mtime)) => {
                        if !is_older_than_cutoff(fresh_mtime, cutoff_sys) {
                            report.skipped_recent += 1;
                            let _ = tx.commit().await;
                            continue;
                        }
                    }
                    Ok(None) => {
                        report.skipped_recent += 1;
                        let msg = format!(
                            "skipping GC delete for orphan CAS {key}: mtime unavailable under lock"
                        );
                        tracing::warn!("{msg}");
                        report.errors.push(msg);
                        let _ = tx.commit().await;
                        continue;
                    }
                    Err(e) => {
                        let _ = tx.rollback().await;
                        let msg =
                            format!("failed to verify mtime for orphan CAS {key} under lock: {e}");
                        tracing::warn!("{msg}");
                        report.errors.push(msg);
                        continue;
                    }
                }

                if options.dry_run {
                    report.deleted_orphan_cas_files += 1;
                    report.bytes_freed += size;
                    let _ = tx.commit().await;
                    continue;
                }

                match blob_store.delete_key(&key).await {
                    Ok(()) => {
                        report.deleted_orphan_cas_files += 1;
                        report.bytes_freed += size;
                    }
                    Err(e) => {
                        let msg = format!("failed to delete orphan CAS file {key}: {e}");
                        tracing::warn!("{msg}");
                        report.errors.push(msg);
                    }
                }
                let _ = tx.commit().await;
            }
        }
        Err(e) => {
            let msg = format!("failed to enumerate CAS files: {e}");
            tracing::warn!("{msg}");
            report.errors.push(msg);
        }
    }

    Ok(report)
}
