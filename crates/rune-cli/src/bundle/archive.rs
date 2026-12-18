//! Deterministic pure-Rust hashing (FIPS 180-4 SHA-256 + BLAKE3) and archive writers
//! (ZIP with Unix permissions, POSIX `ustar` `.tar.gz`, and Debian `.deb` `ar` archives).

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use crate::CliError;
use crate::android::zip::crc32;
use crate::args::error_fmt;

const ZIP_LFH_SIG: u32 = 0x0403_4b50;
const ZIP_CDH_SIG: u32 = 0x0201_4b50;
const ZIP_EOCD_SIG: u32 = 0x0605_4b50;
const ZIP_METHOD_DEFLATED: u16 = 8;
const ZIP_FLAG_UTF8: u16 = 0x0800;
const ZIP_VERSION_MADE_BY_UNIX: u16 = 0x0314;
const ZIP_VERSION_NEEDED: u16 = 20;
/// Deterministic DOS timestamp: 1980-01-01 00:00:00.
const DETERMINISTIC_DOS_TIME: u16 = 0x0000;
const DETERMINISTIC_DOS_DATE: u16 = 0x0021;

const MODE_EXEC_ZIP: u32 = 0o100755;
const MODE_FILE_ZIP: u32 = 0o100644;
const MODE_EXEC_TAR: u32 = 0o755;
const MODE_FILE_TAR: u32 = 0o644;

const AR_MAGIC: &[u8] = b"!<arch>\n";

const SHA256_K: [u32; 64] = [
    0x428a_2f98, 0x7137_4491, 0xb5c0_fbcf, 0xe9b5_dba5, 0x3956_c25b, 0x59f1_11f1, 0x923f_82a4,
    0xab1c_5ed5, 0xd807_aa98, 0x1283_5b01, 0x2431_85be, 0x550c_7dc3, 0x72be_5d74, 0x80de_b1fe,
    0x9bdc_06a7, 0xc19b_f174, 0xe49b_69c1, 0xefbe_4786, 0x0fc1_9dc6, 0x240c_a1cc, 0x2de9_2c6f,
    0x4a74_84aa, 0x5cb0_a9dc, 0x76f9_88da, 0x983e_5152, 0xa831_c66d, 0xb003_27c8, 0xbf59_7fc7,
    0xc6e0_0bf3, 0xd5a7_9147, 0x06ca_6351, 0x1429_2967, 0x27b7_0a85, 0x2e1b_2138, 0x4d2c_6dfc,
    0x5338_0d13, 0x650a_7354, 0x766a_0abb, 0x81c2_c92e, 0x9272_2c85, 0xa2bf_e8a1, 0xa81a_664b,
    0xc24b_8b70, 0xc76c_51a3, 0xd192_e819, 0xd699_0624, 0xf40e_3585, 0x106a_a070, 0x19a4_c116,
    0x1e37_6c08, 0x2748_774c, 0x34b0_bcb5, 0x391c_0cb3, 0x4ed8_aa4a, 0x5b9c_ca4f, 0x682e_6ff3,
    0x748f_82ee, 0x78a5_636f, 0x84c8_7814, 0x8cc7_0208, 0x90be_fffa, 0xa450_6ceb, 0xbef9_a3f7,
    0xc671_78f2,
];

/// An archive member with normalized relative path, content bytes, and executable bit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveEntry {
    pub path: String,
    pub data: Vec<u8>,
    pub executable: bool,
}

impl ArchiveEntry {
    pub fn file(path: impl Into<String>, data: Vec<u8>) -> Self {
        Self {
            path: path.into(),
            data,
            executable: false,
        }
    }

    pub fn executable(path: impl Into<String>, data: Vec<u8>) -> Self {
        Self {
            path: path.into(),
            data,
            executable: true,
        }
    }
}

