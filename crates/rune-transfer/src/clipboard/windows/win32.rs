//! Win32 clipboard access (`OpenClipboard` / `GetClipboardData` / `SetClipboardData`) for the
//! native Windows backend.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::time::Duration;

use windows_sys::Win32::Foundation::{GlobalFree, HGLOBAL, HWND};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
    GetClipboardFormatNameW, IsClipboardFormatAvailable, OpenClipboard as Win32OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows_sys::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE};
use zeroize::Zeroizing;

use super::{
    CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT, WIN_FORMAT_HTML, WIN_FORMAT_PNG, WIN_FORMAT_RTF,
    WIN_FORMAT_URL_A, WIN_FORMAT_URL_W, WinFormatKind, decode_url_a, decode_url_w,
    decode_utf16_nul, dib_allows_fallback, encode_cf_html, encode_url_a, encode_url_w,
    encode_utf16_nul, mime_to_win_format, pack_dibv5, pack_hdrop, unpack_dib, unpack_legacy_dib,
    win_format_name_to_mime,
};
use crate::clipboard::{ClipboardImage, MAX_IMAGE_BYTES};
use crate::clipboard::html;
use crate::clipboard::offer::{
    ClipboardOffer, MAX_FORMAT_BYTES, MIME_TEXT_UTF8, MIME_URI_LIST, normalize_offered_types,
    parse_uri_list_paths, uri_list_from_paths,
};

fn register_format(name: &str) -> u32 {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is NUL-terminated UTF-16.
    unsafe { RegisterClipboardFormatW(wide.as_ptr()) }
}

/// Built-in NUL-terminated UTF-16 `"STATIC"` class name for short-lived message-only clipboard
/// owner windows.
static OWNER_CLASS: [u16; 7] = [
    b'S' as u16,
    b'T' as u16,
    b'A' as u16,
    b'T' as u16,
    b'I' as u16,
    b'C' as u16,
    0,
];

const OPEN_RETRIES: usize = 5;

fn create_owner_window() -> Option<HWND> {
    // SAFETY: `OWNER_CLASS` is a NUL-terminated UTF-16 built-in Win32 class name (`"STATIC"`),
    // `GetModuleHandleW(null)` returns the current process's `HMODULE`, and `HWND_MESSAGE`
    // creates a hidden message-only window owned by the calling thread.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            OWNER_CLASS.as_ptr(),
            core::ptr::null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            core::ptr::null_mut(),
            GetModuleHandleW(core::ptr::null()),
            core::ptr::null(),
        )
    };
    (!hwnd.is_null()).then_some(hwnd)
}

