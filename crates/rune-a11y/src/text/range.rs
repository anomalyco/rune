#![forbid(unsafe_code)]

use core::cmp::Ordering;
use core::fmt;
use core::ops::ControlFlow;

use crate::geometry::{Point, Rect};
use crate::model::NodeId;
use crate::filter::FilterResult;
use crate::roles::{Role, TextDirection, TextSelection};
use crate::tree::{A11yTree, NodeRef, PASSWORD_MASKING_CHARACTER, TreeView};

use super::{InnerPosition, TextPosition, WeakPosition};

/// Property value evaluated across a [`TextRange`]: either uniform (`Single`) or `Mixed`.
#[derive(Debug, PartialEq)]
pub enum TextRangePropertyValue<T: fmt::Debug + PartialEq> {
    Single(T),
    Mixed,
}

impl<T: fmt::Debug + PartialEq> TextRangePropertyValue<Option<T>> {
    pub fn map<U: fmt::Debug + PartialEq>(
        self,
        f: impl FnOnce(T) -> U,
    ) -> TextRangePropertyValue<Option<U>> {
        match self {
            Self::Single(value) => TextRangePropertyValue::Single(value.map(f)),
            Self::Mixed => TextRangePropertyValue::Mixed,
        }
    }
}

/// Ordered text range spanning one or more `Role::TextRun` descendants of a node.
#[derive(Clone, Copy)]
pub struct TextRange<'a> {
    pub(crate) node: NodeRef<'a>,
    pub(crate) start: InnerPosition<'a>,
    pub(crate) end: InnerPosition<'a>,
}

impl<'a> TextRange<'a> {
    pub(super) fn new(node: NodeRef<'a>, mut start: InnerPosition<'a>, mut end: InnerPosition<'a>) -> Self {
        match start.comparable(&node).cmp(&end.comparable(&node)) {
            Ordering::Greater => core::mem::swap(&mut start, &mut end),
            Ordering::Equal => end = start,
            Ordering::Less => {}
        }
        Self { node, start, end }
    }

