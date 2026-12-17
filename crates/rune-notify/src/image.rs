//! Notification image attachments, validation, bounded temp-file materialization, and expiry TTL
//! clamping helpers shared across all notification backends.

#![forbid(unsafe_code)]

#[cfg(any(target_os = "ios", target_os = "macos", test))]
use std::collections::{BTreeMap, HashMap};
#[cfg(not(target_arch = "wasm32"))]
use std::collections::VecDeque;
#[cfg(not(target_arch = "wasm32"))]
use std::fs::{self, OpenOptions};
#[cfg(not(target_arch = "wasm32"))]
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
#[cfg(any(target_os = "ios", target_os = "macos", test))]
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// Maximum byte size accepted for an encoded notification image, local image file, or RGBA buffer
/// (8 MiB).
pub const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;

/// Maximum width or height (in pixels) accepted for [`NotificationImage`].
pub const MAX_IMAGE_DIMENSION: u32 = 4096;

/// Maximum length in bytes accepted for a local image path.
const MAX_IMAGE_PATH_LEN: usize = 4096;

/// Maximum number of private temporary attachment files retained on disk per process before the
/// oldest file is pruned.
#[cfg(not(target_arch = "wasm32"))]
const MAX_TEMP_FILES: usize = 64;

/// Entry threshold at which [`ExpiryTracker`] sweeps already-expired deadlines on `arm_at`.
/// Active (unexpired) entries are never evicted.
#[cfg(any(target_os = "ios", target_os = "macos", test))]
pub(crate) const EXPIRY_TRACKER_MAX: usize = 512;

/// An image attached to a [`Notification`](crate::Notification) as a sender avatar or inline
/// picture.
///
/// For security, notification backends never fetch remote URLs. Local paths must be absolute,
/// free of `..` traversal and control characters, carry an allowlisted raster image extension
/// (`png`, `jpg`, `jpeg`, `gif`, `webp`), and stay within [`MAX_IMAGE_BYTES`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotificationImage {
    /// A local image file on disk (`png`, `jpg`/`jpeg`, `gif`, or `webp`).
    Path(PathBuf),
    /// In-memory encoded image bytes (`image/png`, `image/jpeg`, `image/gif`, or `image/webp`),
    /// capped at [`MAX_IMAGE_BYTES`].
    Encoded { mime: String, bytes: Vec<u8> },
    /// Uncompressed 8-bit straight-alpha RGBA pixels (`width * height * 4` bytes, row-major),
    /// bounded by [`MAX_IMAGE_DIMENSION`] and [`MAX_IMAGE_BYTES`].
    Rgba { width: u32, height: u32, pixels: Vec<u8> },
}

impl NotificationImage {
    /// Creates an image attachment from a local filesystem path.
    pub fn path(path: impl Into<PathBuf>) -> Self {
        Self::Path(path.into())
    }

    /// Creates an image attachment from in-memory encoded bytes and a MIME type.
    pub fn encoded(mime: impl Into<String>, bytes: impl Into<Vec<u8>>) -> Self {
        Self::Encoded { mime: mime.into(), bytes: bytes.into() }
    }

    /// Creates a PNG image attachment from in-memory bytes.
    pub fn png(bytes: impl Into<Vec<u8>>) -> Self {
        Self::encoded("image/png", bytes)
    }

    /// Creates a JPEG image attachment from in-memory bytes.
    pub fn jpeg(bytes: impl Into<Vec<u8>>) -> Self {
        Self::encoded("image/jpeg", bytes)
    }

    /// Creates an image attachment from 8-bit straight-alpha RGBA pixels.
    pub fn rgba(width: u32, height: u32, pixels: impl Into<Vec<u8>>) -> Self {
        Self::Rgba { width, height, pixels: pixels.into() }
    }
}

/// Allowlisted raster image formats accepted by notification backends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImageFormat {
    Png,
    Jpeg,
    Gif,
    Webp,
}

