use axum::Json;
use axum::body::Body;
use axum::response::{IntoResponse, Response};
use http::{HeaderValue, StatusCode, header};
use serde_json::{Map, Value, json};
use thiserror::Error;

pub type AppResult<T> = Result<T, AppError>;

/// Maps an HTTP status code to the unified machine-readable error code contract.
pub fn default_error_code(status: StatusCode) -> &'static str {
    match status {
        StatusCode::UNAUTHORIZED => "unauthorized",
        StatusCode::FORBIDDEN => "forbidden",
        StatusCode::NOT_FOUND => "not_found",
        StatusCode::CONFLICT => "conflict",
        StatusCode::GONE => "gone",
        StatusCode::TOO_MANY_REQUESTS => "rate_limited",
        StatusCode::PAYLOAD_TOO_LARGE => "payload_too_large",
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => "bad_request",
        StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT => "unavailable",
        _ if status.is_client_error() => "bad_request",
        _ => "internal",
    }
}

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

    #[error("{code}: {message}")]
    Coded {
        status: StatusCode,
        code: String,
        message: String,
        retry_after_secs: Option<u64>,
        /// Optional serialized JSON object whose top-level keys are merged into the error body.
        extra_json: Option<String>,
    },
}

impl AppError {
    pub fn with_code(self, code: impl Into<String>) -> Self {
        let code = code.into();
        match self {
            Self::Coded {
                status,
                message,
                retry_after_secs,
                extra_json,
                ..
            } => Self::Coded {
                status,
                code,
                message,
                retry_after_secs,
                extra_json,
            },
            Self::RateLimited { retry_after_secs } => Self::Coded {
                status: StatusCode::TOO_MANY_REQUESTS,
                code,
                message: "请求过于频繁，请稍后再试".to_string(),
                retry_after_secs: Some(retry_after_secs),
                extra_json: None,
            },
            Self::RoomPasswordRequired(message) => Self::Coded {
                status: StatusCode::UNAUTHORIZED,
                code,
                message,
                retry_after_secs: None,
                extra_json: Some(json!({ "needsPassword": true }).to_string()),
            },
            Self::Internal(internal_msg) => {
                tracing::error!(error = %internal_msg, code = %code, "internal server error");
                Self::Coded {
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                    code,
                    message: "服务器内部错误".to_string(),
                    retry_after_secs: None,
                    extra_json: None,
                }
            }
            Self::RangeNotSatisfiable { total_size } => Self::RangeNotSatisfiable { total_size },
            Self::NotFoundText => Self::NotFoundText,
            other => {
                let status = other.status_code();
                let message = match other {
                    Self::BadRequest(m)
                    | Self::Unauthorized(m)
                    | Self::Forbidden(m)
                    | Self::NotFound(m)
                    | Self::Conflict(m)
                    | Self::Gone(m)
                    | Self::PayloadTooLarge(m)
                    | Self::ServiceUnavailable(m) => m,
                    _ => unreachable!(),
                };
                Self::Coded {
                    status,
                    code,
                    message,
                    retry_after_secs: None,
                    extra_json: None,
                }
            }
        }
    }

    pub fn coded(status: StatusCode, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Coded {
            status,
            code: code.into(),
            message: message.into(),
            retry_after_secs: None,
            extra_json: None,
        }
    }

    pub fn coded_with_extra(
        status: StatusCode,
        code: impl Into<String>,
        message: impl Into<String>,
        extra: Value,
    ) -> Self {
        let extra_json = extra.is_object().then(|| extra.to_string());
        Self::Coded {
            status,
            code: code.into(),
            message: message.into(),
            retry_after_secs: None,
            extra_json,
        }
    }

    pub fn bad_request_coded(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::coded(StatusCode::BAD_REQUEST, code, message)
    }

    pub fn forbidden_coded(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::coded(StatusCode::FORBIDDEN, code, message)
    }

    pub fn not_found_coded(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::coded(StatusCode::NOT_FOUND, code, message)
    }

