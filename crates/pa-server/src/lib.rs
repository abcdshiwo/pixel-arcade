pub mod auth;
pub mod blob_http;
pub mod config;
pub mod cookie;
pub mod error;
pub mod query;
pub mod rate_limit;
pub mod routes;
pub mod state;

use std::future::Future;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime};

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Request, State};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use bytes::Bytes;
use flate2::Compression;
use flate2::write::GzEncoder;
use futures_util::stream;
use http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use http_body_util::BodyExt;
use rand::RngCore;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{RwLock, mpsc};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;
use tower_http::services::ServeDir;

use crate::error::AppError;
use crate::state::AppState;

const CONTENT_SECURITY_POLICY: &str = concat!(
    "default-src 'self'; ",
    "script-src 'self' 'wasm-unsafe-eval' blob:; ",
    "worker-src 'self' blob:; ",
    "connect-src 'self' ws: wss: blob: data:; ",
    "img-src 'self' data: blob:; ",
    "media-src 'self' blob: data:; ",
    "font-src 'self' data:; ",
    "style-src 'self' 'unsafe-inline'; ",
    "object-src 'none'; ",
    "frame-ancestors 'none'; ",
    "base-uri 'self'; ",
    "form-action 'self'"
);

const MIN_COMPRESS_BYTES: u64 = 512;
const INLINE_COMPRESS_MAX_BYTES: u64 = 64 * 1024;
const LARGE_WASM_THRESHOLD_BYTES: u64 = 4 * 1024 * 1024;

// ============================================================================
// Health & Readiness
// ============================================================================

async fn health_handler() -> Json<Value> {
    Json(json!({ "ok": true }))
}

async fn ready_handler(State(state): State<AppState>) -> Response {
    let check = tokio::time::timeout(
        Duration::from_secs(2),
        sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(state.pool()),
    )
    .await;

    match check {
        Ok(Ok(_)) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "database": "ok" })),
        )
            .into_response(),
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "readiness database check failed");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "ok": false,
                    "error": "数据库暂不可用",
                    "code": "unavailable"
                })),
            )
                .into_response()
        }
        Err(_) => {
            tracing::warn!("readiness database check timed out");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "ok": false,
                    "error": "数据库响应超时",
                    "code": "unavailable"
                })),
            )
                .into_response()
        }
    }
}

// ============================================================================
// Static Asset Cache, ETag & SPA Fallback
// ============================================================================

#[derive(Clone)]
struct CachedIndexHtml {
    path: PathBuf,
    modified: Option<SystemTime>,
    len: u64,
    content: String,
}

fn index_html_cache() -> &'static RwLock<Option<CachedIndexHtml>> {
    static CACHE: OnceLock<RwLock<Option<CachedIndexHtml>>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(None))
}

async fn read_cached_index_html(index_path: &Path) -> Option<String> {
    let meta = tokio::fs::metadata(index_path).await.ok()?;
    let modified = meta.modified().ok();
    let len = meta.len();

    {
        let guard = index_html_cache().read().await;
        if let Some(cached) = guard.as_ref()
            && cached.path == index_path
            && cached.modified == modified
            && cached.len == len
        {
            return Some(cached.content.clone());
        }
    }

    let content = tokio::fs::read_to_string(index_path).await.ok()?;
    let mut guard = index_html_cache().write().await;
    *guard = Some(CachedIndexHtml {
        path: index_path.to_path_buf(),
        modified,
        len,
        content: content.clone(),
    });
    Some(content)
}

fn has_static_file_extension(path: &str) -> bool {
    let last_segment = path.rsplit('/').next().unwrap_or(path);
    let Some((_, ext)) = last_segment.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "js" | "mjs"
            | "css"
            | "wasm"
            | "png"
            | "jpg"
            | "jpeg"
            | "webp"
            | "gif"
            | "ico"
            | "svg"
            | "map"
            | "woff"
            | "woff2"
            | "ttf"
            | "json"
            | "txt"
            | "xml"
    )
}

fn compute_quoted_etag(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    format!("\"{}\"", hex::encode(&digest[..16]))
}

