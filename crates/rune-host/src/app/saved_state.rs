//! Cross-platform OS-managed saved-state hooks (`App::on_save_state` / `App::on_restore_state` /
//! `App::saved_state`) and bounded binary envelope framing.
//!
//! Designed for process-death state restoration such as Android `Activity.onSaveInstanceState` /
//! `onCreate(savedInstanceState)` (and reusable on iOS state restoration and desktop relaunch).
//! Payloads are strictly bounded by [`MAX_SAVED_STATE_BYTES`] (`256 KiB`) so platforms with tight
//! IPC transaction budgets (Android's shared Binder buffer) cannot fail with
//! `TransactionTooLargeException`.

use std::cell::RefCell;
use std::sync::Arc;

/// Maximum serialized saved-state payload size in bytes (`256 KiB`).
///
/// Keeps saved-state bundles safely below Android's shared ~1 MiB Binder transaction buffer
/// (`Activity.onSaveInstanceState`), preventing `TransactionTooLargeException` crashes when the
/// OS snapshots the Activity before background process death.
pub const MAX_SAVED_STATE_BYTES: usize = 256 * 1024;

/// Magic header for Rune's structured multi-window + page-stack saved-state envelope.
#[cfg_attr(not(any(target_os = "android", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const ENVELOPE_MAGIC: [u8; 8] = *b"RNSS0001";

/// Fixed header length in bytes: 8-byte magic + 4-byte LE body length + 32-byte BLAKE3 digest.
#[cfg_attr(not(any(target_os = "android", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const ENVELOPE_HEADER_LEN: usize = 8 + 4 + 32;

/// Maximum number of visible page-stack keys accepted in one saved-state envelope.
#[cfg_attr(not(any(target_os = "android", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const MAX_STACK_KEYS: usize = 64;

/// Maximum number of per-window state entries accepted in one saved-state envelope.
#[cfg_attr(not(any(target_os = "android", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const MAX_WINDOW_ENTRIES: usize = 64;

/// Maximum UTF-8 byte length of a window key inside a saved-state envelope.
#[cfg_attr(not(any(target_os = "android", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const MAX_KEY_BYTES: usize = 256;

/// Validated, size-capped saved-state byte payload (`<=` [`MAX_SAVED_STATE_BYTES`]).
///
/// ```
/// use rune::{MAX_SAVED_STATE_BYTES, SavedState};
///
/// let small = SavedState::new(b"tab=2".to_vec()).expect("within 256 KiB cap");
/// assert_eq!(small.as_bytes(), b"tab=2");
/// assert!(SavedState::new(vec![0u8; MAX_SAVED_STATE_BYTES + 1]).is_none());
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SavedState {
    #[doc(hidden)] pub bytes: Vec<u8>,
}

impl SavedState {
    /// Maximum accepted payload size in bytes (`256 KiB`).
    pub const MAX_BYTES: usize = MAX_SAVED_STATE_BYTES;

    /// Wraps `bytes` if its length is at most [`MAX_SAVED_STATE_BYTES`]; returns `None` when
    /// oversized so callers can drop or trim the payload without crashing.
    pub fn new(bytes: Vec<u8>) -> Option<Self> {
        if bytes.len() > MAX_SAVED_STATE_BYTES {
            return None;
        }
        Some(Self { bytes })
    }

    /// Borrows the underlying saved-state bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Consumes the wrapper and returns the owned bytes.
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    /// Number of bytes in the payload.
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Whether the payload is empty.
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

/// Outcome of invoking a single window's [`App::on_save_state`](crate::App::on_save_state) hook.
#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SaveOutcome {
    /// No hook was registered or the hook returned an empty buffer.
    Empty,
    /// Validated non-empty payload within [`MAX_SAVED_STATE_BYTES`].
    Bytes(Vec<u8>),
    /// Hook returned a payload larger than [`MAX_SAVED_STATE_BYTES`].
    Oversized(usize),
}

#[doc(hidden)] pub type SaveStateFn<S> = Box<dyn FnMut(&S) -> Vec<u8>>;
#[doc(hidden)] pub type RestoreStateFn<S> = Box<dyn FnMut(&mut S, &[u8])>;

