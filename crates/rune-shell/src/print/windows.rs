//! Windows native printing via Win32 `PrintDlgW` (dynamically loaded from `comdlg32.dll`) +
//! GDI `StartDocW` / `StartPage` / `StretchDIBits` / `EndPage` / `EndDoc` for raster
//! pages, and `ShellExecuteW` with the `"print"` verb for raw PDF and HTML documents.
//!
//! Pure DPI scaling, margin math, top-down BGRX conversion, UTF-16 encoding, and filename helpers
//! live outside `#[cfg(target_os = "windows")]` so they run in unit tests on every platform.

use super::PrintMargins;

/// Device capabilities queried from a Win32 printer `HDC` via `GetDeviceCaps`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct GdiPageCaps {
    /// Total physical page width in device pixels (`PHYSICALWIDTH`).
    pub physical_w: i32,
    /// Total physical page height in device pixels (`PHYSICALHEIGHT`).
    pub physical_h: i32,
    /// Left unprintable hardware offset in device pixels (`PHYSICALOFFSETX`).
    pub offset_x: i32,
    /// Top unprintable hardware offset in device pixels (`PHYSICALOFFSETY`).
    pub offset_y: i32,
    /// Printable width in device pixels (`HORZRES`).
    pub printable_w: i32,
    /// Printable height in device pixels (`VERTRES`).
    pub printable_h: i32,
    /// Horizontal printer resolution in DPI (`LOGPIXELSX`).
    pub dpi_x: i32,
    /// Vertical printer resolution in DPI (`LOGPIXELSY`).
    pub dpi_y: i32,
}

/// Destination rectangle in Win32 GDI printable-area coordinates (pixels).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct GdiDestRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Computes the centered, aspect-ratio-preserving destination rectangle in printer device pixels
/// for a raster page of `(src_w, src_h)` on a GDI printer with `caps` and requested
/// `margins`.
///
/// Accounts for hardware unprintable margins (`PHYSICALOFFSETX/Y`) and asymmetric horizontal vs
/// vertical printer DPI (`LOGPIXELSX` vs `LOGPIXELSY`).
#[doc(hidden)] pub fn compute_gdi_dest_rect(
    caps: GdiPageCaps,
    src_w: u32,
    src_h: u32,
    margins: PrintMargins,
) -> GdiDestRect {
    let printable_w = caps.printable_w.max(1);
    let printable_h = caps.printable_h.max(1);
    let dpi_x = caps.dpi_x.max(1) as f64;
    let dpi_y = caps.dpi_y.max(1) as f64;
    let phys_w = caps.physical_w.max(printable_w + caps.offset_x.max(0));
    let phys_h = caps.physical_h.max(printable_h + caps.offset_y.max(0));
    let off_x = caps.offset_x.max(0);
    let off_y = caps.offset_y.max(0);

    let m_left = (f64::from(margins.left_pt()) * dpi_x / 72.0).round() as i32;
    let m_right = (f64::from(margins.right_pt()) * dpi_x / 72.0).round() as i32;
    let m_top = (f64::from(margins.top_pt()) * dpi_y / 72.0).round() as i32;
    let m_bottom = (f64::from(margins.bottom_pt()) * dpi_y / 72.0).round() as i32;

    let mut x0 = (m_left - off_x).clamp(0, printable_w);
    let mut y0 = (m_top - off_y).clamp(0, printable_h);
    let mut x1 = (phys_w - m_right - off_x).clamp(0, printable_w);
    let mut y1 = (phys_h - m_bottom - off_y).clamp(0, printable_h);

    if x1 <= x0 {
        x0 = 0;
        x1 = printable_w;
    }
    if y1 <= y0 {
        y0 = 0;
        y1 = printable_h;
    }

    let avail_w = (x1 - x0).max(1) as f64;
    let avail_h = (y1 - y0).max(1) as f64;
    let sw = f64::from(src_w.max(1));
    let sh = f64::from(src_h.max(1));

    // Fit in physical inches so asymmetric X/Y printer DPI preserves visual aspect ratio.
    let avail_in_w = avail_w / dpi_x;
    let avail_in_h = avail_h / dpi_y;
    let scale_in_per_px = (avail_in_w / sw).min(avail_in_h / sh);

    let dest_w = ((sw * scale_in_per_px * dpi_x).round() as i32).clamp(1, x1 - x0);
    let dest_h = ((sh * scale_in_per_px * dpi_y).round() as i32).clamp(1, y1 - y0);
    let dest_x = x0 + ((x1 - x0) - dest_w) / 2;
    let dest_y = y0 + ((y1 - y0) - dest_h) / 2;

    GdiDestRect { x: dest_x, y: dest_y, width: dest_w, height: dest_h }
}

