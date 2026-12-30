use std::{
    io::SeekFrom,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::{Duration, SystemTime},
};

use async_trait::async_trait;
use bytes::Bytes;
use chrono::Utc;
use futures_util::{Stream, StreamExt, TryStreamExt, stream};
use rand::RngCore;
use reqwest::StatusCode;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufWriter};
use tokio_util::io::ReaderStream;

use crate::{
    error::StorageError,
    s3_sigv4::{EMPTY_PAYLOAD_SHA256, S3Config},
};

pub const STREAM_CHUNK_CAPACITY: usize = 64 * 1024;

pub type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredCasBlob {
    pub key: String,
    pub sha256: String,
    pub size: u64,
    pub storage_backend: &'static str,
}

pub struct RangeSlice {
    pub total_size: u64,
    pub start: u64,
    pub end_inclusive: u64,
    pub content_length: u64,
    pub is_partial: bool,
    pub stream: ByteStream,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteRangeRequest {
    FromTo { start: u64, end_inclusive: u64 },
    From { start: u64 },
    Suffix { length: u64 },
}

impl ByteRangeRequest {
    #[allow(clippy::result_unit_err)]
    pub fn parse(header: &str) -> Result<Self, ()> {
        let trimmed = header.trim();
        if trimmed.len() < 6 || !trimmed[..6].eq_ignore_ascii_case("bytes=") {
            return Err(());
        }
        let spec = trimmed[6..].trim();
        if spec.is_empty() || spec.contains(',') {
            return Err(());
        }
        let (left, right) = spec.split_once('-').ok_or(())?;
        let parse_digits = |s: &str| -> Result<u64, ()> {
            if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
                return Err(());
            }
            s.parse::<u64>().map_err(|_| ())
        };

        if left.is_empty() {
            let length = parse_digits(right)?;
            if length == 0 {
                return Err(());
            }
            Ok(Self::Suffix { length })
        } else if right.is_empty() {
            let start = parse_digits(left)?;
            Ok(Self::From { start })
        } else {
            let start = parse_digits(left)?;
            let end_inclusive = parse_digits(right)?;
            if start > end_inclusive {
                return Err(());
            }
            Ok(Self::FromTo {
                start,
                end_inclusive,
            })
        }
    }

    pub fn resolve(self, total_size: u64) -> Result<(u64, u64), StorageError> {
        if total_size == 0 {
            return Err(StorageError::RangeNotSatisfiable { total_size: 0 });
        }
        match self {
            Self::FromTo {
                start,
                end_inclusive,
            } => {
                if start >= total_size || start > end_inclusive {
                    return Err(StorageError::RangeNotSatisfiable { total_size });
                }
                Ok((start, end_inclusive.min(total_size - 1)))
            }
            Self::From { start } => {
                if start >= total_size {
                    return Err(StorageError::RangeNotSatisfiable { total_size });
                }
                Ok((start, total_size - 1))
            }
            Self::Suffix { length } => {
                if length == 0 {
                    return Err(StorageError::RangeNotSatisfiable { total_size });
                }
                if length >= total_size {
                    Ok((0, total_size - 1))
                } else {
                    Ok((total_size - length, total_size - 1))
                }
            }
        }
    }
}

/// Parses a standard single-range HTTP `Range` header (`bytes=start-end`, `bytes=start-`,
/// or `bytes=-suffix`) against `total_size`, returning `(start, end_inclusive)`.
pub fn parse_http_range(header: &str, total_size: u64) -> Result<(u64, u64), StorageError> {
    let req = ByteRangeRequest::parse(header)
        .map_err(|()| StorageError::RangeNotSatisfiable { total_size })?;
    req.resolve(total_size)
}

pub fn cas_key_for_sha256(sha256: &str) -> Result<String, StorageError> {
    let normalized = pa_core::normalize_sha256(sha256, "sha256")?;
    Ok(format!("sha256/{}/{}", &normalized[..2], normalized))
}

/// Validates that `key` is a safe relative POSIX path with no `..`, `.`, `\`, drive prefixes,
/// leading/trailing slashes, or control characters.
pub fn validate_blob_key(key: &str) -> Result<String, StorageError> {
    if key.is_empty() {
        return Err(StorageError::Validation(
            "blob key must be non-empty".into(),
        ));
    }
    if key.contains('\\') {
        return Err(StorageError::Validation(
            "blob key must use forward-slash POSIX separators".into(),
        ));
    }
    if key.starts_with('/') || key.ends_with('/') {
        return Err(StorageError::Validation(
            "blob key must be a relative path without leading or trailing slashes".into(),
        ));
    }
    if key
        .chars()
        .any(|c| (c as u32) <= 0x1f || (c as u32) == 0x7f || c == ':')
    {
        return Err(StorageError::Validation(
            "blob key contains forbidden characters".into(),
        ));
    }
    for seg in key.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(StorageError::Validation(
                "blob key path traversal or empty segment is forbidden".into(),
            ));
        }
    }
    Ok(key.to_string())
}

struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }

    async fn cleanup(&mut self) {
        if !self.armed {
            return;
        }
        for attempt in 0..4 {
            match tokio::fs::remove_file(&self.path).await {
                Ok(()) => {
                    self.armed = false;
                    return;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    self.armed = false;
                    return;
                }
                Err(_) if attempt < 3 => {
                    tokio::time::sleep(std::time::Duration::from_millis(5 * (attempt + 1))).await;
                }
                Err(_) => break,
            }
        }
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
            self.armed = false;
        }
    }
}

fn random_temp_filename(prefix: &str) -> String {
    let mut nonce = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut nonce);
    format!(".{prefix}-{}.part", hex::encode(nonce))
}

async fn abort_writer_and_cleanup(writer: BufWriter<tokio::fs::File>, guard: &mut TempFileGuard) {
    // Discard any unflushed bytes in BufWriter without extra disk I/O, then wait for
    // any already-dispatched tokio::fs::File blocking write to release the OS handle
    // before unlinking the temp file on Windows.
    let mut file = writer.into_inner();
    let _ = file.shutdown().await;
    drop(file);
    guard.cleanup().await;
}

