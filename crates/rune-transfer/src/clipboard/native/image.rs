#![forbid(unsafe_code)]
//! Native Linux/BSD clipboard PNG image read/write helper used by the final `arboard` fallback
//! backend so `rune-transfer` never needs `arboard/image-data` or `dep:image`.
//!
//! Prefers Wayland (`wl-clipboard-rs` `image/png`) when a Wayland display is active, then falls
//! back to X11 (`X11Board::read_clipboard_format_once` for reads and `xclip` for writes) when
//! `DISPLAY` is set.

use std::io::{Read, Write};
use std::process::{Command, Stdio};

use crate::clipboard::offer::MIME_PNG;
use crate::clipboard::{ClipboardImage, MAX_IMAGE_BYTES};

/// Reads an `image/png` image from the Linux/BSD clipboard without `arboard/image-data`.
pub(super) fn read_linux_clipboard_image() -> Option<ClipboardImage> {
    if let Some(png) = read_wayland_png()
        && let Some(img) = ClipboardImage::from_png(png)
    {
        return Some(img);
    }
    if let Some(png) = crate::clipboard::x11::wire::X11Board::read_clipboard_format_once(
        MIME_PNG,
        MAX_IMAGE_BYTES,
    ) && let Some(img) = ClipboardImage::from_png(png)
    {
        return Some(img);
    }
    None
}

/// Writes `png` (`image/png`) to the Linux/BSD clipboard without `arboard/image-data`.
pub(super) fn write_linux_clipboard_image(png: &[u8]) -> Result<(), String> {
    if png.is_empty() || png.len() > MAX_IMAGE_BYTES {
        return Err("clipboard PNG payload is empty or exceeds size limit".into());
    }
    if write_wayland_png(png).is_ok() {
        return Ok(());
    }
    if write_xclip_png(png).is_ok() {
        return Ok(());
    }
    Err("clipboard image write failed: neither Wayland data-control nor xclip accepted image/png".into())
}

fn read_wayland_png() -> Option<Vec<u8>> {
    use wl_clipboard_rs::paste::{self, ClipboardType, MimeType, Seat};
    let (pipe, _) =
        paste::get_contents(ClipboardType::Regular, Seat::Unspecified, MimeType::Specific(MIME_PNG))
            .ok()?;
    let mut bytes = Vec::new();
    pipe.take(MAX_IMAGE_BYTES as u64 + 1).read_to_end(&mut bytes).ok()?;
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    Some(bytes)
}

fn write_wayland_png(png: &[u8]) -> Result<(), String> {
    use wl_clipboard_rs::copy::{self, ClipboardType, MimeType, Source};
    let mut opts = copy::Options::new();
    opts.clipboard(ClipboardType::Regular);
    opts.copy(Source::Bytes(png.to_vec().into_boxed_slice()), MimeType::Specific(MIME_PNG.to_owned()))
        .map_err(|e| e.to_string())
}

fn write_xclip_png(png: &[u8]) -> Result<(), String> {
    if std::env::var_os("DISPLAY").is_none_or(|v| v.is_empty()) {
        return Err("DISPLAY not set".into());
    }
    let mut child = Command::new("xclip")
        .args(["-selection", "clipboard", "-t", MIME_PNG, "-i"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(png).map_err(|e| e.to_string())?;
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("xclip exited with status {status}"))
    }
}