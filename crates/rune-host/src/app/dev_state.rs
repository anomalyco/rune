//! Persistence-agnostic dev reload state hooks on [`App`](crate::App).
//!
//! Apps pass opaque byte serialization callbacks to [`App::dev_state`](crate::App::dev_state).
//! In release builds (`!cfg!(debug_assertions)`), the builder is a zero-cost no-op.
//! - On `wasm32` dev builds, the web host pairs these hooks with `sessionStorage` (scoped per app
//!   and capped in size), triggered by `window.__runeDevSave` from `scripts/web-build.sh --watch`'s
//!   `reload.js` and by `pagehide`.
//! - On desktop dev builds (`scripts/rune-dev`, `rune dev`, or any launch with
//!   `RUNE_DEV_STATE_FILE` set), the desktop host consumes the snapshot file once right after
//!   `init` (before `setup` and the first `view`) and saves fresh snapshots off the UI thread
//!   when the dev launcher sends a save request over `RUNE_DEV_STATE_CONTROL`, on Unix `SIGTERM`,
//!   or on clean exit.

/// Prefix for browser `sessionStorage` entries holding dev-reload snapshots.
#[cfg(any(debug_assertions, test, feature = "test-hooks"))]
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const STORAGE_KEY_PREFIX: &str = "rune.dev_state.v1:";

/// Environment variable naming the desktop dev-restart snapshot handoff file.
#[cfg(any(debug_assertions, test, feature = "test-hooks"))]
#[cfg_attr(all(any(target_arch = "wasm32", target_os = "android"), not(any(test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub const STATE_FILE_ENV: &str = "RUNE_DEV_STATE_FILE";

/// Optional environment variable naming the launcher's loopback `host:port` save-trigger socket.
#[cfg(any(debug_assertions, test, feature = "test-hooks"))]
#[cfg_attr(all(any(target_arch = "wasm32", target_os = "android"), not(any(test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub const STATE_CONTROL_ENV: &str = "RUNE_DEV_STATE_CONTROL";

/// Maximum encoded base64 payload stored in `sessionStorage` (4 MiB).
#[cfg(any(debug_assertions, test, feature = "test-hooks", feature = "hot"))]
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const MAX_ENCODED_BYTES: usize = 4 * 1024 * 1024;

/// Maximum raw snapshot size whose base64 encoding stays within [`MAX_ENCODED_BYTES`] (3 MiB).
#[cfg(any(debug_assertions, test, feature = "test-hooks", feature = "hot"))]
#[cfg_attr(target_os = "android", allow(dead_code))]
#[doc(hidden)] pub const MAX_RAW_BYTES: usize = (MAX_ENCODED_BYTES / 4) * 3;

/// Magic header for desktop dev-state snapshot files.
#[cfg(any(debug_assertions, test, feature = "test-hooks"))]
#[cfg_attr(all(any(target_arch = "wasm32", target_os = "android"), not(any(test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub const DESKTOP_SNAPSHOT_MAGIC: [u8; 8] = *b"RNDS0001";

/// Fixed header length in bytes: 8-byte magic + 4-byte LE body length + 32-byte BLAKE3 digest.
#[cfg(any(debug_assertions, test, feature = "test-hooks"))]
#[cfg_attr(all(any(target_arch = "wasm32", target_os = "android"), not(any(test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub const DESKTOP_HEADER_LEN: usize = 8 + 4 + 32;

/// Maximum number of per-window entries accepted in one desktop snapshot bundle.
#[cfg(any(debug_assertions, test, feature = "test-hooks"))]
#[cfg_attr(all(any(target_arch = "wasm32", target_os = "android"), not(any(test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub const DESKTOP_MAX_ENTRIES: usize = 256;

/// Maximum UTF-8 byte length of a window key in a desktop snapshot bundle.
#[cfg(any(debug_assertions, test, feature = "test-hooks"))]
#[cfg_attr(all(any(target_arch = "wasm32", target_os = "android"), not(any(test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub const DESKTOP_MAX_KEY_BYTES: usize = 1024;

/// Maximum framed body size: [`MAX_RAW_BYTES`] of raw app payloads plus key/length framing slack.
#[cfg(any(debug_assertions, test, feature = "test-hooks"))]
#[cfg_attr(all(any(target_arch = "wasm32", target_os = "android"), not(any(test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub const DESKTOP_MAX_BODY_BYTES: usize = MAX_RAW_BYTES + 4096;

/// Maximum on-disk size of a valid desktop dev-state snapshot file.
#[cfg(any(debug_assertions, test, feature = "test-hooks"))]
#[cfg_attr(all(any(target_arch = "wasm32", target_os = "android"), not(any(test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub const DESKTOP_MAX_FILE_BYTES: usize = DESKTOP_HEADER_LEN + DESKTOP_MAX_BODY_BYTES;

