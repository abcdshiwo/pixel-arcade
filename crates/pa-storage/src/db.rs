use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgExecutor, PgPool, postgres::PgPoolOptions};

use crate::{crypto::hash_password, error::StorageError};

/// Ordered schema migrations. Applied files are immutable; add a new numbered file instead.
const MIGRATIONS: &[(&str, &str)] = &[
    (
        "0001_init.sql",
        include_str!("../../../migrations/0001_init.sql"),
    ),
    (
        "0002_auth.sql",
        include_str!("../../../migrations/0002_auth.sql"),
    ),
    (
        "0003_upload.sql",
        include_str!("../../../migrations/0003_upload.sql"),
    ),
    (
        "0004_listing.sql",
        include_str!("../../../migrations/0004_listing.sql"),
    ),
    (
        "0005_saves.sql",
        include_str!("../../../migrations/0005_saves.sql"),
    ),
    (
        "0006_rooms.sql",
        include_str!("../../../migrations/0006_rooms.sql"),
    ),
    (
        "0007_search_pinyin.sql",
        include_str!("../../../migrations/0007_search_pinyin.sql"),
    ),
];

const MIGRATION_ADVISORY_LOCK_KEY: i64 = 0x5041_5243_4144_4501;
const ADMIN_BOOTSTRAP_ADVISORY_LOCK_KEY: i64 = 0x5041_5243_4144_4502;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct AssetRow {
    pub id: i64,
    pub kind: String,
    pub storage_backend: String,
    pub file_path: String,
    pub mime_type: Option<String>,
    pub file_size: i64,
    pub sha256: String,
    pub created_at: DateTime<Utc>,
}

/// Connects to PostgreSQL 17 with the specified maximum connection pool size.
pub async fn connect_pool(
    database_url: &str,
    max_connections: u32,
) -> Result<PgPool, StorageError> {
    connect_pool_with_statement_timeout(database_url, max_connections, None).await
}

/// Connects to PostgreSQL 17 with hardened pool timeouts and an optional per-session `statement_timeout`.
pub async fn connect_pool_with_statement_timeout(
    database_url: &str,
    max_connections: u32,
    statement_timeout: Option<Duration>,
) -> Result<PgPool, StorageError> {
    if database_url.trim().is_empty() {
        return Err(StorageError::Validation(
            "database_url must be non-empty".into(),
        ));
    }
    let mut opts = PgPoolOptions::new()
        .max_connections(max_connections.max(1))
        .acquire_timeout(Duration::from_secs(15))
        .idle_timeout(Duration::from_secs(300))
        .max_lifetime(Duration::from_secs(1800));
    if let Some(timeout) = statement_timeout {
        let timeout_ms = timeout.as_millis().max(1);
        let stmt = format!("SET statement_timeout = {timeout_ms}");
        opts = opts.after_connect(move |conn, _meta| {
            let stmt = stmt.clone();
            Box::pin(async move {
                sqlx::query(&stmt).execute(conn).await?;
                Ok(())
            })
        });
    }
    let pool = opts.connect(database_url).await?;
    Ok(pool)
}

/// Runs Pixel Arcade's PostgreSQL 17 schema migrations (`migrations/*.sql`) inside an
/// advisory-locked transaction (`0x5041_5243_4144_4501`), recording applied versions in
/// `_pa_migrations` so concurrent or repeated server boots are 100% idempotent.
pub async fn run_migrations(pool: &PgPool) -> Result<(), StorageError> {
    let mut tx = pool.begin().await?;

    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(MIGRATION_ADVISORY_LOCK_KEY)
        .execute(&mut *tx)
        .await?;

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS _pa_migrations (
            version    TEXT PRIMARY KEY,
            applied_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )",
    )
    .execute(&mut *tx)
    .await?;

    for (version, sql) in MIGRATIONS {
        let already_applied: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM _pa_migrations WHERE version = $1)")
                .bind(version)
                .fetch_one(&mut *tx)
                .await?;
        if already_applied {
            continue;
        }
        sqlx::raw_sql(sql).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO _pa_migrations (version, applied_at) VALUES ($1, NOW())")
            .bind(version)
            .execute(&mut *tx)
            .await?;
        tracing::info!(version, "applied PostgreSQL schema migration");
    }

    tx.commit().await?;
    Ok(())
}

