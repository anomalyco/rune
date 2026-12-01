//! Persistence-agnostic dev reload state hooks on [`App`](crate::App).
//!
//! Apps pass opaque byte serialization callbacks to [`App::dev_state`](crate::App::dev_state).
//! In release builds (`!cfg!(debug_assertions)`), the builder is a zero-cost no-op. In web dev
//! builds, the web host pairs these hooks with `sessionStorage` (scoped per app and capped in
//! size), triggered by `window.__runeDevSave` from `scripts/web-build.sh --watch`'s `reload.js`
//! and by `pagehide`.

/// Prefix for browser `sessionStorage` entries holding dev-reload snapshots.
#[cfg(any(debug_assertions, test))]
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) const STORAGE_KEY_PREFIX: &str = "rune.dev_state.v1:";

/// Maximum encoded base64 payload stored in `sessionStorage` (4 MiB).
#[cfg(any(debug_assertions, test))]
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) const MAX_ENCODED_BYTES: usize = 4 * 1024 * 1024;

/// Maximum raw snapshot size whose base64 encoding stays within [`MAX_ENCODED_BYTES`] (3 MiB).
#[cfg(any(debug_assertions, test))]
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) const MAX_RAW_BYTES: usize = (MAX_ENCODED_BYTES / 4) * 3;

/// Save and restore callbacks registered by [`App::dev_state`](crate::App::dev_state).
#[cfg(any(debug_assertions, test))]
pub(crate) struct DevState<S> {
    save: Box<dyn Fn(&S) -> Vec<u8>>,
    restore: Box<dyn Fn(&mut S, Vec<u8>)>,
}

#[cfg(any(debug_assertions, test))]
impl<S> DevState<S> {
    pub(crate) fn new(
        save: impl Fn(&S) -> Vec<u8> + 'static,
        restore: impl Fn(&mut S, Vec<u8>) + 'static,
    ) -> Self {
        Self {
            save: Box::new(save),
            restore: Box::new(restore),
        }
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn save(&self, state: &S) -> Vec<u8> {
        (self.save)(state)
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn restore(&self, state: &mut S, bytes: Vec<u8>) {
        (self.restore)(state, bytes);
    }
}

impl<S: 'static> crate::App<S> {
    /// Carries developer-chosen app state across a dev reload (a no-op in release builds).
    ///
    /// On `wasm32` debug/dev builds (including `scripts/web-build.sh --dev --watch`), Rune
    /// registers `window.__runeDevSave` (called by `reload.js` right before `location.reload()`)
    /// and a `pagehide` listener that run `save(&state)` and store the bytes in `sessionStorage`
    /// under an app-scoped key (capped at 3 MiB raw / 4 MiB base64; storage and quota errors are
    /// silently ignored). On the next startup, right after `init` and before `AppSpec::setup` or
    /// the first `view`, Rune reads and clears the entry and calls `restore(&mut state, bytes)`.
    /// Passing owned bytes lets apps either hydrate synchronously or stash the bytes until
    /// asynchronous data arrives.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// #[derive(Default)]
    /// struct State { draft: String }
    ///
    /// let spec = AppSpec::new("Notes", (480.0, 320.0), State::default, |_, _| el());
    /// App::new(spec)
    ///     .dev_state(
    ///         |s| s.draft.as_bytes().to_vec(),
    ///         |s, bytes| {
    ///             if let Ok(text) = String::from_utf8(bytes) {
    ///                 s.draft = text;
    ///             }
    ///         },
    ///     )
    ///     .run();
    /// ```
    #[cfg_attr(not(debug_assertions), allow(unused_mut))]
    pub fn dev_state(
        mut self,
        save: impl Fn(&S) -> Vec<u8> + 'static,
        restore: impl Fn(&mut S, Vec<u8>) + 'static,
    ) -> Self {
        #[cfg(debug_assertions)]
        {
            self.dev_state = Some(DevState::new(save, restore));
        }
        #[cfg(not(debug_assertions))]
        let _ = (save, restore);
        self
    }
}

/// Computes a deterministic, bounded, app-scoped storage key from the page path, app title, and
/// optional mounted canvas id.
#[cfg(any(debug_assertions, test))]
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn storage_key(title: &str, canvas_id: Option<&str>, pathname: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"rune.dev_state.v1\0");
    update_len_prefixed(&mut hasher, pathname.as_bytes());
    update_len_prefixed(&mut hasher, title.as_bytes());
    match canvas_id {
        Some(id) => {
            hasher.update(&[1]);
            update_len_prefixed(&mut hasher, id.as_bytes());
        }
        None => {
            hasher.update(&[0]);
        }
    }
    let digest = hasher.finalize();
    let hex = digest.to_hex();
    format!("{STORAGE_KEY_PREFIX}{}", &hex[..32])
}

