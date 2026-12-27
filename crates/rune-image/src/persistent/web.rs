//! Browser IndexedDB backend for [`super::PersistentCache`] with bounded in-memory fallback when
//! IndexedDB is blocked (for example in private browsing) or quota-exceeded.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use js_sys::{ArrayBuffer, Uint8Array};
use rune_core::web_promise::JsFuture;
use wasm_bindgen::JsCast as _;

use super::{
    CacheKey, CachedEntry, CachedMeta, HEADER_BYTES, MAX_META_STRINGS_BYTES, MemCache,
    PersistentCacheConfig, PersistentCacheStats, decode_entry, encode_entry, key_to_hex,
    now_unix_secs,
};

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
#[wasm_bindgen::prelude::wasm_bindgen(module = "/src/persistent/idb.js")]
extern "C" {
    #[wasm_bindgen(js_name = idbGet)]
    fn idb_get(db_name: &str, key_hex: &str) -> js_sys::Promise;
    #[wasm_bindgen(js_name = idbPut)]
    fn idb_put(
        db_name: &str,
        key_hex: &str,
        bytes: &[u8],
        payload_bytes: f64,
        max_bytes: f64,
        max_entries: u32,
    ) -> js_sys::Promise;
    #[wasm_bindgen(js_name = idbDelete)]
    fn idb_delete(db_name: &str, key_hex: &str) -> js_sys::Promise;
    #[wasm_bindgen(js_name = idbClear)]
    fn idb_clear(db_name: &str) -> js_sys::Promise;
}

#[derive(Default)]
struct WebState {
    mem: MemCache,
    /// Keys deleted or evicted from memory whose IndexedDB delete failed, is pending, or has not
    /// been run synchronously. Checked before IndexedDB so stale IDB records cannot resurrect.
    tombstones: HashSet<CacheKey>,
    /// Monotonic sequence number for ordering concurrent async writes/deletes/clears.
    seq: u64,
    /// Latest mutation sequence per key with an in-flight async operation.
    key_seq: HashMap<CacheKey, u64>,
    /// Sequence of the most recent `clear`.
    clear_seq: u64,
    /// `true` while an IndexedDB clear is pending or failed (or after `clear_sync`).
    idb_cleared_pending: bool,
    /// Keys confirmed written to IndexedDB after `idb_cleared_pending` was set.
    written_since_clear: HashSet<CacheKey>,
    hits: u64,
    misses: u64,
    corruptions: u64,
}

impl WebState {
    fn next_seq(&mut self) -> u64 {
        self.seq = self.seq.wrapping_add(1).max(1);
        self.seq
    }

    fn invalidate_in_flight(&mut self, key: CacheKey) {
        let seq = self.next_seq();
        if let Some(slot) = self.key_seq.get_mut(&key) {
            *slot = seq;
        }
    }

    fn is_current_op(&self, key: CacheKey, seq: u64) -> bool {
        seq > self.clear_seq && self.key_seq.get(&key) == Some(&seq)
    }

    fn hidden_in_idb(&self, key: CacheKey) -> bool {
        self.tombstones.contains(&key)
            || (self.idb_cleared_pending && !self.written_since_clear.contains(&key))
    }

    fn put_mem(&mut self, key: CacheKey, entry: CachedEntry, config: PersistentCacheConfig) {
        self.tombstones.remove(&key);
        let evicted = self.mem.put_evicting(key, entry, config);
        for vk in evicted {
            self.tombstones.insert(vk);
            self.written_since_clear.remove(&vk);
        }
        if !self.mem.map.contains_key(&key) {
            // Entry could not stay in memory (e.g. exceeded fallback cap); prevent an older IDB
            // entry from shadowing this newer write.
            self.tombstones.insert(key);
            self.written_since_clear.remove(&key);
        }
    }
}

#[derive(Clone)]
pub(super) struct WebStore {
    db_name: Arc<str>,
    config: PersistentCacheConfig,
    state: Arc<Mutex<WebState>>,
}

impl WebStore {
    pub(super) fn open(app_id: &str, namespace: &str, config: PersistentCacheConfig) -> Self {
        Self {
            db_name: Arc::from(format!("rune-cache:{app_id}:{namespace}")),
            config,
            state: Arc::new(Mutex::new(WebState::default())),
        }
    }

