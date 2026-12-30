use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use sha2::{Digest, Sha256};

use crate::zip_det::validate_safe_zip_member_name;

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

/// 返回文件元数据是否表示符号链接或 Windows NTFS 重解析点（含目录联接 Junction）。
pub fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    let is_reparse_point = {
        use std::os::windows::fs::MetadataExt;
        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    };
    #[cfg(not(windows))]
    let is_reparse_point = false;

    meta.file_type().is_symlink() || is_reparse_point
}

/// 校验目录存在且为普通目录（非符号链接、非 Windows Junction）。
pub fn ensure_regular_non_symlink_dir(path: &Path, label: &str) -> anyhow::Result<()> {
    let meta = fs::symlink_metadata(path)
        .with_context(|| format!("{label} 目录不存在：{}", path.display()))?;
    if is_symlink_or_reparse(&meta) || !meta.is_dir() {
        bail!(
            "{label} 必须是普通目录，禁止使用符号链接或目录联接：{}",
            path.display()
        );
    }
    Ok(())
}

/// 校验文件存在且为普通文件（非符号链接、非 Windows Junction）。
pub fn ensure_regular_non_symlink_file(path: &Path, label: &str) -> anyhow::Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path)
        .with_context(|| format!("{label} 文件不存在：{}", path.display()))?;
    if is_symlink_or_reparse(&meta) || !meta.is_file() {
        bail!(
            "{label} 必须是普通文件，禁止使用符号链接或目录联接：{}",
            path.display()
        );
    }
    Ok(meta)
}

/// 在 `base_dir` 下逐段解析 POSIX 相对路径，拒绝路径穿越、符号链接及 Windows Junction。
/// 若叶节点存在且为普通文件返回 `Ok(Some(path))`，若任意段不存在返回 `Ok(None)`。
pub fn probe_non_symlink_regular_file(
    base_dir: &Path,
    rel_posix: &str,
    label: &str,
) -> anyhow::Result<Option<PathBuf>> {
    validate_safe_zip_member_name(rel_posix)
        .with_context(|| format!("{label} 含不安全的相对路径：{rel_posix:?}"))?;

    if let Ok(root_meta) = fs::symlink_metadata(base_dir)
        && is_symlink_or_reparse(&root_meta)
    {
        bail!(
            "{label} 根目录禁止为符号链接或目录联接：{}",
            base_dir.display()
        );
    }

    let mut cursor = base_dir.to_path_buf();
    let parts: Vec<&str> = rel_posix.split('/').collect();
    for (idx, seg) in parts.iter().enumerate() {
        cursor.push(seg);
        let is_last = idx + 1 == parts.len();
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) {
                    bail!(
                        "{label} 禁止穿越或指向符号链接/目录联接：{}",
                        cursor.display()
                    );
                }
                if is_last && !meta.is_file() {
                    bail!("{label} 必须是普通文件：{}", cursor.display());
                }
                if !is_last && !meta.is_dir() {
                    return Ok(None);
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("无法读取 {label} 路径信息：{}", cursor.display()));
            }
        }
    }
    Ok(Some(cursor))
}

/// 在 `root` 下逐段校验相对路径不包含符号链接或 Windows Junction（允许叶节点尚不存在）。
pub fn resolve_non_symlink_subpath(
    root: &Path,
    rel_posix: &str,
    label: &str,
) -> anyhow::Result<PathBuf> {
    validate_safe_zip_member_name(rel_posix)
        .with_context(|| format!("{label} 含不安全的相对路径：{rel_posix:?}"))?;
    if let Ok(root_meta) = fs::symlink_metadata(root)
        && is_symlink_or_reparse(&root_meta)
    {
        bail!("{label} 根目录禁止为符号链接或目录联接：{}", root.display());
    }
    let mut cursor = root.to_path_buf();
    for seg in rel_posix.split('/') {
        cursor.push(seg);
        if let Ok(meta) = fs::symlink_metadata(&cursor)
            && is_symlink_or_reparse(&meta)
        {
            bail!(
                "{label} 禁止穿越符号链接或目录联接（根目录 {}）：{}",
                root.display(),
                cursor.display()
            );
        }
    }
    Ok(cursor)
}

/// 以 64 KiB 固定缓冲流式计算普通文件的 SHA-256 与字节大小（内存恒定）。
pub fn stream_sha256_file(path: &Path, label: &str) -> anyhow::Result<(String, u64)> {
    let (_head, sha, total) = stream_sha256_file_with_head(path, label, 0)?;
    Ok((sha, total))
}

/// 以 64 KiB 固定缓冲流式计算普通文件的 SHA-256 与字节大小，并可选捕获前 `head_len` 字节。
pub fn stream_sha256_file_with_head(
    path: &Path,
    label: &str,
    head_len: usize,
) -> anyhow::Result<(Vec<u8>, String, u64)> {
    let initial_meta = ensure_regular_non_symlink_file(path, label)?;
    let mut file =
        File::open(path).with_context(|| format!("无法打开 {label}：{}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut head = Vec::with_capacity(head_len.min(initial_meta.len() as usize));
    let mut total: u64 = 0;

    loop {
        let n = file
            .read(&mut buf)
            .with_context(|| format!("读取 {label} 失败：{}", path.display()))?;
        if n == 0 {
            break;
        }
        let slice = &buf[..n];
        if head.len() < head_len {
            let need = (head_len - head.len()).min(slice.len());
            head.extend_from_slice(&slice[..need]);
        }
        hasher.update(slice);
        total += n as u64;
    }

    let final_meta = file.metadata()?;
    if final_meta.len() != total {
        bail!("{label} 在校验期间发生大小变化：{}", path.display());
    }

    Ok((head, hex::encode(hasher.finalize()), total))
}
