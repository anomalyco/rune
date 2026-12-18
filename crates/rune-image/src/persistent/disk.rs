//! Native/WASI atomic bounded disk backend for [`super::PersistentCache`].

#![forbid(unsafe_code)]

use core::time::Duration;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{ErrorKind, Read as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use super::{
    CacheKey, CachedEntry, CachedMeta, HEADER_BYTES, MAX_META_STRINGS_BYTES, PersistentCacheConfig,
    PersistentCacheError, PersistentCacheStats, decode_entry, decode_header, encode_entry,
    key_to_hex, now_unix_secs,
};

const MAX_SCAN_FILES: usize = 65_536;
const RESCAN_INTERVAL_PUTS: u32 = 64;

#[derive(Clone, Copy)]
struct IndexEntry {
    payload_bytes: u64,
    lru_seq: u64,
    mtime_secs: u64,
}

#[derive(Default)]
struct DiskState {
    scanned: bool,
    index: HashMap<CacheKey, IndexEntry>,
    total_bytes: u64,
    next_lru: u64,
    puts_since_scan: u32,
    stats: PersistentCacheStats,
}

#[derive(Clone)]
pub(super) struct DiskStore {
    inner: Arc<DiskInner>,
}

struct DiskInner {
    dir: PathBuf,
    config: PersistentCacheConfig,
    state: Mutex<DiskState>,
}

fn entry_path(root: &Path, key: CacheKey) -> PathBuf {
    let hex = key_to_hex(key);
    root.join(&hex[..2]).join(format!("{}.rnic", &hex[2..]))
}

fn is_two_lower_hex(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 2 && b.iter().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

fn parse_rnic_key(bucket: &str, file_name: &str) -> Option<CacheKey> {
    let stem = file_name.strip_suffix(".rnic")?;
    if !is_two_lower_hex(bucket) || stem.len() != 62 {
        return None;
    }
    let hex_nibble = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    let mut key = [0_u8; 32];
    let bb = bucket.as_bytes();
    key[0] = (hex_nibble(bb[0])? << 4) | hex_nibble(bb[1])?;
    let sb = stem.as_bytes();
    for i in 0..31 {
        key[i + 1] = (hex_nibble(sb[i * 2])? << 4) | hex_nibble(sb[i * 2 + 1])?;
    }
    Some(key)
}

fn file_mtime_secs(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

fn is_stale_tmp(
    meta: &fs::Metadata,
    now: rune_core::time::SystemTime,
    stale_age: Duration,
) -> bool {
    meta.modified()
        .ok()
        .and_then(|mtime| now.duration_since(mtime).ok())
        .is_some_and(|age| age >= stale_age)
}

fn touch_file_mtime(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return;
    }
    let now = rune_core::time::system_now();
    if let Ok(file) = fs::OpenOptions::new().write(true).open(path) {
        file.set_modified(now).ok();
    }
}

/// Unlinks a non-directory path, returning `true` only when this call removed the entry.
/// `ErrorKind::NotFound` (already removed by a sibling process) returns `false` quietly.
fn unlink_file(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_dir() {
        return false;
    }
    match fs::remove_file(path) {
        Ok(()) => true,
        Err(e) if e.kind() == ErrorKind::NotFound => false,
        Err(_) => false,
    }
}

fn write_atomic_file(path: &Path, encoded: &[u8], sync: bool) -> Result<(), PersistentCacheError> {
    if let Some(parent) = path.parent()
        && let Ok(meta) = fs::symlink_metadata(parent)
        && (meta.file_type().is_symlink() || !meta.is_dir())
    {
        return Err(PersistentCacheError::Io(
            "cache bucket path is not a regular directory".into(),
        ));
    }
    if let Ok(meta) = fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        fs::remove_file(path).ok();
    }
    let res = if sync {
        rune_core::fs::write_atomic(path, encoded)
    } else {
        rune_core::fs::write_atomic_nosync(path, encoded)
    };
    res.map_err(|e| PersistentCacheError::Io(e.to_string()))
}

enum ReadOutcome {
    Hit(CachedEntry),
    Missing,
    Corrupt,
}

fn read_verified(path: &Path, key: CacheKey, max_entry_bytes: u64) -> ReadOutcome {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return ReadOutcome::Missing,
        Err(_) => return ReadOutcome::Corrupt,
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return ReadOutcome::Corrupt;
    }
    let max_file = (HEADER_BYTES as u64)
        .saturating_add(MAX_META_STRINGS_BYTES as u64)
        .saturating_add(max_entry_bytes);
    if meta.len() < HEADER_BYTES as u64 || meta.len() > max_file {
        return ReadOutcome::Corrupt;
    }
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return ReadOutcome::Missing,
        Err(_) => return ReadOutcome::Corrupt,
    };
    let Ok(hmeta) = file.metadata() else {
        return ReadOutcome::Corrupt;
    };
    if !hmeta.is_file() || hmeta.len() > max_file {
        return ReadOutcome::Corrupt;
    }
    let mut raw = Vec::with_capacity((hmeta.len() as usize).min(64 * 1024));
    if file
        .take(max_file.saturating_add(1))
        .read_to_end(&mut raw)
        .is_err()
    {
        return ReadOutcome::Corrupt;
    }
    match decode_entry(&raw, key, max_entry_bytes) {
        Some(entry) => ReadOutcome::Hit(entry),
        None => ReadOutcome::Corrupt,
    }
}

