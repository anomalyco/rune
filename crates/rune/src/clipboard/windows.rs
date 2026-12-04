//! Windows multi-MIME clipboard helpers (pure format mapping + UTF-16/`CF_HDROP` codecs) and
//! Win32 atomic multi-format write, format enumeration, and typed reads.

use std::path::PathBuf;

use super::offer::{MIME_HTML, MIME_PNG, MIME_RTF, MIME_TEXT_PLAIN, MIME_TEXT_UTF8, MIME_URI_LIST};

/// Standard Windows clipboard format IDs (`WinUser.h`).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) const CF_UNICODETEXT: u32 = 13;
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) const CF_HDROP: u32 = 15;
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) const CF_DIBV5: u32 = 17;

/// Mapping of a MIME type onto its canonical Windows clipboard format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WinFormatKind<'a> {
    UnicodeText,
    HtmlFormat,
    Rtf,
    Png,
    HDrop,
    Registered(&'a str),
}

/// Maps a MIME type to its Windows clipboard format representation.
pub(crate) fn mime_to_win_format(mime: &str) -> WinFormatKind<'_> {
    if mime.eq_ignore_ascii_case(MIME_TEXT_UTF8) || mime.eq_ignore_ascii_case(MIME_TEXT_PLAIN) {
        WinFormatKind::UnicodeText
    } else if mime.eq_ignore_ascii_case(MIME_HTML) {
        WinFormatKind::HtmlFormat
    } else if mime.eq_ignore_ascii_case(MIME_RTF) || mime.eq_ignore_ascii_case("application/rtf") {
        WinFormatKind::Rtf
    } else if mime.eq_ignore_ascii_case(MIME_PNG) {
        WinFormatKind::Png
    } else if mime.eq_ignore_ascii_case(MIME_URI_LIST) {
        WinFormatKind::HDrop
    } else {
        WinFormatKind::Registered(mime)
    }
}

/// Maps a registered Windows clipboard format name back to its canonical MIME type (passing
/// custom MIME names registered verbatim through unchanged).
pub(crate) fn win_format_name_to_mime(name: &str) -> String {
    if name == "HTML Format" {
        MIME_HTML.to_owned()
    } else if name == "Rich Text Format" {
        MIME_RTF.to_owned()
    } else if name == "PNG" {
        MIME_PNG.to_owned()
    } else {
        name.to_owned()
    }
}

