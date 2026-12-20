//! Single and rich text-field editing: the attributed model an app owns (`TextEdit`) and the
//! key/IME events the shell routes to the focused field. Movement that depends on wrapping
//! (up/down, line start/end) uses the field's current Parley layout, rebuilt by the runtime
//! before each event.
//!
//! Invariants: `anchor` and `focus` are byte offsets on char boundaries of `text`; preedit text
//! is never part of `text` until committed; inline `marks` are non-empty char-boundary byte
//! ranges sorted by start; `blocks()` exposes one entry per `\n`-separated line of `text` (stored sparsely).

use std::ops::Range;
use std::sync::Arc;

use rune_core::color::Color;
#[cfg(feature = "json")]
use rune_core::zeroize::Zeroizing;
use rune_text_types::Link;

mod amend;
mod blocks;
mod budget;
mod caret_motion;
mod commands;
mod direction_keys;
mod display;
mod drag;
mod display_map;
mod document;
mod format;
mod history;
#[cfg(feature = "json")]
mod history_json;
mod html;
mod ime;
mod input;
mod keys;
mod marks;
mod model;
mod multi_caret;
mod pills;
mod replace;
mod rules;
mod secret;
mod secure;
mod substitutions;
mod typing;

pub use budget::{BudgetScope, InputBudget, LengthUnit};
#[doc(hidden)]
pub use caret_motion::{
    Arrow as CaretArrow, CaretMove, Landing as CaretLanding, classify_caret_key, classify_caret_key_on, collapse_edge,
    home_end_is_doc, next_word_in, next_word_in_on, prev_word_in, space_ahead, visual_in,
};
#[doc(hidden)]
pub use commands::{EditCmd, KeyCommands};
#[doc(hidden)]
pub use direction_keys::{DirChord, step_dir_chord};
#[doc(hidden)]
pub use display::PreeditDisplay;
pub use display_map::{DisplayMap, DisplaySpan};
pub use drag::DraggedSlice;
#[doc(hidden)]
pub use history::History;
pub use html::{HtmlImage, HtmlOptions, HtmlPill, IMAGE_FALLBACK_LABEL};
pub use ime::{Clause, Ime, ImeText};
#[doc(hidden)]
pub use ime::IME_WINDOW_BYTES;
pub use keys::{Key, KeyEvent, KeyModifierState, KeyPlatform, KeySide, MediaKey, Modifier, Mods};
#[doc(hidden)]
pub use keys::{ALT, CTRL, HYPER, PRIMARY, SHIFT, SUPER, fold, held};
pub use model::{
    Block, CodeBlockStyle, MAX_HEADING_LEVEL, MAX_LIST_LEVEL, Mark, MarkRange, ParagraphInfo,
    RichStyle,
};
pub use multi_caret::{Caret, SavedCaret};
#[doc(hidden)]
pub use multi_caret::CaretStamp;
#[doc(hidden)]
pub use replace::{next_char, prev_backspace, prev_char};
pub use rune_core::Affinity;
pub use secret::{SecretInput, SecretString, SecretVisibility};
#[doc(hidden)]
pub use secure::{LastEdit, MULTILINE_SECURE_MASK, Masking};
pub use substitutions::{QuoteStyle, TextReplacement, TextSubstitutions};

use blocks::{BlockStore, SharedSlice, SparseBlocks};
use budget::EditOrigin;
use caret_motion::Column;
use direction_keys::FieldDir;
use display_map::PlainMapCache;
use history::{EditKind, EditedTag, Group};
use multi_caret::SecondaryCaret;
use replace::{count_newlines, flat_offset, flat_runs, flatten_line};
use secure::{EditRevision, LineMode};
use typing::Typing;

