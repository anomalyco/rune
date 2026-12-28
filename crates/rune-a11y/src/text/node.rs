//! Inherited text properties and `NodeRef` text-range entry points.

#![forbid(unsafe_code)]

use crate::geometry::Point;
use crate::model::Node;
use crate::roles::{ListStyle, Role, TextDirection};
use crate::tree::{NodeRef, PASSWORD_MASKING_CHARACTER, has_distinct_items};

use super::range::{TextRange, TextRangePropertyValue, character_index_at_point, text_node_filter};
use super::{InnerPosition, TextPosition, tree_node_cap};

macro_rules! inherited_text_properties {
    ($(($getter:ident, $ty:ty)),* $(,)?) => {
        impl<'a> NodeRef<'a> {
            $(
                #[inline]
                pub fn $getter(&self) -> Option<$ty> {
                    self.fetch_inherited_property(Node::$getter)
                }
            )*
        }
        impl<'a> TextPosition<'a> {
            $(
                #[inline]
                pub fn $getter(&self) -> Option<$ty> {
                    self.inner.node.$getter()
                }
            )*
        }
        impl<'a> TextRange<'a> {
            $(
                #[inline]
                pub fn $getter(&self) -> TextRangePropertyValue<Option<$ty>> {
                    self.fetch_property(NodeRef::$getter)
                }
            )*
        }
    };
}

inherited_text_properties! {
    (text_direction, TextDirection),
}

impl<'a> TextPosition<'a> {
    #[inline]
    pub fn language(&self) -> Option<&'a str> {
        self.inner.node.language()
    }
}

impl<'a> TextRange<'a> {
    #[inline]
    pub fn language(&self) -> TextRangePropertyValue<Option<&'a str>> {
        self.fetch_property(NodeRef::language)
    }
}

