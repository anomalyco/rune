//! Text-run navigation (`TextPosition`, `TextRange`, `WeakPosition`, `WeakRange`) and inherited
//! text styling attributes over `Role::TextRun` descendants.

#![forbid(unsafe_code)]

use core::cmp::Ordering;

use crate::filter::FilterResult;
use crate::model::NodeId;
use crate::roles::{Role, TextPosition as RawPosition};
use crate::tree::{NodeRef, PASSWORD_MASKING_CHARACTER, TreeView};

pub use crate::roles::TextPosition as WeakPosition;

#[inline]
pub(super) fn tree_node_cap(tree: TreeView<'_>) -> usize {
    match tree {
        TreeView::Live(tree) => tree.node_count(),
        TreeView::Delta { live, overrides, .. } => live.node_count().saturating_add(overrides.len()),
    }
}

pub(super) fn is_text_run_in_root(node: &NodeRef<'_>, root_id: NodeId) -> bool {
    if node.role() != Role::TextRun || node.id() == root_id {
        return false;
    }
    let mut cur = *node;
    for _ in 0..tree_node_cap(node.tree) {
        let Some(parent) = cur.parent() else {
            return false;
        };
        if parent.id() == root_id {
            return true;
        }
        if range::text_node_filter(root_id, &parent) != FilterResult::ExcludeNode {
            return false;
        }
        cur = parent;
    }
    false
}

#[inline]
fn is_empty_document_anchor(node: &NodeRef<'_>, root_id: NodeId) -> bool {
    node.id() == root_id
        && matches!(node.role(), Role::Document | Role::RootWebArea)
        && node.text_runs().next().is_none()
}