async fn spa_fallback(State(state): State<AppState>, req: Request) -> impl IntoResponse {
    let path = req.uri().path().to_string();
    if path.starts_with("/api/") || path == "/api" {
        return AppError::NotFound("接口不存在".into()).into_response();
    }

    let dist_dir = state.config().web_dist_dir.clone();
    if dist_dir.is_dir() {
        let req_headers = req.headers().clone();
        let req_uri = req.uri().clone();
        let is_hashed_asset = path.starts_with("/assets/");
        let is_static_like = is_hashed_asset || has_static_file_extension(&path);

        if path != "/" && path != "/index.html" {
            let mut res = ServeDir::new(&dist_dir)
                .oneshot(req)
                .await
                .expect("ServeDir error is Infallible");
            if res.status() != StatusCode::NOT_FOUND {
                if is_hashed_asset
                    && (res.status().is_success() || res.status() == StatusCode::NOT_MODIFIED)
                {
                    res.headers_mut().insert(
                        header::CACHE_CONTROL,
                        HeaderValue::from_static("public, max-age=31536000, immutable"),
                    );
                }
                return res.into_response();
            }

            // Missing hashed chunks or static files must return 404, never index.html.
            if is_static_like {
                return (StatusCode::NOT_FOUND, "not found").into_response();
            }
        }

        let index_path = dist_dir.join("index.html");
        if let Some(index_html) = read_cached_index_html(&index_path).await {
            let resp = routes::og_seo::render_spa_index_response(
                &state,
                &req_headers,
                &req_uri,
                &index_html,
            )
            .await;
            let cache_ctrl = resp
                .headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if resp.status() == StatusCode::OK && !cache_ctrl.contains("no-store") {
                let (mut parts, body) = resp.into_parts();
                let Ok(collected) = body.collect().await else {
                    return (StatusCode::INTERNAL_SERVER_ERROR, "internal error").into_response();
                };
                let bytes = collected.to_bytes();
                let etag = compute_quoted_etag(&bytes);
                if let Some(inm) = req_headers
                    .get(header::IF_NONE_MATCH)
                    .and_then(|v| v.to_str().ok())
                    && blob_http::etag_matches(inm, &etag)
                {
                    let mut not_mod = Response::new(Body::empty());
                    *not_mod.status_mut() = StatusCode::NOT_MODIFIED;
                    if let Ok(hv) = HeaderValue::from_str(&etag) {
                        not_mod.headers_mut().insert(header::ETAG, hv);
                    }
                    if let Some(cc) = parts.headers.get(header::CACHE_CONTROL) {
                        not_mod
                            .headers_mut()
                            .insert(header::CACHE_CONTROL, cc.clone());
                    }
                    return not_mod;
                }
                if let Ok(hv) = HeaderValue::from_str(&etag) {
                    parts.headers.insert(header::ETAG, hv);
                }
                return Response::from_parts(parts, Body::from(bytes));
            }
            return resp;
        }
    }

    (StatusCode::NOT_FOUND, "not found").into_response()
}

// ============================================================================
// Middlewares
// ============================================================================

fn extract_or_generate_request_id(headers: &HeaderMap) -> String {
    if let Some(val) = headers
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        && (1..=64).contains(&val.len())
        && val
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return val.to_string();
    }
    let mut rnd = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut rnd);
    hex::encode(rnd)
}

fn is_websocket_upgrade(headers: &HeaderMap) -> bool {
    headers
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("websocket"))
}

fn is_write_method(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}

fn peer_ip_from_request(req: &Request) -> Option<std::net::IpAddr> {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip())
}