#[cfg(any(debug_assertions, test))]
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
fn update_len_prefixed(hasher: &mut blake3::Hasher, bytes: &[u8]) {
    hasher.update(&(bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

#[cfg(any(debug_assertions, test))]
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
const BASE64_TABLE: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encodes `bytes` as standard RFC 4648 base64 if within [`MAX_RAW_BYTES`] (at most
/// [`MAX_ENCODED_BYTES`] ASCII bytes); returns `None` when oversized.
#[cfg(any(debug_assertions, test))]
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn encode_payload(bytes: &[u8]) -> Option<String> {
    if bytes.len() > MAX_RAW_BYTES {
        return None;
    }
    if bytes.is_empty() {
        return Some(String::new());
    }
    let out_len = bytes.len().div_ceil(3) * 4;
    let mut out = Vec::with_capacity(out_len);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        out.push(BASE64_TABLE[(b0 >> 2) as usize]);
        out.push(BASE64_TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize]);
        if chunk.len() > 1 {
            out.push(BASE64_TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize]);
        } else {
            out.push(b'=');
        }
        if chunk.len() > 2 {
            out.push(BASE64_TABLE[(b2 & 0x3f) as usize]);
        } else {
            out.push(b'=');
        }
    }
    Some(String::from_utf8(out).expect("base64 is ASCII"))
}

/// Decodes a standard RFC 4648 base64 payload stored by [`encode_payload`].
///
/// Rejects oversized strings (`> MAX_ENCODED_BYTES`), non-multiple-of-4 lengths, invalid
/// characters, misplaced padding, and non-zero canonical trailing bits.
#[cfg(any(debug_assertions, test))]
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn decode_payload(encoded: &str) -> Option<Vec<u8>> {
    let input = encoded.as_bytes();
    if input.len() > MAX_ENCODED_BYTES || input.len() % 4 != 0 {
        return None;
    }
    if input.is_empty() {
        return Some(Vec::new());
    }
    let mut out = Vec::with_capacity((input.len() / 4) * 3);
    let chunks = input.chunks_exact(4);
    let last_idx = input.len() / 4 - 1;
    for (idx, chunk) in chunks.enumerate() {
        let a = decode_b64_digit(chunk[0])?;
        let b = decode_b64_digit(chunk[1])?;
        let pad_c = chunk[2] == b'=';
        let pad_d = chunk[3] == b'=';
        if (pad_c || pad_d) && idx != last_idx {
            return None;
        }
        if pad_c && !pad_d {
            return None;
        }
        out.push((a << 2) | (b >> 4));
        if pad_c {
            if (b & 0x0f) != 0 {
                return None;
            }
            continue;
        }
        let c = decode_b64_digit(chunk[2])?;
        out.push((b << 4) | (c >> 2));
        if pad_d {
            if (c & 0x03) != 0 {
                return None;
            }
            continue;
        }
        let d = decode_b64_digit(chunk[3])?;
        out.push((c << 6) | d);
    }
    Some(out)
}

#[cfg(any(debug_assertions, test))]
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
#[inline]
fn decode_b64_digit(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

#[cfg(test)]
#[path = "dev_state_tests.rs"]
mod tests;