    #[inline]
    pub fn node(&self) -> &NodeRef<'a> {
        &self.node
    }

    #[inline]
    pub fn start(&self) -> TextPosition<'a> {
        TextPosition {
            root_node: self.node,
            inner: self.start,
        }
    }

    #[inline]
    pub fn end(&self) -> TextPosition<'a> {
        TextPosition {
            root_node: self.node,
            inner: self.end,
        }
    }

    #[inline]
    pub fn is_degenerate(&self) -> bool {
        self.start.comparable(&self.node) == self.end.comparable(&self.node)
    }

    fn walk<F, T>(&self, mut f: F) -> Option<T>
    where
        F: FnMut(&NodeRef<'a>) -> Option<T>,
    {
        let (start, end) = if self.is_degenerate() {
            (self.start, self.start)
        } else {
            (
                self.start.biased_to_start(&self.node),
                self.end.biased_to_end(&self.node),
            )
        };
        if let Some(res) = f(&start.node) {
            return Some(res);
        }
        if start.node.id() == end.node.id() {
            return None;
        }
        for node in start.node.following_text_runs(&self.node) {
            if let Some(res) = f(&node) {
                return Some(res);
            }
            if node.id() == end.node.id() {
                break;
            }
        }
        None
    }

    #[inline]
    pub fn traverse_text<F, T>(&self, mut f: F) -> Option<T>
    where
        F: FnMut(&NodeRef<'a>, &str) -> Option<T>,
    {
        let mut out = None;
        self.traverse_text_dyn(&mut |node, s| match f(node, s) {
            Some(value) => {
                out = Some(value);
                ControlFlow::Break(())
            }
            None => ControlFlow::Continue(()),
        });
        out
    }

    #[inline(never)]
    fn traverse_text_dyn(&self, f: &mut dyn FnMut(&NodeRef<'a>, &str) -> ControlFlow<()>) {
        let end_pos = if self.is_degenerate() { self.start } else { self.end };
        let is_masked = self.node.text_runs_need_masking();
        let mut masked = String::new();
        self.walk(|node| {
            if node.role() != Role::TextRun {
                return None;
            }
            let lengths = node.data().character_lengths();
            let start_idx = if node.id() == self.start.node.id() {
                self.start.character_index.min(lengths.len())
            } else {
                0
            };
            let end_idx = if node.id() == end_pos.node.id() {
                end_pos.character_index.min(lengths.len())
            } else {
                lengths.len()
            };
            if is_masked {
                masked.clear();
                masked.extend(core::iter::repeat_n(
                    PASSWORD_MASKING_CHARACTER,
                    end_idx.saturating_sub(start_idx),
                ));
                return f(node, &masked).break_value();
            }
            let value = node.data().value().unwrap_or_default();
            let s = if start_idx >= end_idx {
                ""
            } else if start_idx == 0 && end_idx == lengths.len() {
                value
            } else {
                let b0: usize = lengths[..start_idx].iter().map(|&l| usize::from(l)).sum();
                let b1 = b0
                    + lengths[start_idx..end_idx]
                        .iter()
                        .map(|&l| usize::from(l))
                        .sum::<usize>();
                value.get(b0..b1).unwrap_or_default()
            };
            f(node, s).break_value()
        });
    }

    pub fn write_text<W: fmt::Write>(&self, mut writer: W) -> fmt::Result {
        if let Some(err) = self.traverse_text(|_, s| writer.write_str(s).err()) {
            Err(err)
        } else {
            Ok(())
        }
    }

    pub fn text(&self) -> String {
        let mut out = String::new();
        self.write_text(&mut out).ok();
        out
    }

    pub fn bounding_boxes(&self) -> Vec<Rect> {
        let end_pos = if self.is_degenerate() { self.start } else { self.end };
        let mut result = Vec::new();
        self.walk(|node| {
            if node.role() != Role::TextRun {
                return None;
            }
            let mut rect = match node.data().bounds() {
                Some(r) if rect_is_finite(r) => r,
                _ => return Some(Vec::new()),
            };
            let metrics = match CharacterMetrics::new(node, &self.node) {
                Some(m) => m,
                None => return Some(Vec::new()),
            };
            let direction = match node.text_direction() {
                Some(d) => d,
                None => return Some(Vec::new()),
            };
            let lengths = node.data().character_lengths();
            let start_idx = if node.id() == self.start.node.id() {
                self.start.character_index.min(lengths.len())
            } else {
                0
            };
            let end_idx = if node.id() == end_pos.node.id() {
                end_pos.character_index.min(lengths.len())
            } else {
                lengths.len()
            }
            .max(start_idx);
            if (start_idx != 0 || end_idx != lengths.len()) && !lengths.is_empty() {
                let pixel_start = if start_idx < lengths.len() {
                    metrics.position(start_idx)
                } else {
                    metrics.position(start_idx - 1) + metrics.width(start_idx - 1)
                };
                let pixel_end = if end_idx == start_idx {
                    pixel_start
                } else {
                    metrics.position(end_idx - 1) + metrics.width(end_idx - 1)
                };
                let ps = f64::from(pixel_start);
                let pe = f64::from(pixel_end);
                if !ps.is_finite() || !pe.is_finite() {
                    return Some(Vec::new());
                }
                match direction {
                    TextDirection::LeftToRight => {
                        let left = rect.x0;
                        rect.x0 = left + ps;
                        rect.x1 = left + pe;
                    }
                    TextDirection::RightToLeft => {
                        let right = rect.x1;
                        rect.x1 = right - ps;
                        rect.x0 = right - pe;
                    }
                    TextDirection::TopToBottom => {
                        let top = rect.y0;
                        rect.y0 = top + ps;
                        rect.y1 = top + pe;
                    }
                    TextDirection::BottomToTop => {
                        let bottom = rect.y1;
                        rect.y1 = bottom - ps;
                        rect.y0 = bottom - pe;
                    }
                }
            }
            if !rect_is_finite(rect) {
                return Some(Vec::new());
            }
            let transformed = node.transform().transform_rect_bbox(rect);
            if !rect_is_finite(transformed) {
                return Some(Vec::new());
            }
            result.push(transformed);
            None
        })
        .unwrap_or(result)
    }

    pub(super) fn fetch_property<T: fmt::Debug + PartialEq>(
        &self,
        getter: fn(&NodeRef<'a>) -> T,
    ) -> TextRangePropertyValue<T> {
        let mut value = None;
        self.walk(|node| {
            let cur = getter(node);
            if let Some(prev) = &value {
                if *prev != cur {
                    return Some(TextRangePropertyValue::Mixed);
                }
            } else {
                value = Some(cur);
            }
            None
        })
        .unwrap_or_else(|| TextRangePropertyValue::Single(value.unwrap()))
    }

    fn fix_start_bias(&mut self) {
        if !self.is_degenerate() {
            self.start = self.start.biased_to_start(&self.node);
        }
    }

    pub fn set_start(&mut self, pos: TextPosition<'a>) {
        if pos.root_node.id() != self.node.id() {
            return;
        }
        self.start = pos.inner;
        if self.start.comparable(&self.node) >= self.end.comparable(&self.node) {
            self.end = self.start;
        }
        self.fix_start_bias();
    }

    pub fn set_end(&mut self, pos: TextPosition<'a>) {
        if pos.root_node.id() != self.node.id() {
            return;
        }
        self.end = pos.inner;
        if self.start.comparable(&self.node) >= self.end.comparable(&self.node) {
            self.start = self.end;
        }
        self.fix_start_bias();
    }

    #[inline]
    pub fn to_text_selection(&self) -> TextSelection {
        TextSelection {
            anchor: self.start.downgrade(),
            focus: self.end.downgrade(),
        }
    }

    pub fn downgrade(&self) -> WeakRange {
        WeakRange {
            node_id: self.node.id(),
            start: self.start.downgrade(),
            end: self.end.downgrade(),
            start_comparable: self.start.comparable(&self.node),
            end_comparable: self.end.comparable(&self.node),
        }
    }
}

impl PartialEq for TextRange<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.node.id() == other.node.id() && self.start == other.start && self.end == other.end
    }
}

impl Eq for TextRange<'_> {}

/// Detached handle to a [`TextRange`] that can be re-validated against a live [`A11yTree`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WeakRange {
    node_id: NodeId,
    start: WeakPosition,
    end: WeakPosition,
    start_comparable: (Vec<usize>, usize),
    end_comparable: (Vec<usize>, usize),
}