#[cfg(any(debug_assertions, test, feature = "test-hooks", feature = "hot"))]
#[doc(hidden)] pub type SaveFn<S> = Box<dyn Fn(&S) -> Vec<u8>>;
#[cfg(any(debug_assertions, test, feature = "test-hooks", feature = "hot"))]
#[doc(hidden)] pub type RestoreFn<S> = Box<dyn Fn(&mut S, Vec<u8>)>;

/// Save and restore callbacks registered by [`App::dev_state`](crate::App::dev_state).
#[cfg(any(debug_assertions, test, feature = "test-hooks", feature = "hot"))]
#[doc(hidden)] pub struct DevState<S> {
    #[doc(hidden)] pub save: SaveFn<S>,
    #[doc(hidden)] pub restore: RestoreFn<S>,
}

#[cfg(any(debug_assertions, test, feature = "test-hooks", feature = "hot"))]
impl<S> DevState<S> {
    #[doc(hidden)] pub fn new(
        save: impl Fn(&S) -> Vec<u8> + 'static,
        restore: impl Fn(&mut S, Vec<u8>) + 'static,
    ) -> Self {
        Self {
            save: Box::new(save),
            restore: Box::new(restore),
        }
    }

    #[cfg_attr(target_os = "android", allow(dead_code))]
    #[doc(hidden)] pub fn save(&self, state: &S) -> Vec<u8> {
        (self.save)(state)
    }

    #[cfg_attr(target_os = "android", allow(dead_code))]
    #[doc(hidden)] pub fn restore(&self, state: &mut S, bytes: Vec<u8>) {
        (self.restore)(state, bytes);
    }
}

impl<S: 'static> crate::App<S> {
    /// Carries developer-chosen app state across a dev reload or restart (a no-op in release
    /// builds).
    ///
    /// - On `wasm32` debug/dev builds (including `scripts/web-build.sh --dev --watch`), Rune
    ///   registers `window.__runeDevSave` (called by `reload.js` right before `location.reload()`)
    ///   and a `pagehide` listener that run `save(&state)` and store the bytes in `sessionStorage`
    ///   under an app-scoped key (capped at 3 MiB raw / 4 MiB base64; storage and quota errors are
    ///   silently ignored).
    /// - On desktop debug/dev builds launched with `RUNE_DEV_STATE_FILE` (set automatically by
    ///   `scripts/rune-dev --local`, `scripts/rune-hot`, `scripts/rune-dev --desk`, and
    ///   `rune dev`), Rune saves the size-capped snapshot (3 MiB raw) atomically off the UI thread
    ///   when the launcher requests a restart handoff via `RUNE_DEV_STATE_CONTROL`, on Unix
    ///   `SIGTERM`, or on clean exit.
    ///
    /// On the next startup, right after `init` and before `AppSpec::setup` or the first `view`,
    /// Rune reads and clears/removes the stored snapshot once and calls `restore(&mut state, bytes)`
    /// (ignoring missing, corrupt, or oversized snapshots safely). Passing owned bytes lets apps
    /// either hydrate synchronously or stash the bytes until asynchronous data arrives.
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

/// Encodes one or more keyed window snapshots into the integrity-checked desktop handoff envelope.
///
/// Returns `None` when `entries` is empty, exceeds entry/key limits, or exceeds the 3 MiB raw
/// payload cap ([`MAX_RAW_BYTES`]).
#[cfg(any(debug_assertions, test, feature = "test-hooks"))]
#[cfg_attr(all(any(target_arch = "wasm32", target_os = "android"), not(any(test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub fn encode_desktop_bundle(entries: &[(&str, &[u8])]) -> Option<Vec<u8>> {
    if entries.is_empty() || entries.len() > DESKTOP_MAX_ENTRIES {
        return None;
    }
    let mut raw_total = 0usize;
    let mut body_len = 4usize;
    for (key, payload) in entries {
        if key.is_empty() || key.len() > DESKTOP_MAX_KEY_BYTES {
            return None;
        }
        raw_total = raw_total.checked_add(payload.len())?;
        if raw_total > MAX_RAW_BYTES {
            return None;
        }
        body_len = body_len
            .checked_add(4)?
            .checked_add(key.len())?
            .checked_add(4)?
            .checked_add(payload.len())?;
        if body_len > DESKTOP_MAX_BODY_BYTES {
            return None;
        }
    }
    let mut out = Vec::with_capacity(DESKTOP_HEADER_LEN + body_len);
    out.extend_from_slice(&DESKTOP_SNAPSHOT_MAGIC);
    out.extend_from_slice(&(body_len as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 32]);
    let body_start = out.len();
    out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for (key, payload) in entries {
        out.extend_from_slice(&(key.len() as u32).to_le_bytes());
        out.extend_from_slice(key.as_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
    }
    let digest = rune_core::blake3::hash(&out[body_start..]);
    out[12..44].copy_from_slice(digest.as_bytes());
    Some(out)
}

