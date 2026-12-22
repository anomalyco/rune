//! Process-wide bounded cache of memory-mapped system font files (`FontBlob`), so each
//! fallback font file is opened and mapped at most once across threads and `TextSystem`s, and
//! prewarmed or asynchronously loaded fallbacks register into a `FontCollection` with zero
//! UI-thread file I/O.

#[cfg(not(target_arch = "wasm32"))]
use std::collections::{HashMap, VecDeque};
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Mutex, OnceLock, TryLockError};

use crate::fonts::blob::FontBlob;

#[cfg(not(target_arch = "wasm32"))]
const MAX_BLOB_ENTRIES: usize = 256;
#[cfg(not(target_arch = "wasm32"))]
const MAX_BLOB_BYTES: usize = 512 * 1024 * 1024;
#[cfg(not(target_arch = "wasm32"))]
const IDLE_BLOB_ENTRIES: usize = 8;
#[cfg(not(target_arch = "wasm32"))]
const IDLE_BLOB_BYTES: usize = 4 * 1024 * 1024;

#[cfg(not(target_arch = "wasm32"))]
type RetiredBlobTables = (HashMap<PathBuf, Option<FontBlob>>, VecDeque<PathBuf>);

#[cfg(not(target_arch = "wasm32"))]
struct BlobCache {
    map: HashMap<PathBuf, Option<FontBlob>>,
    order: VecDeque<PathBuf>,
    bytes: usize,
    /// Sum of mapped font file lengths across resident `Some(FontBlob)` entries (total cached file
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
            map: HashMap::new(),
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
        let map_table = self.map.capacity() * (std::mem::size_of::<(PathBuf, Option<FontBlob>)>() + 1);
        let order_buf = self.order.capacity() * std::mem::size_of::<PathBuf>();
        let paths: usize = self.map.keys().map(|p| p.as_os_str().len() * 2).sum();
        self.gauge.set(map_table + order_buf + paths);
    }

    fn blob_bytes(blob: &Option<FontBlob>) -> usize {
        blob.as_ref().map_or(0, FontBlob::len)
    }

    fn entry_bytes(path: &Path, blob: &Option<FontBlob>) -> usize {
        path.as_os_str().len() + Self::blob_bytes(blob)
    }

    fn mapped_file_bytes(&self) -> usize {
        self.mapped_bytes
    }

    fn get(&self, path: &Path) -> Option<Option<FontBlob>> {
        self.map.get(path).cloned()
    }

    fn insert_into(&mut self, path: PathBuf, blob: Option<FontBlob>, evicted: &mut Vec<FontBlob>) {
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
    fn insert(&mut self, path: PathBuf, blob: Option<FontBlob>) {
        let mut evicted = Vec::new();
        self.insert_into(path, blob, &mut evicted);
    }

    fn shrink_tables(&mut self, min_cap: usize) {
        let cap = self.map.len().saturating_mul(2).max(min_cap);
        if self.map.capacity() > rune_core::hash_usable_cap(cap) {
            self.map.shrink_to(cap);
        }
        self.order.shrink_to(cap);
        self.sync_gauge();
    }

    fn evict_idle_into(&mut self, max_entries: usize, max_bytes: usize, evicted: &mut Vec<FontBlob>) {
        if self.map.len() <= max_entries && self.bytes <= max_bytes {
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
    }

    fn trim_idle_into(&mut self, max_entries: usize, max_bytes: usize, evicted: &mut Vec<FontBlob>) {
        self.evict_idle_into(max_entries, max_bytes, evicted);
        self.shrink_tables(IDLE_BLOB_ENTRIES);
    }

    fn rest_into(&mut self, evicted: &mut Vec<FontBlob>) -> RetiredBlobTables {
        self.evict_idle_into(0, 0, evicted);
        if self.map.is_empty() {
            let map = std::mem::take(&mut self.map);
            let order = std::mem::take(&mut self.order);
            self.sync_gauge();
            return (map, order);
        }
        self.shrink_tables(0);
        (HashMap::new(), VecDeque::new())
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

#[cfg(not(target_arch = "wasm32"))]
pub fn trim_idle() {
    let mut evicted = Vec::new();
    if let Some(cache) = CACHE.get() {
        cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .trim_idle_into(IDLE_BLOB_ENTRIES, IDLE_BLOB_BYTES, &mut evicted);
    }
    drop(evicted);
}

#[cfg(target_arch = "wasm32")]
pub fn trim_idle() {}

/// Evicts all unreferenced (`strong_count() == 1`) and negative (`None`) system-font blob cache
/// entries on idle rest, dropping evicted blobs and empty backing tables outside the mutex.
/// Externally held blobs stay resident so live `FontCollection`s keep sharing them and Apple HVGL
/// rasterization can still resolve [`path_for_blob`]. Skips without blocking if a background load
/// currently holds the lock.
#[cfg(not(target_arch = "wasm32"))]
pub fn rest() {
    let Some(cache) = CACHE.get() else {
        return;
    };
    let mut evicted = Vec::new();
    let retired = {
        let mut guard = match cache.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return,
        };
        guard.rest_into(&mut evicted)
    };
    drop(retired);
    drop(evicted);
}

#[cfg(target_arch = "wasm32")]
pub fn rest() {}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(test), allow(dead_code))]
pub fn mapped_file_bytes() -> usize {
    CACHE.get().map_or(0, |cache| {
        cache.lock().unwrap_or_else(|e| e.into_inner()).mapped_file_bytes()
    })
}

#[cfg(all(test, not(target_arch = "wasm32")))]
rune_core::tls::thread_local! {
    static TEST_LOAD_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(all(test, not(target_arch = "wasm32")))]
fn record_test_load_call() {
    TEST_LOAD_CALLS.with(|calls| calls.set(calls.get() + 1));
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[cfg_attr(
    not(all(unix, not(target_vendor = "apple"), not(target_os = "android"))),
    allow(dead_code)
)]
pub(super) fn test_load_calls() -> usize {
    TEST_LOAD_CALLS.with(std::cell::Cell::get)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn load_blob(path: &Path) -> Option<FontBlob> {
    #[cfg(test)]
    record_test_load_call();
    {
        let cache = shared_cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = cache.get(path) {
            return hit;
        }
    }
    let blob = super::mmap::load_file(path);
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
pub fn load_blob(_: &std::path::Path) -> Option<FontBlob> {
    None
}

#[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
pub fn try_cached_blob(path: &Path) -> Option<Option<FontBlob>> {
    shared_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(path)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn preload_paths(paths: impl IntoIterator<Item = PathBuf>) -> Vec<(PathBuf, FontBlob)> {
    #[cfg(test)]
    record_test_load_call();
    let paths = paths.into_iter();
    let mut out = Vec::with_capacity(paths.size_hint().0);
    for path in paths {
        if let Some(blob) = load_blob(&path) {
            out.push((path, blob));
        }
    }
    out
}

#[cfg(not(target_arch = "wasm32"))]
pub fn try_cached_paths(paths: &[PathBuf]) -> Option<Vec<(PathBuf, FontBlob)>> {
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

/// Returns the cached filesystem path backing `blob_id`, if it is currently resident in the
/// shared system-font blob cache.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn path_for_blob(blob_id: u64) -> Option<PathBuf> {
    let cache = CACHE.get()?.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .map
        .iter()
        .filter_map(|(path, entry)| (entry.as_ref()?.id() == blob_id).then_some(path))
        .min()
        .cloned()
}

#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
pub fn path_for_blob(_blob_id: u64) -> Option<std::path::PathBuf> {
    None
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "blobs_tests.rs"]
mod tests;