//! Public frame wrappers ([`QuoteFrame`], [`CodeFrame`], [`DiffFrame`], and `DiagramFrame`) and
//! internal callback wire types for [`super::Markdown`].

use std::rc::Rc;

use rune::{El, TextStyle};

use super::render;

pub(super) type TaskWire = Rc<dyn Fn(El, Rc<str>, usize, bool) -> El>;
pub(super) type FrameWire = Rc<dyn Fn(El, &DiagramFrame<'_>) -> El>;
pub(super) type CodeFrameFn = Rc<dyn Fn(El, &CodeFrame<'_>) -> El>;
pub(super) type DiffFrameFn = Rc<dyn Fn(El, &DiffFrame<'_>) -> El>;
pub(super) type CodeWrapFn = Rc<dyn Fn(usize, &str) -> bool>;
pub(super) type QuoteWire = Rc<dyn Fn(El, &QuoteFrame<'_>) -> El>;

pub(crate) struct CodeWire {
    pub(super) frame: Option<CodeFrameFn>,
    pub(super) frame_key: Option<u64>,
    pub(super) wrap: Option<CodeWrapFn>,
    pub(super) wrap_key: Option<u64>,
    pub(super) wrap_default: bool,
}

/// A block quote [`Markdown::quote_frame`](super::Markdown::quote_frame) is wrapping.
#[non_exhaustive]
pub struct QuoteFrame<'a> {
    /// What it says, as copying a selection of all of it gives it: a blank line between
    /// paragraphs, list items after their markers, no quote marks.
    pub text: &'a str,
}

/// A code block [`Markdown::code_frame`](super::Markdown::code_frame) is wrapping.
#[non_exhaustive]
pub struct CodeFrame<'a> {
    /// Its place among the document's fenced blocks (code and diagrams), counted from 0, as
    /// a diagram's frame counts them. A stream only adds blocks after it.
    pub index: usize,
    /// The code it shows.
    pub source: &'a str,
    /// The fence's language as written (its info string's first word), if it has one.
    pub language: Option<&'a str>,
    /// The fence is still arriving.
    pub open: bool,
    /// Whether this block currently wraps long lines instead of scrolling sideways.
    pub wrapped: bool,
    pub(super) digest: Option<(u64, u64)>,
    pub(super) stream: Option<render::VerifiedCodeStream>,
    pub(super) font: TextStyle,
    pub(super) text_width: Option<f32>,
    pub(super) inset: f32,
    pub(super) pad_x: f32,
}

impl CodeFrame<'_> {
    /// Whether at least one unwrapped line exceeds this block's inner width
    /// (`MarkdownStyle::text_width`, capped by `MarkdownStyle::prose_width` where that caps the
    /// block, less surrounding list/quote indents and padding). The card's hairline border takes
    /// no layout width, so this is the same at every device scale. Computed lazily on demand and
    /// cached per `(content, font, width, font_epoch)`. Always `false` when no width is known or
    /// `source` is empty.
    pub fn overflows(&self) -> bool {
        self.overflows_in_width(self.text_width)
    }

    /// Like [`Self::overflows`]. The border no longer depends on `scale`, which is ignored.
    pub fn overflows_at(&self, _scale: f32) -> bool {
        self.overflows()
    }

    /// Points of a column's width this block keeps from its code: surrounding list/quote indents
    /// plus the card's padding on both sides. A line overflows a card in a column `w` points wide
    /// when it is wider than `w - inset_x()`, as [`Self::overflows`] measures for the style's
    /// text width.
    pub fn inset_x(&self) -> f32 {
        self.inset + 2.0 * self.pad_x
    }

    fn overflows_in_width(&self, width: Option<f32>) -> bool {
        render::code_overflows(self.source, self.digest, self.stream, self.font, width, self.inset, self.pad_x)
    }
}

/// A diff block [`Markdown::diff_frame`](super::Markdown::diff_frame) is wrapping.
///
/// ```
/// # use rune::{El, col};
/// # use rune_kit_core::Markdown;
/// # fn copy_button(_: &str) -> El { col() }
/// # let src = "";
/// # let _ =
/// Markdown::new(src).diff_frame(|card, d| {
///     col().key(format!("diff-{}", d.index)).child(copy_button(d.source)).child(card)
/// })
/// # ;
/// ```
#[non_exhaustive]
pub struct DiffFrame<'a> {
    /// Its place among the document's `diff` / `patch` fences, counted from 0. A stream only
    /// adds blocks after it, so this stays put while the reply arrives.
    pub index: usize,
    /// The raw patch text inside the fence.
    pub source: &'a str,
    /// The fence is still arriving (its closing fence has not arrived yet).
    pub open: bool,
}

/// A diagram [`Markdown::diagram_frame`](super::Markdown::diagram_frame) is wrapping.
#[non_exhaustive]
pub struct DiagramFrame<'a> {
    /// Its place among the document's fenced blocks (code and diagrams), counted from 0. A
    /// stream only adds blocks after it, so this stays put while the reply arrives.
    pub index: usize,
    /// The lines it draws: the whole fence, or while the fence is still arriving, its
    /// complete lines.
    pub source: &'a str,
    /// The fence is still arriving.
    pub open: bool,
}
