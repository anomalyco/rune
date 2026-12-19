//! On-demand bounded GDI thumbnails for Windows displays and windows.
//!
//! Every acquired Win32 GDI handle (`HDC`, `HBITMAP`, and `SelectObject` restore token) is owned by
//! a small RAII guard so handles are always restored and released in reverse order without leaks.

#![allow(unsafe_code)]

use super::super::ThumbnailCallback;
use super::enumerate::{find_monitor, find_window, is_window_cloaked, load_symbol};
use super::{
    ParsedSourceId, bgra_to_opaque_rgba, downscale_bgra_to_opaque_rgba, parse_source_id,
    rect_dimensions, thumbnail_dimensions,
};
use core::mem::size_of;
use core::{ptr, slice};
use rune_image::Pixels;
use rune_win32::Win32::Foundation::{HWND, RECT};
use rune_win32::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, HALFTONE, HBITMAP, HDC, HGDIOBJ,
    ReleaseDC, SRCCOPY, SelectObject, SetStretchBltMode,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, IsIconic, IsWindow, IsWindowVisible,
};
use rune_win32::core::BOOL;
use std::sync::OnceLock;

/// `PW_RENDERFULLCONTENT` (`WinUser.h`): requests DWM composition contents when available.
const PW_RENDERFULLCONTENT: u32 = 0x0000_0002;
/// `CAPTUREBLT` (`wingdi.h`): include layered windows during screen `BitBlt` / `StretchBlt`.
const CAPTUREBLT: u32 = 0x4000_0000;
/// Cap on the full-resolution temporary DIB allocated for `PrintWindow` (~8K 32-bpp = ~132 MiB).
const MAX_PRINT_WINDOW_PIXELS: u64 = 36_000_000;

type FnPrintWindow = unsafe extern "system" fn(HWND, HDC, u32) -> BOOL;
type FnStretchBlt =
    unsafe extern "system" fn(HDC, i32, i32, i32, i32, HDC, i32, i32, i32, i32, u32) -> BOOL;

fn print_window_fn() -> Option<FnPrintWindow> {
    static FN: OnceLock<Option<FnPrintWindow>> = OnceLock::new();
    *FN.get_or_init(|| {
        // SAFETY: `PrintWindow` in `user32.dll` matches `FnPrintWindow`.
        unsafe { load_symbol("user32.dll", c"PrintWindow") }
    })
}

fn stretch_blt_fn() -> Option<FnStretchBlt> {
    static FN: OnceLock<Option<FnStretchBlt>> = OnceLock::new();
    *FN.get_or_init(|| {
        // SAFETY: `StretchBlt` in `gdi32.dll` matches `FnStretchBlt`.
        unsafe { load_symbol("gdi32.dll", c"StretchBlt") }
    })
}

struct ScreenDc(HDC);

impl ScreenDc {
    fn acquire() -> Option<Self> {
        // SAFETY: `GetDC(null)` acquires the entire virtual screen DC; paired with `ReleaseDC`.
        let dc = unsafe { GetDC(ptr::null_mut()) };
        (!dc.is_null()).then_some(Self(dc))
    }
}

impl Drop for ScreenDc {
    fn drop(&mut self) {
        // SAFETY: `self.0` was acquired via `GetDC(null)`.
        let _released = unsafe { ReleaseDC(ptr::null_mut(), self.0) };
    }
}

struct MemDc(HDC);

impl MemDc {
    fn create(compatible_with: HDC) -> Option<Self> {
        // SAFETY: `CreateCompatibleDC` accepts null or a valid `HDC`; paired with `DeleteDC`.
        let dc = unsafe { CreateCompatibleDC(compatible_with) };
        (!dc.is_null()).then_some(Self(dc))
    }
}

impl Drop for MemDc {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned memory DC from `CreateCompatibleDC`.
        let _deleted = unsafe { DeleteDC(self.0) };
    }
}

struct DibSection {
    bitmap: HBITMAP,
    bits: *const u8,
    len: usize,
}

