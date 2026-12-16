//! Public result and query types of batched post-layout highlight reads, plus the queued request
//! stored inside `TxCold`.

use crate::{NodeId, Tx};

/// Pre-commit identity, geometry, and visibility of a mounted
/// [`TextHighlight`](crate::TextHighlight) resolved inside the queried vertical scroll viewport.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct HighlightAnchor {
    /// Stable runtime node id of the first mounted text element owning this highlight.
    pub node: NodeId,
    /// Authored UTF-8 byte range (`start..end`) of the first matching
    /// [`TextHighlight`](crate::TextHighlight) on `node`.
    pub range: std::ops::Range<usize>,
    /// Pre-commit union bounding rect `[x, y, w, h]` in window points, after all ancestor
    /// viewports' scrolling, or `None` when the pre-commit node had no layout boxes available.
    pub window_rect: Option<[f32; 4]>,
    /// Pre-commit union bounding rect `[x, y, w, h]` relative to the queried vertical scroll
    /// viewport's visible top-left corner (`[0.0, 0.0]` is the pre-commit viewport top-left;
    /// negative `y` lies above the fold and `y >= viewport_height` lies below the fold), or
    /// `None` when pre-commit layout boxes were unavailable.
    pub viewport_rect: Option<[f32; 4]>,
    /// Whether `viewport_rect` intersected the queried viewport's pre-commit bounds. Always
    /// `false` when `viewport_rect` is `None`.
    pub visible: bool,
}

impl HighlightAnchor {
    /// Whether the highlight intersected the queried viewport's pre-commit bounds.
    #[inline]
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Pre-commit vertical top edge relative to the queried scroll viewport's top, in points.
    #[inline]
    pub fn top(&self) -> Option<f32> {
        self.viewport_rect.map(|r| r[1])
    }

    /// Pre-commit vertical bottom edge relative to the queried scroll viewport's top, in points.
    #[inline]
    pub fn bottom(&self) -> Option<f32> {
        self.viewport_rect.map(|r| r[1] + r[3])
    }
}

/// Post-layout geometry and identity of one mounted [`TextHighlight`](crate::TextHighlight)
/// resolved inside a vertical scroll viewport.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct HighlightLayout {
    /// Stable runtime node id of the first mounted text element owning this highlight.
    pub node: NodeId,
    /// Authored UTF-8 byte range (`start..end`) of the first matching
    /// [`TextHighlight`](crate::TextHighlight) on `node`.
    pub range: std::ops::Range<usize>,
    /// Union bounding rect `[x, y, w, h]` in window points, after all ancestor viewports'
    /// scrolling. Mounted offscreen highlights still report their scrolled rect.
    pub window_rect: [f32; 4],
    /// Union bounding rect `[x, y, w, h]` relative to the queried vertical scroll viewport's
    /// visible top-left corner (`[0.0, 0.0]` is the viewport top-left; negative `y` lies above
    /// the fold and `y >= viewport_rect[3]` lies below the fold).
    pub viewport_rect: [f32; 4],
    /// Per-line bounding rects `[x, y, w, h]` relative to the queried vertical scroll viewport's
    /// visible top-left corner, in tree and highlight order.
    pub lines: Vec<[f32; 4]>,
}

impl HighlightLayout {
    /// Vertical top edge relative to the queried scroll viewport's top, in points.
    #[inline]
    pub fn top(&self) -> f32 {
        self.viewport_rect[1]
    }

    /// Vertical bottom edge relative to the queried scroll viewport's top, in points.
    #[inline]
    pub fn bottom(&self) -> f32 {
        self.viewport_rect[1] + self.viewport_rect[3]
    }

    /// Unscrolled scroll-content bounding rect `[x, y, w, h]` in points given the parent
    /// [`HighlightLayoutBatch::scroll_offset`].
    #[inline]
    pub fn content_rect(&self, scroll_offset: [f32; 2]) -> [f32; 4] {
        [
            self.viewport_rect[0] + scroll_offset[0],
            self.viewport_rect[1] + scroll_offset[1],
            self.viewport_rect[2],
            self.viewport_rect[3],
        ]
    }

