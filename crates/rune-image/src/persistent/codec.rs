//! Binary `RNICACH1` envelope encoding/decoding, key/identifier validation, and the `wasm32`
//! bounded in-memory LRU fallback cache.

#![forbid(unsafe_code)]

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use std::collections::HashMap;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::io::{ErrorKind, Read};
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-browser"))]
use std::sync::Arc;

use super::CacheKey;
use super::CachedEntry;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use super::PersistentCacheConfig;
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-browser"))]
use super::{CachedMeta, now_unix_secs};

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-browser"))]
pub(super) const MAGIC: [u8; 8] = *b"RNICACH1";
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-browser"))]
pub(super) const VERSION: u16 = 1;
/// Fixed binary header size (`116` bytes):
/// `magic(8) + ver(2) + flags(2) + key(32) + stored(8) + accessed(8) + expires(8)
///  + etag_len(2) + lm_len(2) + ct_len(2) + reserved(2) + payload_len(8) + hash(32)`.
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-browser"))]
pub(super) const HEADER_BYTES: usize = 116;
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-browser"))]
const FLAG_HAS_EXPIRES: u16 = 1 << 0;
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-browser"))]
const FLAG_MUST_REVALIDATE: u16 = 1 << 1;

pub(super) const MAX_ETAG_BYTES: usize = 1_024;
pub(super) const MAX_LAST_MOD_BYTES: usize = 128;
pub(super) const MAX_CONTENT_TYPE_BYTES: usize = 256;
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-browser"))]
pub(super) const MAX_META_STRINGS_BYTES: usize =
    MAX_ETAG_BYTES + MAX_LAST_MOD_BYTES + MAX_CONTENT_TYPE_BYTES;
const MAX_IDENT_BYTES: usize = 64;

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
const MAX_MEM_FALLBACK_BYTES: u64 = 4 * 1024 * 1024;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
const MAX_MEM_FALLBACK_ENTRIES: usize = 256;

pub(super) fn is_valid_ident(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_IDENT_BYTES
        && s != "."
        && s != ".."
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-browser"))]
pub(super) fn key_to_hex(key: CacheKey) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for b in key {
        out.push(HEX[usize::from(b >> 4)] as char);
        out.push(HEX[usize::from(b & 0x0f)] as char);
    }
    out
}

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-browser"))]
fn blake3_bytes(data: &[u8]) -> [u8; 32] {
    let mut h = rune_core::blake3::Hasher::new();
    h.update(data);
    *h.finalize().as_bytes()
}

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-browser"))]
fn encode_prefix_with_extra(
    key: CacheKey,
    bytes: &[u8],
    meta: &CachedMeta,
    extra_capacity: usize,
) -> Vec<u8> {
    let etag = meta
        .etag
        .as_deref()
        .filter(|s| s.len() <= MAX_ETAG_BYTES)
        .unwrap_or("");
    let lm = meta
        .last_modified
        .as_deref()
        .filter(|s| s.len() <= MAX_LAST_MOD_BYTES)
        .unwrap_or("");
    let ct = meta
        .content_type
        .as_deref()
        .filter(|s| s.len() <= MAX_CONTENT_TYPE_BYTES)
        .unwrap_or("");
    let mut flags = 0_u16;
    if meta.expires_at_secs.is_some() {
        flags |= FLAG_HAS_EXPIRES;
    }
    if meta.must_revalidate {
        flags |= FLAG_MUST_REVALIDATE;
    }
    let now = now_unix_secs();
    let stored = if meta.stored_at_secs == 0 {
        now
    } else {
        meta.stored_at_secs
    };
    let accessed = if meta.last_accessed_secs == 0 {
        stored
    } else {
        meta.last_accessed_secs
    };
    let hash = blake3_bytes(bytes);
    let cap = (HEADER_BYTES + etag.len() + lm.len() + ct.len()).saturating_add(extra_capacity);
    let mut out = Vec::with_capacity(cap);
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&key);
    out.extend_from_slice(&stored.to_le_bytes());
    out.extend_from_slice(&accessed.to_le_bytes());
    out.extend_from_slice(&meta.expires_at_secs.unwrap_or(0).to_le_bytes());
    out.extend_from_slice(&(etag.len() as u16).to_le_bytes());
    out.extend_from_slice(&(lm.len() as u16).to_le_bytes());
    out.extend_from_slice(&(ct.len() as u16).to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(&hash);
    debug_assert_eq!(out.len(), HEADER_BYTES);
    out.extend_from_slice(etag.as_bytes());
    out.extend_from_slice(lm.as_bytes());
    out.extend_from_slice(ct.as_bytes());
    out
}

/// Encodes the fixed `RNICACH1` header and UTF-8 metadata prefix (`<= 1,524` bytes) for streaming
/// writes without copying `bytes` into an intermediate staging buffer.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) fn encode_prefix(key: CacheKey, bytes: &[u8], meta: &CachedMeta) -> Vec<u8> {
    encode_prefix_with_extra(key, bytes, meta, 0)
}