/// Non-generic initial/staged saved-state byte buffer backing [`SavedStateHooks<S>`].
#[derive(Default)]
#[doc(hidden)] pub struct SavedStateBuffer {
    initial: Option<Vec<u8>>,
    from_staged: bool,
}

impl SavedStateBuffer {
    #[inline(never)]
    fn with_staged_root() -> Self {
        match peek_pending_root_bytes() {
            Some(bytes) => Self { initial: Some(bytes), from_staged: true },
            None => Self::default(),
        }
    }

    #[inline(never)]
    fn rebind_staged_key(&mut self, key: &str) {
        if self.from_staged {
            self.initial = peek_pending_key_bytes(key);
        }
    }

    #[cfg_attr(not(any(target_os = "android", test, feature = "test-hooks")), allow(dead_code))]
    #[inline(never)]
    fn clear_staged_initial(&mut self) {
        if self.from_staged {
            self.initial = None;
            self.from_staged = false;
        }
    }

    #[inline(never)]
    fn take_initial(&mut self) -> Option<Vec<u8>> {
        self.from_staged = false;
        self.initial.take()
    }

    #[inline(never)]
    fn set_initial(&mut self, bytes: Vec<u8>) {
        self.from_staged = false;
        if bytes.is_empty() {
            self.initial = None;
            return;
        }
        if bytes.len() > MAX_SAVED_STATE_BYTES {
            eprintln!(
                "rune: ignoring oversized saved state ({} bytes exceeds {MAX_SAVED_STATE_BYTES}-byte limit)",
                bytes.len(),
            );
            self.initial = None;
            return;
        }
        self.initial = Some(bytes);
    }

    /// Validates `bytes` for runtime restoration, buffering it when no restore handler is
    /// registered yet and returning `true` only when the caller should invoke the handler now.
    #[inline(never)]
    fn prepare_restore(&mut self, has_restore: bool, bytes: &[u8]) -> bool {
        if bytes.is_empty() || bytes.len() > MAX_SAVED_STATE_BYTES {
            if bytes.len() > MAX_SAVED_STATE_BYTES {
                eprintln!(
                    "rune: ignoring oversized saved state ({} bytes exceeds {MAX_SAVED_STATE_BYTES}-byte limit)",
                    bytes.len(),
                );
            }
            return false;
        }
        if !has_restore {
            self.set_initial(bytes.to_vec());
            return false;
        }
        true
    }

    #[inline(never)]
    fn resolve_startup_bytes(&mut self) -> Option<Vec<u8>> {
        let pending_from_staged = self.from_staged;
        let initial = self.take_initial();
        if pending_from_staged {
            take_pending_bundle()
                .and_then(|mut bundle| bundle.take_root_bytes())
                .or(initial)
        } else {
            initial.or_else(|| take_pending_bundle().and_then(|mut bundle| bundle.take_root_bytes()))
        }
    }
}

#[inline(never)]
fn finalize_save_bytes(bytes: Vec<u8>) -> SaveOutcome {
    if bytes.is_empty() {
        return SaveOutcome::Empty;
    }
    if bytes.len() > MAX_SAVED_STATE_BYTES {
        eprintln!(
            "rune: dropping oversized saved state ({} bytes exceeds {MAX_SAVED_STATE_BYTES}-byte limit)",
            bytes.len(),
        );
        return SaveOutcome::Oversized(bytes.len());
    }
    SaveOutcome::Bytes(bytes)
}

/// Per-window saved-state callbacks and optional initial bytes carried on [`App`](crate::App).
#[doc(hidden)] pub struct SavedStateHooks<S> {
    #[doc(hidden)] pub save: Option<SaveStateFn<S>>,
    #[doc(hidden)] pub restore: Option<RestoreStateFn<S>>,
    buf: SavedStateBuffer,
}

impl<S> Default for SavedStateHooks<S> {
    #[inline]
    fn default() -> Self {
        Self { save: None, restore: None, buf: SavedStateBuffer::default() }
    }
}