#[allow(dead_code)]
impl ImageFormat {
    /// Parses an allowlisted raster image MIME type (case-insensitive).
    pub(crate) fn from_mime(mime: &str) -> Option<Self> {
        let trimmed = mime.trim();
        if trimmed.eq_ignore_ascii_case("image/png") {
            Some(Self::Png)
        } else if trimmed.eq_ignore_ascii_case("image/jpeg")
            || trimmed.eq_ignore_ascii_case("image/jpg")
        {
            Some(Self::Jpeg)
        } else if trimmed.eq_ignore_ascii_case("image/gif") {
            Some(Self::Gif)
        } else if trimmed.eq_ignore_ascii_case("image/webp") {
            Some(Self::Webp)
        } else {
            None
        }
    }

    /// Parses an allowlisted raster image filename extension (case-insensitive, without dot).
    pub(crate) fn from_extension(ext: &str) -> Option<Self> {
        if ext.eq_ignore_ascii_case("png") {
            Some(Self::Png)
        } else if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") {
            Some(Self::Jpeg)
        } else if ext.eq_ignore_ascii_case("gif") {
            Some(Self::Gif)
        } else if ext.eq_ignore_ascii_case("webp") {
            Some(Self::Webp)
        } else {
            None
        }
    }

    /// Canonical lowercase file extension (without leading dot).
    pub(crate) const fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Gif => "gif",
            Self::Webp => "webp",
        }
    }

    /// Canonical lowercase MIME type.
    pub(crate) const fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
        }
    }
}

/// Returns whether `raw` is a Windows drive-rooted local path (`C:\...` or `C:/...`).
fn is_windows_drive_path(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

/// Returns whether `raw` is a POSIX absolute local path (`/…`), excluding UNC-like `//…`.
fn is_posix_abs_path(raw: &str) -> bool {
    raw.starts_with('/') && !raw.starts_with("//") && raw.len() > 1
}

/// Validates a local image filesystem path without touching disk.
///
/// Rejects empty or oversized paths, control characters, URI schemes (`http://`, `https://`,
/// `file://`, `data:`, etc.), UNC network shares (`\\server\share`, `//server/share`), relative
/// paths, `..` parent traversal segments, and non-allowlisted extensions.
#[allow(dead_code)]
pub(crate) fn validate_local_path(path: &Path) -> Option<ImageFormat> {
    let raw = path.to_str()?;
    if raw.is_empty() || raw.len() > MAX_IMAGE_PATH_LEN {
        return None;
    }
    if raw.chars().any(char::is_control) {
        return None;
    }
    // Reject remote or arbitrary URI schemes and UNC network paths.
    if raw.contains("://") || raw.starts_with("\\\\") || raw.starts_with("//") {
        return None;
    }
    let is_win = is_windows_drive_path(raw);
    let is_posix = is_posix_abs_path(raw);
    if !is_win && !is_posix {
        return None;
    }
    // Reject any colon beyond a Windows drive prefix (blocks `data:`, ADS `file.png:stream`, etc.).
    let after_root = if is_win { &raw[2..] } else { raw };
    if after_root.contains(':') {
        return None;
    }
    if after_root.split(['/', '\\']).any(|seg| seg == "..") {
        return None;
    }
    let file_name = after_root.rsplit(['/', '\\']).next()?;
    let (_, ext) = file_name.rsplit_once('.')?;
    ImageFormat::from_extension(ext)
}

/// Validates an in-memory encoded image against the MIME allowlist and [`MAX_IMAGE_BYTES`] cap.
#[allow(dead_code)]
pub(crate) fn validate_encoded(mime: &str, bytes: &[u8]) -> Option<ImageFormat> {
    let fmt = ImageFormat::from_mime(mime)?;
    (!bytes.is_empty() && bytes.len() <= MAX_IMAGE_BYTES).then_some(fmt)
}

fn probe_png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[0..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let ihdr_len = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if ihdr_len != 13 || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    Some((width, height))
}

fn probe_gif_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 10 || (&bytes[0..6] != b"GIF87a" && &bytes[0..6] != b"GIF89a") {
        return None;
    }
    let width = u32::from(u16::from_le_bytes([bytes[6], bytes[7]]));
    let height = u32::from(u16::from_le_bytes([bytes[8], bytes[9]]));
    Some((width, height))
}