impl<'a> NodeRef<'a> {
    /// Resolved BCP 47 language tag inherited from ancestors.
    ///
    /// An explicit empty tag (`set_language("")`) stops ancestor inheritance and resolves to
    /// `None`; `clear_language()` removes the override so the node inherits again.
    #[inline]
    pub fn language(&self) -> Option<&'a str> {
        self.fetch_inherited_property(Node::language)
            .filter(|lang| !lang.is_empty())
    }

    pub(crate) fn text_attributes_differ(&self, other: &Self) -> bool {
        text_format_key(self) != text_format_key(other)
    }

    pub(crate) fn text_runs(&self) -> impl DoubleEndedIterator<Item = NodeRef<'a>> + use<'a> {
        let id = self.id();
        self.filtered_children(move |node| text_node_filter(id, node))
    }

    fn characters(&self) -> impl Iterator<Item = &'a str> + use<'a> {
        let value = self.data().value().unwrap_or_default();
        let mut end = 0usize;
        self.data().character_lengths().iter().map(move |&len| {
            let start = end;
            end += usize::from(len);
            value.get(start..end).unwrap_or_default()
        })
    }

    pub(crate) fn text_runs_need_masking(&self) -> bool {
        self.is_password_input()
            && has_distinct_items(self.text_runs().flat_map(|n| n.characters()))
    }

    pub(crate) fn following_text_runs(
        &self,
        root_node: &NodeRef<'_>,
    ) -> impl DoubleEndedIterator<Item = NodeRef<'a>> + use<'a> {
        let id = root_node.id();
        (self.id() != id)
            .then(|| self.following_filtered_siblings(move |node| text_node_filter(id, node)))
            .into_iter()
            .flatten()
    }

    pub(crate) fn preceding_text_runs(
        &self,
        root_node: &NodeRef<'_>,
    ) -> impl DoubleEndedIterator<Item = NodeRef<'a>> + use<'a> {
        let id = root_node.id();
        (self.id() != id)
            .then(|| self.preceding_filtered_siblings(move |node| text_node_filter(id, node)))
            .into_iter()
            .flatten()
    }

    pub fn supports_text_ranges(&self) -> bool {
        matches!(self.role(), Role::Document | Role::RootWebArea)
            || ((self.is_text_input()
                || matches!(self.role(), Role::Label | Role::Terminal | Role::Feed))
                && self.text_runs().next().is_some())
    }

    fn document_start_inner(&self) -> InnerPosition<'a> {
        match self.text_runs().next() {
            Some(node) => InnerPosition { node, character_index: 0 },
            None if matches!(self.role(), Role::Document | Role::RootWebArea) => {
                InnerPosition { node: *self, character_index: 0 }
            }
            None => panic!("text_runs must be non-empty"),
        }
    }

    pub fn document_start(&self) -> TextPosition<'a> {
        TextPosition {
            root_node: *self,
            inner: self.document_start_inner(),
        }
    }

    fn document_end_inner(&self) -> InnerPosition<'a> {
        match self.text_runs().next_back() {
            Some(node) => InnerPosition {
                node,
                character_index: node.data().character_lengths().len(),
            },
            None if matches!(self.role(), Role::Document | Role::RootWebArea) => {
                InnerPosition { node: *self, character_index: 0 }
            }
            None => panic!("text_runs must be non-empty"),
        }
    }

    pub fn document_end(&self) -> TextPosition<'a> {
        TextPosition {
            root_node: *self,
            inner: self.document_end_inner(),
        }
    }

    pub fn document_range(&self) -> TextRange<'a> {
        TextRange::new(*self, self.document_start_inner(), self.document_end_inner())
    }

    pub fn text_selection(&self) -> Option<TextRange<'a>> {
        let sel = self.data().text_selection()?;
        let anchor = InnerPosition::clamped_upgrade(self.tree, self.id(), sel.anchor)?;
        let focus = InnerPosition::clamped_upgrade(self.tree, self.id(), sel.focus)?;
        Some(TextRange::new(*self, anchor, focus))
    }

    pub fn text_selection_anchor(&self) -> Option<TextPosition<'a>> {
        let sel = self.data().text_selection()?;
        let anchor = InnerPosition::clamped_upgrade(self.tree, self.id(), sel.anchor)?;
        Some(TextPosition {
            root_node: *self,
            inner: anchor,
        })
    }

    pub fn text_selection_focus(&self) -> Option<TextPosition<'a>> {
        let sel = self.data().text_selection()?;
        let focus = InnerPosition::clamped_upgrade(self.tree, self.id(), sel.focus)?;
        Some(TextPosition {
            root_node: *self,
            inner: focus,
        })
    }

    pub fn text_position_at_point(&self, point: Point) -> TextPosition<'a> {
        if !point.x.is_finite() || !point.y.is_finite() {
            return self.document_start();
        }
        let id = self.id();
        if let Some((node, local_pt)) =
            self.hit_test(point, &move |n| text_node_filter(id, n))
            && node.role() == Role::TextRun
        {
            return TextPosition {
                root_node: *self,
                inner: InnerPosition {
                    node,
                    character_index: character_index_at_point(&node, self, local_pt),
                },
            };
        }
        if let Some(first) = self.text_runs().next()
            && let Some(rect) = first.bounding_box_in_coordinate_space(self)
        {
            let origin = rect.origin();
            if point.x < origin.x || point.y < origin.y {
                return self.document_start();
            }
        }
        for node in self.text_runs().rev() {
            if let Some(rect) = node.bounding_box_in_coordinate_space(self)
                && let Some(dir) = node.text_direction()
            {
                let past_end = match dir {
                    TextDirection::LeftToRight => {
                        point.y >= rect.y0 && point.y < rect.y1 && point.x >= rect.x1
                    }
                    TextDirection::RightToLeft => {
                        point.y >= rect.y0 && point.y < rect.y1 && point.x < rect.x0
                    }
                    TextDirection::TopToBottom => {
                        point.x >= rect.x0 && point.x < rect.x1 && point.y >= rect.y1
                    }
                    TextDirection::BottomToTop => {
                        point.x >= rect.x0 && point.x < rect.x1 && point.y < rect.y0
                    }
                };
                if past_end {
                    return TextPosition {
                        root_node: *self,
                        inner: InnerPosition {
                            node,
                            character_index: node.data().character_lengths().len(),
                        },
                    };
                }
            }
        }
        self.document_end()
    }

    pub fn line_range_from_index(&self, line_index: usize) -> Option<TextRange<'a>> {
        if line_index > tree_node_cap(self.tree) {
            return None;
        }
        let mut pos = self.document_start();
        for step in 0..line_index {
            if pos.is_document_end() {
                return None;
            }
            let line_end = pos.forward_to_line_end();
            if line_end.is_document_end() {
                if line_end.inner.is_paragraph_end() && step + 1 == line_index {
                    return Some(line_end.to_degenerate_range());
                }
                return None;
            }
            let next = line_end.biased_to_start();
            if next.partial_cmp(&pos) != Some(core::cmp::Ordering::Greater) {
                return None;
            }
            pos = next;
        }
        let end = if pos.is_document_end() {
            pos
        } else {
            let end = pos.forward_to_line_end();
            if end.partial_cmp(&pos) != Some(core::cmp::Ordering::Greater) {
                return None;
            }
            end
        };
        Some(TextRange::new(*self, pos.inner, end.inner))
    }

    pub fn text_position_from_global_usv_index(&self, index: usize) -> Option<TextPosition<'a>> {
        let is_masked = self.text_runs_need_masking();
        let mut total = 0usize;
        for node in self.text_runs() {
            if is_masked {
                let next_total = total + node.data().character_lengths().len();
                if index >= total && index < next_total {
                    return Some(TextPosition {
                        root_node: *self,
                        inner: InnerPosition {
                            node,
                            character_index: index - total,
                        },
                    });
                }
                total = next_total;
                continue;
            }
            let text = node.data().value().unwrap_or_default();
            let run_len = text.chars().count();
            let next_total = total + run_len;
            if index >= total && index < next_total {
                let rel = index - total;
                let mut byte_off = 0usize;
                let mut usv_off = 0usize;
                for (ci, &clen) in node.data().character_lengths().iter().enumerate() {
                    let next_byte = byte_off + usize::from(clen);
                    let c_usv = text.get(byte_off..next_byte).map_or(0, |s| s.chars().count());
                    if rel >= usv_off && rel < usv_off + c_usv {
                        return Some(TextPosition {
                            root_node: *self,
                            inner: InnerPosition {
                                node,
                                character_index: ci,
                            },
                        });
                    }
                    byte_off = next_byte;
                    usv_off += c_usv;
                }
                return None;
            }
            total = next_total;
        }
        (index == total).then(|| self.document_end())
    }

    pub fn text_position_from_global_utf16_index(&self, index: usize) -> Option<TextPosition<'a>> {
        let is_masked = self.text_runs_need_masking();
        let mut total = 0usize;
        for node in self.text_runs() {
            if is_masked {
                let unit = PASSWORD_MASKING_CHARACTER.len_utf16();
                let next_total = total + node.data().character_lengths().len() * unit;
                if index >= total && index < next_total {
                    return Some(TextPosition {
                        root_node: *self,
                        inner: InnerPosition {
                            node,
                            character_index: (index - total) / unit,
                        },
                    });
                }
                total = next_total;
                continue;
            }
            let text = node.data().value().unwrap_or_default();
            let run_u16: usize = text.chars().map(char::len_utf16).sum();
            let next_total = total + run_u16;
            if index >= total && index < next_total {
                let rel = index - total;
                let mut byte_off = 0usize;
                let mut u16_off = 0usize;
                for (ci, &clen) in node.data().character_lengths().iter().enumerate() {
                    let next_byte = byte_off + usize::from(clen);
                    let c_u16: usize = text
                        .get(byte_off..next_byte)
                        .map_or(0, |s| s.chars().map(char::len_utf16).sum());
                    if rel >= u16_off && rel < u16_off + c_u16 {
                        return Some(TextPosition {
                            root_node: *self,
                            inner: InnerPosition {
                                node,
                                character_index: ci,
                            },
                        });
                    }
                    byte_off = next_byte;
                    u16_off += c_u16;
                }
                return None;
            }
            total = next_total;
        }
        (index == total).then(|| self.document_end())
    }

    /// Returns the `(location, length)` UTF-16 span covering currently visible `Role::TextRun`s
    /// (or drawn visual lines for `long_text` fields), clipped against `self`, its clipping
    /// ancestors, and the tree root. Returns `(0, 0)` when hidden, empty, or nothing is visible.
    #[cfg_attr(not(any(all(target_os = "macos", feature = "macos"), test)), allow(dead_code))]
    pub(crate) fn visible_utf16_range(&self) -> (usize, usize) {
        if let Some((text, _)) = crate::long_text::long_text(self) {
            if text.is_empty() {
                return (0, 0);
            }
            let doc_clip = match crate::filter::visible_clip_rect(self) {
                crate::filter::VisibleClip::Hidden => return (0, 0),
                crate::filter::VisibleClip::Unbounded => None,
                crate::filter::VisibleClip::Rect(rect) => Some(rect),
            };
            let state = crate::long_text::drawn_state(self, text);
            let root_id = self.id();
            let mut first_start: Option<usize> = None;
            let mut last_end = 0usize;
            for line in &state.lines {
                if line.start < line.end
                    && crate::filter::is_run_visible(&line.node, root_id, doc_clip)
                {
                    if first_start.is_none() {
                        first_start = Some(line.start);
                    }
                    last_end = line.end;
                }
            }
            return match first_start {
                Some(start) => text.utf16_span_with(start, last_end, state.content_key),
                None => (0, 0),
            };
        }
        if !self.supports_text_ranges() {
            return (0, 0);
        }
        let doc_clip = match crate::filter::visible_clip_rect(self) {
            crate::filter::VisibleClip::Hidden => return (0, 0),
            crate::filter::VisibleClip::Unbounded => None,
            crate::filter::VisibleClip::Rect(rect) => Some(rect),
        };
        let root_id = self.id();
        let is_masked = self.text_runs_need_masking();
        let mask_u16 = PASSWORD_MASKING_CHARACTER.len_utf16();
        let mut u16_offset = 0usize;
        let mut first_start: Option<usize> = None;
        let mut last_end = 0usize;
        for run in self.text_runs() {
            let run_u16 = if is_masked {
                run.data().character_lengths().len() * mask_u16
            } else {
                let text = run.data().value().unwrap_or_default();
                if text.is_ascii() {
                    text.len()
                } else {
                    text.chars().map(char::len_utf16).sum()
                }
            };
            let run_end = u16_offset + run_u16;
            if run_u16 > 0 && crate::filter::is_run_visible(&run, root_id, doc_clip) {
                if first_start.is_none() {
                    first_start = Some(u16_offset);
                }
                last_end = run_end;
            }
            u16_offset = run_end;
        }
        match first_start {
            Some(start) => (start, last_end.saturating_sub(start)),
            None => (0, 0),
        }
    }
}

