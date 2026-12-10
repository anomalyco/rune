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
use zeroize::{Zeroize, Zeroizing};

use rune_core::color::Color;
use rune_text::Link;

mod amend;
mod blocks;
mod budget;
mod caret_motion;
mod commands;
mod direction_keys;
mod display;
mod display_map;
mod format;
mod history;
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
mod typing;

pub use budget::BudgetScope;
pub use budget::InputBudget;
pub use budget::LengthUnit;
#[doc(hidden)]
pub use caret_motion::Arrow as CaretArrow;
#[doc(hidden)]
pub use caret_motion::CaretMove;
#[doc(hidden)]
pub use caret_motion::Landing as CaretLanding;
#[doc(hidden)]
pub use caret_motion::classify_caret_key;
#[doc(hidden)]
pub use caret_motion::collapse_edge;
#[doc(hidden)]
pub use caret_motion::home_end_is_doc;
#[doc(hidden)]
pub use caret_motion::next_word_in;
#[doc(hidden)]
pub use caret_motion::prev_word_in;
#[doc(hidden)]
pub use caret_motion::space_ahead;
#[doc(hidden)]
pub use caret_motion::visual_in;
#[doc(hidden)]
pub use commands::{EditCmd, KeyCommands};
#[doc(hidden)]
pub use direction_keys::DirChord;
#[doc(hidden)]
pub use direction_keys::step_dir_chord;
pub use display_map::DisplayMap;
pub use display_map::DisplaySpan;
#[doc(hidden)]
pub use history::History;
pub use ime::Clause;
pub use ime::Ime;
#[doc(hidden)]
pub use ime::{IME_WINDOW_BYTES, ImeText};
#[doc(hidden)]
pub use keys::ALT;
#[doc(hidden)]
pub use keys::CTRL;
#[doc(hidden)]
pub use keys::HYPER;
pub use keys::Key;
pub use keys::KeyEvent;
pub use keys::KeyModifierState;
pub use keys::KeyPlatform;
pub use keys::KeySide;
pub use keys::MediaKey;
pub use keys::Modifier;
pub use keys::Mods;
#[doc(hidden)]
pub use keys::PRIMARY;
#[doc(hidden)]
pub use keys::SHIFT;
#[doc(hidden)]
pub use keys::SUPER;
#[doc(hidden)]
pub use keys::fold;
#[doc(hidden)]
pub use keys::held;
pub use model::Block;
pub use model::CodeBlockStyle;
pub use model::MAX_HEADING_LEVEL;
pub use model::MAX_LIST_LEVEL;
pub use model::Mark;
pub use model::MarkRange;
pub use model::ParagraphInfo;
pub use model::RichStyle;
pub use multi_caret::Caret;
#[doc(hidden)]
pub use replace::next_char;
#[doc(hidden)]
pub use replace::prev_backspace;
#[doc(hidden)]
pub use replace::prev_char;
pub use secret::SecretInput;
pub use secret::SecretString;
pub use secret::SecretVisibility;
#[doc(hidden)]
pub use secure::MULTILINE_SECURE_MASK;
#[doc(hidden)]
pub use secure::Masking;

use blocks::{BlockStore, SharedSlice, SparseBlocks};
use budget::EditOrigin;
use caret_motion::Column;
use direction_keys::FieldDir;
use display_map::PlainMapCache;
use history::{EditKind, EditedTag, Group};
use multi_caret::SecondaryCaret;
use replace::{count_newlines, is_line_break};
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
    pub affinity: parley::Affinity,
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
    fn drop(&mut self) {
        wipe(&mut self.text);
        self.cancel_composition();
    }
}