impl WeakRange {
    #[inline]
    pub fn node_id(&self) -> NodeId {
        self.node_id
    }

    #[inline]
    pub fn start_comparable(&self) -> &(Vec<usize>, usize) {
        &self.start_comparable
    }

    #[inline]
    pub fn end_comparable(&self) -> &(Vec<usize>, usize) {
        &self.end_comparable
    }

    pub fn upgrade_node<'a>(&self, tree: &'a A11yTree) -> Option<NodeRef<'a>> {
        tree.node_by_id(self.node_id)
            .filter(NodeRef::supports_text_ranges)
    }

    pub fn upgrade<'a>(&self, tree: &'a A11yTree) -> Option<TextRange<'a>> {
        let node = self.upgrade_node(tree)?;
        let start = InnerPosition::upgrade(TreeView::Live(tree), node.id(), self.start)?;
        let end = InnerPosition::upgrade(TreeView::Live(tree), node.id(), self.end)?;
        Some(TextRange::new(node, start, end))
    }

    #[cfg(all(target_os = "windows", feature = "windows"))]
    #[cold]
    #[inline(never)]
    pub(crate) fn reanchor_document<'a>(&self, tree: &'a A11yTree) -> Option<TextRange<'a>> {
        let root = self.upgrade_node(tree)?;
        if !matches!(root.role(), Role::Document | Role::RootWebArea) {
            return None;
        }
        let view = TreeView::Live(tree);
        let start = reanchor_position(view, root, self.start, &self.start_comparable);
        let mut end = reanchor_position(view, root, self.end, &self.end_comparable);
        if start.comparable(&root) > end.comparable(&root) {
            end = start;
        }
        Some(TextRange::new(root, start, end))
    }
}

