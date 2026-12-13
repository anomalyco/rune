//! App-defined links found in parsed text runs ([`Markdown::text_links`]), with optional
//! replacement labels, source-map remapping, and per-block caching beside the shared parse cache.

use std::any::TypeId;

use super::cache::Meta;
use super::memo::{PairHasher, PreRow};
use super::*;

mod cache;
mod inline;
mod transform;

pub(super) use cache::{rest_cache, trim_unused};
#[cfg(test)]
use inline::link_inline;
pub(super) use transform::apply;

/// A link found in a parsed text run by [`Markdown::text_links`].
///
/// `range` is a UTF-8 byte range into the text run passed to the closure, and `target` is the
/// link destination seen by [`Markdown::on_link`], [`Markdown::on_link_secondary`],
/// [`Markdown::on_link_hover`], [`Markdown::link_style`], [`Markdown::link_help`],
/// [`Markdown::link_ring`], [`Markdown::link_targets`] and [`Markdown::link_favicon`].
/// Call [`Self::text`] to draw a replacement label in place of the matched bytes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TextLink {
    pub(super) range: Range<usize>,
    pub(super) target: String,
    pub(super) text: Option<String>,
}

impl TextLink {
    /// Links `range` (a UTF-8 byte range of the run passed to [`Markdown::text_links`]) to
    /// `target`.
    pub fn new(range: Range<usize>, target: impl Into<String>) -> Self {
        Self { range, target: target.into(), text: None }
    }

    /// Draws `text` in place of the matched byte range. An empty `text` drops this link.
    pub fn text(mut self, text: impl Into<String>) -> Self {
        self.text = Some(text.into());
        self
    }
}

type TextLinkFind = Rc<dyn Fn(&str) -> Vec<TextLink>>;
type Edit = (Range<usize>, Range<usize>);
type Edits = Box<[Edit]>;
type LinkedDoc = (Rc<Vec<Block>>, Rc<Vec<BlockMap>>, Meta);
type RowRes = (Vec<Inline>, PreRow, Box<[Edits]>);

#[derive(Clone)]
pub(super) struct TextLinksWire {
    /// 128-bit digest of `(TypeId::of::<F>(), key)`.
    pub(super) id: (u64, u64),
    pub(super) find: TextLinkFind,
}

impl Markdown {
    /// Finds app-defined links in each run of parsed text outside code spans, code blocks,
    /// existing links (written, reference, `<…>` and autolinked bare URLs), math and inline
    /// image alt text. Emphasis (`*…*`, `**…**`, `~~…~~`) does not split a run.
    ///
    /// Each returned [`TextLink`] names a UTF-8 byte range of the run and a destination target
    /// seen by [`Self::on_link`], [`Self::on_link_secondary`], [`Self::on_link_hover`],
    /// [`Self::link_style`], [`Self::link_help`], [`Self::link_ring`], [`Self::link_targets`] and
    /// [`Self::link_favicon`]. Setting [`TextLink::text`] draws that label in place of the matched
    /// range and moves the block's source map with it so highlights, selection and copy cover the
    /// drawn text while [`find`] still searches the source as written. Links are applied in
    /// start-byte order (keeping the earlier returned link on ties); a link whose range is empty,
    /// out of bounds, off a UTF-8 character boundary or overlapping an earlier accepted link is
    /// dropped, as is a link whose replacement text is empty.
    ///
    /// `key` covers everything `f` depends on besides the run (such as a revision number, entity
    /// table version or UI language). Results are cached per block under `key` and `f`'s type
    /// beside the shared parse cache, so changing `key` relinks without reparsing Markdown and a
    /// stream calls `f` only for blocks still arriving.
    ///
    /// ```
    /// # use rune_kit_core::{Kit, Markdown, TextLink};
    /// # struct App;
    /// # impl App { fn show(&mut self, _: &str) {} }
    /// # let kit = Kit::neutral(true);
    /// let revision = 1u64;
    /// let _view = Markdown::new("Check @410/8 and `@410/8`.")
    ///     .text_links(revision, |run: &str| {
    ///         run.match_indices("@410/8")
    ///             .map(|(at, m)| {
    ///                 TextLink::new(at..at + m.len(), "parcel:410/8").text("Block 410, parcel 8")
    ///             })
    ///             .collect()
    ///     })
    ///     .on_link(|s: &mut App, url| s.show(url))
    ///     .build(&kit);
    /// ```
    pub fn text_links<F>(mut self, key: impl Hash, f: F) -> Self
    where
        F: Fn(&str) -> Vec<TextLink> + 'static,
    {
        let mut h = PairHasher::new();
        TypeId::of::<F>().hash(&mut h);
        key.hash(&mut h);
        self.text_links = Some(TextLinksWire { id: h.finish128(), find: Rc::new(f) });
        self
    }
}

#[cfg(test)]
#[path = "text_links_tests.rs"]
mod tests;
