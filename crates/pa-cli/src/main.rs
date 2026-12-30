use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, anyhow};
use clap::{Parser, Subcommand};
use pa_cli::{
    ImportBatchOptions, MigrateLegacyOptions, PrepareBatchOptions, RollbackBatchOptions,
    import_batch_with_optional_store, migrate_legacy_with_optional_store, prepare_batch,
    rollback_batch_with_optional_store, verify_batch,
};
use pa_storage::{connect_pool, create_blob_store_from_env};
use tracing_subscriber::EnvFilter;

const STORAGE_ENV_HELP: &str = "\
环境变量说明：
  DATABASE_URL        PostgreSQL 17 连接串（建议通过环境变量传入，避免在命令行参数中暴露密码）
  STORAGE_BACKEND     存储后端类型：local（默认）或 s3
  LIBRARY_ASSET_ROOT  本地 CAS 资产根目录（local 模式）
  SAVES_DIR           本地存档根目录（local 模式）
  S3_*                S3/R2 兼容对象存储配置（s3 模式）

重要提示：
  执行 migrate-legacy 前请先停止线上服务；迁移完成后请重启服务以刷新会话缓存。";

#[derive(Debug, Parser)]
#[command(
    name = "pixel-arcade-cli",
    version,
    about = "像素游戏厅（Pixel Arcade）迁移、批次导入与运维命令行工具",
    after_help = STORAGE_ENV_HELP
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// 将旧版 childhood-arcade SQLite 库、资产目录与存档目录迁移至 PostgreSQL 17 与对象存储（请先停服）
    MigrateLegacy {
        /// 旧版 SQLite app.db 文件路径
        #[arg(long)]
        sqlite: PathBuf,

        /// 旧版 library-assets CAS 资产目录路径
        #[arg(long)]
        assets: PathBuf,

        /// 旧版 saves 存档目录路径
        #[arg(long)]
        saves: PathBuf,

        /// PostgreSQL 17 连接串（建议通过 DATABASE_URL 环境变量传入）
        #[arg(long, env = "DATABASE_URL", hide_env_values = true)]
        database_url: Option<String>,

        /// 允许在目标库已存在初始管理员、会话、设置或内置核心时继续迁移（不会删除或覆盖现有管理员/会话/设置）
        #[arg(long, default_value_t = false)]
        allow_non_empty: bool,

        /// 仅执行磁盘流式校验与可回滚数据库预检，不初始化或写入对象存储
        #[arg(long, default_value_t = false)]
        dry_run: bool,
    },

    /// 并行构建确定性的 w165-import-batch-v1 导入批次目录
    PrepareBatch {
        /// 解压后的街机源目录（含 roms/，可选 sshots/、eeprom/、saves/）
        #[arg(long)]
        source_root: PathBuf,

        /// 原始冷源压缩包文件路径
        #[arg(long)]
        cold_source: PathBuf,

        /// 冻结契约清单目录（含 SHA256SUMS.txt）
        #[arg(long)]
        contracts_dir: PathBuf,

        /// 目标输出目录（生成 archives/、thumbnails/sha256/、manifest.json、report.md）
        #[arg(long)]
        output_dir: PathBuf,

        /// 自定义批次 ID（默认 w165-<冷源SHA256前16位>）
        #[arg(long)]
        batch_id: Option<String>,

        /// 仅在内存中构建并自检清单，不写入 output_dir
        #[arg(long, default_value_t = false)]
        dry_run: bool,
    },

    /// 只读并行校验已准备的导入批次目录
    VerifyBatch {
        /// 已准备批次目录路径（含 manifest.json）
        #[arg(long)]
        batch_dir: PathBuf,

        /// 可选的冻结契约清单目录（含 SHA256SUMS.txt）
        #[arg(long)]
        contracts_dir: Option<PathBuf>,
    },

    /// 将已校验的街机导入批次写入对象存储与 PostgreSQL 17（支持已私有提交批次通过 --publish 升级发布，及回滚后重新导入）
    ImportBatch {
        /// 已准备批次目录路径（含 manifest.json）
        #[arg(long)]
        batch_dir: PathBuf,

        /// PostgreSQL users 表中的有效归属用户 ID
        #[arg(long)]
        owner_user_id: i64,

        /// 可选的冻结契约清单目录（含 SHA256SUMS.txt）
        #[arg(long)]
        contracts_dir: Option<PathBuf>,

        /// 注册新 core_artifacts 时包含核心 JS/WASM 文件的仓库根目录
        #[arg(long)]
        repo_root: Option<PathBuf>,

        /// PostgreSQL 17 连接串（建议通过 DATABASE_URL 环境变量传入）
        #[arg(long, env = "DATABASE_URL", hide_env_values = true)]
        database_url: Option<String>,

        /// 立即发布导入的游戏（设 is_public = true、批次状态 published 并写入通过的验证记录）
        #[arg(long, default_value_t = false)]
        publish: bool,

        /// 仅校验批次并规划变更，不初始化或写入对象存储，不提交数据库事务
        #[arg(long, default_value_t = false)]
        dry_run: bool,
    },

    /// 回滚尚未发布的导入批次（仅解除数据库引用，不直接删除 CAS 文件；未引用文件交由 gc 子命令清理）
    RollbackBatch {
        /// 待回滚的批次 ID
        #[arg(long)]
        batch_id: String,

        /// PostgreSQL 17 连接串（建议通过 DATABASE_URL 环境变量传入）
        #[arg(long, env = "DATABASE_URL", hide_env_values = true)]
        database_url: Option<String>,

        /// 在可回滚事务中模拟回滚，不修改数据库也不访问对象存储
        #[arg(long, default_value_t = false)]
        dry_run: bool,
    },

    /// 扫描并回收无引用且超过宽限期的 CAS 资产、孤儿 CAS 文件与 .tmp/ 残留文件
    Gc {
        /// PostgreSQL 17 连接串（建议通过 DATABASE_URL 环境变量传入）
        #[arg(long, env = "DATABASE_URL", hide_env_values = true)]
        database_url: Option<String>,

        /// 文件最后修改距今的最小保留秒数（默认 3600 秒，即 1 小时）
        #[arg(long, alias = "grace-secs", default_value_t = 3600)]
        min_age_secs: u64,

        /// 仅统计待回收对象，不实际删除任何文件
        #[arg(long, default_value_t = false)]
        dry_run: bool,
    },
}