/// Computes FIPS 180-4 SHA-256 digest bytes.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut chunks = data.chunks_exact(64);
    for block in &mut chunks {
        compress_sha256_block(&mut h, block);
    }

    let rem = chunks.remainder();
    let mut tail = [0u8; 128];
    tail[..rem.len()].copy_from_slice(rem);
    tail[rem.len()] = 0x80;
    let pad_len = if rem.len() < 56 { 64 } else { 128 };
    tail[pad_len - 8..pad_len].copy_from_slice(&bit_len.to_be_bytes());
    for block in tail[..pad_len].chunks_exact(64) {
        compress_sha256_block(&mut h, block);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn compress_sha256_block(h: &mut [u32; 8], block: &[u8]) {
    let mut w = [0u32; 64];
    for i in 0..16 {
        let j = i * 4;
        w[i] = u32::from_be_bytes([block[j], block[j + 1], block[j + 2], block[j + 3]]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *h;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let t1 = hh
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(SHA256_K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);

        hh = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }

    h[0] = h[0].wrapping_add(a);
    h[1] = h[1].wrapping_add(b);
    h[2] = h[2].wrapping_add(c);
    h[3] = h[3].wrapping_add(d);
    h[4] = h[4].wrapping_add(e);
    h[5] = h[5].wrapping_add(f);
    h[6] = h[6].wrapping_add(g);
    h[7] = h[7].wrapping_add(hh);
}

/// Computes lowercase hex FIPS 180-4 SHA-256 digest.
pub fn sha256_hex(data: &[u8]) -> String {
    let digest = sha256(data);
    let mut hex = String::with_capacity(64);
    for b in digest {
        write!(hex, "{b:02x}").ok();
    }
    hex
}

/// Computes lowercase hex BLAKE3 digest.
pub fn blake3_hex(data: &[u8]) -> String {
    rune_core::blake3::hash(data).to_hex().to_string()
}

/// Hashes a file on disk and returns `(byte_len, sha256_hex, blake3_hex)`.
pub fn hash_file(path: &Path) -> Result<(u64, String, String), CliError> {
    let bytes = fs::read(path).map_err(|err| {
        error_fmt(format_args!(
            "failed to read {} for hashing: {err}",
            path.display()
        ))
    })?;
    let len = bytes.len() as u64;
    Ok((len, sha256_hex(&bytes), blake3_hex(&bytes)))
}

/// Normalizes an archive entry path to POSIX `/` separators and rejects traversal, NULs,
/// leading root separators, and Windows drive prefixes.
pub fn normalize_archive_path(raw: &str) -> Result<String, CliError> {
    if raw.is_empty() {
        return Err(CliError::new("archive entry path cannot be empty"));
    }
    if raw.contains('\0') {
        return Err(error_fmt(format_args!(
            "archive entry path contains forbidden NUL byte: {raw:?}"
        )));
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(error_fmt(format_args!(
            "archive entry path must be relative: {raw}"
        )));
    }
    if has_windows_drive_prefix(raw) {
        return Err(error_fmt(format_args!(
            "archive entry path cannot contain a Windows drive prefix: {raw}"
        )));
    }

    let replaced = raw.replace('\\', "/");
    let mut parts = Vec::new();
    for seg in replaced.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(error_fmt(format_args!(
                "archive entry path contains forbidden `..` segment: {raw}"
            )));
        }
        if parts.is_empty() && has_windows_drive_prefix(seg) {
            return Err(error_fmt(format_args!(
                "archive entry path cannot contain a Windows drive prefix: {raw}"
            )));
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        return Err(error_fmt(format_args!("invalid archive entry path: {raw}")));
    }
    Ok(parts.join("/"))
}

fn has_windows_drive_prefix(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn prepare_sorted_entries(
    entries: &[ArchiveEntry],
) -> Result<Vec<(String, &[u8], bool)>, CliError> {
    let mut normalized = Vec::with_capacity(entries.len());
    let mut seen = BTreeSet::new();
    for entry in entries {
        let name = normalize_archive_path(&entry.path)?;
        if !seen.insert(name.clone()) {
            return Err(error_fmt(format_args!(
                "duplicate archive entry path: {name}"
            )));
        }
        normalized.push((name, entry.data.as_slice(), entry.executable));
    }
    rune_core::sort::small_sort_unstable_by(&mut normalized, |a, b| a.0 < b.0);
    Ok(normalized)
}

/// Writes a deterministic DEFLATE level-9 ZIP archive with Unix permissions (`0o100755`/`0o100644`),
/// `version_made_by = 0x0314`, sorted paths, and fixed DOS timestamp `1980-01-01 00:00:00`.
pub fn write_bundle_zip(entries: &[ArchiveEntry]) -> Result<Vec<u8>, CliError> {
    let sorted = prepare_sorted_entries(entries)?;
    let mut out = Vec::new();
    let mut cd_records = Vec::with_capacity(sorted.len());

    for (name, data, executable) in sorted {
        let offset = u32::try_from(out.len())
            .map_err(|_| CliError::new("ZIP archive exceeds 4 GiB standard ZIP limit"))?;
        let uncompressed_size = u32::try_from(data.len())
            .map_err(|_| error_fmt(format_args!("ZIP entry `{name}` exceeds 4 GiB limit")))?;
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len())
            .map_err(|_| CliError::new("ZIP entry name exceeds 65535 bytes"))?;
        let checksum = crc32(data);
        let deflated = rune_deflate::compress_raw(data, 9);
        let compressed_size = u32::try_from(deflated.len())
            .map_err(|_| error_fmt(format_args!("ZIP entry `{name}` exceeds 4 GiB limit")))?;
        let mode = if executable {
            MODE_EXEC_ZIP
        } else {
            MODE_FILE_ZIP
        };

        push_u32(&mut out, ZIP_LFH_SIG);
        push_u16(&mut out, ZIP_VERSION_NEEDED);
        push_u16(&mut out, ZIP_FLAG_UTF8); // UTF-8 filename encoding
        push_u16(&mut out, ZIP_METHOD_DEFLATED);
        push_u16(&mut out, DETERMINISTIC_DOS_TIME);
        push_u16(&mut out, DETERMINISTIC_DOS_DATE);
        push_u32(&mut out, checksum);
        push_u32(&mut out, compressed_size);
        push_u32(&mut out, uncompressed_size);
        push_u16(&mut out, name_len);
        push_u16(&mut out, 0); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(&deflated);

        cd_records.push((
            name,
            checksum,
            compressed_size,
            uncompressed_size,
            mode << 16,
            offset,
        ));
    }

    let cd_offset = u32::try_from(out.len())
        .map_err(|_| CliError::new("ZIP archive exceeds 4 GiB standard ZIP limit"))?;
    let total_entries = u16::try_from(cd_records.len())
        .map_err(|_| CliError::new("ZIP archive exceeds 65535 entries"))?;

    for (name, checksum, compressed_size, uncompressed_size, external_attr, offset) in cd_records {
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len())
            .map_err(|_| CliError::new("ZIP entry name exceeds 65535 bytes"))?;

        push_u32(&mut out, ZIP_CDH_SIG);
        push_u16(&mut out, ZIP_VERSION_MADE_BY_UNIX);
        push_u16(&mut out, ZIP_VERSION_NEEDED);
        push_u16(&mut out, ZIP_FLAG_UTF8); // UTF-8 filename encoding
        push_u16(&mut out, ZIP_METHOD_DEFLATED);
        push_u16(&mut out, DETERMINISTIC_DOS_TIME);
        push_u16(&mut out, DETERMINISTIC_DOS_DATE);
        push_u32(&mut out, checksum);
        push_u32(&mut out, compressed_size);
        push_u32(&mut out, uncompressed_size);
        push_u16(&mut out, name_len);
        push_u16(&mut out, 0); // extra len
        push_u16(&mut out, 0); // comment len
        push_u16(&mut out, 0); // disk start
        push_u16(&mut out, 0); // internal attrs
        push_u32(&mut out, external_attr);
        push_u32(&mut out, offset);
        out.extend_from_slice(name_bytes);
    }

    let cd_end = u32::try_from(out.len())
        .map_err(|_| CliError::new("ZIP archive exceeds 4 GiB standard ZIP limit"))?;
    let cd_size = cd_end.saturating_sub(cd_offset);

    push_u32(&mut out, ZIP_EOCD_SIG);
    push_u16(&mut out, 0);
    push_u16(&mut out, 0);
    push_u16(&mut out, total_entries);
    push_u16(&mut out, total_entries);
    push_u32(&mut out, cd_size);
    push_u32(&mut out, cd_offset);
    push_u16(&mut out, 0);
    Ok(out)
}

