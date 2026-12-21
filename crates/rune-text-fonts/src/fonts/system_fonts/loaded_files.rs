//! Tracking of system font files registered into a `fontique::Collection`, so each path is mapped
//! and registered at most once — either per-`TextSystem` (`new`) or across all multi-window
//! `TextSystem`s sharing the default font collection (`new_shared`).

use std::collections::hash_map::Entry;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::fonts::blob::FontBlob;
use crate::fonts::collection::{FamilyId, FontCollection as Collection};
use rune_core::fx::FxHashMap;

use super::{blobs, register_blob, system_fonts_enabled};
use crate::fonts::aliases::FamilyAliases;

static NEXT_SHARED_ID: AtomicU64 = AtomicU64::new(1);

fn empty_family_ids() -> Arc<[FamilyId]> {
    static EMPTY: OnceLock<Arc<[FamilyId]>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::<[FamilyId]>::from([])))
}

fn cached_ids_heap_bytes(ids: &[FamilyId]) -> usize {
    if ids.is_empty() {
        0
    } else {
        (2 * std::mem::size_of::<usize>()).saturating_add(std::mem::size_of_val(ids))
    }
}

fn extend_cached_ids(cached: &mut Arc<[FamilyId]>, added: &[FamilyId]) {
    if added.is_empty() || added.iter().all(|id| cached.binary_search(id).is_ok()) {
        return;
    }
    let mut ids = Vec::with_capacity(cached.len().saturating_add(added.len()));
    ids.extend_from_slice(cached);
    ids.extend_from_slice(added);
    rune_core::sort::small_sort_unstable_by(&mut ids, |a, b| a < b);
    ids.dedup();
    *cached = Arc::from(ids);
}

struct SharedLoadedTable {
    files: FxHashMap<PathBuf, Vec<FamilyId>>,
    /// Sorted, deduplicated union of `files.values()`, refreshed on every insert adding a new ID.
    cached_ids: Arc<[FamilyId]>,
    gauge: procwatch::Lease,
}

impl SharedLoadedTable {
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            let bytes = loaded_map_heap_bytes(&self.files)
                .saturating_add(cached_ids_heap_bytes(&self.cached_ids));
            self.gauge.set(bytes);
        }
    }
}

#[derive(Clone)]
struct PrivateLoadedFiles {
    files: FxHashMap<PathBuf, Vec<FamilyId>>,
    /// Sorted, deduplicated union of `files.values()`, refreshed on every insert adding a new ID.
    cached_ids: Arc<[FamilyId]>,
    registered_count: usize,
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
    /// Unique non-zero identity so per-caller snapshot caches never alias across distinct tables.
    id: u64,
    /// Lock-free monotonic mirror of `files.len()` (append-only; never shrinks), stored with
    /// `Release` strictly after `cached_ids` is refreshed under `table`.
    count: AtomicUsize,
    registered_count: AtomicUsize,
    table: Mutex<SharedLoadedTable>,
}

/// The families each system font file added to the collection, so a file is loaded once.
///
/// Append-only: entries are inserted on vacant paths and never removed or cleared.
#[derive(Clone)]
pub struct LoadedFiles {
    inner: LoadedFilesInner,
}

#[derive(Clone)]
enum LoadedFilesInner {
    Private(PrivateLoadedFiles),
    Shared(Arc<SharedLoadedFiles>),
}

impl Default for LoadedFiles {
    fn default() -> Self {
        Self::new()
    }
}

impl LoadedFiles {
    /// An isolated per-`TextSystem` file map (for custom fonts, `TextSystem::empty()`, and tests).
    pub fn new() -> Self {
        Self {
            inner: LoadedFilesInner::Private(PrivateLoadedFiles {
                files: FxHashMap::default(),
                cached_ids: empty_family_ids(),
                registered_count: 0,
            }),
        }
    }

    /// A process-wide shared file map backed by an `Arc<Mutex<...>>` so multi-window `TextSystem`s
    /// sharing one `fontique::Collection` never register the same system font file twice.
    pub fn new_shared() -> Self {
        Self {
            inner: LoadedFilesInner::Shared(Arc::new(SharedLoadedFiles {
                id: NEXT_SHARED_ID.fetch_add(1, Ordering::Relaxed),
                count: AtomicUsize::new(0),
                registered_count: AtomicUsize::new(0),
                table: Mutex::new(SharedLoadedTable {
                    files: FxHashMap::default(),
                    cached_ids: empty_family_ids(),
                    gauge: procwatch::Lease::empty(&crate::fonts::FONTS_GAUGE),
                }),
            })),
        }
    }

    /// Heap bytes owned privately by this instance (`0` when shared, since `SharedLoadedFiles`
    /// reports its own table once on `rune.text.fonts`).
    pub fn private_heap_bytes(&self) -> usize {
        match &self.inner {
            LoadedFilesInner::Private(priv_files) => loaded_map_heap_bytes(&priv_files.files)
                .saturating_add(cached_ids_heap_bytes(&priv_files.cached_ids)),
            LoadedFilesInner::Shared(_) => 0,
        }
    }

    /// Heap bytes owned by the shared loaded-files table (`0` when private).
    pub fn shared_heap_bytes(&self) -> usize {
        match &self.inner {
            LoadedFilesInner::Private(_) => 0,
            LoadedFilesInner::Shared(shared) => {
                if shared.count.load(Ordering::Acquire) == 0 {
                    return 0;
                }
                let guard = shared.table.lock().unwrap_or_else(|e| e.into_inner());
                loaded_map_heap_bytes(&guard.files)
                    .saturating_add(cached_ids_heap_bytes(&guard.cached_ids))
            }
        }
    }

