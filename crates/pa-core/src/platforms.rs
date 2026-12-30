use crate::canonical::sha256_hex;

pub const BUILTIN_CORE_NAMES: &[&str] = &[
    "fbneo",
    "mame2003_plus",
    "fbalpha2012",
    "fbalpha2012_cps1",
    "fbalpha2012_cps2",
    "fceumm",
    "nestopia",
    "quicknes",
    "snes9x",
    "mgba",
    "gambatte",
    "gearboy",
    "tgbdual",
    "vba_next",
    "genesis_plus_gx",
    "picodrive",
    "gearsystem",
    "pcsx_rearmed",
];

pub fn core_bios_subdirs(core_name: &str) -> &'static [&'static str] {
    match core_name {
        "fbneo" | "mame2003_plus" | "fbalpha2012" | "fbalpha2012_cps1" | "fbalpha2012_cps2" => {
            &["arcade"]
        }
        "fceumm" | "nestopia" => &["fds"],
        "pcsx_rearmed" => &["psx"],
        _ => &[],
    }
}

pub fn platform_default_core(platform: &str) -> Option<&'static str> {
    match platform {
        "arcade" => Some("fbneo"),
        "nes" | "famicom" | "fds" => Some("fceumm"),
        "sfc" | "snes" => Some("snes9x"),
        "gb" | "gbc" | "gba" => Some("mgba"),
        "megadrive" | "genesis" | "sms" | "gamegear" => Some("genesis_plus_gx"),
        "psx" => Some("pcsx_rearmed"),
        _ => None,
    }
}

pub fn is_allowed_platform(platform: &str) -> bool {
    platform_default_core(platform).is_some()
}

pub fn platform_archive_extension(platform: &str) -> &'static str {
    match platform {
        "arcade" => ".zip",
        "nes" | "famicom" => ".nes",
        "fds" => ".fds",
        "sfc" | "snes" => ".sfc",
        "gb" => ".gb",
        "gbc" => ".gbc",
        "gba" => ".gba",
        "megadrive" | "genesis" => ".md",
        "sms" => ".sms",
        "gamegear" => ".gg",
        "psx" => ".bin",
        _ => ".bin",
    }
}

pub fn platform_allowed_extensions(platform: &str) -> &'static [&'static str] {
    match platform {
        "arcade" => &[".zip"],
        "nes" | "famicom" => &[".nes", ".unif", ".unf", ".zip"],
        "fds" => &[".fds", ".zip"],
        "sfc" | "snes" => &[".smc", ".sfc", ".zip"],
        "gb" => &[".gb", ".zip"],
        "gbc" => &[".gb", ".gbc", ".cgb", ".sgb", ".zip"],
        "gba" => &[".gba", ".zip"],
        "megadrive" | "genesis" => &[".md", ".gen", ".smd", ".bin", ".zip"],
        "sms" => &[".sms", ".zip"],
        "gamegear" => &[".gg", ".zip"],
        "psx" => &[".chd", ".cue", ".bin", ".iso", ".pbp", ".m3u"],
        _ => &[],
    }
}

pub fn is_allowed_extension_for_platform(platform: &str, file_name: &str) -> bool {
    let allowed = platform_allowed_extensions(platform);
    if allowed.is_empty() {
        return false;
    }
    let base = file_name.rsplit(['/', '\\']).next().unwrap_or(file_name);
    let Some(dot_idx) = base.rfind('.') else {
        return false;
    };
    if dot_idx == 0 || base == ".." {
        return false;
    }
    let ext = base[dot_idx..].to_ascii_lowercase();
    allowed.contains(&ext.as_str())
}

pub const MAX_SET_NAME_LEN: usize = 128;

pub fn append_set_name_suffix(base: &str, suffix: &str) -> String {
    if suffix.len() >= MAX_SET_NAME_LEN {
        return suffix[..MAX_SET_NAME_LEN].to_string();
    }
    let max_prefix = MAX_SET_NAME_LEN - suffix.len();
    let trimmed = if base.len() > max_prefix {
        base[..max_prefix].trim_end_matches('_')
    } else {
        base.trim_end_matches('_')
    };
    if trimmed.is_empty() {
        format!("upload{suffix}")
    } else {
        format!("{trimmed}{suffix}")
    }
}