impl<S> SavedStateHooks<S> {
    /// Constructs default hooks pre-populated with any root payload staged by the platform host
    /// (for example Android `nativeRestoreState` before `nativeInit`), so
    /// [`App::initial_saved_state`](crate::App::initial_saved_state) works immediately.
    #[inline]
    #[doc(hidden)] pub fn with_staged_root() -> Self {
        Self { save: None, restore: None, buf: SavedStateBuffer::with_staged_root() }
    }

    /// Rebinds a staged initial payload to `key` when constructing a [`WindowSpec`](crate::WindowSpec)
    /// so secondary windows inspect their own staged bytes rather than `"main"`'s.
    #[inline]
    #[doc(hidden)] pub fn rebind_staged_key(&mut self, key: &str) {
        self.buf.rebind_staged_key(key);
    }

    #[cfg_attr(not(any(target_os = "android", test, feature = "test-hooks")), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn clear_staged_initial(&mut self) {
        self.buf.clear_staged_initial();
    }

    #[inline]
    #[doc(hidden)] pub fn initial(&self) -> Option<&[u8]> {
        self.buf.initial.as_deref()
    }

    #[inline]
    #[doc(hidden)] pub fn take_initial(&mut self) -> Option<Vec<u8>> {
        self.buf.take_initial()
    }

    #[inline]
    #[doc(hidden)] pub fn set_initial(&mut self, bytes: Vec<u8>) {
        self.buf.set_initial(bytes);
    }

    #[inline]
    #[doc(hidden)] pub fn has_restore(&self) -> bool {
        self.restore.is_some()
    }

    #[inline]
    #[doc(hidden)] pub fn set_save(&mut self, save: impl FnMut(&S) -> Vec<u8> + 'static) {
        self.save = Some(Box::new(save));
    }

    #[inline]
    #[doc(hidden)] pub fn set_restore(&mut self, restore: impl FnMut(&mut S, &[u8]) + 'static) {
        self.restore = Some(Box::new(restore));
    }

    #[inline(never)]
    #[doc(hidden)] pub fn save(&mut self, state: &S) -> SaveOutcome {
        let Some(save) = self.save.as_mut() else {
            return SaveOutcome::Empty;
        };
        finalize_save_bytes(save(state))
    }

    #[inline(never)]
    #[doc(hidden)] pub fn restore(&mut self, state: &mut S, bytes: &[u8]) -> bool {
        if bytes.is_empty() || bytes.len() > MAX_SAVED_STATE_BYTES {
            return false;
        }
        let Some(restore) = self.restore.as_mut() else {
            return false;
        };
        restore(state, bytes);
        true
    }
}

/// Decoded cross-window saved-state bundle carrying optional visible stack order and per-window
/// byte payloads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct SavedBundle {
    #[cfg_attr(not(any(target_os = "android", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub visible_stack: Vec<String>,
    #[doc(hidden)] pub entries: Vec<(String, Vec<u8>)>,
    /// True when decoded from raw (non-envelope) bytes targeted at the root window.
    #[doc(hidden)] pub raw_root: bool,
}

impl SavedBundle {
    #[cfg_attr(not(any(target_os = "android", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.visible_stack.is_empty() && self.entries.is_empty()
    }

    #[cfg_attr(not(any(target_os = "android", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn take_entry(&mut self, key: &str) -> Option<Vec<u8>> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        Some(self.entries.remove(pos).1)
    }

    #[doc(hidden)] pub fn take_root_bytes(&mut self) -> Option<Vec<u8>> {
        if self.raw_root {
            return if self.entries.is_empty() { None } else { Some(self.entries.remove(0).1) };
        }
        let pos = self.entries.iter().position(|(k, _)| k == "main")?;
        Some(self.entries.remove(pos).1)
    }

    #[doc(hidden)] pub fn root_bytes(&self) -> Option<&[u8]> {
        if self.raw_root {
            return self.entries.first().map(|(_, v)| v.as_slice());
        }
        self.key_bytes("main")
    }

    #[doc(hidden)] pub fn key_bytes(&self, key: &str) -> Option<&[u8]> {
        if self.raw_root && key == "main" {
            return self.entries.first().map(|(_, v)| v.as_slice());
        }
        self.entries
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_slice())
    }
}

