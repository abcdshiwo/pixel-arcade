use std::time::Duration;

use anyhow::{Result, bail};
use pa_storage::BlobStore;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

/// 垃圾回收报告（占位结构体，与 `CONTRACT.md` 约定保持一致）。
/// 合并 `fx-upload` 后请改为直接复用 `pa_storage::gc::GcReport`。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GcReport {
    pub dry_run: bool,
    pub scanned_assets: usize,
    pub deleted_assets: usize,
    pub deleted_temp_files: usize,
    pub freed_bytes: u64,
}

/// 垃圾回收占位实现。
/// 合并 `fx-upload` 后将函数体替换为：
/// `pa_storage::gc::collect_garbage(pool, store, min_age, dry_run).await.map_err(Into::into)`
pub async fn collect_garbage(
    _pool: &PgPool,
    _store: &dyn BlobStore,
    min_age: Duration,
    dry_run: bool,
) -> Result<GcReport> {
    bail!(
        "垃圾回收功能（pa_storage::gc::collect_garbage，min_age={}s，dry_run={}）尚未合入当前构建，请在合并 fx-upload 分支后启用",
        min_age.as_secs(),
        dry_run
    )
}
