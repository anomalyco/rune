//! Process-wide bounded cache of memory-mapped system font files (`Blob<u8>`), so each
//! fallback font file is opened and mapped at most once across threads and `TextSystem`s, and
//! prewarmed or asynchronously loaded fallbacks register into a `Collection` with zero UI-thread
//! file I/O.

#[cfg(not(target_arch = "wasm32"))]
use std::collections::VecDeque;
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex, OnceLock};

#[cfg(not(target_arch = "wasm32"))]
use parley::fontique::{Blob, SourceCache, SourceId, SourceInfo, SourceKind};
#[cfg(not(target_arch = "wasm32"))]
use rune_core::fx::FxHashMap;

#[cfg(not(target_arch = "wasm32"))]
const MAX_BLOB_ENTRIES: usize = 256;
#[cfg(not(target_arch = "wasm32"))]
const MAX_BLOB_BYTES: usize = 512 * 1024 * 1024;
#[cfg(not(target_arch = "wasm32"))]
const IDLE_BLOB_ENTRIES: usize = 8;
#[cfg(not(target_arch = "wasm32"))]
const IDLE_BLOB_BYTES: usize = 4 * 1024 * 1024;

#[cfg(not(target_arch = "wasm32"))]
struct BlobCache {
    map: FxHashMap<PathBuf, Option<Blob<u8>>>,
    order: VecDeque<PathBuf>,
    bytes: usize,
    /// Sum of mapped font file lengths across resident `Some(Blob<u8>)` entries (total cached file
    /// lengths, not OS resident pages; kept separate from the Rust-heap `rune.text.fonts` gauge).
    mapped_bytes: usize,
    max_entries: usize,
    max_bytes: usize,
    gauge: procwatch::Lease,
}

