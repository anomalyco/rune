//! Formatting allow-lists (`allow_marks`, `allow_color`, `allow_blocks`), format chords, and
//! plain-text checks on [`TextEdit`].

use super::*;

impl TextEdit {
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
    /// allows every bullet). Heading levels are gated individually (`Block::Heading(1)` allows
    /// H1, `Block::Heading(2)` allows H2, and so on), and [`Block::Rule`] gates horizontal rules.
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
        self.format_chord_on(ev, KeyPlatform::current())
    }

    /// [`Self::format_chord`] evaluated under `platform`'s conventions.
    #[doc(hidden)]
    pub fn format_chord_on(&self, ev: &KeyEvent, platform: KeyPlatform) -> Option<Mark> {
        let c = ev.edit_command_on(platform)?;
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
    pub(crate) fn keep_allowed(&self, mut frag: TextEdit) -> TextEdit {
        frag.allowed_marks = self.allowed_marks;
        frag.allowed_blocks = self.allowed_blocks;
        frag.sync_invariants();
        frag
    }

    /// No marks, pending style or non-paragraph blocks: draws exactly as plain text.
    #[doc(hidden)]
    pub fn is_plain(&self) -> bool {
        self.marks.is_empty() && self.typing == Typing::Inherited && self.blocks.is_empty()
    }
}