/// Bootstraps the initial administrator account if and only if the `users` table is completely empty.
pub async fn ensure_initial_admin(
    pool: &PgPool,
    username: &str,
    password: &str,
) -> Result<(), StorageError> {
    let username = username.trim();
    if username.is_empty() {
        return Err(StorageError::Validation(
            "initial admin username must be non-empty".into(),
        ));
    }
    if password.is_empty() {
        return Err(StorageError::Validation(
            "initial admin password must be non-empty".into(),
        ));
    }

    let existing_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
        .fetch_one(pool)
        .await?;
    if existing_count > 0 {
        return Ok(());
    }

    let password_hash = hash_password(password.to_string()).await?;

    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(ADMIN_BOOTSTRAP_ADVISORY_LOCK_KEY)
        .execute(&mut *tx)
        .await?;

    let count_locked: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
        .fetch_one(&mut *tx)
        .await?;
    if count_locked == 0 {
        sqlx::query(
            "INSERT INTO users (username, password_hash, role, status)
             VALUES ($1, $2, 'admin', 1)",
        )
        .bind(username)
        .bind(&password_hash)
        .execute(&mut *tx)
        .await?;
        tracing::info!(username, "bootstrapped initial administrator account");
    }

    tx.commit().await?;
    Ok(())
}

/// Upserts an immutable `assets` record by `sha256` without aborting surrounding PostgreSQL
/// transactions on unique conflicts, verifying `file_size`, `file_path`, and `kind` consistency.
pub async fn ensure_asset_record<'e, E>(
    executor: E,
    kind: &str,
    storage_backend: &str,
    file_path: &str,
    mime_type: Option<&str>,
    file_size: i64,
    sha256: &str,
) -> Result<AssetRow, StorageError>
where
    E: PgExecutor<'e>,
{
    let kind = kind.trim();
    if kind.is_empty() {
        return Err(StorageError::Validation(
            "asset kind must be non-empty".into(),
        ));
    }
    if storage_backend != "local" && storage_backend != "s3" {
        return Err(StorageError::Validation(format!(
            "invalid asset storage_backend '{storage_backend}' (expected 'local' or 's3')"
        )));
    }
    let file_path = file_path.trim();
    if file_path.is_empty() {
        return Err(StorageError::Validation(
            "asset file_path must be non-empty".into(),
        ));
    }
    if file_size < 0 {
        return Err(StorageError::Validation(
            "asset file_size must be non-negative".into(),
        ));
    }
    let normalized_sha = pa_core::normalize_sha256(sha256, "sha256")?;

    let mut row: AssetRow = sqlx::query_as(
        "WITH inserted AS (
            INSERT INTO assets (kind, storage_backend, file_path, mime_type, file_size, sha256)
            VALUES ($1, $2, $3, $4, $5, $6)
            ON CONFLICT DO NOTHING
            RETURNING id, kind, storage_backend, file_path, mime_type, file_size, sha256, created_at
        )
        SELECT id, kind, storage_backend, file_path, mime_type, file_size, sha256, created_at
        FROM inserted
        UNION ALL
        SELECT id, kind, storage_backend, file_path, mime_type, file_size, sha256, created_at
        FROM assets
        WHERE sha256 = $6 OR file_path = $3
        LIMIT 1",
    )
    .bind(kind)
    .bind(storage_backend)
    .bind(file_path)
    .bind(mime_type)
    .bind(file_size)
    .bind(&normalized_sha)
    .fetch_one(executor)
    .await?;

    row.sha256 = row.sha256.trim().to_string();

    if row.sha256 != normalized_sha {
        return Err(StorageError::Conflict(format!(
            "asset file_path '{file_path}' already belongs to different sha256 {}",
            row.sha256
        )));
    }
    if row.file_size != file_size {
        return Err(StorageError::Conflict(format!(
            "asset {normalized_sha} file_size conflict: existing {}, got {file_size}",
            row.file_size
        )));
    }
    if row.kind != kind {
        return Err(StorageError::Conflict(format!(
            "asset {normalized_sha} kind conflict: existing '{}', got '{kind}'",
            row.kind
        )));
    }
    if row.file_path != file_path {
        return Err(StorageError::Conflict(format!(
            "asset {normalized_sha} file_path conflict: existing '{}', got '{file_path}'",
            row.file_path
        )));
    }

    Ok(row)
}

