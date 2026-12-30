use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use bytes::Bytes;
use pa_core::{
    canonical::{
        canonicalize_lf_bytes, canonicalize_library_json, hash_canonical_library_json, sha256_hex,
    },
    fingerprint::{CoreArtifactIdentity, compute_core_artifact_fingerprint},
    platforms::{BUILTIN_CORE_NAMES, core_bios_subdirs},
};
use serde_json::json;
use sqlx::PgPool;

use crate::{
    blob::{BlobStore, StoredCasBlob},
    db::ensure_asset_record,
    error::StorageError,
};

const CORE_SEED_ADVISORY_LOCK_KEY: i64 = 0x5041_5243_4144_4503;

#[derive(Debug, sqlx::FromRow)]
struct EnabledCoreRow {
    #[allow(dead_code)]
    id: i64,
    source_commit: Option<String>,
    bios_manifest_sha256: Option<String>,
    artifact_fingerprint: String,
}

#[derive(Debug, Clone)]
struct BiosMemberPreview {
    file_name: String,
    bytes: Bytes,
    sha256: String,
    file_size: u64,
    file_path: String,
}

#[derive(Debug, Clone)]
struct BiosManifestPreview {
    members: Vec<BiosMemberPreview>,
    manifest_canonical: String,
    manifest_sha256: String,
}

fn is_ignored_bios_filename(name: &str) -> bool {
    name.starts_with('.')
        || name.eq_ignore_ascii_case("thumbs.db")
        || name.eq_ignore_ascii_case("desktop.ini")
}

fn cmp_en_locale_like(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_ascii_lowercase()
        .cmp(&b.to_ascii_lowercase())
        .then_with(|| a.cmp(b))
}

fn collect_bios_files(bios_dir: &Path, subdirs: &[&str]) -> Vec<(String, PathBuf)> {
    let mut files = Vec::new();
    for &sub in subdirs {
        let dir = bios_dir.join(sub);
        let read_dir = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(_) => continue,
        };

        let mut entries: Vec<String> = read_dir
            .filter_map(|res| res.ok())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        entries.sort_by(|a, b| cmp_en_locale_like(a, b));

        for entry_name in entries {
            if is_ignored_bios_filename(&entry_name) {
                continue;
            }
            let full_path = dir.join(&entry_name);
            let meta = match std::fs::symlink_metadata(&full_path) {
                Ok(m) => m,
                Err(_) => continue,
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                continue;
            }
            files.push((entry_name, full_path));
        }
    }

    files.sort_by(|(a, _), (b, _)| cmp_en_locale_like(a, b));
    files
}

async fn preview_bios_manifest(
    bios_dir: &Path,
    subdirs: &[&str],
) -> Result<Option<BiosManifestPreview>, StorageError> {
    let files = collect_bios_files(bios_dir, subdirs);
    if files.is_empty() {
        return Ok(None);
    }

    let mut members = Vec::with_capacity(files.len());
    let mut manifest_members = Vec::with_capacity(files.len());

    for (file_name, full_path) in files {
        let raw = tokio::fs::read(&full_path).await?;
        let digest = sha256_hex(&raw);
        let file_size = raw.len() as u64;
        let file_path = format!("sha256/{}/{}", &digest[..2], digest);

        manifest_members.push(json!({
            "fileName": file_name,
            "sha256": digest,
            "fileSize": file_size,
            "filePath": file_path,
        }));

        members.push(BiosMemberPreview {
            file_name,
            bytes: Bytes::from(raw),
            sha256: digest,
            file_size,
            file_path,
        });
    }

    let manifest = json!({
        "schemaVersion": 1,
        "kind": "core-bios-manifest-v1",
        "members": manifest_members,
    });
    let manifest_canonical = canonicalize_library_json(&manifest);
    let manifest_sha256 = hash_canonical_library_json(&manifest);

    Ok(Some(BiosManifestPreview {
        members,
        manifest_canonical,
        manifest_sha256,
    }))
}

fn is_regular_non_symlink_file(path: &Path) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => !meta.file_type().is_symlink() && meta.is_file(),
        Err(_) => false,
    }
}

