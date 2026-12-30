use axum::Json;
use axum::body::Body;
use axum::response::{IntoResponse, Response};
use http::{HeaderValue, StatusCode, header};
use serde_json::json;
use thiserror::Error;

pub type AppResult<T> = Result<T, AppError>;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AppError {
    #[error("bad request: {0}")]
    BadRequest(String),

    #[error("unauthorized: {0}")]
    Unauthorized(String),

    #[error("room password required: {0}")]
    RoomPasswordRequired(String),

    #[error("forbidden: {0}")]
    Forbidden(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("not found")]
    NotFoundText,

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("gone: {0}")]
    Gone(String),

    #[error("payload too large: {0}")]
    PayloadTooLarge(String),

    #[error("range not satisfiable (total size: {total_size})")]
    RangeNotSatisfiable { total_size: u64 },

    #[error("rate limited (retry after {retry_after_secs}s)")]
    RateLimited { retry_after_secs: u64 },

    #[error("service unavailable: {0}")]
    ServiceUnavailable(String),

    #[error("internal error: {0}")]
    Internal(String),
}

impl AppError {
    pub fn status_code(&self) -> StatusCode {
        match self {
            Self::BadRequest(_) => StatusCode::BAD_REQUEST,
            Self::Unauthorized(_) | Self::RoomPasswordRequired(_) => StatusCode::UNAUTHORIZED,
            Self::Forbidden(_) => StatusCode::FORBIDDEN,
            Self::NotFound(_) | Self::NotFoundText => StatusCode::NOT_FOUND,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::Gone(_) => StatusCode::GONE,
            Self::PayloadTooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
            Self::RangeNotSatisfiable { .. } => StatusCode::RANGE_NOT_SATISFIABLE,
            Self::RateLimited { .. } => StatusCode::TOO_MANY_REQUESTS,
            Self::ServiceUnavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        match self {
            Self::BadRequest(msg) => {
                (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))).into_response()
            }
            Self::Unauthorized(msg) => {
                (StatusCode::UNAUTHORIZED, Json(json!({ "error": msg }))).into_response()
            }
            Self::RoomPasswordRequired(msg) => (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": msg, "needsPassword": true })),
            )
                .into_response(),
            Self::Forbidden(msg) => {
                (StatusCode::FORBIDDEN, Json(json!({ "error": msg }))).into_response()
            }
            Self::NotFound(msg) => {
                (StatusCode::NOT_FOUND, Json(json!({ "error": msg }))).into_response()
            }
            Self::NotFoundText => (StatusCode::NOT_FOUND, "not found").into_response(),
            Self::Conflict(msg) => {
                (StatusCode::CONFLICT, Json(json!({ "error": msg }))).into_response()
            }
            Self::Gone(msg) => (StatusCode::GONE, Json(json!({ "error": msg }))).into_response(),
            Self::PayloadTooLarge(msg) => {
                (StatusCode::PAYLOAD_TOO_LARGE, Json(json!({ "error": msg }))).into_response()
            }
            Self::RangeNotSatisfiable { total_size } => {
                let mut resp = Response::new(Body::empty());
                *resp.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
                if let Ok(val) = HeaderValue::from_str(&format!("bytes */{total_size}")) {
                    resp.headers_mut().insert(header::CONTENT_RANGE, val);
                }
                resp
            }
            Self::RateLimited { retry_after_secs } => {
                let mut resp = (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(json!({ "error": "请求过于频繁，请稍后再试" })),
                )
                    .into_response();
                if let Ok(val) = HeaderValue::from_str(&retry_after_secs.to_string()) {
                    resp.headers_mut().insert(header::RETRY_AFTER, val);
                }
                resp
            }
            Self::ServiceUnavailable(msg) => (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": msg })),
            )
                .into_response(),
            Self::Internal(internal_msg) => {
                tracing::error!(error = %internal_msg, "internal server error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": "服务器内部错误" })),
                )
                    .into_response()
            }
        }
    }
}

