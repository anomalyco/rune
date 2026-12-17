//! Password fields: the secure setting, the reveal toggle, and how a masked field maps model
//! bytes to the bullets it draws.

use super::*;

/// Fixed mask shown by a hidden multi-line secure field when non-empty, hiding both byte length
/// and line count.
#[doc(hidden)]
pub const MULTILINE_SECURE_MASK: &str = "••••••••••••";

const FX_K: u64 = 0x517c_c1b7_2722_0a95;

#[inline]
fn fx_hash_step(h: u64, word: u64) -> u64 {
    (h.rotate_left(5) ^ word).wrapping_mul(FX_K)
}

/// Hashes an 8-byte-aligned prefix slice into an intermediate FxHash state so splice edits
/// compute both pre- and post-edit full-document hashes while scanning the unchanged prefix once.
#[inline]
pub(crate) fn fx_hash_aligned_prefix(bytes: &[u8]) -> u64 {
    debug_assert_eq!(bytes.len() % 8, 0);
    let mut h = 0u64;
    let (chunks, _) = bytes.as_chunks::<8>();
    for &chunk in chunks {
        h = fx_hash_step(h, u64::from_le_bytes(chunk));
    }
    h
}

/// Finishes an FxHash started by [`fx_hash_aligned_prefix`] over the remaining tail bytes and
/// total byte length; bit-for-bit identical to [`fx_hash_bytes`] over the full slice.
#[inline]
pub(crate) fn fx_hash_from_prefix(mut h: u64, tail_bytes: &[u8], total_len: usize) -> u64 {
    let (chunks, rem) = tail_bytes.as_chunks::<8>();
    for &chunk in chunks {
        h = fx_hash_step(h, u64::from_le_bytes(chunk));
    }
    if !rem.is_empty() {
        let mut tail = [0u8; 8];
        tail[..rem.len()].copy_from_slice(rem);
        h = fx_hash_step(h, u64::from_le_bytes(tail));
    }
    fx_hash_step(h, total_len as u64)
}

/// Finishes two FxHashes from a shared aligned-prefix state `h` by interleaving their 8-byte
/// chunk streams so both serial dependency chains execute in parallel on out-of-order CPUs.
/// Bit-for-bit identical to calling [`fx_hash_from_prefix`] independently on each tail.
#[inline]
pub(crate) fn fx_hash_pair_from_prefix(
    h: u64,
    tail_a: &[u8],
    total_len_a: usize,
    tail_b: &[u8],
    total_len_b: usize,
) -> (u64, u64) {
    let (chunks_a, _) = tail_a.as_chunks::<8>();
    let (chunks_b, _) = tail_b.as_chunks::<8>();
    let (mut ha, mut hb) = (h, h);
    for (&ca, &cb) in chunks_a.iter().zip(chunks_b) {
        ha = fx_hash_step(ha, u64::from_le_bytes(ca));
        hb = fx_hash_step(hb, u64::from_le_bytes(cb));
    }
    let done = chunks_a.len().min(chunks_b.len()) * 8;
    (
        fx_hash_from_prefix(ha, &tail_a[done..], total_len_a),
        fx_hash_from_prefix(hb, &tail_b[done..], total_len_b),
    )
}

/// Fast, zero-allocation 64-bit FxHash over raw UTF-8 bytes for content fingerprinting.
#[inline]
pub(crate) fn fx_hash_bytes(bytes: &[u8]) -> u64 {
    fx_hash_from_prefix(0, bytes, bytes.len())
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
    last_edit: Option<LastEdit>,
    /// Last computed `(byte_len, fx_hash)` for `TextEdit::text` at `rev`.
    cached_hash: Option<(usize, u64)>,
    /// True only when `cached_hash` was freshly certified on a detached snapshot that external
    /// callers cannot mutate via `pub TextEdit.text`.
    certified: bool,
    /// True when this revision came from a direct splice edit (rather than `amend_text`), so
    /// large `view_snapshot` allocations reserve bounded typing headroom.
    reserve_slack: bool,
}

impl EditRevision {
    #[inline]
    pub(super) fn get(self) -> u64 {
        self.rev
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
    pub(super) fn cached_hash(self, len: usize) -> Option<u64> {
        self.cached_hash.and_then(|(l, h)| (l == len).then_some(h))
    }

    #[inline]
    pub(super) fn certified_hash(self, len: usize) -> Option<u64> {
        self.certified.then(|| self.cached_hash(len)).flatten()
    }


    #[inline]
    pub(super) fn set_certified_hash(&mut self, len: usize, hash: u64) {
        self.cached_hash = Some((len, hash));
        self.certified = true;
    }

    #[inline]
    pub(super) fn detached(self) -> Self {
        Self { certified: false, ..self }
    }

    #[inline]
    pub(super) fn bump(&mut self) {
        self.rev = self.rev.saturating_add(1);
        self.last_edit = None;
        self.cached_hash = None;
        self.certified = false;
        self.reserve_slack = false;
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
        self.certified = false;
        self.last_edit = match (u32::try_from(at), u32::try_from(removed), u32::try_from(inserted)) {
            (Ok(at), Ok(removed), Ok(inserted)) if new_rev != prev_rev => {
                Some(LastEdit { prev_rev, new_rev, prev_hash, new_hash, at, removed, inserted })
            }
            _ => None,
        };
        self.reserve_slack = reserve_slack && self.last_edit.is_some();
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
    pub(super) fn reset(&mut self) {
        self.rev = 0;
        self.last_edit = None;
        self.cached_hash = None;
        self.certified = false;
        self.reserve_slack = false;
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

    /// Computes `fx_hash_bytes(&self.text)` once and marks this detached snapshot's hash certified
    /// for downstream shape-keying, layout hint verification, and caret-follow checks.
    #[doc(hidden)]
    #[inline]
    pub fn certify_text_hash(&mut self) -> u64 {
        let len = self.text.len();
        let hash = fx_hash_bytes(self.text.as_bytes());
        self.content_rev.set_certified_hash(len, hash);
        hash
    }

    /// Returns the certified `fx_hash` stamped by [`Self::certify_text_hash`], when valid.
    #[doc(hidden)]
    #[inline]
    pub fn certified_text_hash(&self) -> Option<u64> {
        self.content_rev.certified_hash(self.text.len())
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