/// Writes a deterministic POSIX `ustar` tar archive wrapped in RFC 1952 gzip (`mtime = 0`, `OS = 3`).
pub fn write_tar_gz(entries: &[ArchiveEntry]) -> Result<Vec<u8>, CliError> {
    write_tar_gz_impl(entries, false)
}

fn write_tar_gz_impl(entries: &[ArchiveEntry], dot_slash: bool) -> Result<Vec<u8>, CliError> {
    let sorted = prepare_sorted_entries(entries)?;
    let mut tar = Vec::new();

    for (name, data, executable) in sorted {
        let tar_path = if dot_slash {
            format!("./{name}")
        } else {
            name
        };
        let mode = if executable {
            MODE_EXEC_TAR
        } else {
            MODE_FILE_TAR
        };
        write_tar_entry(&mut tar, &tar_path, data, mode)?;
    }

    tar.extend_from_slice(&[0u8; 1024]);
    Ok(gzip_bytes(&tar))
}

fn write_tar_entry(
    tar: &mut Vec<u8>,
    path: &str,
    data: &[u8],
    mode: u32,
) -> Result<(), CliError> {
    if data.len() as u64 >= (1u64 << 33) {
        return Err(error_fmt(format_args!(
            "tar entry `{path}` exceeds 8 GiB ustar size limit"
        )));
    }
    let path_bytes = path.as_bytes();
    let (name_field, prefix_field) = if path_bytes.len() <= 100 {
        (path_bytes, &b""[..])
    } else if let Some((prefix, suffix)) = split_ustar_path(path_bytes) {
        (suffix, prefix)
    } else {
        // GNU `././@LongLink` extension for paths exceeding ustar prefix/name limits.
        let mut long_payload = Vec::with_capacity(path_bytes.len() + 1);
        long_payload.extend_from_slice(path_bytes);
        long_payload.push(0);
        let long_hdr = build_ustar_header(
            b"././@LongLink",
            b"",
            MODE_FILE_TAR,
            long_payload.len() as u64,
            b'L',
        );
        tar.extend_from_slice(&long_hdr);
        tar.extend_from_slice(&long_payload);
        pad_tar_block(tar, long_payload.len());
        (&path_bytes[..100], &b""[..])
    };

    let hdr = build_ustar_header(name_field, prefix_field, mode, data.len() as u64, b'0');
    tar.extend_from_slice(&hdr);
    tar.extend_from_slice(data);
    pad_tar_block(tar, data.len());
    Ok(())
}