/// Counts total references to `asset_id` across `core_artifacts` columns, `core_artifacts.provenance_json`
/// BIOS member entries (`bios.members[].assetId`), `rom_builds`, `rom_asset_refs`, and
/// `build_validation_runs`.
pub async fn count_asset_references<'e, E>(executor: E, asset_id: i64) -> Result<i64, StorageError>
where
    E: PgExecutor<'e>,
{
    let total: i64 = sqlx::query_scalar(
        "SELECT (
            (SELECT COUNT(*) FROM core_artifacts WHERE js_asset_id = $1) +
            (SELECT COUNT(*) FROM core_artifacts WHERE wasm_asset_id = $1) +
            (SELECT COUNT(*) FROM core_artifacts WHERE dat_asset_id = $1) +
            (SELECT COUNT(*) FROM core_artifacts WHERE bios_asset_id = $1) +
            (
                SELECT COUNT(*)
                FROM core_artifacts ca,
                     LATERAL jsonb_array_elements(
                         CASE
                             WHEN jsonb_typeof(ca.provenance_json #> '{bios,members}') = 'array'
                             THEN ca.provenance_json #> '{bios,members}'
                             ELSE '[]'::jsonb
                         END
                     ) AS member
                WHERE jsonb_typeof(member -> 'assetId') = 'number'
                  AND (member ->> 'assetId') = $1::text
            ) +
            (SELECT COUNT(*) FROM rom_builds WHERE archive_asset_id = $1) +
            (SELECT COUNT(*) FROM rom_asset_refs WHERE asset_id = $1) +
            (SELECT COUNT(*) FROM build_validation_runs WHERE log_asset_id = $1) +
            (SELECT COUNT(*) FROM build_validation_runs WHERE frame_asset_id = $1)
        )::BIGINT",
    )
    .bind(asset_id)
    .fetch_one(executor)
    .await?;

    Ok(total)
}

/// Recomputes a user's authoritative storage usage across ALL retained assets owned by that user:
/// - All `rom_builds.archive_asset_id` belonging to any of the user's `roms` (active OR trashed,
///   current OR superseded old builds)
/// - All manual `rom_asset_refs.asset_id` (`import_batch_id IS NULL`) belonging to any of the user's
///   `roms` (active OR trashed)
///
/// Assets are deduplicated per user by `asset_id`.
pub async fn compute_user_used_bytes<'e, E>(executor: E, user_id: i64) -> Result<i64, StorageError>
where
    E: PgExecutor<'e>,
{
    let total: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(a.file_size), 0)::BIGINT
         FROM assets a
         WHERE a.id IN (
             SELECT rb.archive_asset_id
             FROM rom_builds rb
             INNER JOIN roms r ON r.id = rb.rom_id
             WHERE r.user_id = $1 AND rb.archive_asset_id IS NOT NULL
             UNION
             SELECT rar.asset_id
             FROM rom_asset_refs rar
             INNER JOIN roms r ON r.id = rar.rom_id
             WHERE r.user_id = $1 AND rar.import_batch_id IS NULL
         )",
    )
    .bind(user_id)
    .fetch_one(executor)
    .await?;

    Ok(total)
}

/// Recomputes and persists `users.used_bytes` for one user using the unified quota formula.
pub async fn recompute_user_used_bytes(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    user_id: i64,
) -> Result<i64, StorageError> {
    let used = compute_user_used_bytes(&mut **tx, user_id).await?;
    sqlx::query("UPDATE users SET used_bytes = $1, updated_at = NOW() WHERE id = $2")
        .bind(used)
        .bind(user_id)
        .execute(&mut **tx)
        .await?;
    Ok(used)
}

/// Calibrates `users.used_bytes` for every user in the database, returning the number of rows
/// whose stored `used_bytes` drifted and was corrected.
pub async fn calibrate_all_users_used_bytes(pool: &PgPool) -> Result<u64, StorageError> {
    let res = sqlx::query(
        "WITH computed AS (
             SELECT
                 u.id,
                 COALESCE((
                     SELECT SUM(a.file_size)::BIGINT
                     FROM assets a
                     WHERE a.id IN (
                         SELECT rb.archive_asset_id
                         FROM rom_builds rb
                         INNER JOIN roms r ON r.id = rb.rom_id
                         WHERE r.user_id = u.id AND rb.archive_asset_id IS NOT NULL
                         UNION
                         SELECT rar.asset_id
                         FROM rom_asset_refs rar
                         INNER JOIN roms r ON r.id = rar.rom_id
                         WHERE r.user_id = u.id AND rar.import_batch_id IS NULL
                     )
                 ), 0) AS actual_bytes
             FROM users u
         )
         UPDATE users u
         SET used_bytes = c.actual_bytes, updated_at = NOW()
         FROM computed c
         WHERE u.id = c.id AND u.used_bytes IS DISTINCT FROM c.actual_bytes",
    )
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}