async fn request_id_and_access_log_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let start = Instant::now();
    let request_id = extract_or_generate_request_id(req.headers());
    let method = req.method().clone();
    // Log path ONLY — never log query strings (which may carry tickets or tokens), cookies, or bodies.
    let path = req.uri().path().to_string();
    let peer_ip = peer_ip_from_request(&req);
    let client_ip = state.client_ip(req.headers(), peer_ip);

    let span = tracing::info_span!(
        "http",
        request_id = %request_id,
        method = %method,
        path = %path,
    );
    let mut resp = {
        let _entered = span.enter();
        next.run(req).await
    };

    if let Ok(hv) = HeaderValue::from_str(&request_id) {
        resp.headers_mut().insert("x-request-id", hv);
    }

    let status = resp.status().as_u16();
    let latency_ms = start.elapsed().as_secs_f64() * 1000.0;
    let is_probe = path == "/api/health" || path == "/api/ready";

    if status >= 500 {
        tracing::error!(
            request_id = %request_id,
            method = %method,
            path = %path,
            status,
            latency_ms = format_args!("{latency_ms:.2}"),
            client_ip = %client_ip,
            "http request"
        );
    } else if status == 403 || status == 429 || (is_probe && status >= 400) {
        tracing::warn!(
            request_id = %request_id,
            method = %method,
            path = %path,
            status,
            latency_ms = format_args!("{latency_ms:.2}"),
            client_ip = %client_ip,
            "http request"
        );
    } else if is_probe {
        tracing::debug!(
            request_id = %request_id,
            method = %method,
            path = %path,
            status,
            latency_ms = format_args!("{latency_ms:.2}"),
            client_ip = %client_ip,
            "http request"
        );
    } else {
        tracing::info!(
            request_id = %request_id,
            method = %method,
            path = %path,
            status,
            latency_ms = format_args!("{latency_ms:.2}"),
            client_ip = %client_ip,
            "http request"
        );
    }

    resp
}

async fn security_headers_middleware(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();
    headers
        .entry(header::X_CONTENT_TYPE_OPTIONS)
        .or_insert_with(|| HeaderValue::from_static("nosniff"));
    headers
        .entry(header::X_FRAME_OPTIONS)
        .or_insert_with(|| HeaderValue::from_static("DENY"));
    headers
        .entry(header::REFERRER_POLICY)
        .or_insert_with(|| HeaderValue::from_static("strict-origin-when-cross-origin"));
    headers
        .entry("permissions-policy")
        .or_insert_with(|| HeaderValue::from_static("camera=(), microphone=(), geolocation=()"));
    headers
        .entry(header::CONTENT_SECURITY_POLICY)
        .or_insert_with(|| HeaderValue::from_static(CONTENT_SECURITY_POLICY));
    resp
}

async fn origin_check_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let needs_check = is_write_method(req.method()) || is_websocket_upgrade(req.headers());
    if needs_check && let Some(origin_val) = req.headers().get(header::ORIGIN) {
        let origin_str = origin_val.to_str().unwrap_or("");
        let host_str = req
            .headers()
            .get(header::HOST)
            .and_then(|v| v.to_str().ok());
        if !state.config().is_allowed_origin(origin_str, host_str) {
            return AppError::forbidden_coded("bad_origin", "请求来源不被允许").into_response();
        }
    }
    next.run(req).await
}

fn is_timeout_exempt(req: &Request) -> bool {
    if is_websocket_upgrade(req.headers()) {
        return true;
    }
    let path = req.uri().path();
    if path == "/api/roms/upload" || path.starts_with("/api/saves/") {
        return true;
    }
    if path.starts_with("/api/roms/")
        && path.ends_with("/thumbnail")
        && is_write_method(req.method())
    {
        return true;
    }
    req.headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("multipart/form-data"))
}

pub async fn request_timeout_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let timeout_secs = state.config().request_timeout_secs;
    if timeout_secs == 0 || is_timeout_exempt(&req) {
        return next.run(req).await;
    }

    match tokio::time::timeout(Duration::from_secs(timeout_secs), next.run(req)).await {
        Ok(resp) => resp,
        Err(_) => AppError::coded(
            StatusCode::GATEWAY_TIMEOUT,
            "unavailable",
            "请求处理超时，请稍后重试",
        )
        .into_response(),
    }
}

/// Public IP-based rate-limiting middleware for anonymous large-traffic download endpoints
/// (e.g., `/api/cores/*` and `/api/bios/*`).
pub async fn download_rate_limit_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path();
    if path.starts_with("/api/cores/") || path.starts_with("/api/bios/") {
        let peer_ip = peer_ip_from_request(&req);
        let client_ip = state.client_ip(req.headers(), peer_ip);
        if let Err(retry_after_secs) = state.inner.download_limiter.check(&client_ip) {
            return AppError::RateLimited { retry_after_secs }.into_response();
        }
    }
    next.run(req).await
}

// ============================================================================
// Gzip / Brotli Compression Middleware
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelectedEncoding {
    Brotli,
    Gzip,
}

impl SelectedEncoding {
    fn header_value(self) -> HeaderValue {
        match self {
            Self::Brotli => HeaderValue::from_static("br"),
            Self::Gzip => HeaderValue::from_static("gzip"),
        }
    }
}