fn record_index_entry(st: &mut DiskState, key: CacheKey, payload_bytes: u64, mtime_secs: u64) {
    if let Some(old) = st.index.remove(&key) {
        st.total_bytes = st.total_bytes.saturating_sub(old.payload_bytes);
    }
    st.next_lru = st.next_lru.wrapping_add(1);
    let seq = st.next_lru;
    st.index.insert(
        key,
        IndexEntry {
            payload_bytes,
            lru_seq: seq,
            mtime_secs,
        },
    );
    st.total_bytes = st.total_bytes.saturating_add(payload_bytes);
    st.stats.entries = st.index.len();
    st.stats.bytes = st.total_bytes;
}

impl DiskStore {
    pub(super) fn open(
        dir: PathBuf,
        config: PersistentCacheConfig,
    ) -> Result<Self, PersistentCacheError> {
        if dir.as_os_str().is_empty() {
            return Err(PersistentCacheError::InvalidNamespace);
        }
        if let Ok(meta) = fs::symlink_metadata(&dir) {
            if meta.file_type().is_symlink() {
                return Err(PersistentCacheError::Unavailable(
                    "cache directory must not be a symlink".into(),
                ));
            }
            if !meta.is_dir() {
                return Err(PersistentCacheError::Unavailable(
                    "cache path is not a directory".into(),
                ));
            }
        }
        Ok(Self {
            inner: Arc::new(DiskInner {
                dir,
                config,
                state: Mutex::new(DiskState::default()),
            }),
        })
    }

    fn is_zero_capacity(&self) -> bool {
        self.inner.config.max_bytes == 0 || self.inner.config.max_entries == 0
    }

    fn ensure_scanned(&self, st: &mut DiskState) {
        if st.scanned {
            return;
        }
        self.rescan(st);
        self.evict_to_budget(st, None);
    }

