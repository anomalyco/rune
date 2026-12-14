#![forbid(unsafe_code)]
//! Native Linux/BSD clipboard PNG image read/write helper used by the final `arboard` fallback
//! backend so `rune-transfer` never needs `arboard/image-data`, `dep:image`, or
//! `wl-clipboard-rs`.
//!
//! Prefers Wayland data-control (`ext_data_control_v1` / `zwlr_data_control_v1`, `image/png`)
//! when a Wayland display is active, then falls back to X11 (`X11Board::read_clipboard_format_once`
//! for reads and `xclip` for writes) when `DISPLAY` is set.

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::Mutex;

use crate::clipboard::backend::Backend;
use crate::clipboard::offer::{ClipboardOffer, MIME_PNG};
use crate::clipboard::wayland::DataControlBoard;
use crate::clipboard::{ClipboardImage, MAX_IMAGE_BYTES};

static WAYLAND_PNG_BOARD: Mutex<Option<DataControlBoard>> = Mutex::new(None);

/// Retires the fallback Wayland PNG data-control board and joins its worker thread.
pub(super) fn shutdown() {
    let board = rune_core::sync::lock_unpoisoned(&WAYLAND_PNG_BOARD).take();
    drop(board);
}

/// Reads an `image/png` image from the Linux/BSD clipboard without `arboard/image-data`.
pub(super) fn read_linux_clipboard_image() -> Option<ClipboardImage> {
    if let Some(png) = read_wayland_png()
        && let Some(img) = ClipboardImage::from_png(png)
    {
        return Some(img);
    }
    if let Some(png) =
        crate::clipboard::x11::wire::X11Board::read_clipboard_format_once(MIME_PNG, MAX_IMAGE_BYTES)
        && let Some(img) = ClipboardImage::from_png(png)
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
    Err(
        "clipboard image write failed: neither Wayland data-control nor xclip accepted image/png"
            .into(),
    )
}

fn read_wayland_png() -> Option<Vec<u8>> {
    DataControlBoard::read_clipboard_format_once(MIME_PNG, MAX_IMAGE_BYTES)
        .filter(|bytes| !bytes.is_empty())
}

fn write_wayland_png(png: &[u8]) -> Result<(), String> {
    let mut slot = rune_core::sync::lock_unpoisoned(&WAYLAND_PNG_BOARD);
    if slot.as_ref().is_none_or(|board| !board.is_alive()) {
        *slot = DataControlBoard::open();
    }
    let Some(board) = slot.as_mut() else {
        return Err("Wayland data-control unavailable".into());
    };
    let offer = ClipboardOffer::new().mime(MIME_PNG, png.to_vec());
    board.write_offer(&offer, false)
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
