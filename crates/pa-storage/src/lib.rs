pub mod blob;
pub mod core_seed;
pub mod crypto;
pub mod db;
pub mod error;
pub mod s3_sigv4;

pub use blob::{
    BlobStore, ByteRangeRequest, ByteStream, LocalFsBlobStore, RangeSlice, S3BlobStore,
    STREAM_CHUNK_CAPACITY, StoredCasBlob, cas_key_for_sha256, create_blob_store_from_env,
    parse_http_range, validate_blob_key,
};
pub use core_seed::seed_builtin_cores;
pub use crypto::{VerifyOutcome, hash_password, hash_password_bcrypt_cost, verify_password};
pub use db::{
    AssetRow, connect_pool, connect_pool_with_statement_timeout, count_asset_references,
    ensure_asset_record, ensure_initial_admin, run_migrations,
};
pub use error::StorageError;
pub use s3_sigv4::{
    EMPTY_PAYLOAD_SHA256, S3Config, SignedS3Request, UNSIGNED_PAYLOAD, aws_uri_encode,
    derive_sigv4_signing_key, hmac_sha256,
};

pub fn storage_ready() -> bool {
    pa_core::is_valid_sha256_hex(&"0".repeat(64))
}