#[derive(Clone, Default, PartialEq)]
pub struct TextEdit {
    /// Use `replace_text` to replace a secret without leaving its old allocation behind.
    pub text: String,
    pub anchor: usize,
    pub focus: usize,
    /// Additional carets/selections for multi-cursor editing; empty in single-caret mode.
    secondary: Vec<SecondaryCaret>,
    /// The input method's composition (`TextEdit::preedit`).
    composition: ime::Composition,
    pub focused: bool,
    marks: SharedSlice<MarkRange>,
    blocks: BlockStore,
    /// Line indices (`> 0`) created by `Shift+Return` (`<br>`): indented with their block,
    /// without starting a new list marker or incrementing list numbering.
    pub(crate) soft_breaks: SharedSlice<u32>,
    /// The style the next typed text takes: a mark toggled on an empty selection arms it.
    typing: Typing,
    history: Arc<History>,
    /// Stable per-model identity preserved across `clone()` and `view_snapshot()` without
    /// coupling focus routing to `Arc<History>`.
    identity: secure::ModelIdentity,
    /// Set inside [`TextEdit::undo_group`]: edits record nothing until the outermost group ends.
    group: Group,
    secure: bool,
    revealed: bool,
    /// Mirrors the field's `El::single_line()`; the runtime sets it before each edit.
    line_mode: LineMode,
    /// Length budget (`El::max_len` / `El::input_budget` / `TextEdit::set_input_budget`).
    input_budget: Option<InputBudget>,
    /// Opt-in macOS code-editor mode: plain `Home`/`End` move to the current visual line's edges
    /// instead of the document's ends. Off by default.
    line_home_end: bool,
    /// Multi-line document-editor mode: plain `Return` inserts a newline and primary+`Return` submits.
    return_inserts_newline: bool,
    /// Formatting keys and rich paste are on (see [`TextEdit::rich`]).
    rich: bool,
    /// The mark kinds this field keeps, one bit per [`Mark::kind_order`]; `None` keeps
    /// [`DEFAULT_ALLOWED_MARKS`] (every kind except [`Mark::Color`]).
    allowed_marks: Option<u16>,
    /// The block kinds this field keeps ([`Block::kind_bit`]); `None` keeps all.
    allowed_blocks: Option<u16>,
    /// Whether a user has edited the value since `replace_text`.
    edited_tag: EditedTag,
    content_rev: EditRevision,
    /// The column a run of Up and Down keeps.
    column: Column,
    /// Which side of `focus` the caret is drawn on where two runs of different direction meet:
    /// a byte there has a place at the end of one run and at the start of the other. Arrows
    /// and presses set it; anything else puts it before the byte that follows.
    #[doc(hidden)]
    pub affinity: Affinity,
    /// The direction Ctrl+Left Shift or Ctrl+Right Shift set (`direction_keys`).
    dir: FieldDir,
    /// Sorted, disjoint byte ranges of `text` concealed from layout, caret stops and a11y.
    concealed: Vec<Range<usize>>,
    /// Sorted, disjoint `(model_range, replacement)` ranges drawn in place of `text` bytes.
    replacements: Vec<(Range<usize>, String)>,
    /// The display map those transforms draw, built on first use and dropped when they change.
    /// Derived state, so `PartialEq` compares the transforms rather than the cache.
    plain_map: PlainMapCache,
    /// Strict left-to-right byte-order drawing, bypassing UAX #9 bidi reordering.
    byte_order: bool,
    /// Automatic text substitutions (`smart_quotes`, `smart_dashes`, `text_replacement`).
    substitutions: TextSubstitutions,
    /// User-defined text replacements consulted when `substitutions.text_replacement` is on.
    text_replacements: Option<Arc<[TextReplacement]>>,
    /// Optional locale/user typographic quote pair used by Smart Quotes.
    quote_style: Option<Arc<QuoteStyle>>,
    /// Active pointer-drag anchor and additive caret baseline paired with the runtime's current
    /// gesture so `amend_text` remaps them alongside carets. Excluded from `PartialEq`, `Hash`,
    /// `Debug`, and detached view snapshots; preserved across `Clone`.
    drag_anchor: amend::DragAnchorSlot,
}