async fn write_bounded_stream_to_temp(
    mut stream: ByteStream,
    temp_dir: &Path,
    max_bytes: u64,
) -> Result<(TempFileGuard, String, u64), StorageError> {
    tokio::fs::create_dir_all(temp_dir).await?;
    let temp_path = temp_dir.join(random_temp_filename("cas-upload"));
    let mut guard = TempFileGuard::new(temp_path.clone());

    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)
        .await?;
    let mut writer = BufWriter::with_capacity(STREAM_CHUNK_CAPACITY, file);
    let mut hasher = Sha256::new();
    let mut total_bytes: u64 = 0;

    while let Some(chunk_res) = stream.next().await {
        let chunk = match chunk_res {
            Ok(c) => c,
            Err(io_err) => {
                drop(stream);
                abort_writer_and_cleanup(writer, &mut guard).await;
                return Err(StorageError::Io(io_err));
            }
        };

        for slice in chunk.chunks(STREAM_CHUNK_CAPACITY) {
            let Some(next_total) = total_bytes.checked_add(slice.len() as u64) else {
                drop(stream);
                abort_writer_and_cleanup(writer, &mut guard).await;
                return Err(StorageError::PayloadTooLarge { max_bytes });
            };
            total_bytes = next_total;
            if total_bytes > max_bytes {
                // Immediately close file handle, drop stream without further polling, and delete temp file
                drop(stream);
                abort_writer_and_cleanup(writer, &mut guard).await;
                return Err(StorageError::PayloadTooLarge { max_bytes });
            }
            hasher.update(slice);
            if let Err(io_err) = writer.write_all(slice).await {
                drop(stream);
                abort_writer_and_cleanup(writer, &mut guard).await;
                return Err(StorageError::Io(io_err));
            }
        }
    }

    if let Err(io_err) = writer.shutdown().await {
        drop(writer);
        guard.cleanup().await;
        return Err(StorageError::Io(io_err));
    }
    drop(writer);

    let sha256 = hex::encode(hasher.finalize());
    Ok((guard, sha256, total_bytes))
}

#[async_trait]
pub trait BlobStore: Send + Sync + 'static {
    fn backend_name(&self) -> &'static str;

    async fn put_cas_stream(
        &self,
        stream: ByteStream,
        max_bytes: u64,
        content_type: Option<&str>,
    ) -> Result<StoredCasBlob, StorageError>;

    async fn put_cas_bytes(
        &self,
        bytes: Bytes,
        expected_sha256: Option<&str>,
        content_type: Option<&str>,
    ) -> Result<StoredCasBlob, StorageError>;

    async fn put_keyed_bytes(
        &self,
        key: &str,
        bytes: Bytes,
        content_type: Option<&str>,
    ) -> Result<u64, StorageError>;

    async fn get_keyed_bytes(&self, key: &str) -> Result<Option<Bytes>, StorageError>;

    async fn key_exists(&self, key: &str) -> Result<bool, StorageError>;

    async fn delete_key(&self, key: &str) -> Result<(), StorageError>;

    async fn open_range(
        &self,
        key: &str,
        range_header: Option<&str>,
    ) -> Result<RangeSlice, StorageError>;

    fn redirect_download_url(
        &self,
        key: &str,
        filename: Option<&str>,
        attachment: bool,
        allow_public_cdn: bool,
        response_content_type: Option<&str>,
    ) -> Result<Option<String>, StorageError>;

    /// Refreshes the modification timestamp of an existing object (used on CAS dedup hits so GC
    /// grace windows count from the latest reference attempt).
    async fn touch_key(&self, _key: &str) -> Result<(), StorageError> {
        Ok(())
    }

    /// Returns the object's last modification time if supported and the object exists.
    async fn key_mtime(&self, _key: &str) -> Result<Option<SystemTime>, StorageError> {
        Ok(None)
    }

    /// Lists CAS files present on disk as `(sha256, mtime, size)`. Object stores without local
    /// directory enumeration return an empty list.
    async fn list_cas_files(&self) -> Result<Vec<(String, SystemTime, u64)>, StorageError> {
        Ok(Vec::new())
    }

    /// Lists staging temp files (`.tmp/` or `S3_STAGING_DIR`) as `(path, mtime, size)`.
    async fn list_temp_files(&self) -> Result<Vec<(PathBuf, SystemTime, u64)>, StorageError> {
        Ok(Vec::new())
    }

    /// Returns the local filesystem path for `key` when backed by `LocalFsBlobStore`.
    fn local_path(&self, _key: &str) -> Option<PathBuf> {
        None
    }
}

#[derive(Debug, Clone)]
pub struct LocalFsBlobStore {
    root: PathBuf,
    saves_root: Option<PathBuf>,
}

async fn touch_file_mtime(path: &Path) -> Result<(), StorageError> {
    let owned = path.to_path_buf();
    tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        let file = std::fs::File::options().write(true).open(&owned)?;
        file.set_modified(SystemTime::now())
    })
    .await
    .map_err(|e| StorageError::Io(std::io::Error::other(format!("touch task join error: {e}"))))?
    .map_err(StorageError::Io)
}

async fn scan_temp_dir(dir: &Path, out: &mut Vec<(PathBuf, SystemTime, u64)>) {
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        let Ok(meta) = tokio::fs::symlink_metadata(&path).await else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let Ok(mtime) = meta.modified() else {
            continue;
        };
        out.push((path, mtime, meta.len()));
    }
}

impl LocalFsBlobStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            saves_root: None,
        }
    }

    pub fn with_saves_dir(root: impl Into<PathBuf>, saves_dir: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            saves_root: Some(saves_dir.into()),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn saves_root(&self) -> Option<&Path> {
        self.saves_root.as_deref()
    }

    fn base_and_subkey<'a>(&'a self, valid_key: &'a str) -> (&'a Path, &'a str) {
        if let Some(saves_dir) = &self.saves_root
            && let Some(rest) = valid_key.strip_prefix("saves/")
            && !rest.is_empty()
        {
            return (saves_dir.as_path(), rest);
        }
        (self.root.as_path(), valid_key)
    }

    async fn assert_no_symlinks(base_root: &Path, subkey: &str) -> Result<PathBuf, StorageError> {
        if let Ok(root_meta) = tokio::fs::symlink_metadata(base_root).await
            && root_meta.file_type().is_symlink()
        {
            return Err(StorageError::Validation(
                "local blob store root must not be a symlink".into(),
            ));
        }

        let mut cursor = base_root.to_path_buf();
        for seg in subkey.split('/') {
            cursor.push(seg);
            match tokio::fs::symlink_metadata(&cursor).await {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(StorageError::Validation(format!(
                            "symlink rejected in blob store path: {}",
                            cursor.display()
                        )));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(StorageError::Io(e)),
            }
        }
        Ok(cursor)
    }

    async fn resolve_key_path(&self, key: &str) -> Result<(PathBuf, PathBuf), StorageError> {
        let valid_key = validate_blob_key(key)?;
        let (base_root, subkey) = self.base_and_subkey(&valid_key);
        let full_path = Self::assert_no_symlinks(base_root, subkey).await?;
        Ok((base_root.to_path_buf(), full_path))
    }

    async fn finalize_cas_temp_file(
        &self,
        mut guard: TempFileGuard,
        sha256: String,
        total_bytes: u64,
    ) -> Result<StoredCasBlob, StorageError> {
        let key = cas_key_for_sha256(&sha256)?;
        let (_, target_path) = self.resolve_key_path(&key).await?;

        match tokio::fs::symlink_metadata(&target_path).await {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    guard.cleanup().await;
                    return Err(StorageError::Validation(format!(
                        "existing CAS path is not a regular file: {}",
                        target_path.display()
                    )));
                }
                if meta.len() == total_bytes {
                    // Fast deduplication: refresh mtime so GC respects this active reference attempt
                    if let Err(e) = touch_file_mtime(&target_path).await {
                        tracing::warn!(path = %target_path.display(), error = %e, "failed to refresh CAS mtime on dedup hit");
                    }
                    guard.cleanup().await;
                    return Ok(StoredCasBlob {
                        key,
                        sha256,
                        size: total_bytes,
                        storage_backend: "local",
                    });
                }
                guard.cleanup().await;
                return Err(StorageError::Conflict(format!(
                    "existing CAS blob {key} has unexpected size {} (expected {total_bytes})",
                    meta.len()
                )));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                guard.cleanup().await;
                return Err(StorageError::Io(e));
            }
        }

        if let Some(parent) = target_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        // Re-verify no symlinks were introduced during directory creation
        let _ = self.resolve_key_path(&key).await?;

        match tokio::fs::rename(&guard.path, &target_path).await {
            Ok(()) => {
                guard.disarm();
                Ok(StoredCasBlob {
                    key,
                    sha256,
                    size: total_bytes,
                    storage_backend: "local",
                })
            }
            Err(rename_err) => {
                // Handle concurrent identical CAS writer race cleanly
                if let Ok(meta) = tokio::fs::symlink_metadata(&target_path).await
                    && meta.is_file()
                    && !meta.file_type().is_symlink()
                    && meta.len() == total_bytes
                {
                    let _ = touch_file_mtime(&target_path).await;
                    guard.cleanup().await;
                    return Ok(StoredCasBlob {
                        key,
                        sha256,
                        size: total_bytes,
                        storage_backend: "local",
                    });
                }
                guard.cleanup().await;
                Err(StorageError::Io(rename_err))
            }
        }
    }
}