fn open_clipboard_retry(hwnd: HWND, attempts: usize) -> bool {
    for attempt in 0..attempts {
        // SAFETY: `hwnd` is a live message-only window created on this thread for this clipboard
        // transaction so `EmptyClipboard` assigns it as the clipboard owner.
        if unsafe { Win32OpenClipboard(hwnd) } != 0 {
            return true;
        }
        if attempt + 1 < attempts {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    false
}

/// The clipboard, opened on a short-lived message-only owner window for this thread and closed
/// when dropped, so every early return releases the clipboard and destroys the window cleanly.
///
/// Holding a raw `HWND` keeps this guard `!Send` and `!Sync`, matching Win32 thread affinity.
struct OpenClipboard {
    hwnd: HWND,
}

impl OpenClipboard {
    /// Opens the clipboard, retrying while another process holds it.
    fn acquire() -> Option<Self> {
        Self::acquire_with_retries(OPEN_RETRIES)
    }

    fn acquire_with_retries(attempts: usize) -> Option<Self> {
        let hwnd = create_owner_window()?;
        if open_clipboard_retry(hwnd, attempts) {
            Some(Self { hwnd })
        } else {
            // SAFETY: `hwnd` was created on this thread by `create_owner_window` and
            // `OpenClipboard` failed, so we destroy it immediately without calling
            // `CloseClipboard`.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            None
        }
    }

    #[cfg(test)]
    fn hwnd(&self) -> HWND {
        self.hwnd
    }
}

impl Drop for OpenClipboard {
    fn drop(&mut self) {
        // SAFETY: this guard only exists when its own `acquire_with_retries` created `self.hwnd`
        // and opened the clipboard on this thread. `CloseClipboard` runs first to commit eager
        // `HGLOBAL` handles, synthesize companion formats, and advance the sequence number;
        // `DestroyWindow` runs second so the temporary owner disowns the clipboard cleanly and
        // parked `"rune-clipboard"` worker threads never deadlock future `EmptyClipboard()`
        // `WM_DESTROYCLIPBOARD` sends.
        unsafe {
            let _ = CloseClipboard();
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// Global-memory handles allocated for one clipboard write: whatever is still here when the
/// guard drops was never accepted by Windows, so it is freed then.
struct Handles(Vec<(u32, HGLOBAL)>);

impl Handles {
    fn new() -> Self {
        Self(Vec::new())
    }

    fn len(&self) -> usize {
        self.0.len()
    }

    /// Allocates `bytes` for clipboard format `fmt`, freeing earlier handles if it fails.
    fn push(&mut self, fmt: u32, bytes: &[u8]) -> Result<(), String> {
        let handle = alloc_global(bytes)?;
        self.0.push((fmt, handle));
        Ok(())
    }

    /// Hands every handle to `SetClipboardData`, which owns the ones it accepts, and frees
    /// the rejected ones. Returns how many formats Windows took.
    ///
    /// Format `0` (a name Windows refused to register) is never offered.
    fn hand_over(mut self) -> usize {
        let mut accepted = 0;
        for (fmt, handle) in self.0.drain(..) {
            if fmt == 0 {
                // SAFETY: `handle` was allocated by `alloc_global` and never handed to Windows.
                unsafe { let _ = GlobalFree(handle); }
                continue;
            }
            // SAFETY: the clipboard is open and `handle` was allocated by `alloc_global`;
            // `SetClipboardData` owns it when it returns non-null.
            if unsafe { SetClipboardData(fmt, handle) }.is_null() {
                // SAFETY: Windows did not take the handle, so it is still ours to free.
                unsafe { let _ = GlobalFree(handle); }
            } else {
                accepted += 1;
            }
        }
        accepted
    }
}

impl Drop for Handles {
    fn drop(&mut self) {
        for (_, handle) in self.0.drain(..) {
            // SAFETY: a handle still held here was never handed to Windows.
            unsafe { let _ = GlobalFree(handle); }
        }
    }
}

fn alloc_global(bytes: &[u8]) -> Result<HGLOBAL, String> {
    if bytes.is_empty() {
        return Err("empty clipboard buffer".into());
    }
    // SAFETY: allocates movable global memory, copies `bytes` into the locked pointer, and
    // unlocks before handing ownership of the HGLOBAL to the caller.
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
        if h.is_null() {
            return Err("GlobalAlloc failed for clipboard data".into());
        }
        let ptr = GlobalLock(h) as *mut u8;
        if ptr.is_null() {
            let _ = GlobalFree(h);
            return Err("GlobalLock failed for clipboard data".into());
        }
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        let _ = GlobalUnlock(h);
        Ok(h)
    }
}

fn read_format_bytes(fmt: u32, max_bytes: usize) -> Option<Vec<u8>> {
    if fmt == 0 {
        return None;
    }
    // SAFETY: caller holds the clipboard open; handle is locked with `GlobalLock` and unlocked
    // before returning.
    unsafe {
        if IsClipboardFormatAvailable(fmt) == 0 {
            return None;
        }
        let handle = GetClipboardData(fmt);
        if handle.is_null() {
            return None;
        }
        let size = GlobalSize(handle);
        if size == 0 || size > max_bytes {
            return None;
        }
        let ptr = GlobalLock(handle) as *const u8;
        if ptr.is_null() {
            return None;
        }
        let bytes = core::slice::from_raw_parts(ptr, size).to_vec();
        let _ = GlobalUnlock(handle);
        Some(bytes)
    }
}

fn push_monitoring_exclusions(handles: &mut Handles) -> Result<(), String> {
    for hint in [
        "ExcludeClipboardContentFromMonitorProcessing",
        "CanIncludeInClipboardHistory",
    ] {
        let fmt = register_format(hint);
        if fmt == 0 {
            return Err(format!("RegisterClipboardFormatW failed for {hint}"));
        }
        handles.push(fmt, &0u32.to_le_bytes())?;
    }
    Ok(())
}

/// Validates and encodes UTF-16 text for a secret clipboard write so `read_text()` can always
/// read back the exact same string for secret auto-wipe verification.
fn encode_secret_utf16(text: &str) -> Result<Vec<u8>, String> {
    if text.contains('\0') {
        return Err("secret clipboard text cannot contain NUL".into());
    }
    let encoded = encode_utf16_nul(text);
    if encoded.len() > MAX_FORMAT_BYTES {
        return Err("secret clipboard text exceeds maximum clipboard size".into());
    }
    Ok(encoded)
}

fn commit_handles(handles: Handles, require_all: bool, empty_err: &str) -> Result<(), String> {
    let expected = handles.len();
    let Some(_clipboard) = OpenClipboard::acquire() else {
        return Err("OpenClipboard failed".into());
    };
    // SAFETY: `_clipboard` holds the clipboard open on a live thread-owned `HWND_MESSAGE` window;
    // `EmptyClipboard` clears it and assigns that window as owner before `hand_over` gives each
    // eager `HGLOBAL` to `SetClipboardData`, which owns the ones it accepts. When `require_all` is
    // set (secret writes), any partial failure empties the clipboard before returning so an
    // unprotected secret or marker-only clipboard is never left behind.
    let written = unsafe {
        if EmptyClipboard() == 0 {
            return Err("EmptyClipboard failed".into());
        }
        let accepted = handles.hand_over();
        if require_all && accepted != expected {
            let _ = EmptyClipboard();
            return Err(empty_err.into());
        }
        accepted
    };
    if written > 0 {
        Ok(())
    } else {
        Err(empty_err.into())
    }
}

/// Replaces the clipboard with plain UTF-16 text (`CF_UNICODETEXT`), optionally attaching
/// Windows clipboard-monitor and clipboard-history exclusion markers (`DWORD 0`) when
/// `exclude_from_monitoring` is true. Fails closed on secret writes: requires valid UTF-16
/// round-trip bounds, successful marker registration, and every format accepted by
/// `SetClipboardData`, emptying the clipboard if any handle is rejected.
pub(in crate::clipboard) fn write_text(
    text: &str,
    exclude_from_monitoring: bool,
) -> Result<(), String> {
    let encoded = if exclude_from_monitoring {
        encode_secret_utf16(text)?
    } else {
        encode_utf16_nul(text)
    };
    let mut handles = Handles::new();
    handles.push(CF_UNICODETEXT, &encoded)?;
    if exclude_from_monitoring {
        push_monitoring_exclusions(&mut handles)?;
    }
    commit_handles(handles, exclude_from_monitoring, "SetClipboardData failed for text")
}

/// Writes Windows `CF_HTML` (`HTML Format`) alongside `CF_UNICODETEXT` in one atomic clipboard
/// transaction.
pub(in crate::clipboard) fn write_html(html: &str, text: &str) -> Result<(), String> {
    let mut handles = Handles::new();
    if let Some(cf) = encode_cf_html(html.as_bytes()) {
        let fmt = register_format(WIN_FORMAT_HTML);
        if fmt != 0 {
            handles.push(fmt, &cf)?;
        }
    }
    handles.push(CF_UNICODETEXT, &encode_utf16_nul(text))?;
    commit_handles(handles, false, "SetClipboardData failed for HTML")
}

/// Writes a `CF_HDROP` file list in one atomic clipboard transaction.
pub(in crate::clipboard) fn write_files(files: &[PathBuf]) -> Result<(), String> {
    let hdrop =
        pack_hdrop(files).ok_or_else(|| "clipboard file list is empty or invalid".to_string())?;
    let mut handles = Handles::new();
    handles.push(CF_HDROP, &hdrop)?;
    commit_handles(handles, false, "SetClipboardData failed for file list")
}

/// Empties the Windows clipboard via `EmptyClipboard`.
pub(in crate::clipboard) fn clear() -> Result<(), String> {
    let Some(_clipboard) = OpenClipboard::acquire() else {
        return Err("OpenClipboard failed".into());
    };
    // SAFETY: clipboard is open for this thread.
    if unsafe { EmptyClipboard() } != 0 {
        Ok(())
    } else {
        Err("EmptyClipboard failed".into())
    }
}

/// Reads plain UTF-16 text (`CF_UNICODETEXT`) from the Windows clipboard.
pub(in crate::clipboard) fn read_text() -> Option<Zeroizing<String>> {
    // SAFETY: `IsClipboardFormatAvailable` takes only a format integer and needs no open clipboard.
    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) } == 0 {
        return None;
    }
    let _clipboard = OpenClipboard::acquire()?;
    let raw = read_format_bytes(CF_UNICODETEXT, MAX_FORMAT_BYTES)?;
    decode_utf16_nul(&raw).map(Zeroizing::new)
}

/// Reads `CF_HDROP` paths via `DragQueryFileW` while the caller holds the clipboard open,
/// preserving exact Windows UTF-16 filenames (including unpaired surrogates) and delegating
/// legacy ANSI `DROPFILES` code-page decoding to Win32.
unsafe fn read_files_locked() -> Vec<PathBuf> {
    const MAX_FILES: u32 = 65_536;
    const MAX_PATH_CHARS: u32 = 32_768;
    // SAFETY: caller holds the clipboard open; `GetClipboardData(CF_HDROP)` returns a
    // clipboard-owned `HDROP` handle valid until `CloseClipboard` (never passed to `DragFinish`).
    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP) == 0 {
            return Vec::new();
        }
        let handle: HDROP = GetClipboardData(CF_HDROP);
        if handle.is_null() {
            return Vec::new();
        }
        let count = DragQueryFileW(handle, u32::MAX, core::ptr::null_mut(), 0);
        if count == 0 {
            return Vec::new();
        }
        let count = count.min(MAX_FILES);
        let mut out = Vec::with_capacity(count as usize);
        let mut buf = Vec::<u16>::new();
        for idx in 0..count {
            let chars = DragQueryFileW(handle, idx, core::ptr::null_mut(), 0);
            if chars == 0 || chars > MAX_PATH_CHARS {
                continue;
            }
            let cap = chars.saturating_add(1);
            buf.resize(cap as usize, 0);
            let written = DragQueryFileW(handle, idx, buf.as_mut_ptr(), cap);
            if written > 0 {
                let used = (written as usize).min(buf.len());
                out.push(PathBuf::from(OsString::from_wide(&buf[..used])));
            }
        }
        out
    }
}

