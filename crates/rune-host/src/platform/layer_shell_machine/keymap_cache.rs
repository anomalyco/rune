//! One-entry cache of the last compiled XKB keymap payload, keyed by payload length and
//! BLAKE3 digest. Kept cross-platform in `layer_shell_machine` so cache-hit, layout-change
//! invalidation, and compile-failure preservation tests run headless on every host.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct KeymapKey {
    #[doc(hidden)] pub len: usize,
    hash: rune_core::blake3::Hash,
}

impl KeymapKey {
    #[doc(hidden)] pub fn of(text: &str) -> Self {
        Self { len: text.len(), hash: rune_core::blake3::hash(text.as_bytes()) }
    }
}

/// One-entry cache of the last successfully compiled keymap value.
///
/// Keyed by `(len, rune_core::blake3::Hash)` rather than retaining the raw keymap text on the UI thread,
/// bounding overhead to 40 bytes plus the single compiled handle.
#[doc(hidden)] pub struct KeymapCache<T> {
    #[doc(hidden)] pub entry: Option<(KeymapKey, T)>,
}

impl<T: Clone> KeymapCache<T> {
    #[doc(hidden)] pub const fn new() -> Self {
        Self { entry: None }
    }

    /// Returns the cached value when `text`'s length and BLAKE3 digest match the cached entry;
    /// otherwise calls `compile(text)`. On `Some(value)`, replaces the cached entry and returns
    /// it; on `None`, returns `None` and leaves any existing cached entry intact.
    #[doc(hidden)] pub fn get_or_compile(
        &mut self,
        text: String,
        compile: impl FnOnce(String) -> Option<T>,
    ) -> Option<T> {
        let key = KeymapKey::of(&text);
        if let Some((cached_key, cached_value)) = &self.entry
            && *cached_key == key
        {
            return Some(cached_value.clone());
        }
        let compiled = compile(text)?;
        self.entry = Some((key, compiled.clone()));
        Some(compiled)
    }

    /// Borrowed counterpart to [`Self::get_or_compile`] so cache hits avoid copying shared
    /// keymap text.
    #[cfg_attr(not(any(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")), test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn get_or_compile_ref(
        &mut self,
        text: &str,
        compile: impl FnOnce(&str) -> Option<T>,
    ) -> Option<T> {
        let key = KeymapKey::of(text);
        if let Some((cached_key, cached_value)) = &self.entry
            && *cached_key == key
        {
            return Some(cached_value.clone());
        }
        let compiled = compile(text)?;
        self.entry = Some((key, compiled.clone()));
        Some(compiled)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn clear(&mut self) {
        self.entry = None;
    }
}