#[async_trait]
impl BlobStore for LocalFsBlobStore {
    fn backend_name(&self) -> &'static str {
        "local"
    }

    async fn put_cas_stream(
        &self,
        stream: ByteStream,
        max_bytes: u64,
        _content_type: Option<&str>,
    ) -> Result<StoredCasBlob, StorageError> {
        if let Ok(root_meta) = tokio::fs::symlink_metadata(&self.root).await
            && root_meta.file_type().is_symlink()
        {
            return Err(StorageError::Validation(
                "local blob store root must not be a symlink".into(),
            ));
        }
        let temp_dir = self.root.join(".tmp");
        let (guard, sha256, total_bytes) =
            write_bounded_stream_to_temp(stream, &temp_dir, max_bytes).await?;
        self.finalize_cas_temp_file(guard, sha256, total_bytes)
            .await
    }

    async fn put_cas_bytes(
        &self,
        bytes: Bytes,
        expected_sha256: Option<&str>,
        content_type: Option<&str>,
    ) -> Result<StoredCasBlob, StorageError> {
        let actual_sha = pa_core::canonical::sha256_hex(&bytes);
        if let Some(expected) = expected_sha256 {
            let norm_expected = pa_core::normalize_sha256(expected, "expected_sha256")?;
            if actual_sha != norm_expected {
                return Err(StorageError::HashMismatch {
                    expected: norm_expected,
                    actual: actual_sha,
                });
            }
        }
        let size = bytes.len() as u64;
        let key = cas_key_for_sha256(&actual_sha)?;
        let (_, target_path) = self.resolve_key_path(&key).await?;

        if let Ok(meta) = tokio::fs::symlink_metadata(&target_path).await {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(StorageError::Validation(format!(
                    "existing CAS path is not a regular file: {}",
                    target_path.display()
                )));
            }
            if meta.len() == size {
                if let Err(e) = touch_file_mtime(&target_path).await {
                    tracing::warn!(path = %target_path.display(), error = %e, "failed to refresh CAS mtime on dedup hit");
                }
                return Ok(StoredCasBlob {
                    key,
                    sha256: actual_sha,
                    size,
                    storage_backend: "local",
                });
            }
        }

        let single_stream: ByteStream = Box::pin(stream::once(async move { Ok(bytes) }));
        self.put_cas_stream(single_stream, size, content_type).await
    }

    async fn put_keyed_bytes(
        &self,
        key: &str,
        bytes: Bytes,
        _content_type: Option<&str>,
    ) -> Result<u64, StorageError> {
        let (base_root, target_path) = self.resolve_key_path(key).await?;
        if let Some(parent) = target_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let _ = self.resolve_key_path(key).await?;

        let temp_dir = base_root.join(".tmp");
        tokio::fs::create_dir_all(&temp_dir).await?;
        let temp_path = temp_dir.join(random_temp_filename("keyed"));
        let mut guard = TempFileGuard::new(temp_path.clone());

        let size = bytes.len() as u64;
        if let Err(e) = tokio::fs::write(&temp_path, &bytes).await {
            guard.cleanup().await;
            return Err(StorageError::Io(e));
        }
        let mut last_err = None;
        for attempt in 0..5 {
            match tokio::fs::rename(&temp_path, &target_path).await {
                Ok(()) => {
                    guard.disarm();
                    return Ok(size);
                }
                Err(e) if attempt < 4 && e.kind() == std::io::ErrorKind::PermissionDenied => {
                    last_err = Some(e);
                    tokio::time::sleep(std::time::Duration::from_millis(5 * (attempt + 1))).await;
                }
                Err(e) => {
                    guard.cleanup().await;
                    return Err(StorageError::Io(e));
                }
            }
        }
        guard.cleanup().await;
        Err(StorageError::Io(
            last_err.expect("rename retry loop captured error"),
        ))
    }

    async fn get_keyed_bytes(&self, key: &str) -> Result<Option<Bytes>, StorageError> {
        let (_, target_path) = self.resolve_key_path(key).await?;
        match tokio::fs::symlink_metadata(&target_path).await {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(StorageError::Validation(format!(
                        "blob path is not a regular file: {}",
                        target_path.display()
                    )));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(StorageError::Io(e)),
        }

        match tokio::fs::read(&target_path).await {
            Ok(data) => Ok(Some(Bytes::from(data))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(StorageError::Io(e)),
        }
    }

    async fn key_exists(&self, key: &str) -> Result<bool, StorageError> {
        let (_, target_path) = self.resolve_key_path(key).await?;
        match tokio::fs::symlink_metadata(&target_path).await {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(StorageError::Validation(format!(
                        "symlink rejected in blob store path: {}",
                        target_path.display()
                    )));
                }
                Ok(meta.is_file())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(StorageError::Io(e)),
        }
    }

    async fn delete_key(&self, key: &str) -> Result<(), StorageError> {
        let (_, target_path) = self.resolve_key_path(key).await?;
        let mut last_err = None;
        for attempt in 0..5 {
            match tokio::fs::remove_file(&target_path).await {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(e) if attempt < 4 && e.kind() == std::io::ErrorKind::PermissionDenied => {
                    last_err = Some(e);
                    tokio::time::sleep(std::time::Duration::from_millis(5 * (attempt + 1))).await;
                }
                Err(e) => return Err(StorageError::Io(e)),
            }
        }
        Err(StorageError::Io(
            last_err.expect("delete_key retry loop captured error"),
        ))
    }

    async fn open_range(
        &self,
        key: &str,
        range_header: Option<&str>,
    ) -> Result<RangeSlice, StorageError> {
        let (_, target_path) = self.resolve_key_path(key).await?;
        let meta = match tokio::fs::symlink_metadata(&target_path).await {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(StorageError::NotFound(key.to_string()));
            }
            Err(e) => return Err(StorageError::Io(e)),
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(StorageError::Validation(format!(
                "blob path is not a regular file: {}",
                target_path.display()
            )));
        }

        let total_size = meta.len();
        let mut file = match tokio::fs::File::open(&target_path).await {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(StorageError::NotFound(key.to_string()));
            }
            Err(e) => return Err(StorageError::Io(e)),
        };

        if let Some(hdr) = range_header {
            let (start, end_inclusive) = parse_http_range(hdr, total_size)?;
            let content_length = end_inclusive - start + 1;
            file.seek(SeekFrom::Start(start)).await?;
            let stream: ByteStream = Box::pin(ReaderStream::with_capacity(
                file.take(content_length),
                STREAM_CHUNK_CAPACITY,
            ));
            Ok(RangeSlice {
                total_size,
                start,
                end_inclusive,
                content_length,
                is_partial: true,
                stream,
            })
        } else if total_size == 0 {
            let stream: ByteStream = Box::pin(stream::empty());
            Ok(RangeSlice {
                total_size: 0,
                start: 0,
                end_inclusive: 0,
                content_length: 0,
                is_partial: false,
                stream,
            })
        } else {
            let stream: ByteStream = Box::pin(ReaderStream::with_capacity(
                file.take(total_size),
                STREAM_CHUNK_CAPACITY,
            ));
            Ok(RangeSlice {
                total_size,
                start: 0,
                end_inclusive: total_size - 1,
                content_length: total_size,
                is_partial: false,
                stream,
            })
        }
    }

    fn redirect_download_url(
        &self,
        key: &str,
        _filename: Option<&str>,
        _attachment: bool,
        _allow_public_cdn: bool,
        _response_content_type: Option<&str>,
    ) -> Result<Option<String>, StorageError> {
        let _ = validate_blob_key(key)?;
        Ok(None)
    }

    async fn touch_key(&self, key: &str) -> Result<(), StorageError> {
        let (_, target_path) = self.resolve_key_path(key).await?;
        match tokio::fs::symlink_metadata(&target_path).await {
            Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {
                touch_file_mtime(&target_path).await
            }
            Ok(_) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(StorageError::Io(e)),
        }
    }

    async fn key_mtime(&self, key: &str) -> Result<Option<SystemTime>, StorageError> {
        let (_, target_path) = self.resolve_key_path(key).await?;
        match tokio::fs::symlink_metadata(&target_path).await {
            Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {
                Ok(meta.modified().ok())
            }
            Ok(_) => Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(StorageError::Io(e)),
        }
    }

    async fn list_cas_files(&self) -> Result<Vec<(String, SystemTime, u64)>, StorageError> {
        let mut out = Vec::new();
        let sha_root = self.root.join("sha256");
        let Ok(mut prefixes) = tokio::fs::read_dir(&sha_root).await else {
            return Ok(out);
        };
        while let Ok(Some(prefix_entry)) = prefixes.next_entry().await {
            let prefix_path = prefix_entry.path();
            let Ok(prefix_meta) = tokio::fs::symlink_metadata(&prefix_path).await else {
                continue;
            };
            if prefix_meta.file_type().is_symlink() || !prefix_meta.is_dir() {
                continue;
            }
            let Ok(mut files) = tokio::fs::read_dir(&prefix_path).await else {
                continue;
            };
            while let Ok(Some(file_entry)) = files.next_entry().await {
                let file_path = file_entry.path();
                let Ok(file_meta) = tokio::fs::symlink_metadata(&file_path).await else {
                    continue;
                };
                if file_meta.file_type().is_symlink() || !file_meta.is_file() {
                    continue;
                }
                let Some(name) = file_path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let lower = name.to_ascii_lowercase();
                if !pa_core::is_valid_sha256_hex(&lower) {
                    continue;
                }
                if let Ok(mtime) = file_meta.modified() {
                    out.push((lower, mtime, file_meta.len()));
                }
            }
        }
        Ok(out)
    }

    async fn list_temp_files(&self) -> Result<Vec<(PathBuf, SystemTime, u64)>, StorageError> {
        let mut out = Vec::new();
        scan_temp_dir(&self.root.join(".tmp"), &mut out).await;
        if let Some(saves_root) = &self.saves_root {
            scan_temp_dir(&saves_root.join(".tmp"), &mut out).await;
        }
        Ok(out)
    }

    fn local_path(&self, key: &str) -> Option<PathBuf> {
        let valid_key = validate_blob_key(key).ok()?;
        let (base_root, subkey) = self.base_and_subkey(&valid_key);
        let mut cursor = base_root.to_path_buf();
        for seg in subkey.split('/') {
            cursor.push(seg);
        }
        Some(cursor)
    }
}