impl std::fmt::Debug for TextEdit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s = f.debug_struct("TextEdit");
        if self.secure {
            s.field("text", &"[redacted]")
                .field("anchor", &"[redacted]")
                .field("focus", &"[redacted]");
        } else {
            s.field("text", &self.text)
                .field("anchor", &self.anchor)
                .field("focus", &self.focus);
            if !self.secondary.is_empty() {
                let extra: Vec<Caret> = self.secondary.iter().map(SecondaryCaret::as_caret).collect();
                s.field("secondary", &extra);
            }
        }
        s.field("focused", &self.focused)
            .field("marks", &self.marks).field("blocks", &self.blocks)
            .field("secure", &self.secure).field("revealed", &self.revealed).finish_non_exhaustive()
    }
}

/// Hashes everything a field draws: text, selection, IME composition, focus, marks, blocks and
/// whether it's secure or revealed. Pass the edit itself in a `memo` version so
/// the field redraws as the caret or rich formatting changes. A hidden secure field hashes its
/// length (single-line) or non-empty state (multi-line), not its text.
impl std::hash::Hash for TextEdit {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        match self.masking() {
            Masking::Hidden { multiline: true } => {
                (!self.text.is_empty()).hash(h);
                (self.anchor != self.focus).hash(h);
            }
            Masking::Hidden { multiline: false } => {
                self.text.chars().count().hash(h);
                self.anchor.hash(h);
                self.focus.hash(h);
            }
            Masking::Plain | Masking::Shown => {
                self.text.hash(h);
                self.anchor.hash(h);
                self.focus.hash(h);
                if !self.secondary.is_empty() {
                    self.secondary.len().hash(h);
                    for c in &self.secondary {
                        c.anchor.hash(h);
                        c.focus.hash(h);
                    }
                }
            }
        }
        self.composition.hash(h);
        self.focused.hash(h);
        self.marks.hash(h);
        if !self.secure {
            self.blocks.hash(h);
        }
        self.soft_breaks.hash(h);
        self.typing.hash(h);
        self.secure.hash(h);
        self.revealed.hash(h);
        self.is_single_line().hash(h);
        self.dir.hash(h);
        if !self.secure && !self.concealed.is_empty() {
            self.concealed.hash(h);
        }
        if !self.secure && !self.replacements.is_empty() {
            self.replacements.hash(h);
        }
        if self.byte_order {
            self.byte_order.hash(h);
        }
    }
}

impl Drop for TextEdit {
    #[inline(never)]
    fn drop(&mut self) {
        wipe(&mut self.text);
        self.composition.clear_for_drop();
    }
}

pub(crate) use rune_core::wipe;
#[doc(hidden)]
pub use rune_core::Wiped;

/// What an edit asks of the host.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EditOutcome {
    pub submit: bool,
    pub copy: Option<String>,
    pub blur: bool,
}

const LARGE_SNAPSHOT_SLACK_MIN_LEN: usize = 64 * 1024;
const LARGE_SNAPSHOT_SLACK_MIN_BYTES: usize = 16 * 1024;
const LARGE_SNAPSHOT_SLACK_MAX_BYTES: usize = 256 * 1024;
const LARGE_SNAPSHOT_CAP_ALIGN: usize = 4096;

/// Target `String` capacity for an edited non-secure view snapshot of `len` bytes.
///
/// Below `64 KiB`, returns exact-fit `len`. At or above `64 KiB`, adds `len / 16` clamped to
/// `[16 KiB, 256 KiB]` and rounded up to a `4 KiB` page boundary so large drafts reserve bounded
/// editing headroom (`+256 KiB` on a `10 MiB` note) instead of doubling to `20 MiB`.
#[inline]
pub(crate) fn non_secure_snapshot_capacity(len: usize) -> usize {
    if len < LARGE_SNAPSHOT_SLACK_MIN_LEN {
        return len;
    }
    let slack = (len >> 4).clamp(LARGE_SNAPSHOT_SLACK_MIN_BYTES, LARGE_SNAPSHOT_SLACK_MAX_BYTES);
    let target = len.saturating_add(slack);
    target.checked_next_multiple_of(LARGE_SNAPSHOT_CAP_ALIGN).unwrap_or(target)
}