/// Reads a `CF_HDROP` file list from the Windows clipboard via `DragQueryFileW`.
pub(in crate::clipboard) fn read_files() -> Vec<PathBuf> {
    // SAFETY: `IsClipboardFormatAvailable` takes only a format integer and needs no open clipboard.
    if unsafe { IsClipboardFormatAvailable(CF_HDROP) } == 0 {
        return Vec::new();
    }
    let Some(_clipboard) = OpenClipboard::acquire() else {
        return Vec::new();
    };
    // SAFETY: `_clipboard` holds the clipboard open for the duration of this call.
    unsafe { read_files_locked() }
}

/// Writes every MIME format in `offer` in one atomic Windows clipboard transaction.
///
/// Allocates every `HGLOBAL` before calling `EmptyClipboard` so an allocation or encoding
/// failure leaves the existing clipboard contents untouched.
pub(in crate::clipboard) fn write_offer(
    offer: &ClipboardOffer,
    exclude_from_monitoring: bool,
) -> Result<(), String> {
    let formats = offer.formats();
    let mut prepared: Vec<(u32, Vec<u8>)> =
        Vec::with_capacity(formats.len() + usize::from(exclude_from_monitoring) * 2);
    let mut has_text = false;
    let mut has_html = false;
    let mut has_rtf = false;
    let mut has_url = false;
    let mut fallback_url: Option<String> = None;

    for mime in formats {
        let Some(bytes) = offer.resolve(mime) else { continue };
        match mime_to_win_format(mime) {
            WinFormatKind::UnicodeText => {
                if !has_text && let Ok(text) = std::str::from_utf8(&bytes) {
                    let encoded = if exclude_from_monitoring {
                        encode_secret_utf16(text)?
                    } else {
                        encode_utf16_nul(text)
                    };
                    prepared.push((CF_UNICODETEXT, encoded));
                    has_text = true;
                }
            }
            WinFormatKind::HtmlFormat => {
                if !has_html && let Some(cf) = encode_cf_html(&bytes) {
                    let fmt = register_format(WIN_FORMAT_HTML);
                    if fmt != 0 {
                        prepared.push((fmt, cf));
                        has_html = true;
                    }
                }
            }
            WinFormatKind::Rtf => {
                if !has_rtf && !bytes.is_empty() {
                    let fmt = register_format(WIN_FORMAT_RTF);
                    if fmt != 0 {
                        prepared.push((fmt, bytes));
                        has_rtf = true;
                    }
                }
            }
            WinFormatKind::Png => {
                let png_fmt = register_format(WIN_FORMAT_PNG);
                if png_fmt != 0 && !bytes.is_empty() {
                    prepared.push((png_fmt, bytes.clone()));
                }
                #[cfg(feature = "png")]
                if let Ok(rgba) = rune_image::png_rgba8(&bytes)
                    && let Some(dib) = pack_dibv5(rgba.width(), rgba.height(), &rgba.into_raw())
                {
                    prepared.push((CF_DIBV5, dib));
                }
            }
            WinFormatKind::HDrop => {
                let paths = parse_uri_list_paths(&bytes);
                if let Some(hdrop) = pack_hdrop(&paths) {
                    prepared.push((CF_HDROP, hdrop));
                } else if !has_url
                    && let Some(url) = crate::clipboard::uri_list::parse_first_url(&bytes)
                {
                    if let Some(wide_url) = encode_url_w(&url) {
                        let fmt_w = register_format(WIN_FORMAT_URL_W);
                        if fmt_w != 0 {
                            prepared.push((fmt_w, wide_url));
                            has_url = true;
                        }
                    }
                    if let Some(ansi_url) = encode_url_a(&url) {
                        let fmt_a = register_format(WIN_FORMAT_URL_A);
                        if fmt_a != 0 {
                            prepared.push((fmt_a, ansi_url));
                            has_url = true;
                        }
                    }
                    if has_url {
                        fallback_url = Some(url);
                    }
                }
                let uri_fmt = register_format(MIME_URI_LIST);
                if uri_fmt != 0 && !bytes.is_empty() {
                    prepared.push((uri_fmt, bytes));
                }
            }
            WinFormatKind::Registered(name) => {
                let fmt = register_format(name);
                if fmt != 0 && !bytes.is_empty() {
                    prepared.push((fmt, bytes));
                }
            }
        }
    }

    if !has_text && let Some(url) = &fallback_url {
        let encoded = if exclude_from_monitoring {
            encode_secret_utf16(url)?
        } else {
            encode_utf16_nul(url)
        };
        prepared.push((CF_UNICODETEXT, encoded));
    }

    if prepared.is_empty() {
        return Err("clipboard offer contained no writable formats".into());
    }

    let mut handles = Handles::new();
    for (fmt, bytes) in prepared {
        handles.push(fmt, &bytes)?;
    }
    if exclude_from_monitoring {
        push_monitoring_exclusions(&mut handles)?;
    }
    commit_handles(handles, exclude_from_monitoring, "SetClipboardData failed for every format")
}