impl DibSection {
    fn create(dc: HDC, width: u32, height: u32) -> Option<Self> {
        let w = i32::try_from(width).ok()?;
        let h = i32::try_from(height).ok()?;
        if w <= 0 || h <= 0 {
            return None;
        }
        let len = usize::try_from(width)
            .ok()?
            .checked_mul(usize::try_from(height).ok()?)?
            .checked_mul(4)?;
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w;
        // Negative height requests a top-down DIB matching `Pixels::from_rgba` row order.
        bmi.bmiHeader.biHeight = h.checked_neg()?;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;

        let mut bits = ptr::null_mut();
        // SAFETY: `bmi` is a valid initialized `BITMAPINFO` and `bits` receives the DIB pointer.
        let bitmap =
            unsafe { CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0) };
        if bitmap.is_null() {
            return None;
        }
        if bits.is_null() {
            // SAFETY: `bitmap` is owned and not selected into any DC.
            let _deleted = unsafe { DeleteObject(bitmap) };
            return None;
        }
        Some(Self {
            bitmap,
            bits: bits.cast::<u8>(),
            len,
        })
    }

    fn as_bytes(&self) -> &[u8] {
        // SAFETY: GDI allocates `width * height * 4 == self.len` bytes for a 32-bpp `BI_RGB` DIB
        // and keeps them valid until `DeleteObject(self.bitmap)` runs in `Drop`.
        unsafe { slice::from_raw_parts(self.bits, self.len) }
    }
}

impl Drop for DibSection {
    fn drop(&mut self) {
        // SAFETY: `SelectedObject` is always declared after `DibSection`, so `self.bitmap` is
        // already deselected before `DeleteObject` runs.
        let _deleted = unsafe { DeleteObject(self.bitmap) };
    }
}

struct SelectedObject {
    dc: HDC,
    previous: HGDIOBJ,
}

impl SelectedObject {
    fn select(dc: HDC, obj: HGDIOBJ) -> Option<Self> {
        // SAFETY: `dc` is a live memory DC and `obj` is a live compatible GDI bitmap.
        let previous = unsafe { SelectObject(dc, obj) };
        // `SelectObject` returns null or `HGDI_ERROR` (`(HGDIOBJ)-1`) on failure.
        if previous.is_null() || previous.addr() == usize::MAX {
            None
        } else {
            Some(Self { dc, previous })
        }
    }
}

impl Drop for SelectedObject {
    fn drop(&mut self) {
        // SAFETY: Restores the DC's prior bitmap before the selected `DibSection` is deleted.
        let _restored = unsafe { SelectObject(self.dc, self.previous) };
    }
}

fn capture_display_thumbnail(parsed: &ParsedSourceId, max_size: u32) -> Option<Pixels> {
    let monitor = find_monitor(parsed)?;
    let rc = monitor.rect;
    let [src_w, src_h] = rect_dimensions(rc.left, rc.top, rc.right, rc.bottom);
    let src_w_i32 = i32::try_from(src_w).ok()?;
    let src_h_i32 = i32::try_from(src_h).ok()?;
    let [dst_w, dst_h] = thumbnail_dimensions(src_w, src_h, max_size)?;

    let screen_dc = ScreenDc::acquire()?;
    let mem_dc = MemDc::create(screen_dc.0)?;
    let dib = DibSection::create(mem_dc.0, dst_w, dst_h)?;
    let _selected = SelectedObject::select(mem_dc.0, dib.bitmap)?;

    let rop = SRCCOPY | CAPTUREBLT;
    let ok = if dst_w == src_w && dst_h == src_h {
        // SAFETY: Source and destination DCs and DIB bounds were validated above.
        unsafe {
            BitBlt(
                mem_dc.0,
                0,
                0,
                dst_w as i32,
                dst_h as i32,
                screen_dc.0,
                rc.left,
                rc.top,
                rop,
            ) != 0
        }
    } else {
        let stretch_blt = stretch_blt_fn()?;
        // SAFETY: `mem_dc` is a live memory DC.
        let _prev = unsafe { SetStretchBltMode(mem_dc.0, HALFTONE) };
        // SAFETY: Source and destination DCs and validated positive dimensions match `StretchBlt`.
        unsafe {
            stretch_blt(
                mem_dc.0,
                0,
                0,
                dst_w as i32,
                dst_h as i32,
                screen_dc.0,
                rc.left,
                rc.top,
                src_w_i32,
                src_h_i32,
                rop,
            ) != 0
        }
    };
    if !ok {
        return None;
    }
    // SAFETY: Flushes pending GDI writes before reading the DIB backing memory.
    let _flushed = unsafe { GdiFlush() };
    Some(Pixels::from_rgba(
        dst_w,
        dst_h,
        bgra_to_opaque_rgba(dib.as_bytes()),
    ))
}

