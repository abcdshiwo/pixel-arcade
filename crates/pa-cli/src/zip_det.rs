use std::collections::HashSet;
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow, bail};
use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
use pa_core::canonical::sha256_hex;
use pa_core::normalize_sha256;
use pa_core::platforms::detect_thumbnail_mime;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter};

const ZIP_LOCAL_FILE_HEADER_SIG: u32 = 0x0403_4b50;
const ZIP_CENTRAL_DIR_HEADER_SIG: u32 = 0x0201_4b50;
const ZIP_EOCD_SIG: u32 = 0x0605_4b50;
const ZIP_EOCD64_LOCATOR_SIG: u32 = 0x0706_4b50;
const ZIP_MAX_COMMENT_BYTES: usize = 0xffff;
const ZIP_UTF8_FLAG: u16 = 0x0800;
const ZIP_UNIX_SYSTEM: u16 = 3;
const ZIP_FILE_TYPE_MASK: u32 = 0o170000;
const ZIP_REGULAR_FILE_MODE: u32 = 0o100000;
const DETERMINISTIC_UNIX_PERMISSIONS: u32 = 0o100644;
const DETERMINISTIC_DOS_TIME: u16 = 0; // 00:00:00
const DETERMINISTIC_DOS_DATE: u16 = 33; // 1980-01-01: ((1980-1980)<<9) | (1<<5) | 1

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpectedZipMember {
    pub name: String,
    pub size: u64,
    pub crc32: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedZipMember {
    pub name: String,
    pub size: u64,
    pub crc32: String,
    pub sha256: String,
}

impl From<&VerifiedZipMember> for ExpectedZipMember {
    fn from(member: &VerifiedZipMember) -> Self {
        Self {
            name: member.name.clone(),
            size: member.size,
            crc32: member.crc32.clone(),
            sha256: member.sha256.clone(),
        }
    }
}

impl From<VerifiedZipMember> for ExpectedZipMember {
    fn from(member: VerifiedZipMember) -> Self {
        Self {
            name: member.name,
            size: member.size,
            crc32: member.crc32,
            sha256: member.sha256,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ArchiveVerificationTarget {
    pub label: String,
    pub path: PathBuf,
    pub expected_archive_sha256: String,
    pub expected_archive_size: u64,
    pub expected_members: Vec<ExpectedZipMember>,
}

/// Validates a safe POSIX relative ZIP member or relative asset path:
/// no `\`, `\0`, leading/trailing `/`, Windows drive prefix, `.`, `..`, or empty segments.
pub fn validate_safe_zip_member_name(name: &str) -> anyhow::Result<()> {
    if name.is_empty() {
        bail!("ZIP member name must be non-empty");
    }
    if name.contains('\\') || name.contains('\0') {
        bail!("ZIP member name contains forbidden backslash or NUL: {name:?}");
    }
    if name.starts_with('/') || name.ends_with('/') {
        bail!(
            "ZIP member name must be a relative file path without leading/trailing slash: {name}"
        );
    }
    let bytes = name.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        bail!("ZIP member name must not use a Windows drive prefix: {name}");
    }
    for segment in name.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            bail!("ZIP member name contains traversal or empty segment: {name}");
        }
    }
    Ok(())
}

pub fn normalize_crc32_hex(value: &str, label: &str) -> anyhow::Result<String> {
    let trimmed = value.trim().to_ascii_lowercase();
    if trimmed.is_empty()
        || trimmed.len() > 8
        || !trimmed
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        bail!("{label} must be a 1..=8 character hexadecimal CRC-32, got {value:?}");
    }
    Ok(format!("{trimmed:0>8}"))
}

