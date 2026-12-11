//! Prefs kept as one JSON entry in a string key-value store: the page's `localStorage` on the
//! web, behind [`StringStore`] so its loading, saving and corrupt-entry recovery are tested
//! everywhere.

use std::{collections::BTreeMap, fmt, io};

use serde_json::Value;

use super::PrefsError;

/// A string key-value store the settings' JSON lives in, as the web's `Storage` is.
pub(crate) trait StringStore {
    /// The entry under `key`, `None` when there is none.
    fn get(&self, key: &str) -> Result<Option<String>, String>;
    /// Sets the entry under `key`.
    fn set(&self, key: &str, value: &str) -> Result<(), String>;
    /// Removes the entry under `key`, if any.
    fn remove(&self, key: &str) -> Result<(), String>;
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
        let text = match self.store.get(&self.key) {
            Ok(Some(text)) => text,
            Ok(None) => return Ok(None),
            Err(why) => return Err(PrefsError::Io(io::Error::other(why))),
        };
        if let Ok(values) = serde_json::from_str(&text) {
            return Ok(Some(values));
        }
        let bad_key = [self.key.as_str(), ".bad"].concat();
        self.store
            .set(&bad_key, &text)
            .map_err(|why| PrefsError::Io(io::Error::other(why)))?;
        self.store.remove(&self.key).ok();
        Ok(None)
    }

    /// The settings stored, or none. An entry that isn't a JSON object of settings is kept
    /// under `<key>.bad` and removed, so the store starts empty instead of failing every load.
    pub(super) fn load(&self) -> BTreeMap<String, Value> {
        self.try_load().ok().flatten().unwrap_or_default()
    }

    /// Writes all of `values` as the entry, whole.
    pub(super) fn save(&self, values: &BTreeMap<String, Value>) -> Result<(), PrefsError> {
        let json = serde_json::to_string(values).map_err(|e| PrefsError::Serialize(e.to_string()))?;
        self.store.set(&self.key, &json).map_err(|why| PrefsError::Io(io::Error::other(why)))
    }

    /// Quarantines any pre-existing corrupt entry to `<key>.bad`, then writes the cleared map.
    pub(super) fn clear(&self, values: &BTreeMap<String, Value>) -> Result<(), PrefsError> {
        let _ = self.try_load()?;
        self.save(values)
    }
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

    fn storage() -> Result<web_sys::Storage, String> {
        let window = web_sys::window().ok_or("no window")?;
        window.local_storage().map_err(js_error)?.ok_or_else(|| "no localStorage".to_owned())
    }
}

/// A `Storage` call's thrown value as text: outlined so each `map_err` site stays one call.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[cold]
#[inline(never)]
fn js_error(e: impl fmt::Debug) -> String {
    format!("{e:?}")
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
impl StringStore for LocalStorage {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        Self::storage()?.get_item(key).map_err(js_error)
    }

    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        Self::storage()?.set_item(key, value).map_err(js_error)
    }

    fn remove(&self, key: &str) -> Result<(), String> {
        Self::storage()?.remove_item(key).map_err(js_error)
    }
}
