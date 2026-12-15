//! Pure-Rust strict `.zip` extractor using `miniz_oxide`, enforcing CRC-32 verification, entry
//! and total extracted byte caps, path confinement (refusing `..`, absolute paths, backslashes,
//! drive letters, control bytes, trailing dots/spaces, and Windows reserved device names),
//! case-insensitive duplicate rejection, and symlink/reparse-point refusal.

#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const MAX_ZIP_ENTRIES: usize = 32_768;
const MAX_ZIP_ENTRY_BYTES: u64 = 1024 * 1024 * 1024;
pub(crate) const MAX_ZIP_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;

const ZIP_LFH_SIG: u32 = 0x0403_4b50;
const ZIP_CDH_SIG: u32 = 0x0201_4b50;
const ZIP_EOCD_SIG: u32 = 0x0605_4b50;
const ZIP_METHOD_STORED: u16 = 0;
const ZIP_METHOD_DEFLATED: u16 = 8;

/// Strictly extracts a `.zip` byte slice into `dest_dir` using `miniz_oxide`, verifying CRC-32,
/// entry/total byte caps, path safety, duplicate rejection, and symlink/reparse-point refusal.
pub fn extract_zip_bytes(data: &[u8], dest_dir: &Path) -> Result<(), String> {
    if data.len() < 22 {
        return Err("ZIP archive too small".to_owned());
    }
    fs::create_dir_all(dest_dir)
        .map_err(|e| format!("creating extract dir {}: {e}", dest_dir.display()))?;
    reject_reparse_or_symlink(dest_dir)?;

    let eocd_pos =
        find_zip_eocd(data).ok_or_else(|| "ZIP End of Central Directory not found".to_owned())?;
    let disk_no = read_u16(data, eocd_pos + 4)?;
    let cd_disk = read_u16(data, eocd_pos + 6)?;
    if disk_no != 0 || cd_disk != 0 {
        return Err("multi-disk ZIP archives are unsupported".to_owned());
    }
    let entry_count = usize::from(read_u16(data, eocd_pos + 10)?);
    let cd_size_u32 = read_u32(data, eocd_pos + 12)?;
    let cd_offset_u32 = read_u32(data, eocd_pos + 16)?;
    if entry_count == 0xFFFF || cd_size_u32 == 0xFFFF_FFFF || cd_offset_u32 == 0xFFFF_FFFF {
        return Err("ZIP64 archives are unsupported in overlay extractor".to_owned());
    }
    let cd_size = usize::try_from(cd_size_u32)
        .map_err(|_| "ZIP Central Directory size exceeds addressable memory".to_owned())?;
    let cd_offset = usize::try_from(cd_offset_u32)
        .map_err(|_| "ZIP Central Directory offset exceeds addressable memory".to_owned())?;
    if entry_count > MAX_ZIP_ENTRIES {
        return Err(format!(
            "ZIP entry count {entry_count} exceeds limit {MAX_ZIP_ENTRIES}"
        ));
    }
    let cd_end = cd_offset
        .checked_add(cd_size)
        .filter(|&end| end <= eocd_pos)
        .ok_or_else(|| "ZIP Central Directory extends past EOCD".to_owned())?;

    let mut seen_paths = HashSet::new();
    let mut total_bytes: u64 = 0;
    let mut pos = cd_offset;
    for _ in 0..entry_count {
        let name_start = pos
            .checked_add(46)
            .filter(|&end| end <= cd_end)
            .ok_or_else(|| "corrupt ZIP Central Directory header".to_owned())?;
        if read_u32(data, pos)? != ZIP_CDH_SIG {
            return Err("corrupt ZIP Central Directory header".to_owned());
        }
        let version_made_by = read_u16(data, pos + 4)?;
        let flags = read_u16(data, pos + 8)?;
        let method = read_u16(data, pos + 10)?;
        let expected_crc = read_u32(data, pos + 16)?;
        let comp_size = usize::try_from(read_u32(data, pos + 20)?)
            .map_err(|_| "ZIP entry compressed size exceeds addressable memory".to_owned())?;
        let uncomp_size = u64::from(read_u32(data, pos + 24)?);
        let name_len = usize::from(read_u16(data, pos + 28)?);
        let extra_len = usize::from(read_u16(data, pos + 30)?);
        let comment_len = usize::from(read_u16(data, pos + 32)?);
        let external_attrs = read_u32(data, pos + 38)?;
        let lfh_offset = usize::try_from(read_u32(data, pos + 42)?)
            .map_err(|_| "ZIP local header offset exceeds addressable memory".to_owned())?;

        let name_end = name_start
            .checked_add(name_len)
            .filter(|&v| v <= cd_end)
            .ok_or_else(|| "truncated ZIP Central Directory filename".to_owned())?;
        let next_pos = name_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
            .filter(|&v| v <= cd_end)
            .ok_or_else(|| "truncated ZIP Central Directory entry".to_owned())?;
        let raw_name = std::str::from_utf8(&data[name_start..name_end])
            .map_err(|_| "ZIP entry filename is not valid UTF-8".to_owned())?;
        pos = next_pos;

        if flags & 0x0001 != 0 {
            return Err(format!("refusing encrypted ZIP entry {raw_name:?}"));
        }
        let is_unix_symlink =
            (version_made_by >> 8) == 3 && ((external_attrs >> 16) & 0o170000) == 0o120000;
        if is_unix_symlink {
            return Err(format!("refusing symlink ZIP entry {raw_name:?}"));
        }

        let is_dir = raw_name.ends_with('/');
        let rel = validate_archive_rel_path(raw_name, is_dir)?;
        let dedup_key = rel.to_string_lossy().to_ascii_lowercase();
        if !is_dir && !seen_paths.insert(dedup_key) {
            return Err(format!("duplicate ZIP entry path {raw_name:?}"));
        }

        if is_dir {
            ensure_safe_dir_chain(dest_dir, &rel)?;
            continue;
        }

        if uncomp_size > MAX_ZIP_ENTRY_BYTES {
            return Err(format!(
                "ZIP entry {raw_name:?} exceeds maximum entry size ({uncomp_size} bytes)"
            ));
        }
        total_bytes = total_bytes
            .checked_add(uncomp_size)
            .filter(|&t| t <= MAX_ZIP_TOTAL_BYTES)
            .ok_or_else(|| "ZIP archive exceeds maximum total extracted size".to_owned())?;

        if lfh_offset.checked_add(30).is_none_or(|end| end > cd_offset)
            || read_u32(data, lfh_offset)? != ZIP_LFH_SIG
        {
            return Err(format!("corrupt ZIP local file header for {raw_name:?}"));
        }
        let lfh_name_len = usize::from(read_u16(data, lfh_offset + 26)?);
        let lfh_extra_len = usize::from(read_u16(data, lfh_offset + 28)?);
        let payload_start = lfh_offset
            .checked_add(30)
            .and_then(|v| v.checked_add(lfh_name_len))
            .and_then(|v| v.checked_add(lfh_extra_len))
            .ok_or_else(|| "ZIP local header offset overflow".to_owned())?;
        let payload_end = payload_start
            .checked_add(comp_size)
            .filter(|&e| e <= cd_offset)
            .ok_or_else(|| format!("ZIP entry {raw_name:?} payload extends past Central Directory"))?;
        let compressed = &data[payload_start..payload_end];

        let inflated: std::borrow::Cow<'_, [u8]> = match method {
            ZIP_METHOD_STORED => {
                if comp_size as u64 != uncomp_size {
                    return Err(format!(
                        "ZIP stored entry {raw_name:?} size mismatch ({comp_size} != {uncomp_size})"
                    ));
                }
                std::borrow::Cow::Borrowed(compressed)
            }
            ZIP_METHOD_DEFLATED => {
                let limit = usize::try_from(uncomp_size)
                    .map_err(|_| format!("ZIP entry {raw_name:?} size overflow"))?;
                let buf = miniz_oxide::inflate::decompress_to_vec_with_limit(compressed, limit)
                    .map_err(|e| format!("inflating ZIP entry {raw_name:?}: {e:?}"))?;
                std::borrow::Cow::Owned(buf)
            }
            other => {
                return Err(format!(
                    "unsupported ZIP compression method {other} for {raw_name:?}"
                ));
            }
        };

        if inflated.len() as u64 != uncomp_size {
            return Err(format!(
                "ZIP entry {raw_name:?} inflated size mismatch: expected {uncomp_size}, got {}",
                inflated.len()
            ));
        }
        let actual_crc = crc32_ieee(&inflated);
        if actual_crc != expected_crc {
            return Err(format!(
                "ZIP entry {raw_name:?} CRC-32 mismatch: expected {expected_crc:#010x}, got {actual_crc:#010x}"
            ));
        }

        if let Some(parent) = rel.parent()
            && !parent.as_os_str().is_empty()
        {
            ensure_safe_dir_chain(dest_dir, parent)?;
        }
        let target = dest_dir.join(&rel);
        if fs::symlink_metadata(&target).is_ok() {
            return Err(format!(
                "refusing to overwrite existing path or symlink {}",
                target.display()
            ));
        }
        let mut out_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|e| format!("creating {}: {e}", target.display()))?;
        out_file
            .write_all(&inflated)
            .map_err(|e| format!("writing {}: {e}", target.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let unix_mode = (external_attrs >> 16) & 0o777;
            if (version_made_by >> 8) == 3 && (unix_mode & 0o111) != 0 {
                let mut perms = out_file
                    .metadata()
                    .map_err(|e| format!("stat {}: {e}", target.display()))?
                    .permissions();
                perms.set_mode(0o755);
                fs::set_permissions(&target, perms).ok();
            }
        }
    }
    Ok(())
}

