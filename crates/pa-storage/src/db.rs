use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgExecutor, PgPool, postgres::PgPoolOptions};

use crate::{crypto::hash_password, error::StorageError};

const MIGRATION_0001_VERSION: &str = "0001_init.sql";
const MIGRATION_0001_SQL: &str = include_str!("../../../migrations/0001_init.sql");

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
    if database_url.trim().is_empty() {
        return Err(StorageError::Validation(
            "database_url must be non-empty".into(),
        ));
    }
    let pool = PgPoolOptions::new()
        .max_connections(max_connections.max(1))
        .acquire_timeout(Duration::from_secs(15))
        .connect(database_url)
        .await?;
    Ok(pool)
}

/// Splits a multi-statement SQL script into individual statements while respecting `--` line
/// comments, `/* ... */` block comments, and single-quoted SQL strings.
pub fn split_sql_statements(sql: &str) -> Vec<String> {
    let mut statements = Vec::new();
    let mut current = String::new();
    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut in_single_quote = false;

    while i < len {
        let ch = sql[i..].chars().next().expect("valid utf-8 index");
        let ch_len = ch.len_utf8();

        if in_single_quote {
            current.push(ch);
            if ch == '\'' {
                if i + 1 < len && bytes[i + 1] == b'\'' {
                    // Escaped single quote ''
                    current.push('\'');
                    i += 2;
                    continue;
                }
                in_single_quote = false;
            }
            i += ch_len;
            continue;
        }

        // Line comment --
        if ch == '-' && i + 1 < len && bytes[i + 1] == b'-' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        // Block comment /* ... */
        if ch == '/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }

        if ch == '\'' {
            in_single_quote = true;
            current.push(ch);
            i += ch_len;
            continue;
        }

        if ch == ';' {
            let trimmed = current.trim();
            if !trimmed.is_empty() {
                statements.push(trimmed.to_string());
            }
            current.clear();
            i += 1;
            continue;
        }

        current.push(ch);
        i += ch_len;
    }

    let trailing = current.trim();
    if !trailing.is_empty() {
        statements.push(trailing.to_string());
    }
    statements
}

/// Runs Pixel Arcade's PostgreSQL 17 schema migration (`migrations/0001_init.sql`) inside an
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

    let already_applied: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM _pa_migrations WHERE version = $1)")
            .bind(MIGRATION_0001_VERSION)
            .fetch_one(&mut *tx)
            .await?;

    if !already_applied {
        for stmt in split_sql_statements(MIGRATION_0001_SQL) {
            sqlx::query(&stmt).execute(&mut *tx).await?;
        }

        sqlx::query("INSERT INTO _pa_migrations (version, applied_at) VALUES ($1, NOW())")
            .bind(MIGRATION_0001_VERSION)
            .execute(&mut *tx)
            .await?;
        tracing::info!(version = MIGRATION_0001_VERSION, "applied PostgreSQL schema migration");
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_sql_statements_preserving_quotes_and_ignoring_comments() {
        let script = r#"
            -- leading comment; with semicolon
            CREATE TABLE t1 (a TEXT DEFAULT 'semi;colon''s');
            /* block; comment */
            CREATE INDEX idx_t1 ON t1(a);
        "#;
        let stmts = split_sql_statements(script);
        assert_eq!(stmts.len(), 2);
        assert_eq!(
            stmts[0],
            "CREATE TABLE t1 (a TEXT DEFAULT 'semi;colon''s')"
        );
        assert_eq!(stmts[1], "CREATE INDEX idx_t1 ON t1(a)");
    }
}