fn probe_jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i < bytes.len() {
        if bytes[i] != 0xFF {
            return None;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let marker = bytes[i];
        i += 1;
        match marker {
            // Stuffed byte, TEM, RST0..=RST7, or redundant SOI: no length field.
            0x00 | 0x01 | 0xD0..=0xD8 => continue,
            // EOI or SOS before any SOF frame header.
            0xD9 | 0xDA => return None,
            _ => {}
        }
        if i + 2 > bytes.len() {
            return None;
        }
        let seg_len = usize::from(u16::from_be_bytes([bytes[i], bytes[i + 1]]));
        if seg_len < 2 || i.checked_add(seg_len).is_none_or(|end| end > bytes.len()) {
            return None;
        }
        if matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        ) {
            if seg_len < 7 {
                return None;
            }
            let height = u32::from(u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]));
            let width = u32::from(u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]));
            return Some((width, height));
        }
        i += seg_len;
    }
    None
}

fn probe_webp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 16 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return None;
    }
    match &bytes[12..16] {
        b"VP8X" => {
            if bytes.len() < 30 {
                return None;
            }
            let chunk_size = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
            if chunk_size < 10 {
                return None;
            }
            let w = (u32::from(bytes[24])
                | (u32::from(bytes[25]) << 8)
                | (u32::from(bytes[26]) << 16))
                .checked_add(1)?;
            let h = (u32::from(bytes[27])
                | (u32::from(bytes[28]) << 8)
                | (u32::from(bytes[29]) << 16))
                .checked_add(1)?;
            Some((w, h))
        }
        b"VP8L" => {
            if bytes.len() < 25 || bytes[20] != 0x2F {
                return None;
            }
            let bits = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
            let w = (bits & 0x3FFF) + 1;
            let h = ((bits >> 14) & 0x3FFF) + 1;
            Some((w, h))
        }
        b"VP8 " => {
            if bytes.len() < 30 || (bytes[20] & 1) != 0 || &bytes[23..26] != b"\x9D\x01\x2A" {
                return None;
            }
            let w = u32::from(u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3FFF);
            let h = u32::from(u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3FFF);
            Some((w, h))
        }
        _ => None,
    }
}

/// Probes the declared pixel `(width, height)` from an encoded raster image header without
/// decompressing pixel data.
#[allow(dead_code)]
pub(crate) fn probe_encoded_dimensions(fmt: ImageFormat, bytes: &[u8]) -> Option<(u32, u32)> {
    match fmt {
        ImageFormat::Png => probe_png_dimensions(bytes),
        ImageFormat::Jpeg => probe_jpeg_dimensions(bytes),
        ImageFormat::Gif => probe_gif_dimensions(bytes),
        ImageFormat::Webp => probe_webp_dimensions(bytes),
    }
}

/// Validates that an encoded raster image's header declares non-zero dimensions within
/// [`MAX_IMAGE_DIMENSION`], blocking compressed decompression bombs before OS bitmap decoding.
#[allow(dead_code)]
pub(crate) fn validate_encoded_dimensions(fmt: ImageFormat, bytes: &[u8]) -> Option<(u32, u32)> {
    let (w, h) = probe_encoded_dimensions(fmt, bytes)?;
    (w > 0 && h > 0 && w <= MAX_IMAGE_DIMENSION && h <= MAX_IMAGE_DIMENSION).then_some((w, h))
}

/// Validates RGBA image dimensions and byte length against [`MAX_IMAGE_DIMENSION`] and
/// [`MAX_IMAGE_BYTES`], returning the expected byte length when valid.
#[allow(dead_code)]
pub(crate) fn validate_rgba(width: u32, height: u32, pixels: &[u8]) -> Option<usize> {
    if width == 0 || height == 0 || width > MAX_IMAGE_DIMENSION || height > MAX_IMAGE_DIMENSION {
        return None;
    }
    let expected = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    (expected <= MAX_IMAGE_BYTES && pixels.len() == expected).then_some(expected)
}

