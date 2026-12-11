//! Browser `localStorage` persistence helpers for runtime `[data-rune-static]` first-frame
//! snapshots captured via [`Runtime::snapshot_static_html`](crate::Runtime::snapshot_static_html),
//! [`Tx::snapshot_static_html`](crate::Tx::snapshot_static_html), or
//! [`AppHandle::snapshot_static_html`](crate::AppHandle::snapshot_static_html).

use super::platform;

/// Persists `snapshot`'s self-contained `<style data-rune-static>…</style><… data-rune-static>`
/// fragment into `window.localStorage` under `storage_key` so the host page can paint the last
/// view synchronously before the wasm bundle downloads and initializes.
///
/// Rejects empty keys and returns `Err` cleanly when `localStorage` is unavailable, blocked by
/// browser privacy policy (`SecurityError`), or over quota (`QuotaExceededError`).
pub fn store_static_html(
    storage_key: &str,
    snapshot: &crate::StaticHtmlSnapshot,
) -> Result<(), String> {
    if storage_key.is_empty() {
        return Err("static HTML storage key must not be empty".into());
    }
    let fragment = snapshot.to_fragment();
    platform::write_static_snapshot(storage_key, &fragment).map_err(|e| format!("{e:?}"))
}

/// Reads a previously persisted static HTML fragment from `window.localStorage` under
/// `storage_key`, returning `None` if absent, empty, or storage is blocked.
pub fn load_static_html(storage_key: &str) -> Option<String> {
    if storage_key.is_empty() {
        return None;
    }
    platform::read_static_snapshot(storage_key).filter(|s| !s.is_empty())
}

/// Removes any cached static HTML snapshot stored under `storage_key` in `window.localStorage`.
pub fn clear_static_html(storage_key: &str) {
    if storage_key.is_empty() {
        return;
    }
    platform::clear_static_snapshot(storage_key);
}