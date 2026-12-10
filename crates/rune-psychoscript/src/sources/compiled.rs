//! [`Compiled`] script bundle and per-module [`ModuleSlot`] cache state.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use super::{PsbcBytes, decode_or_compile, missing_module, normalize};
use crate::ScriptError;

/// Precompiled (or lazily compiled) script module bundle ready to execute inside one or more VMs.
///
/// Cheap to clone (`Arc`-backed) and `Send + Sync`: compile once (eagerly via
/// [`Sources::compile_parallel`](super::Sources::compile_parallel) or on-demand via
/// [`Sources::compile_lazy`](super::Sources::compile_lazy)) and share across multiple halves or
/// windows via [`Compiled::with_entry`] and [`Script::with_compiled`](crate::Script::with_compiled).
#[derive(Clone, Debug)]
pub struct Compiled {
    bundle: Arc<Bundle>,
    pub(crate) entry: String,
}

#[derive(Debug)]
struct Bundle {
    modules: BTreeMap<String, Arc<ModuleSlot>>,
    json_files: BTreeMap<String, Arc<str>>,
    folder: Option<String>,
}

#[derive(Debug)]
enum SlotState {
    /// Not yet compiled or decoded.
    Uncompiled,
    /// Decoded/compiled `CompiledModule` (or syntax error) currently retained in memory.
    Cached(Result<psychoscript::CompiledModule, ScriptError>),
    /// Decoded successfully from `.psbc` earlier, then dropped after VM loading; re-decoded from
    /// `psbc` on demand if another VM or dynamic `require()` needs it.
    #[cfg(any(feature = "runtime", test))]
    Released,
}

#[derive(Debug)]
pub(crate) struct ModuleSlot {
    pub(crate) path: String,
    pub(crate) source: Option<Arc<str>>,
    psbc: Option<PsbcBytes>,
    state: Mutex<SlotState>,
}

impl ModuleSlot {
    fn with_state(
        path: String,
        source: Option<Arc<str>>,
        psbc: Option<PsbcBytes>,
        state: SlotState,
    ) -> Self {
        ModuleSlot {
            path,
            source,
            psbc,
            state: Mutex::new(state),
        }
    }

    pub(super) fn lazy(path: String, source: Option<Arc<str>>, psbc: Option<PsbcBytes>) -> Self {
        Self::with_state(path, source, psbc, SlotState::Uncompiled)
    }

    pub(super) fn precompiled(
        path: String,
        source: Option<Arc<str>>,
        psbc: Option<PsbcBytes>,
        compiled: psychoscript::CompiledModule,
    ) -> Self {
        Self::with_state(path, source, psbc, SlotState::Cached(Ok(compiled)))
    }

    fn lock_state(&self) -> MutexGuard<'_, SlotState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn matches_inputs(
        &self,
        source: Option<&Arc<str>>,
        psbc: Option<&PsbcBytes>,
    ) -> bool {
        self.source.as_ref() == source && self.psbc.as_ref() == psbc
    }

    #[cfg(any(feature = "runtime", test))]
    fn can_release(&self) -> bool {
        // Restrict release to `.psbc`-backed slots: re-decoding `.psbc` is fast and read-only bytes
        // stay mapped, whereas source-only dev/watch bundles keep their compiled bytecode cached
        // for zero-UI-compile dynamic `require()` and incremental `compile_from` reuse.
        self.psbc.is_some()
    }

    pub(crate) fn is_compiled(&self) -> bool {
        match *self.lock_state() {
            SlotState::Cached(_) => true,
            #[cfg(any(feature = "runtime", test))]
            SlotState::Released => true,
            SlotState::Uncompiled => false,
        }
    }

    pub(super) fn is_cached(&self) -> bool {
        matches!(*self.lock_state(), SlotState::Cached(_))
    }

    #[cfg(test)]
    pub(crate) fn has_cached_module(&self) -> bool {
        matches!(*self.lock_state(), SlotState::Cached(Ok(_)))
    }

    pub(crate) fn get_or_compile(&self) -> Result<psychoscript::CompiledModule, ScriptError> {
        if let SlotState::Cached(ref cached) = *self.lock_state() {
            return cached.clone();
        }
        let res = decode_or_compile(
            &self.path,
            self.source.as_deref(),
            self.psbc.as_ref().map(PsbcBytes::as_slice),
        );
        let mut guard = self.lock_state();
        if let SlotState::Cached(ref cached) = *guard {
            return cached.clone();
        }
        *guard = SlotState::Cached(res.clone());
        res
    }

    /// Drops the retained `CompiledModule` once loaded into a VM for `.psbc`-backed slots, keeping
    /// `Err` diagnostics and source-only/owned-only slots cached.
    #[cfg(any(feature = "runtime", test))]
    pub(crate) fn release_compiled(&self) -> bool {
        if !self.can_release() {
            return false;
        }
        let dropped = {
            let mut guard = self.lock_state();
            if matches!(*guard, SlotState::Cached(Ok(_))) {
                Some(std::mem::replace(&mut *guard, SlotState::Released))
            } else {
                None
            }
        };
        dropped.is_some()
    }
}

impl Compiled {
    pub(super) fn new(
        modules: BTreeMap<String, Arc<ModuleSlot>>,
        json_files: BTreeMap<String, Arc<str>>,
        folder: Option<String>,
        entry: String,
    ) -> Self {
        let bundle = Arc::new(Bundle {
            modules,
            json_files,
            folder,
        });
        Compiled { bundle, entry }
    }

