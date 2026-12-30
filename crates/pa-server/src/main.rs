use std::net::SocketAddr;

use pa_server::auth::spawn_maintenance_tasks;
use pa_server::build_app;
use pa_server::config::ServerConfig;
use pa_server::state::AppState;
use pa_storage::{
    connect_pool, create_blob_store_from_env, ensure_initial_admin, run_migrations,
    seed_builtin_cores,
};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,pa_server=info,pa_storage=info")),
        )
        .init();

    let config = ServerConfig::from_env().map_err(|e| anyhow::anyhow!(e))?;
    let pool = connect_pool(&config.database_url, config.db_max_connections).await?;
    run_migrations(&pool).await?;
    ensure_initial_admin(&pool, &config.admin_username, &config.admin_password).await?;

    let blob_store = create_blob_store_from_env()?;
    let seeded = seed_builtin_cores(
        &pool,
        blob_store.as_ref(),
        &config.cores_dir,
        &config.bios_dir,
    )
    .await?;
    if !seeded.is_empty() {
        tracing::info!(count = seeded.len(), cores = ?seeded, "seeded builtin cores");
    }

    let state = AppState::new(config.clone(), pool, blob_store);
    if let Err(err) = pa_server::routes::rooms::close_all_open_rooms_on_startup(&state).await {
        tracing::warn!(error = %err, "failed to close leftover open rooms on startup");
    }
    let _maintenance = spawn_maintenance_tasks(state.clone());
    let _room_maintenance = pa_server::routes::rooms::spawn_room_maintenance_task(state.clone());

    let app = build_app(state);
    let listener = tokio::net::TcpListener::bind(config.bind_addr()).await?;
    let local_addr = listener.local_addr()?;
    tracing::info!(addr = %local_addr, "[pixel-arcade] server listening");

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;

    Ok(())
}