    pub fn conflict_coded(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::coded(StatusCode::CONFLICT, code, message)
    }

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
            Self::Coded { status, .. } => *status,
        }
    }

    pub fn code(&self) -> &str {
        match self {
            Self::Coded { code, .. } => code.as_str(),
            other => default_error_code(other.status_code()),
        }
    }
}

fn json_error_response(
    status: StatusCode,
    message: &str,
    code: &str,
    extra: Option<Map<String, Value>>,
) -> Response {
    let mut obj = Map::new();
    obj.insert("error".to_string(), Value::String(message.to_string()));
    obj.insert("code".to_string(), Value::String(code.to_string()));
    if let Some(extra_map) = extra {
        for (k, v) in extra_map {
            if k != "error" && k != "code" {
                obj.insert(k, v);
            }
        }
    }
    (status, Json(Value::Object(obj))).into_response()
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        match self {
            Self::BadRequest(msg) => {
                json_error_response(StatusCode::BAD_REQUEST, &msg, "bad_request", None)
            }
            Self::Unauthorized(msg) => {
                json_error_response(StatusCode::UNAUTHORIZED, &msg, "unauthorized", None)
            }
            Self::RoomPasswordRequired(msg) => {
                let mut extra = Map::new();
                extra.insert("needsPassword".to_string(), Value::Bool(true));
                json_error_response(StatusCode::UNAUTHORIZED, &msg, "unauthorized", Some(extra))
            }
            Self::Forbidden(msg) => {
                json_error_response(StatusCode::FORBIDDEN, &msg, "forbidden", None)
            }
            Self::NotFound(msg) => {
                json_error_response(StatusCode::NOT_FOUND, &msg, "not_found", None)
            }
            Self::NotFoundText => (StatusCode::NOT_FOUND, "not found").into_response(),
            Self::Conflict(msg) => {
                json_error_response(StatusCode::CONFLICT, &msg, "conflict", None)
            }
            Self::Gone(msg) => json_error_response(StatusCode::GONE, &msg, "gone", None),
            Self::PayloadTooLarge(msg) => json_error_response(
                StatusCode::PAYLOAD_TOO_LARGE,
                &msg,
                "payload_too_large",
                None,
            ),
            Self::RangeNotSatisfiable { total_size } => {
                let mut resp = Response::new(Body::empty());
                *resp.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
                if let Ok(val) = HeaderValue::from_str(&format!("bytes */{total_size}")) {
                    resp.headers_mut().insert(header::CONTENT_RANGE, val);
                }
                resp
            }
            Self::RateLimited { retry_after_secs } => {
                let mut resp = json_error_response(
                    StatusCode::TOO_MANY_REQUESTS,
                    "请求过于频繁，请稍后再试",
                    "rate_limited",
                    None,
                );
                if let Ok(val) = HeaderValue::from_str(&retry_after_secs.to_string()) {
                    resp.headers_mut().insert(header::RETRY_AFTER, val);
                }
                resp
            }
            Self::ServiceUnavailable(msg) => {
                json_error_response(StatusCode::SERVICE_UNAVAILABLE, &msg, "unavailable", None)
            }
            Self::Internal(internal_msg) => {
                tracing::error!(error = %internal_msg, "internal server error");
                json_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "服务器内部错误",
                    "internal",
                    None,
                )
            }
            Self::Coded {
                status,
                code,
                message,
                retry_after_secs,
                extra_json,
            } => {
                let extra = extra_json
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    .and_then(|v| match v {
                        Value::Object(map) => Some(map),
                        _ => None,
                    });
                let mut resp = json_error_response(status, &message, &code, extra);
                if let Some(secs) = retry_after_secs
                    && let Ok(val) = HeaderValue::from_str(&secs.to_string())
                {
                    resp.headers_mut().insert(header::RETRY_AFTER, val);
                }
                resp
            }
        }
    }
}