#[cfg(any(
    all(test, not(all(target_arch = "wasm32", target_os = "unknown"))),
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
))]
pub(super) fn encode_entry(key: CacheKey, bytes: &[u8], meta: &CachedMeta) -> Vec<u8> {
    let mut out = encode_prefix_with_extra(key, bytes, meta, bytes.len());
    out.extend_from_slice(bytes);
    out
}

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-browser"))]
struct ParsedHeader {
    key: CacheKey,
    flags: u16,
    stored: u64,
    accessed: u64,
    expires_raw: u64,
    etag_len: usize,
    lm_len: usize,
    ct_len: usize,
    payload_len: u64,
    hash: [u8; 32],
}

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-browser"))]
impl ParsedHeader {
    fn parse(hdr: &[u8; HEADER_BYTES]) -> Option<Self> {
        if hdr[..8] != MAGIC || u16::from_le_bytes(hdr[8..10].try_into().ok()?) != VERSION {
            return None;
        }
        let flags = u16::from_le_bytes(hdr[10..12].try_into().ok()?);
        if (flags & !(FLAG_HAS_EXPIRES | FLAG_MUST_REVALIDATE)) != 0 {
            return None;
        }
        let etag_len = usize::from(u16::from_le_bytes(hdr[68..70].try_into().ok()?));
        let lm_len = usize::from(u16::from_le_bytes(hdr[70..72].try_into().ok()?));
        let ct_len = usize::from(u16::from_le_bytes(hdr[72..74].try_into().ok()?));
        let reserved = u16::from_le_bytes(hdr[74..76].try_into().ok()?);
        if reserved != 0
            || etag_len > MAX_ETAG_BYTES
            || lm_len > MAX_LAST_MOD_BYTES
            || ct_len > MAX_CONTENT_TYPE_BYTES
        {
            return None;
        }
        Some(Self {
            key: hdr[12..44].try_into().ok()?,
            flags,
            stored: u64::from_le_bytes(hdr[44..52].try_into().ok()?),
            accessed: u64::from_le_bytes(hdr[52..60].try_into().ok()?),
            expires_raw: u64::from_le_bytes(hdr[60..68].try_into().ok()?),
            etag_len,
            lm_len,
            ct_len,
            payload_len: u64::from_le_bytes(hdr[76..84].try_into().ok()?),
            hash: hdr[84..116].try_into().ok()?,
        })
    }

    fn meta_len(&self) -> usize {
        self.etag_len + self.lm_len + self.ct_len
    }

    fn decode_meta(&self, meta_bytes: &[u8]) -> Option<CachedMeta> {
        if meta_bytes.len() != self.meta_len() {
            return None;
        }
        let etag_end = self.etag_len;
        let lm_end = etag_end + self.lm_len;
        let etag_s = core::str::from_utf8(meta_bytes.get(..etag_end)?).ok()?;
        let lm_s = core::str::from_utf8(meta_bytes.get(etag_end..lm_end)?).ok()?;
        let ct_s = core::str::from_utf8(meta_bytes.get(lm_end..)?).ok()?;
        Some(CachedMeta {
            etag: (!etag_s.is_empty()).then(|| Arc::from(etag_s)),
            last_modified: (!lm_s.is_empty()).then(|| Arc::from(lm_s)),
            content_type: (!ct_s.is_empty()).then(|| Arc::from(ct_s)),
            stored_at_secs: self.stored,
            last_accessed_secs: self.accessed,
            expires_at_secs: if (self.flags & FLAG_HAS_EXPIRES) != 0 {
                Some(self.expires_raw)
            } else {
                None
            },
            must_revalidate: (self.flags & FLAG_MUST_REVALIDATE) != 0,
        })
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) fn decode_header(hdr: &[u8; HEADER_BYTES]) -> Option<(CacheKey, u64, u64)> {
    let parsed = ParsedHeader::parse(hdr)?;
    Some((parsed.key, parsed.accessed, parsed.payload_len))
}

/// Validates the header and metadata prefix from `reader`, streams the payload directly into a
/// single `Arc<[u8]>` allocation, confirms EOF, and verifies the BLAKE3 payload digest.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) fn read_entry_from_file(
    reader: &mut dyn Read,
    file_len: u64,
    expected_key: CacheKey,
    max_entry_bytes: u64,
) -> Option<CachedEntry> {
    let max_file = (HEADER_BYTES as u64)
        .saturating_add(MAX_META_STRINGS_BYTES as u64)
        .saturating_add(max_entry_bytes);
    // Cap at `isize::MAX` so `Arc<[u8]>` layout (with `ArcInner` counters inside `HEADER_BYTES`
    // headroom) never panics on 32-bit targets when `max_entry_bytes` is raised.
    if file_len < HEADER_BYTES as u64 || file_len > max_file || file_len > isize::MAX as u64 {
        return None;
    }
    let mut hdr = [0_u8; HEADER_BYTES];
    reader.read_exact(&mut hdr).ok()?;
    let parsed = ParsedHeader::parse(&hdr)?;
    if parsed.key != expected_key || parsed.payload_len > max_entry_bytes {
        return None;
    }
    let meta_len = parsed.meta_len();
    let expected_len = (HEADER_BYTES as u64)
        .checked_add(meta_len as u64)?
        .checked_add(parsed.payload_len)?;
    if expected_len != file_len {
        return None;
    }
    let payload_usize = usize::try_from(parsed.payload_len).ok()?;
    let mut meta_buf = [0_u8; MAX_META_STRINGS_BYTES];
    let meta_slice = meta_buf.get_mut(..meta_len)?;
    reader.read_exact(meta_slice).ok()?;
    let meta = parsed.decode_meta(meta_slice)?;
    let mut bytes: Arc<[u8]> = core::iter::repeat_n(0_u8, payload_usize).collect();
    let Some(dst) = Arc::get_mut(&mut bytes) else {
        unreachable!();
    };
    reader.read_exact(dst).ok()?;
    let mut trailing = [0_u8; 1];
    loop {
        match reader.read(&mut trailing) {
            Ok(0) => break,
            Ok(_) => return None,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    if blake3_bytes(&bytes) != parsed.hash {
        return None;
    }
    Some(CachedEntry { bytes, meta })
}

#[cfg(any(
    all(test, not(all(target_arch = "wasm32", target_os = "unknown"))),
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"),
))]
pub(super) fn decode_entry(
    raw: &[u8],
    expected_key: CacheKey,
    max_entry_bytes: u64,
) -> Option<CachedEntry> {
    let hdr: &[u8; HEADER_BYTES] = raw.get(..HEADER_BYTES)?.try_into().ok()?;
    let parsed = ParsedHeader::parse(hdr)?;
    if parsed.key != expected_key || parsed.payload_len > max_entry_bytes {
        return None;
    }
    let payload_usize = usize::try_from(parsed.payload_len).ok()?;
    let meta_end = HEADER_BYTES.checked_add(parsed.meta_len())?;
    let total = meta_end.checked_add(payload_usize)?;
    if raw.len() != total {
        return None;
    }
    let meta = parsed.decode_meta(raw.get(HEADER_BYTES..meta_end)?)?;
    let payload = raw.get(meta_end..total)?;
    if blake3_bytes(payload) != parsed.hash {
        return None;
    }
    Some(CachedEntry {
        bytes: Arc::from(payload),
        meta,
    })
}