fn parse_accept_encoding(headers: &HeaderMap) -> (f32, f32) {
    let mut br_q: Option<f32> = None;
    let mut gzip_q: Option<f32> = None;
    let mut wildcard_q: Option<f32> = None;

    for val in headers.get_all(header::ACCEPT_ENCODING) {
        let Ok(raw) = val.to_str() else {
            continue;
        };
        for item in raw.split(',') {
            let mut parts = item.split(';').map(str::trim);
            let Some(name) = parts.next().filter(|s| !s.is_empty()) else {
                continue;
            };
            let mut q = 1.0_f32;
            for param in parts {
                if let Some((k, v)) = param.split_once('=')
                    && k.trim().eq_ignore_ascii_case("q")
                {
                    if let Ok(parsed) = v.trim().parse::<f32>() {
                        q = parsed.clamp(0.0, 1.0);
                    } else {
                        q = 0.0;
                    }
                }
            }
            if name.eq_ignore_ascii_case("br") {
                br_q = Some(br_q.map_or(q, |prev| prev.max(q)));
            } else if name.eq_ignore_ascii_case("gzip") {
                gzip_q = Some(gzip_q.map_or(q, |prev| prev.max(q)));
            } else if name == "*" {
                wildcard_q = Some(wildcard_q.map_or(q, |prev| prev.max(q)));
            }
        }
    }

    let br = br_q.or(wildcard_q).unwrap_or(0.0);
    let gzip = gzip_q.or(wildcard_q).unwrap_or(0.0);
    (br, gzip)
}

fn pick_encoding(
    br_q: f32,
    gzip_q: f32,
    is_wasm: bool,
    content_length: Option<u64>,
) -> Option<SelectedEncoding> {
    if br_q <= 0.0 && gzip_q <= 0.0 {
        return None;
    }
    // For very large WASM files (> 4 MiB), prefer fast gzip when equal/available to keep CPU low.
    if is_wasm
        && content_length.is_some_and(|n| n > LARGE_WASM_THRESHOLD_BYTES)
        && gzip_q > 0.0
        && (gzip_q >= br_q || br_q > 0.0)
    {
        return Some(SelectedEncoding::Gzip);
    }
    if br_q >= gzip_q && br_q > 0.0 {
        Some(SelectedEncoding::Brotli)
    } else if gzip_q > 0.0 {
        Some(SelectedEncoding::Gzip)
    } else {
        None
    }
}

fn is_compressible_content_type(content_type: &str) -> (bool, bool) {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if mime == "application/wasm" {
        return (true, true);
    }
    let compressible = mime.starts_with("text/")
        || matches!(
            mime.as_str(),
            "application/javascript"
                | "application/ecmascript"
                | "application/x-javascript"
                | "application/json"
                | "application/manifest+json"
                | "application/problem+json"
                | "application/xml"
                | "application/xhtml+xml"
                | "image/svg+xml"
        );
    (compressible, false)
}

fn append_vary_accept_encoding(headers: &mut http::HeaderMap) {
    let already_present = headers
        .get_all(header::VARY)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|t| {
            let trimmed = t.trim();
            trimmed.eq_ignore_ascii_case("accept-encoding") || trimmed == "*"
        });
    if !already_present {
        headers.append(header::VARY, HeaderValue::from_static("accept-encoding"));
    }
}

fn weaken_etag_header(headers: &mut http::HeaderMap) {
    if let Some(etag_val) = headers.get(header::ETAG).and_then(|v| v.to_str().ok()) {
        let trimmed = etag_val.trim();
        if !trimmed.starts_with("W/")
            && !trimmed.is_empty()
            && let Ok(weak) = HeaderValue::from_str(&format!("W/{trimmed}"))
        {
            headers.insert(header::ETAG, weak);
        }
    }
}

fn compress_bytes_sync(
    input: &[u8],
    encoding: SelectedEncoding,
    is_wasm: bool,
) -> std::io::Result<Vec<u8>> {
    match encoding {
        SelectedEncoding::Gzip => {
            let level = if is_wasm {
                Compression::fast()
            } else {
                Compression::default()
            };
            let mut encoder = GzEncoder::new(Vec::new(), level);
            encoder.write_all(input)?;
            encoder.finish()
        }
        SelectedEncoding::Brotli => {
            let quality = if is_wasm { 3 } else { 4 };
            let mut out = Vec::new();
            {
                let mut writer = brotli::CompressorWriter::new(&mut out, 4096, quality, 20);
                writer.write_all(input)?;
            }
            Ok(out)
        }
    }
}

