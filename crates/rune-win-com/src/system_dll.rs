//! Process-wide cache of validated Windows System32 DLL handles keyed by ASCII-lowercased
//! filename.

use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::Mutex;

fn is_valid_system_dll_name(name: &str) -> bool {
    !name.is_empty()
        && !name
            .as_bytes()
            .iter()
            .any(|&b| matches!(b, b'\\' | b'/' | b':' | 0))
}

/// Validates a bare Windows System32 DLL filename (non-empty, no path separators, drive prefixes,
/// or embedded NULs) and returns its ASCII-lowercased cache key.
#[cfg(test)]
pub(crate) fn system_dll_cache_key(name: &str) -> Option<String> {
    if !is_valid_system_dll_name(name) {
        return None;
    }
    Some(name.to_ascii_lowercase())
}

/// Process-wide cache of System32 `HMODULE`s keyed by ASCII-lowercased DLL filename.
///
/// Both `load` and `free` run outside the internal mutex so a Windows PEB loader lock inside
/// `LoadLibraryExW`/`FreeLibrary` can never invert lock order with this cache. If two threads race
/// to load the same DLL, the losing thread frees its duplicate handle outside the lock so the
/// process holds one loader reference per cached DLL. Failed loads are not cached.
pub(crate) struct SystemDllCache {
    modules: Mutex<HashMap<String, usize>>,
}

impl SystemDllCache {
    pub(crate) fn new() -> Self {
        Self {
            modules: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn get_or_load(
        &self,
        name: &str,
        load: impl FnOnce(&str) -> Option<usize>,
        free: impl FnOnce(usize),
    ) -> Option<usize> {
        if !is_valid_system_dll_name(name) {
            return None;
        }
        let key: Cow<'_, str> = if name.bytes().any(|b| b.is_ascii_uppercase()) {
            Cow::Owned(name.to_ascii_lowercase())
        } else {
            Cow::Borrowed(name)
        };
        let cached = self
            .modules
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key.as_ref())
            .copied();
        if let Some(handle) = cached {
            return Some(handle);
        }
        let loaded = load(name).filter(|&h| h != 0)?;
        let (winner, duplicate) = {
            let mut map = self.modules.lock().unwrap_or_else(|e| e.into_inner());
            match map.entry(key.into_owned()) {
                Entry::Vacant(slot) => {
                    slot.insert(loaded);
                    (loaded, None)
                }
                Entry::Occupied(slot) => (*slot.get(), Some(loaded)),
            }
        };
        if let Some(dup) = duplicate {
            free(dup);
        }
        Some(winner)
    }
}

#[cfg(test)]
#[path = "system_dll_tests.rs"]
mod tests;