#[cfg(not(target_arch = "wasm32"))]
impl BlobCache {
    fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            map: FxHashMap::default(),
            order: VecDeque::new(),
            bytes: 0,
            mapped_bytes: 0,
            max_entries,
            max_bytes,
            gauge: procwatch::Lease::empty(&crate::fonts::FONTS_GAUGE),
        }
    }

    fn sync_gauge(&mut self) {
        if !procwatch::gauges_enabled() {
            return;
        }
        // Count Rust heap table/path metadata only (never OS-mapped font bytes).
        let map_table = self.map.capacity() * (std::mem::size_of::<(PathBuf, Option<Blob<u8>>)>() + 1);
        let order_buf = self.order.capacity() * std::mem::size_of::<PathBuf>();
        let paths: usize = self.map.keys().map(|p| p.as_os_str().len() * 2).sum();
        self.gauge.set(map_table + order_buf + paths);
    }

    fn blob_bytes(blob: &Option<Blob<u8>>) -> usize {
        blob.as_ref().map_or(0, |b| b.as_ref().len())
    }

    fn entry_bytes(path: &Path, blob: &Option<Blob<u8>>) -> usize {
        path.as_os_str().len() + Self::blob_bytes(blob)
    }

    /// Sum of mapped font file lengths (bytes) currently pinned by cached `Blob<u8>` handles
    /// (total cached file lengths, not OS resident pages; separate from `rune.text.fonts`).
    fn mapped_file_bytes(&self) -> usize {
        self.mapped_bytes
    }

    fn get(&self, path: &Path) -> Option<Option<Blob<u8>>> {
        self.map.get(path).cloned()
    }

    /// Inserts `blob` for `path`, collecting any capacity-evicted `Blob<u8>` handles into
    /// `evicted` so callers can drop/unmap them outside the mutex. A positive `Some(blob)`
    /// overwrites an earlier negative `None` entry cleanly; an existing positive entry is kept.
    fn insert_into(&mut self, path: PathBuf, blob: Option<Blob<u8>>, evicted: &mut Vec<Blob<u8>>) {
        match self.map.get(&path) {
            Some(Some(_)) => return,
            Some(None) if blob.is_none() => return,
            Some(None) => {
                self.map.remove(&path);
                self.bytes = self.bytes.saturating_sub(path.as_os_str().len());
                if let Some(pos) = self.order.iter().position(|p| p == &path) {
                    self.order.remove(pos);
                }
            }
            None => {}
        }
        let cost = Self::entry_bytes(&path, &blob);
        if self.max_entries == 0 || cost > self.max_bytes {
            self.sync_gauge();
            return;
        }
        while self.order.len() >= self.max_entries || self.bytes.saturating_add(cost) > self.max_bytes {
            let Some(old_path) = self.order.pop_front() else {
                break;
            };
            if let Some(old_blob) = self.map.remove(&old_path) {
                self.bytes = self.bytes.saturating_sub(Self::entry_bytes(&old_path, &old_blob));
                self.mapped_bytes = self.mapped_bytes.saturating_sub(Self::blob_bytes(&old_blob));
                if let Some(b) = old_blob {
                    evicted.push(b);
                }
            }
        }
        self.bytes = self.bytes.saturating_add(cost);
        self.mapped_bytes = self.mapped_bytes.saturating_add(Self::blob_bytes(&blob));
        self.order.push_back(path.clone());
        self.map.insert(path, blob);
        self.sync_gauge();
    }

    #[cfg(test)]
    fn insert(&mut self, path: PathBuf, blob: Option<Blob<u8>>) {
        let mut evicted = Vec::new();
        self.insert_into(path, blob, &mut evicted);
    }

    fn shrink_tables(&mut self) {
        let cap = self.map.len().saturating_mul(2).max(IDLE_BLOB_ENTRIES);
        if self.map.capacity() > crate::hash_usable_cap(cap) {
            self.map.shrink_to(cap);
        }
        let order_cap = cap.max(self.order.len());
        if self.order.capacity() > crate::deque_usable_cap(order_cap) {
            self.order.shrink_to(order_cap);
        }
        self.sync_gauge();
    }

    /// Evicts oldest unreferenced entries (`Blob::strong_count() == 1`, or negative `None`
    /// entries) until the cache fits within `(max_entries, max_bytes)`, leaving blobs still held
    /// by an active `FontContext` or layout intact. Collects evicted `Blob<u8>` handles into
    /// `evicted` so callers can drop/unmap them outside locks.
    fn trim_idle_into(&mut self, max_entries: usize, max_bytes: usize, evicted: &mut Vec<Blob<u8>>) {
        if self.map.len() <= max_entries && self.bytes <= max_bytes {
            self.shrink_tables();
            return;
        }
        let map = &mut self.map;
        let bytes = &mut self.bytes;
        let mapped_bytes = &mut self.mapped_bytes;
        self.order.retain(|path| {
            if map.len() <= max_entries && *bytes <= max_bytes {
                return true;
            }
            let evictable = match map.get(path) {
                Some(Some(blob)) => blob.strong_count() == 1,
                Some(None) => true,
                None => return false,
            };
            if evictable {
                if let Some(old_blob) = map.remove(path) {
                    *bytes = bytes.saturating_sub(Self::entry_bytes(path, &old_blob));
                    *mapped_bytes = mapped_bytes.saturating_sub(Self::blob_bytes(&old_blob));
                    if let Some(b) = old_blob {
                        evicted.push(b);
                    }
                }
                false
            } else {
                true
            }
        });
        self.shrink_tables();
    }

    #[cfg(test)]
    fn trim_idle(&mut self, max_entries: usize, max_bytes: usize) {
        let mut evicted = Vec::new();
        self.trim_idle_into(max_entries, max_bytes, &mut evicted);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.map.len()
    }

    #[cfg(test)]
    fn bytes(&self) -> usize {
        self.bytes
    }
}

#[cfg(not(target_arch = "wasm32"))]
static CACHE: OnceLock<Mutex<BlobCache>> = OnceLock::new();

#[cfg(not(target_arch = "wasm32"))]
fn shared_cache() -> &'static Mutex<BlobCache> {
    CACHE.get_or_init(|| Mutex::new(BlobCache::new(MAX_BLOB_ENTRIES, MAX_BLOB_BYTES)))
}

