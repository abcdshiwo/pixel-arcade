use std::path::PathBuf;

use anyhow::{Context, anyhow};
use clap::{Parser, Subcommand};
use pa_cli::{
    ImportBatchOptions, MigrateLegacyOptions, PrepareBatchOptions, RollbackBatchOptions,
    import_batch, migrate_legacy, prepare_batch, rollback_batch, verify_batch,
};
use pa_storage::{connect_pool, create_blob_store_from_env};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "pixel-arcade-cli",
    version,
    about = "Pixel Arcade migration and deterministic arcade batch administration CLI"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Migrate a contracted legacy childhood-arcade SQLite database, library-assets, and saves into PostgreSQL 17 + BlobStore
    MigrateLegacy {
        /// Path to legacy contracted SQLite app.db
        #[arg(long)]
        sqlite: PathBuf,

        /// Path to legacy library-assets CAS directory
        #[arg(long)]
        assets: PathBuf,

        /// Path to legacy saves directory
        #[arg(long)]
        saves: PathBuf,

        /// PostgreSQL 17 connection URL (falls back to DATABASE_URL)
        #[arg(long, env = "DATABASE_URL")]
        database_url: Option<String>,

        /// Verify all legacy files and PostgreSQL constraints inside a rolled-back transaction without uploading blobs or committing
        #[arg(long, default_value_t = false)]
        dry_run: bool,
    },

    /// Prepare a deterministic w165-import-batch-v1 directory across all CPU cores (zero Python/Pillow dependency)
    PrepareBatch {
        /// Path to extracted arcade source root containing roms/ (and optional sshots/, eeprom/, saves/)
        #[arg(long)]
        source_root: PathBuf,

        /// Path to original cold-source archive file
        #[arg(long)]
        cold_source: PathBuf,

        /// Path to frozen contract ledger directory containing SHA256SUMS.txt
        #[arg(long)]
        contracts_dir: PathBuf,

        /// Target output directory for prepared batch (archives/, thumbnails/sha256/, manifest.json, report.md)
        #[arg(long)]
        output_dir: PathBuf,

        /// Optional custom batch identifier (defaults to w165-<cold-source-sha256[..16]>)
        #[arg(long)]
        batch_id: Option<String>,

        /// Build and verify the manifest in memory without writing output_dir
        #[arg(long, default_value_t = false)]
        dry_run: bool,
    },

    /// Read-only multi-core verification of a prepared arcade import batch directory
    VerifyBatch {
        /// Path to the prepared batch directory containing manifest.json
        #[arg(long)]
        batch_dir: PathBuf,

        /// Optional path to frozen contract ledger directory containing SHA256SUMS.txt
        #[arg(long)]
        contracts_dir: Option<PathBuf>,
    },

    /// Import a verified arcade batch into BlobStore and PostgreSQL 17
    ImportBatch {
        /// Path to the prepared batch directory containing manifest.json
        #[arg(long)]
        batch_dir: PathBuf,

        /// Active owner user ID in PostgreSQL users table
        #[arg(long)]
        owner_user_id: i64,

        /// Optional path to frozen contract ledger directory containing SHA256SUMS.txt
        #[arg(long)]
        contracts_dir: Option<PathBuf>,

        /// Optional repository root containing core JS/WASM files when registering new core_artifacts
        #[arg(long)]
        repo_root: Option<PathBuf>,

        /// PostgreSQL 17 connection URL (falls back to DATABASE_URL)
        #[arg(long, env = "DATABASE_URL")]
        database_url: Option<String>,

        /// Immediately publish imported ROMs (`is_public = true`, batch status `'published'`, and accepted validation runs)
        #[arg(long, default_value_t = false)]
        publish: bool,

        /// Verify batch and plan assets without uploading blobs or committing PostgreSQL rows
        #[arg(long, default_value_t = false)]
        dry_run: bool,
    },

    /// Atomically roll back a committed_private / rollback_failed / rolling_back import batch
    RollbackBatch {
        /// Batch ID to roll back
        #[arg(long)]
        batch_id: String,

        /// PostgreSQL 17 connection URL (falls back to DATABASE_URL)
        #[arg(long, env = "DATABASE_URL")]
        database_url: Option<String>,

        /// Simulate rollback inside a rolled-back transaction without mutating DB or deleting blobs
        #[arg(long, default_value_t = false)]
        dry_run: bool,
    },

    /// Garbage-collect unreferenced CAS assets, orphan CAS files, and stale temp staging files
    Gc {
        /// PostgreSQL 17 connection URL (falls back to DATABASE_URL)
        #[arg(long, env = "DATABASE_URL")]
        database_url: Option<String>,

        /// Minimum age in seconds before unreferenced assets or temp files are deleted
        #[arg(long, default_value_t = 3600)]
        grace_secs: u64,

        /// Report what would be deleted without removing anything
        #[arg(long, default_value_t = false)]
        dry_run: bool,
    },
}

