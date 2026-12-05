//! Plain-text (`CF_UNICODETEXT`) inspection and bounded extraction for Win32 OLE drag targets.
#![allow(unsafe_code)]

use windows::Win32::Foundation::S_OK;
use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{CF_UNICODETEXT, ReleaseStgMedium};
use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

/// Hard upper bound on UTF-16LE bytes read from a single `CF_UNICODETEXT` drop (8 MiB, matching
/// up to 4 MiB of BMP UTF-16 code units).
const MAX_TEXT_DROP_WIDE_BYTES: usize = 8 * 1024 * 1024;

fn unicode_text_format() -> FORMATETC {
    FORMATETC {
        cfFormat: CF_UNICODETEXT.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

/// Returns `true` when `data` advertises `CF_UNICODETEXT` over `TYMED_HGLOBAL`.
pub(super) fn has_text(data: &IDataObject) -> bool {
    let format = unicode_text_format();
    // Require exact `S_OK`: shell data objects (`SHCreateDataObject` / `CIDLDataObj`) return
    // `S_FALSE` (which still satisfies `HRESULT::is_ok()`) when a format is absent.
    // SAFETY: read-only COM format probe on the UI thread's live `IDataObject`.
    unsafe { data.QueryGetData(&format) == S_OK }
}

/// Reads and decodes a NUL-terminated UTF-16LE `CF_UNICODETEXT` payload from `data`, returning
/// `None` when absent, empty, or larger than [`MAX_TEXT_DROP_WIDE_BYTES`].
pub(super) fn read_text(data: &IDataObject) -> Option<String> {
    let format = unicode_text_format();
    // SAFETY: `GetData` returns a COM-owned `STGMEDIUM`; we check `TYMED_HGLOBAL`, bound the read
    // by `GlobalSize` and `MAX_TEXT_DROP_WIDE_BYTES`, unlock if locked, and always release it.
    unsafe {
        let mut medium = data.GetData(&format).ok()?;
        let out = if medium.tymed == TYMED_HGLOBAL.0 as u32 {
            let h = medium.u.hGlobal.0;
            let size = GlobalSize(h);
            if (2..=MAX_TEXT_DROP_WIDE_BYTES).contains(&size) {
                let ptr = GlobalLock(h);
                let decoded = if ptr.is_null() {
                    None
                } else {
                    let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), size);
                    crate::clipboard::decode_utf16_nul(bytes)
                };
                if !ptr.is_null() {
                    GlobalUnlock(h);
                }
                decoded.filter(|s| !s.is_empty())
            } else {
                None
            }
        } else {
            None
        };
        ReleaseStgMedium(&mut medium);
        out
    }
}