fn read_u16_le(bytes: &[u8], offset: usize, label: &str) -> anyhow::Result<u16> {
    let slice = bytes
        .get(
            offset
                ..offset
                    .checked_add(2)
                    .ok_or_else(|| anyhow!("overflow reading {label}"))?,
        )
        .ok_or_else(|| anyhow!("malformed ZIP: truncated while reading {label}"))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(bytes: &[u8], offset: usize, label: &str) -> anyhow::Result<u32> {
    let slice = bytes
        .get(
            offset
                ..offset
                    .checked_add(4)
                    .ok_or_else(|| anyhow!("overflow reading {label}"))?,
        )
        .ok_or_else(|| anyhow!("malformed ZIP: truncated while reading {label}"))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn find_eocd_offset(bytes: &[u8]) -> anyhow::Result<usize> {
    const MIN_EOCD_SIZE: usize = 22;
    if bytes.len() < MIN_EOCD_SIZE {
        bail!(
            "archive is too small to be a valid ZIP ({} bytes)",
            bytes.len()
        );
    }
    let min_offset = bytes
        .len()
        .saturating_sub(MIN_EOCD_SIZE + ZIP_MAX_COMMENT_BYTES);
    for offset in (min_offset..=bytes.len() - MIN_EOCD_SIZE).rev() {
        if read_u32_le(bytes, offset, "EOCD signature")? != ZIP_EOCD_SIG {
            continue;
        }
        let comment_len = read_u16_le(bytes, offset + 20, "EOCD comment length")? as usize;
        if offset + MIN_EOCD_SIZE + comment_len == bytes.len() {
            return Ok(offset);
        }
    }
    bail!("archive is not a valid ZIP file (missing End of Central Directory)");
}

#[derive(Debug)]
struct RawZipCentralEntry {
    name: String,
    flags: u16,
    compression_method: u16,
    crc32: u32,
    compressed_size: u32,
    uncompressed_size: u32,
    local_offset: u32,
}

/// Strictly verifies a single-disk 32-bit deterministic ZIP archive byte-for-byte,
/// matching `commit_batch.js` (`parsePreparedZip`) and `verify_batch.py`.
pub fn verify_prepared_zip_bytes(
    bytes: &[u8],
    expected_members: &[ExpectedZipMember],
) -> anyhow::Result<()> {
    // 1. Validate expected member contracts and strict UTF-8 byte order up front.
    let mut normalized_expected = Vec::with_capacity(expected_members.len());
    for (idx, member) in expected_members.iter().enumerate() {
        validate_safe_zip_member_name(&member.name)
            .with_context(|| format!("invalid expected member #{idx} name"))?;
        if idx > 0 {
            let prev = &expected_members[idx - 1].name;
            match prev.as_bytes().cmp(member.name.as_bytes()) {
                std::cmp::Ordering::Less => {}
                std::cmp::Ordering::Equal => {
                    bail!("duplicate expected ZIP member name: {}", member.name);
                }
                std::cmp::Ordering::Greater => {
                    bail!(
                        "expected ZIP members are not sorted in strict UTF-8 byte order: {:?} > {:?}",
                        prev,
                        member.name
                    );
                }
            }
        }
        if member.size > u32::MAX as u64 {
            bail!(
                "expected ZIP member {} exceeds 32-bit ZIP limit ({} bytes)",
                member.name,
                member.size
            );
        }
        let crc = normalize_crc32_hex(
            &member.crc32,
            &format!("expected CRC32 for {}", member.name),
        )?;
        let sha = normalize_sha256(
            &member.sha256,
            &format!("expected SHA-256 for {}", member.name),
        )
        .map_err(|e| anyhow!(e))?;
        normalized_expected.push((member.name.as_str(), member.size, crc, sha));
    }

    // 2. Parse End of Central Directory (EOCD).
    let eocd_offset = find_eocd_offset(bytes)?;
    if eocd_offset >= 20
        && read_u32_le(bytes, eocd_offset - 20, "ZIP64 locator probe")? == ZIP_EOCD64_LOCATOR_SIG
    {
        bail!("archive uses unsupported ZIP64 layout");
    }

    let disk_number = read_u16_le(bytes, eocd_offset + 4, "EOCD disk number")?;
    let central_disk = read_u16_le(bytes, eocd_offset + 6, "EOCD central directory disk")?;
    let disk_entries = read_u16_le(bytes, eocd_offset + 8, "EOCD disk entries")?;
    let total_entries = read_u16_le(bytes, eocd_offset + 10, "EOCD total entries")?;
    let central_size = read_u32_le(bytes, eocd_offset + 12, "EOCD central directory size")?;
    let central_offset = read_u32_le(bytes, eocd_offset + 16, "EOCD central directory offset")?;
    let comment_len = read_u16_le(bytes, eocd_offset + 20, "EOCD comment length")?;

    if comment_len != 0 {
        bail!("prepared archive has a non-empty ZIP comment ({comment_len} bytes)");
    }
    if disk_number != 0 || central_disk != 0 || disk_entries != total_entries {
        bail!("prepared archive uses unsupported multi-disk ZIP layout");
    }
    if total_entries == 0xffff || central_size == 0xffff_ffff || central_offset == 0xffff_ffff {
        bail!("prepared archive uses unsupported ZIP64 sentinel values");
    }
    let central_end = (central_offset as usize)
        .checked_add(central_size as usize)
        .ok_or_else(|| anyhow!("central directory range overflow"))?;
    if central_end != eocd_offset {
        bail!("prepared archive has an invalid central directory boundary");
    }

    // 3. Parse Central Directory entries and check deterministic metadata & ordering.
    let mut raw_entries: Vec<RawZipCentralEntry> = Vec::with_capacity(total_entries as usize);
    let mut seen_names = HashSet::with_capacity(total_entries as usize);
    let mut cursor = central_offset as usize;
    for index in 0..(total_entries as usize) {
        if cursor + 46 > central_end {
            bail!("central directory entry #{index} is truncated");
        }
        if read_u32_le(bytes, cursor, "central directory signature")? != ZIP_CENTRAL_DIR_HEADER_SIG
        {
            bail!("invalid central directory entry signature at index #{index}");
        }
        let made_by = read_u16_le(bytes, cursor + 4, "version made by")?;
        let flags = read_u16_le(bytes, cursor + 8, "general purpose flags")?;
        let compression_method = read_u16_le(bytes, cursor + 10, "compression method")?;
        let modified_time = read_u16_le(bytes, cursor + 12, "last mod time")?;
        let modified_date = read_u16_le(bytes, cursor + 14, "last mod date")?;
        let crc32 = read_u32_le(bytes, cursor + 16, "CRC-32")?;
        let compressed_size = read_u32_le(bytes, cursor + 20, "compressed size")?;
        let uncompressed_size = read_u32_le(bytes, cursor + 24, "uncompressed size")?;
        let name_len = read_u16_le(bytes, cursor + 28, "file name length")? as usize;
        let extra_len = read_u16_le(bytes, cursor + 30, "extra field length")? as usize;
        let entry_comment_len = read_u16_le(bytes, cursor + 32, "file comment length")? as usize;
        let disk_start = read_u16_le(bytes, cursor + 34, "disk number start")?;
        let external_attrs = read_u32_le(bytes, cursor + 38, "external file attributes")?;
        let local_offset = read_u32_le(bytes, cursor + 42, "local header offset")?;

        let record_end = cursor
            .checked_add(46)
            .and_then(|v| v.checked_add(name_len))
            .and_then(|v| v.checked_add(extra_len))
            .and_then(|v| v.checked_add(entry_comment_len))
            .ok_or_else(|| anyhow!("central directory entry #{index} size overflow"))?;
        if record_end > central_end {
            bail!("central directory entry #{index} extends past central directory");
        }

        let name_bytes = &bytes[cursor + 46..cursor + 46 + name_len];
        let name = std::str::from_utf8(name_bytes)
            .with_context(|| format!("ZIP member #{index} has invalid UTF-8 name"))?
            .to_string();
        validate_safe_zip_member_name(&name)
            .with_context(|| format!("unsafe ZIP member #{index} name"))?;

        if !seen_names.insert(name.clone()) {
            bail!("prepared archive has duplicate ZIP member: {name}");
        }
        if index > 0 {
            let prev_name = &raw_entries[index - 1].name;
            if prev_name.as_bytes() >= name.as_bytes() {
                bail!(
                    "prepared archive members are not sorted in strict UTF-8 byte order: {:?} >= {:?}",
                    prev_name,
                    name
                );
            }
        }

        let host_system = made_by >> 8;
        let unix_file_type = (external_attrs >> 16) & ZIP_FILE_TYPE_MASK;
        if host_system != ZIP_UNIX_SYSTEM || unix_file_type != ZIP_REGULAR_FILE_MODE {
            bail!(
                "prepared archive member {name} is not a regular Unix file (made_by={made_by:#06x}, ext_attr={external_attrs:#010x})"
            );
        }
        if (flags & !ZIP_UTF8_FLAG) != 0 {
            bail!("prepared archive member {name} uses unsupported ZIP flags: {flags:#06x}");
        }
        if compression_method != 0 && compression_method != 8 {
            bail!(
                "prepared archive member {name} uses unsupported compression method: {compression_method}"
            );
        }
        if modified_time != DETERMINISTIC_DOS_TIME || modified_date != DETERMINISTIC_DOS_DATE {
            bail!(
                "prepared archive member {name} timestamp drifted from 1980-01-01 00:00:00 (time={modified_time}, date={modified_date})"
            );
        }
        if extra_len != 0 || entry_comment_len != 0 || disk_start != 0 {
            bail!(
                "prepared archive member {name} contains non-empty extra/comment fields or non-zero disk start"
            );
        }

        raw_entries.push(RawZipCentralEntry {
            name,
            flags,
            compression_method,
            crc32,
            compressed_size,
            uncompressed_size,
            local_offset,
        });
        cursor = record_end;
    }
    if cursor != central_end {
        bail!("prepared archive has trailing bytes inside central directory");
    }

    if raw_entries.len() != normalized_expected.len() {
        bail!(
            "prepared archive member count mismatch: expected {}, got {}",
            normalized_expected.len(),
            raw_entries.len()
        );
    }

    // 4. Verify contiguous Local File Headers match Central Directory entries and expected contracts.
    let mut expected_local_offset: usize = 0;
    for (idx, entry) in raw_entries.iter().enumerate() {
        let (exp_name, exp_size, _, _) = &normalized_expected[idx];
        if entry.name != *exp_name {
            bail!(
                "prepared archive member #{idx} name mismatch: expected {:?}, got {:?}",
                exp_name,
                entry.name
            );
        }
        if entry.local_offset as usize != expected_local_offset {
            bail!(
                "prepared archive member {} has non-canonical local offset {} (expected {})",
                entry.name,
                entry.local_offset,
                expected_local_offset
            );
        }

        let lo = expected_local_offset;
        if lo + 30 > central_offset as usize {
            bail!("local file header for {} is truncated", entry.name);
        }
        if read_u32_le(bytes, lo, "local file header signature")? != ZIP_LOCAL_FILE_HEADER_SIG {
            bail!("invalid local file header signature for {}", entry.name);
        }
        let local_flags = read_u16_le(bytes, lo + 6, "local flags")?;
        let local_method = read_u16_le(bytes, lo + 8, "local compression method")?;
        let local_time = read_u16_le(bytes, lo + 10, "local mod time")?;
        let local_date = read_u16_le(bytes, lo + 12, "local mod date")?;
        let local_crc = read_u32_le(bytes, lo + 14, "local CRC-32")?;
        let local_comp_size = read_u32_le(bytes, lo + 18, "local compressed size")?;
        let local_uncomp_size = read_u32_le(bytes, lo + 22, "local uncompressed size")?;
        let local_name_len = read_u16_le(bytes, lo + 26, "local name length")? as usize;
        let local_extra_len = read_u16_le(bytes, lo + 28, "local extra length")? as usize;

        let data_offset = lo
            .checked_add(30)
            .and_then(|v| v.checked_add(local_name_len))
            .and_then(|v| v.checked_add(local_extra_len))
            .ok_or_else(|| anyhow!("local header size overflow for {}", entry.name))?;
        let next_local_offset = data_offset
            .checked_add(entry.compressed_size as usize)
            .ok_or_else(|| anyhow!("local payload range overflow for {}", entry.name))?;
        if next_local_offset > central_offset as usize {
            bail!(
                "local payload for {} overlaps central directory",
                entry.name
            );
        }

        let local_name = std::str::from_utf8(&bytes[lo + 30..lo + 30 + local_name_len])
            .with_context(|| format!("local header for {} has invalid UTF-8 name", entry.name))?;
        if local_name != entry.name
            || local_flags != entry.flags
            || local_method != entry.compression_method
            || local_time != DETERMINISTIC_DOS_TIME
            || local_date != DETERMINISTIC_DOS_DATE
            || local_crc != entry.crc32
            || local_comp_size != entry.compressed_size
            || local_uncomp_size != entry.uncompressed_size
            || local_extra_len != 0
        {
            bail!(
                "local file header for {} does not match central directory deterministic contract",
                entry.name
            );
        }
        if entry.uncompressed_size as u64 != *exp_size {
            bail!(
                "prepared archive member {} header size mismatch: expected {}, header claims {}",
                entry.name,
                exp_size,
                entry.uncompressed_size
            );
        }
        expected_local_offset = next_local_offset;
    }
    if expected_local_offset != central_offset as usize {
        bail!("prepared archive has trailing bytes between local entries and central directory");
    }

    // 5. Decompress each member with a hard size cap (`expected.size + 1`) to block ZIP bombs,
    //    then verify hardware-accelerated CRC-32 and SHA-256.
    let mut archive =
        ZipArchive::new(Cursor::new(bytes)).context("failed to open ZIP archive reader")?;
    for (idx, entry) in raw_entries.iter().enumerate() {
        let (exp_name, exp_size, exp_crc, exp_sha) = &normalized_expected[idx];
        let zip_file = archive
            .by_index(idx)
            .with_context(|| format!("failed to open ZIP member #{idx} ({exp_name})"))?;

        if let Some(dt) = zip_file.last_modified()
            && (
                dt.year(),
                dt.month(),
                dt.day(),
                dt.hour(),
                dt.minute(),
                dt.second(),
            ) != (1980, 1, 1, 0, 0, 0)
        {
            bail!("ZIP member {exp_name} timestamp is not 1980-01-01 00:00:00");
        }

        let max_read = exp_size.saturating_add(1);
        let prealloc = (*exp_size).min(16 * 1024 * 1024) as usize;
        let mut data = Vec::with_capacity(prealloc);
        zip_file
            .take(max_read)
            .read_to_end(&mut data)
            .with_context(|| format!("failed to decompress ZIP member {exp_name}"))?;

        if data.len() as u64 > *exp_size {
            bail!(
                "ZIP member {exp_name} decompressed beyond expected size {} (zip-bomb cap triggered)",
                exp_size
            );
        }
        if data.len() as u64 != *exp_size {
            bail!(
                "ZIP member {exp_name} decompressed size mismatch: expected {}, got {}",
                exp_size,
                data.len()
            );
        }

        let crc_num = crc32fast::hash(&data);
        if crc_num != entry.crc32 {
            bail!(
                "ZIP member {exp_name} CRC32 does not match header: header={:08x}, actual={crc_num:08x}",
                entry.crc32
            );
        }
        let actual_crc = format!("{crc_num:08x}");
        if actual_crc != *exp_crc {
            bail!("ZIP member {exp_name} CRC32 mismatch: expected {exp_crc}, got {actual_crc}");
        }

        let actual_sha = sha256_hex(&data);
        if actual_sha != *exp_sha {
            bail!("ZIP member {exp_name} SHA-256 mismatch: expected {exp_sha}, got {actual_sha}");
        }
    }

    Ok(())
}

/// Builds a Deflate-compressed single-disk 32-bit deterministic ZIP archive:
/// - members strictly sorted by UTF-8 byte order
/// - fixed DOS timestamp `1980-01-01 00:00:00` (`DateTime::default()`)
/// - Unix regular-file permissions `0o100644`
/// - zero extra fields, zero archive/member comments
pub fn build_deterministic_zip(
    members: &[(String, Vec<u8>)],
) -> anyhow::Result<(Vec<u8>, Vec<VerifiedZipMember>)> {
    let mut indexed: Vec<(&str, &[u8])> = Vec::with_capacity(members.len());
    for (name, data) in members {
        validate_safe_zip_member_name(name)?;
        if data.len() as u64 > u32::MAX as u64 {
            bail!("ZIP member {name} exceeds 32-bit ZIP size limit");
        }
        indexed.push((name.as_str(), data.as_slice()));
    }

    indexed.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    for window in indexed.windows(2) {
        if window[0].0 == window[1].0 {
            bail!("duplicate ZIP member name: {}", window[0].0);
        }
    }

    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .last_modified_time(DateTime::default())
        .unix_permissions(DETERMINISTIC_UNIX_PERMISSIONS)
        .large_file(false);

    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    writer.set_raw_comment(Box::default());

    let mut verified_members = Vec::with_capacity(indexed.len());
    for (name, data) in indexed {
        writer
            .start_file(name, options)
            .with_context(|| format!("failed to start deterministic ZIP member {name}"))?;
        writer
            .write_all(data)
            .with_context(|| format!("failed to write deterministic ZIP member {name}"))?;

        let crc = crc32fast::hash(data);
        let sha256 = sha256_hex(data);
        verified_members.push(VerifiedZipMember {
            name: name.to_string(),
            size: data.len() as u64,
            crc32: format!("{crc:08x}"),
            sha256,
        });
    }

    let cursor = writer
        .finish()
        .context("failed to finalize deterministic ZIP writer")?;
    let zip_bytes = cursor.into_inner();
    Ok((zip_bytes, verified_members))
}

fn verify_single_archive_target(target: &ArchiveVerificationTarget) -> anyhow::Result<()> {
    let expected_outer_sha = normalize_sha256(
        &target.expected_archive_sha256,
        &format!("expected archive SHA-256 for {}", target.label),
    )
    .map_err(|e| anyhow!(e))?;

    let meta = fs::symlink_metadata(&target.path).with_context(|| {
        format!(
            "missing archive file for {}: {}",
            target.label,
            target.path.display()
        )
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        bail!(
            "archive for {} must be a regular non-symlink file: {}",
            target.label,
            target.path.display()
        );
    }
    if meta.len() != target.expected_archive_size {
        bail!(
            "archive outer file size mismatch for {}: expected {}, got {}",
            target.label,
            target.expected_archive_size,
            meta.len()
        );
    }

    let bytes = fs::read(&target.path).with_context(|| {
        format!(
            "failed to read archive for {}: {}",
            target.label,
            target.path.display()
        )
    })?;
    if bytes.len() as u64 != target.expected_archive_size {
        bail!(
            "archive file size changed while reading {}: expected {}, got {}",
            target.label,
            target.expected_archive_size,
            bytes.len()
        );
    }

    let actual_outer_sha = sha256_hex(&bytes);
    if actual_outer_sha != expected_outer_sha {
        bail!(
            "archive outer SHA-256 mismatch for {}: expected {}, got {}",
            target.label,
            expected_outer_sha,
            actual_outer_sha
        );
    }

    verify_prepared_zip_bytes(&bytes, &target.expected_members).with_context(|| {
        format!(
            "inner deterministic ZIP verification failed for {}",
            target.label
        )
    })?;

    Ok(())
}

/// Verifies outer file size + SHA-256 and inner deterministic ZIP structure/members
/// across all CPU cores simultaneously via Rayon.
pub fn verify_archives_parallel(targets: &[ArchiveVerificationTarget]) -> anyhow::Result<()> {
    targets
        .par_iter()
        .try_for_each(verify_single_archive_target)
}

/// Resolves all buildable (non-`blocked`, non-`unsupported`) archives from an
/// `ImportBatchManifest` inside `batch_root` and verifies them in parallel across all cores.
pub fn verify_manifest_archives_parallel(
    batch_root: &Path,
    manifest: &crate::manifest::ImportBatchManifest,
) -> anyhow::Result<usize> {
    let root_meta = fs::symlink_metadata(batch_root)
        .with_context(|| format!("failed to stat batch root {}", batch_root.display()))?;
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        bail!(
            "batch root must be a regular non-symlink directory: {}",
            batch_root.display()
        );
    }

    let state_by_id: std::collections::HashMap<&str, &str> = manifest
        .candidate_resolutions
        .iter()
        .map(|r| (r.candidate_id.as_str(), r.state.as_str()))
        .collect();

    let mut targets = Vec::new();
    for archive in &manifest.archives {
        let state = state_by_id
            .get(archive.candidate_id.as_str())
            .copied()
            .ok_or_else(|| anyhow!("missing resolution for candidate {}", archive.candidate_id))?;
        if matches!(state, "blocked" | "unsupported") {
            continue;
        }
        validate_safe_zip_member_name(&archive.archive_path).with_context(|| {
            format!(
                "unsafe archivePath {:?} for candidate {}",
                archive.archive_path, archive.candidate_id
            )
        })?;
        let sha = archive.archive_sha256.as_ref().ok_or_else(|| {
            anyhow!(
                "buildable candidate {} is missing archiveSha256",
                archive.candidate_id
            )
        })?;

        let mut resolved = batch_root.to_path_buf();
        for seg in archive.archive_path.split('/') {
            resolved.push(seg);
        }

        let expected_members = archive
            .members
            .iter()
            .map(|m| ExpectedZipMember {
                name: m.name.clone(),
                size: m.size,
                crc32: m.crc32.clone(),
                sha256: m.sha256.clone(),
            })
            .collect();

        targets.push(ArchiveVerificationTarget {
            label: format!("{} ({})", archive.candidate_id, archive.archive_path),
            path: resolved,
            expected_archive_sha256: sha.clone(),
            expected_archive_size: archive.archive_size,
            expected_members,
        });
    }

    let count = targets.len();
    verify_archives_parallel(&targets)?;
    Ok(count)
}

/// Minimal fallback decoder for uncompressed Windows BITMAPINFOHEADER BMPs
/// (8-bit indexed, 24-bit BGR, 32-bit BGRA, bottom-up or top-down) in case the
/// workspace `image` crate was compiled without the optional `bmp` feature.
fn decode_uncompressed_bmp_fallback(bytes: &[u8]) -> anyhow::Result<DynamicImage> {
    if bytes.len() < 54 || &bytes[0..2] != b"BM" {
        bail!("invalid BMP header");
    }
    let pixel_offset = u32::from_le_bytes(bytes[10..14].try_into().unwrap()) as usize;
    let dib_header_size = u32::from_le_bytes(bytes[14..18].try_into().unwrap()) as usize;
    if dib_header_size < 40 || bytes.len() < 14 + dib_header_size {
        bail!("unsupported BMP DIB header size: {dib_header_size}");
    }
    let width_i32 = i32::from_le_bytes(bytes[18..22].try_into().unwrap());
    let height_i32 = i32::from_le_bytes(bytes[22..26].try_into().unwrap());
    let planes = u16::from_le_bytes(bytes[26..28].try_into().unwrap());
    let bpp = u16::from_le_bytes(bytes[28..30].try_into().unwrap());
    let compression = u32::from_le_bytes(bytes[30..34].try_into().unwrap());
    let colors_used = u32::from_le_bytes(bytes[46..50].try_into().unwrap()) as usize;

    if planes != 1 {
        bail!("invalid BMP plane count: {planes}");
    }
    // BI_RGB = 0, BI_BITFIELDS = 3 (only standard 32-bit BGRA supported in fallback)
    if compression != 0 && !(compression == 3 && bpp == 32) {
        bail!("compressed BMP ({compression}) is not supported");
    }
    if width_i32 <= 0 || height_i32 == 0 || height_i32 == i32::MIN {
        bail!("invalid BMP dimensions: {width_i32}x{height_i32}");
    }
    let width = width_i32 as u32;
    let top_down = height_i32 < 0;
    let height = height_i32.unsigned_abs();
    if width > 16_384 || height > 16_384 {
        bail!("BMP dimensions exceed safety limit: {width}x{height}");
    }

    let palette_offset = 14 + dib_header_size;
    let row_stride = ((width as usize) * (bpp as usize)).div_ceil(32) * 4;
    let required_end = pixel_offset
        .checked_add(
            row_stride
                .checked_mul(height as usize)
                .ok_or_else(|| anyhow!("BMP pixel buffer overflow"))?,
        )
        .ok_or_else(|| anyhow!("BMP offset overflow"))?;
    if required_end > bytes.len() || pixel_offset < palette_offset {
        bail!("BMP pixel data is truncated");
    }

    let mut img = RgbImage::new(width, height);
    match bpp {
        24 => {
            for row in 0..height {
                let src_row = if top_down { row } else { height - 1 - row } as usize;
                let row_start = pixel_offset + src_row * row_stride;
                for x in 0..width {
                    let px = row_start + (x as usize) * 3;
                    img.put_pixel(x, row, Rgb([bytes[px + 2], bytes[px + 1], bytes[px]]));
                }
            }
        }
        32 => {
            for row in 0..height {
                let src_row = if top_down { row } else { height - 1 - row } as usize;
                let row_start = pixel_offset + src_row * row_stride;
                for x in 0..width {
                    let px = row_start + (x as usize) * 4;
                    img.put_pixel(x, row, Rgb([bytes[px + 2], bytes[px + 1], bytes[px]]));
                }
            }
        }
        8 => {
            let palette_entries = if colors_used == 0 {
                256
            } else {
                colors_used.min(256)
            };
            let palette_end = palette_offset + palette_entries * 4;
            if palette_end > pixel_offset || palette_end > bytes.len() {
                bail!("BMP 8-bit color palette is truncated");
            }
            for row in 0..height {
                let src_row = if top_down { row } else { height - 1 - row } as usize;
                let row_start = pixel_offset + src_row * row_stride;
                for x in 0..width {
                    let idx = bytes[row_start + x as usize] as usize;
                    if idx >= palette_entries {
                        bail!("BMP palette index {idx} out of range ({palette_entries})");
                    }
                    let c = palette_offset + idx * 4;
                    img.put_pixel(x, row, Rgb([bytes[c + 2], bytes[c + 1], bytes[c]]));
                }
            }
        }
        other => bail!("unsupported BMP bit depth: {other}"),
    }

    Ok(DynamicImage::ImageRgb8(img))
}

/// Decodes PNG / JPEG / BMP / GIF / WebP bytes into memory and encodes a lossless RGB WebP image.
pub fn transcode_thumbnail_to_webp(image_bytes: &[u8]) -> anyhow::Result<Vec<u8>> {
    if image_bytes.is_empty() {
        bail!("thumbnail image bytes cannot be empty");
    }
    let decoded = match image::load_from_memory(image_bytes) {
        Ok(img) => img,
        Err(err) if image_bytes.starts_with(b"BM") => decode_uncompressed_bmp_fallback(image_bytes)
            .with_context(|| format!("failed to decode BMP thumbnail (image error: {err})"))?,
        Err(err) => return Err(err).context("failed to decode thumbnail image from memory"),
    };

    let rgb_image = DynamicImage::ImageRgb8(decoded.to_rgb8());
    let mut out = Vec::new();
    rgb_image
        .write_to(&mut Cursor::new(&mut out), ImageFormat::WebP)
        .context("failed to encode thumbnail to WebP")?;

    if detect_thumbnail_mime(&out) != Some("image/webp") {
        bail!("encoded WebP output failed RIFF/WEBP magic check");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};
    use tempfile::TempDir;

    type RawZipEntry<'a> = (&'a str, &'a [u8], u16, u16, u16, Option<u32>);

    fn craft_raw_zip(entries: &[RawZipEntry<'_>], archive_comment: &[u8]) -> Vec<u8> {
        // entries: (name, raw_or_compressed_payload, method, dos_time, dos_date, override_uncomp_size)
        let mut local = Vec::new();
        let mut central = Vec::new();

        for &(name, payload, method, dos_time, dos_date, override_uncomp) in entries {
            let local_offset = local.len() as u32;
            let name_bytes = name.as_bytes();
            let crc = if method == 0 {
                crc32fast::hash(payload)
            } else {
                0
            };
            let comp_size = payload.len() as u32;
            let uncomp_size = override_uncomp.unwrap_or(payload.len() as u32);

            // Local file header (30 bytes + name)
            local.extend_from_slice(&ZIP_LOCAL_FILE_HEADER_SIG.to_le_bytes());
            local.extend_from_slice(&20u16.to_le_bytes()); // version needed
            local.extend_from_slice(&0u16.to_le_bytes()); // flags
            local.extend_from_slice(&method.to_le_bytes());
            local.extend_from_slice(&dos_time.to_le_bytes());
            local.extend_from_slice(&dos_date.to_le_bytes());
            local.extend_from_slice(&crc.to_le_bytes());
            local.extend_from_slice(&comp_size.to_le_bytes());
            local.extend_from_slice(&uncomp_size.to_le_bytes());
            local.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            local.extend_from_slice(&0u16.to_le_bytes()); // extra len
            local.extend_from_slice(name_bytes);
            local.extend_from_slice(payload);

            // Central directory header (46 bytes + name)
            central.extend_from_slice(&ZIP_CENTRAL_DIR_HEADER_SIG.to_le_bytes());
            central.extend_from_slice(&0x0314u16.to_le_bytes()); // Unix
            central.extend_from_slice(&20u16.to_le_bytes()); // version needed
            central.extend_from_slice(&0u16.to_le_bytes()); // flags
            central.extend_from_slice(&method.to_le_bytes());
            central.extend_from_slice(&dos_time.to_le_bytes());
            central.extend_from_slice(&dos_date.to_le_bytes());
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&comp_size.to_le_bytes());
            central.extend_from_slice(&uncomp_size.to_le_bytes());
            central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes()); // extra len
            central.extend_from_slice(&0u16.to_le_bytes()); // comment len
            central.extend_from_slice(&0u16.to_le_bytes()); // disk start
            central.extend_from_slice(&0u16.to_le_bytes()); // internal attr
            central.extend_from_slice(&(DETERMINISTIC_UNIX_PERMISSIONS << 16).to_le_bytes());
            central.extend_from_slice(&local_offset.to_le_bytes());
            central.extend_from_slice(name_bytes);
        }

        let central_offset = local.len() as u32;
        let central_size = central.len() as u32;
        let count = entries.len() as u16;

        let mut out = local;
        out.extend_from_slice(&central);
        out.extend_from_slice(&ZIP_EOCD_SIG.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&central_size.to_le_bytes());
        out.extend_from_slice(&central_offset.to_le_bytes());
        out.extend_from_slice(&(archive_comment.len() as u16).to_le_bytes());
        out.extend_from_slice(archive_comment);
        out
    }

    #[test]
    fn roundtrips_deterministic_zip_and_enforces_utf8_byte_order() {
        let input_a = vec![
            ("z_rom.bin".to_string(), b"omega-payload".to_vec()),
            ("41_19.12c".to_string(), b"underscore-rom".to_vec()),
            ("41-1m.3a".to_string(), b"hyphen-rom".to_vec()),
            (" nested/sub.rom".trim().to_string(), vec![0xaa; 1024]),
        ];
        let mut input_b = input_a.clone();
        input_b.reverse();

        let (zip_a, members_a) = build_deterministic_zip(&input_a).unwrap();
        let (zip_b, members_b) = build_deterministic_zip(&input_b).unwrap();

        assert_eq!(
            zip_a, zip_b,
            "deterministic ZIP output must be order-invariant"
        );
        assert_eq!(members_a, members_b);
        assert_eq!(
            members_a
                .iter()
                .map(|m| m.name.as_str())
                .collect::<Vec<_>>(),
            vec!["41-1m.3a", "41_19.12c", "nested/sub.rom", "z_rom.bin"]
        );

        let expected: Vec<ExpectedZipMember> = members_a.iter().map(Into::into).collect();
        verify_prepared_zip_bytes(&zip_a, &expected).unwrap();
    }

    #[test]
    fn rejects_path_traversal_and_unsafe_member_names() {
        for bad in [
            "",
            "../evil.rom",
            "sub/../evil.rom",
            "/abs.rom",
            "dir/",
            "dir\\file.rom",
            "C:/evil.rom",
            "./file.rom",
            "dir//file.rom",
            "bad\0name.rom",
        ] {
            assert!(
                validate_safe_zip_member_name(bad).is_err(),
                "accepted {bad:?}"
            );
            assert!(
                build_deterministic_zip(&[(bad.to_string(), b"x".to_vec())]).is_err(),
                "builder accepted {bad:?}"
            );
        }

        // Also craft raw ZIP bytes containing `../evil` directly in headers
        let payload = b"evil";
        let raw_traversal = craft_raw_zip(&[("../evil", payload, 0, 0, 33, None)], b"");
        let exp = vec![ExpectedZipMember {
            name: "../evil".into(),
            size: 4,
            crc32: format!("{:08x}", crc32fast::hash(payload)),
            sha256: sha256_hex(payload),
        }];
        assert!(verify_prepared_zip_bytes(&raw_traversal, &exp).is_err());
    }

    #[test]
    fn rejects_unsorted_members_tampered_hashes_timestamps_and_comments() {
        let (good_zip, verified) = build_deterministic_zip(&[
            ("a.rom".into(), b"alpha".to_vec()),
            ("b.rom".into(), b"bravo".to_vec()),
        ])
        .unwrap();
        let good_expected: Vec<ExpectedZipMember> = verified.iter().map(Into::into).collect();

        // Tampered CRC32
        let mut bad_crc = good_expected.clone();
        bad_crc[0].crc32 = "deadbeef".into();
        assert!(verify_prepared_zip_bytes(&good_zip, &bad_crc).is_err());

        // Tampered SHA-256
        let mut bad_sha = good_expected.clone();
        bad_sha[1].sha256 = "f".repeat(64);
        assert!(verify_prepared_zip_bytes(&good_zip, &bad_sha).is_err());

        // Unsorted members inside raw ZIP
        let unsorted_raw = craft_raw_zip(
            &[
                ("b.rom", b"bravo", 0, 0, 33, None),
                ("a.rom", b"alpha", 0, 0, 33, None),
            ],
            b"",
        );
        assert!(verify_prepared_zip_bytes(&unsorted_raw, &good_expected).is_err());

        // Non-empty archive comment
        let commented_raw =
            craft_raw_zip(&[("a.rom", b"alpha", 0, 0, 33, None)], b"sneaky-comment");
        assert!(verify_prepared_zip_bytes(&commented_raw, &good_expected[..1]).is_err());

        // Drifted DOS timestamp
        let bad_time_raw = craft_raw_zip(&[("a.rom", b"alpha", 0, 12, 33, None)], b"");
        assert!(verify_prepared_zip_bytes(&bad_time_raw, &good_expected[..1]).is_err());
    }

    #[test]
    fn blocks_forged_header_zip_bomb_at_expected_size_plus_one() {
        // Build a real deflate-compressed 128 KiB payload via build_deterministic_zip,
        // then extract its raw deflate slice and forge both headers to claim size = 16!
        let big_payload = vec![0x42u8; 128 * 1024];
        let (legit_big_zip, _) =
            build_deterministic_zip(&[("bomb.bin".into(), big_payload)]).unwrap();

        let local_name_len = u16::from_le_bytes([legit_big_zip[26], legit_big_zip[27]]) as usize;
        let local_extra_len = u16::from_le_bytes([legit_big_zip[28], legit_big_zip[29]]) as usize;
        let comp_size = u32::from_le_bytes(legit_big_zip[18..22].try_into().unwrap()) as usize;
        let data_start = 30 + local_name_len + local_extra_len;
        let raw_deflate = &legit_big_zip[data_start..data_start + comp_size];

        let forged_bomb = craft_raw_zip(&[("bomb.bin", raw_deflate, 8, 0, 33, Some(16))], b"");
        let small = vec![0x42u8; 16];
        let expected = vec![ExpectedZipMember {
            name: "bomb.bin".into(),
            size: 16,
            crc32: format!("{:08x}", crc32fast::hash(&small)),
            sha256: sha256_hex(&small),
        }];

        let err = verify_prepared_zip_bytes(&forged_bomb, &expected)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("zip-bomb") || err.contains("beyond expected size"),
            "unexpected error for zip bomb: {err}"
        );
    }

    #[test]
    fn verifies_archives_in_parallel_and_catches_outer_or_inner_tampering() {
        let dir = TempDir::new().unwrap();
        let mut targets = Vec::new();

        for i in 0..24 {
            let members = vec![
                (format!("rom_{i:02}_a.bin"), vec![i as u8; 256]),
                (
                    format!("rom_{i:02}_b.bin"),
                    format!("payload-{i}").into_bytes(),
                ),
            ];
            let (zip_bytes, verified) = build_deterministic_zip(&members).unwrap();
            let path = dir.path().join(format!("set_{i:02}.zip"));
            fs::write(&path, &zip_bytes).unwrap();

            targets.push(ArchiveVerificationTarget {
                label: format!("set_{i:02}"),
                path,
                expected_archive_sha256: sha256_hex(&zip_bytes),
                expected_archive_size: zip_bytes.len() as u64,
                expected_members: verified.into_iter().map(Into::into).collect(),
            });
        }

        verify_archives_parallel(&targets).unwrap();

        // Tamper inner expected CRC on target #11
        let mut bad_inner = targets.clone();
        bad_inner[11].expected_members[0].crc32 = "00000000".into();
        assert!(verify_archives_parallel(&bad_inner).is_err());

        // Tamper outer file on disk for target #17
        let mut raw = fs::read(&targets[17].path).unwrap();
        raw[0] ^= 0xff;
        fs::write(&targets[17].path, &raw).unwrap();
        assert!(verify_archives_parallel(&targets).is_err());
    }

    #[test]
    fn transcodes_png_jpeg_bmp_gif_and_webp_to_webp() {
        let img: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::from_fn(8, 6, |x, y| {
            Rgba([(x * 30) as u8, (y * 40) as u8, 180, 255])
        });
        let dyn_img = DynamicImage::ImageRgba8(img);

        for fmt in [
            ImageFormat::Png,
            ImageFormat::Jpeg,
            ImageFormat::Gif,
            ImageFormat::WebP,
        ] {
            let mut encoded = Vec::new();
            dyn_img
                .write_to(&mut Cursor::new(&mut encoded), fmt)
                .unwrap();
            let webp = transcode_thumbnail_to_webp(&encoded).unwrap();
            assert_eq!(detect_thumbnail_mime(&webp), Some("image/webp"));
            let roundtrip = image::load_from_memory(&webp).unwrap();
            assert_eq!((roundtrip.width(), roundtrip.height()), (8, 6));
        }

        // Also craft a real 24-bit uncompressed Windows BMP (4x3) and verify BMP -> WebP!
        let width: u32 = 4;
        let height: u32 = 3;
        let row_stride: u32 = 12; // 4 * 3 bytes, already 4-byte aligned
        let pixel_bytes = (row_stride * height) as usize;
        let file_size = 54 + pixel_bytes as u32;
        let mut bmp = Vec::with_capacity(file_size as usize);
        bmp.extend_from_slice(b"BM");
        bmp.extend_from_slice(&file_size.to_le_bytes());
        bmp.extend_from_slice(&0u32.to_le_bytes());
        bmp.extend_from_slice(&54u32.to_le_bytes()); // pixel offset
        bmp.extend_from_slice(&40u32.to_le_bytes()); // BITMAPINFOHEADER
        bmp.extend_from_slice(&(width as i32).to_le_bytes());
        bmp.extend_from_slice(&(height as i32).to_le_bytes());
        bmp.extend_from_slice(&1u16.to_le_bytes()); // planes
        bmp.extend_from_slice(&24u16.to_le_bytes()); // 24 bpp
        bmp.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
        bmp.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
        bmp.extend_from_slice(&2835u32.to_le_bytes());
        bmp.extend_from_slice(&2835u32.to_le_bytes());
        bmp.extend_from_slice(&0u32.to_le_bytes());
        bmp.extend_from_slice(&0u32.to_le_bytes());
        bmp.extend_from_slice(&vec![0x7fu8; pixel_bytes]);

        let webp_from_bmp = transcode_thumbnail_to_webp(&bmp).unwrap();
        assert_eq!(detect_thumbnail_mime(&webp_from_bmp), Some("image/webp"));
        let decoded_bmp = image::load_from_memory(&webp_from_bmp).unwrap();
        assert_eq!((decoded_bmp.width(), decoded_bmp.height()), (4, 3));
    }
}