/// Copies `src` into empty `dst` (which already has `capacity() >= src.len()`) while computing its
/// seed-0 `XXH64` fingerprint. Above 32 KiB, interleaves 16 KiB UTF-8-aligned copies and hash
/// updates so each chunk stays hot in L1d instead of scanning a multi-megabyte snapshot twice.
fn copy_and_hash_str(src: &str, dst: &mut String) -> u64 {
    const CHUNK_BYTES: usize = 16 * 1024;
    debug_assert!(dst.is_empty());
    debug_assert!(dst.capacity() >= src.len());
    if src.len() <= CHUNK_BYTES * 2 {
        dst.push_str(src);
        return secure::fx_hash_bytes(src.as_bytes());
    }
    let mut hasher = secure::TextHasher::new();
    let mut pos = 0;
    while pos < src.len() {
        let end = src.floor_char_boundary((pos + CHUNK_BYTES).min(src.len()));
        let chunk = &src[pos..end];
        dst.push_str(chunk);
        hasher.update(chunk.as_bytes());
        pos = end;
    }
    hasher.finish()
}

impl TextEdit {
    /// Recommended `String` capacity (in bytes) for a non-secure [`TextEdit`] holding `len` UTF-8
    /// bytes of text.
    ///
    /// Below `64 KiB`, returns exact-fit `len`. At or above `64 KiB`, adds `max(len / 8, 16 KiB)`
    /// and rounds up to a `4 KiB` page boundary using checked arithmetic. Whenever `len` fits in
    /// `isize::MAX` (`String::with_capacity`'s allocation ceiling), the result is clamped to
    /// `isize::MAX as usize` so spare headroom never recommends an unallocatable capacity; inputs
    /// above `isize::MAX as usize` saturate at `usize::MAX` without wrapping or panicking.
    ///
    /// Callers loading a large document of known length can pre-size their `String` **before**
    /// reading and pass it to [`TextEdit::new`] or [`TextEdit::replace_text`] with zero-copy
    /// ownership transfer, avoiding a first-edit reallocation while keeping drop-time wiping
    /// proportional to the document (`+1.25 MiB` on a `10 MiB` note instead of doubling to
    /// `20 MiB`). Non-secure edits, undo/redo, and multi-caret rebuilds that must allocate use
    /// the same sizing rule; secure models ([`Self::secure`]) and full-capacity wiping on
    /// [`Drop`] are unchanged.
    ///
    /// ```
    /// use rune_edit::TextEdit;
    /// let cap = TextEdit::editing_capacity(128 * 1024);
    /// let mut buf = String::with_capacity(cap);
    /// buf.push_str(&"a".repeat(128 * 1024));
    /// let edit = TextEdit::new(buf);
    /// assert_eq!(edit.text.capacity(), cap);
    /// ```
    #[inline]
    pub const fn editing_capacity(len: usize) -> usize {
        if len < LARGE_SNAPSHOT_SLACK_MIN_LEN {
            return len;
        }
        let eighth = len >> 3;
        let slack = if eighth > LARGE_SNAPSHOT_SLACK_MIN_BYTES {
            eighth
        } else {
            LARGE_SNAPSHOT_SLACK_MIN_BYTES
        };
        let target = len.saturating_add(slack);
        let cap = match target.checked_next_multiple_of(LARGE_SNAPSHOT_CAP_ALIGN) {
            Some(aligned) => aligned,
            None => target,
        };
        if len <= isize::MAX as usize && cap > isize::MAX as usize {
            isize::MAX as usize
        } else {
            cap
        }
    }

    /// Internal alias for [`Self::editing_capacity`], which already clamps headroom to
    /// `isize::MAX as usize` whenever `len` fits.
    #[inline]
    pub(crate) const fn bounded_editing_capacity(len: usize) -> usize {
        Self::editing_capacity(len)
    }

