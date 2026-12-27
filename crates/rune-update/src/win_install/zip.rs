//! Pure-Rust strict `.zip` extractor using `rune_deflate`, enforcing CRC-32 verification, entry
//! and total extracted byte caps, path confinement (refusing `..`, absolute paths, backslashes,
//! drive letters, control bytes, trailing dots/spaces, and Windows reserved device names),
//! case-insensitive duplicate rejection, and symlink/reparse-point refusal.

#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const MAX_ZIP_ENTRIES: usize = 32_768;
const MAX_ZIP_PATH_BYTES: usize = 4_096;
const MAX_ZIP_PATH_DEPTH: usize = 64;
const MAX_ZIP_ENTRY_BYTES: u64 = 1024 * 1024 * 1024;
pub(crate) const MAX_ZIP_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;

const ZIP_LFH_SIG: u32 = 0x0403_4b50;
const ZIP_CDH_SIG: u32 = 0x0201_4b50;
const ZIP_EOCD_SIG: u32 = 0x0605_4b50;
const ZIP_METHOD_STORED: u16 = 0;
const ZIP_METHOD_DEFLATED: u16 = 8;

struct PlannedZipEntry<'a> {
    raw_name: &'a str,
    rel: PathBuf,
    is_dir: bool,
    method: u16,
    expected_crc: u32,
    uncomp_size: u64,
    compressed: &'a [u8],
    #[cfg(unix)]
    executable: bool,
}

/// Maps `trimmed` using 1-to-1 simple Unicode uppercasing (matching Windows NTFS `$UpCase`
/// ordinal semantics so multi-char expansions like `İ` -> `I\u{0307}` and `ß` -> `SS` stay
/// distinct while single-char pairs like `Café` and `CAFÉ` collide).
fn simple_uppercase_path(trimmed: &str) -> String {
    if trimmed.is_ascii() {
        return trimmed.to_ascii_uppercase();
    }
    trimmed
        .chars()
        .map(|c| {
            let mut u = c.to_uppercase();
            match (u.next(), u.next()) {
                (Some(one), None) => one,
                _ => c,
            }
        })
        .collect()
}

fn record_unique_path(
    raw_name: &str,
    trimmed: &str,
    is_dir: bool,
    seen_entries: &mut HashSet<String>,
    seen_files: &mut HashSet<String>,
    seen_dirs: &mut HashSet<String>,
) -> Result<(), String> {
    let folded = simple_uppercase_path(trimmed);
    for (idx, b) in folded.bytes().enumerate() {
        if b == b'/' && seen_files.contains(&folded[..idx]) {
            return Err(format!(
                "ZIP entry {raw_name:?} collides with non-directory ancestor"
            ));
        }
    }
    if is_dir {
        if seen_files.contains(&folded) {
            return Err(format!(
                "ZIP directory entry {raw_name:?} collides with file entry"
            ));
        }
    } else if seen_dirs.contains(&folded) {
        return Err(format!(
            "ZIP file entry {raw_name:?} collides with directory entry"
        ));
    }
    if !seen_entries.insert(folded.clone()) {
        return Err(format!("duplicate ZIP entry path {raw_name:?}"));
    }
    let mut cur = folded.as_str();
    while let Some(slash) = cur.rfind('/') {
        cur = &cur[..slash];
        if seen_dirs.contains(cur) {
            break;
        }
        seen_dirs.insert(cur.to_owned());
    }
    if is_dir {
        seen_dirs.insert(folded);
    } else {
        seen_files.insert(folded);
    }
    Ok(())
}