/// Why [`encode_bundle`] declined to emit bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "android", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub enum BundleEncodeError {
    /// Nothing to save (no per-window payloads and no stacked secondary pages).
    Empty,
    /// Encoded bundle exceeds [`MAX_SAVED_STATE_BYTES`].
    Oversized { actual: usize, max: usize },
    /// Exceeded key/entry counts or contained an empty/oversized window key.
    InvalidStructure,
}

/// Encodes visible page-stack keys and per-window saved-state payloads into an integrity-checked
/// `RNSS0001` envelope bounded by [`MAX_SAVED_STATE_BYTES`].
#[cfg_attr(not(any(target_os = "android", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn encode_bundle(
    visible_stack: &[&str],
    entries: &[(&str, &[u8])],
) -> Result<Vec<u8>, BundleEncodeError> {
    if entries.is_empty() && visible_stack.len() <= 1 {
        return Err(BundleEncodeError::Empty);
    }
    if visible_stack.len() > MAX_STACK_KEYS || entries.len() > MAX_WINDOW_ENTRIES {
        return Err(BundleEncodeError::InvalidStructure);
    }
    let mut body_len = 8usize;
    for key in visible_stack {
        if key.is_empty() || key.len() > MAX_KEY_BYTES {
            return Err(BundleEncodeError::InvalidStructure);
        }
        body_len = body_len
            .checked_add(4)
            .and_then(|n| n.checked_add(key.len()))
            .ok_or(BundleEncodeError::Oversized {
                actual: usize::MAX,
                max: MAX_SAVED_STATE_BYTES,
            })?;
    }
    for (key, payload) in entries {
        if key.is_empty() || key.len() > MAX_KEY_BYTES || payload.is_empty() {
            return Err(BundleEncodeError::InvalidStructure);
        }
        body_len = body_len
            .checked_add(4)
            .and_then(|n| n.checked_add(key.len()))
            .and_then(|n| n.checked_add(4))
            .and_then(|n| n.checked_add(payload.len()))
            .ok_or(BundleEncodeError::Oversized {
                actual: usize::MAX,
                max: MAX_SAVED_STATE_BYTES,
            })?;
    }
    let total_len = ENVELOPE_HEADER_LEN
        .checked_add(body_len)
        .ok_or(BundleEncodeError::Oversized {
            actual: usize::MAX,
            max: MAX_SAVED_STATE_BYTES,
        })?;
    if total_len > MAX_SAVED_STATE_BYTES {
        return Err(BundleEncodeError::Oversized {
            actual: total_len,
            max: MAX_SAVED_STATE_BYTES,
        });
    }

    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&ENVELOPE_MAGIC);
    out.extend_from_slice(&(body_len as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 32]);
    let body_start = out.len();

    out.extend_from_slice(&(visible_stack.len() as u32).to_le_bytes());
    for key in visible_stack {
        out.extend_from_slice(&(key.len() as u32).to_le_bytes());
        out.extend_from_slice(key.as_bytes());
    }
    out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for (key, payload) in entries {
        out.extend_from_slice(&(key.len() as u32).to_le_bytes());
        out.extend_from_slice(key.as_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
    }

    let digest = rune_core::blake3::hash(&out[body_start..]);
    out[12..44].copy_from_slice(digest.as_bytes());
    Ok(out)
}