/// Idempotently seeds builtin EmulatorJS WASM cores and optional BIOS manifests from `cores_dir`
/// and `bios_dir` into `blob_store` and PostgreSQL (`assets` + `core_artifacts`).
///
/// Returns the ordered list of `core_name`s that were inserted or updated during this run.
pub async fn seed_builtin_cores(
    pool: &PgPool,
    blob_store: &dyn BlobStore,
    cores_dir: &Path,
    bios_dir: &Path,
) -> Result<Vec<String>, StorageError> {
    if !cores_dir.exists() {
        return Ok(Vec::new());
    }

    let mut seeded_cores = Vec::new();
    let mut bios_cache: HashMap<&'static [&'static str], Option<BiosManifestPreview>> =
        HashMap::new();

    for &core_name in BUILTIN_CORE_NAMES {
        let enabled_rows: Vec<EnabledCoreRow> = sqlx::query_as(
            "SELECT id, source_commit, bios_manifest_sha256, artifact_fingerprint
             FROM core_artifacts
             WHERE core_name = $1 AND is_enabled = TRUE",
        )
        .bind(core_name)
        .fetch_all(pool)
        .await?;

        // Never touch cores that already have an audited / non-builtin-seed enabled contract
        if enabled_rows
            .iter()
            .any(|row| row.source_commit.as_deref() != Some("builtin-seed"))
        {
            continue;
        }

        let subdirs = core_bios_subdirs(core_name);
        let has_bios_subdirs = !subdirs.is_empty();
        if !enabled_rows.is_empty() && !has_bios_subdirs {
            continue;
        }

        let bios_preview = if has_bios_subdirs {
            if let Some(cached) = bios_cache.get(subdirs) {
                cached.clone()
            } else {
                let computed = preview_bios_manifest(bios_dir, subdirs).await?;
                bios_cache.insert(subdirs, computed.clone());
                computed
            }
        } else {
            None
        };

        let expected_bios_manifest_sha = bios_preview.as_ref().map(|p| p.manifest_sha256.as_str());
        if enabled_rows.len() == 1 {
            let existing_sha = enabled_rows[0]
                .bios_manifest_sha256
                .as_deref()
                .map(str::trim);
            if existing_sha == expected_bios_manifest_sha {
                continue;
            }
        }

        let js_path = cores_dir.join(format!("{core_name}.js"));
        let wasm_path = cores_dir.join(format!("{core_name}.wasm"));
        if !is_regular_non_symlink_file(&js_path) || !is_regular_non_symlink_file(&wasm_path) {
            continue;
        }

        let raw_js = tokio::fs::read(&js_path).await?;
        let canonical_js = canonicalize_lf_bytes(&raw_js)?;
        let raw_wasm = tokio::fs::read(&wasm_path).await?;

        let stored_js = blob_store
            .put_cas_bytes(Bytes::from(canonical_js), None, Some("text/javascript"))
            .await?;
        let stored_wasm = blob_store
            .put_cas_bytes(Bytes::from(raw_wasm), None, Some("application/wasm"))
            .await?;

        let mut stored_bios_entries: Vec<(String, StoredCasBlob)> = Vec::new();
        let mut stored_bios_manifest: Option<StoredCasBlob> = None;
        let mut bios_manifest_sha256: Option<String> = None;

        if let Some(preview) = &bios_preview {
            for member in &preview.members {
                let stored = blob_store
                    .put_cas_bytes(
                        member.bytes.clone(),
                        Some(&member.sha256),
                        Some("application/octet-stream"),
                    )
                    .await?;
                debug_assert_eq!(stored.size, member.file_size);
                debug_assert_eq!(stored.key, member.file_path);
                let _ = (member.file_size, &member.file_path);
                stored_bios_entries.push((member.file_name.clone(), stored));
            }

            let manifest_bytes = Bytes::from(preview.manifest_canonical.clone().into_bytes());
            let stored_manifest = blob_store
                .put_cas_bytes(
                    manifest_bytes,
                    Some(&preview.manifest_sha256),
                    Some("application/json"),
                )
                .await?;
            bios_manifest_sha256 = Some(preview.manifest_sha256.clone());
            stored_bios_manifest = Some(stored_manifest);
        }

        let display_version = "builtin-v1";
        let source_commit = "builtin-seed";
        let artifact_fingerprint = compute_core_artifact_fingerprint(&CoreArtifactIdentity {
            core_name: core_name.to_string(),
            display_version: display_version.to_string(),
            source_commit: source_commit.to_string(),
            js_sha256: stored_js.sha256.clone(),
            wasm_sha256: stored_wasm.sha256.clone(),
            dat_sha256: None,
            bios_manifest_sha256: bios_manifest_sha256.clone(),
        })?;

        let mut tx = pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(CORE_SEED_ADVISORY_LOCK_KEY)
            .execute(&mut *tx)
            .await?;

        // Re-check inside lock that an audited non-builtin-seed row wasn't concurrently enabled
        // or that another concurrent instance hasn't already seeded this exact fingerprint.
        let locked_rows: Vec<EnabledCoreRow> = sqlx::query_as(
            "SELECT id, source_commit, bios_manifest_sha256, artifact_fingerprint
             FROM core_artifacts
             WHERE core_name = $1 AND is_enabled = TRUE",
        )
        .bind(core_name)
        .fetch_all(&mut *tx)
        .await?;

        if locked_rows
            .iter()
            .any(|row| row.source_commit.as_deref() != Some("builtin-seed"))
        {
            tx.rollback().await?;
            continue;
        }
        if locked_rows.len() == 1
            && locked_rows[0].artifact_fingerprint.trim() == artifact_fingerprint
        {
            tx.rollback().await?;
            continue;
        }

        let js_asset = ensure_asset_record(
            &mut *tx,
            "core_js",
            stored_js.storage_backend,
            &stored_js.key,
            Some("text/javascript"),
            stored_js.size as i64,
            &stored_js.sha256,
        )
        .await?;

        let wasm_asset = ensure_asset_record(
            &mut *tx,
            "core_wasm",
            stored_wasm.storage_backend,
            &stored_wasm.key,
            Some("application/wasm"),
            stored_wasm.size as i64,
            &stored_wasm.sha256,
        )
        .await?;

        let mut bios_provenance_members = Vec::with_capacity(stored_bios_entries.len());
        for (file_name, stored_member) in &stored_bios_entries {
            let asset = ensure_asset_record(
                &mut *tx,
                "bios",
                stored_member.storage_backend,
                &stored_member.key,
                Some("application/octet-stream"),
                stored_member.size as i64,
                &stored_member.sha256,
            )
            .await?;

            bios_provenance_members.push(json!({
                "fileName": file_name,
                "assetId": asset.id,
                "rawSha256": stored_member.sha256,
                "rawFileSize": stored_member.size,
                "sha256": stored_member.sha256,
                "fileSize": stored_member.size,
                "filePath": stored_member.key,
            }));
        }

        let bios_manifest_asset = if let Some(stored_manifest) = &stored_bios_manifest {
            Some(
                ensure_asset_record(
                    &mut *tx,
                    "bios_manifest",
                    stored_manifest.storage_backend,
                    &stored_manifest.key,
                    Some("application/json"),
                    stored_manifest.size as i64,
                    &stored_manifest.sha256,
                )
                .await?,
            )
        } else {
            None
        };

        let provenance_json = json!({
            "schemaVersion": 1,
            "kind": "builtin-core-seed-v1",
            "coreName": core_name,
            "bios": bios_manifest_asset.as_ref().map(|manifest_asset| json!({
                "manifestAssetId": manifest_asset.id,
                "manifestSha256": bios_manifest_sha256,
                "members": bios_provenance_members,
            })),
        });

        sqlx::query(
            "UPDATE core_artifacts
             SET is_enabled = FALSE
             WHERE core_name = $1 AND source_commit = 'builtin-seed' AND is_enabled = TRUE",
        )
        .bind(core_name)
        .execute(&mut *tx)
        .await?;

        let existing_id: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM core_artifacts WHERE artifact_fingerprint = $1 LIMIT 1",
        )
        .bind(&artifact_fingerprint)
        .fetch_optional(&mut *tx)
        .await?;

        if let Some(id) = existing_id {
            sqlx::query(
                "UPDATE core_artifacts
                 SET is_enabled = TRUE, provenance_json = $1
                 WHERE id = $2",
            )
            .bind(sqlx::types::Json(&provenance_json))
            .bind(id)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query(
                "INSERT INTO core_artifacts (
                    core_name, display_version, source_commit,
                    js_asset_id, js_sha256,
                    wasm_asset_id, wasm_sha256,
                    dat_asset_id, dat_sha256,
                    bios_asset_id, bios_manifest_sha256,
                    artifact_fingerprint, provenance_json, is_enabled
                )
                VALUES ($1, $2, $3, $4, $5, $6, $7, NULL, NULL, $8, $9, $10, $11, TRUE)",
            )
            .bind(core_name)
            .bind(display_version)
            .bind(source_commit)
            .bind(js_asset.id)
            .bind(&stored_js.sha256)
            .bind(wasm_asset.id)
            .bind(&stored_wasm.sha256)
            .bind(bios_manifest_asset.as_ref().map(|a| a.id))
            .bind(&bios_manifest_sha256)
            .bind(&artifact_fingerprint)
            .bind(sqlx::types::Json(&provenance_json))
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        tracing::info!(
            core_name,
            artifact_fingerprint = %artifact_fingerprint,
            has_bios = bios_manifest_sha256.is_some(),
            "seeded builtin core artifact"
        );
        seeded_cores.push(core_name.to_string());
    }

    Ok(seeded_cores)
}