fn preflight_zip_entries(
    data: &[u8],
    cd_offset: usize,
    cd_end: usize,
    entry_count: usize,
) -> Result<Vec<PlannedZipEntry<'_>>, String> {
    let mut planned = Vec::with_capacity(entry_count.min(1024));
    let mut seen_entries = HashSet::new();
    let mut seen_files = HashSet::new();
    let mut seen_dirs = HashSet::new();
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
        let trimmed = if is_dir {
            raw_name.trim_end_matches('/')
        } else {
            raw_name
        };
        record_unique_path(
            raw_name,
            trimmed,
            is_dir,
            &mut seen_entries,
            &mut seen_files,
            &mut seen_dirs,
        )?;

        let lfh_name_start = lfh_offset
            .checked_add(30)
            .filter(|&end| end <= cd_offset)
            .ok_or_else(|| format!("corrupt ZIP local file header for {raw_name:?}"))?;
        if read_u32(data, lfh_offset)? != ZIP_LFH_SIG {
            return Err(format!("corrupt ZIP local file header for {raw_name:?}"));
        }
        let lfh_flags = read_u16(data, lfh_offset + 6)?;
        let lfh_method = read_u16(data, lfh_offset + 8)?;
        if lfh_flags & 0x0001 != 0 {
            return Err(format!("refusing encrypted ZIP entry {raw_name:?}"));
        }
        if lfh_method != method {
            return Err(format!(
                "ZIP compression method mismatch between headers for {raw_name:?}"
            ));
        }
        let lfh_name_len = usize::from(read_u16(data, lfh_offset + 26)?);
        let lfh_extra_len = usize::from(read_u16(data, lfh_offset + 28)?);
        let lfh_name_end = lfh_name_start
            .checked_add(lfh_name_len)
            .filter(|&end| end <= cd_offset)
            .ok_or_else(|| format!("corrupt ZIP local file header for {raw_name:?}"))?;
        if &data[lfh_name_start..lfh_name_end] != raw_name.as_bytes() {
            return Err(format!(
                "ZIP filename mismatch between headers for {raw_name:?}"
            ));
        }
        let payload_start = lfh_name_end
            .checked_add(lfh_extra_len)
            .filter(|&end| end <= cd_offset)
            .ok_or_else(|| "ZIP local header offset overflow".to_owned())?;
        let payload_end = payload_start
            .checked_add(comp_size)
            .filter(|&e| e <= cd_offset)
            .ok_or_else(|| {
                format!("ZIP entry {raw_name:?} payload extends past Central Directory")
            })?;

        if is_dir && uncomp_size != 0 {
            return Err(format!(
                "ZIP directory entry {raw_name:?} has non-zero uncompressed size ({uncomp_size} bytes)"
            ));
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

        match method {
            ZIP_METHOD_STORED => {
                if comp_size as u64 != uncomp_size {
                    return Err(format!(
                        "ZIP stored entry {raw_name:?} size mismatch ({comp_size} != {uncomp_size})"
                    ));
                }
            }
            ZIP_METHOD_DEFLATED => {
                if usize::try_from(uncomp_size).is_err() {
                    return Err(format!("ZIP entry {raw_name:?} size overflow"));
                }
            }
            other => {
                return Err(format!(
                    "unsupported ZIP compression method {other} for {raw_name:?}"
                ));
            }
        }

        planned.push(PlannedZipEntry {
            raw_name,
            rel,
            is_dir,
            method,
            expected_crc,
            uncomp_size,
            compressed: &data[payload_start..payload_end],
            #[cfg(unix)]
            executable: !is_dir
                && (version_made_by >> 8) == 3
                && ((external_attrs >> 16) & 0o111) != 0,
        });
    }

    Ok(planned)
}

fn inflate_and_verify_entry<'a>(
    entry: &PlannedZipEntry<'a>,
) -> Result<std::borrow::Cow<'a, [u8]>, String> {
    let raw_name = entry.raw_name;
    let inflated = match entry.method {
        ZIP_METHOD_STORED => std::borrow::Cow::Borrowed(entry.compressed),
        ZIP_METHOD_DEFLATED => {
            let limit = usize::try_from(entry.uncomp_size)
                .map_err(|_| format!("ZIP entry {raw_name:?} size overflow"))?;
            let mut buf = Vec::new();
            let consumed = rune_deflate::decompress_raw_into(entry.compressed, &mut buf, limit)
                .map_err(|e| format!("inflating ZIP entry {raw_name:?}: {e}"))?;
            if consumed != entry.compressed.len() {
                return Err(format!(
                    "ZIP entry {raw_name:?} has trailing compressed bytes ({consumed} != {})",
                    entry.compressed.len()
                ));
            }
            std::borrow::Cow::Owned(buf)
        }
        other => {
            return Err(format!(
                "unsupported ZIP compression method {other} for {raw_name:?}"
            ));
        }
    };
    if inflated.len() as u64 != entry.uncomp_size {
        return Err(format!(
            "ZIP entry {raw_name:?} inflated size mismatch: expected {}, got {}",
            entry.uncomp_size,
            inflated.len()
        ));
    }
    let actual_crc = rune_deflate::crc32(&inflated);
    if actual_crc != entry.expected_crc {
        return Err(format!(
            "ZIP entry {raw_name:?} CRC-32 mismatch: expected {:#010x}, got {actual_crc:#010x}",
            entry.expected_crc
        ));
    }
    Ok(inflated)
}

