//! Password fields: the secure setting, the reveal toggle, and how a masked field maps model
//! bytes to the bullets it draws.

use super::*;

mod burst;
pub(crate) use burst::note_splice_fingerprint_pair;

/// Fixed mask shown by a hidden multi-line secure field when non-empty, hiding both byte length
/// and line count.
#[doc(hidden)]
pub const MULTILINE_SECURE_MASK: &str = "••••••••••••";

/// Minimum existing capacity of a cleared non-secure snapshot buffer eligible to grow via
/// `String::reserve_exact` after a full-capacity volatile wipe instead of allocating a fresh buffer.
pub(crate) const SNAPSHOT_GROW_MIN_CAP: usize = 1024 * 1024;
/// Maximum byte shortfall (`new_len - old_cap`) allowed for growing a wiped snapshot buffer via
/// `String::reserve_exact` (larger jumps keep the fresh-allocation replace path).
pub(crate) const SNAPSHOT_GROW_MAX_SHORTFALL: usize = 256 * 1024;

/// Whether a growing non-secure snapshot refresh may call `String::reserve_exact` on its wiped,
/// empty destination buffer (letting the allocator grow it in place when possible) rather than
/// allocating a brand-new `String` and dropping the old one.
///
/// Checks the raw shortfall `new_len - old_cap` before `non_secure_snapshot_capacity` adds bounded
/// slack (which already exceeds `256 KiB` once 4 KiB page rounding applies at `>= 4 MiB`).
#[inline]
pub(crate) const fn can_grow_wiped_snapshot(
    should_grow: bool,
    was_empty: bool,
    old_cap: usize,
    new_len: usize,
) -> bool {
    if !should_grow || !was_empty || old_cap < SNAPSHOT_GROW_MIN_CAP {
        return false;
    }
    match new_len.checked_sub(old_cap) {
        Some(shortfall) => shortfall > 0 && shortfall <= SNAPSHOT_GROW_MAX_SHORTFALL,
        None => false,
    }
}

pub(crate) use rune_text_types::edit::hints::{TextHasher, fx_hash_bytes};

/// Hashes an 8-byte-aligned prefix slice into a streaming [`TextHasher`] state so splice and
/// preedit paths compute paired full-document fingerprints while scanning the shared prefix once.
#[inline]
pub(crate) fn fx_hash_aligned_prefix(bytes: &[u8]) -> TextHasher {
    debug_assert_eq!(bytes.len() % 8, 0);
    let mut h = TextHasher::new();
    h.update(bytes);
    h
}

/// Finishes two 64-bit `XXH64` fingerprints from a shared prefix [`TextHasher`] state `h`.
/// Bit-for-bit identical to calling [`fx_hash_bytes`] independently on each full slice.
#[inline]
pub(crate) fn fx_hash_pair_from_prefix(
    h: TextHasher,
    tail_a: &[u8],
    _total_len_a: usize,
    tail_b: &[u8],
    _total_len_b: usize,
) -> (u64, u64) {
    let mut ha = h;
    let mut hb = h;
    ha.update(tail_a);
    hb.update(tail_b);
    (ha.finish(), hb.finish())
}

/// Returns `Some(fx_hash_bytes(a))` when `a == b`, interleaving 16 KiB equality checks and
/// `TextHasher` updates above 32 KiB so equal large buffers stay L1-resident without a second
/// read pass, bailing on the first differing chunk.
pub(super) fn eq_and_hash_bytes(a: &[u8], b: &[u8]) -> Option<u64> {
    const CHUNK_BYTES: usize = 16 * 1024;
    if a.len() != b.len() {
        return None;
    }
    if a.len() <= CHUNK_BYTES * 2 {
        return (a == b).then(|| fx_hash_bytes(a));
    }
    let mut hasher = TextHasher::new();
    for (ca, cb) in a.chunks(CHUNK_BYTES).zip(b.chunks(CHUNK_BYTES)) {
        if ca != cb {
            return None;
        }
        hasher.update(ca);
    }
    Some(hasher.finish())
}

/// Stable per-[`TextEdit`] model identity decoupled from `Arc<History>` so detached
/// [`TextEdit::view_snapshot`] values preserve focus routing (`same_model` / `weak_history` /
/// `matches_history`) without sharing or bumping strong/weak counts on the mutable undo stack.
#[derive(Clone)]
pub(super) struct ModelIdentity {
    id: u64,
    anchor: Arc<History>,
}

impl Default for ModelIdentity {
    fn default() -> Self {
        static NEXT_MODEL_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT_MODEL_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self { id, anchor: Arc::default() }
    }
}