fn split_ustar_path(path: &[u8]) -> Option<(&[u8], &[u8])> {
    for (idx, &b) in path.iter().enumerate().rev() {
        if b == b'/' {
            let prefix = &path[..idx];
            let suffix = &path[idx + 1..];
            if !prefix.is_empty()
                && !suffix.is_empty()
                && prefix.len() <= 155
                && suffix.len() <= 100
            {
                return Some((prefix, suffix));
            }
        }
    }
    None
}

fn build_ustar_header(
    name: &[u8],
    prefix: &[u8],
    mode: u32,
    size: u64,
    typeflag: u8,
) -> [u8; 512] {
    let mut hdr = [0u8; 512];
    let nlen = name.len().min(100);
    hdr[..nlen].copy_from_slice(&name[..nlen]);
    write_octal(&mut hdr[100..108], u64::from(mode));
    write_octal(&mut hdr[108..116], 0); // uid
    write_octal(&mut hdr[116..124], 0); // gid
    write_octal(&mut hdr[124..136], size);
    write_octal(&mut hdr[136..148], 0); // mtime
    hdr[148..156].fill(b' ');
    hdr[156] = typeflag;
    hdr[257..263].copy_from_slice(b"ustar\0");
    hdr[263..265].copy_from_slice(b"00");
    hdr[265..269].copy_from_slice(b"root");
    hdr[297..301].copy_from_slice(b"root");
    write_octal(&mut hdr[329..337], 0); // devmajor
    write_octal(&mut hdr[337..345], 0); // devminor
    let plen = prefix.len().min(155);
    hdr[345..345 + plen].copy_from_slice(&prefix[..plen]);

    let sum: u32 = hdr.iter().map(|&b| u32::from(b)).sum();
    let chk = format!("{sum:06o}\0 ");
    hdr[148..156].copy_from_slice(chk.as_bytes());
    hdr
}

fn write_octal(dst: &mut [u8], value: u64) {
    let width = dst.len() - 1;
    let formatted = format!("{value:0width$o}");
    let bytes = formatted.as_bytes();
    let start = bytes.len().saturating_sub(width);
    dst[..width].copy_from_slice(&bytes[start..]);
    dst[width] = 0;
}