fn require_database_url(database_url: Option<String>) -> anyhow::Result<String> {
    database_url
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("--database-url (or DATABASE_URL environment variable) is required"))
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = dotenvy::dotenv();
    init_tracing();

    let cli = Cli::parse();

    match cli.command {
        Commands::MigrateLegacy {
            sqlite,
            assets,
            saves,
            database_url,
            dry_run,
        } => {
            let db_url = require_database_url(database_url)?;
            let pool = connect_pool(&db_url, 8)
                .await
                .context("failed to connect to PostgreSQL")?;
            let blob_store =
                create_blob_store_from_env().context("failed to initialize target BlobStore")?;

            let report = migrate_legacy(
                &pool,
                blob_store.as_ref(),
                &MigrateLegacyOptions {
                    sqlite_path: sqlite,
                    assets_root: assets,
                    saves_root: saves,
                    dry_run,
                },
            )
            .await?;

            println!("{}", serde_json::to_string_pretty(&report)?);
        }

        Commands::PrepareBatch {
            source_root,
            cold_source,
            contracts_dir,
            output_dir,
            batch_id,
            dry_run,
        } => {
            let (_manifest, report) = prepare_batch(&PrepareBatchOptions {
                source_root,
                cold_source,
                contracts_dir,
                output_dir,
                batch_id,
                dry_run,
            })?;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }

        Commands::VerifyBatch {
            batch_dir,
            contracts_dir,
        } => {
            let report = verify_batch(&batch_dir, contracts_dir.as_deref())?;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }

        Commands::ImportBatch {
            batch_dir,
            owner_user_id,
            contracts_dir,
            repo_root,
            database_url,
            publish,
            dry_run,
        } => {
            let db_url = require_database_url(database_url)?;
            let pool = connect_pool(&db_url, 8)
                .await
                .context("failed to connect to PostgreSQL")?;
            let blob_store =
                create_blob_store_from_env().context("failed to initialize target BlobStore")?;

            let report = import_batch(
                &pool,
                blob_store.as_ref(),
                &ImportBatchOptions {
                    batch_dir,
                    owner_user_id,
                    contracts_dir,
                    repo_root,
                    publish,
                    dry_run,
                },
            )
            .await?;

            println!("{}", serde_json::to_string_pretty(&report)?);
        }

        Commands::RollbackBatch {
            batch_id,
            database_url,
            dry_run,
        } => {
            let db_url = require_database_url(database_url)?;
            let pool = connect_pool(&db_url, 8)
                .await
                .context("failed to connect to PostgreSQL")?;
            let blob_store =
                create_blob_store_from_env().context("failed to initialize target BlobStore")?;

            let report = rollback_batch(
                &pool,
                blob_store.as_ref(),
                &RollbackBatchOptions { batch_id, dry_run },
            )
            .await?;

            println!("{}", serde_json::to_string_pretty(&report)?);
        }

        Commands::Gc {
            database_url,
            grace_secs,
            dry_run,
        } => {
            let db_url = require_database_url(database_url)?;
            let pool = connect_pool(&db_url, 8)
                .await
                .context("failed to connect to PostgreSQL")?;
            let blob_store =
                create_blob_store_from_env().context("failed to initialize target BlobStore")?;

            let report = pa_storage::run_gc(
                &pool,
                blob_store.as_ref(),
                &pa_storage::GcOptions {
                    grace_period: std::time::Duration::from_secs(grace_secs),
                    dry_run,
                },
            )
            .await?;

            println!("{}", serde_json::to_string_pretty(&report)?);
        }
    }

    Ok(())
}
