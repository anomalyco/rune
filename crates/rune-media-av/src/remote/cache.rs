//! Bounded LRU in-memory chunk cache with optional bounded disk spill for remote HTTP `Range`
//! media streaming.

use super::RemoteError;
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Minimum allowed chunk size in bytes.
pub const MIN_CHUNK_SIZE: usize = 64;

/// Default chunk size in bytes (256 KiB).
pub const DEFAULT_CHUNK_SIZE: usize = 256 * 1024;

/// Hard maximum allowed chunk size in bytes (16 MiB).
pub const MAX_CHUNK_SIZE: usize = 16 * 1024 * 1024;

/// Default in-memory chunk cache ceiling in bytes (32 MiB).
pub const DEFAULT_MAX_MEMORY_BYTES: usize = 32 * 1024 * 1024;

/// Hard ceiling for in-memory chunk cache budgets (512 MiB).
const HARD_MAX_MEMORY_BYTES: usize = 512 * 1024 * 1024;

/// Default maximum number of chunks held in memory simultaneously.
pub const DEFAULT_MAX_CHUNKS: usize = 256;

/// Hard ceiling on chunk entry count to prevent metadata bloat.
const HARD_MAX_CHUNKS: usize = 16_384;

/// Default maximum disk spill budget when disk caching is enabled (128 MiB).
pub const DEFAULT_MAX_DISK_BYTES: u64 = 128 * 1024 * 1024;

static NEXT_CACHE_NAMESPACE: AtomicU64 = AtomicU64::new(1);

/// Configuration for [`ChunkCache`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChunkCacheConfig {
    /// Fixed byte alignment of each cached chunk.
    pub chunk_size: usize,
    /// Strict byte ceiling for in-memory cached chunks.
    pub max_memory_bytes: usize,
    /// Strict entry ceiling for in-memory cached chunks.
    pub max_chunks: usize,
    /// Optional directory for spilling evicted chunks to local disk. `None` by default (zero local
    /// file copy).
    pub disk_cache_dir: Option<PathBuf>,
    /// Strict byte ceiling for spilled disk chunks when `disk_cache_dir` is `Some`.
    pub max_disk_bytes: u64,
    /// When `true` (default), already-cached chunks remain readable while the transport is
    /// reconnecting or offline.
    pub stale_while_offline: bool,
}

impl Default for ChunkCacheConfig {
    fn default() -> Self {
        Self {
            chunk_size: DEFAULT_CHUNK_SIZE,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
            max_chunks: DEFAULT_MAX_CHUNKS,
            disk_cache_dir: None,
            max_disk_bytes: DEFAULT_MAX_DISK_BYTES,
            stale_while_offline: true,
        }
    }
}

#[cold]
#[inline(never)]
pub(super) fn invalid_config(args: std::fmt::Arguments<'_>) -> RemoteError {
    RemoteError::InvalidConfig(std::fmt::format(args))
}

impl ChunkCacheConfig {
    /// Validates all chunk and budget bounds.
    pub fn validate(&self) -> Result<(), RemoteError> {
        if !(MIN_CHUNK_SIZE..=MAX_CHUNK_SIZE).contains(&self.chunk_size) {
            return Err(invalid_config(format_args!(
                "chunk_size {} must be within [{MIN_CHUNK_SIZE}, {MAX_CHUNK_SIZE}]",
                self.chunk_size
            )));
        }
        if !(self.chunk_size..=HARD_MAX_MEMORY_BYTES).contains(&self.max_memory_bytes) {
            return Err(invalid_config(format_args!(
                "max_memory_bytes {} must be within [{}, {HARD_MAX_MEMORY_BYTES}]",
                self.max_memory_bytes, self.chunk_size
            )));
        }
        if !(1..=HARD_MAX_CHUNKS).contains(&self.max_chunks) {
            return Err(invalid_config(format_args!(
                "max_chunks {} must be within [1, {HARD_MAX_CHUNKS}]",
                self.max_chunks
            )));
        }
        if self.disk_cache_dir.is_some() && self.max_disk_bytes < self.chunk_size as u64 {
            return Err(invalid_config(format_args!(
                "max_disk_bytes {} must be at least chunk_size {}",
                self.max_disk_bytes, self.chunk_size
            )));
        }
        Ok(())
    }
}

