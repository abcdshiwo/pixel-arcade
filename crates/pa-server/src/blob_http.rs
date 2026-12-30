use axum::body::Body;
use axum::response::Response;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use pa_storage::{BlobStore, StorageError, format_content_disposition};

use crate::error::{AppError, AppResult};

pub struct ServeBlobOptions<'a> {
    pub key: &'a str,
    pub content_type: &'a str,
    pub etag_sha256: Option<&'a str>,
    pub cache_control: &'a str,
    pub inline_filename: Option<&'a str>,
    pub attachment: bool,
    pub allow_public_cdn: bool,
    pub nosniff: bool,
    pub extra_headers: Vec<(HeaderName, String)>,
}

pub(crate) fn etag_matches(if_none_match: &str, quoted_etag: &str) -> bool {
    let trimmed = if_none_match.trim();
    if trimmed == "*" {
        return true;
    }
    trimmed.split(',').any(|candidate| {
        let c = candidate.trim().trim_start_matches("W/");
        c == quoted_etag
    })
}

pub async fn serve_blob_asset(
    blob_store: &dyn BlobStore,
    req_headers: &HeaderMap,
    opts: ServeBlobOptions<'_>,
    not_found_as_text: bool,
) -> AppResult<Response> {
    let quoted_etag = opts.etag_sha256.map(|sha| format!("\"{sha}\""));

    if let (Some(inm), Some(etag)) = (
        req_headers
            .get(header::IF_NONE_MATCH)
            .and_then(|v| v.to_str().ok()),
        quoted_etag.as_deref(),
    ) && etag_matches(inm, etag)
    {
        let mut resp = Response::new(Body::empty());
        *resp.status_mut() = StatusCode::NOT_MODIFIED;
        insert_header(resp.headers_mut(), header::ETAG, etag);
        insert_header(
            resp.headers_mut(),
            header::CACHE_CONTROL,
            opts.cache_control,
        );
        return Ok(resp);
    }

    let response_content_type = if opts.attachment {
        Some(opts.content_type)
    } else {
        None
    };
    let cc_lower = opts.cache_control.to_ascii_lowercase();
    let allow_public_cdn =
        opts.allow_public_cdn && !cc_lower.contains("private") && !cc_lower.contains("no-store");
    if let Some(redirect_url) = blob_store
        .redirect_download_url(
            opts.key,
            opts.inline_filename,
            opts.attachment,
            allow_public_cdn,
            response_content_type,
        )
        .map_err(AppError::from)?
    {
        let mut resp = Response::new(Body::empty());
        *resp.status_mut() = StatusCode::TEMPORARY_REDIRECT;
        insert_header(resp.headers_mut(), header::LOCATION, &redirect_url);
        insert_header(
            resp.headers_mut(),
            header::CACHE_CONTROL,
            opts.cache_control,
        );
        if opts.nosniff {
            insert_header(
                resp.headers_mut(),
                header::X_CONTENT_TYPE_OPTIONS,
                "nosniff",
            );
        }
        if let Some(etag) = quoted_etag.as_deref() {
            insert_header(resp.headers_mut(), header::ETAG, etag);
        }
        return Ok(resp);
    }

    let range_header = req_headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    let slice = match blob_store.open_range(opts.key, range_header).await {
        Ok(s) => s,
        Err(StorageError::NotFound(_)) if not_found_as_text => return Err(AppError::NotFoundText),
        Err(StorageError::NotFound(msg)) => {
            tracing::warn!(error = %msg, key = %opts.key, "storage object not found");
            return Err(AppError::NotFound("文件不存在".into()));
        }
        Err(e) => return Err(AppError::from(e)),
    };

    let mut resp = Response::new(Body::from_stream(slice.stream));
    *resp.status_mut() = if slice.is_partial {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };

    let headers = resp.headers_mut();
    insert_header(headers, header::CONTENT_TYPE, opts.content_type);
    insert_header(
        headers,
        header::CONTENT_LENGTH,
        &slice.content_length.to_string(),
    );
    insert_header(headers, header::ACCEPT_RANGES, "bytes");
    insert_header(headers, header::CACHE_CONTROL, opts.cache_control);

    if slice.is_partial {
        insert_header(
            headers,
            header::CONTENT_RANGE,
            &format!(
                "bytes {}-{}/{}",
                slice.start, slice.end_inclusive, slice.total_size
            ),
        );
    }
    if let Some(etag) = quoted_etag.as_deref() {
        insert_header(headers, header::ETAG, etag);
    }
    if let Some(fname) = opts.inline_filename {
        let disposition_kind = if opts.attachment {
            "attachment"
        } else {
            "inline"
        };
        let header_val = format_content_disposition(disposition_kind, fname);
        insert_header(headers, header::CONTENT_DISPOSITION, &header_val);
    }
    if opts.nosniff {
        insert_header(headers, header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    }
    for (name, val) in opts.extra_headers {
        insert_header(headers, name, &val);
    }

    Ok(resp)
}

fn insert_header(headers: &mut HeaderMap, name: HeaderName, val: &str) {
    if let Ok(hv) = HeaderValue::from_str(val) {
        headers.insert(name, hv);
    }
}