#[inline]
fn run_character_len(node: &NodeRef<'_>) -> usize {
    if node.role() == Role::TextRun {
        node.data().character_lengths().len()
    } else {
        0
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct InnerPosition<'a> {
    pub(crate) node: NodeRef<'a>,
    pub(crate) character_index: usize,
}

impl<'a> InnerPosition<'a> {
    pub(super) fn upgrade(tree: TreeView<'a>, root_id: NodeId, weak: WeakPosition) -> Option<Self> {
        let node = tree.node_by_id(weak.node)?;
        if is_empty_document_anchor(&node, root_id) {
            return (weak.character_index == 0).then_some(Self { node, character_index: 0 });
        }
        if !is_text_run_in_root(&node, root_id) {
            return None;
        }
        let character_index = weak.character_index;
        if character_index > node.data().character_lengths().len() {
            return None;
        }
        Some(Self { node, character_index })
    }

    pub(super) fn clamped_upgrade(
        tree: TreeView<'a>,
        root_id: NodeId,
        weak: WeakPosition,
    ) -> Option<Self> {
        let node = tree.node_by_id(weak.node)?;
        if is_empty_document_anchor(&node, root_id) {
            return (weak.character_index == 0).then_some(Self { node, character_index: 0 });
        }
        if !is_text_run_in_root(&node, root_id) {
            return None;
        }
        let character_index = weak
            .character_index
            .min(node.data().character_lengths().len());
        Some(Self { node, character_index })
    }

    #[inline]
    fn is_run_start(&self) -> bool {
        self.character_index == 0
    }

    #[inline]
    fn is_line_start(&self) -> bool {
        self.is_run_start()
            && (self.node.role() != Role::TextRun || self.node.data().previous_on_line().is_none())
    }

    #[inline]
    fn is_run_end(&self) -> bool {
        self.character_index == run_character_len(&self.node)
    }

    #[inline]
    fn is_line_end(&self) -> bool {
        self.is_run_end()
            && (self.node.role() != Role::TextRun || self.node.data().next_on_line().is_none())
    }

    #[inline]
    pub(super) fn is_paragraph_end(&self) -> bool {
        self.node.role() == Role::TextRun
            && self.is_line_end()
            && self.node.data().value().is_some_and(|v| v.ends_with('\n'))
    }

    fn is_document_start(&self, root_node: &NodeRef<'_>) -> bool {
        self.is_run_start()
            && self
                .node
                .preceding_text_runs(root_node)
                .all(|n| n.data().character_lengths().is_empty())
    }

    fn is_document_end(&self, root_node: &NodeRef<'_>) -> bool {
        self.is_run_end()
            && self
                .node
                .following_text_runs(root_node)
                .all(|n| n.data().character_lengths().is_empty())
    }

    pub(super) fn biased_to_start(&self, root_node: &NodeRef<'_>) -> Self {
        let mut pos = *self;
        if !pos.is_run_end() {
            return pos;
        }
        for node in self.node.following_text_runs(root_node) {
            pos = Self { node, character_index: 0 };
            if !pos.is_run_end() {
                break;
            }
        }
        pos
    }

    pub(super) fn biased_to_end(&self, root_node: &NodeRef<'_>) -> Self {
        let mut pos = *self;
        if !pos.is_run_start() {
            return pos;
        }
        for node in self.node.preceding_text_runs(root_node) {
            let len = node.data().character_lengths().len();
            pos = Self { node, character_index: len };
            if len != 0 {
                break;
            }
        }
        pos
    }

    pub(super) fn comparable(&self, root_node: &NodeRef<'_>) -> (Vec<usize>, usize) {
        let norm = self.biased_to_start(root_node);
        (norm.node.relative_index_path(root_node.id()), norm.character_index)
    }

    fn line_start(&self, root_node: &NodeRef<'_>) -> Self {
        let root_id = root_node.id();
        if self.node.id() == root_id {
            return Self { node: self.node, character_index: 0 };
        }
        let mut node = self.node;
        for _ in 0..tree_node_cap(node.tree) {
            let Some(id) = node.data().previous_on_line() else {
                break;
            };
            let Some(prev) = node.tree.node_by_id(id) else {
                break;
            };
            if prev.id() == node.id() || !is_text_run_in_root(&prev, root_id) {
                break;
            }
            node = prev;
        }
        Self { node, character_index: 0 }
    }

    fn line_end(&self, root_node: &NodeRef<'_>) -> Self {
        let root_id = root_node.id();
        if self.node.id() == root_id {
            return Self { node: self.node, character_index: 0 };
        }
        let mut node = self.node;
        for _ in 0..tree_node_cap(node.tree) {
            let Some(id) = node.data().next_on_line() else {
                break;
            };
            let Some(next) = node.tree.node_by_id(id) else {
                break;
            };
            if next.id() == node.id() || !is_text_run_in_root(&next, root_id) {
                break;
            }
            node = next;
        }
        Self {
            node,
            character_index: node.data().character_lengths().len(),
        }
    }

    #[inline]
    pub(crate) fn downgrade(&self) -> WeakPosition {
        RawPosition {
            node: self.node.id(),
            character_index: self.character_index,
        }
    }
}

impl PartialEq for InnerPosition<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.node.id() == other.node.id() && self.character_index == other.character_index
    }
}

impl Eq for InnerPosition<'_> {}

/// A resolved position inside a text container backed by `Role::TextRun` children.
#[derive(Clone, Copy, Debug)]
pub struct TextPosition<'a> {
    pub(super) root_node: NodeRef<'a>,
    pub(crate) inner: InnerPosition<'a>,
}

impl<'a> TextPosition<'a> {
    #[inline]
    pub fn to_raw(self) -> WeakPosition {
        self.inner.downgrade()
    }

