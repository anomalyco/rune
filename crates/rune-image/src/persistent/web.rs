//! Browser IndexedDB backend for [`super::PersistentCache`] with bounded in-memory fallback when
//! IndexedDB is blocked (for example in private browsing) or quota-exceeded.

#![forbid(unsafe_code)]

use std::sync::{Arc, Mutex};

use js_sys::Uint8Array;
use rune_core::web_promise::JsFuture;

use super::{
    CacheKey, CachedEntry, CachedMeta, MemCache, PersistentCacheConfig, PersistentCacheStats,
    decode_entry, encode_entry, key_to_hex, now_unix_secs,
};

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
struct WebCounters {
    hits: u64,
    misses: u64,
    corruptions: u64,
}

#[derive(Clone)]
pub(super) struct WebStore {
    db_name: Arc<str>,
    config: PersistentCacheConfig,
    mem: Arc<Mutex<MemCache>>,
    counters: Arc<Mutex<WebCounters>>,
}

impl WebStore {
    pub(super) fn open(app_id: &str, namespace: &str, config: PersistentCacheConfig) -> Self {
        Self {
            db_name: Arc::from(format!("rune-cache:{app_id}:{namespace}")),
            config,
            mem: Arc::new(Mutex::new(MemCache::default())),
            counters: Arc::new(Mutex::new(WebCounters::default())),
        }
    }

    pub(super) fn stats(&self) -> PersistentCacheStats {
        let c = self.counters.lock().unwrap_or_else(|e| e.into_inner());
        let m = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        PersistentCacheStats {
            entries: m.map.len(),
            bytes: m.total_bytes,
            hits: c.hits,
            misses: c.misses,
            evictions: m.evictions,
            corruptions: c.corruptions,
        }
    }

    pub(super) fn get_sync(&self, key: CacheKey) -> Option<CachedEntry> {
        let hit = self.mem.lock().unwrap_or_else(|e| e.into_inner()).get(key);
        let mut c = self.counters.lock().unwrap_or_else(|e| e.into_inner());
        if hit.is_some() {
            c.hits = c.hits.saturating_add(1);
        } else {
            c.misses = c.misses.saturating_add(1);
        }
        hit
    }

    pub(super) fn put_sync(&self, key: CacheKey, bytes: &[u8], meta: CachedMeta) {
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).put(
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
        let mut m = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut entry) = m.get(key) else {
            return false;
        };
        if !entry.meta.apply_revalidation(
            etag,
            last_modified,
            cache_control,
            self.config.default_ttl,
            now_unix_secs(),
        ) {
            m.remove(key);
            return false;
        }
        m.put(key, entry, self.config);
        true
    }

    pub(super) fn remove_sync(&self, key: CacheKey) -> bool {
        self.mem
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key)
    }

    pub(super) fn clear_sync(&self) {
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    pub(super) async fn get_async(&self, key: CacheKey) -> Option<CachedEntry> {
        let hex = key_to_hex(key);
        if let Ok(val) = JsFuture::from(idb_get(&self.db_name, &hex)).await
            && !val.is_null()
            && !val.is_undefined()
        {
            let raw = Uint8Array::new(&val).to_vec();
            if let Some(entry) = decode_entry(&raw, key, self.config.max_entry_bytes) {
                let mut c = self.counters.lock().unwrap_or_else(|e| e.into_inner());
                c.hits = c.hits.saturating_add(1);
                return Some(entry);
            }
            JsFuture::from(idb_delete(&self.db_name, &hex)).await.ok();
            let mut c = self.counters.lock().unwrap_or_else(|e| e.into_inner());
            c.corruptions = c.corruptions.saturating_add(1);
            c.misses = c.misses.saturating_add(1);
            return None;
        }
        self.get_sync(key)
    }

    pub(super) async fn put_async(&self, key: CacheKey, bytes: &[u8], meta: CachedMeta) -> bool {
        let encoded = encode_entry(key, bytes, &meta);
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
        if stored {
            self.remove_sync(key);
        } else {
            self.put_sync(key, bytes, meta);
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
        let hex = key_to_hex(key);
        let idb_removed = JsFuture::from(idb_delete(&self.db_name, &hex))
            .await
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        idb_removed || self.remove_sync(key)
    }

    pub(super) async fn clear_async(&self) {
        JsFuture::from(idb_clear(&self.db_name)).await.ok();
        self.clear_sync();
    }
}
