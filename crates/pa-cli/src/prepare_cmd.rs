use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, anyhow, bail};
use pa_core::canonical::{canonicalize_library_json, hash_canonical_library_json, sha256_hex};
use pa_core::normalize_sha256;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use zip::ZipArchive;

use crate::batch_cmd::verify_batch;
use crate::manifest::{
    AuxiliaryEvidenceRecord, CandidateContractRow, CandidateResolution, ImportBatchManifest,
    MANIFEST_KIND, MANIFEST_SCHEMA_VERSION, ManifestArchiveMember, ManifestArchiveMount,
    ManifestArchiveRecord, ManifestColdSource, ManifestContractHashes, ManifestThumbnailRecord,
    ManifestThumbnailSource, SaveSampleCandidateTarget, SaveSampleEvidenceRecord,
    SourceInventorySummary, VerifiedContractLedger, contract_thumbnail_match_kind,
    load_and_verify_contract_ledger,
};
use crate::zip_det::{
    build_deterministic_zip, transcode_thumbnail_to_webp, validate_safe_zip_member_name,
};

const PRODUCTION_CANDIDATE_CONTRACT_KIND: &str = "hash-pinned-non-rom-candidate-ledger";
const PRODUCTION_SOURCE_CONTRACT_KIND: &str = "hash-pinned-authoritative-audit-inputs";

const MAME2003_EPM_SHORTNAMES: &[&str] = &[
    "avspa",
    "avspu",
    "ddtodh",
    "dino",
    "ecofghtru",
    "hsf2a",
    "mbomberj",
    "pzloop2",
    "pzloop2j",
];