/// Converts a validated local filesystem path into a percent-encoded `file:///...` URI suitable
/// for Windows Toast XML `<image src="..."/>`.
#[allow(dead_code)]
pub(crate) fn path_to_file_uri(path: &Path) -> Option<String> {
    validate_local_path(path)?;
    let raw = path.to_str()?;
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(raw.len() + 16);
    let rest = if is_windows_drive_path(raw) {
        out.push_str("file:///");
        out.push(raw.as_bytes()[0] as char);
        out.push(':');
        &raw[2..]
    } else {
        out.push_str("file://");
        raw
    };
    for &b in rest.as_bytes() {
        if b == b'\\' || b == b'/' {
            out.push('/');
        } else if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    Some(out)
}

/// Standard IEEE 802.3 CRC-32 used for PNG chunks.
#[allow(dead_code)]
pub(crate) fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for part in parts {
        for &byte in *part {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
    }
    !crc
}

/// Standard Adler-32 checksum used by zlib streams inside PNG `IDAT` chunks.
#[allow(dead_code)]
pub(crate) fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + u32::from(byte)) % MOD;
        b = (b + a) % MOD;
    }
    (b << 16) | a
}

#[allow(dead_code)]
fn write_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    let len = u32::try_from(data.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32(&[kind, data]).to_be_bytes());
}