    /// Target allocation capacity for a freshly allocated `self.text` buffer of `len` bytes:
    /// exact-fit `len` for secure models, [`Self::bounded_editing_capacity`] for non-secure models.
    #[inline]
    pub(crate) fn text_alloc_capacity(&self, len: usize) -> usize {
        if self.secure { len } else { Self::bounded_editing_capacity(len) }
    }

    /// Reserves proportional `1/8` editing headroom before growing a large non-secure `self.text`
    /// buffer in place, leaving secure models and already-sufficient capacities untouched.
    #[inline]
    pub(crate) fn reserve_for_text_len(&mut self, new_len: usize) {
        if !self.secure
            && new_len > self.text.capacity()
            && new_len >= LARGE_SNAPSHOT_SLACK_MIN_LEN
            && new_len <= isize::MAX as usize
        {
            let target = Self::bounded_editing_capacity(new_len);
            self.text.reserve_exact(target - self.text.len());
        }
    }

    /// Builds a read-only view snapshot for `InputSpec` / kit builders, cloning display and
    /// selection state while detaching `history` so `Arc::strong_count(&self.history)` stays `1`
    /// and subsequent edits mutate undo history in place with zero allocations.
    #[doc(hidden)]
    pub fn view_snapshot(&self) -> TextEdit {
        self.view_snapshot_inner(false)
    }

    /// Like [`Self::view_snapshot`], and when this field is a non-empty plain direct-display
    /// field, fingerprints the live copied bytes during the copy so downstream view sync skips a
    /// second full-text pass while still catching out-of-band `pub TextEdit.text` writes.
    #[doc(hidden)]
    pub fn view_snapshot_certified(&self) -> TextEdit {
        self.view_snapshot_inner(true)
    }

    fn view_snapshot_inner(&self, certify: bool) -> TextEdit {
        let should_certify = certify && self.is_direct_display() && !self.text.is_empty();
        let (text, certified_hash) = if should_certify {
            let cap = if !self.content_rev.reserve_slack()
                || self.text.len() < LARGE_SNAPSHOT_SLACK_MIN_LEN
            {
                self.text.len()
            } else {
                non_secure_snapshot_capacity(self.text.len())
            };
            let mut buf = String::with_capacity(cap);
            let hash = copy_and_hash_str(&self.text, &mut buf);
            (buf, Some(hash))
        } else if self.secure
            || !self.content_rev.reserve_slack()
            || self.text.len() < LARGE_SNAPSHOT_SLACK_MIN_LEN
        {
            (self.text.clone(), None)
        } else {
            let mut buf = String::with_capacity(non_secure_snapshot_capacity(self.text.len()));
            buf.push_str(&self.text);
            (buf, None)
        };
        let mut content_rev = self.content_rev.detached();
        if let Some(hash) = certified_hash {
            content_rev.set_certified_hash(text.as_ptr().addr(), text.capacity(), text.len(), hash);
        }
        TextEdit {
            text,
            anchor: self.anchor,
            focus: self.focus,
            secondary: self.secondary.clone(),
            composition: self.composition.clone(),
            focused: self.focused,
            marks: self.marks.clone(),
            blocks: self.blocks.clone(),
            soft_breaks: self.soft_breaks.clone(),
            typing: self.typing.clone(),
            history: history::empty_history(),
            identity: self.identity.clone(),
            group: Group::Closed,
            secure: self.secure,
            revealed: self.revealed,
            line_mode: self.line_mode,
            input_budget: self.input_budget,
            line_home_end: self.line_home_end,
            return_inserts_newline: self.return_inserts_newline,
            rich: self.rich,
            allowed_marks: self.allowed_marks,
            allowed_blocks: self.allowed_blocks,
            edited_tag: self.edited_tag,
            content_rev,
            column: self.column,
            affinity: self.affinity,
            dir: self.dir,
            concealed: self.concealed.clone(),
            replacements: self.replacements.clone(),
            plain_map: self.plain_map.clone(),
            byte_order: self.byte_order,
            substitutions: self.substitutions,
            text_replacements: self.text_replacements.clone(),
            quote_style: self.quote_style.clone(),
            drag_anchor: amend::DragAnchorSlot::default(),
        }
    }