/// Refuses symlinks and Windows reparse points at `path`.
pub(crate) fn reject_reparse_or_symlink(path: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("inspecting {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("refusing symlink at {}", path.display()));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        if meta.file_attributes() & 0x0400 != 0 {
            return Err(format!("refusing reparse point at {}", path.display()));
        }
    }
    Ok(())
}

fn find_zip_eocd(data: &[u8]) -> Option<usize> {
    let min_pos = data.len().saturating_sub(22 + 65_535);
    let mut pos = data.len().checked_sub(22)?;
    loop {
        if read_u32(data, pos).ok() == Some(ZIP_EOCD_SIG) {
            let comment_len = usize::from(read_u16(data, pos + 20).ok()?);
            if pos.checked_add(22).and_then(|v| v.checked_add(comment_len)) == Some(data.len()) {
                return Some(pos);
            }
        }
        if pos == min_pos {
            return None;
        }
        pos -= 1;
    }
}

fn read_u16(data: &[u8], off: usize) -> Result<u16, String> {
    let end = off
        .checked_add(2)
        .ok_or_else(|| "ZIP header offset overflow".to_owned())?;
    let b = data
        .get(off..end)
        .ok_or_else(|| "unexpected EOF in ZIP header".to_owned())?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn read_u32(data: &[u8], off: usize) -> Result<u32, String> {
    let end = off
        .checked_add(4)
        .ok_or_else(|| "ZIP header offset overflow".to_owned())?;
    let b = data
        .get(off..end)
        .ok_or_else(|| "unexpected EOF in ZIP header".to_owned())?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn validate_archive_rel_path(raw: &str, is_dir: bool) -> Result<PathBuf, String> {
    if raw.is_empty() || raw.starts_with('/') || raw.contains('\\') || raw.contains('\0') {
        return Err(format!("refusing unsafe archive path {raw:?}"));
    }
    let trimmed = if is_dir {
        raw.trim_end_matches('/')
    } else {
        raw
    };
    if trimmed.is_empty() {
        return Err(format!("refusing empty archive path {raw:?}"));
    }
    let mut out = PathBuf::new();
    for seg in trimmed.split('/') {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || seg.ends_with(['.', ' '])
            || seg
                .bytes()
                .any(|b| b < 0x20 || matches!(b, b':' | b'*' | b'?' | b'"' | b'<' | b'>' | b'|'))
            || is_reserved_win_name(seg)
        {
            return Err(format!(
                "refusing unsafe archive path component {seg:?} in {raw:?}"
            ));
        }
        out.push(seg);
    }
    Ok(out)
}

fn is_reserved_win_name(seg: &str) -> bool {
    let head = seg.split('.').next().unwrap_or(seg);
    matches!(
        head.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn ensure_safe_dir_chain(root: &Path, rel: &Path) -> Result<(), String> {
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        cur.push(comp);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                reject_reparse_or_symlink(&cur)?;
                if !meta.is_dir() {
                    return Err(format!(
                        "archive directory component {} collides with non-directory",
                        cur.display()
                    ));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&cur)
                    .map_err(|ce| format!("creating directory {}: {ce}", cur.display()))?;
                reject_reparse_or_symlink(&cur)?;
            }
            Err(e) => return Err(format!("inspecting {}: {e}", cur.display())),
        }
    }
    Ok(())
}

fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Builds a deterministic `.zip` archive in memory from `(relative_path, data)` pairs.
#[cfg(any(test, feature = "test-hooks"))]
pub fn build_test_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cd = Vec::new();
    for &(name, data) in entries {
        let offset = out.len() as u32;
        let deflated = miniz_oxide::deflate::compress_to_vec(data, 6);
        let (method, body) = if deflated.len() < data.len() {
            (ZIP_METHOD_DEFLATED, deflated.as_slice())
        } else {
            (ZIP_METHOD_STORED, data)
        };
        let crc = crc32_ieee(data);
        let name_b = name.as_bytes();
        out.extend_from_slice(&ZIP_LFH_SIG.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0x0800u16.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0x0021u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_b);
        out.extend_from_slice(body);

        cd.extend_from_slice(&ZIP_CDH_SIG.to_le_bytes());
        cd.extend_from_slice(&0x0314u16.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0x0800u16.to_le_bytes());
        cd.extend_from_slice(&method.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0x0021u16.to_le_bytes());
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&(body.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&offset.to_le_bytes());
        cd.extend_from_slice(name_b);
    }
    let cd_offset = out.len() as u32;
    let cd_size = cd.len() as u32;
    out.extend_from_slice(&cd);
    out.extend_from_slice(&ZIP_EOCD_SIG.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}