impl From<pa_core::CoreError> for AppError {
    fn from(err: pa_core::CoreError) -> Self {
        match err {
            pa_core::CoreError::Validation(msg) => Self::BadRequest(msg),
            pa_core::CoreError::InvalidUtf8 => Self::BadRequest("invalid UTF-8".to_string()),
        }
    }
}

impl From<std::io::Error> for AppError {
    fn from(err: std::io::Error) -> Self {
        Self::Internal(format!("I/O error: {err}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;
    use serde_json::Value;

    async fn into_parts(err: AppError) -> (StatusCode, http::HeaderMap, Vec<u8>) {
        let resp = err.into_response();
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec();
        (status, headers, bytes)
    }

    async fn into_json(err: AppError) -> (StatusCode, http::HeaderMap, Value) {
        let (status, headers, bytes) = into_parts(err).await;
        let val: Value = serde_json::from_slice(&bytes).unwrap();
        (status, headers, val)
    }

    #[tokio::test]
    async fn standard_json_error_variants_match_contract() {
        let cases = vec![
            (
                AppError::BadRequest("格式不正确".into()),
                StatusCode::BAD_REQUEST,
                "格式不正确",
            ),
            (
                AppError::Unauthorized("unauthorized".into()),
                StatusCode::UNAUTHORIZED,
                "unauthorized",
            ),
            (
                AppError::Forbidden("forbidden".into()),
                StatusCode::FORBIDDEN,
                "forbidden",
            ),
            (
                AppError::NotFound("不存在".into()),
                StatusCode::NOT_FOUND,
                "不存在",
            ),
            (
                AppError::Conflict("用户名已被占用".into()),
                StatusCode::CONFLICT,
                "用户名已被占用",
            ),
            (
                AppError::Gone("房间已关闭".into()),
                StatusCode::GONE,
                "房间已关闭",
            ),
            (
                AppError::PayloadTooLarge("文件过大".into()),
                StatusCode::PAYLOAD_TOO_LARGE,
                "文件过大",
            ),
            (
                AppError::ServiceUnavailable("维护中".into()),
                StatusCode::SERVICE_UNAVAILABLE,
                "维护中",
            ),
        ];

        for (err, expected_status, expected_msg) in cases {
            assert_eq!(err.status_code(), expected_status);
            let (status, headers, body) = into_json(err).await;
            assert_eq!(status, expected_status);
            assert!(
                headers
                    .get(header::CONTENT_TYPE)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .starts_with("application/json")
            );
            assert_eq!(body, json!({ "error": expected_msg }));
        }
    }

    #[tokio::test]
    async fn room_password_required_includes_needs_password_flag() {
        let (status, _, body) =
            into_json(AppError::RoomPasswordRequired("需要房间密码".into())).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            body,
            json!({
                "error": "需要房间密码",
                "needsPassword": true
            })
        );
    }

    #[tokio::test]
    async fn not_found_text_emits_plain_text_body() {
        let (status, headers, bytes) = into_parts(AppError::NotFoundText).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(
            headers
                .get(header::CONTENT_TYPE)
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("text/plain")
        );
        assert_eq!(bytes, b"not found");
    }

    #[tokio::test]
    async fn range_not_satisfiable_sets_content_range_header() {
        let (status, headers, bytes) =
            into_parts(AppError::RangeNotSatisfiable { total_size: 65_536 }).await;
        assert_eq!(status, StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(
            headers
                .get(header::CONTENT_RANGE)
                .unwrap()
                .to_str()
                .unwrap(),
            "bytes */65536"
        );
        assert!(bytes.is_empty());
    }

    #[tokio::test]
    async fn rate_limited_sets_retry_after_and_localized_message() {
        let (status, headers, body) = into_json(AppError::RateLimited {
            retry_after_secs: 12,
        })
        .await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            headers.get(header::RETRY_AFTER).unwrap().to_str().unwrap(),
            "12"
        );
        assert_eq!(body, json!({ "error": "请求过于频繁，请稍后再试" }));
    }

    #[tokio::test]
    async fn internal_error_masks_sensitive_details() {
        let (status, _, body) =
            into_json(AppError::Internal("pg connection reset by 10.0.0.5".into())).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body, json!({ "error": "服务器内部错误" }));
    }
}
