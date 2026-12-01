//! Single and rich text-field editing: the attributed model an app owns (`TextEdit`) and the
//! key/IME events the shell routes to the focused field. Movement that depends on wrapping
//! (up/down, line start/end) uses the field's current Parley layout, rebuilt by the runtime
//! before each event.
//!
//! Invariants: `anchor` and `focus` are byte offsets on char boundaries of `text`; preedit text
//! is never part of `text` until committed; inline `marks` are non-empty char-boundary byte
//! ranges sorted by start; `blocks` has one entry per `\n`-separated line of `text`.

use std::ops::Range;
use std::sync::Arc;
use zeroize::{Zeroize, Zeroizing};

use rune_core::color::Color;
use rune_text::Link;

mod caret_motion;
mod direction_keys;
mod display;
mod history;
mod html;
mod ime;
mod input;
mod keys;
mod marks;
mod model;
mod multi_caret;
mod replace;
mod secure;
mod typing;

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
pub use direction_keys::DirChord;
#[doc(hidden)]
pub use direction_keys::step_dir_chord;
#[doc(hidden)]
pub use history::History;
pub use ime::Clause;
pub use ime::Ime;
#[doc(hidden)]
pub use ime::ImeText;
#[doc(hidden)]
pub use keys::ALT;
#[doc(hidden)]
pub use keys::CTRL;
pub use keys::Key;
pub use keys::KeyEvent;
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
pub use model::MAX_LIST_LEVEL;
pub use model::Mark;
pub use model::MarkRange;
pub use model::ParagraphInfo;
pub use model::RichStyle;
pub use multi_caret::Caret;
#[doc(hidden)]
pub use replace::next_char;
#[doc(hidden)]
pub use replace::prev_char;
#[doc(hidden)]
pub use secure::MULTILINE_SECURE_MASK;
#[doc(hidden)]
pub use secure::Masking;