/// Strictly extracts a `.zip` byte slice into `dest_dir` using `rune_deflate`, running a
/// side-effect-free preflight pass over all headers, inflated payloads, uncompressed lengths, and
/// CRC-32 checksums before creating `dest_dir`, then verifying symlink/reparse-point safety while
/// writing entries.
pub fn extract_zip_bytes(data: &[u8], dest_dir: &Path) -> Result<(), String> {
    if data.len() < 22 {
        return Err("ZIP archive too small".to_owned());
    }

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

    let planned = preflight_zip_entries(data, cd_offset, cd_end, entry_count)?;
    // Verify each entry's inflate stream, uncompressed length, and CRC-32 before creating
    // `dest_dir`, dropping each buffer immediately so peak memory stays bounded by one entry.
    for entry in &planned {
        drop(inflate_and_verify_entry(entry)?);
    }

    fs::create_dir_all(dest_dir)
        .map_err(|e| format!("creating extract dir {}: {e}", dest_dir.display()))?;
    reject_reparse_or_symlink(dest_dir)?;

    for entry in planned {
        if entry.is_dir {
            ensure_safe_dir_chain(dest_dir, &entry.rel)?;
            continue;
        }

        let inflated = inflate_and_verify_entry(&entry)?;

        if let Some(parent) = entry.rel.parent()
            && !parent.as_os_str().is_empty()
        {
            ensure_safe_dir_chain(dest_dir, parent)?;
        }
        let target = dest_dir.join(&entry.rel);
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
        if entry.executable {
            use std::os::unix::fs::PermissionsExt as _;
            let mut perms = out_file
                .metadata()
                .map_err(|e| format!("stat {}: {e}", target.display()))?
                .permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&target, perms).ok();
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
    if raw.len() > MAX_ZIP_PATH_BYTES {
        return Err(format!(
            "refusing archive path exceeding {MAX_ZIP_PATH_BYTES} bytes"
        ));
    }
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
    for (depth, seg) in trimmed.split('/').enumerate() {
        if depth >= MAX_ZIP_PATH_DEPTH {
            return Err(format!(
                "refusing archive path exceeding max depth {MAX_ZIP_PATH_DEPTH}"
            ));
        }
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || seg.ends_with(['.', ' '])
            || seg.chars().any(char::is_control)
            || seg.contains([':', '<', '>', '"', '|', '?', '*'])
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
    let stem = seg.split('.').next().unwrap_or(seg).trim_end_matches(' ');
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"]
        .iter()
        .any(|r| stem.eq_ignore_ascii_case(r))
    {
        return true;
    }
    let port = stem
        .get(..3)
        .filter(|p| p.eq_ignore_ascii_case("COM") || p.eq_ignore_ascii_case("LPT"))
        .map(|_| &stem[3..]);
    port.is_some_and(|n| matches!(n.as_bytes(), [b'0'..=b'9']) || matches!(n, "¹" | "²" | "³"))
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

/// Builds a deterministic `.zip` archive in memory from `(relative_path, data)` pairs.
#[cfg(any(test, feature = "test-hooks"))]
pub fn build_test_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cd = Vec::new();
    for &(name, data) in entries {
        let offset = out.len() as u32;
        let deflated = rune_deflate::compress_raw(data, rune_deflate::DEFAULT_LEVEL);
        let (method, body) = if deflated.len() < data.len() {
            (ZIP_METHOD_DEFLATED, deflated.as_slice())
        } else {
            (ZIP_METHOD_STORED, data)
        };
        let crc = rune_deflate::crc32(data);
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