    /// Per-line bounding rects `[x, y, w, h]` shifted into window points using the parent
    /// viewport's window origin `[x, y]`.
    pub fn window_lines(&self, viewport_origin: [f32; 2]) -> Vec<[f32; 4]> {
        self.lines
            .iter()
            .map(|&[x, y, w, h]| [x + viewport_origin[0], y + viewport_origin[1], w, h])
            .collect()
    }

    /// Whether this highlight starts at the same mounted text node and authored UTF-8 byte offset
    /// as `anchor`.
    #[inline]
    pub fn matches_anchor(&self, anchor: &HighlightAnchor) -> bool {
        self.node == anchor.node && self.range.start == anchor.range.start
    }
}

/// Result delivered by [`Tx::read_highlights_after_layout`] and
/// [`Tx::read_highlights_after_layout_with`] after the current frame's commit, layout, and
/// scroll pass finish.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct HighlightLayoutBatch {
    /// The queried vertical scroll viewport's laid-out rect `[x, y, w, h]` in window points
    /// (after any outer scroll viewports' scrolling), or `None` when no live vertical scroll
    /// viewport matched the query's viewport selector.
    pub viewport_rect: Option<[f32; 4]>,
    /// The queried scroll viewport's settled scroll shift `[x, y]` in points (`[0.0, 0.0]` when
    /// `viewport_rect` is `None`; `x` is negated for right-to-left horizontal scroll flows so
    /// adding it recovers unscrolled content coordinates).
    pub scroll_offset: [f32; 2],
    /// The queried scroll viewport's maximum scroll offset `[x, y]` in points (`[0.0, 0.0]` when
    /// `viewport_rect` is `None`).
    pub scroll_max: [f32; 2],
    /// Pre-commit identity, bounding rects, and visibility captured for
    /// [`HighlightLayoutQuery::previous_key`] before the frame's commit ran, when set and
    /// resolved to a live highlight inside the queried viewport.
    pub previous_anchor: Option<HighlightAnchor>,
    /// Index into `highlights` of the first resolved highlight containing a live match at the
    /// same `(node, range.start)` as `previous_anchor`, if any.
    pub matched_previous: Option<usize>,
    /// Resolved geometry for each requested key, in request order. Mounted offscreen highlights
    /// still report `Some(...)`; `None` means the key is unmounted, exiting, secure, outside the
    /// queried viewport, empty or fully elided, or `viewport_rect` is `None`.
    pub highlights: Vec<Option<HighlightLayout>>,
}

impl HighlightLayoutBatch {
    /// Unscrolled scroll-content bounding rect `[x, y, w, h]` in points for `highlight`.
    #[inline]
    pub fn content_rect(&self, highlight: &HighlightLayout) -> [f32; 4] {
        highlight.content_rect(self.scroll_offset)
    }

    /// Per-line bounding rects `[x, y, w, h]` in window points for `highlight`.
    pub fn window_lines(&self, highlight: &HighlightLayout) -> Vec<[f32; 4]> {
        let origin = self.viewport_rect.map_or([0.0, 0.0], |[x, y, _, _]| [x, y]);
        highlight.window_lines(origin)
    }
}

/// Specification for a batched post-layout query of mounted
/// [`TextHighlight`](crate::TextHighlight) ranges inside a vertical scroll viewport, passed to
/// [`Tx::read_highlights_after_layout_with`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HighlightLayoutQuery {
    #[doc(hidden)] pub viewport: String,
    pub keys: Vec<String>,
    #[doc(hidden)] pub previous_key: Option<String>,
}

