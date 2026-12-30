use serde::Serialize;
use serde_json::json;

use crate::{
    CoreError,
    canonical::{hash_canonical_library_json, sha256_hex},
    normalize_sha256,
};

#[derive(Debug, Clone)]
pub struct CoreArtifactIdentity {
    pub core_name: String,
    pub display_version: String,
    pub source_commit: String,
    pub js_sha256: String,
    pub wasm_sha256: String,
    pub dat_sha256: Option<String>,
    pub bios_manifest_sha256: Option<String>,
}

pub fn compute_core_artifact_fingerprint(
    identity: &CoreArtifactIdentity,
) -> Result<String, CoreError> {
    if identity.core_name.trim().is_empty() {
        return Err(CoreError::Validation("coreName must be non-empty".into()));
    }
    if identity.display_version.trim().is_empty() {
        return Err(CoreError::Validation(
            "displayVersion must be non-empty".into(),
        ));
    }
    if identity.source_commit.trim().is_empty() {
        return Err(CoreError::Validation(
            "sourceCommit must be non-empty".into(),
        ));
    }
    let js_sha = normalize_sha256(&identity.js_sha256, "jsSha256")?;
    let wasm_sha = normalize_sha256(&identity.wasm_sha256, "wasmSha256")?;
    let dat_sha = match &identity.dat_sha256 {
        Some(v) => Some(normalize_sha256(v, "datSha256")?),
        None => None,
    };
    let bios_sha = match &identity.bios_manifest_sha256 {
        Some(v) => Some(normalize_sha256(v, "biosManifestSha256")?),
        None => None,
    };

    let canonical = json!({
        "schemaVersion": 1,
        "kind": "core-artifact-v1",
        "coreName": identity.core_name,
        "displayVersion": identity.display_version,
        "sourceCommit": identity.source_commit,
        "jsSha256": js_sha,
        "wasmSha256": wasm_sha,
        "datSha256": dat_sha,
        "biosManifestSha256": bios_sha,
    });
    Ok(hash_canonical_library_json(&canonical))
}

#[derive(Debug, Clone)]
pub struct BuildIdentity {
    pub logical_rom_scope: String,
    pub set_name_normalized: String,
    pub core_artifact_fingerprint: String,
    pub archive_sha256: Option<String>,
    pub content_manifest_sha256: String,
    pub archive_layout: String,
    pub runtime_parent_build_fingerprint: Option<String>,
    pub bios_manifest_sha256: Option<String>,
}

/// Fixed-field-order struct matching `JSON.stringify({...})` in `build-contract.js`
#[derive(Serialize)]
struct CanonicalBuildPreimage {
    #[serde(rename = "logicalRomScope")]
    logical_rom_scope: String,
    #[serde(rename = "setNameNormalized")]
    set_name_normalized: String,
    #[serde(rename = "coreArtifactFingerprint")]
    core_artifact_fingerprint: String,
    #[serde(rename = "archiveSha256")]
    archive_sha256: Option<String>,
    #[serde(rename = "contentManifestSha256")]
    content_manifest_sha256: String,
    #[serde(rename = "archiveLayout")]
    archive_layout: String,
    #[serde(rename = "runtimeParentBuildFingerprint")]
    runtime_parent_build_fingerprint: Option<String>,
    #[serde(rename = "biosManifestSha256")]
    bios_manifest_sha256: Option<String>,
}

fn valid_set_name(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_'))
}

fn valid_logical_scope(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || !matches!(bytes[0], b'a'..=b'z' | b'0'..=b'9') {
        return false;
    }
    bytes
        .iter()
        .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b':' | b'.' | b'_' | b'/' | b'-'))
}

pub fn canonicalize_build_fingerprint(identity: &BuildIdentity) -> Result<String, CoreError> {
    let scope = identity.logical_rom_scope.trim().to_string();
    if !valid_logical_scope(&scope) {
        return Err(CoreError::Validation(
            "logicalRomScope must be a stable lowercase scope key".into(),
        ));
    }
    let set_name = identity.set_name_normalized.trim().to_ascii_lowercase();
    if !valid_set_name(&set_name) {
        return Err(CoreError::Validation(
            "setNameNormalized must be a lowercase canonical shortname".into(),
        ));
    }
    if identity.archive_layout != "standalone" && identity.archive_layout != "split" {
        return Err(CoreError::Validation(
            "archiveLayout must be standalone or split".into(),
        ));
    }
    let parent_fp = match &identity.runtime_parent_build_fingerprint {
        Some(v) => Some(normalize_sha256(v, "runtimeParentBuildFingerprint")?),
        None => None,
    };
    if identity.archive_layout == "standalone" && parent_fp.is_some() {
        return Err(CoreError::Validation(
            "standalone archiveLayout cannot have a runtime parent".into(),
        ));
    }
    if identity.archive_layout == "split" && parent_fp.is_none() {
        return Err(CoreError::Validation(
            "split archiveLayout requires a runtime parent".into(),
        ));
    }
    let preimage = CanonicalBuildPreimage {
        logical_rom_scope: scope,
        set_name_normalized: set_name,
        core_artifact_fingerprint: normalize_sha256(
            &identity.core_artifact_fingerprint,
            "coreArtifactFingerprint",
        )?,
        archive_sha256: match &identity.archive_sha256 {
            Some(v) => Some(normalize_sha256(v, "archiveSha256")?),
            None => None,
        },
        content_manifest_sha256: normalize_sha256(
            &identity.content_manifest_sha256,
            "contentManifestSha256",
        )?,
        archive_layout: identity.archive_layout.clone(),
        runtime_parent_build_fingerprint: parent_fp,
        bios_manifest_sha256: match &identity.bios_manifest_sha256 {
            Some(v) => Some(normalize_sha256(v, "biosManifestSha256")?),
            None => None,
        },
    };
    Ok(serde_json::to_string(&preimage).expect("CanonicalBuildPreimage serialization infallible"))
}