#[derive(Debug, Clone)]
pub struct S3BlobStore {
    config: S3Config,
    client: reqwest::Client,
    temp_dir: PathBuf,
}

impl S3BlobStore {
    pub fn new(config: S3Config) -> Result<Self, StorageError> {
        let temp_dir = std::env::temp_dir().join("pixel-arcade-s3-staging");
        Self::with_temp_dir(config, temp_dir)
    }

    pub fn with_temp_dir(
        config: S3Config,
        temp_dir: impl Into<PathBuf>,
    ) -> Result<Self, StorageError> {
        config.validate()?;
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(60))
            .pool_idle_timeout(Duration::from_secs(90))
            .build()
            .map_err(|e| StorageError::Http(format!("failed to build S3 HTTP client: {e}")))?;
        Ok(Self {
            config,
            client,
            temp_dir: temp_dir.into(),
        })
    }

    pub fn config(&self) -> &S3Config {
        &self.config
    }

    pub fn temp_dir(&self) -> &Path {
        &self.temp_dir
    }

    fn apply_signed_headers(
        mut builder: reqwest::RequestBuilder,
        signed: &crate::s3_sigv4::SignedS3Request,
    ) -> reqwest::RequestBuilder {
        for (name, val) in &signed.headers {
            builder = builder.header(name.as_str(), val.as_str());
        }
        builder
    }

    async fn head_metadata(
        &self,
        valid_key: &str,
    ) -> Result<Option<(u64, Option<SystemTime>, Option<String>)>, StorageError> {
        let signed =
            self.config
                .sign_request("HEAD", valid_key, EMPTY_PAYLOAD_SHA256, &[], Utc::now())?;
        let req = Self::apply_signed_headers(self.client.head(signed.url.clone()), &signed);
        let resp = req
            .send()
            .await
            .map_err(|e| StorageError::Http(format!("S3 HEAD {valid_key} failed: {e}")))?;

        match resp.status() {
            StatusCode::OK => {
                let len = resp
                    .headers()
                    .get(reqwest::header::CONTENT_LENGTH)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
                    .ok_or_else(|| {
                        StorageError::Http(format!(
                            "S3 HEAD {valid_key} returned 200 without valid Content-Length header"
                        ))
                    })?;
                let last_modified = resp
                    .headers()
                    .get(reqwest::header::LAST_MODIFIED)
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_s3_timestamp);
                let content_type = resp
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                Ok(Some((len, last_modified, content_type)))
            }
            StatusCode::NOT_FOUND => Ok(None),
            status => Err(StorageError::Http(format!(
                "S3 HEAD {valid_key} returned unexpected status {status}"
            ))),
        }
    }

    async fn touch_key_with_content_type(
        &self,
        valid_key: &str,
        existing_ct: Option<&str>,
    ) -> Result<(), StorageError> {
        let copy_source = self.config.copy_source_header(valid_key);
        let touched_ms = Utc::now().timestamp_millis().to_string();
        let mut extra: Vec<(&str, &str)> = vec![
            ("x-amz-copy-source", copy_source.as_str()),
            ("x-amz-metadata-directive", "REPLACE"),
            ("x-amz-meta-pa-touched", touched_ms.as_str()),
        ];
        if let Some(ct) = existing_ct {
            extra.push(("content-type", ct));
        }

        let signed =
            self.config
                .sign_request("PUT", valid_key, EMPTY_PAYLOAD_SHA256, &extra, Utc::now())?;
        let req = Self::apply_signed_headers(self.client.put(signed.url.clone()), &signed);
        let resp = req.send().await.map_err(|e| {
            StorageError::Http(format!("S3 CopyObject touch {valid_key} failed: {e}"))
        })?;
        match resp.status() {
            s if s.is_success() || s == StatusCode::NOT_FOUND => Ok(()),
            status => {
                let body = resp.text().await.unwrap_or_default();
                Err(StorageError::Http(format!(
                    "S3 CopyObject touch {valid_key} returned {status}: {body}"
                )))
            }
        }
    }

    async fn head_content_length(&self, valid_key: &str) -> Result<Option<u64>, StorageError> {
        Ok(self.head_metadata(valid_key).await?.map(|(len, _, _)| len))
    }

    async fn list_objects_v2_page(
        &self,
        prefix: &str,
        continuation_token: Option<&str>,
    ) -> Result<String, StorageError> {
        let mut query_params: Vec<(&str, &str)> = vec![("list-type", "2"), ("prefix", prefix)];
        if let Some(tok) = continuation_token {
            query_params.push(("continuation-token", tok));
        }
        let signed = self.config.sign_request_with_query(
            "GET",
            "",
            &query_params,
            EMPTY_PAYLOAD_SHA256,
            &[],
            Utc::now(),
        )?;
        let req = Self::apply_signed_headers(self.client.get(signed.url.clone()), &signed);
        let resp = req
            .send()
            .await
            .map_err(|e| StorageError::Http(format!("S3 ListObjectsV2 failed: {e}")))?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| StorageError::Http(format!("S3 ListObjectsV2 read body failed: {e}")))?;
        if !status.is_success() {
            return Err(StorageError::Http(format!(
                "S3 ListObjectsV2 returned {status}: {body}"
            )));
        }
        Ok(body)
    }
}