impl PartialEq for ModelIdentity {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl ModelIdentity {
    #[inline]
    pub(super) fn id(&self) -> u64 {
        self.id
    }

    #[inline]
    pub(super) fn same_model(&self, other: &Self) -> bool {
        self.id == other.id
    }

    #[inline]
    pub(super) fn clone_from_identity(&mut self, other: &Self) {
        if self.id == other.id && Arc::ptr_eq(&self.anchor, &other.anchor) {
            return;
        }
        self.id = other.id;
        self.anchor = Arc::clone(&other.anchor);
    }

    #[inline]
    pub(super) fn weak_anchor(&self) -> std::sync::Weak<History> {
        Arc::downgrade(&self.anchor)
    }

    #[inline]
    pub(super) fn matches_anchor(&self, weak: &std::sync::Weak<History>) -> bool {
        weak.ptr_eq(&Arc::downgrade(&self.anchor))
    }
}

/// Byte-level splice coordinates and pre/post content hashes of the most recent single-range text
/// edit on a [`TextEdit`], allowing downstream paragraph layout caches to verify document identity
/// and locate the dirty range in O(1) without keeping a duplicate copy of the document string.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LastEdit {
    pub prev_rev: u64,
    pub new_rev: u64,
    pub prev_hash: u64,
    pub new_hash: u64,
    pub at: u32,
    pub removed: u32,
    pub inserted: u32,
}

/// Monotonic counter bumped when text bytes or secure/revealed masking change; excluded from
/// `PartialEq` so logical equality reflects text and formatting, matching [`EditedTag`].
#[derive(Clone, Copy, Default)]
pub(super) struct EditRevision {
    rev: u64,
    prev_edit: Option<LastEdit>,
    last_edit: Option<LastEdit>,
    /// Last computed `(byte_len, hash)` for `TextEdit::text` at `rev`.
    cached_hash: Option<(usize, u64)>,
    /// `(ptr_addr, capacity)` of `TextEdit::text` when `cached_hash` was freshly certified on a
    /// detached snapshot; cleared on detach, edit, reset, or any buffer reallocation/reassignment
    /// so cloned or replaced strings never inherit a stale certified tag.
    certified_buf: Option<(std::num::NonZeroUsize, usize)>,
    /// True when this revision came from a direct splice edit (rather than `amend_text`), so
    /// large `view_snapshot` allocations reserve bounded typing headroom.
    reserve_slack: bool,
    /// True while parked via [`TextEdit::reset_for_non_secure_pool`] with `text` retained intact
    /// so small-shortfall grows keep the wiped `reserve_exact` path without clearing up front.
    pooled: bool,
}

impl EditRevision {
    #[inline]
    pub(super) fn get(self) -> u64 {
        self.rev
    }

    #[inline]
    pub(super) fn prev_edit(self) -> Option<LastEdit> {
        self.prev_edit
    }

    #[inline]
    pub(super) fn last_edit(self) -> Option<LastEdit> {
        self.last_edit
    }

    #[inline]
    pub(super) fn reserve_slack(self) -> bool {
        self.reserve_slack
    }

    #[inline]
    pub(super) fn is_pooled(self) -> bool {
        self.pooled
    }

    #[inline]
    pub(super) fn cached_hash(self, len: usize) -> Option<u64> {
        self.cached_hash.and_then(|(l, h)| (l == len).then_some(h))
    }

    #[inline]
    pub(super) fn certified_hash(self, ptr: usize, cap: usize, len: usize) -> Option<u64> {
        let (cert_ptr, cert_cap) = self.certified_buf?;
        (cert_ptr.get() == ptr && cert_cap == cap)
            .then(|| self.cached_hash(len))
            .flatten()
    }

    #[inline]
    pub(super) fn set_certified_hash(&mut self, ptr: usize, cap: usize, len: usize, hash: u64) {
        self.cached_hash = Some((len, hash));
        self.certified_buf = std::num::NonZeroUsize::new(ptr).map(|nz| (nz, cap));
    }

    #[inline]
    pub(super) fn clear_certified(&mut self) {
        self.certified_buf = None;
    }

    #[inline]
    pub(super) fn detached(self) -> Self {
        Self {
            certified_buf: None,
            pooled: false,
            ..self
        }
    }

    #[inline]
    pub(super) fn bump(&mut self) {
        self.rev = self.rev.saturating_add(1);
        self.prev_edit = None;
        self.last_edit = None;
        self.cached_hash = None;
        self.certified_buf = None;
        self.reserve_slack = false;
        self.pooled = false;
    }