/// Decodes a saved-state payload into a [`SavedBundle`].
///
/// Accepts integrity-checked `RNSS0001` envelopes from [`encode_bundle`] as well as raw
/// non-envelope payloads (delivered to the root window) within [`MAX_SAVED_STATE_BYTES`].
/// Rejects empty, oversized, truncated, tampered, or structurally malformed envelopes by
/// returning `None`.
#[cfg_attr(not(any(target_os = "android", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn decode_bundle(bytes: &[u8]) -> Option<SavedBundle> {
    if bytes.is_empty() || bytes.len() > MAX_SAVED_STATE_BYTES {
        return None;
    }
    if !bytes.starts_with(&ENVELOPE_MAGIC) {
        return Some(SavedBundle {
            visible_stack: Vec::new(),
            entries: vec![("main".to_owned(), bytes.to_vec())],
            raw_root: true,
        });
    }
    if bytes.len() < ENVELOPE_HEADER_LEN {
        return None;
    }
    let declared_body_len = u32::from_le_bytes(bytes[8..12].try_into().ok()?) as usize;
    let body = &bytes[ENVELOPE_HEADER_LEN..];
    if declared_body_len != body.len() {
        return None;
    }
    let expected_hash = rune_core::blake3::hash(body);
    if expected_hash.as_bytes() != &bytes[12..44] {
        return None;
    }

    let mut cursor = 0usize;
    let stack_count = read_u32_le(body, &mut cursor)? as usize;
    if stack_count > MAX_STACK_KEYS {
        return None;
    }
    let mut visible_stack = Vec::with_capacity(stack_count);
    for _ in 0..stack_count {
        let key_len = read_u32_le(body, &mut cursor)? as usize;
        if key_len == 0 || key_len > MAX_KEY_BYTES {
            return None;
        }
        let key_bytes = read_slice(body, &mut cursor, key_len)?;
        let key = std::str::from_utf8(key_bytes).ok()?.to_owned();
        visible_stack.push(key);
    }

    let entry_count = read_u32_le(body, &mut cursor)? as usize;
    if entry_count > MAX_WINDOW_ENTRIES {
        return None;
    }
    let mut entries = Vec::with_capacity(entry_count);
    for _ in 0..entry_count {
        let key_len = read_u32_le(body, &mut cursor)? as usize;
        if key_len == 0 || key_len > MAX_KEY_BYTES {
            return None;
        }
        let key_bytes = read_slice(body, &mut cursor, key_len)?;
        let key = std::str::from_utf8(key_bytes).ok()?.to_owned();
        let val_len = read_u32_le(body, &mut cursor)? as usize;
        if val_len == 0 || val_len > MAX_SAVED_STATE_BYTES {
            return None;
        }
        let val = read_slice(body, &mut cursor, val_len)?.to_vec();
        entries.push((key, val));
    }

    if cursor != body.len() {
        return None;
    }
    if visible_stack.is_empty() && entries.is_empty() {
        return None;
    }
    Some(SavedBundle {
        visible_stack,
        entries,
        raw_root: false,
    })
}

#[cfg_attr(not(any(target_os = "android", test, feature = "test-hooks")), allow(dead_code))]
fn read_u32_le(buf: &[u8], cursor: &mut usize) -> Option<u32> {
    let slice = read_slice(buf, cursor, 4)?;
    Some(u32::from_le_bytes(slice.try_into().ok()?))
}

#[cfg_attr(not(any(target_os = "android", test, feature = "test-hooks")), allow(dead_code))]
fn read_slice<'a>(buf: &'a [u8], cursor: &mut usize, len: usize) -> Option<&'a [u8]> {
    let end = cursor.checked_add(len)?;
    let slice = buf.get(*cursor..end)?;
    *cursor = end;
    Some(slice)
}

rune_core::tls::thread_local! {
    static PENDING_SAVED_STATE: RefCell<Option<SavedBundle>> = const { RefCell::new(None) };
}

/// Buffers incoming saved-state bytes on the current UI thread before `App` / `PageStack` startup
/// so state arriving in Android `Activity.onCreate(savedInstanceState)` is never dropped even if
/// restore handlers register later during app initialization.
#[cfg_attr(not(any(target_os = "android", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn stage_pending_bytes(bytes: Option<&[u8]>) -> bool {
    let Some(raw) = bytes else {
        clear_pending();
        return false;
    };
    if raw.is_empty() {
        clear_pending();
        return false;
    }
    if raw.len() > MAX_SAVED_STATE_BYTES {
        eprintln!(
            "rune: rejecting oversized incoming saved state ({} bytes exceeds {MAX_SAVED_STATE_BYTES}-byte limit)",
            raw.len(),
        );
        clear_pending();
        return false;
    }
    let decoded = decode_bundle(raw);
    let ok = decoded.is_some();
    PENDING_SAVED_STATE.with(|slot| {
        *slot.borrow_mut() = decoded;
    });
    ok
}

/// Takes and clears any staged saved-state bundle on the current thread.
#[doc(hidden)] pub fn take_pending_bundle() -> Option<SavedBundle> {
    PENDING_SAVED_STATE.with(|slot| slot.borrow_mut().take())
}

