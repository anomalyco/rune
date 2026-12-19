//! Cross-platform in-process registry for `DragItem::within_app()` promised-file drag hover
//! previews on Wayland (and shared preview-path assembly for X11).
//!
//! Hovering an in-process promised drag over our own window must report existing local paths plus
//! collision-free sanitized promise leaf names without invoking promise writers. Wayland offers a
//! forgery-resistant per-drag private MIME token alongside `text/uri-list`; `OfferSet::add_mime`
//! resolves the token in-process and drops it automatically when the drag's `OfferedMime` list is
//! released.

#![forbid(unsafe_code)]

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rune_core::fx::FxHashMap;
use rune_transfer::clipboard::uri_list;
use rune_transfer::drag_out::{DragItem, promise::unique_promise_names};

use super::mime::{MIME_URI_LIST, encode_uri_list};

/// Prefix for Rune's private in-process Wayland promised-file hover MIME tokens (RFC 2045 chars).
#[doc(hidden)]
pub const PROMISED_HOVER_MIME_PREFIX: &str = "application/x-rune-promised-";

static NEXT_SEQ: AtomicU64 = AtomicU64::new(1);
static ACTIVE_PROMISED_DRAGS: OnceLock<Mutex<FxHashMap<String, Arc<[PathBuf]>>>> = OnceLock::new();

fn active_drags() -> &'static Mutex<FxHashMap<String, Arc<[PathBuf]>>> {
    ACTIVE_PROMISED_DRAGS.get_or_init(|| Mutex::new(FxHashMap::default()))
}

/// Builds the in-process hover preview path list for a `within_app()` promised-file drag without
/// invoking any promise writer.
///
/// Returns `None` when the drag disallows in-app drops, carries no promised files, or supplies an
/// explicit custom `text/uri-list` override. Existing local paths are normalized through the same
/// `text/uri-list` encode/parse pipeline used by actual drops so hover matches drop ordering and
/// skips invalid entries (relative, UNC, or NUL-containing paths), followed by collision-free
/// sanitized leaf filenames from `unique_promise_names`.
#[doc(hidden)]
pub fn promised_hover_paths(item: &DragItem) -> Option<Arc<[PathBuf]>> {
    if !item.drops_within_app()
        || item.promises().is_empty()
        || item.custom_data().any(|(m, _)| m == MIME_URI_LIST)
    {
        return None;
    }
    let mut paths = if item.paths().is_empty() {
        Vec::new()
    } else {
        uri_list::parse(&encode_uri_list(item.paths()))
    };
    paths.extend(unique_promise_names(item.promises()).into_iter().map(PathBuf::from));
    Some(Arc::from(paths))
}

/// RAII registration mapping a fresh process-scoped private MIME token to the hover-preview paths
/// of an active Wayland `within_app()` promised-file drag.
#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct PromisedDragGuard {
    mime: String,
}

impl PromisedDragGuard {
    /// Registers `paths` under an unguessable `(pid, nonce, seq)` private MIME token.
    #[doc(hidden)]
    pub fn register(paths: Arc<[PathBuf]>) -> Self {
        let seq = NEXT_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let nonce = RandomState::new().hash_one((&NEXT_SEQ as *const AtomicU64 as usize, pid, seq));
        let mime = format!("{PROMISED_HOVER_MIME_PREFIX}{pid:x}-{nonce:x}-{seq:x}");
        active_drags().lock().unwrap_or_else(|e| e.into_inner()).insert(mime.clone(), paths);
        Self { mime }
    }

    /// Returns the registered private MIME type advertised alongside `text/uri-list`.
    #[inline]
    #[doc(hidden)]
    pub fn mime(&self) -> &str {
        &self.mime
    }
}

impl Drop for PromisedDragGuard {
    fn drop(&mut self) {
        active_drags().lock().unwrap_or_else(|e| e.into_inner()).remove(&self.mime);
    }
}

/// Looks up the hover-preview paths registered for `mime`, returning `None` for unknown,
/// forged, or already-ended drags.
#[doc(hidden)]
pub fn lookup_promised_hover_paths(mime: &str) -> Option<Vec<PathBuf>> {
    let map = ACTIVE_PROMISED_DRAGS.get()?;
    map.lock().unwrap_or_else(|e| e.into_inner()).get(mime).map(|paths| paths.to_vec())
}