struct ChannelWriter {
    tx: mpsc::Sender<Result<Bytes, std::io::Error>>,
    buf: Vec<u8>,
}

impl ChannelWriter {
    fn new(tx: mpsc::Sender<Result<Bytes, std::io::Error>>) -> Self {
        Self {
            tx,
            buf: Vec::with_capacity(16 * 1024),
        }
    }

    fn flush_buf(&mut self) -> std::io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let chunk = Bytes::copy_from_slice(&self.buf);
        self.buf.clear();
        self.tx
            .blocking_send(Ok(chunk))
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::BrokenPipe))
    }
}

impl Write for ChannelWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(data);
        if self.buf.len() >= 16 * 1024 {
            self.flush_buf()?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.flush_buf()
    }
}

fn spawn_streaming_compression(body: Body, encoding: SelectedEncoding, is_wasm: bool) -> Body {
    let (in_tx, mut in_rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(4);
    let (out_tx, out_rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(4);

    // Pump async body chunks into a bounded channel consumed by the blocking compressor.
    tokio::spawn(async move {
        let mut stream = body.into_data_stream();
        while let Some(item) = futures_util::StreamExt::next(&mut stream).await {
            let mapped = item.map_err(std::io::Error::other);
            if in_tx.send(mapped).await.is_err() {
                break;
            }
        }
    });

    tokio::task::spawn_blocking(move || {
        let writer = ChannelWriter::new(out_tx.clone());
        let result = match encoding {
            SelectedEncoding::Gzip => {
                let level = if is_wasm {
                    Compression::fast()
                } else {
                    Compression::default()
                };
                let mut encoder = GzEncoder::new(writer, level);
                loop {
                    match in_rx.blocking_recv() {
                        Some(Ok(chunk)) => {
                            if let Err(e) = encoder.write_all(&chunk) {
                                break Err(e);
                            }
                        }
                        Some(Err(e)) => break Err(e),
                        None => break encoder.finish().and_then(|mut w| w.flush()),
                    }
                }
            }
            SelectedEncoding::Brotli => {
                let quality = if is_wasm { 3 } else { 4 };
                let mut encoder = brotli::CompressorWriter::new(writer, 16 * 1024, quality, 20);
                let mut loop_err: Option<std::io::Error> = None;
                while let Some(item) = in_rx.blocking_recv() {
                    match item {
                        Ok(chunk) => {
                            if let Err(e) = encoder.write_all(&chunk) {
                                loop_err = Some(e);
                                break;
                            }
                        }
                        Err(e) => {
                            loop_err = Some(e);
                            break;
                        }
                    }
                }
                match loop_err {
                    Some(e) => Err(e),
                    None => {
                        let res = encoder.flush();
                        let inner = encoder.into_inner();
                        let _ = res;
                        let mut inner = inner;
                        inner.flush()
                    }
                }
            }
        };

        if let Err(e) = result
            && e.kind() != std::io::ErrorKind::BrokenPipe
        {
            let _ = out_tx.blocking_send(Err(e));
        }
    });

    let byte_stream = stream::unfold(out_rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    Body::from_stream(byte_stream)
}

async fn compression_middleware(req: Request, next: Next) -> Response {
    let is_get = req.method() == Method::GET;
    let is_head = req.method() == Method::HEAD;
    if !is_get && !is_head {
        return next.run(req).await;
    }

    let has_range = req.headers().contains_key(header::RANGE);
    let (br_q, gzip_q) = parse_accept_encoding(req.headers());
    let resp = next.run(req).await;

    let status = resp.status();
    if status == StatusCode::PARTIAL_CONTENT
        || status == StatusCode::NOT_MODIFIED
        || status == StatusCode::NO_CONTENT
        || status == StatusCode::SWITCHING_PROTOCOLS
        || status.is_redirection()
    {
        return resp;
    }

    if resp.headers().contains_key(header::CONTENT_ENCODING) {
        return resp;
    }

    let content_type = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let (compressible, is_wasm) = is_compressible_content_type(content_type);
    if !compressible {
        return resp;
    }

    let (mut parts, body) = resp.into_parts();
    append_vary_accept_encoding(&mut parts.headers);

    if has_range || is_head {
        return Response::from_parts(parts, body);
    }

    let content_length = parts
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());

    if content_length.is_some_and(|n| n < MIN_COMPRESS_BYTES) {
        return Response::from_parts(parts, body);
    }

    let Some(encoding) = pick_encoding(br_q, gzip_q, is_wasm, content_length) else {
        return Response::from_parts(parts, body);
    };

    if content_length.is_some_and(|n| n <= INLINE_COMPRESS_MAX_BYTES) {
        let Ok(collected) = body.collect().await else {
            return Response::from_parts(parts, Body::empty());
        };
        let raw = collected.to_bytes();
        if (raw.len() as u64) < MIN_COMPRESS_BYTES {
            return Response::from_parts(parts, Body::from(raw));
        }
        match compress_bytes_sync(&raw, encoding, is_wasm) {
            Ok(compressed) if compressed.len() < raw.len() => {
                parts
                    .headers
                    .insert(header::CONTENT_ENCODING, encoding.header_value());
                if let Ok(len_val) = HeaderValue::from_str(&compressed.len().to_string()) {
                    parts.headers.insert(header::CONTENT_LENGTH, len_val);
                }
                weaken_etag_header(&mut parts.headers);
                return Response::from_parts(parts, Body::from(compressed));
            }
            _ => return Response::from_parts(parts, Body::from(raw)),
        }
    }

    parts
        .headers
        .insert(header::CONTENT_ENCODING, encoding.header_value());
    parts.headers.remove(header::CONTENT_LENGTH);
    weaken_etag_header(&mut parts.headers);
    let stream_body = spawn_streaming_compression(body, encoding, is_wasm);
    Response::from_parts(parts, stream_body)
}

// ============================================================================
// Router Builder
// ============================================================================

pub fn build_app(state: AppState) -> Router {
    // Allow streaming multipart up to max_upload_bytes + 4 MiB framing margin
    let body_limit = (state.config().max_upload_bytes as usize).saturating_add(4 * 1024 * 1024);

    Router::new()
        .route("/api/health", get(health_handler))
        .route("/api/ready", get(ready_handler))
        .merge(routes::api_router())
        .fallback(spa_fallback)
        .layer(DefaultBodyLimit::max(body_limit))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            download_rate_limit_middleware,
        ))
        .layer(middleware::from_fn(compression_middleware))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            request_timeout_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            origin_check_middleware,
        ))
        .layer(middleware::from_fn(security_headers_middleware))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            request_id_and_access_log_middleware,
        ))
        .with_state(state)
}