/// Enumerates all clipboard formats currently offered on Windows, mapped to MIME names.
pub(in crate::clipboard) fn available_formats() -> Vec<String> {
    let Some(_clipboard) = OpenClipboard::acquire() else {
        return Vec::new();
    };
    let mut raw = Vec::new();
    let mut fmt = 0u32;
    let mut name_buf = [0u16; 256];
    // SAFETY: clipboard is open for enumeration; `name_buf` is valid for 256 UTF-16 units.
    unsafe {
        loop {
            fmt = EnumClipboardFormats(fmt);
            if fmt == 0 {
                break;
            }
            match fmt {
                CF_UNICODETEXT => raw.push(MIME_TEXT_UTF8.to_owned()),
                CF_HDROP => raw.push(MIME_URI_LIST.to_owned()),
                _ => {
                    let len = GetClipboardFormatNameW(fmt, name_buf.as_mut_ptr(), name_buf.len() as i32);
                    if len > 0 {
                        let name = String::from_utf16_lossy(&name_buf[..len as usize]);
                        raw.push(win_format_name_to_mime(&name));
                    }
                }
            }
        }
    }
    normalize_offered_types(raw)
}

/// Reads raw bytes for `mime` from the Windows clipboard, supporting standard and custom
/// `RegisterClipboardFormatW` formats.
pub(in crate::clipboard) fn read_format(mime: &str) -> Option<Vec<u8>> {
    let _clipboard = OpenClipboard::acquire()?;
    match mime_to_win_format(mime) {
        WinFormatKind::UnicodeText => read_format_bytes(CF_UNICODETEXT, MAX_FORMAT_BYTES)
            .and_then(|b| decode_utf16_nul(&b))
            .map(String::into_bytes)
            .or_else(|| read_format_bytes(register_format(mime), MAX_FORMAT_BYTES)),
        WinFormatKind::HtmlFormat => read_format_bytes(register_format(WIN_FORMAT_HTML), html::MAX_RICH_BYTES * 2)
            .and_then(|b| html::unpack_cf_html(&b))
            .map(String::into_bytes)
            .or_else(|| read_format_bytes(register_format(mime), MAX_FORMAT_BYTES)),
        WinFormatKind::Rtf => read_format_bytes(register_format(WIN_FORMAT_RTF), MAX_FORMAT_BYTES)
            .or_else(|| read_format_bytes(register_format(mime), MAX_FORMAT_BYTES)),
        WinFormatKind::Png => read_format_bytes(register_format(WIN_FORMAT_PNG), MAX_FORMAT_BYTES)
            .or_else(|| read_format_bytes(register_format(mime), MAX_FORMAT_BYTES)),
        WinFormatKind::HDrop => read_format_bytes(register_format(MIME_URI_LIST), MAX_FORMAT_BYTES)
            .or_else(|| {
                // SAFETY: `_clipboard` holds the clipboard open in `read_format`.
                let paths = unsafe { read_files_locked() };
                (!paths.is_empty()).then(|| uri_list_from_paths(&paths))
            })
            .or_else(|| {
                read_format_bytes(register_format(WIN_FORMAT_URL_W), MAX_FORMAT_BYTES)
                    .and_then(|b| decode_url_w(&b))
                    .or_else(|| {
                        read_format_bytes(register_format(WIN_FORMAT_URL_A), MAX_FORMAT_BYTES)
                            .and_then(|b| decode_url_a(&b))
                    })
                    .and_then(|url| crate::clipboard::uri_list::encode_url(&url))
            }),
        WinFormatKind::Registered(name) => read_format_bytes(register_format(name), MAX_FORMAT_BYTES),
    }
}