fn parse_s3_timestamp(raw: &str) -> Option<SystemTime> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.with_timezone(&Utc).into());
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(trimmed) {
        return Some(dt.with_timezone(&Utc).into());
    }
    None
}

fn unescape_xml_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp_idx) = rest.find('&') {
        out.push_str(&rest[..amp_idx]);
        let after = &rest[amp_idx + 1..];
        let Some(semi_idx) = after.find(';') else {
            out.push('&');
            rest = after;
            continue;
        };
        let entity = &after[..semi_idx];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            s if s.starts_with("#x") || s.starts_with("#X") => {
                if let Ok(code) = u32::from_str_radix(&s[2..], 16)
                    && let Some(ch) = char::from_u32(code)
                {
                    out.push(ch);
                } else {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
            s if s.starts_with('#') => {
                if let Ok(code) = s[1..].parse::<u32>()
                    && let Some(ch) = char::from_u32(code)
                {
                    out.push(ch);
                } else {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
            _ => {
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
        }
        rest = &after[semi_idx + 1..];
    }
    out.push_str(rest);
    out
}

fn extract_xml_tag_value(xml_fragment: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml_fragment.find(&open)? + open.len();
    let end_rel = xml_fragment[start..].find(&close)?;
    Some(unescape_xml_text(&xml_fragment[start..start + end_rel]))
}

fn extract_cas_sha_from_key(key: &str) -> Option<String> {
    let mut parts = key.split('/');
    let p0 = parts.next()?;
    let p1 = parts.next()?;
    let p2 = parts.next()?;
    if parts.next().is_some() || p0 != "sha256" {
        return None;
    }
    let lower = p2.to_ascii_lowercase();
    if !pa_core::is_valid_sha256_hex(&lower) || p1 != &lower[..2] {
        return None;
    }
    Some(lower)
}

#[derive(Debug, Default)]
struct ParsedListObjectsV2 {
    objects: Vec<(String, SystemTime, u64)>,
    skipped_missing_metadata: u64,
    is_truncated: bool,
    next_continuation_token: Option<String>,
}

fn parse_list_objects_v2_xml(xml: &str) -> Result<ParsedListObjectsV2, StorageError> {
    let mut parsed = ParsedListObjectsV2::default();
    if !xml.contains("<ListBucketResult") {
        return Err(StorageError::Http(
            "S3 ListObjectsV2 response missing <ListBucketResult>".into(),
        ));
    }

    parsed.is_truncated = extract_xml_tag_value(xml, "IsTruncated")
        .map(|s| s.trim().eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    parsed.next_continuation_token = extract_xml_tag_value(xml, "NextContinuationToken")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut cursor = xml;
    while let Some(start_idx) = cursor.find("<Contents>") {
        let after_open = &cursor[start_idx + "<Contents>".len()..];
        let Some(end_idx) = after_open.find("</Contents>") else {
            return Err(StorageError::Http(
                "S3 ListObjectsV2 response has unterminated <Contents> element".into(),
            ));
        };
        let block = &after_open[..end_idx];
        cursor = &after_open[end_idx + "</Contents>".len()..];

        let Some(key) = extract_xml_tag_value(block, "Key") else {
            continue;
        };
        let Some(sha) = extract_cas_sha_from_key(key.trim()) else {
            continue;
        };
        // Fail closed: skip objects without parseable LastModified or Size so GC never deletes them.
        let Some(mtime) =
            extract_xml_tag_value(block, "LastModified").and_then(|s| parse_s3_timestamp(&s))
        else {
            parsed.skipped_missing_metadata += 1;
            continue;
        };
        let Some(size) =
            extract_xml_tag_value(block, "Size").and_then(|s| s.trim().parse::<u64>().ok())
        else {
            parsed.skipped_missing_metadata += 1;
            continue;
        };
        parsed.objects.push((sha, mtime, size));
    }

    Ok(parsed)
}

fn parse_content_range_header(value: &str) -> Option<(u64, u64, u64)> {
    let trimmed = value.trim();
    if trimmed.len() < 6 || !trimmed[..6].eq_ignore_ascii_case("bytes ") {
        return None;
    }
    let rest = trimmed[6..].trim();
    let (range_part, total_part) = rest.split_once('/')?;
    let total_size = total_part.trim().parse::<u64>().ok()?;
    let (start_s, end_s) = range_part.trim().split_once('-')?;
    let start = start_s.parse::<u64>().ok()?;
    let end_inclusive = end_s.parse::<u64>().ok()?;
    if total_size == 0 || start > end_inclusive || end_inclusive >= total_size {
        return None;
    }
    Some((start, end_inclusive, total_size))
}

fn parse_unsatisfied_content_range_total(value: &str) -> Option<u64> {
    let trimmed = value.trim();
    if trimmed.len() < 6 || !trimmed[..6].eq_ignore_ascii_case("bytes ") {
        return None;
    }
    let rest = trimmed[6..].trim().strip_prefix("*/")?;
    rest.trim().parse::<u64>().ok()
}

#[async_trait]
impl BlobStore for S3BlobStore {
    fn backend_name(&self) -> &'static str {
        "s3"
    }

    async fn put_cas_stream(
        &self,
        stream: ByteStream,
        max_bytes: u64,
        content_type: Option<&str>,
    ) -> Result<StoredCasBlob, StorageError> {
        let (mut guard, sha256, total_bytes) =
            write_bounded_stream_to_temp(stream, &self.temp_dir, max_bytes).await?;
        let key = match cas_key_for_sha256(&sha256) {
            Ok(k) => k,
            Err(e) => {
                guard.cleanup().await;
                return Err(e);
            }
        };

        match self.head_metadata(&key).await {
            Ok(Some((existing_len, _, existing_ct))) => {
                guard.cleanup().await;
                if existing_len == total_bytes {
                    if let Err(e) = self
                        .touch_key_with_content_type(&key, existing_ct.as_deref())
                        .await
                    {
                        tracing::warn!(key = %key, error = %e, "failed to refresh S3 CAS mtime on dedup hit");
                    }
                    return Ok(StoredCasBlob {
                        key,
                        sha256,
                        size: total_bytes,
                        storage_backend: "s3",
                    });
                }
                return Err(StorageError::Conflict(format!(
                    "existing S3 CAS blob {key} has unexpected size {existing_len} (expected {total_bytes})"
                )));
            }
            Ok(None) => {}
            Err(e) => {
                guard.cleanup().await;
                return Err(e);
            }
        }

        let len_str = total_bytes.to_string();
        let mut extra: Vec<(&str, &str)> = vec![("content-length", len_str.as_str())];
        if let Some(ct) = content_type {
            extra.push(("content-type", ct));
        }

        let signed = match self
            .config
            .sign_request("PUT", &key, &sha256, &extra, Utc::now())
        {
            Ok(s) => s,
            Err(e) => {
                guard.cleanup().await;
                return Err(e);
            }
        };

        let file = match tokio::fs::File::open(&guard.path).await {
            Ok(f) => f,
            Err(e) => {
                guard.cleanup().await;
                return Err(StorageError::Io(e));
            }
        };
        let body_stream = ReaderStream::with_capacity(file, STREAM_CHUNK_CAPACITY);
        let body = reqwest::Body::wrap_stream(body_stream);

        let req =
            Self::apply_signed_headers(self.client.put(signed.url.clone()), &signed).body(body);
        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                guard.cleanup().await;
                return Err(StorageError::Http(format!("S3 PUT {key} failed: {e}")));
            }
        };

        let status = resp.status();
        let resp_text = if status.is_success() {
            drop(resp);
            String::new()
        } else {
            resp.text().await.unwrap_or_default()
        };

        guard.cleanup().await;

        if !status.is_success() {
            return Err(StorageError::Http(format!(
                "S3 PUT {key} returned {status}: {resp_text}"
            )));
        }

        Ok(StoredCasBlob {
            key,
            sha256,
            size: total_bytes,
            storage_backend: "s3",
        })
    }

    async fn put_cas_bytes(
        &self,
        bytes: Bytes,
        expected_sha256: Option<&str>,
        content_type: Option<&str>,
    ) -> Result<StoredCasBlob, StorageError> {
        let actual_sha = pa_core::canonical::sha256_hex(&bytes);
        if let Some(expected) = expected_sha256 {
            let norm_expected = pa_core::normalize_sha256(expected, "expected_sha256")?;
            if actual_sha != norm_expected {
                return Err(StorageError::HashMismatch {
                    expected: norm_expected,
                    actual: actual_sha,
                });
            }
        }
        let size = bytes.len() as u64;
        let key = cas_key_for_sha256(&actual_sha)?;

        if let Some((existing_len, _, existing_ct)) = self.head_metadata(&key).await? {
            if existing_len == size {
                if let Err(e) = self
                    .touch_key_with_content_type(&key, existing_ct.as_deref())
                    .await
                {
                    tracing::warn!(key = %key, error = %e, "failed to refresh S3 CAS mtime on dedup hit");
                }
                return Ok(StoredCasBlob {
                    key,
                    sha256: actual_sha,
                    size,
                    storage_backend: "s3",
                });
            }
            return Err(StorageError::Conflict(format!(
                "existing S3 CAS blob {key} has unexpected size {existing_len} (expected {size})"
            )));
        }

        let len_str = size.to_string();
        let mut extra: Vec<(&str, &str)> = vec![("content-length", len_str.as_str())];
        if let Some(ct) = content_type {
            extra.push(("content-type", ct));
        }

        let signed = self
            .config
            .sign_request("PUT", &key, &actual_sha, &extra, Utc::now())?;
        let req =
            Self::apply_signed_headers(self.client.put(signed.url.clone()), &signed).body(bytes);
        let resp = req
            .send()
            .await
            .map_err(|e| StorageError::Http(format!("S3 PUT {key} failed: {e}")))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(StorageError::Http(format!(
                "S3 PUT {key} returned {status}: {body}"
            )));
        }

        Ok(StoredCasBlob {
            key,
            sha256: actual_sha,
            size,
            storage_backend: "s3",
        })
    }

    async fn put_keyed_bytes(
        &self,
        key: &str,
        bytes: Bytes,
        content_type: Option<&str>,
    ) -> Result<u64, StorageError> {
        let valid_key = validate_blob_key(key)?;
        let size = bytes.len() as u64;
        let payload_sha = pa_core::canonical::sha256_hex(&bytes);
        let len_str = size.to_string();

        let mut extra: Vec<(&str, &str)> = vec![("content-length", len_str.as_str())];
        if let Some(ct) = content_type {
            extra.push(("content-type", ct));
        }

        let signed =
            self.config
                .sign_request("PUT", &valid_key, &payload_sha, &extra, Utc::now())?;
        let req =
            Self::apply_signed_headers(self.client.put(signed.url.clone()), &signed).body(bytes);
        let resp = req
            .send()
            .await
            .map_err(|e| StorageError::Http(format!("S3 PUT {valid_key} failed: {e}")))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(StorageError::Http(format!(
                "S3 PUT {valid_key} returned {status}: {body}"
            )));
        }

        Ok(size)
    }

    async fn get_keyed_bytes(&self, key: &str) -> Result<Option<Bytes>, StorageError> {
        let valid_key = validate_blob_key(key)?;
        let signed =
            self.config
                .sign_request("GET", &valid_key, EMPTY_PAYLOAD_SHA256, &[], Utc::now())?;
        let req = Self::apply_signed_headers(self.client.get(signed.url.clone()), &signed);
        let resp = req
            .send()
            .await
            .map_err(|e| StorageError::Http(format!("S3 GET {valid_key} failed: {e}")))?;

        match resp.status() {
            StatusCode::OK => resp.bytes().await.map(Some).map_err(|e| {
                StorageError::Http(format!("S3 GET {valid_key} read body error: {e}"))
            }),
            StatusCode::NOT_FOUND => Ok(None),
            status => {
                let body = resp.text().await.unwrap_or_default();
                Err(StorageError::Http(format!(
                    "S3 GET {valid_key} returned {status}: {body}"
                )))
            }
        }
    }

    async fn key_exists(&self, key: &str) -> Result<bool, StorageError> {
        let valid_key = validate_blob_key(key)?;
        Ok(self.head_content_length(&valid_key).await?.is_some())
    }

    async fn delete_key(&self, key: &str) -> Result<(), StorageError> {
        let valid_key = validate_blob_key(key)?;
        let signed = self.config.sign_request(
            "DELETE",
            &valid_key,
            EMPTY_PAYLOAD_SHA256,
            &[],
            Utc::now(),
        )?;
        let req = Self::apply_signed_headers(self.client.delete(signed.url.clone()), &signed);
        let resp = req
            .send()
            .await
            .map_err(|e| StorageError::Http(format!("S3 DELETE {valid_key} failed: {e}")))?;

        match resp.status() {
            s if s.is_success() || s == StatusCode::NOT_FOUND => Ok(()),
            status => {
                let body = resp.text().await.unwrap_or_default();
                Err(StorageError::Http(format!(
                    "S3 DELETE {valid_key} returned {status}: {body}"
                )))
            }
        }
    }

    async fn open_range(
        &self,
        key: &str,
        range_header: Option<&str>,
    ) -> Result<RangeSlice, StorageError> {
        let valid_key = validate_blob_key(key)?;
        let mut extra: Vec<(&str, &str)> = Vec::new();
        if let Some(hdr) = range_header {
            let _ = ByteRangeRequest::parse(hdr)
                .map_err(|()| StorageError::RangeNotSatisfiable { total_size: 0 })?;
            extra.push(("range", hdr));
        }

        let signed = self.config.sign_request(
            "GET",
            &valid_key,
            EMPTY_PAYLOAD_SHA256,
            &extra,
            Utc::now(),
        )?;
        let req = Self::apply_signed_headers(self.client.get(signed.url.clone()), &signed);
        let resp = req
            .send()
            .await
            .map_err(|e| StorageError::Http(format!("S3 GET {valid_key} failed: {e}")))?;

        match resp.status() {
            StatusCode::NOT_FOUND => Err(StorageError::NotFound(valid_key)),
            StatusCode::RANGE_NOT_SATISFIABLE => {
                let total_size = resp
                    .headers()
                    .get(reqwest::header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_unsatisfied_content_range_total)
                    .unwrap_or(0);
                Err(StorageError::RangeNotSatisfiable { total_size })
            }
            StatusCode::PARTIAL_CONTENT => {
                let content_range = resp
                    .headers()
                    .get(reqwest::header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_content_range_header)
                    .ok_or_else(|| {
                        StorageError::Http(
                            "S3 206 Partial Content response missing valid Content-Range header"
                                .into(),
                        )
                    })?;
                let (start, end_inclusive, total_size) = content_range;
                let content_length = end_inclusive - start + 1;
                let stream: ByteStream =
                    Box::pin(resp.bytes_stream().map_err(std::io::Error::other));
                Ok(RangeSlice {
                    total_size,
                    start,
                    end_inclusive,
                    content_length,
                    is_partial: true,
                    stream,
                })
            }
            StatusCode::OK => {
                let content_length = resp
                    .headers()
                    .get(reqwest::header::CONTENT_LENGTH)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
                    .ok_or_else(|| {
                        StorageError::Http(format!(
                            "S3 GET {valid_key} 200 response missing valid Content-Length header"
                        ))
                    })?;
                let end_inclusive = content_length.saturating_sub(1);
                let stream: ByteStream =
                    Box::pin(resp.bytes_stream().map_err(std::io::Error::other));
                Ok(RangeSlice {
                    total_size: content_length,
                    start: 0,
                    end_inclusive,
                    content_length,
                    is_partial: false,
                    stream,
                })
            }
            status => {
                let body = resp.text().await.unwrap_or_default();
                Err(StorageError::Http(format!(
                    "S3 GET {valid_key} returned {status}: {body}"
                )))
            }
        }
    }

    fn redirect_download_url(
        &self,
        key: &str,
        filename: Option<&str>,
        attachment: bool,
        allow_public_cdn: bool,
        response_content_type: Option<&str>,
    ) -> Result<Option<String>, StorageError> {
        let valid_key = validate_blob_key(key)?;
        if allow_public_cdn && let Some(public_url) = self.config.public_object_url(&valid_key) {
            return Ok(Some(public_url));
        }
        let presigned = self.config.presign_get_url_with_options(
            &valid_key,
            filename,
            attachment,
            response_content_type,
            Utc::now(),
        )?;
        Ok(Some(presigned))
    }

    async fn touch_key(&self, key: &str) -> Result<(), StorageError> {
        let valid_key = validate_blob_key(key)?;
        let Some((_, _, existing_ct)) = self.head_metadata(&valid_key).await? else {
            return Ok(());
        };
        self.touch_key_with_content_type(&valid_key, existing_ct.as_deref())
            .await
    }

    async fn key_mtime(&self, key: &str) -> Result<Option<SystemTime>, StorageError> {
        let valid_key = validate_blob_key(key)?;
        Ok(self
            .head_metadata(&valid_key)
            .await?
            .and_then(|(_, m, _)| m))
    }

    async fn list_cas_files(&self) -> Result<Vec<(String, SystemTime, u64)>, StorageError> {
        const MAX_LIST_PAGES: usize = 10_000;
        let mut out = Vec::new();
        let mut seen_tokens = std::collections::HashSet::new();
        let mut continuation_token: Option<String> = None;

        for _page in 0..MAX_LIST_PAGES {
            let xml = self
                .list_objects_v2_page("sha256/", continuation_token.as_deref())
                .await?;
            let parsed = parse_list_objects_v2_xml(&xml)?;
            if parsed.skipped_missing_metadata > 0 {
                tracing::warn!(
                    skipped = parsed.skipped_missing_metadata,
                    "skipped S3 CAS objects missing LastModified or Size metadata during GC scan"
                );
            }
            out.extend(parsed.objects);
            if !parsed.is_truncated {
                return Ok(out);
            }
            let Some(next_tok) = parsed.next_continuation_token else {
                return Err(StorageError::Http(
                    "S3 ListObjectsV2 truncated response missing NextContinuationToken".into(),
                ));
            };
            if !seen_tokens.insert(next_tok.clone()) {
                return Err(StorageError::Http(
                    "S3 ListObjectsV2 repeated NextContinuationToken".into(),
                ));
            }
            continuation_token = Some(next_tok);
        }

        Err(StorageError::Http(
            "S3 ListObjectsV2 exceeded maximum page limit".into(),
        ))
    }

    async fn list_temp_files(&self) -> Result<Vec<(PathBuf, SystemTime, u64)>, StorageError> {
        let mut out = Vec::new();
        scan_temp_dir(&self.temp_dir, &mut out).await;
        Ok(out)
    }
}