    /// Refreshes `dst` into a detached view snapshot of `self`, reusing `dst.text`'s heap
    /// capacity (and secondary/transform buffers) strictly when neither `self` nor `dst` is
    /// secure.
    ///
    /// When either `self` or `dst` is secure, replaces `*dst` with a fresh `view_snapshot()` so
    /// `TextEdit::drop` runs full-capacity volatile zeroization on `dst`'s previous allocation.
    #[doc(hidden)]
    pub fn refresh_view_snapshot_into(&self, dst: &mut TextEdit) {
        self.refresh_view_snapshot_inner(dst, false);
    }

    /// Like [`Self::refresh_view_snapshot_into`], and when this field is a non-empty plain
    /// direct-display field (and `dst` is non-secure), fingerprints the live copied bytes during
    /// the copy (or keeps `dst`'s matching bytes and certified hash when `dst.text` already equals
    /// `self.text`, assuming `dst.text` was not edited in place while certified).
    #[doc(hidden)]
    pub fn refresh_view_snapshot_certified_into(&self, dst: &mut TextEdit) {
        self.refresh_view_snapshot_inner(dst, true);
    }

    fn refresh_view_snapshot_inner(&self, dst: &mut TextEdit, certify: bool) {
        if self.secure || dst.secure {
            *dst = self.view_snapshot();
            return;
        }
        let should_certify = certify && self.is_direct_display() && !self.text.is_empty();
        let Self {
            text,
            anchor,
            focus,
            secondary,
            composition,
            focused,
            marks,
            blocks,
            soft_breaks,
            typing,
            history: _,
            identity,
            group: _,
            secure: _,
            revealed,
            line_mode,
            input_budget,
            line_home_end,
            return_inserts_newline,
            rich,
            allowed_marks,
            allowed_blocks,
            edited_tag,
            content_rev,
            column,
            affinity,
            dir,
            concealed,
            replacements,
            plain_map,
            byte_order,
            substitutions,
            text_replacements,
            quote_style,
            drag_anchor: _,
        } = self;
        let old_cap = dst.text.capacity();
        let should_shrink = old_cap > 65_536 && old_cap > text.len().saturating_mul(4);
        let should_grow = old_cap < text.len();
        let certified_hash = if should_shrink || should_grow {
            let grow_wiped = secure::can_grow_wiped_snapshot(should_grow, dst.text.is_empty() || dst.content_rev.is_pooled(), old_cap, text.len());
            wipe(&mut dst.text);
            let next_cap = if text.is_empty() {
                0
            } else if text.len() >= LARGE_SNAPSHOT_SLACK_MIN_LEN {
                non_secure_snapshot_capacity(text.len())
            } else if should_shrink {
                text.len().saturating_mul(2).max(4096)
            } else {
                text.len().saturating_mul(2).max(64)
            };
            if grow_wiped {
                dst.text.reserve_exact(next_cap);
                if should_certify { Some(copy_and_hash_str(text, &mut dst.text)) } else { dst.text.push_str(text); None }
            } else {
                let mut next = String::with_capacity(next_cap);
                let hash = if should_certify { Some(copy_and_hash_str(text, &mut next)) } else { next.push_str(text); None };
                dst.text = next;
                hash
            }
        } else if dst.text.len() == text.len() && dst.text.as_bytes() == text.as_bytes() {
            if should_certify { Some(dst.certified_text_hash().unwrap_or_else(|| secure::fx_hash_bytes(text.as_bytes()))) } else { None }
        } else {
            dst.text.clear();
            if should_certify {
                Some(copy_and_hash_str(text, &mut dst.text))
            } else {
                dst.text.push_str(text);
                None
            }
        };
        dst.anchor = *anchor;
        dst.focus = *focus;
        dst.secondary.clone_from(secondary);
        dst.composition.clone_from(composition);
        dst.focused = *focused;
        dst.marks = marks.clone();
        dst.blocks.clone_from(blocks);
        dst.soft_breaks = soft_breaks.clone();
        dst.typing.clone_from(typing);
        dst.history = history::empty_history();
        dst.identity.clone_from_identity(identity);
        dst.group = Group::Closed;
        dst.secure = false;
        dst.revealed = *revealed;
        dst.line_mode = *line_mode;
        dst.input_budget = *input_budget;
        dst.line_home_end = *line_home_end;
        dst.return_inserts_newline = *return_inserts_newline;
        dst.rich = *rich;
        dst.allowed_marks = *allowed_marks;
        dst.allowed_blocks = *allowed_blocks;
        dst.edited_tag = *edited_tag;
        dst.content_rev = content_rev.detached();
        if let Some(hash) = certified_hash {
            dst.content_rev.set_certified_hash(
                dst.text.as_ptr().addr(),
                dst.text.capacity(),
                dst.text.len(),
                hash,
            );
        }
        dst.column = *column;
        dst.affinity = *affinity;
        dst.dir = *dir;
        dst.concealed.clone_from(concealed);
        dst.replacements.clone_from(replacements);
        dst.plain_map.clone_from(plain_map);
        dst.byte_order = *byte_order;
        dst.substitutions = *substitutions;
        dst.text_replacements = text_replacements.clone();
        dst.quote_style = quote_style.clone();
        dst.drag_anchor.clear();
    }