/// Snapshot of [`ChunkCache`] occupancy and hit/eviction counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChunkCacheStats {
    /// Bytes currently held in memory.
    pub memory_bytes: usize,
    /// Number of chunks currently held in memory.
    pub memory_chunks: usize,
    /// Bytes currently held in the optional disk spill directory.
    pub disk_bytes: u64,
    /// Number of chunks currently stored in the optional disk spill directory.
    pub disk_chunks: usize,
    /// Cache reads satisfied directly from memory.
    pub memory_hits: u64,
    /// Cache reads satisfied by promoting a spilled chunk from disk.
    pub disk_hits: u64,
    /// Cache lookups that missed both memory and disk.
    pub misses: u64,
    /// Number of in-memory chunks evicted due to byte or count ceilings.
    pub evictions: u64,
    /// Number of disk chunks evicted due to the disk byte ceiling.
    pub disk_evictions: u64,
    /// Number of full cache invalidations performed.
    pub invalidations: u64,
}

impl ChunkCacheStats {
    /// Total hits across memory and disk.
    #[must_use]
    pub const fn total_hits(&self) -> u64 {
        self.memory_hits.saturating_add(self.disk_hits)
    }

    /// Fraction of lookups served from cache in `[0.0, 1.0]`, or `0.0` before any lookups.
    #[must_use]
    pub fn hit_rate(&self) -> f64 {
        let hits = self.total_hits();
        let total = hits.saturating_add(self.misses);
        if total == 0 {
            0.0
        } else {
            hits as f64 / total as f64
        }
    }
}

/// Result of attempting to insert a chunk into [`ChunkCache`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChunkInsertOutcome {
    /// Inserted as a new entry (evicting older entries if needed).
    Inserted,
    /// Replaced an existing entry at the same chunk index.
    Replaced,
    /// Rejected because the single chunk exceeded `max_memory_bytes`.
    TooLarge,
}

#[derive(Clone, Debug)]
struct MemEntry {
    data: Arc<[u8]>,
    last_tick: u64,
}

#[derive(Clone, Debug)]
struct DiskEntry {
    path: PathBuf,
    len: u64,
    last_tick: u64,
}

#[derive(Debug)]
struct DiskStore {
    dir: PathBuf,
    namespace: String,
    max_bytes: u64,
    bytes: u64,
    tmp_seq: u64,
    entries: HashMap<u64, DiskEntry>,
    lru: BTreeMap<u64, u64>,
}

impl DiskStore {
    fn new(dir: PathBuf, namespace: String, max_bytes: u64) -> Result<Self, RemoteError> {
        fs::create_dir_all(&dir).map_err(|err| {
            RemoteError::DiskCache(format!(
                "failed to create disk cache directory '{}': {err}",
                dir.display()
            ))
        })?;
        Ok(Self {
            dir,
            namespace,
            max_bytes,
            bytes: 0,
            tmp_seq: 0,
            entries: HashMap::new(),
            lru: BTreeMap::new(),
        })
    }

    fn chunk_path(&self, chunk_index: u64) -> PathBuf {
        self.dir.join(format!("rune_chunk_{}_{chunk_index:016x}.bin", self.namespace))
    }

    fn temp_path(&mut self, chunk_index: u64) -> PathBuf {
        self.tmp_seq = self.tmp_seq.wrapping_add(1);
        self.dir.join(format!(
            ".rune_chunk_{}_{chunk_index:016x}_{:08x}.tmp",
            self.namespace, self.tmp_seq
        ))
    }

    fn contains(&self, chunk_index: u64) -> bool {
        self.entries.contains_key(&chunk_index)
    }

    fn write_chunk(&mut self, chunk_index: u64, data: &[u8], tick: u64) -> u64 {
        let len = data.len() as u64;
        if len > self.max_bytes {
            return 0;
        }

        let mut evicted = 0u64;
        if let Some(old) = self.entries.remove(&chunk_index) {
            let _removed_tick = self.lru.remove(&old.last_tick);
            self.bytes = self.bytes.saturating_sub(old.len);
            remove_file_quiet(&old.path);
        }

        while self.bytes.saturating_add(len) > self.max_bytes {
            let Some((_, oldest_idx)) = self.lru.pop_first() else {
                break;
            };
            if let Some(old) = self.entries.remove(&oldest_idx) {
                self.bytes = self.bytes.saturating_sub(old.len);
                remove_file_quiet(&old.path);
                evicted += 1;
            }
        }

        let tmp = self.temp_path(chunk_index);
        let final_path = self.chunk_path(chunk_index);
        if write_temp_file(&tmp, data).is_err() {
            return evicted;
        }
        if fs::rename(&tmp, &final_path).is_err() {
            remove_file_quiet(&tmp);
            return evicted;
        }

        self.bytes = self.bytes.saturating_add(len);
        self.entries.insert(chunk_index, DiskEntry { path: final_path, len, last_tick: tick });
        self.lru.insert(tick, chunk_index);
        evicted
    }

