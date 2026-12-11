//! The content-addressed, case-collision-safe, size-bounded asset pool a preview bundle is
//! assembled into.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::manifest::{
    AssetRole, HashedAsset, MAX_ASSETS, MAX_SINGLE_ASSET_BYTES, MAX_TOTAL_BUNDLE_BYTES,
    content_hash, hashed_asset_rel_path, is_safe_relative_asset_path, sanitize_ext,
};

pub(super) struct AssetPool {
    /// Keyed by `(blake3_hex, normalized_ext)` so empty/identical files of distinct MIME types
    /// (for example `.css` vs `.js`) never alias under `X-Content-Type-Options: nosniff`.
    by_digest_ext: BTreeMap<(String, String), String>,
    pub(super) entries: BTreeMap<String, HashedAsset>,
    lower_paths: BTreeSet<String>,
    pub(super) files: BTreeMap<String, Vec<u8>>,
    total_bytes: u64,
    pub(super) reused_count: usize,
    pub(super) reused_bytes: u64,
}

fn with_ascii_lower<R>(s: &str, f: impl FnOnce(&str) -> R) -> R {
    if !s.bytes().any(|b| b.is_ascii_uppercase()) {
        return f(s);
    }
    if s.is_ascii() && s.len() <= 256 {
        let mut buf = [0u8; 256];
        for (dst, &src) in buf.iter_mut().zip(s.as_bytes()) {
            *dst = src.to_ascii_lowercase();
        }
        if let Ok(lower) = std::str::from_utf8(&buf[..s.len()]) {
            return f(lower);
        }
    }
    f(&s.to_ascii_lowercase())
}

impl AssetPool {
    fn contains_lower_path(&self, path: &str) -> bool {
        with_ascii_lower(path, |k| self.lower_paths.contains(k))
    }

    pub(super) fn new() -> Self {
        Self {
            by_digest_ext: BTreeMap::new(),
            entries: BTreeMap::new(),
            lower_paths: BTreeSet::new(),
            files: BTreeMap::new(),
            total_bytes: 0,
            reused_count: 0,
            reused_bytes: 0,
        }
    }

    pub(super) fn insert(
        &mut self,
        role: AssetRole,
        slug: &str,
        ext: &str,
        media_type: &str,
        bytes: Vec<u8>,
    ) -> Result<String, String> {
        let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if len > MAX_SINGLE_ASSET_BYTES {
            return Err(invalid(format_args!(
                "asset '{slug}' size {len} bytes exceeds limit {MAX_SINGLE_ASSET_BYTES}"
            )));
        }
        let digest = content_hash(&bytes);
        let clean_ext = sanitize_ext(ext);
        let key = (digest, clean_ext);
        if let Some(existing) = self.by_digest_ext.get(&key) {
            self.reused_count = self.reused_count.saturating_add(1);
            self.reused_bytes = self.reused_bytes.saturating_add(len);
            return Ok(existing.clone());
        }
        let mut path = hashed_asset_rel_path(&key.0, slug, &key.1);
        let mut suffix = 1u32;
        let mut suffixed_slug = String::new();
        while self.entries.contains_key(&path) || self.contains_lower_path(&path) {
            suffixed_slug.clear();
            write!(suffixed_slug, "{slug}-{suffix}").ok();
            path = hashed_asset_rel_path(&key.0, &suffixed_slug, &key.1);
            suffix = suffix.saturating_add(1);
        }
        self.record_asset(role, path.clone(), key.0.clone(), len, media_type, bytes)?;
        self.by_digest_ext.insert(key, path.clone());
        Ok(path)
    }

    pub(super) fn insert_exact(
        &mut self,
        role: AssetRole,
        path: String,
        media_type: &str,
        bytes: Vec<u8>,
    ) -> Result<String, String> {
        if !is_safe_relative_asset_path(&path) {
            return Err(invalid(format_args!("unsafe relative asset path {path:?}")));
        }
        let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if len > MAX_SINGLE_ASSET_BYTES {
            return Err(invalid(format_args!(
                "asset {path:?} size {len} bytes exceeds limit {MAX_SINGLE_ASSET_BYTES}"
            )));
        }
        if self.entries.contains_key(&path) || self.contains_lower_path(&path) {
            return Err(invalid(format_args!(
                "duplicate or case-colliding interactive asset path {path:?}"
            )));
        }
        let digest = content_hash(&bytes);
        self.record_asset(role, path.clone(), digest, len, media_type, bytes)?;
        Ok(path)
    }

    fn record_asset(
        &mut self,
        role: AssetRole,
        path: String,
        digest: String,
        len: u64,
        media_type: &str,
        bytes: Vec<u8>,
    ) -> Result<(), String> {
        if self.entries.len() >= MAX_ASSETS {
            return Err(asset_count_err_cold());
        }
        let next_total = self
            .total_bytes
            .checked_add(len)
            .ok_or_else(|| "bundle asset byte total overflowed u64".to_owned())?;
        if next_total > MAX_TOTAL_BUNDLE_BYTES {
            return Err(bundle_total_err_cold(next_total));
        }
        self.total_bytes = next_total;
        self.lower_paths.insert(path.to_ascii_lowercase());
        self.entries.insert(
            path.clone(),
            HashedAsset {
                path: path.clone(),
                blake3: digest,
                bytes: len,
                media_type: media_type.to_owned(),
                role,
            },
        );
        self.files.insert(path, bytes);
        Ok(())
    }
}

#[cold]
#[inline(never)]
fn asset_count_err_cold() -> String {
    format!("bundle asset count exceeds maximum {MAX_ASSETS}")
}

#[cold]
#[inline(never)]
fn bundle_total_err_cold(next_total: u64) -> String {
    format!("bundle total size {next_total} bytes exceeds limit {MAX_TOTAL_BUNDLE_BYTES}")
}

/// Builds an error message off the validation fast path.
#[cold]
#[inline(never)]
fn invalid(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}