#[derive(Debug, Clone)]
pub struct PrepareBatchOptions {
    pub source_root: PathBuf,
    pub cold_source: PathBuf,
    pub contracts_dir: PathBuf,
    pub output_dir: PathBuf,
    pub batch_id: Option<String>,
    pub dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrepareBatchReport {
    pub ok: bool,
    pub kind: String,
    pub batch_id: String,
    pub manifest_sha256: String,
    pub dry_run: bool,
    pub noop: bool,
    pub created: bool,
    pub candidate_rows: usize,
    pub generated_archives: usize,
    pub thumbnail_sources: usize,
    pub blocked: usize,
    pub unverified: usize,
    pub source_files: usize,
    pub source_bytes: u64,
}

fn ensure_regular_file(path: &Path, label: &str) -> anyhow::Result<()> {
    let meta = fs::symlink_metadata(path)
        .with_context(|| format!("{label} is missing: {}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        bail!(
            "{label} must be a regular non-symlink file: {}",
            path.display()
        );
    }
    Ok(())
}

fn ensure_regular_dir(path: &Path, label: &str) -> anyhow::Result<()> {
    let meta = fs::symlink_metadata(path)
        .with_context(|| format!("{label} directory is missing: {}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        bail!(
            "{label} must be a regular non-symlink directory: {}",
            path.display()
        );
    }
    Ok(())
}

fn validate_single_path_segment(segment: &str, label: &str) -> anyhow::Result<()> {
    if segment.is_empty()
        || segment == "."
        || segment == ".."
        || segment.contains('/')
        || segment.contains('\\')
        || segment.contains('\0')
    {
        bail!("{label} must be a single safe path segment, got {segment:?}");
    }
    Ok(())
}

/// Streams a file in 64 KiB chunks to compute its SHA-256 hex digest and exact byte length
/// with constant memory usage (even for multi-gigabyte cold-source archives).
fn stream_sha256_file(path: &Path, label: &str) -> anyhow::Result<(String, u64)> {
    ensure_regular_file(path, label)?;
    let mut file =
        File::open(path).with_context(|| format!("failed to open {label}: {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total: u64 = 0;

    loop {
        let n = file
            .read(&mut buf)
            .with_context(|| format!("failed reading {label}: {}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }

    let final_meta = file.metadata()?;
    if final_meta.len() != total {
        bail!("{label} size changed while hashing: {}", path.display());
    }

    Ok((hex::encode(hasher.finalize()), total))
}

fn assert_production_contract(ledger: &VerifiedContractLedger) -> anyhow::Result<()> {
    let cand_kind = ledger.candidates_doc.contract_kind.as_deref();
    let src_kind = ledger
        .sources_raw
        .get("contractKind")
        .and_then(Value::as_str);

    let is_prod_cand = cand_kind == Some(PRODUCTION_CANDIDATE_CONTRACT_KIND);
    let is_prod_src = src_kind == Some(PRODUCTION_SOURCE_CONTRACT_KIND);
    if is_prod_cand != is_prod_src {
        bail!("production candidate and source contract kinds must be paired");
    }
    if !is_prod_cand {
        return Ok(());
    }

    let rows = &ledger.candidates_doc.rows;
    if rows.len() != 656 {
        bail!(
            "production candidate ledger must contain exactly 656 rows, got {}",
            rows.len()
        );
    }

    let runtime_scoped: HashSet<&str> = rows
        .iter()
        .map(|r| r.runtime_contract_fingerprint.as_str())
        .collect();
    let raw_identities: HashSet<&str> = rows
        .iter()
        .map(|r| r.raw_content_contract_sha256.as_str())
        .collect();
    if runtime_scoped.len() != 655 || raw_identities.len() != 654 {
        bail!(
            "production candidate ledger 656/655/654 invariant mismatch: got {}/{}/{}",
            rows.len(),
            runtime_scoped.len(),
            raw_identities.len()
        );
    }

    let mut rel_totals: BTreeMap<&str, u64> = BTreeMap::new();
    let mut thumb_totals: BTreeMap<&str, u64> = BTreeMap::new();
    for row in rows {
        *rel_totals.entry(row.relation_kind.as_str()).or_insert(0) += 1;
        let tk = row
            .thumbnail
            .as_ref()
            .and_then(|t| t.match_kind.as_deref())
            .unwrap_or("");
        *thumb_totals.entry(tk).or_insert(0) += 1;
    }

    let expected_invariants = json!({
        "candidateRows": 656,
        "runtimeCoreScopedContracts": 655,
        "globalRawPayloadIdentities": 654,
        "relationTotals": { "parent": 227, "clone": 361, "hack": 4, "bootleg": 64 },
        "thumbnailTotals": { "direct-or-alias": 463, "parent": 53, "source-reference": 140 },
    });

    if ledger.sources_raw.get("invariants") != Some(&expected_invariants) {
        bail!("production source invariants differ from frozen 656/655/654 contract");
    }
    if json!(rel_totals) != expected_invariants["relationTotals"]
        || json!(thumb_totals) != expected_invariants["thumbnailTotals"]
    {
        bail!("production candidate ledger relation/thumbnail totals mismatch");
    }

    Ok(())
}

fn collect_regular_files_recursive(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> anyhow::Result<()> {
    let entries =
        fs::read_dir(dir).with_context(|| format!("failed to read directory {}", dir.display()))?;
    for entry_res in entries {
        let entry = entry_res?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            bail!(
                "symlink is forbidden inside directory {}: {}",
                root.display(),
                path.display()
            );
        }
        if meta.is_dir() {
            collect_regular_files_recursive(root, &path, out)?;
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|_| anyhow!("path {} escaped {}", path.display(), root.display()))?;
            let mut segs = Vec::new();
            for comp in rel.components() {
                let s = comp
                    .as_os_str()
                    .to_str()
                    .ok_or_else(|| anyhow!("non-UTF-8 file path in {}", path.display()))?;
                segs.push(s);
            }
            let rel_posix = segs.join("/");
            validate_safe_zip_member_name(&rel_posix)?;
            out.push((rel_posix, path));
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct SourceMemberLocation {
    archive_rel: String,
    archive_full: PathBuf,
    member_name: String,
}

#[derive(Debug, Clone)]
struct ResolvedSourceMember {
    bytes: Arc<Vec<u8>>,
    sha256: String,
    source_ref: String,
}

struct SourcePool {
    index: HashMap<(u64, String), Vec<SourceMemberLocation>>,
    cache: Mutex<HashMap<(u64, String), ResolvedSourceMember>>,
}

impl SourcePool {
    fn build_parallel(source_root: &Path) -> anyhow::Result<Self> {
        let rom_root = source_root.join("roms");
        ensure_regular_dir(&rom_root, "source_root/roms")?;

        let mut all_rom_files = Vec::new();
        collect_regular_files_recursive(source_root, &rom_root, &mut all_rom_files)?;

        let mut zip_files: Vec<(String, PathBuf)> = all_rom_files
            .into_iter()
            .filter(|(rel, _)| rel.to_ascii_lowercase().ends_with(".zip"))
            .collect();
        zip_files.sort_by(|a, b| {
            a.0.to_ascii_lowercase()
                .cmp(&b.0.to_ascii_lowercase())
                .then_with(|| a.0.cmp(&b.0))
        });

        let per_zip_entries: Vec<Vec<((u64, String), SourceMemberLocation)>> = zip_files
            .par_iter()
            .map(|(archive_rel, archive_full)| -> anyhow::Result<_> {
                let file = File::open(archive_full).with_context(|| {
                    format!(
                        "failed to open source ROM archive {}",
                        archive_full.display()
                    )
                })?;
                let mut archive = ZipArchive::new(file).with_context(|| {
                    format!("invalid source ROM ZIP archive {}", archive_full.display())
                })?;
                let mut seen_names = HashSet::with_capacity(archive.len());
                let mut found = Vec::with_capacity(archive.len());

                for idx in 0..archive.len() {
                    let entry = archive.by_index_raw(idx).with_context(|| {
                        format!(
                            "failed to read ZIP central header #{idx} in {}",
                            archive_full.display()
                        )
                    })?;
                    if entry.is_dir() {
                        continue;
                    }
                    let member_name = entry.name().to_string();
                    validate_safe_zip_member_name(&member_name).with_context(|| {
                        format!(
                            "unsafe ZIP member {:?} inside {}",
                            member_name,
                            archive_full.display()
                        )
                    })?;
                    if !seen_names.insert(member_name.clone()) {
                        bail!(
                            "duplicate ZIP member {} in {}",
                            member_name,
                            archive_full.display()
                        );
                    }
                    let size = entry.size();
                    let crc_hex = format!("{:08x}", entry.crc32());
                    found.push((
                        (size, crc_hex),
                        SourceMemberLocation {
                            archive_rel: archive_rel.clone(),
                            archive_full: archive_full.clone(),
                            member_name,
                        },
                    ));
                }
                Ok(found)
            })
            .collect::<anyhow::Result<Vec<_>>>()?;

        let mut index: HashMap<(u64, String), Vec<SourceMemberLocation>> = HashMap::new();
        for batch in per_zip_entries {
            for (key, loc) in batch {
                index.entry(key).or_default().push(loc);
            }
        }
        for locs in index.values_mut() {
            locs.sort_by(|a, b| {
                a.archive_rel
                    .to_ascii_lowercase()
                    .cmp(&b.archive_rel.to_ascii_lowercase())
                    .then_with(|| a.member_name.cmp(&b.member_name))
            });
        }

        Ok(Self {
            index,
            cache: Mutex::new(HashMap::new()),
        })
    }

    fn resolve(&self, size: u64, crc_raw: &str) -> Result<ResolvedSourceMember, String> {
        let crc_norm = format!("{:0>8}", crc_raw.trim().to_ascii_lowercase());
        let key = (size, crc_norm.clone());

        if let Some(cached) = self.cache.lock().unwrap().get(&key).cloned() {
            return Ok(cached);
        }

        let Some(matches) = self.index.get(&key) else {
            return Err(format!(
                "no source member matches size={size} crc={crc_norm}"
            ));
        };

        let mut by_hash: BTreeMap<String, (Vec<u8>, String)> = BTreeMap::new();
        for loc in matches {
            let file = File::open(&loc.archive_full)
                .map_err(|e| format!("failed to open {}: {e}", loc.archive_rel))?;
            let mut zip =
                ZipArchive::new(file).map_err(|e| format!("bad ZIP {}: {e}", loc.archive_rel))?;
            let entry = zip
                .by_name(&loc.member_name)
                .map_err(|e| format!("missing {}!{}: {e}", loc.archive_rel, loc.member_name))?;
            let max_read = size.saturating_add(1);
            let prealloc = size.min(16 * 1024 * 1024) as usize;
            let mut data = Vec::with_capacity(prealloc);
            entry.take(max_read).read_to_end(&mut data).map_err(|e| {
                format!(
                    "decompress {}!{} failed: {e}",
                    loc.archive_rel, loc.member_name
                )
            })?;

            if data.len() as u64 != size || format!("{:08x}", crc32fast::hash(&data)) != crc_norm {
                return Err(format!(
                    "source member verification failed for {}!{}",
                    loc.archive_rel, loc.member_name
                ));
            }
            let sha = sha256_hex(&data);
            by_hash
                .entry(sha)
                .or_insert_with(|| (data, format!("{}!{}", loc.archive_rel, loc.member_name)));
        }

        if by_hash.len() != 1 {
            return Err(format!(
                "ambiguous source member size={size} crc={crc_norm} has {} payload hashes",
                by_hash.len()
            ));
        }

        let (sha256, (data, source_ref)) = by_hash.into_iter().next().unwrap();
        let resolved = ResolvedSourceMember {
            bytes: Arc::new(data),
            sha256,
            source_ref,
        };
        self.cache.lock().unwrap().insert(key, resolved.clone());
        Ok(resolved)
    }
}

fn screenshot_extension_priority(ext_lower: &str) -> Option<u8> {
    match ext_lower {
        "bmp" => Some(0),
        "png" => Some(1),
        "jpg" => Some(2),
        "jpeg" => Some(3),
        "webp" => Some(4),
        "gif" => Some(5),
        _ => None,
    }
}

#[derive(Debug, Clone)]
struct TranscodedThumbnail {
    source_meta: ManifestThumbnailSource,
    webp_bytes: Vec<u8>,
}

fn transcode_screenshots_parallel(
    source_root: &Path,
) -> anyhow::Result<BTreeMap<String, TranscodedThumbnail>> {
    let sshots_dir = source_root.join("sshots");
    if !sshots_dir.exists() {
        return Ok(BTreeMap::new());
    }
    ensure_regular_dir(&sshots_dir, "source_root/sshots")?;

    let mut entries: Vec<(String, PathBuf)> = Vec::new();
    for entry_res in fs::read_dir(&sshots_dir)? {
        let entry = entry_res?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        entries.push((file_name.to_string(), path));
    }
    entries.sort_by(|a, b| {
        a.0.to_ascii_lowercase()
            .cmp(&b.0.to_ascii_lowercase())
            .then_with(|| a.0.cmp(&b.0))
    });

    let mut selected: BTreeMap<String, (u8, String, PathBuf)> = BTreeMap::new();
    for (file_name, path) in entries {
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        let ext_lower = ext.to_ascii_lowercase();
        let Some(prio) = screenshot_extension_priority(&ext_lower) else {
            continue;
        };
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let key = stem.to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        let rel_posix = format!("sshots/{file_name}");
        validate_safe_zip_member_name(&rel_posix)?;
        match selected.get(&key) {
            Some((existing_prio, _, _)) if *existing_prio <= prio => {}
            _ => {
                selected.insert(key, (prio, rel_posix, path));
            }
        }
    }

    let items: Vec<(String, String, PathBuf)> = selected
        .into_iter()
        .map(|(basename, (_, rel_posix, path))| (basename, rel_posix, path))
        .collect();

    let transcoded: Vec<(String, TranscodedThumbnail)> = items
        .into_par_iter()
        .map(|(basename, source_path, full_path)| -> anyhow::Result<_> {
            let raw_bytes = fs::read(&full_path)
                .with_context(|| format!("failed to read screenshot {}", full_path.display()))?;
            let source_file_sha256 = sha256_hex(&raw_bytes);
            let source_file_size = raw_bytes.len() as u64;
            let webp_bytes = transcode_thumbnail_to_webp(&raw_bytes).with_context(|| {
                format!(
                    "failed to transcode screenshot {} to WebP",
                    full_path.display()
                )
            })?;
            let sha256 = sha256_hex(&webp_bytes);
            let file_size = webp_bytes.len() as u64;
            let asset_path = format!("thumbnails/sha256/{}/{}.webp", &sha256[..2], sha256);

            Ok((
                basename.clone(),
                TranscodedThumbnail {
                    source_meta: ManifestThumbnailSource {
                        basename,
                        source_path,
                        source_file_sha256,
                        source_file_size,
                        asset_path,
                        sha256,
                        file_size,
                    },
                    webp_bytes,
                },
            ))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;

    Ok(transcoded.into_iter().collect())
}

fn source_category(relative: &str) -> &'static str {
    let lower = relative.to_ascii_lowercase();
    if lower.ends_with(".zip") && (lower.ends_with("/neogeo.zip") || lower == "uni-bios.zip") {
        "bios_archive"
    } else if lower.starts_with("roms/") && lower.ends_with(".zip") {
        "rom_archive"
    } else if lower.starts_with("sshots/") {
        "screenshot"
    } else if lower.starts_with("eeprom/") || lower.starts_with("saves/") {
        "save_sample"
    } else {
        "auxiliary"
    }
}

/// Decodes a WinKawaks RLE-compressed `.srm` file (4-byte LE payload size + RLE stream)
/// into its canonical 65,536-byte 68000 SRAM image in memory.
pub fn decode_kawaks_srm(data: &[u8]) -> anyhow::Result<Vec<u8>> {
    if data.len() < 4 {
        bail!("Kawaks SRAM is shorter than its 4-byte header");
    }
    let payload_size = u32::from_le_bytes(data[0..4].try_into().unwrap()) as usize;
    let payload = &data[4..];
    if payload_size != payload.len() {
        bail!(
            "Kawaks SRAM payload length mismatch: expected {payload_size}, got {}",
            payload.len()
        );
    }

    let mut decoded = Vec::with_capacity(65_536);
    let mut index = 0;
    while index < payload.len() {
        let opcode = payload[index];
        index += 1;
        if opcode <= 0xbf {
            if decoded.len() >= 65_536 {
                bail!("Kawaks SRAM expands beyond 65,536 bytes");
            }
            decoded.push(opcode);
            continue;
        }
        if index >= payload.len() {
            bail!("Kawaks SRAM repeat opcode lacks a value byte");
        }
        let val = payload[index];
        index += 1;
        let repeat_count = (opcode - 0xc0) as usize;
        if decoded.len() + repeat_count > 65_536 {
            bail!("Kawaks SRAM expands beyond 65,536 bytes");
        }
        decoded.resize(decoded.len() + repeat_count, val);
    }

    if decoded.len() != 65_536 {
        bail!(
            "Kawaks SRAM decodes to {} bytes instead of 65,536",
            decoded.len()
        );
    }
    Ok(decoded)
}

fn build_save_sample_evidence(
    source_root: &Path,
    auxiliary: &[AuxiliaryEvidenceRecord],
    ledger: &VerifiedContractLedger,
) -> anyhow::Result<Vec<SaveSampleEvidenceRecord>> {
    let core_name_by_id: HashMap<&str, String> = ledger
        .cores_doc
        .cores
        .iter()
        .map(|c| (c.id.as_str(), c.core_name.to_ascii_lowercase()))
        .collect();

    let mut fbneo_targets: HashMap<String, BTreeSet<String>> = HashMap::new();
    for row in &ledger.candidates_doc.rows {
        if core_name_by_id
            .get(row.core_artifact_id.as_str())
            .map(String::as_str)
            == Some("fbneo")
        {
            fbneo_targets
                .entry(row.set_name.to_ascii_lowercase())
                .or_default()
                .insert(row.core_artifact_id.clone());
        }
    }

    let mut core_ids_by_name: HashMap<String, BTreeSet<String>> = HashMap::new();
    for core in &ledger.cores_doc.cores {
        core_ids_by_name
            .entry(core.core_name.to_ascii_lowercase())
            .or_default()
            .insert(core.id.clone());
    }

    let mut mame_core_id: Option<String> = None;
    let mut records = Vec::new();

    for evidence in auxiliary {
        if evidence.category != "save_sample" {
            continue;
        }
        let rel_path = Path::new(&evidence.path);
        let ext_lower = rel_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ext_lower != "epm" && ext_lower != "srm" {
            bail!("unsupported save sample extension: {}", evidence.path);
        }
        let shortname = rel_path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| anyhow!("invalid save sample filename: {}", evidence.path))?
            .to_ascii_lowercase();

        let mut disk_path = source_root.to_path_buf();
        for seg in evidence.path.split('/') {
            disk_path.push(seg);
        }
        let source_bytes = fs::read(&disk_path)
            .with_context(|| format!("failed to read save sample {}", disk_path.display()))?;
        if source_bytes.len() as u64 != evidence.file_size
            || sha256_hex(&source_bytes) != evidence.sha256
        {
            bail!(
                "save sample source evidence changed while preparing: {}",
                evidence.path
            );
        }

        let (decoded, format_name, target_core_name, target_core_ids, target_ext, unmapped_reason) =
            if ext_lower == "epm" {
                if source_bytes.len() != 128 {
                    bail!(
                        "raw MAME EEPROM must be exactly 128 bytes: {}",
                        evidence.path
                    );
                }
                if mame_core_id.is_none() {
                    let matches = core_ids_by_name
                        .get("mame2003_plus")
                        .cloned()
                        .unwrap_or_default();
                    if matches.len() != 1 {
                        bail!(
                            "save evidence requires exactly one mame2003_plus core artifact, got {}",
                            matches.len()
                        );
                    }
                    mame_core_id = matches.into_iter().next();
                }
                let mut ids = BTreeSet::new();
                if MAME2003_EPM_SHORTNAMES.contains(&shortname.as_str()) {
                    ids.insert(mame_core_id.clone().unwrap());
                }
                (
                    source_bytes,
                    "mame2003-plus-raw-eeprom-v1",
                    "mame2003_plus",
                    ids,
                    "nv",
                    "no exact audited MAME2003-Plus shortname mapping",
                )
            } else {
                let decoded = decode_kawaks_srm(&source_bytes)
                    .with_context(|| format!("failed to decode Kawaks SRAM {}", evidence.path))?;
                let ids = fbneo_targets.get(&shortname).cloned().unwrap_or_default();
                (
                    decoded,
                    "kawaks-srm-rle-v1",
                    "fbneo",
                    ids,
                    "fs",
                    "no exact bundled FBNeo driver shortname mapping; candidate generation is forbidden",
                )
            };

        if target_core_ids.len() > 1 {
            bail!(
                "ambiguous exact save target for {}: {:?}",
                evidence.path,
                target_core_ids
            );
        }

        let decoded_sha = sha256_hex(&decoded);
        let decoded_size = decoded.len() as u64;
        let exact_mapping = target_core_ids.len() == 1;
        let candidate_target = if exact_mapping {
            let core_artifact_id = target_core_ids.into_iter().next().unwrap();
            Some(SaveSampleCandidateTarget {
                core_artifact_id,
                core_name: target_core_name.to_string(),
                file_name: format!("{shortname}.{target_ext}"),
                sha256: decoded_sha.clone(),
                file_size: decoded_size,
            })
        } else {
            None
        };

        records.push(SaveSampleEvidenceRecord {
            path: evidence.path.clone(),
            sha256: evidence.sha256.clone(),
            file_size: evidence.file_size,
            category: evidence.category.clone(),
            format: format_name.to_string(),
            shortname: shortname.clone(),
            semantic_sample_id: format!("{format_name}:{shortname}"),
            decoded_sha256: decoded_sha,
            decoded_size,
            mapping_state: if exact_mapping {
                "exact".to_string()
            } else {
                "unmapped".to_string()
            },
            candidate_target,
            runtime_verified: false,
            archival_only: true,
            runtime_write_allowed: false,
            independent_runtime_verification_required: exact_mapping,
            reason: if exact_mapping {
                None
            } else {
                Some(unmapped_reason.to_string())
            },
        });
    }

    records.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(records)
}

#[derive(Debug)]
struct PreparedCandidateOutput {
    archive_record: ManifestArchiveRecord,
    zip_bytes: Option<Vec<u8>>,
    thumbnail_record: ManifestThumbnailRecord,
    resolution: CandidateResolution,
}

struct ResolvedCandidateMember {
    name: String,
    bytes: Arc<Vec<u8>>,
    sha256: String,
    source_path: String,
    crc32: String,
}

fn prepare_single_candidate(
    row: &CandidateContractRow,
    by_core_set: &HashMap<(&str, &str), &CandidateContractRow>,
    pool: &SourcePool,
    thumbnails: &BTreeMap<String, TranscodedThumbnail>,
) -> anyhow::Result<PreparedCandidateOutput> {
    let candidate_id = row.id.clone();
    validate_single_path_segment(&row.core_artifact_id, "candidate.coreArtifactId")?;
    validate_single_path_segment(&row.set_name, "candidate.setName")?;

    let mut errors: BTreeSet<String> = BTreeSet::new();
    let mut member_data: Vec<ResolvedCandidateMember> = Vec::with_capacity(row.members.len());

    for member in &row.members {
        if let Err(err) = validate_safe_zip_member_name(&member.name) {
            errors.insert(err.to_string());
            continue;
        }
        let crc_8hex = member.normalized_crc32_8hex();
        match pool.resolve(member.size, &crc_8hex) {
            Ok(resolved) => {
                member_data.push(ResolvedCandidateMember {
                    name: member.name.clone(),
                    bytes: resolved.bytes,
                    sha256: resolved.sha256,
                    source_path: resolved.source_ref,
                    crc32: crc_8hex,
                });
            }
            Err(err_msg) => {
                errors.insert(err_msg);
            }
        }
    }

    let mut parent_row_opt: Option<&CandidateContractRow> = None;
    let mut parent_member_keys: HashSet<(&str, u64, String)> = HashSet::new();
    if row.archive_layout == "split" {
        let parent_set = row.runtime_parent_set_name.as_deref().unwrap_or("");
        if let Some(&parent) = by_core_set.get(&(row.core_artifact_id.as_str(), parent_set)) {
            parent_row_opt = Some(parent);
            for pm in &parent.members {
                parent_member_keys.insert((pm.name.as_str(), pm.size, pm.normalized_crc32_8hex()));
            }
            if parent_member_keys.is_empty() {
                errors.insert("split parent has no members".to_string());
            }
        } else {
            errors.insert("split candidate has no same-core runtime parent".to_string());
        }
    }

    let mut output_members: Vec<ResolvedCandidateMember> = if row.archive_layout == "standalone" {
        member_data
    } else {
        member_data
            .into_iter()
            .filter(|m| {
                !parent_member_keys.contains(&(
                    m.name.as_str(),
                    m.bytes.len() as u64,
                    m.crc32.clone(),
                ))
            })
            .collect()
    };
    output_members.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));

    let archive_rel = format!("archives/{}/{}.zip", row.core_artifact_id, row.set_name);
    let mut mounts = Vec::new();
    if let Some(parent) = parent_row_opt {
        mounts.push(ManifestArchiveMount {
            role: "parent".to_string(),
            candidate_id: parent.id.clone(),
            path: format!(
                "archives/{}/{}.zip",
                parent.core_artifact_id, parent.set_name
            ),
        });
    }
    mounts.push(ManifestArchiveMount {
        role: "primary".to_string(),
        candidate_id: candidate_id.clone(),
        path: archive_rel.clone(),
    });

    // Note: matching `prepare_batch.py`, archive generation checks member/split errors before
    // checking thumbnail presence, while missing thumbnail still marks resolution `"blocked"`.
    let (zip_bytes, archive_sha256, archive_size) = if errors.is_empty() {
        let owned_pairs: Vec<(String, Vec<u8>)> = output_members
            .iter()
            .map(|m| (m.name.clone(), (*m.bytes).clone()))
            .collect();
        let (built_zip, _) = build_deterministic_zip(&owned_pairs)
            .with_context(|| format!("failed building deterministic ZIP for {candidate_id}"))?;
        let sha = sha256_hex(&built_zip);
        let len = built_zip.len() as u64;
        (Some(built_zip), Some(sha), len)
    } else {
        (None, None, 0)
    };

    let members_manifest: Vec<ManifestArchiveMember> = output_members
        .iter()
        .map(|m| ManifestArchiveMember {
            name: m.name.clone(),
            size: m.bytes.len() as u64,
            crc32: m.crc32.clone(),
            sha256: m.sha256.clone(),
            source_path: m.source_path.clone(),
        })
        .collect();

    let platform = row
        .platform
        .as_deref()
        .unwrap_or("arcade")
        .to_ascii_lowercase();
    let family_root = row
        .runtime_parent_set_name
        .as_deref()
        .or(row.dat_parent_set_name.as_deref())
        .unwrap_or(row.set_name.as_str())
        .to_string();

    let archive_record = ManifestArchiveRecord {
        candidate_id: candidate_id.clone(),
        core_artifact_id: row.core_artifact_id.clone(),
        set_name: row.set_name.clone(),
        title: row.title.clone(),
        platform,
        relation_kind: row.relation_kind.clone(),
        dat_parent_set_name: row.dat_parent_set_name.clone(),
        family_root_set_name: family_root,
        archive_layout: row.archive_layout.clone(),
        archive_path: archive_rel,
        archive_sha256,
        archive_size,
        mounts,
        members: members_manifest,
    };

    let source_set = row
        .thumbnail
        .as_ref()
        .and_then(|t| t.source_set_name.as_deref())
        .unwrap_or(row.set_name.as_str())
        .to_ascii_lowercase();
    let match_kind = contract_thumbnail_match_kind(row).to_string();

    let thumbnail_record = if let Some(ts) = thumbnails.get(&source_set) {
        ManifestThumbnailRecord {
            candidate_id: candidate_id.clone(),
            source_set_name: source_set,
            match_kind,
            source_path: Some(ts.source_meta.source_path.clone()),
            source_file_sha256: Some(ts.source_meta.source_file_sha256.clone()),
            source_file_size: ts.source_meta.source_file_size,
            asset_path: Some(ts.source_meta.asset_path.clone()),
            sha256: Some(ts.source_meta.sha256.clone()),
            file_size: ts.source_meta.file_size,
        }
    } else {
        errors.insert(format!("thumbnail source basename not found: {source_set}"));
        ManifestThumbnailRecord {
            candidate_id: candidate_id.clone(),
            source_set_name: source_set,
            match_kind,
            source_path: None,
            source_file_sha256: None,
            source_file_size: 0,
            asset_path: None,
            sha256: None,
            file_size: 0,
        }
    };

    let state = if errors.is_empty() {
        "unverified".to_string()
    } else {
        "blocked".to_string()
    };
    let resolution = CandidateResolution {
        candidate_id,
        runtime_contract_fingerprint: row.runtime_contract_fingerprint.clone(),
        raw_content_contract_sha256: row.raw_content_contract_sha256.clone(),
        state,
        reasons: errors.into_iter().collect(),
    };

    Ok(PreparedCandidateOutput {
        archive_record,
        zip_bytes,
        thumbnail_record,
        resolution,
    })
}

pub fn render_batch_report_markdown(manifest: &ImportBatchManifest) -> String {
    let mut state_counts: HashMap<&str, usize> = HashMap::new();
    for res in &manifest.candidate_resolutions {
        *state_counts.entry(res.state.as_str()).or_insert(0) += 1;
    }

    let candidate_rows = manifest
        .summary
        .candidate_rows
        .unwrap_or(manifest.candidate_resolutions.len() as u64);
    let generated_archives = manifest.summary.generated_archive_count.unwrap_or(0);
    let thumb_basenames = manifest
        .summary
        .extra
        .get("thumbnailSourceBasenames")
        .and_then(Value::as_u64)
        .unwrap_or(manifest.thumbnail_sources.len() as u64);
    let source_files = manifest
        .summary
        .extra
        .get("sourceFiles")
        .and_then(Value::as_u64)
        .unwrap_or(manifest.auxiliary_evidence.len() as u64);
    let source_bytes = manifest
        .summary
        .extra
        .get("sourceBytes")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let mut lines = vec![
        format!("# W165 Import Batch {}", manifest.batch_id),
        String::new(),
        format!("Manifest SHA-256: `{}`", manifest.manifest_sha256),
        format!("Cold source SHA-256: `{}`", manifest.cold_source.sha256),
        String::new(),
        "## Summary".to_string(),
        String::new(),
        format!("- Candidate rows: {candidate_rows}"),
        format!("- Generated archives: {generated_archives}"),
        format!("- Thumbnail source basenames: {thumb_basenames}"),
        format!("- Extracted source files: {source_files}"),
        format!("- Extracted source bytes: {source_bytes}"),
        String::new(),
        "## Candidate Resolutions".to_string(),
        String::new(),
    ];

    for state in ["ready", "unverified", "blocked", "unsupported"] {
        lines.push(format!(
            "- {state}: {}",
            state_counts.get(state).copied().unwrap_or(0)
        ));
    }

    lines.extend([
        String::new(),
        "## Archival NVRAM Evidence".to_string(),
        String::new(),
        "| Source | Format | Candidate target | Mapping | Runtime verified |".to_string(),
        "| --- | --- | --- | --- | --- |".to_string(),
    ]);

    for row in &manifest.save_sample_evidence {
        let target = row
            .candidate_target
            .as_ref()
            .map(|t| t.file_name.as_str())
            .unwrap_or("none");
        lines.push(format!(
            "| `{}` | `{}` | `{}` | {} | no |",
            row.path, row.format, target, row.mapping_state
        ));
    }

    lines.extend([
        String::new(),
        "Decoded bytes are recorded by hash only. No .fs or .nv file is written into the batch or a runtime save directory.".to_string(),
        String::new(),
    ]);

    lines.join("\n")
}

fn assert_existing_prepared_output_integrity(
    output_dir: &Path,
    expected_manifest_json_with_newline: &str,
    expected_report_md: &str,
    manifest: &ImportBatchManifest,
    contracts_dir: &Path,
) -> anyhow::Result<()> {
    ensure_regular_dir(output_dir, "existing output_dir")?;

    let manifest_path = output_dir.join("manifest.json");
    ensure_regular_file(&manifest_path, "existing batch asset manifest.json")?;
    let actual_manifest_text = fs::read_to_string(&manifest_path)?;
    if actual_manifest_text != expected_manifest_json_with_newline {
        bail!("existing batch output has a missing or mismatched manifest.json");
    }

    let report_path = output_dir.join("report.md");
    ensure_regular_file(&report_path, "existing batch asset report.md")?;
    let actual_report_text = fs::read_to_string(&report_path)?;
    if actual_report_text != expected_report_md {
        bail!("existing batch output has a missing or mismatched report.md");
    }

    let mut expected_assets: BTreeMap<String, (String, u64)> = BTreeMap::new();
    for archive in &manifest.archives {
        if let Some(ref digest) = archive.archive_sha256 {
            validate_safe_zip_member_name(&archive.archive_path)?;
            let norm = normalize_sha256(digest, "archiveSha256").map_err(|e| anyhow!(e))?;
            expected_assets.insert(archive.archive_path.clone(), (norm, archive.archive_size));
        }
    }
    for thumb in &manifest.thumbnail_sources {
        validate_safe_zip_member_name(&thumb.asset_path)?;
        let norm = normalize_sha256(&thumb.sha256, "thumbnail.sha256").map_err(|e| anyhow!(e))?;
        if let Some(prev) = expected_assets.get(&thumb.asset_path) {
            if *prev != (norm.clone(), thumb.file_size) {
                bail!(
                    "existing batch asset has conflicting evidence: {}",
                    thumb.asset_path
                );
            }
        } else {
            expected_assets.insert(thumb.asset_path.clone(), (norm, thumb.file_size));
        }
    }

    for (rel, (exp_sha, exp_size)) in &expected_assets {
        let mut full = output_dir.to_path_buf();
        for seg in rel.split('/') {
            full.push(seg);
        }
        let meta = fs::symlink_metadata(&full)
            .map_err(|_| anyhow!("existing batch asset is missing or unsafe: {rel}"))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            bail!("existing batch asset is missing or unsafe: {rel}");
        }
        let (actual_sha, actual_size) = stream_sha256_file(&full, rel)?;
        if &actual_sha != exp_sha || actual_size != *exp_size {
            bail!("existing batch asset content mismatch: {rel}");
        }
    }

    let mut actual_files = Vec::new();
    collect_regular_files_recursive(output_dir, output_dir, &mut actual_files)?;

    let mut expected_file_set: HashSet<&str> = expected_assets.keys().map(String::as_str).collect();
    expected_file_set.insert("manifest.json");
    expected_file_set.insert("report.md");

    for (rel, _) in &actual_files {
        if !expected_file_set.contains(rel.as_str()) {
            bail!("existing batch output contains an unexpected file: {rel}");
        }
    }

    // Also run full multi-core inner-ZIP & WebP verification on the existing directory
    verify_batch(output_dir, Some(contracts_dir))
        .context("existing batch output failed inner deterministic archive/WebP verification")?;

    Ok(())
}

/// Multi-core pure-Rust replacement for `prepare_batch.py` (zero Python / Pillow dependency):
/// - Verifies `SHA256SUMS.txt` and all four contract JSON ledgers
/// - Indexes `source_root/roms/**/*.zip` across all CPU cores via `rayon` + `crc32fast`
/// - Transcodes `source_root/sshots/*` (`.bmp`, `.png`, `.jpg`, `.jpeg`, `.gif`, `.webp`) to lossless RGB WebP in parallel
/// - Builds deterministic Deflate ZIPs (with split-ROM parent member subtraction) in parallel
/// - Hashes full source inventory & decodes Kawaks `.srm` RLE / `.epm` archival evidence without emitting `.fs`/`.nv` files
/// - Atomically publishes `output_dir` (or validates idempotent re-run fail-closed) and self-verifies via `verify_batch`
pub fn prepare_batch(
    options: &PrepareBatchOptions,
) -> anyhow::Result<(ImportBatchManifest, PrepareBatchReport)> {
    ensure_regular_dir(&options.source_root, "source_root")?;
    ensure_regular_file(&options.cold_source, "cold_source")?;
    ensure_regular_dir(&options.contracts_dir, "contracts_dir")?;

    let ledger = load_and_verify_contract_ledger(&options.contracts_dir)?;
    assert_production_contract(&ledger)?;

    // Validate all core contracts up front so generated manifests always pass `parse_and_verify_manifest`.
    for core in &ledger.cores_doc.cores {
        validate_safe_zip_member_name(&core.artifacts.js.path)
            .with_context(|| format!("core {} has unsafe JS path", core.id))?;
        validate_safe_zip_member_name(&core.artifacts.wasm.path)
            .with_context(|| format!("core {} has unsafe WASM path", core.id))?;
        let computed_fp = core.compute_expected_fingerprint()?;
        if let Some(ref pinned) = core.artifact_fingerprint {
            let norm =
                normalize_sha256(pinned, "core.artifactFingerprint").map_err(|e| anyhow!(e))?;
            if norm != computed_fp {
                bail!(
                    "core {} artifactFingerprint mismatch: pinned {}, computed {}",
                    core.id,
                    norm,
                    computed_fp
                );
            }
        }
    }

    let (cold_sha, cold_size) = stream_sha256_file(&options.cold_source, "cold_source")?;
    let batch_id = match options
        .batch_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(custom) => custom.to_string(),
        None => format!("w165-{}", &cold_sha[..16]),
    };
    validate_single_path_segment(&batch_id, "batch_id")?;

    // 1. Index source ROM ZIP pool & transcode screenshots across all cores
    let pool = SourcePool::build_parallel(&options.source_root)?;
    let transcoded_thumbnails = transcode_screenshots_parallel(&options.source_root)?;

    // 2. Build deterministic candidate ZIP archives across all cores
    let rows = &ledger.candidates_doc.rows;
    let by_core_set: HashMap<(&str, &str), &CandidateContractRow> = rows
        .iter()
        .map(|r| ((r.core_artifact_id.as_str(), r.set_name.as_str()), r))
        .collect();

    let mut prepared_candidates: Vec<PreparedCandidateOutput> = rows
        .par_iter()
        .map(|row| prepare_single_candidate(row, &by_core_set, &pool, &transcoded_thumbnails))
        .collect::<anyhow::Result<Vec<_>>>()?;

    prepared_candidates.sort_by(|a, b| {
        a.archive_record
            .candidate_id
            .cmp(&b.archive_record.candidate_id)
    });

    // 3. Parallel source inventory & archival save-sample evidence
    let mut all_source_files = Vec::new();
    collect_regular_files_recursive(
        &options.source_root,
        &options.source_root,
        &mut all_source_files,
    )?;
    all_source_files.sort_by(|a, b| a.0.cmp(&b.0));

    let auxiliary: Vec<AuxiliaryEvidenceRecord> = all_source_files
        .par_iter()
        .map(|(rel_posix, full_path)| -> anyhow::Result<_> {
            let (sha256, file_size) = stream_sha256_file(full_path, rel_posix)?;
            Ok(AuxiliaryEvidenceRecord {
                category: source_category(rel_posix).to_string(),
                path: rel_posix.clone(),
                sha256,
                file_size,
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;

    let save_samples = build_save_sample_evidence(&options.source_root, &auxiliary, &ledger)?;
    let source_inventory_sha = hash_canonical_library_json(&serde_json::to_value(&auxiliary)?);
    let total_source_bytes: u64 = auxiliary.iter().map(|r| r.file_size).sum();

    // 4. Assemble summary counts & canonical manifest JSON
    let mut relation_counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut layout_counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut core_ids: BTreeSet<String> = BTreeSet::new();
    let mut runtime_fps: HashSet<&str> = HashSet::new();
    let mut raw_payload_shas: HashSet<&str> = HashSet::new();

    for row in rows {
        *relation_counts
            .entry(row.relation_kind.clone())
            .or_insert(0) += 1;
        *layout_counts.entry(row.archive_layout.clone()).or_insert(0) += 1;
        core_ids.insert(row.core_artifact_id.clone());
        runtime_fps.insert(row.runtime_contract_fingerprint.as_str());
        raw_payload_shas.insert(row.raw_content_contract_sha256.as_str());
    }

    let mut thumb_match_counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut generated_archive_paths: HashSet<String> = HashSet::new();
    let mut archives = Vec::with_capacity(prepared_candidates.len());
    let mut thumbnails = Vec::with_capacity(prepared_candidates.len());
    let mut resolutions = Vec::with_capacity(prepared_candidates.len());
    let mut archive_payloads: BTreeMap<String, Vec<u8>> = BTreeMap::new();

    for item in prepared_candidates {
        *thumb_match_counts
            .entry(item.thumbnail_record.match_kind.clone())
            .or_insert(0) += 1;
        if let Some(zip_bytes) = item.zip_bytes {
            generated_archive_paths.insert(item.archive_record.archive_path.clone());
            archive_payloads
                .entry(item.archive_record.archive_path.clone())
                .or_insert(zip_bytes);
        }
        archives.push(item.archive_record);
        thumbnails.push(item.thumbnail_record);
        resolutions.push(item.resolution);
    }

    let thumbnail_sources: Vec<ManifestThumbnailSource> = transcoded_thumbnails
        .values()
        .map(|t| t.source_meta.clone())
        .collect();
    let unique_thumb_shas: HashSet<&str> = thumbnail_sources
        .iter()
        .map(|t| t.sha256.as_str())
        .collect();

    let mut source_cat_counts: BTreeMap<String, u64> = BTreeMap::new();
    for aux in &auxiliary {
        *source_cat_counts.entry(aux.category.clone()).or_insert(0) += 1;
    }
    let mut save_format_counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut save_mapping_counts: BTreeMap<String, u64> = BTreeMap::new();
    for s in &save_samples {
        *save_format_counts.entry(s.format.clone()).or_insert(0) += 1;
        *save_mapping_counts
            .entry(s.mapping_state.clone())
            .or_insert(0) += 1;
    }

    let mut sorted_cores_raw = ledger.cores_raw_values.clone();
    sorted_cores_raw.sort_by(|a, b| {
        let a_id = a.get("id").and_then(Value::as_str).unwrap_or("");
        let b_id = b.get("id").and_then(Value::as_str).unwrap_or("");
        a_id.cmp(b_id)
    });

    let contracts_meta = ManifestContractHashes {
        sha256sums_sha256: ledger.sha256sums_sha256.clone(),
        alias_folds_sha256: ledger.file_hashes["alias-folds.json"].clone(),
        candidates_sha256: ledger.file_hashes["candidates.json"].clone(),
        cores_sha256: ledger.file_hashes["cores.json"].clone(),
        sources_sha256: ledger.file_hashes["sources.json"].clone(),
    };

    let mut manifest_body = json!({
        "schemaVersion": MANIFEST_SCHEMA_VERSION,
        "kind": MANIFEST_KIND,
        "batchId": batch_id,
        "coldSource": ManifestColdSource {
            sha256: cold_sha,
            file_size: cold_size,
        },
        "contracts": contracts_meta,
        "cores": sorted_cores_raw,
        "candidateResolutions": resolutions,
        "archives": archives,
        "thumbnails": thumbnails,
        "thumbnailSources": thumbnail_sources,
        "auxiliaryEvidence": auxiliary,
        "saveSampleEvidence": save_samples,
        "sourceInventory": SourceInventorySummary {
            sha256: source_inventory_sha,
            file_count: all_source_files.len() as u64,
            total_bytes: total_source_bytes,
        },
        "summary": {
            "candidateRows": rows.len() as u64,
            "runtimeCoreScopedContracts": runtime_fps.len() as u64,
            "globalRawPayloadIdentities": raw_payload_shas.len() as u64,
            "relationKinds": relation_counts,
            "archiveLayouts": layout_counts,
            "coreIds": core_ids,
            "thumbnailMatchKinds": thumb_match_counts,
            "thumbnailSourceBasenames": transcoded_thumbnails.len() as u64,
            "thumbnailUniqueObjects": unique_thumb_shas.len() as u64,
            "generatedArchiveCount": generated_archive_paths.len() as u64,
            "sourceFiles": all_source_files.len() as u64,
            "sourceBytes": total_source_bytes,
            "sourceCategories": source_cat_counts,
            "saveSampleFormats": save_format_counts,
            "saveSampleMappings": save_mapping_counts,
        }
    });

    let manifest_sha256 = hash_canonical_library_json(&manifest_body);
    manifest_body.as_object_mut().unwrap().insert(
        "manifestSha256".to_string(),
        Value::String(manifest_sha256.clone()),
    );

    let canonical_manifest_line = format!("{}\n", canonicalize_library_json(&manifest_body));
    let manifest: ImportBatchManifest = serde_json::from_value(manifest_body)
        .context("failed to deserialize prepared ImportBatchManifest")?;
    let report_md = render_batch_report_markdown(&manifest);

    let blocked = manifest
        .candidate_resolutions
        .iter()
        .filter(|r| r.state == "blocked")
        .count();
    let unverified = manifest
        .candidate_resolutions
        .iter()
        .filter(|r| r.state == "unverified")
        .count();

    if options.dry_run {
        let report = PrepareBatchReport {
            ok: true,
            kind: "w165-import-prepare-evidence-v1".to_string(),
            batch_id: manifest.batch_id.clone(),
            manifest_sha256,
            dry_run: true,
            noop: false,
            created: false,
            candidate_rows: manifest.candidate_resolutions.len(),
            generated_archives: archive_payloads.len(),
            thumbnail_sources: manifest.thumbnail_sources.len(),
            blocked,
            unverified,
            source_files: manifest.auxiliary_evidence.len(),
            source_bytes: total_source_bytes,
        };
        return Ok((manifest, report));
    }

    if options.output_dir.exists() {
        assert_existing_prepared_output_integrity(
            &options.output_dir,
            &canonical_manifest_line,
            &report_md,
            &manifest,
            &options.contracts_dir,
        )?;
        let report = PrepareBatchReport {
            ok: true,
            kind: "w165-import-prepare-evidence-v1".to_string(),
            batch_id: manifest.batch_id.clone(),
            manifest_sha256,
            dry_run: false,
            noop: true,
            created: false,
            candidate_rows: manifest.candidate_resolutions.len(),
            generated_archives: archive_payloads.len(),
            thumbnail_sources: manifest.thumbnail_sources.len(),
            blocked,
            unverified,
            source_files: manifest.auxiliary_evidence.len(),
            source_bytes: total_source_bytes,
        };
        return Ok((manifest, report));
    }

    let parent_dir = options
        .output_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent_dir).with_context(|| {
        format!(
            "failed to create parent directory for output_dir: {}",
            parent_dir.display()
        )
    })?;

    let dir_name = options
        .output_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("batch");
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let staging_dir = parent_dir.join(format!(".{dir_name}.tmp-{}-{nanos}", std::process::id()));
    if staging_dir.exists() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    fs::create_dir_all(&staging_dir)?;

    let write_and_publish = (|| -> anyhow::Result<()> {
        let mut written_thumbs = HashSet::new();
        for thumb in transcoded_thumbnails.values() {
            if !written_thumbs.insert(thumb.source_meta.asset_path.as_str()) {
                continue;
            }
            let mut target = staging_dir.clone();
            for seg in thumb.source_meta.asset_path.split('/') {
                target.push(seg);
            }
            if let Some(p) = target.parent() {
                fs::create_dir_all(p)?;
            }
            fs::write(&target, &thumb.webp_bytes)?;
        }

        for (archive_rel, zip_bytes) in &archive_payloads {
            let mut target = staging_dir.clone();
            for seg in archive_rel.split('/') {
                target.push(seg);
            }
            if let Some(p) = target.parent() {
                fs::create_dir_all(p)?;
            }
            fs::write(&target, zip_bytes)?;
        }

        fs::write(
            staging_dir.join("manifest.json"),
            canonical_manifest_line.as_bytes(),
        )?;
        fs::write(staging_dir.join("report.md"), report_md.as_bytes())?;

        // Self-verify staged batch (manifest hash binding + inner ZIPs + WebP magic/hashes) before atomic publish!
        verify_batch(&staging_dir, Some(&options.contracts_dir))
            .context("staged batch self-verification failed before publish")?;

        fs::rename(&staging_dir, &options.output_dir).with_context(|| {
            format!(
                "failed to atomically rename staged batch {} -> {}",
                staging_dir.display(),
                options.output_dir.display()
            )
        })?;
        Ok(())
    })();

    if let Err(err) = write_and_publish {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(err);
    }

    let report = PrepareBatchReport {
        ok: true,
        kind: "w165-import-prepare-evidence-v1".to_string(),
        batch_id: manifest.batch_id.clone(),
        manifest_sha256,
        dry_run: false,
        noop: false,
        created: true,
        candidate_rows: manifest.candidate_resolutions.len(),
        generated_archives: archive_payloads.len(),
        thumbnail_sources: manifest.thumbnail_sources.len(),
        blocked,
        unverified,
        source_files: manifest.auxiliary_evidence.len(),
        source_bytes: total_source_bytes,
    };
    Ok((manifest, report))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_kawaks_rle_sram_and_rejects_corrupt_streams() {
        // Construct a valid 65,536-byte Kawaks RLE SRAM:
        // - 2 literal bytes (0x12, 0x34) -> 2 bytes
        // - 1023 chunks of (0xff, 0xaa) where 0xff - 0xc0 = 63 bytes each -> 1023 * 63 = 64,449 bytes
        // - remaining 65,536 - 64,451 = 1,085 bytes: 17 * 63 (= 1,071) + 14 (= 0xc0 + 14 = 0xce)
        let mut payload = Vec::new();
        payload.push(0x12);
        payload.push(0x34);
        for _ in 0..(1023 + 17) {
            payload.push(0xff); // 63 repeats
            payload.push(0xaa);
        }
        payload.push(0xc0 + 14);
        payload.push(0x55);

        let mut raw = Vec::with_capacity(4 + payload.len());
        raw.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        raw.extend_from_slice(&payload);

        let decoded = decode_kawaks_srm(&raw).expect("valid Kawaks RLE SRAM");
        assert_eq!(decoded.len(), 65_536);
        assert_eq!(&decoded[0..2], &[0x12, 0x34]);
        assert_eq!(decoded[2], 0xaa);
        assert_eq!(decoded[65_535], 0x55);

        // Wrong header size rejected
        let mut bad_hdr = raw.clone();
        bad_hdr[0] ^= 0x01;
        assert!(decode_kawaks_srm(&bad_hdr).is_err());

        // Overflow past 65,536 rejected
        let mut overflow_payload = payload.clone();
        overflow_payload.push(0x01);
        let mut bad_overflow = (overflow_payload.len() as u32).to_le_bytes().to_vec();
        bad_overflow.extend_from_slice(&overflow_payload);
        assert!(decode_kawaks_srm(&bad_overflow).is_err());
    }

    #[test]
    fn verifies_frozen_656_production_contract_invariants_when_reference_contracts_present() {
        let ref_contracts =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/arcade-import");
        if !ref_contracts.join("SHA256SUMS.txt").is_file() {
            return;
        }
        let ledger = load_and_verify_contract_ledger(&ref_contracts)
            .expect("verify SHA256SUMS.txt and 4 frozen contract JSON files");
        assert_production_contract(&ledger)
            .expect("frozen 656/655/654 production contract invariants must pass");
        assert_eq!(ledger.candidates_doc.rows.len(), 656);
    }
}
