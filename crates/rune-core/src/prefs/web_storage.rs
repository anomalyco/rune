//! Typed, fallible key-value helpers over browser `localStorage` and `sessionStorage`.
//!
//! Available on all targets: browser `wasm32-unknown-unknown` builds read and write `window`'s
//! `Storage` instances (classifying `SecurityError`, `QuotaExceededError`, and missing `window` /
//! `Storage` without throwing), while native and non-browser targets default to
//! [`WebStorageError::Unavailable`] with an opt-in thread-local store for headless tests.

use std::fmt;

/// Why a [`storage`] or [`session_storage`] operation failed.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebStorageError {
    /// Storage access was denied (for example `SecurityError` in a private window or sandboxed
    /// iframe, or disabled storage).
    Blocked(String),
    /// The storage quota was exceeded (`QuotaExceededError` / `NS_ERROR_DOM_QUOTA_REACHED`).
    QuotaExceeded(String),
    /// Storage is unavailable in this environment (non-browser target without an enabled test
    /// store, worker context, or absent `window.localStorage` / `window.sessionStorage`).
    Unavailable,
}

impl fmt::Display for WebStorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Blocked(why) => write!(f, "web storage blocked: {why}"),
            Self::QuotaExceeded(why) => write!(f, "web storage quota exceeded: {why}"),
            Self::Unavailable => f.write_str("web storage is unavailable"),
        }
    }
}

impl std::error::Error for WebStorageError {}

/// Coarse classification shared with `prefs::store`.
#[cfg_attr(not(any(test, all(target_arch = "wasm32", target_os = "unknown"))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StorageErrorKind {
    Blocked,
    QuotaExceeded,
    Other,
}

/// Classifies a web `Storage` failure using its JS `DOMException` `name`, legacy numeric `code`,
/// and message/detail text.
#[cfg_attr(not(any(test, all(target_arch = "wasm32", target_os = "unknown"))), allow(dead_code))]
pub(super) fn classify_js_storage_kind(
    name: Option<&str>,
    code: Option<u32>,
    detail: &str,
) -> StorageErrorKind {
    if let Some(name) = name.map(str::trim).filter(|s| !s.is_empty()) {
        if matches!(name, "QuotaExceededError" | "NS_ERROR_DOM_QUOTA_REACHED") {
            return StorageErrorKind::QuotaExceeded;
        }
        if name == "SecurityError" {
            return StorageErrorKind::Blocked;
        }
    }
    match code {
        // DOMException::QUOTA_EXCEEDED_ERR (22) and legacy Firefox NS_ERROR_DOM_QUOTA_REACHED (1014).
        Some(22 | 1014) => return StorageErrorKind::QuotaExceeded,
        // DOMException::SECURITY_ERR (18).
        Some(18) => return StorageErrorKind::Blocked,
        _ => {}
    }
    classify_storage_message_kind(detail)
}

/// Classifies a string-only storage failure (for thrown values without JS `name`/`code` fields).
#[cfg_attr(not(any(test, all(target_arch = "wasm32", target_os = "unknown"))), allow(dead_code))]
pub(super) fn classify_storage_message_kind(detail: &str) -> StorageErrorKind {
    if detail.contains("QuotaExceededError") || detail.contains("NS_ERROR_DOM_QUOTA_REACHED") {
        return StorageErrorKind::QuotaExceeded;
    }
    if detail.contains("SecurityError")
        || detail == "no window"
        || detail == "no localStorage"
        || detail == "no sessionStorage"
        || contains_blocked_hint(detail)
    {
        return StorageErrorKind::Blocked;
    }
    StorageErrorKind::Other
}

#[cfg_attr(not(any(test, all(target_arch = "wasm32", target_os = "unknown"))), allow(dead_code))]
fn contains_blocked_hint(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    lower.contains("storage disabled")
        || lower.contains("storage is disabled")
        || lower.contains("storage blocked")
        || lower.contains("storage is blocked")
        || lower.contains("access is denied")
        || lower.contains("private browsing")
        || lower.contains("operation is insecure")
}