pub fn server_ready() -> bool {
    true
}

// ============================================================================
// Unified Gracefully-Stoppable Background Task Scheduler
// ============================================================================

/// Coordinates periodic background tasks (session flush/cleanup, rate-limiter pruning,
/// and hooks for CAS garbage collection and stale room cleanup) with graceful shutdown.
pub struct MaintenanceScheduler {
    state: AppState,
    cancel: CancellationToken,
    handles: Vec<(&'static str, JoinHandle<()>)>,
}

impl MaintenanceScheduler {
    pub fn new(state: AppState) -> Self {
        Self {
            state,
            cancel: CancellationToken::new(),
            handles: Vec::new(),
        }
    }

    pub fn token(&self) -> CancellationToken {
        self.cancel.clone()
    }

    /// Registers a periodic background job that stops promptly when shutdown begins.
    ///
    /// Example for GC / room cleanup integration:
    /// `scheduler.spawn_periodic("asset_gc", Duration::from_secs(3600), Duration::from_secs(60), |s| async move { ... });`
    pub fn spawn_periodic<F, Fut>(
        &mut self,
        name: &'static str,
        interval: Duration,
        initial_delay: Duration,
        task: F,
    ) where
        F: Fn(AppState) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = anyhow::Result<()>> + Send + 'static,
    {
        let state = self.state.clone();
        let cancel = self.cancel.clone();
        let handle = tokio::spawn(async move {
            if !initial_delay.is_zero() {
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(initial_delay) => {}
                }
            }
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => {
                        tracing::debug!(job = name, "background job received shutdown signal");
                        break;
                    }
                    _ = ticker.tick() => {
                        if let Err(err) = task(state.clone()).await {
                            tracing::warn!(job = name, error = %err, "background maintenance job failed");
                        }
                    }
                }
            }
        });
        self.handles.push((name, handle));
    }

    /// Cancels all scheduled jobs, waits for them to finish (bounded by timeout),
    /// and executes one final session activity flush logging any errors.
    pub async fn shutdown(self) {
        self.cancel.cancel();
        for (name, handle) in self.handles {
            match tokio::time::timeout(Duration::from_secs(10), handle).await {
                Ok(Ok(())) => tracing::debug!(job = name, "background job stopped cleanly"),
                Ok(Err(err)) => {
                    tracing::error!(job = name, error = %err, "background job panicked during shutdown");
                }
                Err(_) => {
                    tracing::warn!(job = name, "timed out waiting for background job to stop");
                }
            }
        }

        match auth::flush_dirty_sessions(&self.state).await {
            Ok(count) if count > 0 => {
                tracing::info!(count, "flushed dirty sessions during shutdown");
            }
            Ok(_) => {}
            Err(err) => {
                tracing::error!(error = %err, "failed to flush dirty sessions during shutdown");
            }
        }
    }
}

