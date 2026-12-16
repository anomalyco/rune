//! Tracking of system font files registered into a `fontique::Collection`, so each path is mapped
//! and registered at most once — either per-`TextSystem` (`new`) or across all multi-window
//! `TextSystem`s sharing the default font collection (`new_shared`).

use std::collections::hash_map::Entry;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::fonts::blob::FontBlob;
use crate::fonts::collection::{FamilyId, FontCollection as Collection};
use rune_core::fx::FxHashMap;

use super::{blobs, register_blob, system_fonts_enabled};
use crate::fonts::aliases::FamilyAliases;

struct SharedLoadedTable {
    files: FxHashMap<PathBuf, Vec<FamilyId>>,
    gauge: procwatch::Lease,
}

impl SharedLoadedTable {
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            let bytes = loaded_map_heap_bytes(&self.files);
            self.gauge.set(bytes);
        }
    }
}

fn loaded_map_heap_bytes(map: &FxHashMap<PathBuf, Vec<FamilyId>>) -> usize {
    let buckets = map.capacity() * (std::mem::size_of::<(PathBuf, Vec<FamilyId>)>() + 1);
    let inner: usize = map
        .iter()
        .map(|(p, ids)| p.as_os_str().len() + ids.capacity() * std::mem::size_of::<FamilyId>())
        .sum();
    buckets + inner
}

struct SharedLoadedFiles {
    /// Lock-free mirror of `files.len()`, read on every shaping pass (`shape.rs`, `system_weight.rs`).
    count: AtomicUsize,
    table: Mutex<SharedLoadedTable>,
}

/// The families each system font file added to the collection, so a file is loaded once.
#[derive(Clone)]
pub(crate) struct LoadedFiles {
    inner: LoadedFilesInner,
}

#[derive(Clone)]
enum LoadedFilesInner {
    Private(FxHashMap<PathBuf, Vec<FamilyId>>),
    Shared(Arc<SharedLoadedFiles>),
}

impl Default for LoadedFiles {
    fn default() -> Self {
        Self::new()
    }
}

impl LoadedFiles {
    /// An isolated per-`TextSystem` file map (for custom fonts, `TextSystem::empty()`, and tests).
    pub(crate) fn new() -> Self {
        Self { inner: LoadedFilesInner::Private(FxHashMap::default()) }
    }

    /// A process-wide shared file map backed by an `Arc<Mutex<...>>` so multi-window `TextSystem`s
    /// sharing one `fontique::Collection` never register the same system font file twice.
    pub(crate) fn new_shared() -> Self {
        Self {
            inner: LoadedFilesInner::Shared(Arc::new(SharedLoadedFiles {
                count: AtomicUsize::new(0),
                table: Mutex::new(SharedLoadedTable {
                    files: FxHashMap::default(),
                    gauge: procwatch::Lease::empty(&crate::fonts::FONTS_GAUGE),
                }),
            })),
        }
    }

    /// Heap bytes owned privately by this instance (`0` when shared, since `SharedLoadedFiles`
    /// reports its own table once on `rune.text.fonts`).
    pub(crate) fn private_heap_bytes(&self) -> usize {
        match &self.inner {
            LoadedFilesInner::Private(map) => loaded_map_heap_bytes(map),
            LoadedFilesInner::Shared(_) => 0,
        }
    }

    /// Heap bytes owned by the shared loaded-files table (`0` when private).
    pub(crate) fn shared_heap_bytes(&self) -> usize {
        match &self.inner {
            LoadedFilesInner::Private(_) => 0,
            LoadedFilesInner::Shared(shared) => {
                if shared.count.load(Ordering::Acquire) == 0 {
                    return 0;
                }
                let guard = shared.table.lock().unwrap_or_else(|e| e.into_inner());
                loaded_map_heap_bytes(&guard.files)
            }
        }
    }

    /// Number of system font paths recorded so far (lock-free when shared).
    pub(crate) fn len(&self) -> usize {
        match &self.inner {
            LoadedFilesInner::Private(map) => map.len(),
            LoadedFilesInner::Shared(shared) => shared.count.load(Ordering::Acquire),
        }
    }

    /// Whether no system font files have been loaded (lock-free when shared).
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Sorted, deduplicated `FamilyId`s added across all loaded system font files.
    pub(crate) fn family_ids(&self) -> Vec<FamilyId> {
        let mut ids: Vec<FamilyId> = match &self.inner {
            LoadedFilesInner::Private(map) => map.values().flatten().copied().collect(),
            LoadedFilesInner::Shared(shared) => {
                if shared.count.load(Ordering::Acquire) == 0 {
                    return Vec::new();
                }
                let guard = shared.table.lock().unwrap_or_else(|e| e.into_inner());
                guard.files.values().flatten().copied().collect()
            }
        };
        rune_core::sort::small_sort_unstable_by(&mut ids, |a, b| a < b);
        ids.dedup();
        ids
    }