use caret_motion::Column;
use direction_keys::FieldDir;
use history::{EditKind, EditedTag, Group};
use multi_caret::SecondaryCaret;
use replace::{count_newlines, prev_backspace};
use secure::LineMode;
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
    marks: Vec<MarkRange>,
    blocks: Vec<Block>,
    /// Line indices (`> 0`) created by `Shift+Return` (`<br>`): indented with their block,
    /// without starting a new list marker or incrementing list numbering.
    pub(crate) soft_breaks: Vec<u32>,
    /// The style the next typed text takes: a mark toggled on an empty selection arms it.
    typing: Typing,
    history: Arc<History>,
    /// Set inside [`TextEdit::undo_group`]: edits record nothing until the outermost group ends.
    group: Group,
    secure: bool,
    revealed: bool,
    /// Mirrors the field's `El::single_line()`; the runtime sets it before each edit.
    line_mode: LineMode,
    /// Mirrors the field's `El::max_len`: the most characters the text may hold (`replace`).
    max_len: Option<usize>,
    /// Opt-in macOS code-editor mode: plain `Home`/`End` move to the current visual line's edges
    /// instead of the document's ends. Off by default.
    line_home_end: bool,
    /// Formatting keys and rich paste are on (see [`TextEdit::rich`]).
    rich: bool,
    /// The mark kinds this field keeps, one bit per [`Mark::kind_order`]; `None` keeps
    /// [`DEFAULT_ALLOWED_MARKS`] (every kind except [`Mark::Color`]).
    allowed_marks: Option<u16>,
    /// The block kinds this field keeps ([`Block::kind_bit`]); `None` keeps all.
    allowed_blocks: Option<u8>,
    /// Whether a user has edited the value since `replace_text`.
    edited_tag: EditedTag,
    /// The column a run of Up and Down keeps.
    column: Column,
    /// Which side of `focus` the caret is drawn on where two runs of different direction meet:
    /// a byte there has a place at the end of one run and at the start of the other. Arrows
    /// and presses set it; anything else puts it before the byte that follows.
    #[doc(hidden)]
    pub affinity: parley::Affinity,
    /// The direction Ctrl+Left Shift or Ctrl+Right Shift set (`direction_keys`).
    dir: FieldDir,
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
        let line_count = 1 + count_newlines(text.as_bytes());
        TextEdit {
            text,
            anchor: n,
            focus: n,
            secondary: Vec::new(),
            composition: ime::Composition::Idle,
            focused: false,
            marks: Vec::new(),
            blocks: vec![Block::Paragraph; line_count],
            soft_breaks: Vec::new(),
            typing: Typing::Inherited,
            history: Arc::default(),
            group: Group::Closed,
            secure: false,
            revealed: false,
            line_mode: LineMode::Default,
            max_len: None,
            line_home_end: false,
            rich: false,
            allowed_marks: None,
            allowed_blocks: None,
            edited_tag: EditedTag::default(),
            column: Column::Free,
            affinity: parley::Affinity::Downstream,
            dir: FieldDir::Natural,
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
        edit.marks = marks;
        edit.blocks = blocks;
        edit.clamp_list_levels();
        edit.sync_invariants();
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
        edit.marks = marks;
        edit.blocks = blocks;
        edit.soft_breaks = soft_breaks;
        edit.clamp_list_levels();
        edit.sync_invariants();
        edit
    }

    fn clamp_list_levels(&mut self) {
        for b in &mut self.blocks {
            *b = b.with_level(b.list_level().unwrap_or(0));
        }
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

    /// Keep only these kinds of inline mark, for a field whose storage can't hold the rest (an
    /// app that saves Markdown has no underline). A disallowed mark's shortcut (`⌘U`) goes on
    /// to the app's key handlers, `toggle_mark` and `set_mark` ignore it, and paste drops it.
    /// Kinds match by [`Mark::same_kind`], so any [`Mark::Link`] allows links and any
    /// [`Mark::Color`] allows colours. The field never
    /// holds a disallowed mark: marks it already has, or that `set_marks` adds, are dropped.
    /// Every kind except [`Mark::Color`] is allowed by default (opt into colour with
    /// [`allow_color`](Self::allow_color) or by including `Mark::Color(String::new())` here), and
    /// [`Mark::Pill`] always is: pills are the app's own tokens, not formatting.
    ///
    /// ```
    /// # use rune_edit::{Mark, TextEdit};
    /// # let _ =
    /// TextEdit::new("").rich().allow_marks([Mark::Bold, Mark::Italic, Mark::Strike, Mark::Code, Mark::Link(String::new())])
    /// # ;
    /// ```
    pub fn allow_marks(mut self, marks: impl IntoIterator<Item = Mark>) -> Self {
        let pill = 1 << Mark::Pill(String::new()).kind_order();
        self.allowed_marks = Some(marks.into_iter().fold(pill, |bits, m| bits | 1 << m.kind_order()));
        self.sync_invariants();
        self
    }

    /// Allow or disallow [`Mark::Color`] inline text colours on this field.
    ///
    /// Off by default so rich fields do not import hard-coded browser or code-editor ink colours
    /// on paste (for example black text into a dark theme). Turning it on keeps all currently
    /// allowed mark kinds and adds [`Mark::Color`]; turning it off strips any existing colour
    /// marks and pending colour style.
    ///
    /// ```
    /// use rune_edit::{Mark, TextEdit};
    /// let mut edit = TextEdit::new("hello").rich().allow_color(true);
    /// assert!(edit.allows_mark(&Mark::Color(String::new())));
    /// edit.set_selection(0, 5);
    /// edit.set_color(Some("#D93025"));
    /// assert_eq!(edit.active_color(), Some("#d93025"));
    /// ```
    pub fn allow_color(mut self, on: bool) -> Self {
        let bits = self.allowed_marks.get_or_insert(Self::DEFAULT_ALLOWED_MARKS);
        let color = 1 << Mark::Color(String::new()).kind_order();
        if on {
            *bits |= color;
        } else {
            *bits &= !color;
        }
        self.sync_invariants();
        self
    }

    /// Keep only these kinds of paragraph block, as [`allow_marks`](Self::allow_marks) does for
    /// marks: `toggle_block` and `set_block` ignore the rest and pasted ones become paragraphs.
    /// [`Block::Paragraph`] is always allowed, and list levels don't matter (`Block::Bullet(0)`
    /// allows every bullet).
    pub fn allow_blocks(mut self, blocks: impl IntoIterator<Item = Block>) -> Self {
        self.allowed_blocks = Some(blocks.into_iter().fold(Block::Paragraph.kind_bit(), |bits, b| bits | b.kind_bit()));
        self.sync_invariants();
        self
    }

    /// Whether this field keeps marks of `mark`'s kind (see [`allow_marks`](Self::allow_marks)
    /// and [`allow_color`](Self::allow_color)), to hide a formatting bar's button for one it
    /// doesn't (`Mark::Link(String::new())` checks links; `Mark::Color(String::new())` checks
    /// text colour).
    pub fn allows_mark(&self, mark: &Mark) -> bool {
        self.effective_allowed_marks() & (1 << mark.kind_order()) != 0
    }

    /// Whether this field keeps blocks of `block`'s kind (see [`allow_blocks`](Self::allow_blocks)).
    pub fn allows_block(&self, block: Block) -> bool {
        self.allowed_blocks.is_none_or(|bits| bits & block.kind_bit() != 0)
    }

    /// The mark a rich field's `⌘B`, `⌘I` or `⌘U` toggles, if this field takes that chord.
    #[doc(hidden)]
    pub fn format_chord(&self, ev: &KeyEvent) -> Option<Mark> {
        let c = ev.edit_command()?;
        if ev.mods.shift || !self.rich || self.secure {
            return None;
        }
        let mark = match c {
            'b' => Mark::Bold,
            'i' => Mark::Italic,
            'u' => Mark::Underline,
            _ => return None,
        };
        self.allows_mark(&mark).then_some(mark)
    }

    /// `frag` without the marks and blocks this field doesn't allow.
    fn keep_allowed(&self, mut frag: TextEdit) -> TextEdit {
        frag.allowed_marks = self.allowed_marks;
        frag.allowed_blocks = self.allowed_blocks;
        frag.sync_invariants();
        frag
    }

    /// No marks, pending style or non-paragraph blocks: draws exactly as plain text.
    #[doc(hidden)]
    pub fn is_plain(&self) -> bool {
        self.marks.is_empty() && self.typing == Typing::Inherited && self.blocks.iter().all(|&b| b == Block::Paragraph)
    }

    /// Parse an HTML fragment (`<b>`, `<strong>`, `<i>`, `<em>`, `<u>`, `<s>`, `<del>`, `<strike>`,
    /// `<a href>`, `<code>`, `<pre>`, `<ul>`, `<ol>`, `<li>`, `<blockquote>`, `<p>`, `<div>`,
    /// `<br>`, and inline `style` for `font-weight`, `font-style`, `text-decoration`) into a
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
        &self.marks
    }

    /// Paragraph [`Block`] attributes, one per `\n`-delimited line of `self.text`.
    pub fn blocks(&self) -> &[Block] {
        if self.blocks.is_empty() {
            &[Block::Paragraph]
        } else {
            &self.blocks
        }
    }

    /// Replace the inline [`MarkRange`]s on `self.text` and canonicalize them.
    pub fn set_marks(&mut self, marks: Vec<MarkRange>) {
        self.marks = marks;
        self.sync_invariants();
    }

    /// Replace the per-line [`Block`] list on `self.text`.
    pub fn set_blocks(&mut self, blocks: Vec<Block>) {
        self.blocks = blocks;
        self.clamp_list_levels();
        self.sync_invariants();
    }

    /// Line indices (`> 0`) created by `Shift+Return` (`<br>`) rather than a hard paragraph break.
    pub fn soft_breaks(&self) -> &[u32] {
        &self.soft_breaks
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
        self.soft_breaks = lines;
        self.sync_invariants();
    }

    /// Iterate the `\n`-delimited paragraphs of `self.text` with their byte range and [`Block`].
    pub fn paragraphs(&self) -> Vec<ParagraphInfo> {
        let mut out = Vec::new();
        let mut line_start = 0;
        let mut idx = 0;
        for (i, b) in self.text.bytes().enumerate() {
            if b == b'\n' {
                let block = self.blocks.get(idx).copied().unwrap_or(Block::Paragraph);
                let soft_break = self.soft_breaks.binary_search(&(idx as u32)).is_ok();
                out.push(ParagraphInfo { index: idx, range: line_start..i, block, soft_break });
                line_start = i + 1;
                idx += 1;
            }
        }
        let block = self.blocks.get(idx).copied().unwrap_or(Block::Paragraph);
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
    pub fn replace_text(&mut self, text: impl Into<String>) {
        let text = text.into();
        wipe(&mut self.text);
        let line_count = if self.secure { 0 } else { 1 + count_newlines(text.as_bytes()) };
        self.text = text;
        self.anchor = self.text.len();
        self.focus = self.anchor;
        self.secondary.clear();
        self.marks.clear();
        self.blocks = vec![Block::Paragraph; line_count];
        self.soft_breaks.clear();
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
        let b = Self::clamp_char_boundary(&self.text, byte);
        self.anchor = b;
        self.focus = b;
        self.secondary.clear();
        // An app may have replaced `text` under the marks this snaps out of.
        self.sync_invariants();
        self.snap_to_pills();
        self.typing = Typing::Inherited;
        self.column = Column::Free;
        self.affinity = parley::Affinity::Downstream;
    }

    /// Set the selection `anchor` and `focus` byte indices (clamped to character boundaries of
    /// `self.text`), clearing any pending typing style. A selection that ends inside a
    /// [`Mark::Pill`] grows to cover it.
    pub fn set_selection(&mut self, anchor: usize, focus: usize) {
        self.anchor = Self::clamp_char_boundary(&self.text, anchor);
        self.focus = Self::clamp_char_boundary(&self.text, focus);
        self.secondary.clear();
        // An app may have replaced `text` under the marks this snaps out of.
        self.sync_invariants();
        self.snap_to_pills();
        self.typing = Typing::Inherited;
        self.column = Column::Free;
        self.affinity = parley::Affinity::Downstream;
    }

    /// The [`Mark::Pill`]s in `self.text`, in order, with their byte ranges and ids.
    pub fn pills(&self) -> impl Iterator<Item = (Range<usize>, &str)> + '_ {
        let t = &self.text;
        self.marks.iter().filter_map(move |m| {
            let id = m.mark.pill_id()?;
            (m.start < m.end && m.end <= t.len() && t.is_char_boundary(m.start) && t.is_char_boundary(m.end) && !t.as_bytes()[m.start..m.end].contains(&b'\n'))
                .then(|| (m.range(), id))
        })
    }

    /// Replace the selection with `label` as one [`Mark::Pill`] carrying `id`, and put the
    /// caret after it: one undo step. Line breaks in `label` become spaces.
    pub fn insert_pill(&mut self, id: impl Into<String>, label: &str) {
        let (a, b) = self.range();
        self.replace_with_pill(a..b, id, label);
    }

    /// Replace byte range `range` with `label` as one [`Mark::Pill`] carrying `id` (an `@query`
    /// the user typed, say), and put the caret after it: one undo step. The range grows to
    /// cover any pill it cuts into. Line breaks in `label` become spaces; an empty label or a
    /// secure field inserts nothing.
    pub fn replace_with_pill(&mut self, range: Range<usize>, id: impl Into<String>, label: &str) {
        let label: String = label.chars().map(|c| if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') { ' ' } else { c }).collect();
        if self.secure || label.is_empty() {
            return;
        }
        self.sync_invariants();
        // The pill replaces one range: extra carets would be left pointing into it.
        self.clear_extra_carets();
        self.break_history_group();
        let before = self.snapshot();
        let a = Self::clamp_char_boundary(&self.text, range.start.min(range.end));
        let b = Self::clamp_char_boundary(&self.text, range.end.max(range.start));
        let (a, b) = self.cover_pills(a, b);
        self.typing = Typing::Inherited;
        self.apply_text_and_attr_replace((a, b), &label, &[], None, false);
        // Code blocks keep no inline marks: there the label stays plain text.
        self.marks.push(MarkRange { start: a, end: a + label.len(), mark: Mark::Pill(id.into()) });
        self.normalize_marks();
        self.record_change(before, EditKind::Other);
    }

    /// The pill strictly containing byte `i` (`start < i < end`).
    fn pill_around(&self, i: usize) -> Option<(usize, usize)> {
        self.marks.iter().find(|m| m.mark.is_pill() && m.start < i && i < m.end).map(|m| (m.start, m.end))
    }

    /// `i` moved out of any pill it lands inside, to its end when `forward`, else its start.
    fn out_of_pill(&self, i: usize, forward: bool) -> usize {
        self.pill_around(i).map_or(i, |(s, e)| if forward { e } else { s })
    }

    /// `a..b` grown to cover any pill either end cuts into; an empty range inside one moves
    /// to its end.
    fn cover_pills(&self, a: usize, b: usize) -> (usize, usize) {
        if a == b {
            let i = self.out_of_pill(a, true);
            return (i, i);
        }
        (self.out_of_pill(a, false), self.out_of_pill(b, true))
    }

    /// Keeps the caret off a pill's inside: a caret goes to the nearer edge, a selection grows
    /// to cover the pill.
    #[doc(hidden)]
    pub fn snap_to_pills(&mut self) {
        if !self.marks.iter().any(|m| m.mark.is_pill()) {
            return;
        }
        if self.anchor == self.focus {
            if let Some((s, e)) = self.pill_around(self.focus) {
                let to = if self.focus - s < e - self.focus { s } else { e };
                (self.anchor, self.focus) = (to, to);
            }
        } else {
            let forward = self.focus > self.anchor;
            self.anchor = self.out_of_pill(self.anchor, !forward);
            self.focus = self.out_of_pill(self.focus, forward);
        }
    }

    pub fn selected(&self) -> &str {
        let (a, b) = self.range();
        &self.text[a..b]
    }

    pub fn insert(&mut self, s: &str) {
        if !self.secondary.is_empty() && !self.secure {
            self.multi_insert(s, EditKind::Other);
            return;
        }
        self.replace(self.range(), s, EditKind::Other);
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
mod max_len_tests;
#[cfg(test)]
mod pill_copy_tests;
#[cfg(test)]
mod tests;