    pub(super) fn slot(&self, path: &str) -> Option<&Arc<ModuleSlot>> {
        self.bundle.modules.get(path)
    }

    /// The script folder's name, if known.
    pub fn folder(&self) -> Option<&str> {
        self.bundle.folder.as_deref()
    }

    /// The entry module path configured for this handle.
    pub fn entry(&self) -> &str {
        &self.entry
    }

    /// Returns a cheap clone of this bundle targeting another entry module (e.g. `"app.js"` vs
    /// `"init.js"`), sharing every precompiled and lazily compiled module slot via `Arc`.
    pub fn with_entry(&self, path: impl AsRef<str>) -> Result<Compiled, ScriptError> {
        let entry = normalize(path.as_ref());
        let Some(slot) = self.bundle.modules.get(&entry) else {
            return Err(missing_module(&entry));
        };
        slot.get_or_compile()?;
        Ok(Compiled {
            bundle: self.bundle.clone(),
            entry,
        })
    }

    /// Number of script modules in this bundle that have been compiled or decoded so far.
    pub fn compiled_module_count(&self) -> usize {
        self.bundle
            .modules
            .values()
            .filter(|m| m.is_compiled())
            .count()
    }

    /// Whether `file` has original source text in this compiled bundle without copying its text.
    pub fn has_source(&self, file: &str) -> bool {
        let key = normalize(file);
        self.bundle
            .modules
            .get(&key)
            .is_some_and(|m| m.source.is_some())
            || self.bundle.json_files.contains_key(&key)
    }

    /// The original source text of `file` (before any TypeScript/ESM transform).
    pub fn source_text(&self, file: &str) -> Option<&str> {
        let key = normalize(file);
        self.bundle
            .modules
            .get(&key)
            .and_then(|m| m.source.as_deref())
            .or_else(|| self.bundle.json_files.get(&key).map(|s| &**s))
    }

    /// Releases decoded `CompiledModule` caches for every `.psbc`-backed slot.
    #[cfg(feature = "runtime")]
    pub(crate) fn release_compiled(&self) {
        for slot in self.bundle.modules.values() {
            slot.release_compiled();
        }
    }

    #[cfg(all(test, feature = "runtime"))]
    pub(crate) fn cached_module_count(&self) -> usize {
        self.bundle
            .modules
            .values()
            .filter(|m| m.has_cached_module())
            .count()
    }

    #[cfg(feature = "runtime")]
    pub(crate) fn module(&self, path: &str) -> Option<&Arc<ModuleSlot>> {
        self.slot(path)
    }

    #[cfg(feature = "runtime")]
    pub(crate) fn json(&self, path: &str) -> Option<&str> {
        self.bundle.json_files.get(path).map(|s| &**s)
    }

    /// Approximate Rust-heap bytes retained by this compiled bundle, strictly deduplicating
    /// shared `Arc<Bundle>`, `Arc<ModuleSlot>`, `Arc<str>`, heap-owned `.psbc` `Arc<[u8]>`,
    /// and cached `CompiledModule` bytecode allocations via `seen_shared`.
    #[cfg(feature = "runtime")]
    pub(crate) fn retained_bytes_dedup(
        &self,
        seen_shared: &mut std::collections::HashSet<usize>,
    ) -> usize {
        const RC_HEADER: usize = 2 * std::mem::size_of::<usize>();
        let mut bytes = self.entry.capacity();
        if !seen_shared.insert(Arc::as_ptr(&self.bundle) as usize) {
            return bytes;
        }
        bytes = bytes
            .saturating_add(RC_HEADER)
            .saturating_add(std::mem::size_of::<Bundle>())
            .saturating_add(self.bundle.folder.as_ref().map_or(0, String::capacity));
        for (k, v) in &self.bundle.json_files {
            bytes = bytes
                .saturating_add(k.capacity())
                .saturating_add(std::mem::size_of::<(String, Arc<str>)>());
            if !v.is_empty() && seen_shared.insert(Arc::as_ptr(v) as *const u8 as usize) {
                bytes = bytes.saturating_add(RC_HEADER).saturating_add(v.len());
            }
        }
        for (k, slot) in &self.bundle.modules {
            bytes = bytes
                .saturating_add(k.capacity())
                .saturating_add(std::mem::size_of::<(String, Arc<ModuleSlot>)>());
            if seen_shared.insert(Arc::as_ptr(slot) as usize) {
                bytes = bytes
                    .saturating_add(RC_HEADER)
                    .saturating_add(std::mem::size_of::<ModuleSlot>())
                    .saturating_add(slot.path.capacity());
                if let Some(src) = slot.source.as_ref()
                    && !src.is_empty()
                    && seen_shared.insert(Arc::as_ptr(src) as *const u8 as usize)
                {
                    bytes = bytes.saturating_add(RC_HEADER).saturating_add(src.len());
                }
                if let Some(psbc) = slot.psbc.as_ref() {
                    bytes = bytes.saturating_add(psbc.retained_bytes_dedup(seen_shared));
                }
                if let Ok(guard) = slot.state.try_lock() {
                    match &*guard {
                        SlotState::Cached(Ok(cm)) => {
                            bytes = bytes.saturating_add(cm.retained_bytes_dedup(seen_shared));
                        }
                        SlotState::Cached(Err(err)) => {
                            bytes = bytes.saturating_add(err.message.capacity());
                        }
                        SlotState::Uncompiled | SlotState::Released => {}
                    }
                }
            }
        }
        bytes
    }
}
