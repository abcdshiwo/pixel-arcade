use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, anyhow, bail};
use pa_core::canonical::{canonicalize_library_json, hash_canonical_library_json, sha256_hex};
use pa_core::fingerprint::{CoreArtifactIdentity, compute_core_artifact_fingerprint};
use pa_core::normalize_sha256;
use serde::de::{SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::zip_det::{normalize_crc32_hex, validate_safe_zip_member_name};

pub const MANIFEST_SCHEMA_VERSION: u32 = 1;
pub const MANIFEST_KIND: &str = "w165-import-batch-v1";
pub const CONTRACT_JSON_FILES: [&str; 4] = [
    "alias-folds.json",
    "candidates.json",
    "cores.json",
    "sources.json",
];
pub const ALLOWED_RESOLUTION_STATES: [&str; 4] = ["ready", "blocked", "unsupported", "unverified"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportBatchManifest {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    pub kind: String,
    #[serde(rename = "batchId")]
    pub batch_id: String,
    #[serde(rename = "manifestSha256")]
    pub manifest_sha256: String,
    #[serde(rename = "coldSource")]
    pub cold_source: ManifestColdSource,
    pub contracts: ManifestContractHashes,
    pub cores: Vec<CoreContractEntry>,
    #[serde(rename = "candidateResolutions")]
    pub candidate_resolutions: Vec<CandidateResolution>,
    pub archives: Vec<ManifestArchiveRecord>,
    pub thumbnails: Vec<ManifestThumbnailRecord>,
    #[serde(rename = "thumbnailSources", default)]
    pub thumbnail_sources: Vec<ManifestThumbnailSource>,
    #[serde(rename = "auxiliaryEvidence", default)]
    pub auxiliary_evidence: Vec<AuxiliaryEvidenceRecord>,
    #[serde(rename = "saveSampleEvidence", default)]
    pub save_sample_evidence: Vec<SaveSampleEvidenceRecord>,
    #[serde(rename = "sourceInventory", default)]
    pub source_inventory: Option<SourceInventorySummary>,
    #[serde(default)]
    pub summary: ManifestSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestColdSource {
    pub sha256: String,
    #[serde(rename = "fileSize")]
    pub file_size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestContractHashes {
    #[serde(rename = "sha256sumsSha256")]
    pub sha256sums_sha256: String,
    #[serde(rename = "alias-foldsSha256")]
    pub alias_folds_sha256: String,
    #[serde(rename = "candidatesSha256")]
    pub candidates_sha256: String,
    #[serde(rename = "coresSha256")]
    pub cores_sha256: String,
    #[serde(rename = "sourcesSha256")]
    pub sources_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreContractEntry {
    pub id: String,
    #[serde(rename = "coreName")]
    pub core_name: String,
    #[serde(rename = "runtimeName", default)]
    pub runtime_name: Option<String>,
    #[serde(rename = "runtimeVersion", default)]
    pub runtime_version: Option<String>,
    #[serde(rename = "displayVersion", default)]
    pub display_version: Option<String>,
    #[serde(rename = "frontendVersion", default)]
    pub frontend_version: Option<String>,
    #[serde(rename = "contractEnabled", default)]
    pub contract_enabled: bool,
    #[serde(rename = "runtimeValidationStatus", default)]
    pub runtime_validation_status: Option<String>,
    #[serde(rename = "candidateRows", default)]
    pub candidate_rows: Option<u64>,
    #[serde(rename = "artifactFingerprint", default)]
    pub artifact_fingerprint: Option<String>,
    #[serde(rename = "biosManifestSha256", default)]
    pub bios_manifest_sha256: Option<String>,
    #[serde(rename = "sourceCommit", default)]
    pub source_commit: Option<String>,
    pub artifacts: CoreArtifactsFiles,
    #[serde(default)]
    pub source: Option<CoreSourceInfo>,
    #[serde(default)]
    pub contract: Option<CoreCompatibilityContract>,
}

impl CoreContractEntry {
    pub fn effective_display_version(&self) -> Option<&str> {
        self.runtime_version
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                self.display_version
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
            })
    }

    pub fn effective_source_commit(&self) -> Option<&str> {
        self.source
            .as_ref()
            .map(|s| s.commit.as_str())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                self.source_commit
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
            })
    }

    pub fn compute_expected_fingerprint(&self) -> anyhow::Result<String> {
        let display_version = self
            .effective_display_version()
            .ok_or_else(|| anyhow!("core {} is missing runtimeVersion/displayVersion", self.id))?;
        let source_commit = self
            .effective_source_commit()
            .ok_or_else(|| anyhow!("core {} is missing source.commit/sourceCommit", self.id))?;
        let dat_sha256 = self
            .contract
            .as_ref()
            .and_then(|c| c.sha256.as_ref())
            .cloned();

        compute_core_artifact_fingerprint(&CoreArtifactIdentity {
            core_name: self.core_name.clone(),
            display_version: display_version.to_string(),
            source_commit: source_commit.to_string(),
            js_sha256: self.artifacts.js.sha256.clone(),
            wasm_sha256: self.artifacts.wasm.sha256.clone(),
            dat_sha256,
            bios_manifest_sha256: self.bios_manifest_sha256.clone(),
        })
        .map_err(|e| anyhow!("core {} invalid artifact identity: {e}", self.id))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreArtifactsFiles {
    pub js: CoreArtifactFileContract,
    pub wasm: CoreArtifactFileContract,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreArtifactFileContract {
    pub path: String,
    pub sha256: String,
    #[serde(rename = "hashMode", default)]
    pub hash_mode: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreSourceInfo {
    #[serde(default)]
    pub repository: Option<String>,
    pub commit: String,
    #[serde(default)]
    pub provenance: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreCompatibilityContract {
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(rename = "sourceUrl", default)]
    pub source_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateResolution {
    #[serde(rename = "candidateId")]
    pub candidate_id: String,
    #[serde(rename = "runtimeContractFingerprint")]
    pub runtime_contract_fingerprint: String,
    #[serde(rename = "rawContentContractSha256")]
    pub raw_content_contract_sha256: String,
    pub state: String,
    #[serde(default)]
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestArchiveRecord {
    #[serde(rename = "candidateId")]
    pub candidate_id: String,
    #[serde(rename = "coreArtifactId")]
    pub core_artifact_id: String,
    #[serde(rename = "setName")]
    pub set_name: String,
    pub title: String,
    pub platform: String,
    #[serde(rename = "relationKind")]
    pub relation_kind: String,
    #[serde(rename = "datParentSetName", default)]
    pub dat_parent_set_name: Option<String>,
    #[serde(rename = "familyRootSetName")]
    pub family_root_set_name: String,
    #[serde(rename = "archiveLayout")]
    pub archive_layout: String,
    #[serde(rename = "archivePath")]
    pub archive_path: String,
    #[serde(rename = "archiveSha256", default)]
    pub archive_sha256: Option<String>,
    #[serde(rename = "archiveSize", default)]
    pub archive_size: u64,
    #[serde(default)]
    pub mounts: Vec<ManifestArchiveMount>,
    #[serde(default)]
    pub members: Vec<ManifestArchiveMember>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestArchiveMount {
    pub role: String,
    #[serde(rename = "candidateId")]
    pub candidate_id: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestArchiveMember {
    pub name: String,
    pub size: u64,
    pub crc32: String,
    pub sha256: String,
    #[serde(rename = "sourcePath")]
    pub source_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestThumbnailRecord {
    #[serde(rename = "candidateId")]
    pub candidate_id: String,
    #[serde(rename = "sourceSetName")]
    pub source_set_name: String,
    #[serde(rename = "matchKind")]
    pub match_kind: String,
    #[serde(rename = "sourcePath", default)]
    pub source_path: Option<String>,
    #[serde(rename = "sourceFileSha256", default)]
    pub source_file_sha256: Option<String>,
    #[serde(rename = "sourceFileSize", default)]
    pub source_file_size: u64,
    #[serde(rename = "assetPath", default)]
    pub asset_path: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(rename = "fileSize", default)]
    pub file_size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestThumbnailSource {
    pub basename: String,
    #[serde(rename = "sourcePath")]
    pub source_path: String,
    #[serde(rename = "sourceFileSha256")]
    pub source_file_sha256: String,
    #[serde(rename = "sourceFileSize")]
    pub source_file_size: u64,
    #[serde(rename = "assetPath")]
    pub asset_path: String,
    pub sha256: String,
    #[serde(rename = "fileSize")]
    pub file_size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuxiliaryEvidenceRecord {
    pub path: String,
    pub sha256: String,
    #[serde(rename = "fileSize")]
    pub file_size: u64,
    pub category: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveSampleCandidateTarget {
    #[serde(rename = "coreArtifactId")]
    pub core_artifact_id: String,
    #[serde(rename = "coreName")]
    pub core_name: String,
    #[serde(rename = "fileName")]
    pub file_name: String,
    pub sha256: String,
    #[serde(rename = "fileSize")]
    pub file_size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveSampleEvidenceRecord {
    pub path: String,
    pub sha256: String,
    #[serde(rename = "fileSize")]
    pub file_size: u64,
    pub category: String,
    pub format: String,
    pub shortname: String,
    #[serde(rename = "semanticSampleId")]
    pub semantic_sample_id: String,
    #[serde(rename = "decodedSha256")]
    pub decoded_sha256: String,
    #[serde(rename = "decodedSize")]
    pub decoded_size: u64,
    #[serde(rename = "mappingState")]
    pub mapping_state: String,
    #[serde(rename = "candidateTarget", default)]
    pub candidate_target: Option<SaveSampleCandidateTarget>,
    #[serde(rename = "runtimeVerified", default)]
    pub runtime_verified: bool,
    #[serde(rename = "archivalOnly", default)]
    pub archival_only: bool,
    #[serde(rename = "runtimeWriteAllowed", default)]
    pub runtime_write_allowed: bool,
    #[serde(rename = "independentRuntimeVerificationRequired", default)]
    pub independent_runtime_verification_required: bool,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceInventorySummary {
    pub sha256: String,
    #[serde(rename = "fileCount")]
    pub file_count: u64,
    #[serde(rename = "totalBytes")]
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestSummary {
    #[serde(rename = "candidateRows", default)]
    pub candidate_rows: Option<u64>,
    #[serde(rename = "runtimeCoreScopedContracts", default)]
    pub runtime_core_scoped_contracts: Option<u64>,
    #[serde(rename = "globalRawPayloadIdentities", default)]
    pub global_raw_payload_identities: Option<u64>,
    #[serde(rename = "generatedArchiveCount", default)]
    pub generated_archive_count: Option<u64>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// Represents a member tuple `[name, size, crc32]` in `candidates.json` contracts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContractMemberSpec {
    pub name: String,
    pub size: u64,
    pub crc32: String,
}

impl ContractMemberSpec {
    pub fn new(name: impl Into<String>, size: u64, crc32: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            size,
            crc32: crc32.into(),
        }
    }

    pub fn normalized_crc32_8hex(&self) -> String {
        let lower = self.crc32.trim().to_ascii_lowercase();
        format!("{lower:0>8}")
    }
}

impl Serialize for ContractMemberSpec {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        (&self.name, self.size, &self.crc32).serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ContractMemberSpec {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TupleVisitor;
        impl<'de> Visitor<'de> for TupleVisitor {
            type Value = ContractMemberSpec;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a 3-element [name, size, crc32] array")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let name: String = seq
                    .next_element()?
                    .ok_or_else(|| serde::de::Error::invalid_length(0, &self))?;
                let size: u64 = seq
                    .next_element()?
                    .ok_or_else(|| serde::de::Error::invalid_length(1, &self))?;
                let crc32: String = seq
                    .next_element()?
                    .ok_or_else(|| serde::de::Error::invalid_length(2, &self))?;
                if seq.next_element::<serde::de::IgnoredAny>()?.is_some() {
                    return Err(serde::de::Error::invalid_length(4, &self));
                }
                Ok(ContractMemberSpec { name, size, crc32 })
            }
        }

        deserializer.deserialize_seq(TupleVisitor)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateContractThumbnail {
    #[serde(rename = "matchKind", default)]
    pub match_kind: Option<String>,
    #[serde(rename = "sourceSetName", default)]
    pub source_set_name: Option<String>,
    #[serde(default)]
    pub evidence: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateContractRow {
    pub id: String,
    #[serde(rename = "coreArtifactId")]
    pub core_artifact_id: String,
    #[serde(rename = "setName")]
    pub set_name: String,
    pub title: String,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(rename = "relationKind")]
    pub relation_kind: String,
    #[serde(rename = "datParentSetName", default)]
    pub dat_parent_set_name: Option<String>,
    #[serde(rename = "archiveLayout")]
    pub archive_layout: String,
    #[serde(rename = "runtimeParentSetName", default)]
    pub runtime_parent_set_name: Option<String>,
    #[serde(rename = "runtimeContractFingerprint")]
    pub runtime_contract_fingerprint: String,
    #[serde(rename = "rawContentContractSha256")]
    pub raw_content_contract_sha256: String,
    #[serde(default)]
    pub members: Vec<ContractMemberSpec>,
    #[serde(default)]
    pub thumbnail: Option<CandidateContractThumbnail>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidatesContractDocument {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    #[serde(rename = "contractKind", default)]
    pub contract_kind: Option<String>,
    pub rows: Vec<CandidateContractRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoresContractDocument {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    #[serde(rename = "contractKind", default)]
    pub contract_kind: Option<String>,
    pub cores: Vec<CoreContractEntry>,
}

#[derive(Debug, Clone)]
pub struct VerifiedContractLedger {
    pub sha256sums_sha256: String,
    pub file_hashes: BTreeMap<String, String>,
    pub candidates_doc: CandidatesContractDocument,
    pub cores_doc: CoresContractDocument,
    pub cores_raw_values: Vec<Value>,
    pub alias_folds_raw: Value,
    pub sources_raw: Value,
}

/// Filters `candidate_members` by subtracting any member whose `(name, size, crc32_lower_8hex)`
/// appears in `parent_members`, matching split-ROM packaging in `prepare_batch.py` / `commit_batch.js`.
pub fn split_member_subtraction(
    candidate_members: &[ContractMemberSpec],
    parent_members: &[ContractMemberSpec],
) -> Vec<ContractMemberSpec> {
    let parent_keys: HashSet<(&str, u64, String)> = parent_members
        .iter()
        .map(|m| (m.name.as_str(), m.size, m.normalized_crc32_8hex()))
        .collect();

    candidate_members
        .iter()
        .filter(|m| !parent_keys.contains(&(m.name.as_str(), m.size, m.normalized_crc32_8hex())))
        .cloned()
        .collect()
}

fn read_regular_file(path: &Path, label: &str) -> anyhow::Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path)
        .with_context(|| format!("{label} is missing: {}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        bail!(
            "{label} must be a regular non-symlink file: {}",
            path.display()
        );
    }
    fs::read(path).with_context(|| format!("failed to read {label}: {}", path.display()))
}

fn validate_source_member_reference(source_ref: &str, label: &str) -> anyhow::Result<()> {
    let Some((archive_rel, member_name)) = source_ref.split_once('!') else {
        bail!("{label} sourcePath must use archive.zip!member syntax, got {source_ref:?}");
    };
    validate_safe_zip_member_name(archive_rel)
        .with_context(|| format!("{label} sourcePath archive portion is unsafe"))?;
    if !archive_rel.to_ascii_lowercase().ends_with(".zip") {
        bail!("{label} sourcePath must reference a .zip archive: {source_ref}");
    }
    validate_safe_zip_member_name(member_name)
        .with_context(|| format!("{label} sourcePath member portion is unsafe"))?;
    Ok(())
}

pub(crate) fn contract_thumbnail_match_kind(row: &CandidateContractRow) -> &'static str {
    let Some(thumb) = &row.thumbnail else {
        return "exact";
    };
    match thumb.match_kind.as_deref().unwrap_or("") {
        "parent" => "parent",
        "source-reference" => "source_reference",
        _ => {
            let evidence = thumb.evidence.as_deref().unwrap_or("").to_ascii_lowercase();
            if evidence.contains("alias") {
                "alias"
            } else {
                "exact"
            }
        }
    }
}

/// Loads `SHA256SUMS.txt` and the four contract JSON documents from `contracts_dir`,
/// verifying every file's SHA-256 digest on disk.
pub fn load_and_verify_contract_ledger(
    contracts_dir: &Path,
) -> anyhow::Result<VerifiedContractLedger> {
    let dir_meta = fs::symlink_metadata(contracts_dir)
        .with_context(|| format!("contracts_dir is missing: {}", contracts_dir.display()))?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        bail!(
            "contracts_dir must be a regular non-symlink directory: {}",
            contracts_dir.display()
        );
    }

    let sums_path = contracts_dir.join("SHA256SUMS.txt");
    let sums_bytes = read_regular_file(&sums_path, "SHA256SUMS.txt")?;
    let sha256sums_sha256 = sha256_hex(&sums_bytes);
    let sums_text =
        std::str::from_utf8(&sums_bytes).context("SHA256SUMS.txt must be valid UTF-8")?;

    let mut file_hashes = BTreeMap::new();
    for (line_no, raw_line) in sums_text.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(raw_hash) = parts.next() else {
            continue;
        };
        let Some(file_name) = parts.next() else {
            bail!("SHA256SUMS.txt line {} is malformed", line_no + 1);
        };
        if parts.next().is_some() {
            bail!("SHA256SUMS.txt line {} has extra tokens", line_no + 1);
        }
        let digest = normalize_sha256(raw_hash, &format!("SHA256SUMS.txt {file_name}"))
            .map_err(|e| anyhow!(e))?;
        if file_hashes.insert(file_name.to_string(), digest).is_some() {
            bail!("SHA256SUMS.txt repeats {file_name}");
        }
    }

    let expected_set: HashSet<&str> = CONTRACT_JSON_FILES.iter().copied().collect();
    let actual_set: HashSet<&str> = file_hashes.keys().map(String::as_str).collect();
    if actual_set != expected_set {
        bail!(
            "SHA256SUMS.txt must cover exactly {:?}, got {:?}",
            CONTRACT_JSON_FILES,
            file_hashes.keys().collect::<Vec<_>>()
        );
    }

    let mut raw_docs: HashMap<String, Value> = HashMap::with_capacity(CONTRACT_JSON_FILES.len());
    for name in CONTRACT_JSON_FILES {
        let file_path = contracts_dir.join(name);
        let bytes = read_regular_file(&file_path, name)?;
        let actual_sha = sha256_hex(&bytes);
        let expected_sha = &file_hashes[name];
        if &actual_sha != expected_sha {
            bail!("contract hash mismatch for {name}: expected {expected_sha}, got {actual_sha}");
        }
        let parsed: Value = serde_json::from_slice(&bytes)
            .with_context(|| format!("failed to parse contract JSON {name}"))?;
        raw_docs.insert(name.to_string(), parsed);
    }

    let alias_folds_raw = raw_docs.remove("alias-folds.json").unwrap();
    let sources_raw = raw_docs.remove("sources.json").unwrap();
    let candidates_val = raw_docs.remove("candidates.json").unwrap();
    let cores_val = raw_docs.remove("cores.json").unwrap();

    let cores_raw_values = cores_val
        .get("cores")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("cores.json lacks a 'cores' array"))?
        .clone();

    let candidates_doc: CandidatesContractDocument = serde_json::from_value(candidates_val)
        .context("failed to deserialize candidates.json contract ledger")?;
    let cores_doc: CoresContractDocument = serde_json::from_value(cores_val)
        .context("failed to deserialize cores.json contract ledger")?;

    Ok(VerifiedContractLedger {
        sha256sums_sha256,
        file_hashes,
        candidates_doc,
        cores_doc,
        cores_raw_values,
        alias_folds_raw,
        sources_raw,
    })
}

fn validate_manifest_internal(manifest: &ImportBatchManifest) -> anyhow::Result<()> {
    if manifest.schema_version != MANIFEST_SCHEMA_VERSION || manifest.kind != MANIFEST_KIND {
        bail!(
            "unsupported arcade import manifest: kind={:?}, schemaVersion={}",
            manifest.kind,
            manifest.schema_version
        );
    }
    validate_safe_zip_member_name(&manifest.batch_id)
        .context("manifest batchId must be a safe relative identifier")?;
    normalize_sha256(&manifest.cold_source.sha256, "coldSource.sha256").map_err(|e| anyhow!(e))?;
    normalize_sha256(
        &manifest.contracts.sha256sums_sha256,
        "contracts.sha256sumsSha256",
    )
    .map_err(|e| anyhow!(e))?;
    normalize_sha256(
        &manifest.contracts.alias_folds_sha256,
        "contracts.alias-foldsSha256",
    )
    .map_err(|e| anyhow!(e))?;
    normalize_sha256(
        &manifest.contracts.candidates_sha256,
        "contracts.candidatesSha256",
    )
    .map_err(|e| anyhow!(e))?;
    normalize_sha256(&manifest.contracts.cores_sha256, "contracts.coresSha256")
        .map_err(|e| anyhow!(e))?;
    normalize_sha256(
        &manifest.contracts.sources_sha256,
        "contracts.sourcesSha256",
    )
    .map_err(|e| anyhow!(e))?;

    for core in &manifest.cores {
        validate_safe_zip_member_name(&core.artifacts.js.path)
            .with_context(|| format!("core {} has unsafe JS path", core.id))?;
        validate_safe_zip_member_name(&core.artifacts.wasm.path)
            .with_context(|| format!("core {} has unsafe WASM path", core.id))?;
        let computed_fp = core.compute_expected_fingerprint()?;
        if let Some(pinned_fp) = &core.artifact_fingerprint {
            let pinned_norm =
                normalize_sha256(pinned_fp, &format!("core {} artifactFingerprint", core.id))
                    .map_err(|e| anyhow!(e))?;
            if pinned_norm != computed_fp {
                bail!(
                    "core {} artifactFingerprint mismatch: pinned {}, computed {}",
                    core.id,
                    pinned_norm,
                    computed_fp
                );
            }
        }
    }

    let mut resolution_states = HashMap::with_capacity(manifest.candidate_resolutions.len());
    for res in &manifest.candidate_resolutions {
        if !ALLOWED_RESOLUTION_STATES.contains(&res.state.as_str()) {
            bail!(
                "candidate {} has invalid resolution state {:?}",
                res.candidate_id,
                res.state
            );
        }
        normalize_sha256(
            &res.runtime_contract_fingerprint,
            &format!("candidate {} runtimeContractFingerprint", res.candidate_id),
        )
        .map_err(|e| anyhow!(e))?;
        normalize_sha256(
            &res.raw_content_contract_sha256,
            &format!("candidate {} rawContentContractSha256", res.candidate_id),
        )
        .map_err(|e| anyhow!(e))?;
        if resolution_states
            .insert(res.candidate_id.as_str(), res.state.as_str())
            .is_some()
        {
            bail!(
                "candidateResolutions contains duplicate candidateId {}",
                res.candidate_id
            );
        }
    }

    let mut archive_ids = HashSet::with_capacity(manifest.archives.len());
    for archive in &manifest.archives {
        if !archive_ids.insert(archive.candidate_id.as_str()) {
            bail!(
                "archives ledger contains duplicate candidateId {}",
                archive.candidate_id
            );
        }
        validate_safe_zip_member_name(&archive.archive_path)
            .with_context(|| format!("unsafe archivePath for {}", archive.candidate_id))?;
        if archive.archive_layout != "standalone" && archive.archive_layout != "split" {
            bail!(
                "candidate {} has invalid archiveLayout {:?}",
                archive.candidate_id,
                archive.archive_layout
            );
        }

        let Some(&state) = resolution_states.get(archive.candidate_id.as_str()) else {
            bail!(
                "archive candidate {} is missing from candidateResolutions",
                archive.candidate_id
            );
        };
        if !matches!(state, "blocked" | "unsupported") {
            let sha = archive.archive_sha256.as_deref().ok_or_else(|| {
                anyhow!(
                    "buildable candidate {} is missing archiveSha256",
                    archive.candidate_id
                )
            })?;
            normalize_sha256(sha, &format!("archiveSha256 for {}", archive.candidate_id))
                .map_err(|e| anyhow!(e))?;

            let mut seen_members = HashSet::with_capacity(archive.members.len());
            for (idx, member) in archive.members.iter().enumerate() {
                validate_safe_zip_member_name(&member.name).with_context(|| {
                    format!(
                        "unsafe member #{idx} name for candidate {}",
                        archive.candidate_id
                    )
                })?;
                if !seen_members.insert(member.name.as_str()) {
                    bail!(
                        "duplicate archive member {} in candidate {}",
                        member.name,
                        archive.candidate_id
                    );
                }
                if idx > 0 && archive.members[idx - 1].name.as_bytes() >= member.name.as_bytes() {
                    bail!(
                        "manifest members for candidate {} are not sorted in UTF-8 byte order",
                        archive.candidate_id
                    );
                }
                normalize_crc32_hex(
                    &member.crc32,
                    &format!("member CRC32 for {}!{}", archive.candidate_id, member.name),
                )?;
                normalize_sha256(
                    &member.sha256,
                    &format!(
                        "member SHA-256 for {}!{}",
                        archive.candidate_id, member.name
                    ),
                )
                .map_err(|e| anyhow!(e))?;
                validate_source_member_reference(
                    &member.source_path,
                    &format!("member {}!{}", archive.candidate_id, member.name),
                )?;
            }
        }
    }

    let mut thumbnail_ids = HashSet::with_capacity(manifest.thumbnails.len());
    for thumb in &manifest.thumbnails {
        if !thumbnail_ids.insert(thumb.candidate_id.as_str()) {
            bail!(
                "thumbnails ledger contains duplicate candidateId {}",
                thumb.candidate_id
            );
        }
        if let Some(sha) = &thumb.sha256 {
            normalize_sha256(sha, &format!("thumbnail sha256 for {}", thumb.candidate_id))
                .map_err(|e| anyhow!(e))?;
            let asset_path = thumb.asset_path.as_deref().ok_or_else(|| {
                anyhow!(
                    "thumbnail for {} has sha256 but lacks assetPath",
                    thumb.candidate_id
                )
            })?;
            validate_safe_zip_member_name(asset_path)?;
        }
    }

    let res_ids: HashSet<&str> = resolution_states.keys().copied().collect();
    if archive_ids != res_ids || thumbnail_ids != res_ids {
        bail!(
            "manifest candidateId coverage mismatch across resolutions, archives, and thumbnails"
        );
    }

    Ok(())
}

fn verify_manifest_contract_binding(
    manifest: &ImportBatchManifest,
    manifest_raw: &Value,
    ledger: &VerifiedContractLedger,
) -> anyhow::Result<()> {
    let expected_contracts = ManifestContractHashes {
        sha256sums_sha256: ledger.sha256sums_sha256.clone(),
        alias_folds_sha256: ledger.file_hashes["alias-folds.json"].clone(),
        candidates_sha256: ledger.file_hashes["candidates.json"].clone(),
        cores_sha256: ledger.file_hashes["cores.json"].clone(),
        sources_sha256: ledger.file_hashes["sources.json"].clone(),
    };
    let actual_contracts_norm = ManifestContractHashes {
        sha256sums_sha256: manifest.contracts.sha256sums_sha256.to_ascii_lowercase(),
        alias_folds_sha256: manifest.contracts.alias_folds_sha256.to_ascii_lowercase(),
        candidates_sha256: manifest.contracts.candidates_sha256.to_ascii_lowercase(),
        cores_sha256: manifest.contracts.cores_sha256.to_ascii_lowercase(),
        sources_sha256: manifest.contracts.sources_sha256.to_ascii_lowercase(),
    };
    if actual_contracts_norm != expected_contracts {
        bail!("manifest.contracts hash binding mismatch against SHA256SUMS.txt ledger");
    }

    // Verify `manifest.cores` matches `cores.json` sorted by `id`.
    let mut sorted_ledger_cores = ledger.cores_raw_values.clone();
    sorted_ledger_cores.sort_by(|a, b| {
        let a_id = a.get("id").and_then(Value::as_str).unwrap_or("");
        let b_id = b.get("id").and_then(Value::as_str).unwrap_or("");
        a_id.cmp(b_id)
    });
    let manifest_cores_val = manifest_raw
        .get("cores")
        .ok_or_else(|| anyhow!("manifest lacks cores array"))?;
    if canonicalize_library_json(manifest_cores_val)
        != canonicalize_library_json(&Value::Array(sorted_ledger_cores))
    {
        bail!("core contract ledger mismatch between manifest.cores and cores.json");
    }

    // Verify candidate ledger coverage and row-level contracts.
    let mut contract_by_id = HashMap::with_capacity(ledger.candidates_doc.rows.len());
    let mut contract_by_core_set = HashMap::with_capacity(ledger.candidates_doc.rows.len());
    for row in &ledger.candidates_doc.rows {
        if contract_by_id.insert(row.id.as_str(), row).is_some() {
            bail!("candidates.json contains duplicate candidate id {}", row.id);
        }
        contract_by_core_set.insert((row.core_artifact_id.as_str(), row.set_name.as_str()), row);
    }

    let resolution_by_id: HashMap<&str, &CandidateResolution> = manifest
        .candidate_resolutions
        .iter()
        .map(|r| (r.candidate_id.as_str(), r))
        .collect();
    let archive_by_id: HashMap<&str, &ManifestArchiveRecord> = manifest
        .archives
        .iter()
        .map(|a| (a.candidate_id.as_str(), a))
        .collect();
    let thumbnail_by_id: HashMap<&str, &ManifestThumbnailRecord> = manifest
        .thumbnails
        .iter()
        .map(|t| (t.candidate_id.as_str(), t))
        .collect();

    if resolution_by_id.len() != contract_by_id.len()
        || resolution_by_id
            .keys()
            .any(|id| !contract_by_id.contains_key(id))
    {
        bail!("candidate contract coverage mismatch between manifest and candidates.json");
    }

    for (candidate_id, contract) in &contract_by_id {
        let resolution = resolution_by_id[candidate_id];
        if resolution.runtime_contract_fingerprint != contract.runtime_contract_fingerprint {
            bail!("candidate {candidate_id} runtimeContractFingerprint mismatch");
        }
        if resolution.raw_content_contract_sha256 != contract.raw_content_contract_sha256 {
            bail!("candidate {candidate_id} rawContentContractSha256 mismatch");
        }

        let archive = archive_by_id[candidate_id];
        let expected_platform = contract
            .platform
            .as_deref()
            .unwrap_or("arcade")
            .to_ascii_lowercase();
        let expected_family_root = contract
            .runtime_parent_set_name
            .as_deref()
            .or(contract.dat_parent_set_name.as_deref())
            .unwrap_or(contract.set_name.as_str());
        let expected_archive_path = format!(
            "archives/{}/{}.zip",
            contract.core_artifact_id, contract.set_name
        );

        if archive.core_artifact_id != contract.core_artifact_id
            || archive.set_name != contract.set_name
            || archive.title != contract.title
            || archive.platform != expected_platform
            || archive.relation_kind != contract.relation_kind
            || archive.dat_parent_set_name != contract.dat_parent_set_name
            || archive.family_root_set_name != expected_family_root
            || archive.archive_layout != contract.archive_layout
            || archive.archive_path != expected_archive_path
        {
            bail!("candidate {candidate_id} archive metadata does not match candidates.json");
        }

        let mut expected_mounts = Vec::new();
        let mut expected_members = contract.members.clone();
        if contract.archive_layout == "split" {
            let parent_set = contract.runtime_parent_set_name.as_deref().ok_or_else(|| {
                anyhow!("split candidate {candidate_id} lacks runtimeParentSetName")
            })?;
            let parent = contract_by_core_set
                .get(&(contract.core_artifact_id.as_str(), parent_set))
                .ok_or_else(|| {
                    anyhow!(
                        "split candidate {candidate_id} lacks same-core parent {parent_set} in candidates.json"
                    )
                })?;
            expected_mounts.push(ManifestArchiveMount {
                role: "parent".to_string(),
                candidate_id: parent.id.clone(),
                path: format!(
                    "archives/{}/{}.zip",
                    parent.core_artifact_id, parent.set_name
                ),
            });
            expected_members = split_member_subtraction(&contract.members, &parent.members);
        }
        expected_mounts.push(ManifestArchiveMount {
            role: "primary".to_string(),
            candidate_id: (*candidate_id).to_string(),
            path: expected_archive_path,
        });
        if archive.mounts != expected_mounts {
            bail!("candidate {candidate_id} mounts do not match split/standalone contract");
        }

        if !matches!(resolution.state.as_str(), "blocked" | "unsupported") {
            expected_members.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
            let expected_tuples: Vec<(&str, u64, String)> = expected_members
                .iter()
                .map(|m| (m.name.as_str(), m.size, m.normalized_crc32_8hex()))
                .collect();
            let actual_tuples: Vec<(&str, u64, String)> = archive
                .members
                .iter()
                .map(|m| {
                    let lower = m.crc32.trim().to_ascii_lowercase();
                    (m.name.as_str(), m.size, format!("{lower:0>8}"))
                })
                .collect();
            if actual_tuples != expected_tuples {
                bail!(
                    "candidate {candidate_id} archive members do not match expected contract output"
                );
            }
        }

        let thumbnail = thumbnail_by_id[candidate_id];
        let expected_source_set = contract
            .thumbnail
            .as_ref()
            .and_then(|t| t.source_set_name.as_deref())
            .unwrap_or(contract.set_name.as_str())
            .to_ascii_lowercase();
        let expected_match_kind = contract_thumbnail_match_kind(contract);
        if thumbnail.source_set_name != expected_source_set
            || thumbnail.match_kind != expected_match_kind
        {
            bail!("candidate {candidate_id} thumbnail contract binding mismatch");
        }
    }

    Ok(())
}

/// Parses a `w165-import-batch-v1` manifest JSON file, verifies its canonical
/// `manifestSha256` self-integrity digest, and (when `contracts_dir` is provided)
/// verifies `SHA256SUMS.txt` and all four contract JSON ledgers against the manifest.
pub fn parse_and_verify_manifest(
    manifest_path: &Path,
    contracts_dir: Option<&Path>,
) -> anyhow::Result<ImportBatchManifest> {
    let raw_bytes = read_regular_file(manifest_path, "manifest.json")?;
    let raw_value: Value =
        serde_json::from_slice(&raw_bytes).context("failed to parse manifest JSON")?;
    let obj = raw_value
        .as_object()
        .ok_or_else(|| anyhow!("manifest JSON root must be an object"))?;

    let kind = obj.get("kind").and_then(Value::as_str).unwrap_or_default();
    let schema_version = obj
        .get("schemaVersion")
        .and_then(Value::as_u64)
        .unwrap_or_default();
    if kind != MANIFEST_KIND || schema_version != MANIFEST_SCHEMA_VERSION as u64 {
        bail!("unsupported arcade import manifest (kind={kind:?}, schemaVersion={schema_version})");
    }

    let claimed_raw = obj
        .get("manifestSha256")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("manifestSha256 must be a 64-character SHA-256 string"))?;
    let claimed_sha = normalize_sha256(claimed_raw, "manifestSha256").map_err(|e| anyhow!(e))?;

    let mut body_obj = obj.clone();
    body_obj.remove("manifestSha256");
    let actual_sha = hash_canonical_library_json(&Value::Object(body_obj));
    if actual_sha != claimed_sha {
        bail!("manifestSha256 mismatch: expected {claimed_sha}, got {actual_sha}");
    }

    let mut manifest: ImportBatchManifest = serde_json::from_value(raw_value.clone())
        .context("failed to deserialize w165-import-batch-v1 manifest")?;
    manifest.manifest_sha256 = claimed_sha;

    validate_manifest_internal(&manifest)?;

    if let Some(dir) = contracts_dir {
        let ledger = load_and_verify_contract_ledger(dir)?;
        verify_manifest_contract_binding(&manifest, &raw_value, &ledger)?;
    }

    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zip_det::{build_deterministic_zip, verify_manifest_archives_parallel};
    use serde_json::json;
    use tempfile::TempDir;

    fn setup_manifest_fixture() -> (
        TempDir,
        std::path::PathBuf,
        std::path::PathBuf,
        std::path::PathBuf,
    ) {
        let tmp = TempDir::new().unwrap();
        let batch_root = tmp.path().join("batch");
        let contracts_dir = tmp.path().join("contracts");
        fs::create_dir_all(batch_root.join("archives/fbalpha2012_cps2_028")).unwrap();
        fs::create_dir_all(&contracts_dir).unwrap();

        // Build parent standalone archive (`1944`) and split child archive (`1944j`)
        let shared_rom = b"shared-cps2-graphics".to_vec();
        let parent_prog = b"parent-1944-prog".to_vec();
        let clone_prog = b"clone-1944j-prog".to_vec();

        let (parent_zip, parent_verified) = build_deterministic_zip(&[
            ("nff.13m".into(), shared_rom.clone()),
            ("nffu.03".into(), parent_prog.clone()),
        ])
        .unwrap();
        let (clone_zip, clone_verified) =
            build_deterministic_zip(&[("nffj.03".into(), clone_prog.clone())]).unwrap();

        fs::write(
            batch_root.join("archives/fbalpha2012_cps2_028/1944.zip"),
            &parent_zip,
        )
        .unwrap();
        fs::write(
            batch_root.join("archives/fbalpha2012_cps2_028/1944j.zip"),
            &clone_zip,
        )
        .unwrap();

        let js_sha = "28f5e5e47bb609aaba7ea1cd99270d8b8854c4e3dfd9a4213a083964e05e2627";
        let wasm_sha = "67a5ff138215511cf9ab3af872d6499cf4b5a8bb1bae530cbceebd33c050f4e1";
        let dat_sha = "4d0d953871e18275862258562eaa6f55d9b633967669673787c13407a41b2636";
        let commit = "d618e992f33bc79d040f01e3b1589a05566725d9";
        let core_fp = compute_core_artifact_fingerprint(&CoreArtifactIdentity {
            core_name: "fbalpha2012_cps2".into(),
            display_version: "v0.2.97.28".into(),
            source_commit: commit.into(),
            js_sha256: js_sha.into(),
            wasm_sha256: wasm_sha.into(),
            dat_sha256: Some(dat_sha.into()),
            bios_manifest_sha256: None,
        })
        .unwrap();

        let core_entry = json!({
            "id": "fbalpha2012_cps2_028",
            "coreName": "fbalpha2012_cps2",
            "runtimeVersion": "v0.2.97.28",
            "contractEnabled": true,
            "artifactFingerprint": core_fp,
            "artifacts": {
                "js": { "path": "data/cores/fbalpha2012_cps2.js", "sha256": js_sha, "hashMode": "raw" },
                "wasm": { "path": "data/cores/fbalpha2012_cps2.wasm", "sha256": wasm_sha, "hashMode": "raw" }
            },
            "source": { "commit": commit },
            "contract": { "kind": "dat", "name": "cps2.dat", "sha256": dat_sha }
        });

        let shared_crc = format!("{:08x}", crc32fast::hash(&shared_rom));
        let parent_crc = format!("{:08x}", crc32fast::hash(&parent_prog));
        let clone_crc = format!("{:08x}", crc32fast::hash(&clone_prog));

        let fp_p = "1".repeat(64);
        let raw_p = "2".repeat(64);
        let fp_c = "3".repeat(64);
        let raw_c = "4".repeat(64);

        let candidates_json = json!({
            "schemaVersion": 1,
            "rows": [
                {
                    "id": "fbalpha2012:1944",
                    "coreArtifactId": "fbalpha2012_cps2_028",
                    "setName": "1944",
                    "title": "1944 - the loop master (USA)",
                    "platform": "CPS2",
                    "relationKind": "parent",
                    "datParentSetName": null,
                    "archiveLayout": "standalone",
                    "runtimeParentSetName": null,
                    "runtimeContractFingerprint": fp_p,
                    "rawContentContractSha256": raw_p,
                    "members": [
                        ["nff.13m", shared_rom.len(), shared_crc],
                        ["nffu.03", parent_prog.len(), parent_crc]
                    ],
                    "thumbnail": {
                        "matchKind": "direct-or-alias",
                        "sourceSetName": "1944",
                        "evidence": "exact driver screenshot"
                    }
                },
                {
                    "id": "fbalpha2012:1944j",
                    "coreArtifactId": "fbalpha2012_cps2_028",
                    "setName": "1944j",
                    "title": "1944 - the loop master (Japan)",
                    "platform": "CPS2",
                    "relationKind": "clone",
                    "datParentSetName": "1944",
                    "archiveLayout": "split",
                    "runtimeParentSetName": "1944",
                    "runtimeContractFingerprint": fp_c,
                    "rawContentContractSha256": raw_c,
                    "members": [
                        ["nff.13m", shared_rom.len(), shared_crc],
                        ["nffj.03", clone_prog.len(), clone_crc]
                    ],
                    "thumbnail": {
                        "matchKind": "source-reference",
                        "sourceSetName": "1944",
                        "evidence": "selected source screenshot"
                    }
                }
            ]
        });

        let docs = [
            (
                "alias-folds.json",
                json!({ "schemaVersion": 1, "rows": [] }),
            ),
            ("candidates.json", candidates_json),
            (
                "cores.json",
                json!({ "schemaVersion": 1, "cores": [core_entry.clone()] }),
            ),
            ("sources.json", json!({ "schemaVersion": 1, "inputs": [] })),
        ];

        let mut sums_lines = Vec::new();
        let mut hashes = BTreeMap::new();
        for (name, doc) in &docs {
            let bytes = format!("{}\n", serde_json::to_string_pretty(doc).unwrap()).into_bytes();
            let digest = sha256_hex(&bytes);
            fs::write(contracts_dir.join(name), &bytes).unwrap();
            sums_lines.push(format!("{digest}  {name}"));
            hashes.insert(*name, digest);
        }
        let sums_bytes = format!("{}\n", sums_lines.join("\n")).into_bytes();
        let sums_sha = sha256_hex(&sums_bytes);
        fs::write(contracts_dir.join("SHA256SUMS.txt"), &sums_bytes).unwrap();

        let mut manifest_body = json!({
            "schemaVersion": 1,
            "kind": "w165-import-batch-v1",
            "batchId": "w165-testbatch",
            "coldSource": { "sha256": "a".repeat(64), "fileSize": 999 },
            "contracts": {
                "sha256sumsSha256": sums_sha,
                "alias-foldsSha256": hashes["alias-folds.json"],
                "candidatesSha256": hashes["candidates.json"],
                "coresSha256": hashes["cores.json"],
                "sourcesSha256": hashes["sources.json"]
            },
            "cores": [core_entry],
            "candidateResolutions": [
                {
                    "candidateId": "fbalpha2012:1944",
                    "runtimeContractFingerprint": fp_p,
                    "rawContentContractSha256": raw_p,
                    "state": "ready",
                    "reasons": []
                },
                {
                    "candidateId": "fbalpha2012:1944j",
                    "runtimeContractFingerprint": fp_c,
                    "rawContentContractSha256": raw_c,
                    "state": "unverified",
                    "reasons": []
                }
            ],
            "archives": [
                {
                    "candidateId": "fbalpha2012:1944",
                    "coreArtifactId": "fbalpha2012_cps2_028",
                    "setName": "1944",
                    "title": "1944 - the loop master (USA)",
                    "platform": "cps2",
                    "relationKind": "parent",
                    "datParentSetName": null,
                    "familyRootSetName": "1944",
                    "archiveLayout": "standalone",
                    "archivePath": "archives/fbalpha2012_cps2_028/1944.zip",
                    "archiveSha256": sha256_hex(&parent_zip),
                    "archiveSize": parent_zip.len(),
                    "mounts": [
                        {
                            "role": "primary",
                            "candidateId": "fbalpha2012:1944",
                            "path": "archives/fbalpha2012_cps2_028/1944.zip"
                        }
                    ],
                    "members": parent_verified.iter().map(|m| json!({
                        "name": m.name,
                        "size": m.size,
                        "crc32": m.crc32,
                        "sha256": m.sha256,
                        "sourcePath": format!("roms/1944.zip!{}", m.name)
                    })).collect::<Vec<_>>()
                },
                {
                    "candidateId": "fbalpha2012:1944j",
                    "coreArtifactId": "fbalpha2012_cps2_028",
                    "setName": "1944j",
                    "title": "1944 - the loop master (Japan)",
                    "platform": "cps2",
                    "relationKind": "clone",
                    "datParentSetName": "1944",
                    "familyRootSetName": "1944",
                    "archiveLayout": "split",
                    "archivePath": "archives/fbalpha2012_cps2_028/1944j.zip",
                    "archiveSha256": sha256_hex(&clone_zip),
                    "archiveSize": clone_zip.len(),
                    "mounts": [
                        {
                            "role": "parent",
                            "candidateId": "fbalpha2012:1944",
                            "path": "archives/fbalpha2012_cps2_028/1944.zip"
                        },
                        {
                            "role": "primary",
                            "candidateId": "fbalpha2012:1944j",
                            "path": "archives/fbalpha2012_cps2_028/1944j.zip"
                        }
                    ],
                    "members": clone_verified.iter().map(|m| json!({
                        "name": m.name,
                        "size": m.size,
                        "crc32": m.crc32,
                        "sha256": m.sha256,
                        "sourcePath": format!("roms/1944.zip!{}", m.name)
                    })).collect::<Vec<_>>()
                }
            ],
            "thumbnails": [
                {
                    "candidateId": "fbalpha2012:1944",
                    "sourceSetName": "1944",
                    "matchKind": "exact"
                },
                {
                    "candidateId": "fbalpha2012:1944j",
                    "sourceSetName": "1944",
                    "matchKind": "source_reference"
                }
            ],
            "summary": {
                "candidateRows": 2,
                "runtimeCoreScopedContracts": 2,
                "globalRawPayloadIdentities": 2
            }
        });

        let manifest_sha = hash_canonical_library_json(&manifest_body);
        manifest_body
            .as_object_mut()
            .unwrap()
            .insert("manifestSha256".into(), Value::String(manifest_sha));

        let manifest_path = batch_root.join("manifest.json");
        fs::write(
            &manifest_path,
            format!("{}\n", canonicalize_library_json(&manifest_body)),
        )
        .unwrap();

        (tmp, batch_root, manifest_path, contracts_dir)
    }

    #[test]
    fn parses_and_verifies_manifest_contract_binding_and_parallel_archives() {
        let (_tmp, batch_root, manifest_path, contracts_dir) = setup_manifest_fixture();

        // Without contracts_dir
        let parsed_only = parse_and_verify_manifest(&manifest_path, None).unwrap();
        assert_eq!(parsed_only.batch_id, "w165-testbatch");
        assert_eq!(parsed_only.archives.len(), 2);

        // With contracts_dir (SHA256SUMS.txt + 4 contract JSON ledgers)
        let parsed_bound = parse_and_verify_manifest(&manifest_path, Some(&contracts_dir)).unwrap();
        assert_eq!(parsed_bound, parsed_only);

        // Parallel archive verification across the batch
        let count = verify_manifest_archives_parallel(&batch_root, &parsed_bound).unwrap();
        assert_eq!(count, 2);
    }

    #[test]
    fn rejects_tampered_manifest_sha256_or_tampered_contract_files() {
        let (_tmp, _batch_root, manifest_path, contracts_dir) = setup_manifest_fixture();

        // 1. Tamper manifest content without recomputing manifestSha256
        let raw_text = fs::read_to_string(&manifest_path).unwrap();
        let tampered_text = raw_text.replace("w165-testbatch", "w165-evilbatch");
        let tampered_path = manifest_path.with_file_name("tampered-manifest.json");
        fs::write(&tampered_path, tampered_text).unwrap();

        let err = parse_and_verify_manifest(&tampered_path, None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("manifestSha256 mismatch"), "got: {err}");

        // 2. Tamper sources.json on disk so SHA256SUMS.txt fails
        let sources_path = contracts_dir.join("sources.json");
        let orig_sources = fs::read(&sources_path).unwrap();
        fs::write(&sources_path, b"{\"schemaVersion\":1,\"inputs\":[1]}\n").unwrap();
        let err_contract = parse_and_verify_manifest(&manifest_path, Some(&contracts_dir))
            .unwrap_err()
            .to_string();
        assert!(
            err_contract.contains("contract hash mismatch for sources.json"),
            "got: {err_contract}"
        );

        // 3. Restore sources.json, tamper SHA256SUMS.txt with trailing newline so sumsSha256 mismatches manifest.contracts
        fs::write(&sources_path, orig_sources).unwrap();
        let mut sums = fs::read(contracts_dir.join("SHA256SUMS.txt")).unwrap();
        sums.push(b'\n');
        fs::write(contracts_dir.join("SHA256SUMS.txt"), sums).unwrap();
        let err_binding = parse_and_verify_manifest(&manifest_path, Some(&contracts_dir))
            .unwrap_err()
            .to_string();
        assert!(
            err_binding.contains("manifest.contracts hash binding mismatch"),
            "got: {err_binding}"
        );
    }

    #[test]
    fn subtracts_parent_members_with_normalized_8hex_crc32() {
        let parent = vec![
            ContractMemberSpec::new("shared_a.rom", 1024, "004F2A"),
            ContractMemberSpec::new("shared_b.rom", 2048, "deadbeef"),
        ];
        let child = vec![
            ContractMemberSpec::new("shared_a.rom", 1024, "00004f2a"),
            ContractMemberSpec::new("clone_only.rom", 512, "12345678"),
            ContractMemberSpec::new("shared_a.rom", 4096, "00004f2a"), // different size -> kept!
            ContractMemberSpec::new("shared_b.rom", 2048, "DEADBEEF"),
        ];

        let diff = split_member_subtraction(&child, &parent);
        assert_eq!(
            diff,
            vec![
                ContractMemberSpec::new("clone_only.rom", 512, "12345678"),
                ContractMemberSpec::new("shared_a.rom", 4096, "00004f2a"),
            ]
        );
    }
}