/// Bounded in-memory LRU fallback used on `wasm32` when IndexedDB is unavailable or disabled.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[derive(Default)]
pub(super) struct MemCache {
    pub(super) map: HashMap<CacheKey, (CachedEntry, u64)>,
    pub(super) total_bytes: u64,
    next_lru: u64,
    pub(super) evictions: u64,
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
impl MemCache {
    pub(super) fn get(&mut self, key: CacheKey) -> Option<CachedEntry> {
        let entry = self.map.get_mut(&key)?;
        self.next_lru = self.next_lru.wrapping_add(1);
        entry.1 = self.next_lru;
        Some(entry.0.clone())
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-browser")))]
    pub(super) fn put(&mut self, key: CacheKey, entry: CachedEntry, config: PersistentCacheConfig) {
        let _evicted = self.put_evicting(key, entry, config);
    }

    pub(super) fn put_evicting(
        &mut self,
        key: CacheKey,
        entry: CachedEntry,
        config: PersistentCacheConfig,
    ) -> Vec<CacheKey> {
        let mut evicted = Vec::new();
        let max_bytes = config.max_bytes.min(MAX_MEM_FALLBACK_BYTES);
        let max_entries = config.max_entries.min(MAX_MEM_FALLBACK_ENTRIES);
        let sz = entry.bytes.len() as u64;
        if max_bytes == 0 || max_entries == 0 || sz > max_bytes || sz > config.max_entry_bytes {
            return evicted;
        }
        if let Some((old, _)) = self.map.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes.len() as u64);
        }
        self.next_lru = self.next_lru.wrapping_add(1);
        let seq = self.next_lru;
        self.map.insert(key, (entry, seq));
        self.total_bytes = self.total_bytes.saturating_add(sz);
        while self.map.len() > max_entries || self.total_bytes > max_bytes {
            let victim = self
                .map
                .iter()
                .filter(|(k, _)| **k != key)
                .min_by_key(|(_, (_, s))| *s)
                .map(|(k, _)| *k);
            let Some(vk) = victim else { break };
            if let Some((old, _)) = self.map.remove(&vk) {
                self.total_bytes = self.total_bytes.saturating_sub(old.bytes.len() as u64);
                self.evictions = self.evictions.saturating_add(1);
                evicted.push(vk);
            }
        }
        evicted
    }

    pub(super) fn remove(&mut self, key: CacheKey) -> bool {
        if let Some((old, _)) = self.map.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes.len() as u64);
            true
        } else {
            false
        }
    }

    pub(super) fn clear(&mut self) {
        self.map.clear();
        self.total_bytes = 0;
    }
}