/// Encodes validated 8-bit straight-alpha RGBA pixels as a valid uncompressed (stored-DEFLATE)
/// PNG, returning `None` if validation fails or the encoded PNG exceeds [`MAX_IMAGE_BYTES`].
#[allow(dead_code)]
pub(crate) fn encode_rgba_as_png(width: u32, height: u32, pixels: &[u8]) -> Option<Vec<u8>> {
    let _expected = validate_rgba(width, height, pixels)?;
    let row_bytes = (width as usize).checked_mul(4)?;
    let raw_len = row_bytes.checked_add(1)?.checked_mul(height as usize)?;
    let blocks = raw_len.div_ceil(usize::from(u16::MAX));
    let zlib_len = 2usize
        .checked_add(raw_len)?
        .checked_add(blocks.checked_mul(5)?)?
        .checked_add(4)?;
    // 8 (sig) + 25 (IHDR) + 12 + zlib_len (IDAT) + 12 (IEND)
    let total_len = 57usize.checked_add(zlib_len)?;
    if total_len > MAX_IMAGE_BYTES {
        return None;
    }

    let mut raw = Vec::with_capacity(raw_len);
    for row in pixels.chunks_exact(row_bytes) {
        raw.push(0);
        raw.extend_from_slice(row);
    }

    let mut zlib = Vec::with_capacity(zlib_len);
    // Zlib header: CM=8 (DEFLATE), CINFO=7 (32K window), FCHECK satisfies (0x7801 % 31 == 0).
    zlib.push(0x78);
    zlib.push(0x01);
    let max_block = usize::from(u16::MAX);
    for (idx, chunk) in raw.chunks(max_block).enumerate() {
        let is_last = idx + 1 == blocks;
        zlib.push(u8::from(is_last));
        let len = chunk.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(chunk);
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth: 8
    ihdr[9] = 6; // color type: RGBA

    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    write_png_chunk(&mut out, b"IHDR", &ihdr);
    write_png_chunk(&mut out, b"IDAT", &zlib);
    write_png_chunk(&mut out, b"IEND", &[]);
    Some(out)
}

/// Resolves an in-memory [`NotificationImage`] (`Encoded` or `Rgba`) into `(ImageFormat, bytes)`
/// without touching the filesystem. Returns `None` for `Path` or invalid/oversized inputs.
#[allow(dead_code)]
pub(crate) fn resolve_in_memory_encoded(img: &NotificationImage) -> Option<(ImageFormat, Vec<u8>)> {
    match img {
        NotificationImage::Path(_) => None,
        NotificationImage::Encoded { mime, bytes } => {
            let fmt = validate_encoded(mime, bytes)?;
            validate_encoded_dimensions(fmt, bytes)?;
            Some((fmt, bytes.clone()))
        }
        NotificationImage::Rgba { width, height, pixels } => {
            let png = encode_rgba_as_png(*width, *height, pixels)?;
            Some((ImageFormat::Png, png))
        }
    }
}

/// Reads and validates image bytes from any [`NotificationImage`] variant (including local files
/// within [`MAX_IMAGE_BYTES`]).
#[cfg(not(target_arch = "wasm32"))]
#[allow(dead_code)]
pub(crate) fn read_validated_bytes(img: &NotificationImage) -> Option<(ImageFormat, Vec<u8>)> {
    match img {
        NotificationImage::Path(path) => {
            let fmt = validate_local_path(path)?;
            if !path.is_absolute() {
                return None;
            }
            let file = fs::File::open(path).ok()?;
            let meta = file.metadata().ok()?;
            if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_IMAGE_BYTES as u64 {
                return None;
            }
            let mut bytes = Vec::with_capacity(meta.len() as usize);
            file.take((MAX_IMAGE_BYTES as u64) + 1).read_to_end(&mut bytes).ok()?;
            if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
                return None;
            }
            validate_encoded_dimensions(fmt, &bytes)?;
            Some((fmt, bytes))
        }
        NotificationImage::Encoded { .. } | NotificationImage::Rgba { .. } => {
            resolve_in_memory_encoded(img)
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(dead_code)]
fn private_temp_dir() -> Option<PathBuf> {
    let dir = std::env::temp_dir().join(format!("rune-notify-img-{}", std::process::id()));
    fs::create_dir_all(&dir).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).ok();
    }
    Some(dir)
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(dead_code)]
fn track_temp_file(path: PathBuf) {
    static TRACKED: OnceLock<Mutex<VecDeque<PathBuf>>> = OnceLock::new();
    let ring = TRACKED.get_or_init(|| Mutex::new(VecDeque::new()));
    let evicted = {
        let mut guard = ring.lock().unwrap_or_else(|e| e.into_inner());
        guard.push_back(path);
        let mut old = Vec::new();
        while guard.len() > MAX_TEMP_FILES {
            if let Some(p) = guard.pop_front() {
                old.push(p);
            }
        }
        old
    };
    for old in evicted {
        fs::remove_file(old).ok();
    }
}