/// Spawns the default platform maintenance jobs inside a single gracefully-stoppable scheduler.
pub fn spawn_background_tasks(state: AppState) -> MaintenanceScheduler {
    let mut scheduler = MaintenanceScheduler::new(state);

    scheduler.spawn_periodic(
        "session_flush",
        Duration::from_secs(300),
        Duration::from_secs(300),
        |s| async move {
            auth::flush_dirty_sessions(&s)
                .await
                .map(|_| ())
                .map_err(|e| anyhow::anyhow!(e.to_string()))
        },
    );

    scheduler.spawn_periodic(
        "session_cleanup",
        Duration::from_secs(300),
        Duration::from_secs(300),
        |s| async move {
            auth::cleanup_expired_sessions(&s)
                .await
                .map(|_| ())
                .map_err(|e| anyhow::anyhow!(e.to_string()))
        },
    );

    scheduler.spawn_periodic(
        "rate_limiter_prune",
        Duration::from_secs(300),
        Duration::from_secs(300),
        |s| async move {
            let idle = Duration::from_secs(600);
            s.inner.auth_limiter.prune_idle(idle);
            s.inner.upload_limiter.prune_idle(idle);
            s.inner.download_limiter.prune_idle(idle);
            s.inner.save_limiter.prune_idle(idle);
            Ok(())
        },
    );

    scheduler.spawn_periodic(
        "room_maintenance",
        routes::rooms::ROOM_SWEEP_INTERVAL,
        routes::rooms::ROOM_SWEEP_INTERVAL,
        |s| async move {
            routes::rooms::close_host_offline_rooms(&s)
                .await
                .map(|_| ())
                .map_err(|e| anyhow::anyhow!(e.to_string()))
        },
    );

    scheduler.spawn_periodic(
        "asset_gc",
        pa_storage::DEFAULT_GC_GRACE_PERIOD,
        pa_storage::DEFAULT_GC_GRACE_PERIOD,
        |s| async move {
            let report = pa_storage::gc::run_gc(
                s.pool(),
                s.blob_store().as_ref(),
                &pa_storage::GcOptions::default(),
            )
            .await
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
            if report.deleted_db_assets > 0
                || report.deleted_orphan_cas_files > 0
                || report.deleted_temp_files > 0
                || !report.errors.is_empty()
            {
                tracing::info!(?report, "scheduled asset GC completed");
            }
            Ok(())
        },
    );

    let backfill_pool = scheduler.state.pool().clone();
    let backfill_cancel = scheduler.cancel.clone();
    let backfill_handle = tokio::spawn(async move {
        match routes::roms_list::backfill_search_text_cancellable(&backfill_pool, backfill_cancel)
            .await
        {
            Ok(updated) if updated > 0 => {
                tracing::info!(
                    count = updated,
                    "background roms.search_text pinyin backfill completed"
                );
            }
            Ok(_) => {}
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "background roms.search_text pinyin backfill stopped with error"
                );
            }
        }
    });
    scheduler
        .handles
        .push(("search_text_backfill", backfill_handle));

    scheduler
}
