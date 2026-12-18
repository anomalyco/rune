//! Prefs kept as one JSON entry in a string key-value store: the page's `localStorage` on the
//! web, behind [`StringStore`] so its loading, saving and corrupt-entry recovery are tested
//! everywhere.

use std::{collections::BTreeMap, fmt, io};

use rune_json::Value;

use super::PrefsError;
use super::value::{parse_map_str, write_map_compact};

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
        if let Some(values) = parse_map_str(&text) {
            return Ok(Some(values));
        }
        let bad_key = [self.key.as_str(), ".bad"].concat();
        self.store.set(&bad_key, &text)?;
        self.store.remove(&self.key).ok();
        Ok(None)
    }

    /// Writes all of `values` as the entry, whole.
    pub(super) fn save(&self, values: &BTreeMap<String, Value>) -> Result<(), PrefsError> {
        let json = write_map_compact(values)?;
        self.store.set(&self.key, &json)
    }

    /// Quarantines any pre-existing corrupt entry to `<key>.bad`, then writes the cleared map.
    pub(super) fn clear(&self, values: &BTreeMap<String, Value>) -> Result<(), PrefsError> {
        drop(self.try_load()?);
        self.save(values)
    }
}

#[cfg_attr(not(any(test, all(target_arch = "wasm32", target_os = "unknown"))), allow(dead_code))]
fn kind_to_prefs_error(kind: super::web_storage::StorageErrorKind, detail: String) -> PrefsError {
    match kind {
        super::web_storage::StorageErrorKind::QuotaExceeded => PrefsError::QuotaExceeded(detail),
        super::web_storage::StorageErrorKind::Blocked => PrefsError::StorageBlocked(detail),
        super::web_storage::StorageErrorKind::Other => PrefsError::Io(io::Error::other(detail)),
    }
}

/// Classifies a web `Storage` exception using its JS `DOMException` `name`, legacy numeric `code`,
/// and message/detail text into a structured [`PrefsError`].
#[cfg_attr(not(any(test, all(target_arch = "wasm32", target_os = "unknown"))), allow(dead_code))]
pub(crate) fn classify_js_storage_error(
    name: Option<&str>,
    code: Option<u32>,
    detail: &str,
) -> PrefsError {
    kind_to_prefs_error(
        super::web_storage::classify_js_storage_kind(name, code, detail),
        detail.to_owned(),
    )
}

/// Classifies a string-only storage failure (for test stand-ins or thrown values without JS
/// `name`/`code` fields) into a structured [`PrefsError`].
#[cfg_attr(not(any(test, all(target_arch = "wasm32", target_os = "unknown"))), allow(dead_code))]
pub(crate) fn classify_storage_message(detail: &str) -> PrefsError {
    kind_to_prefs_error(
        super::web_storage::classify_storage_message_kind(detail),
        detail.to_owned(),
    )
}

/// The page's `localStorage`, looked up on each use so the store holds nothing that can't cross
/// threads. Browsers expose no synchronous cross-tab mutex for `localStorage`, so `Prefs` uses
/// read-modify-write merging on top of it.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(super) struct LocalStorage;

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
impl LocalStorage {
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
    let (kind, detail) = super::web_storage::inspect_js_storage_error(err);
    kind_to_prefs_error(kind, detail)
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