/// Fallback lines per logical page when container or line bounds are unavailable or non-positive.
pub(crate) const DEFAULT_PAGE_LINES: usize = 20;

/// Returns `node`'s positive finite transformed height only when its raw untransformed bounds
/// are finite and non-inverted (`x1 > x0 && y1 > y0`), rejecting inverted boxes that
/// `bounding_box()` normalization would otherwise flip positive.
pub(crate) fn positive_finite_height(node: &NodeRef<'_>) -> Option<f64> {
    let raw = node.data().bounds()?;
    if !(raw.x0.is_finite()
        && raw.y0.is_finite()
        && raw.x1.is_finite()
        && raw.y1.is_finite()
        && raw.x1 > raw.x0
        && raw.y1 > raw.y0)
    {
        return None;
    }
    node.bounding_box()
        .map(|r| r.height())
        .filter(|h| h.is_finite() && *h > 0.0)
}

fn viewport_height(container: &NodeRef<'_>) -> Option<f64> {
    let mut best = positive_finite_height(container);
    let mut cur = container.parent();
    for _ in 0..tree_node_cap(container.tree) {
        let Some(ancestor) = cur else { break };
        if (ancestor.role() == Role::ScrollView || ancestor.data().clips_children())
            && let Some(h) = positive_finite_height(&ancestor)
        {
            best = Some(best.map_or(h, |b| b.min(h)));
        }
        cur = ancestor.parent();
    }
    best
}

