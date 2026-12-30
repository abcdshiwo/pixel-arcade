use std::io::IsTerminal;
use std::net::SocketAddr;
use std::time::Duration;

use pa_server::config::{ServerConfig, validate_initial_admin_password};
use pa_server::state::AppState;
use pa_server::{build_app, spawn_background_tasks};
use pa_storage::{
    connect_pool, connect_pool_with_statement_timeout, create_blob_store_from_env,
    ensure_initial_admin, run_migrations, seed_builtin_cores,
};
use tracing_subscriber::EnvFilter;

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => tracing::info!("received SIGINT, starting graceful shutdown"),
        _ = terminate => tracing::info!("received SIGTERM, starting graceful shutdown"),
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt()
        .with_ansi(std::io::stdout().is_terminal())
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,pa_server=info,pa_storage=info")),
        )
        .init();

    let config = ServerConfig::from_env().map_err(|e| anyhow::anyhow!(e))?;

    // Run schema migrations, initial admin bootstrap, and core seeding on a short-lived
    // bootstrap pool without statement_timeout so first-boot DDL/seeding can finish cleanly.
    let bootstrap_pool = connect_pool(&config.database_url, 2).await?;
    run_migrations(&bootstrap_pool).await?;

    let has_users: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users)")
        .fetch_one(&bootstrap_pool)
        .await?;
    if !has_users {
        validate_initial_admin_password(&config.admin_password).map_err(|e| anyhow::anyhow!(e))?;
        ensure_initial_admin(
            &bootstrap_pool,
            &config.admin_username,
            &config.admin_password,
        )
        .await?;
    }

    let blob_store = create_blob_store_from_env()?;
    let seeded = seed_builtin_cores(
        &bootstrap_pool,
        blob_store.as_ref(),
        &config.cores_dir,
        &config.bios_dir,
    )
    .await?;
    if !seeded.is_empty() {
        tracing::info!(count = seeded.len(), cores = ?seeded, "seeded builtin cores");
    }
    bootstrap_pool.close().await;

    let pool = connect_pool_with_statement_timeout(
        &config.database_url,
        config.db_max_connections,
        Some(Duration::from_secs(30)),
    )
    .await?;

    let initial_backfilled = pa_server::routes::roms_list::backfill_search_text_batch(
        &pool,
        pa_server::routes::roms_list::BACKFILL_BATCH_SIZE,
    )
    .await?;
    if initial_backfilled > 0 {
        tracing::info!(
            count = initial_backfilled,
            "backfilled initial batch of roms.search_text; remaining rows run in background"
        );
    }

    let state = AppState::new(config.clone(), pool, blob_store);
    if let Err(err) = pa_server::routes::rooms::close_all_open_rooms_on_startup(&state).await {
        tracing::warn!(error = %err, "failed to close leftover open rooms on startup");
    }
    let scheduler = spawn_background_tasks(state.clone());

    let app = build_app(state);
    let listener = tokio::net::TcpListener::bind(config.bind_addr()).await?;
    let local_addr = listener.local_addr()?;
    tracing::info!(addr = %local_addr, "[pixel-arcade] server listening");

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;

    scheduler.shutdown().await;
    tracing::info!("[pixel-arcade] server shutdown complete");

    Ok(())
}