pub fn canonical_set_name(file_name: &str) -> String {
    let has_non_ascii = !file_name.is_ascii();
    let base = match file_name.rfind(['/', '\\']) {
        Some(sep_idx) => &file_name[sep_idx + 1..],
        None => file_name,
    };
    let stem = match base.rfind('.') {
        Some(dot_idx) if dot_idx > 0 && base != ".." => {
            &file_name[..file_name.len() - (base.len() - dot_idx)]
        }
        _ => file_name,
    };

    let mut normalized = String::with_capacity(stem.len());
    let mut prev_underscore = false;
    for ch in stem.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() || lower == '_' {
            if lower == '_' {
                if !prev_underscore {
                    normalized.push('_');
                    prev_underscore = true;
                }
            } else {
                normalized.push(lower);
                prev_underscore = false;
            }
        } else if !prev_underscore {
            normalized.push('_');
            prev_underscore = true;
        }
    }
    let trimmed = normalized.trim_matches('_');
    let digest = sha256_hex(file_name.as_bytes());
    let short_hash = &digest[..12];

    if trimmed.is_empty() {
        format!("upload_{short_hash}")
    } else if has_non_ascii || trimmed.len() > MAX_SET_NAME_LEN {
        append_set_name_suffix(trimmed, &format!("_{short_hash}"))
    } else {
        trimmed.to_string()
    }
}

pub fn sanitize_runtime_archive_file_name(value: &str) -> Option<String> {
    let normalized = value.replace('\\', "/");
    let leaf = normalized.rsplit('/').next()?.trim();
    if leaf.is_empty()
        || leaf.len() > 255
        || leaf
            .chars()
            .any(|c| (c as u32) <= 0x1f || (c as u32) == 0x7f)
    {
        return None;
    }
    Some(leaf.to_string())
}

pub fn sanitize_hardware_family(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.len() > 80
        || trimmed
            .chars()
            .any(|c| (c as u32) <= 0x1f || (c as u32) == 0x7f)
    {
        return None;
    }
    Some(trimmed.to_string())
}

pub fn detect_thumbnail_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 12 {
        return None;
    }
    if bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some("image/jpeg");
    }
    if &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