    #[cfg(test)]
    pub(crate) fn contains_key(&self, path: &std::path::Path) -> bool {
        match &self.inner {
            LoadedFilesInner::Private(map) => map.contains_key(path),
            LoadedFilesInner::Shared(shared) => {
                shared.table.lock().unwrap_or_else(|e| e.into_inner()).files.contains_key(path)
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn is_shared_with(&self, other: &Self) -> bool {
        match (&self.inner, &other.inner) {
            (LoadedFilesInner::Shared(a), LoadedFilesInner::Shared(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// Loads `paths` into `collection`, returning their deduplicated `FamilyId`s in order.
    ///
    /// Disk/mmap I/O (`blobs::load_blob`) always runs outside the shared mutex; the mutex is held
    /// across the vacant-entry `register_blob` + insert so concurrent threads loading the same
    /// path register it into a shared `Collection` exactly once.
    pub(super) fn load_files(
        &mut self,
        collection: &mut Collection,
        aliases: &mut FamilyAliases,
        paths: impl IntoIterator<Item = PathBuf>,
    ) -> Vec<FamilyId> {
        let mut families: Vec<FamilyId> = Vec::new();
        if !system_fonts_enabled() {
            return families;
        }
        match &mut self.inner {
            LoadedFilesInner::Private(map) => {
                for path in paths {
                    let ids = map.entry(path).or_insert_with_key(|path| {
                        let Some(blob) = blobs::load_blob(path) else {
                            return Vec::new();
                        };
                        register_blob(collection, aliases, blob)
                    });
                    push_unique_families(&mut families, ids);
                }
            }
            LoadedFilesInner::Shared(shared) => {
                for path in paths {
                    if let Some(ids) = {
                        let guard = shared.table.lock().unwrap_or_else(|e| e.into_inner());
                        guard.files.get(&path).cloned()
                    } {
                        push_unique_families(&mut families, &ids);
                        continue;
                    }
                    // Map outside the lock so I/O never stalls other windows or threads.
                    let blob = blobs::load_blob(&path);
                    let mut guard = shared.table.lock().unwrap_or_else(|e| e.into_inner());
                    match guard.files.entry(path) {
                        Entry::Occupied(entry) => {
                            push_unique_families(&mut families, entry.get());
                        }
                        Entry::Vacant(entry) => {
                            let ids = blob.map_or_else(Vec::new, |blob| {
                                register_blob(collection, aliases, blob)
                            });
                            push_unique_families(&mut families, &ids);
                            entry.insert(ids);
                            shared.count.store(guard.files.len(), Ordering::Release);
                            guard.sync_gauge();
                        }
                    }
                }
            }
        }
        families
    }

    /// Like [`Self::load_files`], registering already-mapped `(PathBuf, Blob<u8>)` entries with
    /// zero file I/O.
    pub(super) fn load_preloaded(
        &mut self,
        collection: &mut Collection,
        aliases: &mut FamilyAliases,
        entries: impl IntoIterator<Item = (PathBuf, FontBlob)>,
    ) -> Vec<FamilyId> {
        let mut families: Vec<FamilyId> = Vec::new();
        if !system_fonts_enabled() {
            return families;
        }
        match &mut self.inner {
            LoadedFilesInner::Private(map) => {
                for (path, blob) in entries {
                    let ids = map
                        .entry(path)
                        .or_insert_with(|| register_blob(collection, aliases, blob));
                    push_unique_families(&mut families, ids);
                }
            }
            LoadedFilesInner::Shared(shared) => {
                let mut guard = shared.table.lock().unwrap_or_else(|e| e.into_inner());
                let before = guard.files.len();
                for (path, blob) in entries {
                    match guard.files.entry(path) {
                        Entry::Occupied(entry) => {
                            push_unique_families(&mut families, entry.get());
                        }
                        Entry::Vacant(entry) => {
                            let ids = register_blob(collection, aliases, blob);
                            push_unique_families(&mut families, &ids);
                            entry.insert(ids);
                        }
                    }
                }
                if guard.files.len() != before {
                    shared.count.store(guard.files.len(), Ordering::Release);
                    guard.sync_gauge();
                }
            }
        }
        families
    }
}

fn push_unique_families(families: &mut Vec<FamilyId>, ids: &[FamilyId]) {
    for id in ids {
        if !families.contains(id) {
            families.push(*id);
        }
    }
}