/// Overwrites every byte `s` holds, its spare capacity too, with zeros the compiler can't leave
/// out (volatile writes and a fence, as `zeroize`), then empties it. Eight bytes a write, not
/// one: a 1.7 MB draft's copy goes in a tenth of a millisecond, where a byte at a time was most
/// of one on every frame a long draft's field was built.
#[allow(unsafe_code)]
pub(crate) fn wipe(s: &mut String) {
    // SAFETY: only zeros are written, inside the allocation (`capacity` bytes from its start),
    // each at an address aligned for what's written there; the length is reset to 0 after.
    unsafe {
        let v = s.as_mut_vec();
        let (p, cap) = (v.as_mut_ptr(), v.capacity());
        let head = p.align_offset(8).min(cap);
        let mut i = 0;
        while i < head { std::ptr::write_volatile(p.add(i), 0u8); i += 1; }
        while i + 8 <= cap { std::ptr::write_volatile(p.add(i).cast::<u64>(), 0); i += 8; }
        while i < cap { std::ptr::write_volatile(p.add(i), 0u8); i += 1; }
        v.set_len(0);
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Document text kept aside (an undo step's, a snapshot's): wiped when it goes, as the field's
/// own text is.
#[doc(hidden)]
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Wiped(pub String);

impl std::ops::Deref for Wiped {
    type Target = String;
    fn deref(&self) -> &String {
        &self.0
    }
}

impl std::ops::DerefMut for Wiped {
    fn deref_mut(&mut self) -> &mut String {
        &mut self.0
    }
}

impl Drop for Wiped {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

/// What an edit asks of the host.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EditOutcome {
    pub submit: bool,
    pub copy: Option<String>,
    pub blur: bool,
}

impl TextEdit {
    pub fn new(text: impl Into<String>) -> TextEdit {
        let text = text.into();
        let n = text.len();
        TextEdit {
            text,
            anchor: n,
            focus: n,
            secondary: Vec::new(),
            composition: ime::Composition::Idle,
            focused: false,
            marks: SharedSlice::EMPTY,
            blocks: BlockStore::default(),
            soft_breaks: SharedSlice::EMPTY,
            typing: Typing::Inherited,
            history: Arc::default(),
            group: Group::Closed,
            secure: false,
            revealed: false,
            line_mode: LineMode::Default,
            input_budget: None,
            line_home_end: false,
            return_inserts_newline: false,
            rich: false,
            allowed_marks: None,
            allowed_blocks: None,
            edited_tag: EditedTag::default(),
            content_rev: EditRevision::default(),
            column: Column::Free,
            affinity: parley::Affinity::Downstream,
            dir: FieldDir::Natural,
            concealed: Vec::new(),
            replacements: Vec::new(),
            plain_map: PlainMapCache::default(),
            byte_order: false,
        }
    }

    /// The seven inline mark kinds allowed on a [`TextEdit`] by default (`Bold`, `Italic`,
    /// `Underline`, `Strike`, `Code`, `Link`, and `Pill`), excluding [`Mark::Color`] so pasted
    /// browser or editor ink colours never enter a rich field unless the app opts in.
    pub(crate) const DEFAULT_ALLOWED_MARKS: u16 =
        (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5) | (1 << 6);

    pub(crate) fn effective_allowed_marks(&self) -> u16 {
        self.allowed_marks.unwrap_or(Self::DEFAULT_ALLOWED_MARKS)
    }

    /// Construct a [`TextEdit`] from plain text, inline [`MarkRange`]s, and per-line [`Block`]s.
    /// Caret starts at the end of `text`. Ranges are clamped to char boundaries and canonicalized,
    /// and `blocks` is padded or truncated to match the number of `\n`-separated lines in `text`.
    /// Passing any [`Mark::Color`] in `marks` enables text colours on the returned field.
    pub fn from_parts(text: impl Into<String>, marks: Vec<MarkRange>, blocks: Vec<Block>) -> TextEdit {
        let mut edit = Self::new(text).rich();
        if marks.iter().any(|m| matches!(m.mark, Mark::Color(_))) {
            edit.allowed_marks = Some(Self::DEFAULT_ALLOWED_MARKS | (1 << Mark::Color(String::new()).kind_order()));
        }
        edit.marks = SharedSlice::from_vec(marks);
        edit.blocks.set_dense(&blocks);
        edit.sync_invariants();
        edit.snap_off_rules(false);
        edit
    }

    /// Internal constructor for `html::parse_html` that keeps parsed [`Mark::Color`] marks until
    /// [`from_html`](Self::from_html), [`from_html_with_color`](Self::from_html_with_color), or
    /// [`paste_html`](Self::paste_html) applies the target field's allowed-mark mask.
    pub(crate) fn from_parsed_html(
        text: String,
        marks: Vec<MarkRange>,
        blocks: Vec<Block>,
        soft_breaks: Vec<u32>,
    ) -> TextEdit {
        let mut edit = Self::new(text).rich();
        edit.allowed_marks = Some(Self::DEFAULT_ALLOWED_MARKS | (1 << Mark::Color(String::new()).kind_order()));
        edit.marks = SharedSlice::from_vec(marks);
        edit.blocks.set_dense(&blocks);
        edit.soft_breaks = SharedSlice::from_vec(soft_breaks);
        edit.sync_invariants();
        edit.snap_off_rules(false);
        edit
    }

    /// Rich editing: `⌘B` / `⌘I` / `⌘U` toggle marks, `Shift+Return` inserts a soft break and
    /// [`paste_html`](Self::paste_html) keeps formatting. Off by default, so a plain field leaves
    /// those keys to the app and pastes plain text. [`from_html`](Self::from_html) and
    /// [`from_parts`](Self::from_parts) turn it on. The mark and block methods work either way.
    pub fn rich(mut self) -> Self {
        self.rich = true;
        self
    }

    pub fn is_rich(&self) -> bool {
        self.rich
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

    /// Parse an HTML fragment (`<b>`, `<strong>`, `<i>`, `<em>`, `<u>`, `<s>`, `<del>`, `<strike>`,
    /// `<a href>`, `<code>`, `<pre>`, `<ul>`, `<ol>`, `<li>`, `<blockquote>`, `<h1>`–`<h6>`,
    /// `<hr>`, `<p>`, `<div>`, `<br>`, and inline `style` for `font-weight`, `font-style`,
    /// `text-decoration`) into a
    /// [`TextEdit`].
    /// Unknown tags keep their text and strip the wrapper; `<script>` and `<style>` are dropped.
    /// Text colours (`style="color:..."`, `<font color>`) are stripped by default; use
    /// [`from_html_with_color`](Self::from_html_with_color) to load saved coloured HTML.
    pub fn from_html(html_str: &str) -> TextEdit {
        let mut edit = html::parse_html(html_str).rich();
        edit.allowed_marks = None;
        edit.sync_invariants();
        edit
    }

    /// Like [`from_html`](Self::from_html), but opts the returned field into [`Mark::Color`]
    /// (as if built with [`allow_color(true)`](Self::allow_color)) and keeps CSS `style="color:..."`
    /// and `<font color>` text colours.
    ///
    /// ```
    /// use rune_edit::TextEdit;
    /// let edit = TextEdit::from_html_with_color(r#"<p><span style="color:#d93025">red</span></p>"#);
    /// assert_eq!(edit.active_color(), Some("#d93025"));
    /// ```
    pub fn from_html_with_color(html_str: &str) -> TextEdit {
        html::parse_html(html_str).rich().allow_color(true)
    }

    /// Serialize the entire document's text, inline marks, and paragraph blocks to safe HTML.
    pub fn to_html(&self) -> String {
        let e = self.synced();
        html::serialize_html(&e, 0..e.text.len())
    }

    /// `self` with marks, blocks and caret fitted to `text`, which an app may have assigned
    /// directly.
    fn synced(&self) -> TextEdit {
        let mut e = self.clone();
        e.sync_invariants();
        e
    }

    /// Serialize the current selection (`self.range()`) to HTML, or `""` when the selection is empty.
    pub fn selected_html(&self) -> String {
        let (a, b) = self.range();
        if a == b || self.secure {
            return String::new();
        }
        html::serialize_html(&self.synced(), a..b)
    }

    /// Inline [`MarkRange`]s on `self.text`, sorted by start byte.
    pub fn marks(&self) -> &[MarkRange] {
        self.marks.as_slice()
    }

    /// Paragraph [`Block`] attributes, one per `\n`-delimited line of `self.text`.
    pub fn blocks(&self) -> &[Block] {
        if self.secure {
            return blocks::single_paragraph_slice();
        }
        self.blocks.as_dense_slice(1 + count_newlines(self.text.as_bytes()))
    }

    /// Replace the inline [`MarkRange`]s on `self.text` and canonicalize them.
    pub fn set_marks(&mut self, marks: Vec<MarkRange>) {
        self.marks = SharedSlice::from_vec(marks);
        self.sync_invariants();
    }

    /// Replace the per-line [`Block`] list on `self.text`.
    pub fn set_blocks(&mut self, blocks: Vec<Block>) {
        self.blocks.set_dense(&blocks);
        self.sync_invariants();
    }

    /// Line indices (`> 0`) created by `Shift+Return` (`<br>`) rather than a hard paragraph break.
    pub fn soft_breaks(&self) -> &[u32] {
        self.soft_breaks.as_slice()
    }

    /// `self` with soft breaks before lines `lines` (indices into `\n`-delimited lines, as
    /// [`soft_breaks`](Self::soft_breaks) returns them): each of those lines continues the
    /// paragraph, list item or quote above it, as `Shift+Return` makes, so a draft rebuilt with
    /// [`from_parts`](Self::from_parts) keeps them. Line 0 and lines past the end are dropped.
    ///
    /// ```
    /// # use rune_edit::{Block, TextEdit};
    /// // "one" then "two" on a new line of the same bullet.
    /// # let _ =
    /// TextEdit::from_parts("one\ntwo", vec![], vec![Block::Bullet(0); 2]).with_soft_breaks(vec![1])
    /// # ;
    /// ```
    pub fn with_soft_breaks(mut self, lines: Vec<u32>) -> Self {
        self.set_soft_breaks(lines);
        self
    }

    /// Replace the soft breaks (see [`with_soft_breaks`](Self::with_soft_breaks)). Like
    /// `set_marks` and `set_blocks`, this isn't an undo step.
    pub fn set_soft_breaks(&mut self, lines: Vec<u32>) {
        self.soft_breaks = SharedSlice::from_vec(lines);
        self.sync_invariants();
    }

    /// Iterate the `\n`-delimited paragraphs of `self.text` with their byte range and [`Block`].
    pub fn paragraphs(&self) -> Vec<ParagraphInfo> {
        let mut out = Vec::new();
        let mut line_start = 0;
        let mut idx = 0;
        for (i, b) in self.text.bytes().enumerate() {
            if b == b'\n' {
                let block = self.blocks.get(idx);
                let soft_break = self.soft_breaks.binary_search(&(idx as u32)).is_ok();
                out.push(ParagraphInfo { index: idx, range: line_start..i, block, soft_break });
                line_start = i + 1;
                idx += 1;
            }
        }
        let block = self.blocks.get(idx);
        let soft_break = self.soft_breaks.binary_search(&(idx as u32)).is_ok();
        out.push(ParagraphInfo { index: idx, range: line_start..self.text.len(), block, soft_break });
        out
    }

    /// The input method's composition, drawn at the caret and not yet part of `text`, with the
    /// byte range of its cursor or selection in it.
    pub fn preedit(&self) -> Option<(&str, Option<(usize, usize)>)> {
        self.composition.preedit()
    }

    /// An input method is composing in this field.
    pub fn is_composing(&self) -> bool {
        self.composition != ime::Composition::Idle
    }

    /// The clause the input method is converting, a byte range of the preedit, when it marks
    /// one.
    pub fn preedit_target(&self) -> Option<(usize, usize)> {
        self.composition.target()
    }

    /// The composition's clauses, each a byte range of the preedit, the one being converted
    /// marked (one clause over the whole preedit when the input method gives none). Empty when
    /// not composing.
    pub fn preedit_clauses(&self) -> Vec<Clause> {
        self.composition.clauses()
    }

    /// The text around the selection for the platform's input method to read (reconversion,
    /// document feed); none for a secret or mid-composition.
    #[doc(hidden)]
    pub fn ime_text(&self) -> Option<ImeText> {
        if self.secure || self.is_composing() { return None; }
        let (a, b) = self.range();
        let t = &self.text;
        let mut start = t[..a].rfind('\n').map_or(0, |i| i + 1).max(a.saturating_sub(1024));
        while !t.is_char_boundary(start) { start += 1; }
        let mut end = t[b..].find('\n').map_or(t.len(), |i| b + i).min(b + 1024);
        while !t.is_char_boundary(end) { end -= 1; }
        Some(ImeText { text: t[start..end].to_owned(), start, selection: a - start..b - start })
    }

    /// Ends the input method's composition without writing it, as an edit replacing the text
    /// under it does.
    pub fn cancel_composition(&mut self) {
        let _ = ime::step(&mut self.composition, ime::Event::Cancel);
    }

    /// Writes what the composition shows into the text and ends it, as a field that loses
    /// focus or the window mid-composition keeps it (a browser's field and an `NSTextView`
    /// do). True when there was one. The runtime tells the platform's input method to drop its
    /// own copy.
    pub fn finish_composition(&mut self) -> bool {
        if self.secure { self.cancel_composition(); return false; }
        let mut finished = false;
        for effect in ime::step(&mut self.composition, ime::Event::Finish) {
            if let ime::Effect::Commit(mut s) = effect {
                self.commit_composed(&s);
                s.zeroize();
                finished = true;
            }
        }
        finished
    }

    #[doc(hidden)]
    pub fn clear_typing_style(&mut self) {
        self.typing = Typing::Inherited;
    }

    /// Replace the whole draft and discard its history, preserving focus and password mode.
    /// To replace the whole text as a discrete undo step, use [`Self::replace_text_recorded`]; to shape user input in place, use [`Self::amend_text`].
    pub fn replace_text(&mut self, text: impl Into<String>) {
        let text = text.into();
        wipe(&mut self.text);
        self.text = text;
        self.content_rev.bump();
        self.anchor = self.text.len();
        self.focus = self.anchor;
        self.secondary.clear();
        self.marks.clear();
        self.blocks.clear();
        self.soft_breaks.clear();
        self.concealed.clear();
        self.replacements.clear();
        self.plain_map.forget();
        self.typing = Typing::Inherited;
        self.cancel_composition();
        self.edited_tag = EditedTag(false);
        self.history = Arc::default();
        if self.group.is_open() {
            self.group = self.group_from_here();
        }
    }

    /// Whether `self.text` is non-empty and still holds the value the app last set, with no user
    /// edit since [`TextEdit::new`] or [`Self::replace_text`]. An empty field is never pristine.
    /// Use `replace_text` for app replacements, even with the same value. Direct mutation of
    /// the public `text` string cannot reset this state and does not zeroize its old allocation.
    ///
    /// While a hidden multi-line [`secure`](Self::secure) field is pristine, the first insertion
    /// replaces the entire value with the new text and the first deletion empties it, regardless
    /// of caret or selection.
    pub fn is_pristine(&self) -> bool {
        !self.text.is_empty() && !self.edited_tag.0
    }

    /// Mark the current `self.text` as user-edited (`!self.is_pristine()`).
    pub fn mark_edited(&mut self) {
        self.edited_tag.0 = true;
    }

    #[doc(hidden)]
    pub fn has_history(&self) -> bool { !self.history.undo.is_empty() || !self.history.redo.is_empty() }

    #[doc(hidden)]
    pub fn same_model(&self, other: &TextEdit) -> bool {
        Arc::ptr_eq(&self.history, &other.history)
    }

    #[doc(hidden)]
    pub fn weak_history(&self) -> std::sync::Weak<History> {
        Arc::downgrade(&self.history)
    }

    #[doc(hidden)]
    pub fn matches_history(&self, weak: &std::sync::Weak<History>) -> bool {
        weak.ptr_eq(&Arc::downgrade(&self.history))
    }

    /// Clears the draft and its history after submission, preserving keyboard focus.
    pub fn clear(&mut self) {
        self.replace_text("");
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
        self.affinity = parley::Affinity::Downstream;
    }

    pub fn selected(&self) -> &str {
        let (a, b) = self.range();
        &self.text[a..b]
    }

    pub fn insert(&mut self, s: &str) {
        if !self.secondary.is_empty() && !self.secure {
            self.multi_insert(s, EditKind::Other, EditOrigin::Programmatic);
            return;
        }
        self.replace_with_origin(self.range(), s, EditKind::Other, EditOrigin::Programmatic);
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
mod max_len_tests;
#[cfg(test)]
mod pill_copy_tests;
#[cfg(test)]
mod tests;