/// Peeks a copy of the staged root payload without consuming the pending bundle.
#[doc(hidden)] pub fn peek_pending_root_bytes() -> Option<Vec<u8>> {
    PENDING_SAVED_STATE.with(|slot| slot.borrow().as_ref()?.root_bytes().map(ToOwned::to_owned))
}

/// Peeks a copy of the staged payload for window `key` without consuming the pending bundle.
#[doc(hidden)] pub fn peek_pending_key_bytes(key: &str) -> Option<Vec<u8>> {
    PENDING_SAVED_STATE.with(|slot| {
        slot.borrow()
            .as_ref()?
            .key_bytes(key)
            .map(ToOwned::to_owned)
    })
}

/// Clears any staged saved-state bundle on the current thread.
#[cfg_attr(not(any(target_os = "android", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn clear_pending() {
    PENDING_SAVED_STATE.with(|slot| {
        *slot.borrow_mut() = None;
    });
}

/// Headless runtime wrapper pairing a live [`Runtime`](crate::Runtime) with its
/// [`App::on_save_state`] and [`App::on_restore_state`] hooks.
///
/// Built via [`App::into_saved_state_runtime`], it delivers initial or staged saved state after
/// `AppSpec::init` and before `AppSpec::setup` and the first `view`, supports late or
/// pre-handler buffered restoration via [`Self::restore_saved_state`] and
/// [`Self::set_on_restore_state`], and captures size-capped bytes via [`Self::save_state`].
pub struct SavedStateRuntime<S: 'static> {
    #[doc(hidden)] pub runtime: Box<crate::runtime::Runtime<S>>,
    #[doc(hidden)] pub hooks: SavedStateHooks<S>,
}

impl<S: 'static> SavedStateRuntime<S> {
    /// Borrows the underlying headless [`Runtime`](crate::Runtime).
    #[inline]
    pub fn runtime(&self) -> &crate::runtime::Runtime<S> {
        &self.runtime
    }

    /// Mutably borrows the underlying headless [`Runtime`](crate::Runtime).
    #[inline]
    pub fn runtime_mut(&mut self) -> &mut crate::runtime::Runtime<S> {
        &mut self.runtime
    }

    /// Borrows the live app state.
    #[inline]
    pub fn state(&self) -> &S {
        &self.runtime.state
    }

    /// Mutably borrows the live app state.
    #[inline]
    pub fn state_mut(&mut self) -> &mut S {
        &mut self.runtime.state
    }

    /// Runs the registered `on_save_state` hook and returns its bytes when non-empty and within
    /// [`MAX_SAVED_STATE_BYTES`]. Returns `None` for empty or oversized payloads without panicking.
    #[inline(never)]
    pub fn save_state(&mut self) -> Option<Vec<u8>> {
        let hooks = &mut self.hooks;
        match self.runtime.in_turn_scope(|rt| hooks.save(&rt.state)) {
            SaveOutcome::Bytes(bytes) => Some(bytes),
            SaveOutcome::Empty | SaveOutcome::Oversized(_) => None,
        }
    }

    /// Delivers saved bytes into the live runtime via `on_restore_state`, or buffers them if no
    /// restore handler has been registered yet (delivering them once
    /// [`Self::set_on_restore_state`] is called).
    ///
    /// Empty or oversized (`>` [`MAX_SAVED_STATE_BYTES`]) payloads are ignored cleanly and return
    /// `false`.
    #[inline(never)]
    pub fn restore_saved_state(&mut self, bytes: &[u8]) -> bool {
        let has_restore = self.hooks.has_restore();
        if !self.hooks.buf.prepare_restore(has_restore, bytes) {
            return false;
        }
        self.apply_restore_bytes(bytes)
    }

    /// Registers (or replaces) the restore handler on a live headless runtime and immediately
    /// flushes any buffered saved state that arrived before the handler was registered.
    #[inline]
    pub fn set_on_restore_state(
        &mut self,
        restore: impl FnMut(&mut S, &[u8]) + 'static,
    ) -> bool {
        self.set_on_restore_state_boxed(Box::new(restore))
    }

    #[inline(never)]
    fn set_on_restore_state_boxed(&mut self, restore: RestoreStateFn<S>) -> bool {
        self.hooks.restore = Some(restore);
        let Some(pending) = self.hooks.take_initial() else {
            return false;
        };
        self.apply_restore_bytes(&pending)
    }

    #[inline(never)]
    fn apply_restore_bytes(&mut self, bytes: &[u8]) -> bool {
        let hooks = &mut self.hooks;
        let mut applied = false;
        self.runtime.update(|state, _| {
            applied = hooks.restore(state, bytes);
        });
        applied
    }
}