/// Creates a `BlobStore` instance (`LocalFsBlobStore` or `S3BlobStore`) from standard Pixel Arcade
/// environment variables (`STORAGE_BACKEND`, `LIBRARY_ASSET_ROOT`, `SAVES_DIR`, `S3_*`).
pub fn create_blob_store_from_env() -> Result<Arc<dyn BlobStore>, StorageError> {
    let backend = std::env::var("STORAGE_BACKEND")
        .unwrap_or_else(|_| "local".to_string())
        .trim()
        .to_ascii_lowercase();

    match backend.as_str() {
        "" | "local" => {
            let root = std::env::var("LIBRARY_ASSET_ROOT")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "data/library-assets".to_string());

            let saves_dir = std::env::var("SAVES_DIR")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());

            let store = match saves_dir {
                Some(saves) => LocalFsBlobStore::with_saves_dir(root, saves),
                None => LocalFsBlobStore::new(root),
            };
            Ok(Arc::new(store))
        }
        "s3" => {
            let endpoint = std::env::var("S3_ENDPOINT").unwrap_or_default();
            let region = std::env::var("S3_REGION").unwrap_or_else(|_| "auto".to_string());
            let bucket = std::env::var("S3_BUCKET").unwrap_or_default();
            let access_key = std::env::var("S3_ACCESS_KEY").unwrap_or_default();
            let secret_key = std::env::var("S3_SECRET_KEY").unwrap_or_default();
            let public_base_url = std::env::var("S3_PUBLIC_BASE_URL")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());

            let presign_ttl_secs = match std::env::var("S3_PRESIGN_TTL_SECONDS")
                .or_else(|_| std::env::var("S3_PRESIGN_TTL_SECS"))
            {
                Ok(raw) => {
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        3600
                    } else {
                        trimmed
                            .parse::<u64>()
                            .ok()
                            .filter(|&v| v > 0)
                            .ok_or_else(|| {
                                StorageError::Validation(format!(
                                    "invalid S3_PRESIGN_TTL_SECONDS '{trimmed}' (expected positive integer)"
                                ))
                            })?
                    }
                }
                Err(_) => 3600,
            };

            let force_path_style = match std::env::var("S3_FORCE_PATH_STYLE") {
                Ok(raw) => {
                    let trimmed = raw.trim().to_ascii_lowercase();
                    match trimmed.as_str() {
                        "" | "true" | "1" | "yes" | "on" => true,
                        "false" | "0" | "no" | "off" => false,
                        _ => {
                            return Err(StorageError::Validation(format!(
                                "invalid S3_FORCE_PATH_STYLE '{raw}' (expected boolean)"
                            )));
                        }
                    }
                }
                Err(_) => true,
            };

            let staging_dir = std::env::var("S3_STAGING_DIR")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);

            let config = S3Config {
                endpoint,
                region,
                bucket,
                access_key,
                secret_key,
                public_base_url,
                presign_ttl_secs,
                force_path_style,
            };
            let store = match staging_dir {
                Some(dir) => S3BlobStore::with_temp_dir(config, dir)?,
                None => S3BlobStore::new(config)?,
            };
            Ok(Arc::new(store))
        }
        other => Err(StorageError::Validation(format!(
            "unsupported STORAGE_BACKEND '{other}' (expected 'local' or 's3')"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_single_http_ranges() {
        assert_eq!(parse_http_range("bytes=0-9", 100).unwrap(), (0, 9));
        assert_eq!(parse_http_range("bytes=10-19", 100).unwrap(), (10, 19));
        assert_eq!(parse_http_range("bytes=90-", 100).unwrap(), (90, 99));
        assert_eq!(parse_http_range("bytes=-5", 100).unwrap(), (95, 99));
        assert_eq!(parse_http_range("bytes=-250", 100).unwrap(), (0, 99));
        assert_eq!(parse_http_range("bytes=50-500", 100).unwrap(), (50, 99));

        assert!(matches!(
            parse_http_range("bytes=100-110", 100),
            Err(StorageError::RangeNotSatisfiable { total_size: 100 })
        ));
        assert!(matches!(
            parse_http_range("bytes=20-10", 100),
            Err(StorageError::RangeNotSatisfiable { total_size: 100 })
        ));
        assert!(matches!(
            parse_http_range("bytes=-0", 100),
            Err(StorageError::RangeNotSatisfiable { total_size: 100 })
        ));
        assert!(matches!(
            parse_http_range("bytes=0-1, 4-5", 100),
            Err(StorageError::RangeNotSatisfiable { total_size: 100 })
        ));
        assert!(matches!(
            parse_http_range("bytes=0-0", 0),
            Err(StorageError::RangeNotSatisfiable { total_size: 0 })
        ));
    }

    #[test]
    fn validates_safe_posix_blob_keys() {
        assert_eq!(
            validate_blob_key("saves/42/abcdef/slot_0.state").unwrap(),
            "saves/42/abcdef/slot_0.state"
        );
        assert!(validate_blob_key("").is_err());
        assert!(validate_blob_key("../secret").is_err());
        assert!(validate_blob_key("saves/../secret").is_err());
        assert!(validate_blob_key("saves/./slot").is_err());
        assert!(validate_blob_key("saves\\42\\slot").is_err());
        assert!(validate_blob_key("/saves/42").is_err());
        assert!(validate_blob_key("saves/42/").is_err());
    }

    #[test]
    fn validates_content_range_headers_against_underflow_and_bounds() {
        assert_eq!(
            parse_content_range_header("bytes 0-9/100"),
            Some((0, 9, 100))
        );
        assert_eq!(
            parse_content_range_header("Bytes 95-99/100"),
            Some((95, 99, 100))
        );
        // Reject reversed start > end (would otherwise underflow end - start + 1)
        assert_eq!(parse_content_range_header("bytes 50-10/100"), None);
        // Reject end >= total_size or zero total_size
        assert_eq!(parse_content_range_header("bytes 0-100/100"), None);
        assert_eq!(parse_content_range_header("bytes 0-0/0"), None);

        assert_eq!(
            parse_unsatisfied_content_range_total("bytes */150000"),
            Some(150_000)
        );
        assert_eq!(
            parse_unsatisfied_content_range_total("Bytes */42"),
            Some(42)
        );
    }
}