    #[inline]
    fn bump_splice_inner(
        &mut self,
        prev_hash: u64,
        new_hash: u64,
        at: usize,
        removed: usize,
        inserted: usize,
        new_len: usize,
        reserve_slack: bool,
    ) {
        let prev_rev = self.rev;
        let new_rev = prev_rev.saturating_add(1);
        self.rev = new_rev;
        self.cached_hash = Some((new_len, new_hash));
        self.certified_buf = None;
        let next = match (u32::try_from(at), u32::try_from(removed), u32::try_from(inserted)) {
            (Ok(at), Ok(removed), Ok(inserted)) if new_rev != prev_rev => {
                Some(LastEdit { prev_rev, new_rev, prev_hash, new_hash, at, removed, inserted })
            }
            _ => None,
        };
        self.prev_edit = next.and_then(|_| {
            self.last_edit.filter(|p| p.new_rev == prev_rev && p.new_hash == prev_hash)
        });
        self.last_edit = next;
        self.reserve_slack = reserve_slack && self.last_edit.is_some();
        self.pooled = false;
    }

    #[inline]
    pub(super) fn bump_splice(
        &mut self,
        prev_hash: u64,
        new_hash: u64,
        at: usize,
        removed: usize,
        inserted: usize,
        new_len: usize,
    ) {
        self.bump_splice_inner(prev_hash, new_hash, at, removed, inserted, new_len, true);
    }

    #[inline]
    pub(super) fn bump_amend(
        &mut self,
        prev_hash: u64,
        new_hash: u64,
        at: usize,
        removed: usize,
        inserted: usize,
        new_len: usize,
    ) {
        self.bump_splice_inner(prev_hash, new_hash, at, removed, inserted, new_len, false);
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn set_burst_splice(
        &mut self,
        prev_rev: u64,
        prev_hash: u64,
        new_hash: u64,
        at: usize,
        removed: usize,
        inserted: usize,
        new_len: usize,
    ) {
        let new_rev = self.rev;
        self.cached_hash = Some((new_len, new_hash));
        self.certified_buf = None;
        self.last_edit = match (u32::try_from(at), u32::try_from(removed), u32::try_from(inserted)) {
            (Ok(at), Ok(removed), Ok(inserted)) if new_rev != prev_rev => {
                Some(LastEdit { prev_rev, new_rev, prev_hash, new_hash, at, removed, inserted })
            }
            _ => None,
        };
        self.reserve_slack = self.last_edit.is_some();
        self.pooled = false;
    }

    #[inline]
    pub(super) fn reset(&mut self) {
        self.rev = 0;
        self.prev_edit = None;
        self.last_edit = None;
        self.cached_hash = None;
        self.certified_buf = None;
        self.reserve_slack = false;
        self.pooled = false;
    }

    #[inline]
    pub(super) fn reset_for_pool(&mut self) {
        self.reset();
        self.pooled = true;
    }
}

impl PartialEq for EditRevision {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// Mirrors whether the bound `text_input` has `El::single_line`.
/// Before a field mounts, standalone [`TextEdit::secure`] defaults to single-line.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum LineMode {
    #[default]
    Default,
    Single,
    Multi,
}

/// How a field draws its text, read from its secure setting, its reveal toggle and its line
/// mode. The toggle is kept on a plain field too, so `.revealed(true).secure()` reveals in
/// either order.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Masking {
    /// Not secure: the text as typed.
    Plain,
    /// Secure and revealed: the plain characters, with every other secure protection kept.
    Shown,
    /// Secure and hidden: one bullet per character on one line, or a fixed mask over several.
    Hidden { multiline: bool },
}

impl TextEdit {
    /// Monotonic revision counter bumped whenever the field's text bytes or secure/revealed
    /// masking change.
    #[inline]
    pub fn content_revision(&self) -> u64 {
        self.content_rev.get()
    }

    /// Byte-level splice coordinates of the most recent single-range text edit, when available.
    #[doc(hidden)]
    #[inline]
    pub fn last_edit(&self) -> Option<LastEdit> {
        self.content_rev.last_edit()
    }

    /// Byte-level splice coordinates of the edit immediately preceding [`Self::last_edit`], when
    /// two chained single-range edits occurred consecutively.
    #[doc(hidden)]
    #[inline]
    pub fn prev_edit(&self) -> Option<LastEdit> {
        self.content_rev.prev_edit()
    }

    /// Stable per-model identifier preserved across `clone()` and `view_snapshot()`.
    #[doc(hidden)]
    #[inline]
    pub fn model_id(&self) -> u64 {
        self.identity.id()
    }