    #[inline]
    pub fn inner_node(&self) -> &NodeRef<'a> {
        &self.inner.node
    }

    #[inline]
    fn at(&self, node: NodeRef<'a>, character_index: usize) -> Self {
        Self { root_node: self.root_node, inner: InnerPosition { node, character_index } }
    }

    fn word_starts(&self, node: &NodeRef<'a>) -> &'a [u8] {
        if self.root_node.is_password_input() { &[] } else { node.data().word_starts() }
    }

    fn run_starts_with_word(&self, node: &NodeRef<'a>) -> bool {
        if self.root_node.is_password_input() {
            return true;
        }
        let lengths = node.data().character_lengths();
        let Some(&first_len) = lengths.first() else {
            return false;
        };
        let Some(v) = node.data().value() else {
            return true;
        };
        if first_len > 0
            && let Some(&b) = v.as_bytes().first()
            && b < 0x80
            && !matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
        {
            return true;
        }
        let end_char = self
            .word_starts(node)
            .iter()
            .map(|&s| usize::from(s))
            .filter(|&s| s > 0 && s < lengths.len())
            .min()
            .unwrap_or_else(|| lengths.len().min(256));
        let end_byte: usize = lengths[..end_char].iter().map(|&n| usize::from(n)).sum();
        v.get(..end_byte).is_some_and(rune_text_types::segmenter::is_word_segment)
    }

    #[inline]
    fn is_word_paragraph_start(&self) -> bool {
        let starts_block = self.is_paragraph_start()
            || (self.is_line_start()
                && matches!(self.root_node.role(), Role::Document | Role::RootWebArea)
                && self.inner.biased_to_end(&self.root_node).node.parent_id()
                    != self.inner.node.parent_id());
        starts_block && self.run_starts_with_word(&self.inner.node)
    }

    #[inline]
    pub fn is_format_start(&self) -> bool {
        self.is_document_start()
            || (self.inner.character_index == 0
                && self
                    .inner
                    .node
                    .preceding_text_runs(&self.root_node)
                    .find(|n| run_character_len(n) > 0)
                    .is_some_and(|prev| self.inner.node.text_attributes_differ(&prev)))
    }

    pub fn is_word_start(&self) -> bool {
        if self.is_word_paragraph_start() {
            return true;
        }
        let len = run_character_len(&self.inner.node);
        self.inner.character_index < len
            && u8::try_from(self.inner.character_index)
                .ok()
                .is_some_and(|idx| self.word_starts(&self.inner.node).contains(&idx))
    }

    #[inline]
    pub fn is_line_start(&self) -> bool {
        self.inner.is_line_start()
    }

    #[inline]
    pub fn is_line_end(&self) -> bool {
        self.inner.is_line_end()
    }

    pub fn is_paragraph_start(&self) -> bool {
        self.is_document_start()
            || (self.is_line_start()
                && self.inner.biased_to_end(&self.root_node).is_paragraph_end())
    }

    pub fn is_paragraph_end(&self) -> bool {
        self.is_document_end() || self.inner.is_paragraph_end()
    }

    pub fn is_paragraph_separator(&self) -> bool {
        if self.is_document_end() {
            return false;
        }
        let next = self.forward_to_character_end();
        !next.is_document_end() && next.is_paragraph_end()
    }

    #[inline]
    pub fn is_page_start(&self) -> bool {
        self.is_document_start()
            || (self.is_line_start()
                && !self.is_document_end()
                && self.line_index().is_multiple_of(self.page_lines()))
    }

    #[inline]
    pub fn is_document_start(&self) -> bool {
        self.inner.is_document_start(&self.root_node)
    }

    #[inline]
    pub fn is_document_end(&self) -> bool {
        self.inner.is_document_end(&self.root_node)
    }

    #[inline]
    pub fn to_degenerate_range(&self) -> TextRange<'a> {
        TextRange::new(self.root_node, self.inner, self.inner)
    }

    pub fn to_global_usv_index(&self) -> usize {
        let is_masked = self.root_node.text_runs_need_masking();
        let mut total = 0usize;
        for node in self.root_node.text_runs() {
            if is_masked {
                let len = node.data().character_lengths().len();
                if node.id() == self.inner.node.id() {
                    return total + self.inner.character_index.min(len);
                }
                total += len;
                continue;
            }
            let text = node.data().value().unwrap_or_default();
            if node.id() == self.inner.node.id() {
                let lengths = node.data().character_lengths();
                let end = self.inner.character_index.min(lengths.len());
                let byte_end: usize = lengths[..end].iter().map(|&l| usize::from(l)).sum();
                return total + text.get(..byte_end).map_or(0, |s| s.chars().count());
            }
            total += text.chars().count();
        }
        total
    }

    pub fn to_global_utf16_index(&self) -> usize {
        let is_masked = self.root_node.text_runs_need_masking();
        let mut total = 0usize;
        for node in self.root_node.text_runs() {
            if is_masked {
                let len = node.data().character_lengths().len();
                if node.id() == self.inner.node.id() {
                    return total + self.inner.character_index.min(len) * PASSWORD_MASKING_CHARACTER.len_utf16();
                }
                total += len * PASSWORD_MASKING_CHARACTER.len_utf16();
                continue;
            }
            let text = node.data().value().unwrap_or_default();
            if node.id() == self.inner.node.id() {
                let lengths = node.data().character_lengths();
                let end = self.inner.character_index.min(lengths.len());
                let byte_end: usize = lengths[..end].iter().map(|&l| usize::from(l)).sum();
                return total
                    + text
                        .get(..byte_end)
                        .map_or(0, |s| s.chars().map(char::len_utf16).sum());
            }
            total += text.chars().map(char::len_utf16).sum::<usize>();
        }
        total
    }

    pub fn to_line_index(&self) -> usize {
        let mut pos = *self;
        if !pos.is_line_start() {
            pos = pos.backward_to_line_start();
        }
        let mut lines = 0usize;
        for _ in 0..tree_node_cap(self.root_node.tree) {
            if pos.is_document_start() {
                break;
            }
            let next = pos.backward_to_line_start();
            if next == pos {
                break;
            }
            pos = next;
            lines += 1;
        }
        lines
    }

    #[inline]
    pub fn biased_to_start(&self) -> Self {
        Self {
            root_node: self.root_node,
            inner: self.inner.biased_to_start(&self.root_node),
        }
    }

    #[inline]
    pub fn biased_to_end(&self) -> Self {
        Self {
            root_node: self.root_node,
            inner: self.inner.biased_to_end(&self.root_node),
        }
    }

    pub fn forward_to_character_start(&self) -> Self {
        let pos = self.inner.biased_to_start(&self.root_node);
        let max = run_character_len(&pos.node);
        Self {
            root_node: self.root_node,
            inner: InnerPosition {
                node: pos.node,
                character_index: (pos.character_index + 1).min(max),
            }
            .biased_to_start(&self.root_node),
        }
    }

    pub fn forward_to_character_end(&self) -> Self {
        let pos = self.inner.biased_to_start(&self.root_node);
        let max = run_character_len(&pos.node);
        Self {
            root_node: self.root_node,
            inner: InnerPosition {
                node: pos.node,
                character_index: (pos.character_index + 1).min(max),
            },
        }
    }

    pub fn backward_to_character_start(&self) -> Self {
        let pos = self.inner.biased_to_end(&self.root_node);
        Self {
            root_node: self.root_node,
            inner: InnerPosition {
                node: pos.node,
                character_index: pos.character_index.saturating_sub(1),
            }
            .biased_to_start(&self.root_node),
        }
    }

    #[inline]
    pub fn forward_to_format_start(&self) -> Self {
        let start = self.biased_to_start();
        if start.is_document_end() {
            return start;
        }
        for node in start.inner.node.following_text_runs(&self.root_node) {
            if run_character_len(&node) > 0 && start.inner.node.text_attributes_differ(&node) {
                return Self {
                    root_node: self.root_node,
                    inner: InnerPosition { node, character_index: 0 },
                };
            }
        }
        self.document_end()
    }

    #[inline]
    pub fn forward_to_format_end(&self) -> Self {
        self.forward_to_format_start().biased_to_end()
    }

    pub fn backward_to_format_start(&self) -> Self {
        if self.inner.character_index != 0 {
            let candidate = self.at(self.inner.node, 0);
            if candidate.is_format_start() {
                return candidate;
            }
        }
        for node in self.inner.node.preceding_text_runs(&self.root_node) {
            if run_character_len(&node) == 0 {
                continue;
            }
            let candidate = self.at(node, 0);
            if candidate.is_format_start() {
                return candidate;
            }
        }
        self.document_start()
    }

    pub fn forward_to_word_start(&self) -> Self {
        let pos = self.inner.biased_to_start(&self.root_node);
        let len = run_character_len(&pos.node);
        if let Some(start) = self
            .word_starts(&pos.node)
            .iter()
            .map(|&s| usize::from(s))
            .filter(|&s| s > pos.character_index && s < len)
            .min()
        {
            return self.at(pos.node, start);
        }
        for node in pos.node.following_text_runs(&self.root_node) {
            let start_pos = self.at(node, 0);
            if start_pos.is_word_paragraph_start() {
                return start_pos;
            }
            let len = node.data().character_lengths().len();
            if let Some(start) =
                self.word_starts(&node).iter().map(|&s| usize::from(s)).filter(|&s| s < len).min()
            {
                return self.at(node, start);
            }
        }
        self.document_end()
    }

    #[inline]
    pub fn forward_to_word_end(&self) -> Self {
        self.forward_to_word_start().biased_to_end()
    }

    pub fn backward_to_word_start(&self) -> Self {
        let len = run_character_len(&self.inner.node);
        if let Some(start) = self
            .word_starts(&self.inner.node)
            .iter()
            .map(|&s| usize::from(s))
            .filter(|&s| s < self.inner.character_index && s < len)
            .max()
        {
            return self.at(self.inner.node, start);
        }
        if self.inner.character_index != 0 {
            let candidate = self.at(self.inner.node, 0);
            if candidate.is_word_paragraph_start() {
                return candidate;
            }
        }
        for node in self.inner.node.preceding_text_runs(&self.root_node) {
            let len = node.data().character_lengths().len();
            if let Some(start) =
                self.word_starts(&node).iter().map(|&s| usize::from(s)).filter(|&s| s < len).max()
            {
                return self.at(node, start);
            }
            let candidate = self.at(node, 0);
            if candidate.is_word_paragraph_start() {
                return candidate;
            }
        }
        self.document_start()
    }

    #[inline]
    pub fn forward_to_line_start(&self) -> Self {
        Self {
            root_node: self.root_node,
            inner: self.inner.line_end(&self.root_node).biased_to_start(&self.root_node),
        }
    }

    #[inline]
    pub fn forward_to_line_end(&self) -> Self {
        let pos = self.inner.biased_to_start(&self.root_node);
        Self {
            root_node: self.root_node,
            inner: pos.line_end(&self.root_node),
        }
    }

    #[inline]
    pub fn backward_to_line_start(&self) -> Self {
        let pos = self.inner.biased_to_end(&self.root_node);
        Self {
            root_node: self.root_node,
            inner: pos.line_start(&self.root_node).biased_to_start(&self.root_node),
        }
    }

    pub fn forward_to_paragraph_start(&self) -> Self {
        let mut cur = *self;
        for _ in 0..tree_node_cap(self.root_node.tree) {
            let next = cur.forward_to_line_start();
            if next == cur {
                break;
            }
            cur = next;
            if cur.is_document_end() || cur.inner.biased_to_end(&self.root_node).is_paragraph_end() {
                break;
            }
        }
        cur
    }

    pub fn forward_to_paragraph_end(&self) -> Self {
        let mut cur = *self;
        for _ in 0..tree_node_cap(self.root_node.tree) {
            let next = cur.forward_to_line_end();
            if next == cur {
                break;
            }
            cur = next;
            if cur.is_document_end() || cur.inner.is_paragraph_end() {
                break;
            }
        }
        cur
    }

    pub fn backward_to_paragraph_start(&self) -> Self {
        let mut cur = *self;
        for _ in 0..tree_node_cap(self.root_node.tree) {
            let next = cur.backward_to_line_start();
            if next == cur {
                break;
            }
            cur = next;
            if cur.is_paragraph_start() {
                break;
            }
        }
        cur
    }

    fn line_index(&self) -> usize {
        let mut cur = if self.is_line_start() { *self } else { self.backward_to_line_start() };
        let mut idx = 0usize;
        for _ in 0..tree_node_cap(self.root_node.tree) {
            if cur.is_document_start() { break; }
            let prev = cur.backward_to_line_start();
            if prev == cur { break; }
            cur = prev;
            idx += 1;
        }
        idx
    }

    fn page_lines(&self) -> usize {
        let lh = self
            .root_node
            .text_runs()
            .find_map(|r| (run_character_len(&r) > 0).then(|| node::positive_finite_height(&r)).flatten())
            .or_else(|| self.root_node.text_runs().find_map(|r| node::positive_finite_height(&r)));
        node::page_lines_from_bounds(&self.root_node, lh)
    }

    pub fn forward_to_page_start(&self) -> Self {
        let start = self.biased_to_start();
        if start.is_document_end() { return start; }
        let page = start.page_lines();
        let line_start = if start.is_line_start() { start } else { start.backward_to_line_start() };
        let steps = (page - (line_start.line_index() % page)).min(tree_node_cap(self.root_node.tree));
        let mut cur = line_start;
        for _ in 0..steps {
            let next = cur.forward_to_line_start();
            if next == cur { break; }
            cur = next;
            if cur.is_document_end() { break; }
        }
        cur
    }

    #[inline]
    pub fn forward_to_page_end(&self) -> Self {
        self.forward_to_page_start().biased_to_end()
    }

    pub fn backward_to_page_start(&self) -> Self {
        if self.is_document_start() { return *self; }
        let page = self.page_lines();
        let line_start = if self.is_line_start() { *self } else { self.backward_to_line_start() };
        let rem = line_start.line_index() % page;
        let steps = if self.is_line_start() && rem == 0 { page } else { rem }
            .min(tree_node_cap(self.root_node.tree));
        let mut cur = line_start;
        for _ in 0..steps {
            if cur.is_document_start() { break; }
            let prev = cur.backward_to_line_start();
            if prev == cur { break; }
            cur = prev;
        }
        cur
    }

    #[inline]
    pub fn document_start(&self) -> Self {
        self.root_node.document_start()
    }

    #[inline]
    pub fn document_end(&self) -> Self {
        self.root_node.document_end()
    }
}

impl PartialEq for TextPosition<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.root_node.id() == other.root_node.id() && self.inner == other.inner
    }
}

impl Eq for TextPosition<'_> {}

impl PartialOrd for TextPosition<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        if self.root_node.id() != other.root_node.id() {
            return None;
        }
        Some(
            self.inner
                .comparable(&self.root_node)
                .cmp(&other.inner.comparable(&self.root_node)),
        )
    }
}

mod node;
mod range;

#[cfg_attr(not(any(windows, test)), allow(unused_imports))]
pub(crate) use node::{page_lines_from_bounds, positive_finite_height};
#[cfg(test)] pub(crate) use node::DEFAULT_PAGE_LINES;
pub use range::{TextRange, TextRangePropertyValue, WeakRange};

#[cfg(test)]
#[path = "text_tests.rs"]
mod tests;

#[cfg(test)] #[path = "text_empty_doc_tests.rs"] mod empty_doc_tests;
#[cfg(test)] #[path = "text_page_format_tests.rs"] mod page_format_tests;