/// Decodes and verifies a desktop dev-state snapshot bundle written by [`encode_desktop_bundle`].
///
/// Rejects truncated, oversized, tampered, or structurally malformed inputs by returning `None`.
#[cfg(any(debug_assertions, test, feature = "test-hooks"))]
#[cfg_attr(all(any(target_arch = "wasm32", target_os = "android"), not(any(test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub fn decode_desktop_bundle(bytes: &[u8]) -> Option<Vec<(String, Vec<u8>)>> {
    if bytes.len() < DESKTOP_HEADER_LEN || bytes.len() > DESKTOP_MAX_FILE_BYTES {
        return None;
    }
    if bytes[..8] != DESKTOP_SNAPSHOT_MAGIC {
        return None;
    }
    let declared_body_len = u32::from_le_bytes(bytes[8..12].try_into().ok()?) as usize;
    let body = &bytes[DESKTOP_HEADER_LEN..];
    if declared_body_len != body.len() || declared_body_len > DESKTOP_MAX_BODY_BYTES {
        return None;
    }
    let expected_hash = rune_core::blake3::hash(body);
    if expected_hash.as_bytes() != &bytes[12..44] {
        return None;
    }
    if body.len() < 4 {
        return None;
    }
    let count = u32::from_le_bytes(body[..4].try_into().ok()?) as usize;
    if count == 0 || count > DESKTOP_MAX_ENTRIES {
        return None;
    }
    let mut cursor = 4usize;
    let mut raw_total = 0usize;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let key_len = read_u32_le(body, &mut cursor)? as usize;
        if key_len == 0 || key_len > DESKTOP_MAX_KEY_BYTES {
            return None;
        }
        let key_bytes = read_slice(body, &mut cursor, key_len)?;
        let key = std::str::from_utf8(key_bytes).ok()?.to_owned();
        let val_len = read_u32_le(body, &mut cursor)? as usize;
        raw_total = raw_total.checked_add(val_len)?;
        if raw_total > MAX_RAW_BYTES {
            return None;
        }
        let val = read_slice(body, &mut cursor, val_len)?.to_vec();
        out.push((key, val));
    }
    if cursor != body.len() {
        return None;
    }
    Some(out)
}

#[cfg(any(debug_assertions, test, feature = "test-hooks"))]
#[cfg_attr(all(any(target_arch = "wasm32", target_os = "android"), not(any(test, feature = "test-hooks"))), allow(dead_code))]
fn read_u32_le(buf: &[u8], cursor: &mut usize) -> Option<u32> {
    let slice = read_slice(buf, cursor, 4)?;
    Some(u32::from_le_bytes(slice.try_into().ok()?))
}

#[cfg(any(debug_assertions, test, feature = "test-hooks"))]
#[cfg_attr(all(any(target_arch = "wasm32", target_os = "android"), not(any(test, feature = "test-hooks"))), allow(dead_code))]
fn read_slice<'a>(buf: &'a [u8], cursor: &mut usize, len: usize) -> Option<&'a [u8]> {
    let end = cursor.checked_add(len)?;
    let slice = buf.get(*cursor..end)?;
    *cursor = end;
    Some(slice)
}

/// Computes a deterministic, bounded, app-scoped storage key from the page path, app title, and
/// optional mounted canvas id.
#[cfg(any(debug_assertions, test, feature = "test-hooks"))]
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn storage_key(title: &str, canvas_id: Option<&str>, pathname: &str) -> String {
    let mut hasher = rune_core::blake3::Hasher::new();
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
    [STORAGE_KEY_PREFIX, &hex[..32]].concat()
}

#[cfg(any(debug_assertions, test, feature = "test-hooks"))]
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
fn update_len_prefixed(hasher: &mut rune_core::blake3::Hasher, bytes: &[u8]) {
    hasher.update(&(bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

#[cfg(any(debug_assertions, test, feature = "test-hooks"))]
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
const BASE64_TABLE: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encodes `bytes` as standard RFC 4648 base64 if within [`MAX_RAW_BYTES`] (at most
/// [`MAX_ENCODED_BYTES`] ASCII bytes); returns `None` when oversized.
#[cfg(any(debug_assertions, test, feature = "test-hooks"))]
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn encode_payload(bytes: &[u8]) -> Option<String> {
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
#[cfg(any(debug_assertions, test, feature = "test-hooks"))]
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn decode_payload(encoded: &str) -> Option<Vec<u8>> {
    let input = encoded.as_bytes();
    if input.len() > MAX_ENCODED_BYTES || !input.len().is_multiple_of(4) {
        return None;
    }
    if input.is_empty() {
        return Some(Vec::new());
    }
    let mut out = Vec::with_capacity((input.len() / 4) * 3);
    let chunks = input.as_chunks::<4>().0;
    let last_idx = chunks.len() - 1;
    for (idx, chunk) in chunks.iter().enumerate() {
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

#[cfg(any(debug_assertions, test, feature = "test-hooks"))]
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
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