pub fn is_valid_png_magic(bytes: &[u8]) -> bool {
    bytes.len() >= 8 && bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalizes_chinese_and_ascii_filenames() {
        assert_eq!(
            canonical_set_name("Super Mario Bros (W).nes"),
            "super_mario_bros_w"
        );
        let fallback = canonical_set_name("魂斗罗.nes");
        assert!(fallback.starts_with("upload_") && fallback.len() == 19);

        // Dotfiles, trailing dots, and multi-byte UTF-8 paths with trailing slashes never panic
        assert_eq!(canonical_set_name(".nes"), "nes");
        assert_eq!(canonical_set_name("contra."), "contra");
        assert!(canonical_set_name("a.游//").starts_with("a_"));
        assert!(canonical_set_name("a.游/.").starts_with("a_"));
        assert_ne!(canonical_set_name("a.游//"), canonical_set_name("a.游/."));
        assert!(canonical_set_name("..nes").starts_with("upload_"));
        assert!(canonical_set_name("..").starts_with("upload_"));

        // Different Chinese names with identical ASCII digits must never collide
        let kof1 = canonical_set_name("拳皇97风云再起.zip");
        let kof2 = canonical_set_name("拳皇97大蛇版.zip");
        assert!(kof1.starts_with("97_"));
        assert!(kof2.starts_with("97_"));
        assert_ne!(kof1, kof2);

        // Overlong ASCII filenames are capped at MAX_SET_NAME_LEN and remain distinct
        let long_a = format!("{}.nes", "a".repeat(3000));
        let long_b = format!("{}b.nes", "a".repeat(3000));
        let set_a = canonical_set_name(&long_a);
        let set_b = canonical_set_name(&long_b);
        assert!(set_a.len() <= MAX_SET_NAME_LEN);
        assert!(set_b.len() <= MAX_SET_NAME_LEN);
        assert_ne!(set_a, set_b);
    }

    #[test]
    fn validates_allowed_extensions_per_platform() {
        assert!(is_allowed_extension_for_platform("arcade", "kof97.zip"));
        assert!(is_allowed_extension_for_platform("arcade", "KOF97.ZIP"));
        assert!(!is_allowed_extension_for_platform("arcade", "game.nes"));
        assert!(!is_allowed_extension_for_platform("arcade", "evil.exe"));

        assert!(is_allowed_extension_for_platform("nes", "mario.nes"));
        assert!(is_allowed_extension_for_platform("nes", "mario.unif"));
        assert!(is_allowed_extension_for_platform("nes", "mario.unf"));
        assert!(is_allowed_extension_for_platform("nes", "mario.zip"));
        assert!(!is_allowed_extension_for_platform("nes", "notes.txt"));
        assert!(!is_allowed_extension_for_platform("nes", "noext"));
        assert!(!is_allowed_extension_for_platform("nes", ".nes"));

        assert!(is_allowed_extension_for_platform("psx", "disc.chd"));
        assert!(is_allowed_extension_for_platform("psx", "disc.bin"));
        assert!(!is_allowed_extension_for_platform("psx", "disc.zip"));
        assert!(!is_allowed_extension_for_platform("unknown", "game.zip"));
    }

    #[test]
    fn covers_all_14_platforms_and_18_builtin_cores() {
        let expected_platforms = [
            ("arcade", "fbneo", ".zip"),
            ("nes", "fceumm", ".nes"),
            ("famicom", "fceumm", ".nes"),
            ("fds", "fceumm", ".fds"),
            ("sfc", "snes9x", ".sfc"),
            ("snes", "snes9x", ".sfc"),
            ("gb", "mgba", ".gb"),
            ("gbc", "mgba", ".gbc"),
            ("gba", "mgba", ".gba"),
            ("megadrive", "genesis_plus_gx", ".md"),
            ("genesis", "genesis_plus_gx", ".md"),
            ("sms", "genesis_plus_gx", ".sms"),
            ("gamegear", "genesis_plus_gx", ".gg"),
            ("psx", "pcsx_rearmed", ".bin"),
        ];
        assert_eq!(expected_platforms.len(), 14);
        for (platform, default_core, ext) in expected_platforms {
            assert!(is_allowed_platform(platform));
            assert_eq!(platform_default_core(platform), Some(default_core));
            assert_eq!(platform_archive_extension(platform), ext);
            assert!(BUILTIN_CORE_NAMES.contains(&default_core));
        }
        assert!(!is_allowed_platform("n64"));
        assert_eq!(platform_default_core("n64"), None);
        assert_eq!(platform_archive_extension("unknown"), ".bin");

        assert_eq!(BUILTIN_CORE_NAMES.len(), 18);
        let unique: std::collections::HashSet<&&str> = BUILTIN_CORE_NAMES.iter().collect();
        assert_eq!(unique.len(), 18);

        for arcade_core in [
            "fbneo",
            "mame2003_plus",
            "fbalpha2012",
            "fbalpha2012_cps1",
            "fbalpha2012_cps2",
        ] {
            assert_eq!(core_bios_subdirs(arcade_core), &["arcade"]);
        }
        assert_eq!(core_bios_subdirs("fceumm"), &["fds"]);
        assert_eq!(core_bios_subdirs("nestopia"), &["fds"]);
        assert_eq!(core_bios_subdirs("pcsx_rearmed"), &["psx"]);
        assert!(core_bios_subdirs("snes9x").is_empty());
        assert!(core_bios_subdirs("mgba").is_empty());
        assert!(core_bios_subdirs("genesis_plus_gx").is_empty());
    }

    #[test]
    fn sanitizes_runtime_archive_filename_and_hardware_family() {
        assert_eq!(
            sanitize_runtime_archive_file_name(r"C:\roms\arcade\kof97.zip "),
            Some("kof97.zip".into())
        );
        assert_eq!(sanitize_runtime_archive_file_name("dir/"), None);
        assert_eq!(sanitize_runtime_archive_file_name("bad\0name.zip"), None);
        assert_eq!(sanitize_runtime_archive_file_name(&"a".repeat(256)), None);

        assert_eq!(
            sanitize_hardware_family("  Neo Geo MVS  "),
            Some("Neo Geo MVS".into())
        );
        assert_eq!(sanitize_hardware_family("   "), None);
        assert_eq!(sanitize_hardware_family("bad\nfamily"), None);
        assert_eq!(sanitize_hardware_family(&"x".repeat(81)), None);
    }

    #[test]
    fn detects_png_jpeg_webp_magic() {
        let png = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0];
        assert_eq!(detect_thumbnail_mime(&png), Some("image/png"));
        assert!(is_valid_png_magic(&png[..8]));
        assert!(!is_valid_png_magic(&png[..7]));
        assert_eq!(
            detect_thumbnail_mime(&[0xff, 0xd8, 0xff, 0xe0, 0, 0, 0, 0, 0, 0, 0, 0]),
            Some("image/jpeg")
        );
        assert_eq!(
            detect_thumbnail_mime(b"RIFF\x00\x00\x00\x00WEBP"),
            Some("image/webp")
        );
        assert_eq!(detect_thumbnail_mime(b"short"), None);
        assert_eq!(detect_thumbnail_mime(b"not-an-image-at-all"), None);
    }
}