fn pad_tar_block(tar: &mut Vec<u8>, payload_len: usize) {
    let rem = payload_len % 512;
    if rem != 0 {
        tar.resize(tar.len() + (512 - rem), 0);
    }
}

/// Wraps raw bytes in a deterministic RFC 1952 gzip container (`mtime = 0`, `OS = 3`, deflate level 9).
pub fn gzip_bytes(raw: &[u8]) -> Vec<u8> {
    rune_deflate::compress_gzip(raw, 9)
}

/// Decompresses and validates an RFC 1952 gzip payload (CRC-32 + ISIZE).
///
/// Supports optional RFC 1952 header fields (`FEXTRA`, `FNAME`, `FCOMMENT`, `FHCRC`) and
/// concatenated multi-member gzip streams.
pub fn gunzip_bytes(gz: &[u8]) -> Result<Vec<u8>, CliError> {
    if gz.len() < 10 {
        return Err(CliError::new("invalid gzip header"));
    }
    rune_deflate::decompress_gzip(gz).map_err(|err| match err {
        rune_deflate::DeflateError::InvalidHeader => CliError::new("invalid gzip header"),
        rune_deflate::DeflateError::ChecksumMismatch
        | rune_deflate::DeflateError::LengthMismatch => {
            CliError::new("gzip CRC-32 or ISIZE verification failed")
        }
        other => error_fmt(format_args!("failed to inflate gzip stream: {other}")),
    })
}

/// Builds a deterministic pure-Rust Debian `.deb` archive (`!<arch>\n` containing
/// `debian-binary`, `control.tar.gz`, and `data.tar.gz`).
pub fn write_deb_archive(
    control_entries: &[ArchiveEntry],
    data_entries: &[ArchiveEntry],
) -> Result<Vec<u8>, CliError> {
    let control_gz = write_tar_gz_impl(control_entries, true)?;
    let data_gz = write_tar_gz_impl(data_entries, true)?;

    let mut out = Vec::with_capacity(AR_MAGIC.len() + 180 + 4 + control_gz.len() + data_gz.len());
    out.extend_from_slice(AR_MAGIC);
    write_ar_member(&mut out, "debian-binary", b"2.0\n")?;
    write_ar_member(&mut out, "control.tar.gz", &control_gz)?;
    write_ar_member(&mut out, "data.tar.gz", &data_gz)?;
    Ok(out)
}

fn write_ar_member(out: &mut Vec<u8>, name: &str, data: &[u8]) -> Result<(), CliError> {
    if name.len() > 16 {
        return Err(error_fmt(format_args!(
            "ar member name exceeds 16 bytes: {name}"
        )));
    }
    let size_str = data.len().to_string();
    if size_str.len() > 10 {
        return Err(error_fmt(format_args!(
            "ar member `{name}` exceeds 10-digit size limit"
        )));
    }
    let mut hdr = [b' '; 60];
    hdr[..name.len()].copy_from_slice(name.as_bytes());
    hdr[16] = b'0'; // mtime = 0
    hdr[28] = b'0'; // uid = 0
    hdr[34] = b'0'; // gid = 0
    hdr[40..46].copy_from_slice(b"100644");
    hdr[48..48 + size_str.len()].copy_from_slice(size_str.as_bytes());
    hdr[58] = b'`';
    hdr[59] = b'\n';

    out.extend_from_slice(&hdr);
    out.extend_from_slice(data);
    if data.len() % 2 == 1 {
        out.push(b'\n');
    }
    Ok(())
}

/// Recursively collects all files under `root` into deterministic [`ArchiveEntry`] records
/// prefixed by `archive_prefix` (if non-empty). Paths matching `exec_rel_paths` are marked executable.
pub fn collect_dir_entries(
    root: &Path,
    archive_prefix: &str,
    exec_rel_paths: &BTreeSet<String>,
) -> Result<Vec<ArchiveEntry>, CliError> {
    let mut entries = Vec::new();
    collect_dir_recursive(root, root, archive_prefix, exec_rel_paths, &mut entries)?;
    rune_core::sort::small_sort_unstable_by(&mut entries, |a, b| a.path < b.path);
    Ok(entries)
}