    /// Rebuilds the in-memory index from disk headers without disturbing active sibling writers:
    /// `.tmp` files are removed only once older than `stale_tmp_age`, `NotFound` races are
    /// ignored, and existing same-second in-memory `lru_seq` ordering is preserved while ordering
    /// externally updated entries by `accessed.max(mtime)`.
    fn rescan(&self, st: &mut DiskState) {
        st.scanned = true;
        st.puts_since_scan = 0;
        let prev_index = std::mem::take(&mut st.index);
        st.total_bytes = 0;
        let Ok(root_rd) = fs::read_dir(&self.inner.dir) else {
            st.stats.entries = 0;
            st.stats.bytes = 0;
            return;
        };
        let now = rune_core::time::system_now();
        let stale_tmp_age = self.inner.config.stale_tmp_age;
        let mut found: Vec<(u64, u64, CacheKey, u64)> = Vec::new();
        let mut seen_files = 0_usize;
        'buckets: for bucket_entry in root_rd.flatten() {
            let bname = bucket_entry.file_name();
            let Some(bstr) = bname.to_str() else {
                continue;
            };
            if !is_two_lower_hex(bstr) {
                continue;
            }
            let bpath = bucket_entry.path();
            let Ok(bmeta) = fs::symlink_metadata(&bpath) else {
                continue;
            };
            if bmeta.file_type().is_symlink() || !bmeta.is_dir() {
                continue;
            }
            let Ok(entries) = fs::read_dir(&bpath) else {
                continue;
            };
            for de in entries.flatten() {
                seen_files += 1;
                if seen_files > MAX_SCAN_FILES {
                    break 'buckets;
                }
                let fpath = de.path();
                let Ok(fmeta) = fs::symlink_metadata(&fpath) else {
                    continue;
                };
                if fmeta.file_type().is_symlink() || !fmeta.is_file() {
                    unlink_file(&fpath);
                    continue;
                }
                let fname = de.file_name();
                let Some(fstr) = fname.to_str() else {
                    unlink_file(&fpath);
                    continue;
                };
                if fstr.ends_with(".tmp") {
                    if is_stale_tmp(&fmeta, now, stale_tmp_age) {
                        unlink_file(&fpath);
                    }
                    continue;
                }
                let Some(expected_key) = parse_rnic_key(bstr, fstr) else {
                    unlink_file(&fpath);
                    st.stats.corruptions = st.stats.corruptions.saturating_add(1);
                    continue;
                };
                let mut hdr = [0_u8; HEADER_BYTES];
                let mut file = match File::open(&fpath) {
                    Ok(f) => f,
                    Err(e) if e.kind() == ErrorKind::NotFound => continue,
                    Err(_) => {
                        unlink_file(&fpath);
                        st.stats.corruptions = st.stats.corruptions.saturating_add(1);
                        continue;
                    }
                };
                let parsed = file
                    .read_exact(&mut hdr)
                    .ok()
                    .and_then(|()| decode_header(&hdr))
                    .filter(|&(k, _, plen)| {
                        k == expected_key && plen <= self.inner.config.max_entry_bytes
                    });
                let Some((key, accessed, payload_len)) = parsed else {
                    if unlink_file(&fpath) {
                        st.stats.corruptions = st.stats.corruptions.saturating_add(1);
                    }
                    continue;
                };
                let mtime = file_mtime_secs(&fmeta);
                let disk_ts = accessed.max(mtime);
                let prev_seq = prev_index
                    .get(&key)
                    .filter(|p| disk_ts <= p.mtime_secs)
                    .map_or(0, |p| p.lru_seq);
                let effective_ts = prev_index
                    .get(&key)
                    .map_or(disk_ts, |p| disk_ts.max(p.mtime_secs));
                found.push((effective_ts, prev_seq, key, payload_len));
            }
        }
        rune_core::sort::small_sort_unstable_by(&mut found, |a, b| a < b);
        st.next_lru = 0;
        for (effective_ts, _, key, payload_bytes) in found {
            st.next_lru = st.next_lru.wrapping_add(1);
            let seq = st.next_lru;
            st.index.insert(
                key,
                IndexEntry {
                    payload_bytes,
                    lru_seq: seq,
                    mtime_secs: effective_ts,
                },
            );
            st.total_bytes = st.total_bytes.saturating_add(payload_bytes);
        }
        st.stats.entries = st.index.len();
        st.stats.bytes = st.total_bytes;
    }

    fn evict_to_budget(&self, st: &mut DiskState, keep: Option<CacheKey>) {
        let max_bytes = self.inner.config.max_bytes;
        let max_entries = self.inner.config.max_entries;
        while st.index.len() > max_entries || st.total_bytes > max_bytes {
            let victim = st
                .index
                .iter()
                .filter(|(k, _)| keep != Some(**k))
                .min_by_key(|(_, e)| e.lru_seq)
                .map(|(k, _)| *k);
            let Some(vk) = victim else { break };
            if let Some(removed) = st.index.remove(&vk) {
                st.total_bytes = st.total_bytes.saturating_sub(removed.payload_bytes);
                if unlink_file(&entry_path(&self.inner.dir, vk)) {
                    st.stats.evictions = st.stats.evictions.saturating_add(1);
                }
            }
        }
        st.stats.entries = st.index.len();
        st.stats.bytes = st.total_bytes;
    }

    pub(super) fn stats(&self) -> PersistentCacheStats {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        self.ensure_scanned(&mut st);
        st.stats.entries = st.index.len();
        st.stats.bytes = st.total_bytes;
        st.stats
    }

    pub(super) fn get(&self, key: CacheKey) -> Option<CachedEntry> {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_zero_capacity() {
            st.stats.misses = st.stats.misses.saturating_add(1);
            return None;
        }
        self.ensure_scanned(&mut st);
        let path = entry_path(&self.inner.dir, key);
        match read_verified(&path, key, self.inner.config.max_entry_bytes) {
            ReadOutcome::Hit(mut entry) => {
                let now_secs = now_unix_secs();
                entry.meta.last_accessed_secs = now_secs;
                touch_file_mtime(&path);
                let payload_bytes = entry.bytes.len() as u64;
                if st.index.contains_key(&key) {
                    st.next_lru = st.next_lru.wrapping_add(1);
                    let seq = st.next_lru;
                    if let Some(slot) = st.index.get_mut(&key) {
                        slot.lru_seq = seq;
                        slot.mtime_secs = slot.mtime_secs.max(now_secs);
                    }
                } else {
                    record_index_entry(&mut st, key, payload_bytes, now_secs);
                }
                st.stats.hits = st.stats.hits.saturating_add(1);
                Some(entry)
            }
            ReadOutcome::Missing => {
                if let Some(old) = st.index.remove(&key) {
                    st.total_bytes = st.total_bytes.saturating_sub(old.payload_bytes);
                }
                st.stats.entries = st.index.len();
                st.stats.bytes = st.total_bytes;
                st.stats.misses = st.stats.misses.saturating_add(1);
                None
            }
            ReadOutcome::Corrupt => {
                let removed = unlink_file(&path);
                if let Some(old) = st.index.remove(&key) {
                    st.total_bytes = st.total_bytes.saturating_sub(old.payload_bytes);
                }
                st.stats.entries = st.index.len();
                st.stats.bytes = st.total_bytes;
                if removed {
                    st.stats.corruptions = st.stats.corruptions.saturating_add(1);
                }
                st.stats.misses = st.stats.misses.saturating_add(1);
                None
            }
        }
    }

    pub(super) fn put(
        &self,
        key: CacheKey,
        bytes: &[u8],
        meta: &CachedMeta,
    ) -> Result<bool, PersistentCacheError> {
        let encoded = encode_entry(key, bytes, meta);
        let payload_bytes = bytes.len() as u64;
        let path = entry_path(&self.inner.dir, key);
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        self.ensure_scanned(&mut st);
        write_atomic_file(&path, &encoded, self.inner.config.sync_writes)?;
        let now_secs = now_unix_secs().max(meta.last_accessed_secs);
        record_index_entry(&mut st, key, payload_bytes, now_secs);
        st.puts_since_scan = st.puts_since_scan.saturating_add(1);
        if st.index.len() > self.inner.config.max_entries
            || st.total_bytes > self.inner.config.max_bytes
            || st.puts_since_scan >= RESCAN_INTERVAL_PUTS
        {
            self.rescan(&mut st);
            self.evict_to_budget(&mut st, Some(key));
        }
        Ok(true)
    }

    pub(super) fn touch_meta(
        &self,
        key: CacheKey,
        etag: Option<&str>,
        last_modified: Option<&str>,
        cache_control: Option<&str>,
    ) -> Result<bool, PersistentCacheError> {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_zero_capacity() {
            return Ok(false);
        }
        self.ensure_scanned(&mut st);
        let path = entry_path(&self.inner.dir, key);
        let mut entry = match read_verified(&path, key, self.inner.config.max_entry_bytes) {
            ReadOutcome::Hit(entry) => entry,
            outcome => {
                if matches!(outcome, ReadOutcome::Corrupt) && unlink_file(&path) {
                    st.stats.corruptions = st.stats.corruptions.saturating_add(1);
                }
                if let Some(old) = st.index.remove(&key) {
                    st.total_bytes = st.total_bytes.saturating_sub(old.payload_bytes);
                }
                st.stats.entries = st.index.len();
                st.stats.bytes = st.total_bytes;
                return Ok(false);
            }
        };
        let now_secs = now_unix_secs();
        if !entry.meta.apply_revalidation(
            etag,
            last_modified,
            cache_control,
            self.inner.config.default_ttl,
            now_secs,
        ) {
            unlink_file(&path);
            if let Some(old) = st.index.remove(&key) {
                st.total_bytes = st.total_bytes.saturating_sub(old.payload_bytes);
            }
            st.stats.entries = st.index.len();
            st.stats.bytes = st.total_bytes;
            return Ok(false);
        }
        let encoded = encode_entry(key, &entry.bytes, &entry.meta);
        write_atomic_file(&path, &encoded, self.inner.config.sync_writes)?;
        record_index_entry(&mut st, key, entry.bytes.len() as u64, now_secs);
        Ok(true)
    }

    pub(super) fn remove(&self, key: CacheKey) -> bool {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        self.ensure_scanned(&mut st);
        let unlinked = unlink_file(&entry_path(&self.inner.dir, key));
        if let Some(old) = st.index.remove(&key) {
            st.total_bytes = st.total_bytes.saturating_sub(old.payload_bytes);
            st.stats.entries = st.index.len();
            st.stats.bytes = st.total_bytes;
            true
        } else {
            unlinked
        }
    }

    pub(super) fn clear(&self) -> Result<(), PersistentCacheError> {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.scanned = true;
        st.puts_since_scan = 0;
        st.index.clear();
        st.total_bytes = 0;
        st.stats.entries = 0;
        st.stats.bytes = 0;
        let Ok(root_rd) = fs::read_dir(&self.inner.dir) else {
            return Ok(());
        };
        let now = rune_core::time::system_now();
        let stale_tmp_age = self.inner.config.stale_tmp_age;
        for bucket_entry in root_rd.flatten() {
            let bname = bucket_entry.file_name();
            if bname.to_str().is_none_or(|s| !is_two_lower_hex(s)) {
                continue;
            }
            let bpath = bucket_entry.path();
            if let Ok(bm) = fs::symlink_metadata(&bpath)
                && !bm.file_type().is_symlink()
                && bm.is_dir()
                && let Ok(entries) = fs::read_dir(&bpath)
            {
                for de in entries.flatten() {
                    let fpath = de.path();
                    let is_tmp = de.file_name().to_str().is_some_and(|s| s.ends_with(".tmp"));
                    if is_tmp {
                        if let Ok(fm) = fs::symlink_metadata(&fpath)
                            && is_stale_tmp(&fm, now, stale_tmp_age)
                        {
                            unlink_file(&fpath);
                        }
                        continue;
                    }
                    unlink_file(&fpath);
                }
            }
        }
        Ok(())
    }
}