fn capture_window_thumbnail(hwnd_id: u32, max_size: u32) -> Option<Pixels> {
    let hwnd = find_window(hwnd_id)?;
    // SAFETY: Plain validity, visibility, and minimized-state queries on a live `HWND`.
    let eligible =
        unsafe { IsWindow(hwnd) != 0 && IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 };
    if !eligible || is_window_cloaked(hwnd) {
        return None;
    }
    let mut rc = RECT::default();
    // SAFETY: `rc` is a valid writable `RECT` out-pointer.
    if unsafe { GetWindowRect(hwnd, &mut rc) } == 0 {
        return None;
    }
    let [src_w, src_h] = rect_dimensions(rc.left, rc.top, rc.right, rc.bottom);
    let [dst_w, dst_h] = thumbnail_dimensions(src_w, src_h, max_size)?;
    if u64::from(src_w).checked_mul(u64::from(src_h))? > MAX_PRINT_WINDOW_PIXELS {
        return None;
    }
    let print_window = print_window_fn()?;
    let mem_dc = MemDc::create(ptr::null_mut())?;
    let dib = DibSection::create(mem_dc.0, src_w, src_h)?;
    let _selected = SelectedObject::select(mem_dc.0, dib.bitmap)?;

    // SAFETY: `mem_dc` owns a valid `src_w` x `src_h` selected DIB; `PrintWindow` rejects invalid
    // or protected windows cleanly by returning 0.
    let ok = unsafe {
        print_window(hwnd, mem_dc.0, PW_RENDERFULLCONTENT) != 0
            || print_window(hwnd, mem_dc.0, 0) != 0
    };
    if !ok {
        return None;
    }
    // SAFETY: Flushes pending GDI writes before reading the DIB backing memory.
    let _flushed = unsafe { GdiFlush() };
    let rgba = downscale_bgra_to_opaque_rgba(dib.as_bytes(), src_w, src_h, dst_w, dst_h)?;
    Some(Pixels::from_rgba(dst_w, dst_h, rgba))
}

fn capture_thumbnail(source_id: &str, max_size: u32) -> Option<Pixels> {
    if max_size == 0 {
        return None;
    }
    let parsed = parse_source_id(source_id)?;
    match parsed {
        ParsedSourceId::DisplayDevice(_) | ParsedSourceId::DisplayHandle(_) => {
            capture_display_thumbnail(&parsed, max_size)
        }
        ParsedSourceId::Window(hwnd_id) => capture_window_thumbnail(hwnd_id, max_size),
    }
}

pub(in crate::screen) fn thumbnail(source_id: &str, max_size: u32, callback: ThumbnailCallback) {
    let owned_id = source_id.to_owned();
    let slot = std::sync::Arc::new(std::sync::Mutex::new(Some(callback)));
    let worker_slot = std::sync::Arc::clone(&slot);
    let spawned = std::thread::Builder::new()
        .name("rune-screen-thumb".into())
        .spawn(move || {
            let pixels = capture_thumbnail(&owned_id, max_size);
            if let Some(cb) = crate::lock::lock(&worker_slot).take() {
                cb(pixels);
            }
        });
    if spawned.is_err()
        && let Some(cb) = crate::lock::lock(&slot).take()
    {
        cb(None);
    }
}