    /// Zero-allocation `(byte_len, fx_hash)` fingerprint of `self.text` for exact text-change
    /// detection without cloning or wiping the buffer. Always hashes live bytes so out-of-band
    /// writes to `pub TextEdit.text` are detected immediately.
    #[doc(hidden)]
    #[inline]
    pub fn text_fingerprint(&self) -> (usize, u64) {
        (self.text.len(), fx_hash_bytes(self.text.as_bytes()))
    }

    /// Raw 64-bit FxHash matching [`Self::text_fingerprint`] for debug verification.
    #[doc(hidden)]
    #[inline]
    pub fn hash_bytes(bytes: &[u8]) -> u64 {
        fx_hash_bytes(bytes)
    }


    /// Returns the last cached `fx_hash` when `self.text.len()` still matches its recorded length.
    #[doc(hidden)]
    #[inline]
    pub fn cached_text_hash(&self) -> Option<u64> {
        self.content_rev.cached_hash(self.text.len())
    }

    /// Computes `fx_hash_bytes(&self.text)` over live bytes and marks this detached snapshot's
    /// hash certified for downstream shape-keying, layout hint verification, and caret-follow
    /// checks.
    #[doc(hidden)]
    #[inline]
    pub fn certify_text_hash(&mut self) -> u64 {
        let len = self.text.len();
        let hash = fx_hash_bytes(self.text.as_bytes());
        self.content_rev.set_certified_hash(
            self.text.as_ptr().addr(),
            self.text.capacity(),
            len,
            hash,
        );
        hash
    }

    /// Returns the certified hash stamped by [`Self::certify_text_hash`],
    /// [`Self::certified_preedit_display`], [`Self::view_snapshot_certified`], or
    /// [`Self::refresh_view_snapshot_certified_into`] while `self.text`'s `(ptr, capacity, len)`
    /// and revision remain unchanged.
    #[doc(hidden)]
    #[inline]
    pub fn certified_text_hash(&self) -> Option<u64> {
        self.content_rev.certified_hash(
            self.text.as_ptr().addr(),
            self.text.capacity(),
            self.text.len(),
        )
    }

    /// Clears any certified-hash tag on `self` without modifying `content_revision` or
    /// `last_edit`.
    #[doc(hidden)]
    #[inline]
    pub fn clear_certified_text_hash(&mut self) {
        self.content_rev.clear_certified();
    }

    #[doc(hidden)]
    pub fn masking(&self) -> Masking {
        match (self.secure, self.revealed) {
            (false, _) => Masking::Plain,
            (true, true) => Masking::Shown,
            (true, false) => Masking::Hidden { multiline: !self.is_single_line() },
        }
    }

    /// The text draws as bullets, which caret motion treats as one word on one line.
    #[doc(hidden)]
    pub fn is_masked(&self) -> bool {
        matches!(self.masking(), Masking::Hidden { .. })
    }

    /// Password editing: masked display, no undo, copy, cut or IME. All model buffers are
    /// wiped on drop; secure replacements also wipe the previous allocation before freeing it.
    pub fn secure(mut self) -> Self { self.set_secure(true); self }

    pub fn is_secure(&self) -> bool { self.secure }

    pub fn set_secure(&mut self, secure: bool) {
        if self.secure != secure {
            self.content_rev.bump();
            self.clear_drag_anchor();
        }
        self.secure = secure;
        if secure {
            self.history = history::empty_history();
            if self.group.is_open() {
                self.group = Group::Unrecorded;
            }
            self.secondary.clear();
            self.marks.clear();
            self.blocks.clear();
            self.soft_breaks.clear();
            self.concealed.clear();
            self.replacements.clear();
            self.forget_display_maps();
            self.typing = Typing::Inherited;
            self.cancel_composition();
        } else if let Group::Unrecorded = self.group {
            // A group opened while secure starts recording from here.
            self.sync_invariants();
            self.group = Group::Open(self.snapshot_now(), Vec::new());
        }
    }

    /// Show the plain characters of a [`secure`](Self::secure) field while keeping all other
    /// secure protections: no undo, copy, cut, IME or accessibility text, redacted [`Debug`],
    /// and zeroized buffers.
    /// Rune-owned source buffers are wiped; third-party shaping scratch used while revealed
    /// is released after shaping but is not guaranteed zeroized.
    pub fn revealed(mut self, revealed: bool) -> Self { self.set_revealed(revealed); self }

    pub fn is_revealed(&self) -> bool { self.revealed }

    pub fn set_revealed(&mut self, revealed: bool) {
        if self.revealed != revealed {
            self.revealed = revealed;
            self.content_rev.bump();
        }
    }

    #[doc(hidden)]
    pub fn is_single_line(&self) -> bool {
        match self.line_mode {
            LineMode::Default => self.secure,
            LineMode::Single => true,
            LineMode::Multi => false,
        }
    }