impl HighlightLayoutQuery {
    /// Queries the highlights named by `keys` inside the vertical scroll viewport named
    /// `viewport`. Both `viewport` and each key accept a plain key or a scoped key path (such as
    /// `"pane/scroll"` or `"row-4/match-0"`).
    pub fn new<K: Into<String>>(
        viewport: impl Into<String>,
        keys: impl IntoIterator<Item = K>,
    ) -> Self {
        Self {
            viewport: viewport.into(),
            keys: keys.into_iter().map(Into::into).collect(),
            previous_key: None,
        }
    }

    /// Captures the pre-commit `(node, range)` anchor of `key` inside `viewport` before the
    /// current commit's text update runs, populating [`HighlightLayoutBatch::previous_anchor`]
    /// and [`HighlightLayoutBatch::matched_previous`].
    pub fn previous_key(mut self, key: impl Into<String>) -> Self {
        self.previous_key = Some(key.into());
        self
    }

    /// Optional form of [`Self::previous_key`].
    pub fn previous_key_opt(mut self, key: Option<impl Into<String>>) -> Self {
        self.previous_key = key.map(Into::into);
        self
    }

    /// Target vertical scroll viewport selector.
    #[inline]
    pub fn viewport(&self) -> &str {
        &self.viewport
    }

    /// Requested highlight key selectors, in order.
    #[inline]
    pub fn keys(&self) -> &[String] {
        &self.keys
    }

    /// Optional pre-commit anchor highlight selector.
    #[inline]
    pub fn previous(&self) -> Option<&str> {
        self.previous_key.as_deref()
    }
}

#[doc(hidden)] pub type HighlightReadFn =
    Box<dyn FnOnce(crate::states::States<'_>, HighlightLayoutBatch, &mut Tx)>;

#[derive(Clone, Debug)]
#[doc(hidden)] pub enum AnchorState {
    Uncaptured,
    Captured(Option<HighlightAnchor>),
}

/// Queued post-layout highlight batch read stored inside `TxCold`.
#[derive(Clone)]
#[doc(hidden)] pub struct HighlightReadRequest {
    pub query: HighlightLayoutQuery,
    #[doc(hidden)] pub anchor: AnchorState,
    pub f: std::rc::Rc<std::cell::Cell<Option<HighlightReadFn>>>,
}

impl HighlightReadRequest {
    #[doc(hidden)] pub fn new(query: HighlightLayoutQuery, f: HighlightReadFn) -> Self {
        Self {
            query,
            anchor: AnchorState::Uncaptured,
            f: std::rc::Rc::new(std::cell::Cell::new(Some(f))),
        }
    }
}

impl std::fmt::Debug for HighlightReadRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HighlightReadRequest")
            .field("viewport", &self.query.viewport)
            .field("keys", &self.query.keys.len())
            .field("previous_key", &self.query.previous_key)
            .finish_non_exhaustive()
    }
}

impl HighlightAnchor {
    #[doc(hidden)]
    pub fn from_parts(node: NodeId, range: std::ops::Range<usize>, window_rect: Option<[f32; 4]>, viewport_rect: Option<[f32; 4]>, visible: bool) -> Self {
        Self { node, range, window_rect, viewport_rect, visible }
    }
}
impl HighlightLayout {
    #[doc(hidden)]
    pub fn from_parts(node: NodeId, range: std::ops::Range<usize>, window_rect: [f32; 4], viewport_rect: [f32; 4], lines: Vec<[f32; 4]>) -> Self {
        Self { node, range, window_rect, viewport_rect, lines }
    }
}
impl HighlightLayoutBatch {
    #[doc(hidden)]
    pub fn from_parts(viewport_rect: Option<[f32; 4]>, scroll_offset: [f32; 2], scroll_max: [f32; 2], previous_anchor: Option<HighlightAnchor>, matched_previous: Option<usize>, highlights: Vec<Option<HighlightLayout>>) -> Self {
        Self { viewport_rect, scroll_offset, scroll_max, previous_anchor, matched_previous, highlights }
    }
}