/// Computes lines per page as `floor(viewport_height / line_height)` clamped to `>= 1` when both
/// heights are finite and positive, falling back to [`DEFAULT_PAGE_LINES`] otherwise.
pub(crate) fn page_lines_from_bounds(container: &NodeRef<'_>, line_height: Option<f64>) -> usize {
    let Some(lh) = line_height.filter(|h| h.is_finite() && *h > 0.0) else {
        return DEFAULT_PAGE_LINES;
    };
    let Some(vh) = viewport_height(container) else {
        return DEFAULT_PAGE_LINES;
    };
    let ratio = (vh / lh).floor();
    if !(ratio.is_finite() && ratio >= 1.0) {
        return 1;
    }
    if ratio >= usize::MAX as f64 {
        usize::MAX
    } else {
        ratio as usize
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct TextFormatKey<'a> {
    language: Option<&'a str>,
    direction: Option<TextDirection>,
    spelling_error: bool,
    heading: Option<Option<usize>>,
    in_code: bool,
    in_blockquote: bool,
    list_item: Option<Option<ListStyle>>,
    /// `None` outside a link; `Some(url)` inside a link (preserving `None` vs `Some("")`).
    link_url: Option<Option<&'a str>>,
}

fn text_format_key<'a>(node: &NodeRef<'a>) -> TextFormatKey<'a> {
    let mut heading = None;
    let mut in_code = false;
    let mut in_blockquote = false;
    let mut list_item = None;
    let mut link_url = None;
    let mut cur = Some(*node);
    for _ in 0..tree_node_cap(node.tree) {
        let Some(n) = cur else { break };
        if n.is_text_input()
            || matches!(n.role(), Role::Document | Role::RootWebArea | Role::Terminal)
        {
            break;
        }
        match n.role() {
            Role::Link if link_url.is_none() => link_url = Some(n.url()),
            Role::Code => in_code = true,
            Role::Heading if heading.is_none() => heading = Some(n.level()),
            Role::Blockquote => in_blockquote = true,
            Role::ListItem if list_item.is_none() => {
                let list_style = n
                    .parent()
                    .filter(|p| p.role() == Role::List)
                    .and_then(|p| p.data().list_style())
                    .or_else(|| n.data().list_style());
                list_item = Some(list_style);
            }
            _ => {}
        }
        cur = n.parent();
    }
    TextFormatKey {
        language: node.language(),
        direction: node.text_direction(),
        spelling_error: node.data().is_spelling_error(),
        heading,
        in_code,
        in_blockquote,
        list_item,
        link_url,
    }
}