fn require_database_url(database_url: Option<String>) -> anyhow::Result<String> {
    database_url
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("必须提供 --database-url 参数或设置 DATABASE_URL 环境变量"))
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
            allow_non_empty,
            dry_run,
        } => {
            let db_url = require_database_url(database_url)?;
            let pool = connect_pool(&db_url, 8)
                .await
                .context("连接 PostgreSQL 数据库失败")?;
            let blob_store = if dry_run {
                None
            } else {
                Some(create_blob_store_from_env().context("初始化目标对象存储失败")?)
            };

            let report = migrate_legacy_with_optional_store(
                &pool,
                blob_store.as_deref(),
                &MigrateLegacyOptions {
                    sqlite_path: sqlite,
                    assets_root: assets,
                    saves_root: saves,
                    dry_run,
                    allow_non_empty,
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
                .context("连接 PostgreSQL 数据库失败")?;
            let blob_store = if dry_run {
                None
            } else {
                Some(create_blob_store_from_env().context("初始化目标对象存储失败")?)
            };

            let report = import_batch_with_optional_store(
                &pool,
                blob_store.as_deref(),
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
                .context("连接 PostgreSQL 数据库失败")?;
            let blob_store = if dry_run {
                None
            } else {
                Some(create_blob_store_from_env().context("初始化目标对象存储失败")?)
            };

            let report = rollback_batch_with_optional_store(
                &pool,
                blob_store.as_deref(),
                &RollbackBatchOptions { batch_id, dry_run },
            )
            .await?;

            println!("{}", serde_json::to_string_pretty(&report)?);
        }

        Commands::Gc {
            database_url,
            min_age_secs,
            dry_run,
        } => {
            let db_url = require_database_url(database_url)?;
            let pool = connect_pool(&db_url, 8)
                .await
                .context("连接 PostgreSQL 数据库失败")?;
            let blob_store = create_blob_store_from_env().context("初始化目标对象存储失败")?;
            let report = pa_storage::gc::run_gc(
                &pool,
                blob_store.as_ref(),
                &pa_storage::GcOptions {
                    grace_period: Duration::from_secs(min_age_secs),
                    dry_run,
                },
            )
            .await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
    }

    Ok(())
}