    /// Number of system font paths recorded so far (lock-free when shared).
    pub fn len(&self) -> usize {
        match &self.inner {
            LoadedFilesInner::Private(priv_files) => priv_files.files.len(),
            LoadedFilesInner::Shared(shared) => shared.count.load(Ordering::Acquire),
        }
    }

    /// Number of distinct system font paths that registered at least one face (excluding
    /// missing or invalid files whose registration yielded no families).
    pub fn registered_len(&self) -> usize {
        match &self.inner {
            LoadedFilesInner::Private(priv_files) => priv_files.registered_count,
            LoadedFilesInner::Shared(shared) => shared.registered_count.load(Ordering::Acquire),
        }
    }

    /// Whether no system font files have been loaded (lock-free when shared).
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Cached sorted, deduplicated `FamilyId`s added across all loaded system font files.
    pub fn family_ids_arc(&self) -> Arc<[FamilyId]> {
        match &self.inner {
            LoadedFilesInner::Private(priv_files) => Arc::clone(&priv_files.cached_ids),
            LoadedFilesInner::Shared(shared) => {
                if shared.count.load(Ordering::Acquire) == 0 {
                    return empty_family_ids();
                }
                let guard = shared.table.lock().unwrap_or_else(|e| e.into_inner());
                Arc::clone(&guard.cached_ids)
            }
        }
    }

    /// Borrows the cached sorted, deduplicated `FamilyId`s using a caller-owned
    /// `(shared_id, file_count, snapshot)` slot so steady-state reads on a shared table perform
    /// a single `Acquire` load with zero mutex locks, allocations, or `Arc` refcount updates.
    #[inline]
    pub fn family_ids_cached<'a>(
        &'a self,
        cache: &'a mut (u64, usize, Option<Arc<[FamilyId]>>),
    ) -> &'a [FamilyId] {
        match &self.inner {
            LoadedFilesInner::Private(priv_files) => &priv_files.cached_ids,
            LoadedFilesInner::Shared(shared) => {
                let len = shared.count.load(Ordering::Acquire);
                if len == 0 {
                    return &[];
                }
                if cache.0 != shared.id || cache.1 != len || cache.2.is_none() {
                    let guard = shared.table.lock().unwrap_or_else(|e| e.into_inner());
                    cache.0 = shared.id;
                    cache.1 = guard.files.len();
                    cache.2 = Some(Arc::clone(&guard.cached_ids));
                }
                cache.2.as_deref().unwrap_or(&[])
            }
        }
    }

    /// Sorted, deduplicated `FamilyId`s added across all loaded system font files.
    pub fn family_ids(&self) -> Vec<FamilyId> {
        self.family_ids_arc().to_vec()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn contains_key(&self, path: &std::path::Path) -> bool {
        match &self.inner {
            LoadedFilesInner::Private(priv_files) => priv_files.files.contains_key(path),
            LoadedFilesInner::Shared(shared) => {
                shared.table.lock().unwrap_or_else(|e| e.into_inner()).files.contains_key(path)
            }
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn is_shared_with(&self, other: &Self) -> bool {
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
    pub fn load_files(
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
            LoadedFilesInner::Private(priv_files) => {
                let mut changed = false;
                for path in paths {
                    match priv_files.files.entry(path) {
                        Entry::Occupied(entry) => push_unique_families(&mut families, entry.get()),
                        Entry::Vacant(entry) => {
                            changed = true;
                            let ids = blobs::load_blob(entry.key())
                                .map_or_else(Vec::new, |blob| register_blob(collection, aliases, blob));
                            if !ids.is_empty() {
                                priv_files.registered_count += 1;
                            }
                            push_unique_families(&mut families, &ids);
                            entry.insert(ids);
                        }
                    }
                }
                if changed {
                    extend_cached_ids(&mut priv_files.cached_ids, &families);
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
                    let table = &mut *guard;
                    match table.files.entry(path) {
                        Entry::Occupied(entry) => {
                            push_unique_families(&mut families, entry.get());
                        }
                        Entry::Vacant(entry) => {
                            let ids = blob.map_or_else(Vec::new, |blob| {
                                register_blob(collection, aliases, blob)
                            });
                            push_unique_families(&mut families, &ids);
                            if !ids.is_empty() {
                                shared.registered_count.fetch_add(1, Ordering::Release);
                            }
                            extend_cached_ids(&mut table.cached_ids, &ids);
                            entry.insert(ids);
                            shared.count.store(table.files.len(), Ordering::Release);
                            table.sync_gauge();
                        }
                    }
                }
            }
        }
        families
    }

    /// Like [`Self::load_files`], registering already-mapped `(PathBuf, Blob<u8>)` entries with
    /// zero file I/O.
    pub fn load_preloaded(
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
            LoadedFilesInner::Private(priv_files) => {
                let mut changed = false;
                for (path, blob) in entries {
                    match priv_files.files.entry(path) {
                        Entry::Occupied(entry) => push_unique_families(&mut families, entry.get()),
                        Entry::Vacant(entry) => {
                            changed = true;
                            let ids = register_blob(collection, aliases, blob);
                            if !ids.is_empty() {
                                priv_files.registered_count += 1;
                            }
                            push_unique_families(&mut families, &ids);
                            entry.insert(ids);
                        }
                    }
                }
                if changed {
                    extend_cached_ids(&mut priv_files.cached_ids, &families);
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
                            if !ids.is_empty() {
                                shared.registered_count.fetch_add(1, Ordering::Release);
                            }
                            push_unique_families(&mut families, &ids);
                            entry.insert(ids);
                        }
                    }
                }
                if guard.files.len() != before {
                    let table = &mut *guard;
                    extend_cached_ids(&mut table.cached_ids, &families);
                    shared.count.store(table.files.len(), Ordering::Release);
                    table.sync_gauge();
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
