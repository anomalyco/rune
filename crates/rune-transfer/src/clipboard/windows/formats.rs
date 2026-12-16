//! Cached Windows `RegisterClipboardFormatW` atom table shared across clipboard and OLE drag-out.
//!
//! Standard named clipboard formats (`HTML Format`, `Rich Text Format`, `PNG`,
//! `UniformResourceLocatorW`, `UniformResourceLocator`, `text/uri-list`,
//! `FileGroupDescriptorW`, `FileContents`, `Rune.PromisedFiles`) are cached in `OnceLock`s so
//! repeated reads, writes, and drags incur zero Win32 syscalls and zero UTF-16 heap allocations.
//! Dynamic custom MIME formats share one case-insensitive bounded cache (`MAX_CUSTOM_FORMATS`)
//! matching Chromium's USER atom-table exhaustion guard.

#[cfg(target_os = "windows")]
use std::sync::{Mutex, OnceLock};

#[cfg(target_os = "windows")]
use super::{
    WIN_FORMAT_HTML, WIN_FORMAT_PNG, WIN_FORMAT_RTF, WIN_FORMAT_URL_A, WIN_FORMAT_URL_W,
};
#[cfg(target_os = "windows")]
use crate::clipboard::offer::MIME_URI_LIST;

/// Maximum distinct custom MIME clipboard formats registered per process via
/// `RegisterClipboardFormatW`. Windows' session USER atom table holds 16,384 entries and
/// registered clipboard formats cannot be freed until session end, so this cap prevents a
/// caller from exhausting the table (matching Chromium's bounded registration guard).
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) const MAX_CUSTOM_FORMATS: usize = 256;

#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) struct FormatCache {
    pub(crate) by_name: rune_core::fx::FxHashMap<String, u16>,
}

#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
impl FormatCache {
    pub(crate) fn new() -> Self {
        Self {
            by_name: rune_core::fx::FxHashMap::default(),
        }
    }

    pub(crate) fn get_or_register(
        &mut self,
        mime: &str,
        register: impl FnOnce(&str) -> u16,
    ) -> Option<u16> {
        let key: std::borrow::Cow<'_, str> = if mime.bytes().any(|b| b.is_ascii_uppercase()) {
            std::borrow::Cow::Owned(mime.to_ascii_lowercase())
        } else {
            std::borrow::Cow::Borrowed(mime)
        };
        if let Some(&id) = self.by_name.get(key.as_ref()) {
            return Some(id);
        }
        if self.by_name.len() >= MAX_CUSTOM_FORMATS {
            return None;
        }
        let id = register(mime);
        if id == 0 {
            return None;
        }
        self.by_name.insert(key.into_owned(), id);
        Some(id)
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn register_raw(name: &str) -> u16 {
    let wide = rune_core::text::encode_wide_nul(name);
    // SAFETY: `wide` is NUL-terminated UTF-16 and outlives the call.
    unsafe {
        windows_sys::Win32::System::DataExchange::RegisterClipboardFormatW(wide.as_ptr()) as u16
    }
}

#[cfg(target_os = "windows")]
macro_rules! cached_win_format {
    ($fn_name:ident, $const_name:expr) => {
        pub(crate) fn $fn_name() -> u16 {
            static FMT: OnceLock<u16> = OnceLock::new();
            *FMT.get_or_init(|| register_raw($const_name))
        }
    };
}

#[cfg(target_os = "windows")]
cached_win_format!(html_format, WIN_FORMAT_HTML);
#[cfg(target_os = "windows")]
cached_win_format!(rtf_format, WIN_FORMAT_RTF);
#[cfg(target_os = "windows")]
cached_win_format!(png_format, WIN_FORMAT_PNG);
#[cfg(target_os = "windows")]
cached_win_format!(url_w_format, WIN_FORMAT_URL_W);
#[cfg(target_os = "windows")]
cached_win_format!(url_a_format, WIN_FORMAT_URL_A);
#[cfg(target_os = "windows")]
cached_win_format!(uri_list_format, MIME_URI_LIST);
#[cfg(target_os = "windows")]
cached_win_format!(file_descriptor_format, "FileGroupDescriptorW");
#[cfg(target_os = "windows")]
cached_win_format!(file_contents_format, "FileContents");
#[cfg(target_os = "windows")]
cached_win_format!(rune_promise_marker_format, "Rune.PromisedFiles");
#[cfg(target_os = "windows")]
cached_win_format!(
    exclude_monitor_format,
    "ExcludeClipboardContentFromMonitorProcessing"
);
#[cfg(target_os = "windows")]
cached_win_format!(clipboard_history_format, "CanIncludeInClipboardHistory");

/// Returns the cached `RegisterClipboardFormatW` atom for a dynamic custom MIME format, bounded
/// to [`MAX_CUSTOM_FORMATS`] distinct entries per process.
#[cfg(target_os = "windows")]
pub(crate) fn custom_format(mime: &str) -> Option<u16> {
    static CACHE: OnceLock<Mutex<FormatCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(FormatCache::new()));
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard.get_or_register(mime, register_raw)
}

/// Returns the cached `RegisterClipboardFormatW` atom (`u32`, `0` on failure or cache exhaustion)
/// for any standard or custom Windows clipboard format name.
#[cfg(target_os = "windows")]
pub(crate) fn register_format(name: &str) -> u32 {
    let id = match name {
        WIN_FORMAT_HTML => html_format(),
        WIN_FORMAT_RTF => rtf_format(),
        WIN_FORMAT_PNG => png_format(),
        WIN_FORMAT_URL_W => url_w_format(),
        WIN_FORMAT_URL_A => url_a_format(),
        MIME_URI_LIST => uri_list_format(),
        "FileGroupDescriptorW" => file_descriptor_format(),
        "FileContents" => file_contents_format(),
        "Rune.PromisedFiles" => rune_promise_marker_format(),
        "ExcludeClipboardContentFromMonitorProcessing" => exclude_monitor_format(),
        "CanIncludeInClipboardHistory" => clipboard_history_format(),
        _ => custom_format(name).unwrap_or(0),
    };
    u32::from(id)
}