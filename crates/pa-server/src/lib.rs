pub mod auth;
pub mod blob_http;
pub mod config;
pub mod cookie;
pub mod error;
pub mod rate_limit;
pub mod routes;
pub mod state;

use axum::Json;
use axum::Router;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::response::{Html, IntoResponse};
use axum::routing::get;
use http::StatusCode;
use serde_json::{Value, json};
use tower::ServiceExt;
use tower_http::services::ServeDir;

use crate::error::AppError;
use crate::state::AppState;

async fn health_handler() -> Json<Value> {
    Json(json!({ "ok": true }))
}

async fn spa_fallback(State(state): State<AppState>, req: Request) -> impl IntoResponse {
    let path = req.uri().path().to_string();
    if path.starts_with("/api/") || path == "/api" {
        return AppError::NotFound("not found".into()).into_response();
    }

    let dist_dir = state.config().web_dist_dir.clone();
    if dist_dir.is_dir() {
        let req_headers = req.headers().clone();
        let req_uri = req.uri().clone();

        // For root `/` or SPA routes without a static file match, inject dynamic OG/SEO tags into index.html
        if path != "/" && path != "/index.html" {
            let res = ServeDir::new(&dist_dir)
                .oneshot(req)
                .await
                .expect("ServeDir error is Infallible");
            if res.status() != StatusCode::NOT_FOUND {
                return res.into_response();
            }
        }

        let index_path = dist_dir.join("index.html");
        if let Ok(index_html) = tokio::fs::read_to_string(&index_path).await {
            let rendered =
                routes::og_seo::render_spa_index_html(&state, &req_headers, &req_uri, &index_html)
                    .await;
            return Html(rendered).into_response();
        }
    }

    (StatusCode::NOT_FOUND, "Not found").into_response()
}

pub fn build_app(state: AppState) -> Router {
    // Allow streaming multipart up to max_upload_bytes + 4 MiB framing margin
    let body_limit = (state.config().max_upload_bytes as usize).saturating_add(4 * 1024 * 1024);

    Router::new()
        .route("/api/health", get(health_handler))
        .merge(routes::api_router())
        .fallback(spa_fallback)
        .layer(DefaultBodyLimit::max(body_limit))
        .with_state(state)
}

pub fn server_ready() -> bool {
    true
}
