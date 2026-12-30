use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use url::Url;

use crate::error::StorageError;

type HmacSha256 = Hmac<Sha256>;

/// SHA-256 hex digest of an empty byte slice (`""`).
pub const EMPTY_PAYLOAD_SHA256: &str =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// S3 SigV4 sentinel payload digest used for presigned browser URLs.
pub const UNSIGNED_PAYLOAD: &str = "UNSIGNED-PAYLOAD";

#[derive(Debug, Clone)]
pub struct S3Config {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub access_key: String,
    pub secret_key: String,
    pub public_base_url: Option<String>,
    pub presign_ttl_secs: u64,
    pub force_path_style: bool,
}

#[derive(Debug, Clone)]
pub struct SignedS3Request {
    pub url: Url,
    pub host_header: String,
    pub headers: Vec<(String, String)>,
}

/// Encodes URI bytes according to AWS Signature Version 4 specification (RFC 3986 unreserved
/// characters kept raw; everything else `%XX` uppercase hexadecimal).
pub fn aws_uri_encode(input: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        let is_unreserved =
            matches!(b, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~');
        if is_unreserved || (!encode_slash && b == b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn hmac_sha256(key: &[u8], data: &[u8]) -> Result<[u8; 32], StorageError> {
    let mut mac = HmacSha256::new_from_slice(key)
        .map_err(|e| StorageError::Crypto(format!("HMAC-SHA256 key error: {e}")))?;
    mac.update(data);
    Ok(mac.finalize().into_bytes().into())
}

pub fn derive_sigv4_signing_key(
    secret_key: &str,
    date_stamp: &str,
    region: &str,
    service: &str,
) -> Result<[u8; 32], StorageError> {
    let mut k_secret = Vec::with_capacity(4 + secret_key.len());
    k_secret.extend_from_slice(b"AWS4");
    k_secret.extend_from_slice(secret_key.as_bytes());

    let k_date = hmac_sha256(&k_secret, date_stamp.as_bytes())?;
    let k_region = hmac_sha256(&k_date, region.as_bytes())?;
    let k_service = hmac_sha256(&k_region, service.as_bytes())?;
    hmac_sha256(&k_service, b"aws4_request")
}

fn sha256_hex_str(data: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data.as_bytes());
    hex::encode(hasher.finalize())
}

fn sanitize_disposition_leaf(filename: &str) -> String {
    let leaf = filename
        .replace('\\', "/")
        .rsplit('/')
        .next()
        .unwrap_or("download")
        .trim()
        .chars()
        .filter(|&c| (c as u32) > 0x1f && (c as u32) != 0x7f)
        .collect::<String>();
    if leaf.is_empty() {
        "download".to_string()
    } else {
        leaf
    }
}

fn ascii_fallback_filename(leaf: &str) -> String {
    let out: String = leaf
        .chars()
        .map(|c| {
            if c.is_ascii() && !matches!(c, '"' | '\\' | ';' | '%') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.trim_matches('_').is_empty() {
        "download".to_string()
    } else {
        out
    }
}

fn encode_rfc5987_value(input: &str) -> String {
    // attr-char per RFC 5987 / RFC 8187
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        let is_attr_char = matches!(
            b,
            b'A'..=b'Z'
                | b'a'..=b'z'
                | b'0'..=b'9'
                | b'!'
                | b'#'
                | b'$'
                | b'&'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        );
        if is_attr_char {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Formats a safe RFC 6266 + RFC 5987 `Content-Disposition` header value with both an ASCII
/// fallback `filename` and UTF-8 `filename*`.
pub fn format_content_disposition(disposition: &str, filename: &str) -> String {
    let kind = if disposition.eq_ignore_ascii_case("inline") {
        "inline"
    } else {
        "attachment"
    };
    let leaf = sanitize_disposition_leaf(filename);
    let fallback = ascii_fallback_filename(&leaf);
    let encoded = encode_rfc5987_value(&leaf);
    format!("{kind}; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}

impl S3Config {
    pub fn validate(&self) -> Result<(), StorageError> {
        if self.endpoint.trim().is_empty() {
            return Err(StorageError::Validation(
                "S3_ENDPOINT must be non-empty".into(),
            ));
        }
        let parsed = Url::parse(self.endpoint.trim())
            .map_err(|e| StorageError::Validation(format!("invalid S3_ENDPOINT URL: {e}")))?;
        if parsed.scheme() != "http" && parsed.scheme() != "https" {
            return Err(StorageError::Validation(
                "S3_ENDPOINT must use http or https scheme".into(),
            ));
        }
        if parsed.host_str().is_none() {
            return Err(StorageError::Validation(
                "S3_ENDPOINT must include a valid host".into(),
            ));
        }
        if self.bucket.trim().is_empty() {
            return Err(StorageError::Validation(
                "S3_BUCKET must be non-empty".into(),
            ));
        }
        if self.access_key.trim().is_empty() {
            return Err(StorageError::Validation(
                "S3_ACCESS_KEY must be non-empty".into(),
            ));
        }
        if self.secret_key.trim().is_empty() {
            return Err(StorageError::Validation(
                "S3_SECRET_KEY must be non-empty".into(),
            ));
        }
        Ok(())
    }

    pub fn effective_region(&self) -> &str {
        let trimmed = self.region.trim();
        if trimmed.is_empty() { "auto" } else { trimmed }
    }

    pub fn effective_public_base_url(&self) -> Option<&str> {
        self.public_base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Resolves `(url, host_header, canonical_uri)` for an object key.
    pub fn object_url(&self, key: &str) -> Result<(Url, String, String), StorageError> {
        let endpoint_url = Url::parse(self.endpoint.trim())
            .map_err(|e| StorageError::Validation(format!("invalid S3_ENDPOINT URL: {e}")))?;
        let base_host = endpoint_url
            .host_str()
            .ok_or_else(|| StorageError::Validation("S3_ENDPOINT missing host".into()))?;

        let base_segments: Vec<String> = endpoint_url
            .path()
            .split('/')
            .filter(|seg| !seg.is_empty())
            .map(|seg| aws_uri_encode(seg, true))
            .collect();

        let key_segments: Vec<String> = key
            .split('/')
            .filter(|seg| !seg.is_empty())
            .map(|seg| aws_uri_encode(seg, true))
            .collect();

        let (host_name, all_segments) = if self.force_path_style {
            let mut segs = base_segments;
            segs.push(aws_uri_encode(self.bucket.trim(), true));
            segs.extend(key_segments);
            (base_host.to_string(), segs)
        } else {
            let mut segs = base_segments;
            segs.extend(key_segments);
            (format!("{}.{}", self.bucket.trim(), base_host), segs)
        };

        let host_header = match endpoint_url.port() {
            Some(port) => format!("{host_name}:{port}"),
            None => host_name,
        };

        let canonical_uri = format!("/{}", all_segments.join("/"));
        let raw_url = format!(
            "{}://{}{}",
            endpoint_url.scheme(),
            host_header,
            canonical_uri
        );
        let url = Url::parse(&raw_url)
            .map_err(|e| StorageError::Validation(format!("invalid S3 object URL: {e}")))?;

        Ok((url, host_header, canonical_uri))
    }

    /// Formats the `x-amz-copy-source` header value for an object key in the same bucket.
    pub fn copy_source_header(&self, key: &str) -> String {
        let bucket = aws_uri_encode(self.bucket.trim(), true);
        let encoded_key = key
            .split('/')
            .filter(|seg| !seg.is_empty())
            .map(|seg| aws_uri_encode(seg, true))
            .collect::<Vec<_>>()
            .join("/");
        format!("/{bucket}/{encoded_key}")
    }

    /// Signs an S3 HTTP request using AWS Signature Version 4 header authorization.
    pub fn sign_request(
        &self,
        method: &str,
        key: &str,
        payload_sha256: &str,
        extra_headers: &[(&str, &str)],
        now: DateTime<Utc>,
    ) -> Result<SignedS3Request, StorageError> {
        self.sign_request_with_query(method, key, &[], payload_sha256, extra_headers, now)
    }

    /// Signs an S3 HTTP request with query parameters using AWS Signature Version 4 header
    /// authorization (used for `ListObjectsV2` pagination, etc.).
    pub fn sign_request_with_query(
        &self,
        method: &str,
        key: &str,
        query_params: &[(&str, &str)],
        payload_sha256: &str,
        extra_headers: &[(&str, &str)],
        now: DateTime<Utc>,
    ) -> Result<SignedS3Request, StorageError> {
        let (base_url, host_header, canonical_uri) = self.object_url(key)?;
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();
        let region = self.effective_region();
        let credential_scope = format!("{date_stamp}/{region}/s3/aws4_request");

        let mut encoded_query: Vec<(String, String)> = query_params
            .iter()
            .map(|(k, v)| (aws_uri_encode(k, true), aws_uri_encode(v, true)))
            .collect();
        encoded_query.sort();
        let canonical_query = encoded_query
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");

        let url = if canonical_query.is_empty() {
            base_url
        } else {
            Url::parse(&format!("{}?{canonical_query}", base_url.as_str()))
                .map_err(|e| StorageError::Validation(format!("invalid S3 query URL: {e}")))?
        };

        let mut canonical_map: BTreeMap<String, String> = BTreeMap::new();
        canonical_map.insert("host".to_string(), host_header.clone());
        canonical_map.insert(
            "x-amz-content-sha256".to_string(),
            payload_sha256.trim().to_string(),
        );
        canonical_map.insert("x-amz-date".to_string(), amz_date.clone());

        for &(name, val) in extra_headers {
            canonical_map.insert(name.trim().to_ascii_lowercase(), val.trim().to_string());
        }

        let mut canonical_headers = String::new();
        let mut signed_header_names = Vec::with_capacity(canonical_map.len());
        for (name, val) in &canonical_map {
            canonical_headers.push_str(name);
            canonical_headers.push(':');
            canonical_headers.push_str(val);
            canonical_headers.push('\n');
            signed_header_names.push(name.as_str());
        }
        let signed_headers = signed_header_names.join(";");

        let canonical_request = format!(
            "{}\n{}\n{}\n{}\n{}\n{}",
            method.to_ascii_uppercase(),
            canonical_uri,
            canonical_query,
            canonical_headers,
            signed_headers,
            payload_sha256.trim()
        );

        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n{}\n{}\n{}",
            amz_date,
            credential_scope,
            sha256_hex_str(&canonical_request)
        );

        let signing_key = derive_sigv4_signing_key(&self.secret_key, &date_stamp, region, "s3")?;
        let signature = hex::encode(hmac_sha256(&signing_key, string_to_sign.as_bytes())?);

        let auth_value = format!(
            "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={}, Signature={}",
            self.access_key.trim(),
            credential_scope,
            signed_headers,
            signature
        );

        let mut headers = Vec::with_capacity(canonical_map.len() + 1);
        for (name, val) in canonical_map {
            if name != "host" {
                headers.push((name, val));
            }
        }
        headers.push(("authorization".to_string(), auth_value));

        Ok(SignedS3Request {
            url,
            host_header,
            headers,
        })
    }

    /// Generates an AWS Signature Version 4 Presigned `GET` URL with `X-Amz-Algorithm=AWS4-HMAC-SHA256`
    /// and optional `response-content-disposition=inline; filename="..."; filename*=UTF-8''...`.
    pub fn presign_get_url(
        &self,
        key: &str,
        inline_filename: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<String, StorageError> {
        self.presign_get_url_with_options(key, inline_filename, false, None, now)
    }

    /// Generates an AWS Signature Version 4 Presigned `GET` URL with explicit disposition kind
    /// (`attachment` vs `inline`) and optional `response-content-type`.
    pub fn presign_get_url_with_options(
        &self,
        key: &str,
        filename: Option<&str>,
        attachment: bool,
        response_content_type: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<String, StorageError> {
        let (url, host_header, canonical_uri) = self.object_url(key)?;
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();
        let region = self.effective_region();
        let credential_scope = format!("{date_stamp}/{region}/s3/aws4_request");
        let ttl = self.presign_ttl_secs.clamp(1, 604_800);

        let mut query_pairs: Vec<(String, String)> = vec![
            (
                aws_uri_encode("X-Amz-Algorithm", true),
                aws_uri_encode("AWS4-HMAC-SHA256", true),
            ),
            (
                aws_uri_encode("X-Amz-Credential", true),
                aws_uri_encode(
                    &format!("{}/{}", self.access_key.trim(), credential_scope),
                    true,
                ),
            ),
            (
                aws_uri_encode("X-Amz-Date", true),
                aws_uri_encode(&amz_date, true),
            ),
            (
                aws_uri_encode("X-Amz-Expires", true),
                aws_uri_encode(&ttl.to_string(), true),
            ),
            (
                aws_uri_encode("X-Amz-SignedHeaders", true),
                aws_uri_encode("host", true),
            ),
        ];

        if let Some(raw_filename) = filename {
            let kind = if attachment { "attachment" } else { "inline" };
            let disposition = format_content_disposition(kind, raw_filename);
            query_pairs.push((
                aws_uri_encode("response-content-disposition", true),
                aws_uri_encode(&disposition, true),
            ));
        }

        if let Some(ct) = response_content_type
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            query_pairs.push((
                aws_uri_encode("response-content-type", true),
                aws_uri_encode(ct, true),
            ));
        }

        query_pairs.sort();
        let canonical_query = query_pairs
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");

        let canonical_headers = format!("host:{host_header}\n");
        let canonical_request = format!(
            "GET\n{}\n{}\n{}\nhost\n{}",
            canonical_uri, canonical_query, canonical_headers, UNSIGNED_PAYLOAD
        );

        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n{}\n{}\n{}",
            amz_date,
            credential_scope,
            sha256_hex_str(&canonical_request)
        );

        let signing_key = derive_sigv4_signing_key(&self.secret_key, &date_stamp, region, "s3")?;
        let signature = hex::encode(hmac_sha256(&signing_key, string_to_sign.as_bytes())?);

        Ok(format!(
            "{}?{}&X-Amz-Signature={}",
            url.as_str(),
            canonical_query,
            signature
        ))
    }

    /// Joins `public_base_url` with an encoded relative object key if `public_base_url` is configured.
    pub fn public_object_url(&self, key: &str) -> Option<String> {
        let base = self.effective_public_base_url()?.trim_end_matches('/');
        let encoded_key = key
            .split('/')
            .filter(|seg| !seg.is_empty())
            .map(|seg| aws_uri_encode(seg, true))
            .collect::<Vec<_>>()
            .join("/");
        Some(format!("{base}/{encoded_key}"))
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn sample_config(force_path_style: bool) -> S3Config {
        S3Config {
            endpoint: "https://s3.example.com".to_string(),
            region: "auto".to_string(),
            bucket: "pixel-arcade-assets".to_string(),
            access_key: "AKIAEXAMPLE".to_string(),
            secret_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".to_string(),
            public_base_url: None,
            presign_ttl_secs: 3600,
            force_path_style,
        }
    }

    #[test]
    fn encodes_rfc3986_uri_characters_properly() {
        assert_eq!(aws_uri_encode("a/b c+d~1", false), "a/b%20c%2Bd~1");
        assert_eq!(aws_uri_encode("a/b c+d~1", true), "a%2Fb%20c%2Bd~1");
    }

    #[test]
    fn builds_path_style_and_virtual_hosted_urls() {
        let path_cfg = sample_config(true);
        let (url_p, host_p, uri_p) = path_cfg.object_url("sha256/ab/abcd").unwrap();
        assert_eq!(host_p, "s3.example.com");
        assert_eq!(uri_p, "/pixel-arcade-assets/sha256/ab/abcd");
        assert_eq!(
            url_p.as_str(),
            "https://s3.example.com/pixel-arcade-assets/sha256/ab/abcd"
        );

        let vhost_cfg = sample_config(false);
        let (url_v, host_v, uri_v) = vhost_cfg.object_url("sha256/ab/abcd").unwrap();
        assert_eq!(host_v, "pixel-arcade-assets.s3.example.com");
        assert_eq!(uri_v, "/sha256/ab/abcd");
        assert_eq!(
            url_v.as_str(),
            "https://pixel-arcade-assets.s3.example.com/sha256/ab/abcd"
        );
    }

    #[test]
    fn deterministic_presigned_url_contains_sigv4_fields() {
        let cfg = sample_config(true);
        let fixed_time = Utc.with_ymd_and_hms(2026, 12, 29, 1, 2, 3).unwrap();
        let url = cfg
            .presign_get_url("sha256/ab/abcd", Some("Super Mario.nes"), fixed_time)
            .unwrap();
        assert!(url.starts_with("https://s3.example.com/pixel-arcade-assets/sha256/ab/abcd?"));
        assert!(url.contains("X-Amz-Algorithm=AWS4-HMAC-SHA256"));
        assert!(url.contains("X-Amz-Date=20261229T010203Z"));
        assert!(url.contains("X-Amz-Expires=3600"));
        assert!(url.contains("X-Amz-SignedHeaders=host"));
        assert!(url.contains(
            "response-content-disposition=inline%3B%20filename%3D%22Super%20Mario.nes%22%3B%20filename%2A%3DUTF-8%27%27Super%2520Mario.nes"
        ));
        assert!(url.contains("&X-Amz-Signature="));

        let att_url = cfg
            .presign_get_url_with_options(
                "sha256/ab/abcd",
                Some("超级马里奥.nes"),
                true,
                Some("application/octet-stream"),
                fixed_time,
            )
            .unwrap();
        assert!(att_url.contains("response-content-type=application%2Foctet-stream"));
        assert!(att_url.contains("attachment%3B%20filename%3D%22_____.nes%22"));
    }

    #[test]
    fn formats_rfc5987_content_disposition_with_unicode_and_dots() {
        assert_eq!(
            format_content_disposition("attachment", "超级马里奥.nes"),
            "attachment; filename=\"_____.nes\"; filename*=UTF-8''%E8%B6%85%E7%BA%A7%E9%A9%AC%E9%87%8C%E5%A5%A5.nes"
        );
        assert_eq!(
            format_content_disposition("attachment", "../../evil\"name\r\n.nes"),
            "attachment; filename=\"evil_name.nes\"; filename*=UTF-8''evil%22name.nes"
        );
    }
}