/// Writes registered `"PNG"` first and `CF_DIBV5` second in one clipboard transaction,
/// matching Chromium's `ClipboardWin::WriteBitmap`. Allocates both buffers before emptying
/// the clipboard so a failure never wipes what the user already had.
pub(in crate::clipboard) fn write_image(
    png: &[u8],
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Result<(), String> {
    let dib = pack_dibv5(width, height, rgba)
        .ok_or_else(|| "clipboard image exceeds DIB size limits".to_string())?;
    let png_fmt = register_format(WIN_FORMAT_PNG);
    let mut handles = Handles::new();
    handles.push(png_fmt, png)?;
    handles.push(CF_DIBV5, &dib)?;

    commit_handles(handles, false, "SetClipboardData failed for clipboard image")
}

/// Outcome of a direct Windows clipboard image read (`PNG`, `CF_DIBV5`, then `CF_DIB`).
pub(in crate::clipboard) enum ImageRead { Image(ClipboardImage), None }

/// 64 MP of 32-bit pixels (256 MiB) plus 4 MiB headroom for DIB header, palette, and ICC profile.
const MAX_DIB_BYTES: usize = 8 * MAX_IMAGE_BYTES + 4 * 1024 * 1024;

/// Reads registered `"PNG"` verbatim first, then `CF_DIBV5`, then `CF_DIB`, releasing the
/// clipboard lock before decoding pixels or encoding PNG. Works around `arboard` 3.7 + `image`
/// 0.25.10 skipping 12 extra mask bytes on packed V4/V5 `BI_BITFIELDS` headers.
pub(in crate::clipboard) fn read_image() -> ImageRead {
    let png_fmt = register_format(WIN_FORMAT_PNG);
    // SAFETY: `IsClipboardFormatAvailable` takes only a format integer and needs no open clipboard.
    let (has_png, has_dib) = unsafe {
        (
            png_fmt != 0 && IsClipboardFormatAvailable(png_fmt) != 0,
            IsClipboardFormatAvailable(CF_DIBV5) != 0 || IsClipboardFormatAvailable(CF_DIB) != 0,
        )
    };
    if !has_png && !has_dib { return ImageRead::None; }
    let dibv5 = {
        let Some(_clipboard) = OpenClipboard::acquire() else { return ImageRead::None; };
        if let Some(img) = read_format_bytes(png_fmt, MAX_IMAGE_BYTES).and_then(ClipboardImage::from_png) {
            return ImageRead::Image(img);
        }
        read_format_bytes(CF_DIBV5, MAX_DIB_BYTES)
    };
    if let Some(raw) = dibv5 {
        let decoded = unpack_dib(&raw)
            .or_else(|| dib_allows_fallback(&raw).then(|| unpack_legacy_dib(&raw)).flatten());
        if let Some((w, h, rgba)) = decoded {
            drop(raw);
            if let Some(img) = ClipboardImage::from_rgba(w, h, &rgba) { return ImageRead::Image(img); }
        }
    }
    if let Some(raw) = OpenClipboard::acquire().and_then(|_| read_format_bytes(CF_DIB, MAX_DIB_BYTES)) {
        let decoded = unpack_dib(&raw)
            .or_else(|| dib_allows_fallback(&raw).then(|| unpack_legacy_dib(&raw)).flatten());
        if let Some((w, h, rgba)) = decoded {
            drop(raw);
            if let Some(img) = ClipboardImage::from_rgba(w, h, &rgba) { return ImageRead::Image(img); }
        }
    }
    ImageRead::None
}

/// Reads Windows `CF_HTML` (`HTML Format`) directly so `-1` offsets and
/// `<!--StartFragment-->` markers from other apps work instead of failing `clipboard-win`'s
/// unsigned offset parser.
pub(in crate::clipboard) fn read_html() -> Option<String> {
    let format = register_format(WIN_FORMAT_HTML);
    // SAFETY: `IsClipboardFormatAvailable` takes only a format integer and needs no open clipboard.
    if format == 0 || unsafe { IsClipboardFormatAvailable(format) } == 0 {
        return None;
    }
    let _clipboard = OpenClipboard::acquire()?;
    // SAFETY: the clipboard is held open by the guard, and `ptr` is non-null and locked via
    // `GlobalLock` for `size` bytes.
    unsafe {
        let handle = GetClipboardData(format);
        if handle.is_null() {
            return None;
        }
        let size = GlobalSize(handle);
        let ptr = GlobalLock(handle) as *const u8;
        let out = (!ptr.is_null() && size > 0 && size <= html::MAX_RICH_BYTES * 2)
            .then(|| html::unpack_cf_html(core::slice::from_raw_parts(ptr, size)))
            .flatten();
        if !ptr.is_null() {
            let _ = GlobalUnlock(handle);
        }
        out
    }
}

/// Reads a non-file URL from Windows `UniformResourceLocatorW` (UTF-16LE), falling back to
/// `UniformResourceLocator` (ANSI/ASCII) when present.
pub(in crate::clipboard) fn read_url() -> Option<String> {
    let fmt_w = register_format(WIN_FORMAT_URL_W);
    let fmt_a = register_format(WIN_FORMAT_URL_A);
    // SAFETY: `IsClipboardFormatAvailable` takes only a format integer and needs no open clipboard.
    let (has_w, has_a) = unsafe {
        (
            fmt_w != 0 && IsClipboardFormatAvailable(fmt_w) != 0,
            fmt_a != 0 && IsClipboardFormatAvailable(fmt_a) != 0,
        )
    };
    if !has_w && !has_a {
        return None;
    }
    let _clipboard = OpenClipboard::acquire()?;
    if has_w
        && let Some(raw) = read_format_bytes(fmt_w, MAX_FORMAT_BYTES)
        && let Some(url) = decode_url_w(&raw)
    {
        return Some(url);
    }
    if has_a
        && let Some(raw) = read_format_bytes(fmt_a, MAX_FORMAT_BYTES)
        && let Some(url) = decode_url_a(&raw)
    {
        return Some(url);
    }
    None
}

#[cfg(test)]
#[path = "win32_tests.rs"]
mod tests;