    #[doc(hidden)]
    pub fn set_single_line(&mut self, single_line: bool) {
        self.line_mode = if single_line { LineMode::Single } else { LineMode::Multi };
    }

    /// Whether this is a multi-line secure field in hidden mode (`secure && !revealed && !single_line`).
    #[doc(hidden)]
    pub fn is_hidden_multiline(&self) -> bool {
        self.masking() == Masking::Hidden { multiline: true }
    }

    /// The text a secure field draws: its mask while hidden, its characters while revealed.
    pub(super) fn masked_display(&self) -> String {
        match self.masking() {
            Masking::Hidden { multiline: false } => {
                let count = if self.text.is_ascii() { self.text.len() } else { self.text.chars().count() };
                "•".repeat(count)
            }
            Masking::Hidden { multiline: true } if !self.text.is_empty() => MULTILINE_SECURE_MASK.to_owned(),
            Masking::Hidden { multiline: true } => String::new(),
            Masking::Plain | Masking::Shown => self.text.clone(),
        }
    }

    /// For a secure field that has started exiting: wipe the secret and keep only its mask, so
    /// the field paints the same dots (no placeholder) through the exit with no plaintext.
    #[doc(hidden)]
    pub fn conceal(&mut self) {
        if !self.secure { return; }
        self.revealed = false;
        let mask = self.masked_display();
        self.replace_text(mask);
    }

    /// Map model bytes to the bullet layout's bytes and back. Each Unicode scalar gets one
    /// bullet in single-line mode so UTF-8 length never changes caret/selection alignment;
    /// hidden multi-line fields pin the visual caret to the end of the fixed mask and map
    /// pointer hits to the end of the model.
    #[doc(hidden)]
    pub fn display_index(&self, byte: usize) -> usize {
        match self.masking() {
            Masking::Hidden { multiline: true } => if self.text.is_empty() { 0 } else { MULTILINE_SECURE_MASK.len() },
            Masking::Hidden { multiline: false } => {
                let prefix = &self.text[..Self::clamp_char_boundary(&self.text, byte)];
                let chars = if prefix.is_ascii() { prefix.len() } else { prefix.chars().count() };
                chars * '•'.len_utf8()
            }
            Masking::Plain | Masking::Shown => {
                let byte = Self::clamp_char_boundary(&self.text, byte);
                if !self.secure && (self.has_display_transforms() || self.preedit().is_some()) {
                    self.display_map_cow().model_to_display(byte)
                } else {
                    byte
                }
            }
        }
    }

    #[doc(hidden)]
    pub fn model_index(&self, byte: usize) -> usize {
        match self.masking() {
            Masking::Hidden { multiline: true } => self.text.len(),
            Masking::Hidden { multiline: false } => {
                let char_idx = byte / '•'.len_utf8();
                if self.text.is_ascii() {
                    char_idx.min(self.text.len())
                } else {
                    self.text.char_indices().nth(char_idx).map_or(self.text.len(), |(i, _)| i)
                }
            }
            Masking::Plain | Masking::Shown => {
                let raw = if !self.secure && (self.has_display_transforms() || self.preedit().is_some()) {
                    self.display_map_cow().display_to_model(byte)
                } else {
                    byte.min(self.text.len())
                };
                Self::clamp_char_boundary(&self.text, raw)
            }
        }
    }

    #[doc(hidden)]
    pub fn display_selection_range(&self, a: usize, b: usize) -> (usize, usize) {
        let a = Self::clamp_char_boundary(&self.text, a);
        let b = Self::clamp_char_boundary(&self.text, b);
        if self.is_hidden_multiline() {
            if a == b || self.text.is_empty() { (0, 0) } else { (0, MULTILINE_SECURE_MASK.len()) }
        } else if a == b || !self.has_replacements() {
            (self.display_index(a), self.display_index(b))
        } else {
            let map = self.display_map_cow();
            if a < b {
                (map.model_to_display(a), map.model_to_display_end(b))
            } else {
                (map.model_to_display_end(a), map.model_to_display(b))
            }
        }
    }

    // A fixed mask has no visible interior positions. Preserve the revealed selection until
    // an edit occurs, then treat it as either the whole secret or an insertion at its end.
    pub(super) fn normalize_hidden_selection(&mut self) {
        if self.is_hidden_multiline() {
            let selected = self.anchor != self.focus;
            self.focus = self.text.len();
            self.anchor = if selected { 0 } else { self.focus };
        }
    }
}

#[cfg(test)]
#[path = "secure_tests.rs"]
mod tests;