/// Encodes a UTF-8 string as NUL-terminated UTF-16LE bytes for `CF_UNICODETEXT`.
pub(crate) fn encode_utf16_nul(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity((text.len() + 1) * 2);
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// Decodes NUL-terminated UTF-16LE bytes (`CF_UNICODETEXT`) into a UTF-8 string.
pub(crate) fn decode_utf16_nul(raw: &[u8]) -> Option<String> {
    let units: Vec<u16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .take_while(|&u| u != 0)
        .collect();
    Some(String::from_utf16_lossy(&units))
}

/// Packs absolute paths into a Win32 `CF_HDROP` (`DROPFILES` header + double-NUL UTF-16LE list).
pub(crate) fn pack_hdrop(paths: &[PathBuf]) -> Option<Vec<u8>> {
    const DROPFILES_HEADER: usize = 20;
    let mut body = Vec::new();
    let mut count = 0usize;
    for path in paths {
        let Some(s) = path.to_str() else { continue };
        if s.is_empty() || s.contains('\0') {
            continue;
        }
        for unit in s.encode_utf16() {
            body.extend_from_slice(&unit.to_le_bytes());
        }
        body.extend_from_slice(&0u16.to_le_bytes());
        count += 1;
    }
    if count == 0 {
        return None;
    }
    body.extend_from_slice(&0u16.to_le_bytes());
    let mut out = Vec::with_capacity(DROPFILES_HEADER + body.len());
    out.extend_from_slice(&(DROPFILES_HEADER as u32).to_le_bytes()); // pFiles
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.x
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.y
    out.extend_from_slice(&0u32.to_le_bytes()); // fNC
    out.extend_from_slice(&1u32.to_le_bytes()); // fWide = TRUE
    out.extend_from_slice(&body);
    Some(out)
}

/// Unpacks a Win32 `CF_HDROP` buffer (`fWide != 0` UTF-16LE or ANSI) into [`PathBuf`]s.
pub(crate) fn unpack_hdrop(raw: &[u8]) -> Vec<PathBuf> {
    if raw.len() < 20 {
        return Vec::new();
    }
    let offset = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize;
    let f_wide = u32::from_le_bytes([raw[16], raw[17], raw[18], raw[19]]) != 0;
    if offset >= raw.len() {
        return Vec::new();
    }
    let body = &raw[offset..];
    let mut out = Vec::new();
    if f_wide {
        let units: Vec<u16> = body.as_chunks::<2>().0.iter().map(|&c| u16::from_le_bytes(c)).collect();
        for slice in units.split(|&u| u == 0) {
            if slice.is_empty() {
                break;
            }
            out.push(PathBuf::from(String::from_utf16_lossy(slice)));
        }
    } else {
        for slice in body.split(|&b| b == 0) {
            if slice.is_empty() {
                break;
            }
            out.push(PathBuf::from(String::from_utf8_lossy(slice).into_owned()));
        }
    }
    out
}

/// Packs straight-alpha sRGB RGBA8 into a bottom-up 32-bit `CF_DIBV5` (`BITMAPV5HEADER` + BGRA
/// pixels, `BI_BITFIELDS`, `LCS_sRGB`) so legacy Windows apps (Paint, Word) paste it cleanly
/// alongside the registered `"PNG"` format.
pub(crate) fn pack_dibv5(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    const HEADER: usize = 124;
    const BI_BITFIELDS: u32 = 3;
    const LCS_SRGB: u32 = 0x7352_4742;
    const LCS_GM_IMAGES: u32 = 4;
    if width == 0 || height == 0 {
        return None;
    }
    let w_i32 = i32::try_from(width).ok()?;
    let h_i32 = i32::try_from(height).ok()?;
    let row_bytes = usize::try_from(width).ok()?.checked_mul(4)?;
    let pixel_bytes = row_bytes.checked_mul(usize::try_from(height).ok()?)?;
    if rgba.len() != pixel_bytes {
        return None;
    }
    let size_image = u32::try_from(pixel_bytes).ok()?;
    let total = HEADER.checked_add(pixel_bytes)?;
    let mut out = vec![0u8; total];
    out[0..4].copy_from_slice(&(HEADER as u32).to_le_bytes());
    out[4..8].copy_from_slice(&w_i32.to_le_bytes());
    out[8..12].copy_from_slice(&h_i32.to_le_bytes());
    out[12..14].copy_from_slice(&1u16.to_le_bytes());
    out[14..16].copy_from_slice(&32u16.to_le_bytes());
    out[16..20].copy_from_slice(&BI_BITFIELDS.to_le_bytes());
    out[20..24].copy_from_slice(&size_image.to_le_bytes());
    out[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes());
    out[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes());
    out[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
    out[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes());
    out[56..60].copy_from_slice(&LCS_SRGB.to_le_bytes());
    out[108..112].copy_from_slice(&LCS_GM_IMAGES.to_le_bytes());
    for y in 0..height as usize {
        let src_row = &rgba[(height as usize - 1 - y) * row_bytes..][..row_bytes];
        let dst_row = &mut out[HEADER + y * row_bytes..][..row_bytes];
        for (src, dst) in src_row.as_chunks::<4>().0.iter().zip(dst_row.as_chunks_mut::<4>().0.iter_mut()) {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = src[3];
        }
    }
    Some(out)
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
pub(super) mod win32 {
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{GlobalFree, HGLOBAL};
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
        GetClipboardFormatNameW, IsClipboardFormatAvailable,
        OpenClipboard as Win32OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
    };

    use super::{
        CF_DIBV5, CF_HDROP, CF_UNICODETEXT, WinFormatKind, decode_utf16_nul, encode_utf16_nul,
        mime_to_win_format, pack_dibv5, pack_hdrop, unpack_hdrop, win_format_name_to_mime,
    };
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

    fn open_clipboard_retry() -> bool {
        for _ in 0..5 {
            // SAFETY: null HWND opens the clipboard for the current task.
            if unsafe { Win32OpenClipboard(core::ptr::null_mut()) } != 0 {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    /// The clipboard, opened for this task and closed when dropped, so every early return below
    /// releases it instead of repeating `CloseClipboard`.
    struct OpenClipboard;

    impl OpenClipboard {
        /// Opens the clipboard, retrying while another process holds it.
        fn acquire() -> Option<Self> {
            open_clipboard_retry().then_some(Self)
        }
    }

    impl Drop for OpenClipboard {
        fn drop(&mut self) {
            // SAFETY: this guard only exists when its own `acquire` opened the clipboard on this
            // thread, and it closes it exactly once.
            unsafe { let _ = CloseClipboard(); }
        }
    }

    /// Global-memory handles allocated for one clipboard write: whatever is still here when the
    /// guard drops was never accepted by Windows, so it is freed then.
    struct Handles(Vec<(u32, HGLOBAL)>);

    impl Handles {
        fn new() -> Self {
            Self(Vec::new())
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

    /// Writes every MIME format in `offer` in one atomic Windows clipboard transaction.
    ///
    /// Allocates every `HGLOBAL` before calling `EmptyClipboard` so an allocation or encoding
    /// failure leaves the existing clipboard contents untouched.
    pub(in crate::clipboard) fn write_offer(
        offer: &ClipboardOffer,
        exclude_from_monitoring: bool,
    ) -> Result<(), String> {
        let mut prepared: Vec<(u32, Vec<u8>)> = Vec::new();
        let mut has_text = false;

        for mime in offer.formats() {
            let Some(bytes) = offer.resolve(mime) else { continue };
            match mime_to_win_format(mime) {
                WinFormatKind::UnicodeText => {
                    if !has_text && let Ok(text) = std::str::from_utf8(&bytes) {
                        prepared.push((CF_UNICODETEXT, encode_utf16_nul(text)));
                        has_text = true;
                    }
                }
                WinFormatKind::HtmlFormat => {
                    if let Ok(html_str) = std::str::from_utf8(&bytes) {
                        let fmt = register_format("HTML Format");
                        if fmt != 0 {
                            let mut cf = html::pack_cf_html(html_str).into_bytes();
                            cf.push(0);
                            prepared.push((fmt, cf));
                        }
                    }
                }
                WinFormatKind::Rtf => {
                    let fmt = register_format("Rich Text Format");
                    if fmt != 0 && !bytes.is_empty() {
                        prepared.push((fmt, bytes));
                    }
                }
                WinFormatKind::Png => {
                    let png_fmt = register_format("PNG");
                    if png_fmt != 0 && !bytes.is_empty() {
                        prepared.push((png_fmt, bytes.clone()));
                    }
                    if let Ok(rgba) = crate::image::png_rgba8(&bytes)
                        && let Some(dib) = pack_dibv5(rgba.width(), rgba.height(), &rgba.into_raw())
                    {
                        prepared.push((CF_DIBV5, dib));
                    }
                }
                WinFormatKind::HDrop => {
                    let paths = parse_uri_list_paths(&bytes);
                    if let Some(hdrop) = pack_hdrop(&paths) {
                        prepared.push((CF_HDROP, hdrop));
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

        if prepared.is_empty() {
            return Err("clipboard offer contained no writable formats".into());
        }

        if exclude_from_monitoring {
            for hint in ["ExcludeClipboardContentFromMonitorProcessing", "CanIncludeInClipboardHistory"] {
                let fmt = register_format(hint);
                if fmt != 0 {
                    prepared.push((fmt, 0u32.to_le_bytes().to_vec()));
                }
            }
        }

        let mut handles = Handles::new();
        for (fmt, bytes) in prepared {
            handles.push(fmt, &bytes)?;
        }

        let Some(_clipboard) = OpenClipboard::acquire() else {
            return Err("OpenClipboard failed".into());
        };

        // SAFETY: clipboard is open; `EmptyClipboard` clears it and `hand_over` gives each handle
        // to `SetClipboardData`, which owns the ones it accepts.
        let written = unsafe {
            if EmptyClipboard() == 0 {
                return Err("EmptyClipboard failed".into());
            }
            handles.hand_over()
        };
        if written > 0 {
            Ok(())
        } else {
            Err("SetClipboardData failed for every format".into())
        }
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
        let Some(_clipboard) = OpenClipboard::acquire() else {
            return None;
        };
        match mime_to_win_format(mime) {
            WinFormatKind::UnicodeText => read_format_bytes(CF_UNICODETEXT, MAX_FORMAT_BYTES)
                .and_then(|b| decode_utf16_nul(&b))
                .map(String::into_bytes)
                .or_else(|| read_format_bytes(register_format(mime), MAX_FORMAT_BYTES)),
            WinFormatKind::HtmlFormat => read_format_bytes(register_format("HTML Format"), html::MAX_RICH_BYTES * 2)
                .and_then(|b| html::unpack_cf_html(&b))
                .map(String::into_bytes)
                .or_else(|| read_format_bytes(register_format(mime), MAX_FORMAT_BYTES)),
            WinFormatKind::Rtf => read_format_bytes(register_format("Rich Text Format"), MAX_FORMAT_BYTES)
                .or_else(|| read_format_bytes(register_format(mime), MAX_FORMAT_BYTES)),
            WinFormatKind::Png => read_format_bytes(register_format("PNG"), MAX_FORMAT_BYTES)
                .or_else(|| read_format_bytes(register_format(mime), MAX_FORMAT_BYTES)),
            WinFormatKind::HDrop => read_format_bytes(register_format(MIME_URI_LIST), MAX_FORMAT_BYTES).or_else(|| {
                read_format_bytes(CF_HDROP, MAX_FORMAT_BYTES).map(|b| uri_list_from_paths(&unpack_hdrop(&b)))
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
        let png_fmt = register_format("PNG");
        let mut handles = Handles::new();
        handles.push(png_fmt, png)?;
        handles.push(CF_DIBV5, &dib)?;

        let Some(_clipboard) = OpenClipboard::acquire() else {
            return Err("OpenClipboard failed".into());
        };
        // SAFETY: clipboard is open; `EmptyClipboard` clears it and `hand_over` gives each handle
        // to `SetClipboardData`, which owns the ones it accepts.
        let written = unsafe {
            if EmptyClipboard() == 0 {
                return Err("EmptyClipboard failed".into());
            }
            handles.hand_over()
        };
        if written > 0 {
            Ok(())
        } else {
            Err("SetClipboardData failed for clipboard image".into())
        }
    }

    /// Reads Windows `CF_HTML` (`HTML Format`) directly so `-1` offsets and
    /// `<!--StartFragment-->` markers from other apps work instead of failing `clipboard-win`'s
    /// unsigned offset parser.
    pub(in crate::clipboard) fn read_html() -> Option<String> {
        let format = register_format("HTML Format");
        // SAFETY: `IsClipboardFormatAvailable` takes only a format integer and needs no open clipboard.
        if format == 0 || unsafe { IsClipboardFormatAvailable(format) } == 0 {
            return None;
        }
        let Some(_clipboard) = OpenClipboard::acquire() else {
            return None;
        };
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
}