/// Returns `true` when `px` composites to opaque paper white (`0xFF` on all BGRX bytes).
#[inline]
fn is_paper_white(px: [u8; 4]) -> bool {
    px[3] == 0 || px == [0xFF; 4]
}

/// Composites straight-alpha RGBA8 pixels onto opaque white paper and writes top-down 32-bit BGRX
/// (`[B, G, R, 0xFF]`) into `out`, reusing its allocation and bulk-filling contiguous white or
/// transparent spans with `0xFF`.
fn rgba_to_top_down_bgrx_on_white_into(rgba: &[u8], out: &mut Vec<u8>) {
    let mut rest = rgba.as_chunks::<4>().0;
    out.clear();
    out.reserve(rest.len() * 4);
    while let Some((&first, tail)) = rest.split_first() {
        if is_paper_white(first) {
            let more = tail.iter().position(|px| !is_paper_white(*px)).unwrap_or(tail.len());
            out.resize(out.len() + (1 + more) * 4, 0xFF);
            rest = &tail[more..];
        } else {
            let [r, g, b] = if first[3] == 0xFF {
                [first[0], first[1], first[2]]
            } else {
                crate::pixels::over_white(first)
            };
            out.extend_from_slice(&[b, g, r, 0xFF]);
            rest = tail;
        }
    }
}

/// Composites straight-alpha RGBA8 pixels onto opaque white paper and converts to top-down 32-bit
/// BGRX (`[B, G, R, 0xFF]`) for Win32 `StretchDIBits`.
#[doc(hidden)] pub fn rgba_to_top_down_bgrx_on_white(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity((rgba.len() / 4) * 4);
    rgba_to_top_down_bgrx_on_white_into(rgba, &mut out);
    out
}

/// Encodes `text` as a NUL-terminated UTF-16 buffer, stripping interior NULs.
#[doc(hidden)] pub fn encode_wide(text: &str) -> Vec<u16> {
    // A NUL char is the lone unit 0 and no surrogate is 0, so filtering units strips exactly the
    // interior NULs. UTF-16 never needs more units than UTF-8 has bytes: one exact-bound buffer,
    // no per-char `Vec`.
    let mut wide = Vec::with_capacity(text.len() + 1);
    wide.extend(text.encode_utf16().filter(|&u| u != 0));
    wide.push(0);
    wide
}

/// Sanitizes a job name into a safe ASCII filename stem for temporary spool files.
#[doc(hidden)] pub fn sanitize_temp_stem(job_name: &str) -> String {
    let stem: String = job_name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .take(40)
        .collect();
    let trimmed = stem.trim_matches('_');
    if trimmed.is_empty() {
        "document".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Subdirectory under `%TEMP%` holding temporary `.pdf` / `.html` spool files handed to
/// `ShellExecuteW("print")`.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub const SPOOL_SUBDIR: &str = "rune-print";

/// Age after which previously spooled `.pdf` / `.html` files in [`SPOOL_SUBDIR`] are swept on
/// subsequent print calls so confidential documents do not accumulate permanently in `%TEMP%`.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub const SPOOL_MAX_AGE: std::time::Duration =
    std::time::Duration::from_secs(15 * 60);

#[cfg(not(target_arch = "wasm32"))]
const MAX_SPOOL_ATTEMPTS: usize = 64;

#[cfg(not(target_arch = "wasm32"))]
fn is_safe_spool_dir(path: &std::path::Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_dir() || meta.file_type().is_symlink() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return false;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if (meta.permissions().mode() & 0o077) != 0 {
            return false;
        }
    }
    true
}