/// Evicts unreferenced font blobs (`Blob::strong_count() == 1`) from the process-wide cache down
/// to the idle budget (`IDLE_BLOB_ENTRIES` / `IDLE_BLOB_BYTES`). Called on `TextSystem::rest()`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn trim_idle() {
    let mut evicted = Vec::new();
    if let Some(cache) = CACHE.get() {
        cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .trim_idle_into(IDLE_BLOB_ENTRIES, IDLE_BLOB_BYTES, &mut evicted);
    }
    // Unmap evicted OS font blobs outside the mutex.
    drop(evicted);
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn trim_idle() {}

/// Sum of mapped font file lengths (bytes) currently pinned by the process-wide blob cache
/// (total cached file lengths, not OS resident pages; separate from `rune.text.fonts`).
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn mapped_file_bytes() -> usize {
    CACHE.get().map_or(0, |cache| {
        cache.lock().unwrap_or_else(|e| e.into_inner()).mapped_file_bytes()
    })
}

/// Memory-maps `path` into a `Blob<u8>` through a local fontique `SourceCache` (no heap copy for
/// large CJK TTC files), pruning before drop so the returned handle has `strong_count() == 1`.
#[cfg(not(target_arch = "wasm32"))]
fn map_font_file(path: &Path) -> Option<Blob<u8>> {
    let source = SourceInfo::new(SourceId::new(), SourceKind::Path(Arc::from(path)));
    let mut sc = SourceCache::default();
    let blob = sc.get(&source);
    sc.prune(0, true);
    blob
}

/// Returns the memory-mapped `Blob<u8>` for `path`, mapping the file at most once per process
/// while the entry stays resident in the bounded cache.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn load_blob(path: &Path) -> Option<Blob<u8>> {
    {
        let cache = shared_cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = cache.get(path) {
            return hit;
        }
    }
    let blob = map_font_file(path);
    let mut evicted = Vec::new();
    let (result, retired_blob) = {
        let mut cache = shared_cache().lock().unwrap_or_else(|e| e.into_inner());
        match cache.get(path) {
            Some(Some(existing)) => (Some(existing), blob),
            Some(None) if blob.is_none() => (None, None),
            Some(None) | None => {
                cache.insert_into(path.to_path_buf(), blob.clone(), &mut evicted);
                (blob, None)
            }
        }
    };
    drop(retired_blob);
    drop(evicted);
    result
}

#[cfg(target_arch = "wasm32")]
pub(super) fn load_blob(_: &std::path::Path) -> Option<parley::fontique::Blob<u8>> {
    None
}

/// Non-blocking cache lookup for `path`: returns `Some(blob_opt)` if resident (zero file I/O),
/// or `None` on a cache miss.
#[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
pub(super) fn try_cached_blob(path: &Path) -> Option<Option<Blob<u8>>> {
    shared_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(path)
}

/// Memory-maps every file in `paths` into the process-wide blob cache, returning the paths that
/// mapped cleanly alongside their `Blob<u8>`.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn preload_paths(paths: impl IntoIterator<Item = PathBuf>) -> Vec<(PathBuf, Blob<u8>)> {
    // Callers mostly pass exact-size lists whose files all map, so the lower bound is the size.
    let paths = paths.into_iter();
    let mut out = Vec::with_capacity(paths.size_hint().0);
    for path in paths {
        if let Some(blob) = load_blob(&path) {
            out.push((path, blob));
        }
    }
    out
}

/// Returns `Some(entries)` when every path in `paths` is already cached in memory (zero file
/// I/O), or `None` if any path still needs disk/mmap I/O.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn try_cached_paths(paths: &[PathBuf]) -> Option<Vec<(PathBuf, Blob<u8>)>> {
    let cache = shared_cache().lock().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        let entry = cache.get(path)?;
        if let Some(blob) = entry {
            out.push((path.clone(), blob));
        }
    }
    Some(out)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "blobs_tests.rs"]
mod tests;