/// Materializes any validated [`NotificationImage`] into a fresh private temporary file with a
/// validated raster image extension, enforcing [`MAX_IMAGE_BYTES`] and bounded temp-file pruning.
///
/// Always copies local [`NotificationImage::Path`] inputs so OS APIs that move attachment files
/// (such as Apple's `UNNotificationAttachment`) never mutate the caller's original file.
#[cfg(not(target_arch = "wasm32"))]
#[allow(dead_code)]
pub(crate) fn materialize_temp_file(img: &NotificationImage) -> Option<PathBuf> {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let (fmt, bytes) = read_validated_bytes(img)?;
    let dir = private_temp_dir()?;
    for _ in 0..4 {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("img-{seq}.{}", fmt.extension()));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        match opts.open(&path) {
            Ok(mut file) => {
                if file.write_all(&bytes).is_ok() && file.flush().is_ok() {
                    track_temp_file(path.clone());
                    return Some(path);
                }
                drop(file);
                fs::remove_file(&path).ok();
                return None;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

/// Resolves a [`NotificationImage`] to a validated, existing local file path:
/// - `Path(p)` is validated and verified on disk without copying;
/// - `Encoded` and `Rgba` are materialized into a private temporary file.
#[cfg(not(target_arch = "wasm32"))]
#[allow(dead_code)]
pub(crate) fn resolve_local_file_path(img: &NotificationImage) -> Option<PathBuf> {
    match img {
        NotificationImage::Path(path) => {
            let fmt = validate_local_path(path)?;
            if !path.is_absolute() {
                return None;
            }
            let file = fs::File::open(path).ok()?;
            let meta = file.metadata().ok()?;
            if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_IMAGE_BYTES as u64 {
                return None;
            }
            // PNG (24), GIF (10), and WebP (30) store dimensions in a fixed prefix; JPEG scans.
            let cap = match fmt {
                ImageFormat::Jpeg => MAX_IMAGE_BYTES as u64,
                ImageFormat::Png | ImageFormat::Gif | ImageFormat::Webp => 30,
            };
            let mut header = Vec::with_capacity(meta.len().min(cap) as usize);
            file.take(cap).read_to_end(&mut header).ok()?;
            validate_encoded_dimensions(fmt, &header)?;
            Some(path.clone())
        }
        NotificationImage::Encoded { .. } | NotificationImage::Rgba { .. } => {
            materialize_temp_file(img)
        }
    }
}

/// Clamps an optional expiry [`Duration`] into positive `i32` milliseconds (`1..=i32::MAX`).
/// Returns `None` for `None` or [`Duration::ZERO`].
#[allow(dead_code)]
pub(crate) fn expiry_millis_i32(ttl: Option<Duration>) -> Option<i32> {
    let d = ttl.filter(|d| !d.is_zero())?;
    let ms = d.as_millis().clamp(1, i32::MAX as u128) as i32;
    Some(ms)
}

/// Clamps an optional expiry [`Duration`] into positive `i64` milliseconds (`1..=i64::MAX`).
/// Returns `None` for `None` or [`Duration::ZERO`].
#[allow(dead_code)]
pub(crate) fn expiry_millis_i64(ttl: Option<Duration>) -> Option<i64> {
    let d = ttl.filter(|d| !d.is_zero())?;
    let ms = d.as_millis().clamp(1, i64::MAX as u128) as i64;
    Some(ms)
}

/// Clamps an optional expiry [`Duration`] into positive `u32` milliseconds capped at `i32::MAX`
/// (avoiding signed 32-bit `setTimeout` overflow in browsers). Returns `None` for `None` or zero.
#[allow(dead_code)]
pub(crate) fn expiry_millis_u32(ttl: Option<Duration>) -> Option<u32> {
    expiry_millis_i32(ttl).map(|ms| ms as u32)
}

/// Clamps an optional expiry [`Duration`] into positive `i64` nanoseconds (`1..=i64::MAX`) for
/// `dispatch_time(DISPATCH_TIME_NOW, delta)`. Returns `None` for `None` or zero.
#[allow(dead_code)]
pub(crate) fn expiry_nanos_i64(ttl: Option<Duration>) -> Option<i64> {
    let d = ttl.filter(|d| !d.is_zero())?;
    let ns = d.as_nanos().clamp(1, i64::MAX as u128) as i64;
    Some(ns)
}

/// Computes a Windows `Windows.Foundation.DateTime.UniversalTime` (100-nanosecond ticks since
/// 1601-01-01T00:00:00Z) by adding `ttl` to `now_filetime_100ns` with saturation.
/// Returns `None` for `None` or [`Duration::ZERO`].
#[allow(dead_code)]
pub(crate) fn expiration_universal_time(now_filetime_100ns: i64, ttl: Option<Duration>) -> Option<i64> {
    let d = ttl.filter(|d| !d.is_zero())?;
    let ticks = d.as_nanos().div_ceil(100).clamp(1, i64::MAX as u128) as i64;
    Some(now_filetime_100ns.saturating_add(ticks))
}

#[cfg(any(target_os = "ios", target_os = "macos", test))]
#[derive(Clone, Copy, Debug)]
struct ExpiryEntry {
    seq: u64,
    expires_at_ms: Option<u64>,
}

/// Per-notification-ID monotonic generation tracker used to cancel stale expiry timers when a
/// notification is replaced or removed before its deadline fires.
///
/// Active (unexpired) entries are never evicted regardless of how many notifications are armed
/// concurrently, ensuring every live notification expires cleanly. Once tracked entries exceed
/// `sweep_threshold`, any entries whose deadline has already elapsed are swept and returned for
/// removal.
#[cfg(any(target_os = "ios", target_os = "macos", test))]
#[derive(Debug)]
pub(crate) struct ExpiryTracker {
    sweep_threshold: usize,
    next_seq: u64,
    by_id: HashMap<Arc<str>, ExpiryEntry>,
    by_deadline: BTreeMap<(u64, u64), Arc<str>>,
}

#[cfg(any(target_os = "ios", target_os = "macos", test))]
impl ExpiryTracker {
    pub(crate) fn new(sweep_threshold: usize) -> Self {
        Self {
            sweep_threshold,
            next_seq: 1,
            by_id: HashMap::new(),
            by_deadline: BTreeMap::new(),
        }
    }

    fn alloc_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        if self.next_seq == 0 {
            self.next_seq = 1;
        }
        seq
    }

    /// Arms a fresh expiry generation for `id` anchored at monotonic millisecond timestamp
    /// `now_ms` expiring after `ttl`, superseding any previous timer for `id` and sweeping
    /// already-expired entries once tracked count exceeds `sweep_threshold`. Never evicts live
    /// (unexpired) entries.
    pub(crate) fn arm_at(&mut self, id: &str, now_ms: u64, ttl: Duration) -> (u64, Vec<String>) {
        let seq = self.alloc_seq();
        let ttl_ms = if ttl.is_zero() {
            Some(0)
        } else {
            u64::try_from(ttl.as_millis().max(1)).ok()
        };
        let expires_at_ms = ttl_ms.and_then(|ms| now_ms.checked_add(ms));
        let key: Arc<str> = Arc::from(id);
        if let Some(old) = self.by_id.insert(Arc::clone(&key), ExpiryEntry { seq, expires_at_ms })
            && let Some(old_deadline) = old.expires_at_ms
        {
            self.by_deadline.remove(&(old_deadline, old.seq));
        }
        if let Some(deadline) = expires_at_ms {
            self.by_deadline.insert((deadline, seq), key);
        }
        let expired = if self.by_id.len() > self.sweep_threshold {
            self.sweep_expired_at(now_ms, seq)
        } else {
            Vec::new()
        };
        (seq, expired)
    }

    fn sweep_expired_at(&mut self, now_ms: u64, keep_seq: u64) -> Vec<String> {
        let mut expired = Vec::new();
        while let Some((&(deadline, seq), _)) = self.by_deadline.first_key_value() {
            if deadline > now_ms || seq == keep_seq {
                break;
            }
            let Some((_, id)) = self.by_deadline.pop_first() else {
                break;
            };
            if self.by_id.get(&id).is_some_and(|e| e.seq == seq) {
                self.by_id.remove(&id);
                expired.push(id.to_string());
            }
        }
        expired
    }

    /// Cancels any active expiry timer for `id`.
    pub(crate) fn cancel(&mut self, id: &str) {
        if let Some(old) = self.by_id.remove(id)
            && let Some(old_deadline) = old.expires_at_ms
        {
            self.by_deadline.remove(&(old_deadline, old.seq));
        }
    }

    /// Consumes `(id, seq)` if it is still the active generation, returning `true` when the
    /// expiry callback should remove `id`.
    pub(crate) fn complete(&mut self, id: &str, seq: u64) -> bool {
        let Some(entry) = self.by_id.get(id).copied() else {
            return false;
        };
        if seq == 0 || entry.seq != seq {
            return false;
        }
        self.by_id.remove(id);
        if let Some(deadline) = entry.expires_at_ms {
            self.by_deadline.remove(&(deadline, seq));
        }
        true
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.by_id.len()
    }
}

#[cfg(any(target_os = "ios", target_os = "macos", test))]
impl Default for ExpiryTracker {
    fn default() -> Self {
        Self::new(EXPIRY_TRACKER_MAX)
    }
}