//! Plain-text (`CF_UNICODETEXT`) inspection and bounded extraction for Win32 OLE drag targets.
#![allow(unsafe_code)]

use rune_core::com::ole::IDataObject;
use rune_core::com::{ComPtr, HResult};
use rune_win32::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
use rune_win32::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use rune_win32::Win32::System::Ole::CF_UNICODETEXT;

use crate::platform::win32::win_com::OleMediumGuard;
use crate::platform::win32::win_com::shell::{data_get_data, data_query_get_data};

/// Hard upper bound on UTF-16LE bytes read from a single `CF_UNICODETEXT` drop (8 MiB, matching
/// up to 4 MiB of BMP UTF-16 code units).
const MAX_TEXT_DROP_WIDE_BYTES: usize = 8 * 1024 * 1024;

fn unicode_text_format() -> FORMATETC {
    FORMATETC {
        cfFormat: CF_UNICODETEXT,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT,
        lindex: -1,
        tymed: TYMED_HGLOBAL as u32,
    }
}

/// Returns `true` when `data` advertises `CF_UNICODETEXT` over `TYMED_HGLOBAL`.
#[doc(hidden)] pub fn has_text(data: &ComPtr<IDataObject>) -> bool {
    let format = unicode_text_format();
    // Require exact `S_OK`: shell data objects (`SHCreateDataObject` / `CIDLDataObj`) return
    // `S_FALSE` (which still satisfies `HResult::is_ok()`) when a format is absent.
    // SAFETY: read-only COM format probe on the UI thread's live `IDataObject`.
    unsafe { data_query_get_data(data, &format) == HResult::S_OK }
}

/// Reads and decodes a NUL-terminated UTF-16LE `CF_UNICODETEXT` payload from `data`, returning
/// `None` when absent, empty, or larger than [`MAX_TEXT_DROP_WIDE_BYTES`].
#[doc(hidden)] pub fn read_text(data: &ComPtr<IDataObject>) -> Option<String> {
    let format = unicode_text_format();
    // SAFETY: `GetData` returns a COM-owned `STGMEDIUM`; we check `TYMED_HGLOBAL`, bound the read
    // by `GlobalSize` and `MAX_TEXT_DROP_WIDE_BYTES`, unlock if locked, and always release it.
    unsafe {
        let medium = OleMediumGuard(data_get_data(data, &format).ok()?);
        if medium.0.tymed != TYMED_HGLOBAL as u32 {
            return None;
        }
        let h = medium.0.u.hGlobal;
        let size = GlobalSize(h);
        if !(2..=MAX_TEXT_DROP_WIDE_BYTES).contains(&size) {
            return None;
        }
        let ptr = GlobalLock(h);
        if ptr.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), size);
        let decoded = rune_transfer::clipboard::decode_utf16_nul(bytes);
        GlobalUnlock(h);
        decoded.filter(|s| !s.is_empty())
    }
}