    fn max_encoded_file_bytes(&self) -> u64 {
        (HEADER_BYTES as u64)
            .saturating_add(MAX_META_STRINGS_BYTES as u64)
            .saturating_add(self.config.max_entry_bytes.min(self.config.max_bytes))
    }

    pub(super) fn stats(&self) -> PersistentCacheStats {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        PersistentCacheStats {
            entries: st.mem.map.len(),
            bytes: st.mem.total_bytes,
            hits: st.hits,
            misses: st.misses,
            evictions: st.mem.evictions,
            corruptions: st.corruptions,
        }
    }

    pub(super) fn get_sync(&self, key: CacheKey) -> Option<CachedEntry> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let hit = if st.tombstones.contains(&key) {
            None
        } else {
            st.mem.get(key)
        };
        if hit.is_some() {
            st.hits = st.hits.saturating_add(1);
        } else {
            st.misses = st.misses.saturating_add(1);
        }
        hit
    }

    pub(super) fn put_sync(&self, key: CacheKey, bytes: &[u8], meta: CachedMeta) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.invalidate_in_flight(key);
        st.put_mem(
            key,
            CachedEntry {
                bytes: Arc::from(bytes),
                meta,
            },
            self.config,
        );
    }

    pub(super) fn touch_meta_sync(
        &self,
        key: CacheKey,
        etag: Option<&str>,
        last_modified: Option<&str>,
        cache_control: Option<&str>,
    ) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.tombstones.contains(&key) {
            return false;
        }
        let Some(mut entry) = st.mem.get(key) else {
            return false;
        };
        st.invalidate_in_flight(key);
        if !entry.meta.apply_revalidation(
            etag,
            last_modified,
            cache_control,
            self.config.default_ttl,
            now_unix_secs(),
        ) {
            st.mem.remove(key);
            st.tombstones.insert(key);
            st.written_since_clear.remove(&key);
            return false;
        }
        st.put_mem(key, entry, self.config);
        true
    }

    pub(super) fn remove_sync(&self, key: CacheKey) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.invalidate_in_flight(key);
        let removed = st.mem.remove(key);
        st.tombstones.insert(key);
        st.written_since_clear.remove(&key);
        removed
    }

    pub(super) fn clear_sync(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let seq = st.next_seq();
        st.clear_seq = seq;
        st.mem.clear();
        st.tombstones.clear();
        st.key_seq.clear();
        st.written_since_clear.clear();
        st.idb_cleared_pending = true;
    }

    pub(super) async fn get_async(&self, key: CacheKey) -> Option<CachedEntry> {
        let read_seq = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            // Check tombstones and memory overrides *before* IndexedDB so a newer memory fallback
            // or deleted key can never be shadowed by an older IndexedDB record.
            if st.tombstones.contains(&key) {
                st.misses = st.misses.saturating_add(1);
                return None;
            }
            if let Some(entry) = st.mem.get(key) {
                st.hits = st.hits.saturating_add(1);
                return Some(entry);
            }
            if st.idb_cleared_pending && !st.written_since_clear.contains(&key) {
                st.misses = st.misses.saturating_add(1);
                return None;
            }
            st.seq
        };
        let hex = key_to_hex(key);
        if let Ok(val) = JsFuture::from(idb_get(&self.db_name, &hex)).await
            && !val.is_null()
            && !val.is_undefined()
        {
            let arr = match val.dyn_into::<Uint8Array>() {
                Ok(a) => Some(a),
                Err(other) => other
                    .dyn_into::<ArrayBuffer>()
                    .ok()
                    .map(|buf| Uint8Array::new(&buf)),
            };
            let max_file = self.max_encoded_file_bytes();
            let valid_arr = arr.filter(|a| {
                let len = u64::from(a.byte_length());
                len >= HEADER_BYTES as u64 && len <= max_file
            });
            let Some(arr) = valid_arr else {
                let stale_read = {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.seq != read_seq {
                        st.misses = st.misses.saturating_add(1);
                        true
                    } else {
                        st.corruptions = st.corruptions.saturating_add(1);
                        st.misses = st.misses.saturating_add(1);
                        false
                    }
                };
                if !stale_read {
                    JsFuture::from(idb_delete(&self.db_name, &hex)).await.ok();
                }
                return None;
            };
            let raw = arr.to_vec();
            let decoded = decode_entry(&raw, key, self.config.max_entry_bytes);
            {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.tombstones.contains(&key) {
                    st.misses = st.misses.saturating_add(1);
                    return None;
                }
                if let Some(newer) = st.mem.get(key) {
                    st.hits = st.hits.saturating_add(1);
                    return Some(newer);
                }
                if st.clear_seq > read_seq || st.hidden_in_idb(key) {
                    st.misses = st.misses.saturating_add(1);
                    return None;
                }
                if let Some(entry) = decoded {
                    st.hits = st.hits.saturating_add(1);
                    return Some(entry);
                }
            }
            let stale_read = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.seq != read_seq {
                    st.misses = st.misses.saturating_add(1);
                    true
                } else {
                    st.corruptions = st.corruptions.saturating_add(1);
                    st.misses = st.misses.saturating_add(1);
                    false
                }
            };
            if !stale_read {
                JsFuture::from(idb_delete(&self.db_name, &hex)).await.ok();
            }
            return None;
        }
        self.get_sync(key)
    }

    pub(super) async fn put_async(&self, key: CacheKey, bytes: &[u8], meta: CachedMeta) -> bool {
        let encoded = encode_entry(key, bytes, &meta);
        let seq = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let seq = st.next_seq();
            st.key_seq.insert(key, seq);
            st.put_mem(
                key,
                CachedEntry {
                    bytes: Arc::from(bytes),
                    meta,
                },
                self.config,
            );
            seq
        };
        let hex = key_to_hex(key);
        let max_entries = u32::try_from(self.config.max_entries).unwrap_or(u32::MAX);
        let stored = JsFuture::from(idb_put(
            &self.db_name,
            &hex,
            &encoded,
            bytes.len() as f64,
            self.config.max_bytes as f64,
            max_entries,
        ))
        .await
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.is_current_op(key, seq) {
            st.key_seq.remove(&key);
            if stored {
                st.mem.remove(key);
                st.tombstones.remove(&key);
                if st.idb_cleared_pending {
                    st.written_since_clear.insert(key);
                }
            } else if !st.mem.map.contains_key(&key) {
                st.tombstones.insert(key);
                st.written_since_clear.remove(&key);
            }
        }
        true
    }

    pub(super) async fn touch_meta_async(
        &self,
        key: CacheKey,
        etag: Option<&str>,
        last_modified: Option<&str>,
        cache_control: Option<&str>,
    ) -> bool {
        let Some(mut entry) = self.get_async(key).await else {
            return false;
        };
        if !entry.meta.apply_revalidation(
            etag,
            last_modified,
            cache_control,
            self.config.default_ttl,
            now_unix_secs(),
        ) {
            let _ = self.remove_async(key).await;
            return false;
        }
        self.put_async(key, &entry.bytes, entry.meta).await
    }

    pub(super) async fn remove_async(&self, key: CacheKey) -> bool {
        let (seq, mem_removed) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let seq = st.next_seq();
            st.key_seq.insert(key, seq);
            // Always remove from memory and install a tombstone before awaiting IndexedDB so
            // short-circuiting cannot leave a stale memory copy and concurrent reads see removal.
            let mem_removed = st.mem.remove(key);
            st.tombstones.insert(key);
            st.written_since_clear.remove(&key);
            (seq, mem_removed)
        };
        let hex = key_to_hex(key);
        let idb_res = JsFuture::from(idb_delete(&self.db_name, &hex))
            .await
            .ok()
            .and_then(|v| v.as_bool());
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.is_current_op(key, seq) {
            st.key_seq.remove(&key);
            if idb_res.is_some() {
                st.tombstones.remove(&key);
            }
        }
        idb_res.unwrap_or(false) || mem_removed
    }

    pub(super) async fn clear_async(&self) {
        let seq = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let seq = st.next_seq();
            st.clear_seq = seq;
            st.mem.clear();
            st.tombstones.clear();
            st.key_seq.clear();
            st.written_since_clear.clear();
            st.idb_cleared_pending = true;
            seq
        };
        let cleared = JsFuture::from(idb_clear(&self.db_name))
            .await
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if cleared {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.clear_seq == seq {
                st.idb_cleared_pending = false;
                st.written_since_clear.clear();
            }
        }
    }
}