pub fn compute_build_fingerprint(identity: &BuildIdentity) -> Result<String, CoreError> {
    let preimage = canonicalize_build_fingerprint(identity)?;
    Ok(sha256_hex(preimage.as_bytes()))
}

pub fn compute_compatibility_status(
    static_status: &str,
    accepted_result: Option<&str>,
) -> Result<&'static str, CoreError> {
    match static_status {
        "complete" | "blocked" | "unsupported" => {}
        other => {
            return Err(CoreError::Validation(format!(
                "unknown static status: {other}"
            )));
        }
    }
    if let Some(res) = accepted_result {
        match res {
            "passed" | "failed" => {}
            "inconclusive" => {
                return Err(CoreError::Validation(
                    "inconclusive validation cannot be accepted".into(),
                ));
            }
            other => {
                return Err(CoreError::Validation(format!(
                    "unknown validation result: {other}"
                )));
            }
        }
    }
    Ok(match static_status {
        "unsupported" => "unsupported",
        "blocked" => "blocked",
        _ => match accepted_result {
            None => "unverified",
            Some("passed") => "ready",
            _ => "blocked",
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_exact_build_fingerprint_field_order() {
        let h = "a".repeat(64);
        let id = BuildIdentity {
            logical_rom_scope: "manual:rom:42".into(),
            set_name_normalized: "contra".into(),
            core_artifact_fingerprint: h.clone(),
            archive_sha256: Some(h.clone()),
            content_manifest_sha256: h.clone(),
            archive_layout: "standalone".into(),
            runtime_parent_build_fingerprint: None,
            bios_manifest_sha256: None,
        };
        let pre = canonicalize_build_fingerprint(&id).unwrap();
        assert!(pre.starts_with(r#"{"logicalRomScope":"manual:rom:42","setNameNormalized":"contra","coreArtifactFingerprint":"#));
        assert_eq!(compute_build_fingerprint(&id).unwrap().len(), 64);
    }

    #[test]
    fn enforces_split_vs_standalone_parent_invariant() {
        let h = "b".repeat(64);
        let bad_split = BuildIdentity {
            logical_rom_scope: "w165:kof97pls".into(),
            set_name_normalized: "kof97pls".into(),
            core_artifact_fingerprint: h.clone(),
            archive_sha256: Some(h.clone()),
            content_manifest_sha256: h.clone(),
            archive_layout: "split".into(),
            runtime_parent_build_fingerprint: None,
            bios_manifest_sha256: None,
        };
        assert!(compute_build_fingerprint(&bad_split).is_err());

        let bad_standalone = BuildIdentity {
            archive_layout: "standalone".into(),
            runtime_parent_build_fingerprint: Some(h),
            ..bad_split
        };
        assert!(compute_build_fingerprint(&bad_standalone).is_err());
    }

    #[test]
    fn matches_nodejs_core_artifact_and_build_fingerprint_golden_vectors() {
        let core_with_bios = CoreArtifactIdentity {
            core_name: "fbneo".into(),
            display_version: "builtin-v1".into(),
            source_commit: "builtin-seed".into(),
            js_sha256: "1".repeat(64),
            wasm_sha256: "2".repeat(64),
            dat_sha256: Some("3".repeat(64)),
            bios_manifest_sha256: Some("4".repeat(64)),
        };
        assert_eq!(
            compute_core_artifact_fingerprint(&core_with_bios).unwrap(),
            "a86879737dbdaf694ed36ae06a5b5afd270a98816d6f254c56634a9eeed51da6"
        );

        let core_nulls = CoreArtifactIdentity {
            core_name: "fceumm".into(),
            display_version: "builtin-v1".into(),
            source_commit: "builtin-seed".into(),
            js_sha256: "A".repeat(64),
            wasm_sha256: "B".repeat(64),
            dat_sha256: None,
            bios_manifest_sha256: None,
        };
        assert_eq!(
            compute_core_artifact_fingerprint(&core_nulls).unwrap(),
            "bb92184289e10eaf6ad5e6e58304835e2df68547b6b2d46a49dcaa5e09012a50"
        );

        assert!(
            compute_core_artifact_fingerprint(&CoreArtifactIdentity {
                core_name: "   ".into(),
                ..core_nulls.clone()
            })
            .is_err()
        );
        assert!(
            compute_core_artifact_fingerprint(&CoreArtifactIdentity {
                display_version: "".into(),
                ..core_nulls.clone()
            })
            .is_err()
        );
        assert!(
            compute_core_artifact_fingerprint(&CoreArtifactIdentity {
                source_commit: "\t".into(),
                ..core_nulls
            })
            .is_err()
        );

        let base_build = BuildIdentity {
            logical_rom_scope: "legacy:rom:1".into(),
            set_name_normalized: " KOF97 ".into(),
            core_artifact_fingerprint: "A".repeat(64),
            archive_sha256: Some("B".repeat(64)),
            content_manifest_sha256: "C".repeat(64),
            archive_layout: "standalone".into(),
            runtime_parent_build_fingerprint: None,
            bios_manifest_sha256: Some("D".repeat(64)),
        };
        let baseline_fp = compute_build_fingerprint(&base_build).unwrap();
        assert_eq!(
            baseline_fp,
            "ec07dbbaddde2310f572a9406c3e305914698b86fad946482f1e3651527d8c55"
        );

        let split_build = BuildIdentity {
            logical_rom_scope: "w165:kof97pls".into(),
            set_name_normalized: "kof97pls".into(),
            core_artifact_fingerprint: "A".repeat(64),
            archive_sha256: None,
            content_manifest_sha256: "C".repeat(64),
            archive_layout: "split".into(),
            runtime_parent_build_fingerprint: Some("E".repeat(64)),
            bios_manifest_sha256: None,
        };
        let split_fp = compute_build_fingerprint(&split_build).unwrap();
        assert_eq!(
            split_fp,
            "b0d470f47190a7518ea6a9f9fd3afe9d9726e9bd9ba014acb33d2232ca7f90a8"
        );

        // Every single one of the 8 fields participates in the build fingerprint
        let variants = [
            BuildIdentity {
                logical_rom_scope: "legacy:rom:7".into(),
                ..base_build.clone()
            },
            BuildIdentity {
                set_name_normalized: "kof98".into(),
                ..base_build.clone()
            },
            BuildIdentity {
                core_artifact_fingerprint: "e".repeat(64),
                ..base_build.clone()
            },
            BuildIdentity {
                archive_sha256: Some("e".repeat(64)),
                ..base_build.clone()
            },
            BuildIdentity {
                content_manifest_sha256: "e".repeat(64),
                ..base_build.clone()
            },
            BuildIdentity {
                bios_manifest_sha256: None,
                ..base_build.clone()
            },
            BuildIdentity {
                archive_layout: "split".into(),
                runtime_parent_build_fingerprint: Some("e".repeat(64)),
                ..base_build.clone()
            },
        ];
        for v in &variants {
            assert_ne!(compute_build_fingerprint(v).unwrap(), baseline_fp);
        }
        assert_ne!(
            compute_build_fingerprint(&BuildIdentity {
                runtime_parent_build_fingerprint: Some("f".repeat(64)),
                ..split_build
            })
            .unwrap(),
            split_fp
        );

        // Validation rejections matching build-contract.js
        assert!(
            compute_build_fingerprint(&BuildIdentity {
                logical_rom_scope: "UPPER:rom:1".into(),
                ..base_build.clone()
            })
            .is_err()
        );
        assert!(
            compute_build_fingerprint(&BuildIdentity {
                logical_rom_scope: "-leading-dash".into(),
                ..base_build.clone()
            })
            .is_err()
        );
        assert!(
            compute_build_fingerprint(&BuildIdentity {
                set_name_normalized: "bad-dash".into(),
                ..base_build.clone()
            })
            .is_err()
        );
        assert!(
            compute_build_fingerprint(&BuildIdentity {
                archive_layout: "merged".into(),
                ..base_build
            })
            .is_err()
        );
    }

    #[test]
    fn computes_compatibility_status_per_build_contract() {
        assert_eq!(
            compute_compatibility_status("unsupported", None).unwrap(),
            "unsupported"
        );
        assert_eq!(
            compute_compatibility_status("blocked", None).unwrap(),
            "blocked"
        );
        assert_eq!(
            compute_compatibility_status("blocked", Some("passed")).unwrap(),
            "blocked"
        );
        assert_eq!(
            compute_compatibility_status("complete", None).unwrap(),
            "unverified"
        );
        assert_eq!(
            compute_compatibility_status("complete", Some("passed")).unwrap(),
            "ready"
        );
        assert_eq!(
            compute_compatibility_status("complete", Some("failed")).unwrap(),
            "blocked"
        );
        assert!(compute_compatibility_status("complete", Some("inconclusive")).is_err());
        assert!(compute_compatibility_status("unknown", None).is_err());
        assert!(compute_compatibility_status("complete", Some("unknown")).is_err());
    }
}