impl From<pa_core::CoreError> for AppError {
    fn from(err: pa_core::CoreError) -> Self {
        match err {
            pa_core::CoreError::Validation(msg) => {
                if msg.is_ascii() {
                    tracing::warn!(error = %msg, "core validation error");
                    Self::BadRequest("请求参数不合法".to_string())
                } else {
                    Self::BadRequest(msg)
                }
            }
            pa_core::CoreError::InvalidUtf8 => {
                Self::BadRequest("请求内容不是有效的 UTF-8 编码".to_string())
            }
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
    async fn standard_json_error_variants_include_default_codes() {
        let cases = vec![
            (
                AppError::BadRequest("格式不正确".into()),
                StatusCode::BAD_REQUEST,
                "格式不正确",
                "bad_request",
            ),
            (
                AppError::Unauthorized("请先登录".into()),
                StatusCode::UNAUTHORIZED,
                "请先登录",
                "unauthorized",
            ),
            (
                AppError::Forbidden("无权操作".into()),
                StatusCode::FORBIDDEN,
                "无权操作",
                "forbidden",
            ),
            (
                AppError::NotFound("不存在".into()),
                StatusCode::NOT_FOUND,
                "不存在",
                "not_found",
            ),
            (
                AppError::Conflict("用户名已被占用".into()),
                StatusCode::CONFLICT,
                "用户名已被占用",
                "conflict",
            ),
            (
                AppError::Gone("房间已关闭".into()),
                StatusCode::GONE,
                "房间已关闭",
                "gone",
            ),
            (
                AppError::PayloadTooLarge("文件过大".into()),
                StatusCode::PAYLOAD_TOO_LARGE,
                "文件过大",
                "payload_too_large",
            ),
            (
                AppError::ServiceUnavailable("维护中".into()),
                StatusCode::SERVICE_UNAVAILABLE,
                "维护中",
                "unavailable",
            ),
        ];

        for (err, expected_status, expected_msg, expected_code) in cases {
            assert_eq!(err.status_code(), expected_status);
            assert_eq!(err.code(), expected_code);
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
            assert_eq!(
                body,
                json!({ "error": expected_msg, "code": expected_code })
            );
        }
    }

    #[tokio::test]
    async fn room_password_required_includes_needs_password_and_code() {
        let (status, _, body) =
            into_json(AppError::RoomPasswordRequired("需要房间密码".into())).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            body,
            json!({
                "error": "需要房间密码",
                "code": "unauthorized",
                "needsPassword": true
            })
        );
    }

    #[tokio::test]
    async fn coded_and_with_code_preserve_custom_code_and_extra_fields() {
        let err = AppError::coded_with_extra(
            StatusCode::CONFLICT,
            "rom_exists",
            "同名游戏已存在",
            json!({ "existing": { "id": 7, "title": "Mario" } }),
        );
        assert_eq!(err.code(), "rom_exists");
        let (status, _, body) = into_json(err).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            body,
            json!({
                "error": "同名游戏已存在",
                "code": "rom_exists",
                "existing": { "id": 7, "title": "Mario" }
            })
        );

        let limited = AppError::RateLimited {
            retry_after_secs: 5,
        }
        .with_code("custom_limit");
        let (status, headers, body) = into_json(limited).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            headers.get(header::RETRY_AFTER).unwrap().to_str().unwrap(),
            "5"
        );
        assert_eq!(
            body,
            json!({ "error": "请求过于频繁，请稍后再试", "code": "custom_limit" })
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
    async fn rate_limited_sets_retry_after_and_code() {
        let (status, headers, body) = into_json(AppError::RateLimited {
            retry_after_secs: 12,
        })
        .await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            headers.get(header::RETRY_AFTER).unwrap().to_str().unwrap(),
            "12"
        );
        assert_eq!(
            body,
            json!({ "error": "请求过于频繁，请稍后再试", "code": "rate_limited" })
        );
    }

    #[tokio::test]
    async fn internal_error_masks_sensitive_details() {
        let (status, _, body) =
            into_json(AppError::Internal("pg connection reset by 10.0.0.5".into())).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            body,
            json!({ "error": "服务器内部错误", "code": "internal" })
        );
    }
}