/// Returns symlink-free metadata for `path`, rejecting symlinks, Windows reparse points, and
/// special entries that are neither regular files nor directories.
pub(crate) fn non_symlink_metadata(path: &Path) -> Result<fs::Metadata, CliError> {
    let meta = fs::symlink_metadata(path)
        .map_err(|err| error_fmt(format_args!("failed to stat {}: {err}", path.display())))?;
    if meta.file_type().is_symlink() {
        return Err(error_fmt(format_args!(
            "refusing symlink at {}",
            path.display()
        )));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        if meta.file_attributes() & 0x0400 != 0 {
            return Err(error_fmt(format_args!(
                "refusing reparse point at {}",
                path.display()
            )));
        }
    }
    if !meta.is_file() && !meta.is_dir() {
        return Err(error_fmt(format_args!(
            "refusing unsupported special file at {} (expected regular file or directory)",
            path.display()
        )));
    }
    Ok(meta)
}

fn collect_dir_recursive(
    root: &Path,
    dir: &Path,
    archive_prefix: &str,
    exec_rel_paths: &BTreeSet<String>,
    out: &mut Vec<ArchiveEntry>,
) -> Result<(), CliError> {
    let mut children = Vec::new();
    for entry in fs::read_dir(dir).map_err(|err| {
        error_fmt(format_args!(
            "failed to read directory {}: {err}",
            dir.display()
        ))
    })? {
        let entry = entry.map_err(|err| {
            error_fmt(format_args!(
                "failed to enumerate {}: {err}",
                dir.display()
            ))
        })?;
        children.push(entry.path());
    }
    rune_core::sort::small_sort_unstable_by(&mut children, |a, b| a < b);

    for path in children {
        let meta = non_symlink_metadata(&path)?;
        if meta.is_dir() {
            collect_dir_recursive(root, &path, archive_prefix, exec_rel_paths, out)?;
        } else {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let full = if archive_prefix.is_empty() {
                rel.clone()
            } else {
                format!("{archive_prefix}/{rel}")
            };
            let data = fs::read(&path).map_err(|err| {
                error_fmt(format_args!("failed to read {}: {err}", path.display()))
            })?;
            let executable = exec_rel_paths.contains(&rel) || is_unix_executable(&meta);
            out.push(ArchiveEntry {
                path: full,
                data,
                executable,
            });
        }
    }
    Ok(())
}

#[cfg(unix)]
fn is_unix_executable(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_unix_executable(_meta: &fs::Metadata) -> bool {
    false
}

/// Copies a file or directory recursively from `src` into `dst`.
pub fn copy_path_recursive(src: &Path, dst: &Path) -> Result<(), CliError> {
    let meta = non_symlink_metadata(src)?;
    if meta.is_dir() {
        fs::create_dir_all(dst).map_err(|err| {
            error_fmt(format_args!(
                "failed to create directory {}: {err}",
                dst.display()
            ))
        })?;
        let mut children = Vec::new();
        for entry in fs::read_dir(src).map_err(|err| {
            error_fmt(format_args!(
                "failed to read directory {}: {err}",
                src.display()
            ))
        })? {
            let entry = entry.map_err(|err| {
                error_fmt(format_args!("failed to read dir entry: {err}"))
            })?;
            children.push(entry.path());
        }
        rune_core::sort::small_sort_unstable_by(&mut children, |a, b| a < b);
        for child in children {
            if let Some(name) = child.file_name() {
                copy_path_recursive(&child, &dst.join(name))?;
            }
        }
    } else {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).map_err(|err| {
                error_fmt(format_args!(
                    "failed to create parent directory {}: {err}",
                    parent.display()
                ))
            })?;
        }
        fs::copy(src, dst).map_err(|err| {
            error_fmt(format_args!(
                "failed to copy {} -> {}: {err}",
                src.display(),
                dst.display()
            ))
        })?;
    }
    Ok(())
}

/// Sets `0o755` permissions on Unix hosts (no-op on non-Unix).
pub fn set_executable_permissions(path: &Path) -> Result<(), CliError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(0o755);
        fs::set_permissions(path, perms).map_err(|err| {
            error_fmt(format_args!(
                "failed to set executable permissions on {}: {err}",
                path.display()
            ))
        })?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn push_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}