    fn read_chunk(&mut self, chunk_index: u64, tick: u64) -> Option<Arc<[u8]>> {
        let (path, expected_len) = {
            let entry = self.entries.get(&chunk_index)?;
            (entry.path.clone(), entry.len)
        };
        match read_bounded_regular_file(&path, expected_len) {
            Ok(bytes) => {
                if let Some(entry) = self.entries.get_mut(&chunk_index) {
                    let old_tick = entry.last_tick;
                    entry.last_tick = tick;
                    let _removed_tick = self.lru.remove(&old_tick);
                    self.lru.insert(tick, chunk_index);
                }
                Some(Arc::from(bytes))
            }
            Err(_) => {
                // File vanished, is not a regular file, or changed length externally; prune stale
                // index entry so callers re-fetch from origin.
                if let Some(stale) = self.entries.remove(&chunk_index) {
                    let _removed_tick = self.lru.remove(&stale.last_tick);
                    self.bytes = self.bytes.saturating_sub(stale.len);
                }
                None
            }
        }
    }

    fn clear(&mut self) {
        for (_, entry) in self.entries.drain() {
            remove_file_quiet(&entry.path);
        }
        self.lru.clear();
        self.bytes = 0;
    }
}

impl Drop for DiskStore {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Bounded LRU chunk cache with optional bounded disk spill.
///
/// Enforces `memory_bytes <= config.max_memory_bytes` and `memory_chunks <= config.max_chunks` at
/// all times. When `config.disk_cache_dir` is configured, evicted chunks spill to scoped,
/// path-traversal-safe files capped by `config.max_disk_bytes` and are cleaned up on invalidation
/// or drop.
#[derive(Debug)]
pub struct ChunkCache {
    config: ChunkCacheConfig,
    tick: u64,
    memory_bytes: usize,
    chunks: HashMap<u64, MemEntry>,
    lru: BTreeMap<u64, u64>,
    disk: Option<DiskStore>,
    stats: ChunkCacheStats,
}

impl ChunkCache {
    /// Creates a new bounded chunk cache for `cache_key` (used only to derive an opaque hex spill
    /// namespace when disk caching is enabled).
    pub fn new(config: ChunkCacheConfig, cache_key: &str) -> Result<Self, RemoteError> {
        config.validate()?;
        let disk = match &config.disk_cache_dir {
            Some(dir) => {
                let ns = make_namespace_hex(cache_key);
                Some(DiskStore::new(dir.clone(), ns, config.max_disk_bytes)?)
            }
            None => None,
        };
        Ok(Self {
            config,
            tick: 0,
            memory_bytes: 0,
            chunks: HashMap::new(),
            lru: BTreeMap::new(),
            disk,
            stats: ChunkCacheStats::default(),
        })
    }

    /// Active cache configuration.
    #[must_use]
    pub fn config(&self) -> &ChunkCacheConfig {
        &self.config
    }

    /// Configured fixed chunk size in bytes.
    #[must_use]
    pub const fn chunk_size(&self) -> usize {
        self.config.chunk_size
    }

    /// Returns `true` if `chunk_index` is present in memory or disk spill (does not touch LRU).
    #[must_use]
    pub fn contains(&self, chunk_index: u64) -> bool {
        self.chunks.contains_key(&chunk_index)
            || self.disk.as_ref().is_some_and(|disk| disk.contains(chunk_index))
    }

    /// Returns `true` if `chunk_index` is currently resident in memory.
    #[must_use]
    pub fn contains_in_memory(&self, chunk_index: u64) -> bool {
        self.chunks.contains_key(&chunk_index)
    }

    /// Returns `true` if at least one chunk is currently cached in memory or on disk.
    #[must_use]
    pub fn has_cached_chunks(&self) -> bool {
        !self.chunks.is_empty() || self.disk.as_ref().is_some_and(|d| !d.entries.is_empty())
    }

    /// Snapshot of current occupancy and hit/miss/eviction metrics.
    #[must_use]
    pub fn stats(&self) -> ChunkCacheStats {
        let mut s = self.stats;
        s.memory_bytes = self.memory_bytes;
        s.memory_chunks = self.chunks.len();
        if let Some(disk) = &self.disk {
            s.disk_bytes = disk.bytes;
            s.disk_chunks = disk.entries.len();
        } else {
            s.disk_bytes = 0;
            s.disk_chunks = 0;
        }
        s
    }