    /// Clears every non-text field of a non-secure detached snapshot for pooled reuse while
    /// keeping `self.text` bytes, its heap capacity, any matching certified hash, and `identity`.
    /// Returns `false` unchanged if `self.secure` is set so the caller drops and zeroizes it.
    #[doc(hidden)]
    pub fn reset_for_non_secure_pool(&mut self) -> bool {
        if self.secure {
            return false;
        }
        self.cancel_composition();
        let certified = if self.text.is_empty() { None } else { self.certified_text_hash() };
        let Self {
            text,
            anchor,
            focus,
            secondary,
            composition,
            focused,
            marks,
            blocks,
            soft_breaks,
            typing,
            history,
            identity: _,
            group,
            secure: _,
            revealed,
            line_mode,
            input_budget,
            line_home_end,
            return_inserts_newline,
            rich,
            allowed_marks,
            allowed_blocks,
            edited_tag,
            content_rev,
            column,
            affinity,
            dir,
            concealed,
            replacements,
            plain_map,
            byte_order,
            substitutions,
            text_replacements,
            quote_style,
            drag_anchor,
        } = self;
        // Keep `text` intact so matching refreshes skip copying/rehashing; drop/resize still wipe.
        *anchor = 0;
        *focus = 0;
        *secondary = Vec::new();
        *composition = Default::default();
        *focused = false;
        marks.clear();
        blocks.clear();
        soft_breaks.clear();
        *typing = Typing::Inherited;
        *history = history::empty_history();
        *group = Group::Closed;
        *revealed = false;
        *line_mode = LineMode::Default;
        *input_budget = None;
        *line_home_end = false;
        *return_inserts_newline = false;
        *rich = false;
        *allowed_marks = None;
        *allowed_blocks = None;
        *edited_tag = EditedTag(false);
        content_rev.reset_for_pool(text.as_ptr().addr(), text.capacity(), text.len(), certified);
        *column = Column::Free;
        *affinity = Affinity::Downstream;
        *dir = FieldDir::default();
        *concealed = Vec::new();
        *replacements = Vec::new();
        *plain_map = PlainMapCache::default();
        *byte_order = false;
        *substitutions = TextSubstitutions::default();
        *text_replacements = None;
        *quote_style = None;
        drag_anchor.clear();
        true
    }

    /// Whether plain `Home` and `End` (and `Shift+Home` / `Shift+End`) move to the current visual
    /// line's edges on macOS instead of the document's ends. Off (`false`) by default so native
    /// macOS navigation stays unchanged; on Windows and Linux plain `Home` and `End` always move
    /// to the current visual line's edges.
    pub fn line_home_end(&self) -> bool {
        self.line_home_end
    }

