//! Prefs kept as one JSON entry in a string key-value store: the page's `localStorage` on the
//! web, behind [`StringStore`] so its loading, saving and corrupt-entry recovery are tested
//! everywhere.

use std::{collections::BTreeMap, fmt, io};

use serde_json::Value;

use super::PrefsError;

/// A string key-value store the settings' JSON lives in, as the web's `Storage` is.
pub(crate) trait StringStore {
    /// The entry under `key`, `None` when there is none.
    fn get(&self, key: &str) -> Result<Option<String>, PrefsError>;
    /// Sets the entry under `key`.
    fn set(&self, key: &str, value: &str) -> Result<(), PrefsError>;
    /// Removes the entry under `key`, if any.
    fn remove(&self, key: &str) -> Result<(), PrefsError>;
}

/// A store and the key one app's settings sit under in it.
pub(super) struct Keyed {
    store: Box<dyn StringStore + Send + Sync>,
    key: String,
}

impl fmt::Debug for Keyed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Keyed").field("key", &self.key).finish_non_exhaustive()
    }
}

/// The key an app's settings sit under: `rune.prefs.<app id>`, the id cleaned as a folder
/// name would be so it matches the native store's folder.
pub(crate) fn key(app_id: &str) -> String {
    ["rune.prefs.", super::sanitize(app_id).as_str()].concat()
}

impl Keyed {
    pub(super) fn new(store: Box<dyn StringStore + Send + Sync>, app_id: &str) -> Keyed {
        Keyed { store, key: key(app_id) }
    }

    /// Reads the stored settings, returning `Ok(None)` when absent or after moving a corrupt entry
    /// to `<key>.bad`, and `Err` when the backing store refuses reads or the `.bad` backup fails.
    pub(super) fn try_load(&self) -> Result<Option<BTreeMap<String, Value>>, PrefsError> {
        let text = match self.store.get(&self.key)? {
            Some(text) => text,
            None => return Ok(None),
        };
        if let Ok(values) = serde_json::from_str(&text) {
            return Ok(Some(values));
        }
        let bad_key = [self.key.as_str(), ".bad"].concat();
        self.store.set(&bad_key, &text)?;
        self.store.remove(&self.key).ok();
        Ok(None)
    }

    /// Writes all of `values` as the entry, whole.
    pub(super) fn save(&self, values: &BTreeMap<String, Value>) -> Result<(), PrefsError> {
        let json = serde_json::to_string(values).map_err(|e| PrefsError::Serialize(e.to_string()))?;
        self.store.set(&self.key, &json)
    }

    /// Quarantines any pre-existing corrupt entry to `<key>.bad`, then writes the cleared map.
    pub(super) fn clear(&self, values: &BTreeMap<String, Value>) -> Result<(), PrefsError> {
        drop(self.try_load()?);
        self.save(values)
    }
}

/// Classifies a web `Storage` exception using its JS `DOMException` `name`, legacy numeric `code`,
/// and message/detail text into a structured [`PrefsError`].
#[cfg_attr(
    not(any(test, all(target_arch = "wasm32", target_os = "unknown"))),
    allow(dead_code)
)]
pub(crate) fn classify_js_storage_error(
    name: Option<&str>,
    code: Option<u32>,
    detail: &str,
) -> PrefsError {
    if let Some(name) = name.map(str::trim).filter(|s| !s.is_empty()) {
        if matches!(name, "QuotaExceededError" | "NS_ERROR_DOM_QUOTA_REACHED") {
            return PrefsError::QuotaExceeded(detail.to_owned());
        }
        if name == "SecurityError" {
            return PrefsError::StorageBlocked(detail.to_owned());
        }
    }
    match code {
        // DOMException::QUOTA_EXCEEDED_ERR (22) and legacy Firefox NS_ERROR_DOM_QUOTA_REACHED (1014).
        Some(22 | 1014) => return PrefsError::QuotaExceeded(detail.to_owned()),
        // DOMException::SECURITY_ERR (18).
        Some(18) => return PrefsError::StorageBlocked(detail.to_owned()),
        _ => {}
    }
    classify_storage_message(detail)
}

/// Classifies a string-only storage failure (for test stand-ins or thrown values without JS
/// `name`/`code` fields) into a structured [`PrefsError`].
#[cfg_attr(
    not(any(test, all(target_arch = "wasm32", target_os = "unknown"))),
    allow(dead_code)
)]
pub(crate) fn classify_storage_message(detail: &str) -> PrefsError {
    if detail.contains("QuotaExceededError") || detail.contains("NS_ERROR_DOM_QUOTA_REACHED") {
        return PrefsError::QuotaExceeded(detail.to_owned());
    }
    if detail.contains("SecurityError")
        || detail == "no window"
        || detail == "no localStorage"
        || contains_blocked_hint(detail)
    {
        return PrefsError::StorageBlocked(detail.to_owned());
    }
    PrefsError::Io(io::Error::other(detail.to_owned()))
}

#[cfg_attr(
    not(any(test, all(target_arch = "wasm32", target_os = "unknown"))),
    allow(dead_code)
)]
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

/// The page's `localStorage`, looked up on each use so the store holds nothing that can't cross
/// threads. Browsers expose no synchronous cross-tab mutex for `localStorage`, so `Prefs` uses
/// read-modify-write merging on top of it.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(super) struct LocalStorage;

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
impl LocalStorage {
    /// The page's storage if it has one: none in a worker, or where the browser refuses it.
    pub(super) fn available() -> Option<LocalStorage> {
        Self::storage().ok().map(|_| LocalStorage)
    }

    fn storage() -> Result<web_sys::Storage, PrefsError> {
        let window = web_sys::window()
            .ok_or_else(|| PrefsError::StorageBlocked("no window".to_owned()))?;
        window
            .local_storage()
            .map_err(js_storage_error)?
            .ok_or_else(|| PrefsError::StorageBlocked("no localStorage".to_owned()))
    }
}

/// Classifies a thrown JS `Storage` value into a structured [`PrefsError`]: outlined so each
/// `map_err` site stays one call.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[cold]
#[inline(never)]
fn js_storage_error(err: wasm_bindgen::JsValue) -> PrefsError {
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
    classify_js_storage_error(name.as_deref(), code, &detail)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
impl StringStore for LocalStorage {
    fn get(&self, key: &str) -> Result<Option<String>, PrefsError> {
        Self::storage()?.get_item(key).map_err(js_storage_error)
    }

    fn set(&self, key: &str, value: &str) -> Result<(), PrefsError> {
        Self::storage()?.set_item(key, value).map_err(js_storage_error)
    }

    fn remove(&self, key: &str) -> Result<(), PrefsError> {
        Self::storage()?.remove_item(key).map_err(js_storage_error)
    }
}