/// Classifies a JS `Storage` exception into `(StorageErrorKind, detail)`.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[cold]
#[inline(never)]
pub(super) fn inspect_js_storage_error(err: wasm_bindgen::JsValue) -> (StorageErrorKind, String) {
    use js_sys::Reflect;
    use wasm_bindgen::JsValue;

    let is_obj = !err.is_null() && !err.is_undefined() && err.is_object();
    let name = if is_obj {
        Reflect::get(&err, &JsValue::from_str("name"))
            .ok()
            .and_then(|v| v.as_string())
            .filter(|s| !s.is_empty())
    } else {
        None
    };
    let code = if is_obj {
        Reflect::get(&err, &JsValue::from_str("code"))
            .ok()
            .and_then(|v| v.as_f64())
            .and_then(|n| {
                if n.is_finite() && n >= 0.0 && n <= u32::MAX as f64 {
                    Some(n.trunc() as u32)
                } else {
                    None
                }
            })
    } else {
        None
    };
    let message = if is_obj {
        Reflect::get(&err, &JsValue::from_str("message"))
            .ok()
            .and_then(|v| v.as_string())
            .filter(|s| !s.is_empty())
    } else {
        err.as_string().filter(|s| !s.is_empty())
    };
    let detail = match (name.as_deref(), message.as_deref()) {
        (Some(n), Some(m)) => [n, ": ", m].concat(),
        (None, Some(m)) => m.to_owned(),
        (Some(n), None) => n.to_owned(),
        (None, None) => format!("{err:?}"),
    };
    let kind = classify_js_storage_kind(name.as_deref(), code, &detail);
    (kind, detail)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn map_js_err(err: wasm_bindgen::JsValue) -> WebStorageError {
    match inspect_js_storage_error(err) {
        (StorageErrorKind::QuotaExceeded, detail) => WebStorageError::QuotaExceeded(detail),
        (StorageErrorKind::Blocked, detail) => WebStorageError::Blocked(detail),
        (StorageErrorKind::Other, _) => WebStorageError::Unavailable,
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[derive(Clone, Copy)]
enum Area {
    Local,
    Session,
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn open_area(area: Area) -> Result<web_sys::Storage, WebStorageError> {
    let window = web_sys::window().ok_or(WebStorageError::Unavailable)?;
    let handle = match area {
        Area::Local => window.local_storage(),
        Area::Session => window.session_storage(),
    };
    handle
        .map_err(map_js_err)?
        .ok_or(WebStorageError::Unavailable)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn area_get(area: Area, key: &str) -> Result<Option<String>, WebStorageError> {
    open_area(area)?.get_item(key).map_err(map_js_err)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn area_set(area: Area, key: &str, value: &str) -> Result<(), WebStorageError> {
    open_area(area)?.set_item(key, value).map_err(map_js_err)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn area_remove(area: Area, key: &str) -> Result<(), WebStorageError> {
    open_area(area)?.remove_item(key).map_err(map_js_err)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn area_keys(area: Area) -> Result<Vec<String>, WebStorageError> {
    let store = open_area(area)?;
    let len = store.length().map_err(map_js_err)?;
    let mut out = Vec::with_capacity(len as usize);
    for i in 0..len {
        if let Some(k) = store.key(i).map_err(map_js_err)? {
            out.push(k);
        }
    }
    Ok(out)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[derive(Default)]
struct MemoryArea {
    enabled: bool,
    injected_error: Option<WebStorageError>,
    entries: std::collections::BTreeMap<String, String>,
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl MemoryArea {
    fn check(&self) -> Result<(), WebStorageError> {
        if let Some(err) = &self.injected_error {
            return Err(err.clone());
        }
        if !self.enabled {
            return Err(WebStorageError::Unavailable);
        }
        Ok(())
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
crate::tls::thread_local! {
    static LOCAL_MEM: std::cell::RefCell<MemoryArea> = std::cell::RefCell::new(MemoryArea::default());
    static SESSION_MEM: std::cell::RefCell<MemoryArea> = std::cell::RefCell::new(MemoryArea::default());
}

macro_rules! define_storage_module {
    ($mod_name:ident, $area:ident, $tls:ident, $doc:expr) => {
        #[doc = $doc]
        pub mod $mod_name {
            pub use super::WebStorageError;

            /// Returns the string stored under `key`, or `Ok(None)` when absent.
            pub fn get(key: &str) -> Result<Option<String>, WebStorageError> {
                #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
                {
                    super::area_get(super::Area::$area, key)
                }
                #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
                {
                    super::$tls.with(|cell| {
                        let area = cell.borrow();
                        area.check()?;
                        Ok(area.entries.get(key).cloned())
                    })
                }
            }

            /// Stores `value` under `key`.
            pub fn set(key: &str, value: &str) -> Result<(), WebStorageError> {
                #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
                {
                    super::area_set(super::Area::$area, key, value)
                }
                #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
                {
                    super::$tls.with(|cell| {
                        let mut area = cell.borrow_mut();
                        area.check()?;
                        area.entries.insert(key.to_owned(), value.to_owned());
                        Ok(())
                    })
                }
            }

            /// Removes `key` if present.
            pub fn remove(key: &str) -> Result<(), WebStorageError> {
                #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
                {
                    super::area_remove(super::Area::$area, key)
                }
                #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
                {
                    super::$tls.with(|cell| {
                        let mut area = cell.borrow_mut();
                        area.check()?;
                        area.entries.remove(key);
                        Ok(())
                    })
                }
            }

            /// Returns all keys currently stored in this area.
            pub fn keys() -> Result<Vec<String>, WebStorageError> {
                #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
                {
                    super::area_keys(super::Area::$area)
                }
                #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
                {
                    super::$tls.with(|cell| {
                        let area = cell.borrow();
                        area.check()?;
                        Ok(area.entries.keys().cloned().collect())
                    })
                }
            }

            /// Enables or disables the opt-in thread-local in-memory store used on non-browser
            /// targets for headless tests. Defaults to disabled (`WebStorageError::Unavailable`).
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            pub fn enable_memory_store(enabled: bool) {
                super::$tls.with(|cell| {
                    let mut area = cell.borrow_mut();
                    area.enabled = enabled;
                    if !enabled {
                        area.entries.clear();
                        area.injected_error = None;
                    }
                });
            }

            /// Clears all entries and any injected error from the thread-local test store.
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            pub fn clear_memory_store() {
                super::$tls.with(|cell| {
                    let mut area = cell.borrow_mut();
                    area.entries.clear();
                    area.injected_error = None;
                });
            }

            /// Forces subsequent calls on this thread to return `err` (pass `None` to clear).
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            pub fn set_memory_error(err: Option<WebStorageError>) {
                super::$tls.with(|cell| {
                    cell.borrow_mut().injected_error = err;
                });
            }
        }
    };
}

define_storage_module!(
    storage,
    Local,
    LOCAL_MEM,
    "Typed, fallible raw string key-value helpers over `window.localStorage` (with an opt-in thread-local store on non-browser targets)."
);

define_storage_module!(
    session_storage,
    Session,
    SESSION_MEM,
    "Typed, fallible raw string key-value helpers over `window.sessionStorage` (with an opt-in thread-local store on non-browser targets)."
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_storage_errors() {
        assert_eq!(
            classify_js_storage_kind(Some("QuotaExceededError"), None, "full"),
            StorageErrorKind::QuotaExceeded
        );
        assert_eq!(
            classify_js_storage_kind(Some("NS_ERROR_DOM_QUOTA_REACHED"), None, "full"),
            StorageErrorKind::QuotaExceeded
        );
        assert_eq!(
            classify_js_storage_kind(None, Some(22), "full"),
            StorageErrorKind::QuotaExceeded
        );
        assert_eq!(
            classify_js_storage_kind(None, Some(1014), "full"),
            StorageErrorKind::QuotaExceeded
        );
        assert_eq!(
            classify_js_storage_kind(Some("SecurityError"), None, "denied"),
            StorageErrorKind::Blocked
        );
        assert_eq!(
            classify_js_storage_kind(None, Some(18), "denied"),
            StorageErrorKind::Blocked
        );
        assert_eq!(
            classify_js_storage_kind(None, None, "The operation is insecure"),
            StorageErrorKind::Blocked
        );
        assert_eq!(
            classify_js_storage_kind(None, None, "unexpected"),
            StorageErrorKind::Other
        );
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[test]
    fn native_storage_defaults_unavailable_and_supports_isolated_memory_stores() {
        storage::enable_memory_store(false);
        session_storage::enable_memory_store(false);
        assert_eq!(storage::get("k"), Err(WebStorageError::Unavailable));
        assert_eq!(storage::set("k", "v"), Err(WebStorageError::Unavailable));
        assert_eq!(storage::remove("k"), Err(WebStorageError::Unavailable));
        assert_eq!(storage::keys(), Err(WebStorageError::Unavailable));
        assert_eq!(session_storage::get("k"), Err(WebStorageError::Unavailable));

        storage::enable_memory_store(true);
        session_storage::enable_memory_store(true);
        assert_eq!(storage::get("k"), Ok(None));
        assert_eq!(storage::set("b", "2"), Ok(()));
        assert_eq!(storage::set("a", "1"), Ok(()));
        assert_eq!(storage::get("a"), Ok(Some("1".into())));
        assert_eq!(storage::keys(), Ok(vec!["a".into(), "b".into()]));
        assert_eq!(session_storage::get("a"), Ok(None));
        assert_eq!(session_storage::set("a", "s"), Ok(()));
        assert_eq!(storage::get("a"), Ok(Some("1".into())));

        storage::set_memory_error(Some(WebStorageError::Blocked("sandbox".into())));
        assert_eq!(
            storage::set("c", "3"),
            Err(WebStorageError::Blocked("sandbox".into()))
        );
        storage::set_memory_error(None);
        assert_eq!(storage::remove("a"), Ok(()));
        assert_eq!(storage::keys(), Ok(vec!["b".into()]));

        storage::enable_memory_store(false);
        session_storage::enable_memory_store(false);
        assert_eq!(storage::get("b"), Err(WebStorageError::Unavailable));
    }
}