    /// Retrieves `chunk_index`, promoting from disk spill if necessary and updating LRU recency.
    pub fn get(&mut self, chunk_index: u64) -> Option<Arc<[u8]>> {
        if let Some(entry) = self.chunks.get_mut(&chunk_index) {
            self.tick = self.tick.wrapping_add(1);
            let new_tick = self.tick;
            let old_tick = entry.last_tick;
            entry.last_tick = new_tick;
            let _removed_tick = self.lru.remove(&old_tick);
            self.lru.insert(new_tick, chunk_index);
            self.stats.memory_hits = self.stats.memory_hits.saturating_add(1);
            return Some(Arc::clone(&entry.data));
        }

        let disk_tick = self.next_tick();
        let promoted = self.disk.as_mut().and_then(|disk| disk.read_chunk(chunk_index, disk_tick));
        if let Some(data) = promoted {
            self.stats.disk_hits = self.stats.disk_hits.saturating_add(1);
            let _outcome = self.insert_memory_only(chunk_index, Arc::clone(&data));
            return Some(data);
        }

        self.stats.misses = self.stats.misses.saturating_add(1);
        None
    }

    /// Inserts `data` for `chunk_index`, evicting least-recently-used entries as needed to stay
    /// within strict memory byte and chunk count ceilings.
    pub fn insert(&mut self, chunk_index: u64, data: Arc<[u8]>) -> ChunkInsertOutcome {
        self.insert_memory_only(chunk_index, data)
    }

    /// Drops all in-memory and disk-spilled chunks (for example on validator mismatch or explicit
    /// reset).
    pub fn invalidate_all(&mut self) {
        self.chunks.clear();
        self.lru.clear();
        self.memory_bytes = 0;
        if let Some(disk) = &mut self.disk {
            disk.clear();
        }
        self.stats.invalidations = self.stats.invalidations.saturating_add(1);
    }

    fn insert_memory_only(&mut self, chunk_index: u64, data: Arc<[u8]>) -> ChunkInsertOutcome {
        let len = data.len();
        if len > self.config.max_memory_bytes {
            return ChunkInsertOutcome::TooLarge;
        }

        let replaced = if let Some(existing) = self.chunks.remove(&chunk_index) {
            let _removed_tick = self.lru.remove(&existing.last_tick);
            self.memory_bytes = self.memory_bytes.saturating_sub(existing.data.len());
            true
        } else {
            false
        };

        while self.memory_bytes.saturating_add(len) > self.config.max_memory_bytes
            || self.chunks.len() >= self.config.max_chunks
        {
            let Some((_, oldest_idx)) = self.lru.pop_first() else {
                break;
            };
            if let Some(evicted) = self.chunks.remove(&oldest_idx) {
                self.memory_bytes = self.memory_bytes.saturating_sub(evicted.data.len());
                self.stats.evictions = self.stats.evictions.saturating_add(1);
                let spill_tick = self.next_tick();
                if let Some(disk) = &mut self.disk {
                    let disk_ev = disk.write_chunk(oldest_idx, &evicted.data, spill_tick);
                    self.stats.disk_evictions = self.stats.disk_evictions.saturating_add(disk_ev);
                }
            }
        }

        let tick = self.next_tick();
        self.memory_bytes = self.memory_bytes.saturating_add(len);
        self.chunks.insert(chunk_index, MemEntry { data, last_tick: tick });
        self.lru.insert(tick, chunk_index);

        if replaced {
            ChunkInsertOutcome::Replaced
        } else {
            ChunkInsertOutcome::Inserted
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }
}

fn make_namespace_hex(key: &str) -> String {
    let seq = NEXT_CACHE_NAMESPACE.fetch_add(1, Ordering::Relaxed);
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in key.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}_{seq:08x}")
}

fn write_temp_file(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    if let Err(err) = file.write_all(data) {
        drop(file);
        remove_file_quiet(path);
        return Err(err);
    }
    Ok(())
}

fn read_bounded_regular_file(path: &Path, expected_len: u64) -> io::Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "disk cache entry is not a regular file",
        ));
    }
    let file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "opened disk cache entry is not a regular file",
        ));
    }
    let expected_usize = usize::try_from(expected_len).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidData, "disk cache entry length overflows usize")
    })?;
    let mut bytes = Vec::with_capacity(expected_usize);
    let _read = file.take(expected_len.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() != expected_usize {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "disk cache entry length mismatch",
        ));
    }
    Ok(bytes)
}

fn remove_file_quiet(path: &Path) {
    if fs::remove_file(path).is_err() {}
}