impl<S: 'static> crate::App<S> {
    /// Registers a callback invoked when the OS persists instance state (for example Android
    /// `Activity.onSaveInstanceState`).
    ///
    /// Return an empty `Vec` when nothing needs to be persisted. Payloads larger than
    /// [`MAX_SAVED_STATE_BYTES`] (`256 KiB`) are rejected cleanly with a warning instead of
    /// crashing Android's Binder transaction with `TransactionTooLargeException`.
    #[inline]
    pub fn on_save_state(mut self, save: impl FnMut(&S) -> Vec<u8> + 'static) -> Self {
        self.saved_state.set_save(save);
        self
    }

    /// Registers a callback invoked to restore previously saved state bytes after
    /// `AppSpec::init` and before `AppSpec::setup` and the first `view`.
    ///
    /// Never called with an empty slice; oversized or corrupt payloads are rejected before this
    /// callback runs.
    #[inline]
    pub fn on_restore_state(mut self, restore: impl FnMut(&mut S, &[u8]) + 'static) -> Self {
        self.saved_state.set_restore(restore);
        self
    }

    /// Convenience builder pairing [`Self::on_save_state`] and [`Self::on_restore_state`].
    ///
    /// On Android, Rune stores the saved bytes and in-activity page stack in `Activity`'s
    /// `savedInstanceState` `Bundle` (capped at [`MAX_SAVED_STATE_BYTES`]) and restores them
    /// before frame 1 after background process death.
    #[inline]
    pub fn saved_state(
        self,
        save: impl FnMut(&S) -> Vec<u8> + 'static,
        restore: impl FnMut(&mut S, &[u8]) + 'static,
    ) -> Self {
        self.on_save_state(save).on_restore_state(restore)
    }

    /// Supplies an initial saved-state payload directly (useful for headless tests, custom
    /// embedders, and cross-platform restoration harnesses).
    ///
    /// Empty payloads clear any initial state; payloads exceeding [`MAX_SAVED_STATE_BYTES`] are
    /// rejected cleanly without panicking.
    #[inline]
    pub fn with_saved_state(mut self, bytes: Vec<u8>) -> Self {
        self.saved_state.set_initial(bytes);
        self
    }

    /// Returns any initial saved-state bytes attached to this app via [`Self::with_saved_state`]
    /// or staged by the platform host (for example Android `onCreate(savedInstanceState)`), or
    /// `None` when none are present.
    #[inline]
    pub fn initial_saved_state(&self) -> Option<&[u8]> {
        self.saved_state.initial()
    }

    /// Starts a headless [`SavedStateRuntime`] for testing or embedding saved-state persistence
    /// and cold-restart restoration without launching a native window.
    ///
    /// Runs `AppSpec::init`, delivers any initial or staged saved state to `on_restore_state`
    /// before `AppSpec::setup` and the first `view`, and retains both hooks for save/restore
    /// round-trips.
    #[inline(never)]
    pub fn into_saved_state_runtime(
        mut self,
        viewport: (f32, f32),
        env: crate::Env,
    ) -> SavedStateRuntime<S> {
        let mut hooks = std::mem::take(&mut self.saved_state);
        let (spec, mut state, _shared, config) = self.into_parts(None);
        if let Some(bytes) = hooks.buf.resolve_startup_bytes()
            && !hooks.restore(&mut state, &bytes)
        {
            hooks.set_initial(bytes);
        }
        let runtime = super::runtime_for_configured(
            &spec,
            state,
            viewport,
            env,
            noop_waker(),
            Some(config),
        );
        SavedStateRuntime { runtime, hooks }
    }
}

#[inline(never)]
fn noop_waker() -> Arc<dyn Fn() + Send + Sync> {
    Arc::new(|| {})
}