#[cfg(all(target_os = "windows", feature = "windows"))]
fn reanchor_position<'a>(
    view: TreeView<'a>,
    root: NodeRef<'a>,
    weak: WeakPosition,
    comparable: &(Vec<usize>, usize),
) -> InnerPosition<'a> {
    let root_id = root.id();
    if let Some(pos) = InnerPosition::clamped_upgrade(view, root_id, weak) {
        return pos;
    }
    let mut last_run: Option<NodeRef<'a>> = None;
    for run in root.text_runs() {
        match run.relative_index_path(root_id).cmp(&comparable.0) {
            Ordering::Equal => {
                let len = run.data().character_lengths().len();
                return InnerPosition { node: run, character_index: comparable.1.min(len) };
            }
            Ordering::Greater => return InnerPosition { node: run, character_index: 0 },
            Ordering::Less => last_run = Some(run),
        }
    }
    match last_run {
        Some(run) => InnerPosition {
            node: run,
            character_index: run.data().character_lengths().len(),
        },
        None => root.document_range().start,
    }
}

pub(super) fn text_node_filter(root_id: NodeId, node: &NodeRef<'_>) -> FilterResult {
    if node.id() == root_id || node.role() == Role::TextRun {
        FilterResult::Include
    } else if node.is_text_input() || matches!(node.role(), Role::Document | Role::RootWebArea | Role::Terminal) {
        FilterResult::ExcludeSubtree
    } else {
        FilterResult::ExcludeNode
    }
}

#[derive(Clone, Copy)]
struct CharacterMetrics<'a> {
    positions: &'a [f32],
    widths: &'a [f32],
    is_password: bool,
}

impl<'a> CharacterMetrics<'a> {
    fn new(node: &NodeRef<'a>, root_node: &NodeRef<'_>) -> Option<Self> {
        let is_password = root_node.is_password_input();
        let lengths = node.data().character_lengths();
        if lengths.is_empty() {
            return Some(Self {
                positions: &[],
                widths: &[],
                is_password,
            });
        }
        let positions = node.data().character_positions()?;
        let widths = node.data().character_widths()?;
        if is_password {
            if positions.is_empty() || widths.is_empty() {
                return None;
            }
        } else if positions.len() < lengths.len() || widths.len() < lengths.len() {
            return None;
        }
        Some(Self {
            positions,
            widths,
            is_password,
        })
    }

    #[inline]
    fn position(&self, index: usize) -> f32 {
        if self.is_password {
            let step = match self.positions {
                [first, second, ..] => second - first,
                _ => self.widths[0],
            };
            self.positions[0] + index as f32 * step
        } else {
            self.positions[index]
        }
    }

    #[inline]
    fn width(&self, index: usize) -> f32 {
        if self.is_password {
            self.widths[0]
        } else {
            self.widths[index]
        }
    }
}

#[inline]
fn rect_is_finite(rect: Rect) -> bool {
    rect.x0.is_finite()
        && rect.y0.is_finite()
        && rect.x1.is_finite()
        && rect.y1.is_finite()
        && rect.width().is_finite()
        && rect.height().is_finite()
}

pub(super) fn character_index_at_point(node: &NodeRef<'_>, root_node: &NodeRef<'_>, point: Point) -> usize {
    if !point.x.is_finite() || !point.y.is_finite() {
        return 0;
    }
    let Some(rect) = node.data().bounds() else {
        return 0;
    };
    let lengths = node.data().character_lengths();
    let Some(metrics) = CharacterMetrics::new(node, root_node) else {
        return 0;
    };
    let Some(direction) = node.text_direction() else {
        return 0;
    };
    for i in (0..lengths.len()).rev() {
        let (pos, width) = (metrics.position(i), metrics.width(i));
        if !pos.is_finite() || !width.is_finite() || width < 0.0 {
            continue;
        }
        let rel = match direction {
            TextDirection::LeftToRight => point.x - rect.x0,
            TextDirection::RightToLeft => rect.x1 - point.x,
            TextDirection::TopToBottom => point.y - rect.y0,
            TextDirection::BottomToTop => rect.y1 - point.y,
        };
        let start = f64::from(pos);
        if rel >= start && rel < start + f64::from(width) {
            return i;
        }
    }
    lengths.len()
}