#[cfg(not(target_arch = "wasm32"))]
fn create_private_dir(path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        builder.create(path)
    }
    #[cfg(not(unix))]
    {
        std::fs::DirBuilder::new().create(path)
    }
}

/// Ensures a dedicated spool subdirectory (`<base>/rune-print`) exists and is not a symlink or
/// reparse point. Falls back to a randomized sibling directory if the default path is occupied by
/// an unsafe entry.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn ensure_spool_dir(base: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    let primary = base.join(SPOOL_SUBDIR);
    match create_private_dir(&primary) {
        Ok(()) => {
            if is_safe_spool_dir(&primary) {
                return Ok(primary);
            }
            std::fs::remove_dir(&primary).ok();
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            if is_safe_spool_dir(&primary) {
                return Ok(primary);
            }
        }
        Err(e) => return Err(e),
    }

    for _ in 0..MAX_SPOOL_ATTEMPTS {
        let token = super::random_hex_128()?;
        let fallback = base.join(format!("{SPOOL_SUBDIR}-{token}"));
        match create_private_dir(&fallback) {
            Ok(()) => {
                if is_safe_spool_dir(&fallback) {
                    return Ok(fallback);
                }
                std::fs::remove_dir(&fallback).ok();
                return Err(std::io::Error::other(
                    "created print spool directory failed safety verification",
                ));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate private print spool directory",
    ))
}

/// Removes aged `rune-print-*.pdf` and `rune-print-*.html` regular files from `dir` whose
/// modification time is at least `max_age` older than `now`. Returns the number of files removed.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn sweep_stale_spool_files(
    dir: &std::path::Path,
    now: std::time::SystemTime,
    max_age: std::time::Duration,
) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() || ft.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let is_spool_file = name_str.starts_with("rune-print-")
            && (name_str.ends_with(".pdf") || name_str.ends_with(".html"));
        if !is_spool_file {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if now.duration_since(modified).is_ok_and(|age| age >= max_age)
            && std::fs::remove_file(entry.path()).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

/// Creates a spool file exclusively (`create_new(true)`) inside `dir` with an unpredictable
/// random suffix, retrying on `AlreadyExists`, writes `bytes`, flushes, and closes the handle.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn write_unique_spool_file_in(
    dir: &std::path::Path,
    stem: &str,
    ext: &str,
    bytes: &[u8],
) -> std::io::Result<std::path::PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let pid = std::process::id();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    write_unique_spool_file_with(dir, bytes, || {
        let token = super::random_hex_128()?;
        Ok(format!("rune-print-{pid}-{seq}-{token}-{stem}.{ext}"))
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn write_unique_spool_file_with(
    dir: &std::path::Path,
    bytes: &[u8],
    mut next_name: impl FnMut() -> std::io::Result<String>,
) -> std::io::Result<std::path::PathBuf> {
    use std::io::Write;

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }

    for _ in 0..MAX_SPOOL_ATTEMPTS {
        let path = dir.join(next_name()?);
        match opts.open(&path) {
            Ok(mut file) => {
                if let Err(e) = file.write_all(bytes).and_then(|()| file.flush()) {
                    drop(file);
                    std::fs::remove_file(&path).ok();
                    return Err(e);
                }
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate unique print spool file",
    ))
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
#[doc(hidden)] pub mod native;

#[cfg(target_os = "windows")]
#[doc(hidden)] pub mod live {
    use super::native;
    use crate::print::{PreparedSource, PrintOptions, PrintResult};

    #[doc(hidden)] pub fn is_supported() -> bool {
        true
    }

    #[doc(hidden)] pub fn print(source: PreparedSource<'_>, options: &PrintOptions) -> PrintResult {
        native::show_native(source, options)
    }
}

#[cfg(test)]
#[path = "windows_tests.rs"]
mod tests;