    /// Opt into visual line-based `Home` and `End` on macOS (keeping `Cmd+Home`/`Cmd+End`,
    /// `Ctrl+Home`/`Ctrl+End`, and `Cmd+Up`/`Cmd+Down` on the document's ends).
    ///
    /// ```
    /// # use rune_edit::TextEdit;
    /// let mut edit = TextEdit::new("first\nsecond");
    /// edit.set_line_home_end(true);
    /// assert!(edit.line_home_end());
    /// ```
    pub fn set_line_home_end(&mut self, on: bool) {
        self.line_home_end = on;
    }

    /// Builder form of [`set_line_home_end`](Self::set_line_home_end).
    ///
    /// ```
    /// # use rune_edit::TextEdit;
    /// let edit = TextEdit::new("first\nsecond").with_line_home_end(true);
    /// assert!(edit.line_home_end());
    /// ```
    pub fn with_line_home_end(mut self, on: bool) -> Self {
        self.line_home_end = on;
        self
    }

    /// The selection as ordered byte offsets, clamped to character boundaries of `text` (an app
    /// may have replaced `text` without moving the caret).
    pub fn range(&self) -> (usize, usize) {
        let t = &self.text;
        (Self::clamp_char_boundary(t, self.anchor.min(self.focus)), Self::clamp_char_boundary(t, self.anchor.max(self.focus)))
    }

    /// Move the caret to `byte` (clamped to a character boundary of `self.text`) and collapse the
    /// selection, clearing any pending typing style.
    pub fn set_caret(&mut self, byte: usize) {
        self.set_selection(byte, byte);
    }

    /// Set the selection `anchor` and `focus` byte indices (clamped to character boundaries of
    /// `self.text`), clearing any pending typing style. A selection that ends inside a
    /// [`Mark::Pill`] grows to cover it.
    pub fn set_selection(&mut self, anchor: usize, focus: usize) {
        let prev_focus = self.focus;
        self.anchor = Self::clamp_char_boundary(&self.text, anchor);
        self.focus = Self::clamp_char_boundary(&self.text, focus);
        self.secondary.clear();
        // An app may have replaced `text` under the marks this snaps out of.
        let forward = self.focus >= prev_focus;
        self.sync_invariants();
        self.snap_to_pills();
        self.snap_to_display_transforms();
        self.snap_off_rules(forward);
        self.typing = Typing::Inherited;
        self.column = Column::Free;
        self.affinity = Affinity::Downstream;
    }

    pub fn selected(&self) -> &str {
        let (a, b) = self.range();
        &self.text[a..b]
    }

    pub fn insert(&mut self, s: &str) {
        self.insert_with(s, EditKind::Other, EditOrigin::Programmatic);
    }

    /// Line index (`0..line_count`) containing `byte`.
    pub fn line_of_byte(&self, byte: usize) -> usize {
        let clamped = byte.min(self.text.len());
        count_newlines(&self.text.as_bytes()[..clamped])
    }

    /// Byte range (`start..end`, excluding `\n`) of 0-based `line_idx`.
    pub fn line_range(&self, line_idx: usize) -> Range<usize> {
        let mut cur = 0;
        let mut start = 0;
        for (i, b) in self.text.bytes().enumerate() {
            if b == b'\n' {
                if cur == line_idx {
                    return start..i;
                }
                start = i + 1;
                cur += 1;
            }
        }
        if cur == line_idx {
            start..self.text.len()
        } else {
            self.text.len()..self.text.len()
        }
    }

    fn clamp_char_boundary(s: &str, idx: usize) -> usize {
        s.floor_char_boundary(idx)
    }
}

#[cfg(test)]
mod color_tests;
#[cfg(test)]
mod heading_rule_tests;
#[cfg(test)]
mod html_image_tests;
#[cfg(test)]
mod max_len_tests;
#[cfg(test)]
mod pill_copy_tests;
#[cfg(test)]
mod tests;
