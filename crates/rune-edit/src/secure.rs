//! Password fields: the secure setting, the reveal toggle, and how a masked field maps model
//! bytes to the bullets it draws.

use super::*;

/// Fixed mask shown by a hidden multi-line secure field when non-empty, hiding both byte length
/// and line count.
#[doc(hidden)]
pub const MULTILINE_SECURE_MASK: &str = "••••••••••••";

/// Fast, zero-allocation 64-bit FxHash over raw UTF-8 bytes for content fingerprinting.
#[inline]
pub(crate) fn fx_hash_bytes(bytes: &[u8]) -> u64 {
    const K: u64 = 0x517c_c1b7_2722_0a95;
    let mut h = (bytes.len() as u64).wrapping_mul(K);
    let (chunks, rem) = bytes.as_chunks::<8>();
    for &chunk in chunks {
        h = (h.rotate_left(5) ^ u64::from_le_bytes(chunk)).wrapping_mul(K);
    }
    if !rem.is_empty() {
        let mut tail = [0u8; 8];
        tail[..rem.len()].copy_from_slice(rem);
        h = (h.rotate_left(5) ^ u64::from_le_bytes(tail)).wrapping_mul(K);
    }
    h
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
    pub(super) fn bump(&mut self) {
        self.rev = self.rev.saturating_add(1);
        self.last_edit = None;
    }

    #[inline]
    pub(super) fn bump_splice(
        &mut self,
        prev_hash: u64,
        new_hash: u64,
        at: usize,
        removed: usize,
        inserted: usize,
    ) {
        let prev_rev = self.rev;
        let new_rev = prev_rev.saturating_add(1);
        self.rev = new_rev;
        self.last_edit = match (u32::try_from(at), u32::try_from(removed), u32::try_from(inserted)) {
            (Ok(at), Ok(removed), Ok(inserted)) if new_rev != prev_rev => {
                Some(LastEdit { prev_rev, new_rev, prev_hash, new_hash, at, removed, inserted })
            }
            _ => None,
        };
    }

    #[inline]
    pub(super) fn reset(&mut self) {
        self.rev = 0;
        self.last_edit = None;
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
    /// detection without cloning or wiping the buffer.
    #[doc(hidden)]
    #[inline]
    pub fn text_fingerprint(&self) -> (usize, u64) {
        (self.text.len(), fx_hash_bytes(self.text.as_bytes()))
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
                if self.has_display_transforms() {
                    self.transform_model_to_display(byte)
                } else {
                    byte.min(self.text.len())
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
                if self.has_display_transforms() {
                    self.transform_display_to_model(byte)
                } else {
                    byte.min(self.text.len())
                }
            }
        }
    }

    #[doc(hidden)]
    pub fn display_selection_range(&self, a: usize, b: usize) -> (usize, usize) {
        if self.is_hidden_multiline() {
            if a == b || self.text.is_empty() { (0, 0) } else { (0, MULTILINE_SECURE_MASK.len()) }
        } else if a == b || !self.has_replacements() {
            (self.display_index(a), self.display_index(b))
        } else if a < b {
            (self.transform_model_to_display(a), self.transform_model_to_display_end(b))
        } else {
            (self.transform_model_to_display_end(a), self.transform_model_to_display(b))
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
