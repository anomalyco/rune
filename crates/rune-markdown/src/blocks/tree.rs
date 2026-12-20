//! Arena-backed block AST, open-block stack helpers, and CommonMark §5.3 tightness checks.

use alloc::boxed::Box;
use alloc::collections::BTreeSet;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::mem;
use core::ops::{Deref, DerefMut, Range};

use crate::event::{Alignment, HeadingLevel, ReferenceDefinitions};
use crate::options::Options;
use crate::util::is_blank_slice;

use super::refdef;
use super::table::TableCellSlice;

pub(crate) type NodeId = usize;

/// Stripped line slice within the original source (`start..end` excludes the line ending;
/// `nl_end` sits immediately after `\n`, `\r\n`, or `\r`, or equals `end` at EOF).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SpanLine {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) nl_end: usize,
}

/// Inline-first list of [`SpanLine`]s that avoids heap allocation for empty and
/// single-line blocks (`Heading`, `Paragraph`, `HtmlBlock`).
#[derive(Clone, Debug, Default)]
pub(crate) enum SpanLines {
    #[default]
    Empty,
    One(SpanLine),
    Many(Vec<SpanLine>),
}

impl SpanLines {
    #[inline]
    pub(crate) fn as_slice(&self) -> &[SpanLine] {
        match self {
            Self::Empty => &[],
            Self::One(line) => core::slice::from_ref(line),
            Self::Many(lines) => lines.as_slice(),
        }
    }

    #[inline]
    pub(crate) fn as_mut_slice(&mut self) -> &mut [SpanLine] {
        match self {
            Self::Empty => &mut [],
            Self::One(line) => core::slice::from_mut(line),
            Self::Many(lines) => lines.as_mut_slice(),
        }
    }

    #[inline]
    pub(crate) fn push(&mut self, line: SpanLine) {
        match self {
            Self::Empty => *self = Self::One(line),
            Self::One(first) => *self = Self::Many(vec![*first, line]),
            Self::Many(lines) => lines.push(line),
        }
    }

    #[inline]
    pub(crate) fn pop(&mut self) -> Option<SpanLine> {
        match self {
            Self::Empty => None,
            Self::One(line) => {
                let line = *line;
                *self = Self::Empty;
                Some(line)
            }
            Self::Many(lines) => {
                let popped = lines.pop();
                if lines.is_empty() {
                    *self = Self::Empty;
                }
                popped
            }
        }
    }

    #[inline]
    pub(crate) fn drain_prefix(&mut self, count: usize) {
        if count == 0 {
            return;
        }
        match self {
            Self::Empty => {}
            Self::One(_) => *self = Self::Empty,
            Self::Many(lines) => {
                let n = count.min(lines.len());
                lines.drain(..n);
                if lines.is_empty() {
                    *self = Self::Empty;
                }
            }
        }
    }
}

impl Deref for SpanLines {
    type Target = [SpanLine];

    #[inline]
    fn deref(&self) -> &[SpanLine] {
        self.as_slice()
    }
}

impl DerefMut for SpanLines {
    #[inline]
    fn deref_mut(&mut self) -> &mut [SpanLine] {
        self.as_mut_slice()
    }
}

/// Source range and flattened cell end offset for one body row in a [`TableNode`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TableRow {
    pub(crate) range: Range<usize>,
    /// Exclusive end index into [`TableNode::cells`]; starts at the previous row's
    /// `cell_end` (or [`TableNode::header_end`] for row 0). Always `0` when cell
    /// collection is disabled (e.g. [`super::root_table_rows`]).
    pub(crate) cell_end: usize,
}

/// Boxed payload for [`NodeKind::Table`] keeping all header and body-row cells in one
/// contiguous allocation and keeping [`NodeKind`] sized to [`NodeKind::CodeBlock`].
pub(crate) struct TableNode {
    pub(crate) alignments: Vec<Alignment>,
    pub(crate) header_range: Range<usize>,
    /// Exclusive end index of header cells in [`Self::cells`] (`0` when cell collection
    /// is disabled).
    pub(crate) header_end: usize,
    pub(crate) cells: Vec<TableCellSlice>,
    pub(crate) rows: Vec<TableRow>,
}

/// One line inside an indented or fenced code block, preserving partial-tab virtual spaces.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CodeLine {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) nl_end: usize,
    pub(crate) virtual_spaces: u8,
}

pub(crate) struct Node<'a> {
    pub(crate) kind: NodeKind<'a>,
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) first_child: Option<NodeId>,
    pub(crate) last_child: Option<NodeId>,
    pub(crate) next_sibling: Option<NodeId>,
    pub(crate) last_line_blank: bool,
    /// For an open `Paragraph`, whether its most recently appended continuation line matched every
    /// enclosing container (`all_matched`, not lazy) with `< 4` leading indent columns, so it may
    /// serve as the header row when [`Options::TABLES_INTERRUPT_PARAGRAPH`] splits the paragraph.
    pub(crate) last_line_table_header: bool,
    pub(crate) refdef_state: refdef::RefDefState,
}

pub(crate) enum NodeKind<'a> {
    Document,
    BlockQuote,
    List {
        ordered: bool,
        start: u64,
        delimiter: u8,
        tight: bool,
    },
    Item {
        padding: usize,
    },
    FootnoteDef {
        label: &'a str,
    },
    Heading {
        level: HeadingLevel,
        lines: SpanLines,
    },
    Paragraph {
        lines: SpanLines,
    },
    CodeBlock {
        fenced: bool,
        fence_char: u8,
        fence_len: usize,
        fence_indent: usize,
        info: &'a str,
        lines: Vec<CodeLine>,
    },
    HtmlBlock {
        kind: u8,
        lines: SpanLines,
    },
    ThematicBreak,
    Table(Box<TableNode>),
    Removed,
}

/// `Copy` projection of an open node's kind for Phase 1 continuation matching without
/// holding a borrow on [`BlockParser::arena`].
#[derive(Clone, Copy)]
pub(super) enum OpenKind {
    BlockQuote,
    List,
    Item(usize),
    FootnoteDef,
    FencedCode { ch: u8, len: usize, indent: usize },
    IndentedCode,
    Html(u8),
    ParaOrTable,
    Other,
}

pub(super) struct BlockParser<'a> {
    pub(super) src: &'a str,
    pub(super) options: Options,
    pub(super) max_block_depth: usize,
    pub(super) collect_cells: bool,
    pub(super) arena: Vec<Node<'a>>,
    pub(super) open: Vec<NodeId>,
    pub(super) refdefs: ReferenceDefinitions<'a>,
    pub(super) footnotes: BTreeSet<String>,
}

impl<'a> BlockParser<'a> {
    pub(super) fn new(
        src: &'a str,
        options: Options,
        max_block_depth: usize,
        collect_cells: bool,
    ) -> Self {
        let root = Node {
            kind: NodeKind::Document,
            start: 0,
            end: src.len(),
            first_child: None,
            last_child: None,
            next_sibling: None,
            last_line_blank: false,
            last_line_table_header: false,
            refdef_state: refdef::RefDefState::Pending,
        };
        let mut arena = Vec::with_capacity(16);
        arena.push(root);
        Self {
            src,
            options,
            max_block_depth,
            collect_cells,
            arena,
            open: vec![0],
            refdefs: ReferenceDefinitions::default(),
            footnotes: BTreeSet::new(),
        }
    }

    pub(super) fn open_kind(&self, id: NodeId) -> OpenKind {
        match &self.arena[id].kind {
            NodeKind::BlockQuote => OpenKind::BlockQuote,
            NodeKind::List { .. } => OpenKind::List,
            NodeKind::Item { padding } => OpenKind::Item(*padding),
            NodeKind::FootnoteDef { .. } => OpenKind::FootnoteDef,
            NodeKind::CodeBlock {
                fenced: true,
                fence_char,
                fence_len,
                fence_indent,
                ..
            } => OpenKind::FencedCode {
                ch: *fence_char,
                len: *fence_len,
                indent: *fence_indent,
            },
            NodeKind::CodeBlock { fenced: false, .. } => OpenKind::IndentedCode,
            NodeKind::HtmlBlock { kind, .. } => OpenKind::Html(*kind),
            NodeKind::Paragraph { .. } | NodeKind::Table(_) => OpenKind::ParaOrTable,
            NodeKind::Document
            | NodeKind::Heading { .. }
            | NodeKind::ThematicBreak
            | NodeKind::Removed => OpenKind::Other,
        }
    }

    pub(super) fn container_depth(&self, upto: usize) -> usize {
        let mut depth = 0usize;
        for &id in &self.open[1..=upto] {
            if matches!(
                self.arena[id].kind,
                NodeKind::BlockQuote
                    | NodeKind::List { .. }
                    | NodeKind::Item { .. }
                    | NodeKind::FootnoteDef { .. }
            ) {
                depth += 1;
            }
        }
        depth
    }

    pub(super) fn add_child(
        &mut self,
        parent: NodeId,
        kind: NodeKind<'a>,
        start: usize,
        end: usize,
    ) -> NodeId {
        let id = self.arena.len();
        self.arena.push(Node {
            kind,
            start,
            end,
            first_child: None,
            last_child: None,
            next_sibling: None,
            last_line_blank: false,
            last_line_table_header: false,
            refdef_state: refdef::RefDefState::Pending,
        });
        if let Some(prev) = self.arena[parent].last_child {
            self.arena[prev].next_sibling = Some(id);
        } else {
            self.arena[parent].first_child = Some(id);
        }
        self.arena[parent].last_child = Some(id);
        id
    }

    pub(super) fn extend_open_ends(&mut self, end: usize) {
        for &id in &self.open {
            if end > self.arena[id].end {
                self.arena[id].end = end;
            }
        }
    }

    pub(super) fn clear_open_blank(&mut self) {
        for &id in &self.open {
            self.arena[id].last_line_blank = false;
        }
    }

    pub(super) fn mark_ancestors_blank(&mut self, upto_exclusive: usize) {
        for &anc in &self.open[1..upto_exclusive] {
            if !matches!(self.arena[anc].kind, NodeKind::BlockQuote) {
                self.arena[anc].last_line_blank = true;
            }
        }
    }

    pub(super) fn close_node(&mut self, id: NodeId) {
        let src = self.src;
        let bytes = src.as_bytes();
        let kind = mem::replace(&mut self.arena[id].kind, NodeKind::Removed);
        match kind {
            NodeKind::Paragraph { mut lines } => {
                refdef::extract_refdefs(
                    src,
                    &mut lines,
                    &mut self.refdefs,
                    &mut self.arena[id].refdef_state,
                    true,
                );
                if lines.is_empty() {
                    self.arena[id].kind = NodeKind::Removed;
                } else {
                    self.arena[id].start = lines[0].start;
                    self.arena[id].end = lines[lines.len() - 1].end;
                    self.arena[id].kind = NodeKind::Paragraph { lines };
                }
            }
            NodeKind::CodeBlock {
                fenced: false,
                fence_char,
                fence_len,
                fence_indent,
                info,
                mut lines,
            } => {
                while lines.last().is_some_and(|l| is_blank_slice(&bytes[l.start..l.end])) {
                    lines.pop();
                }
                if let Some(last) = lines.last() {
                    self.arena[id].end = last.nl_end;
                }
                self.arena[id].kind = NodeKind::CodeBlock {
                    fenced: false,
                    fence_char,
                    fence_len,
                    fence_indent,
                    info,
                    lines,
                };
            }
            NodeKind::List {
                ordered,
                start,
                delimiter,
                ..
            } => {
                let tight = compute_list_tight(&self.arena, id);
                self.arena[id].kind = NodeKind::List {
                    ordered,
                    start,
                    delimiter,
                    tight,
                };
            }
            other => {
                self.arena[id].kind = other;
            }
        }
        let child_end = self.arena[id].end;
        if let Some(&parent) = self.open.last() {
            if child_end > self.arena[parent].end {
                self.arena[parent].end = child_end;
            }
        }
    }

    pub(super) fn close_unmatched(&mut self, last_matched: usize, keep_list: bool) {
        while self.open.len() > last_matched + 1 {
            if let Some(id) = self.open.pop() {
                self.close_node(id);
            }
        }
        if !keep_list && self.open.len() > 1 {
            let top = self.open[self.open.len() - 1];
            if matches!(self.arena[top].kind, NodeKind::List { .. }) {
                self.open.pop();
                self.close_node(top);
            }
        }
    }

    pub(super) fn finish_all(&mut self) {
        while self.open.len() > 1 {
            if let Some(id) = self.open.pop() {
                self.close_node(id);
            }
        }
    }
}

/// Computes CommonMark §5.3 list tightness: a list is loose if any two of its items, or
/// any two direct block-level children inside an item, are separated by a blank line.
fn compute_list_tight(arena: &[Node<'_>], list_id: NodeId) -> bool {
    let mut item_opt = arena[list_id].first_child;
    while let Some(item_id) = item_opt {
        if arena[item_id].next_sibling.is_some() && ends_with_blank_line(arena, item_id) {
            return false;
        }
        let mut sub_opt = arena[item_id].first_child;
        let mut seen_live = false;
        let mut blank_after_live = false;
        while let Some(sub_id) = sub_opt {
            if matches!(arena[sub_id].kind, NodeKind::Removed) {
                if seen_live && arena[sub_id].last_line_blank {
                    blank_after_live = true;
                }
            } else {
                if seen_live && blank_after_live {
                    return false;
                }
                seen_live = true;
                blank_after_live = ends_with_blank_line(arena, sub_id);
            }
            sub_opt = arena[sub_id].next_sibling;
        }
        item_opt = arena[item_id].next_sibling;
    }
    true
}

/// Returns the last non-removed direct child of `parent`, along with whether any removed
/// sibling after that child ended with a blank line.
fn last_live_child(arena: &[Node<'_>], parent: NodeId) -> (Option<NodeId>, bool) {
    let Some(last) = arena[parent].last_child else {
        return (None, false);
    };
    if !matches!(arena[last].kind, NodeKind::Removed) {
        return (Some(last), false);
    }
    let mut live = None;
    let mut blank_after = false;
    let mut child = arena[parent].first_child;
    while let Some(id) = child {
        if matches!(arena[id].kind, NodeKind::Removed) {
            if live.is_some() && arena[id].last_line_blank {
                blank_after = true;
            }
        } else {
            live = Some(id);
            blank_after = false;
        }
        child = arena[id].next_sibling;
    }
    (live, blank_after)
}

fn ends_with_blank_line(arena: &[Node<'_>], mut cur: NodeId) -> bool {
    loop {
        if arena[cur].last_line_blank {
            return true;
        }
        match arena[cur].kind {
            NodeKind::List { .. } | NodeKind::Item { .. } => {
                let (last, blank_after) = last_live_child(arena, cur);
                if blank_after {
                    return true;
                }
                if let Some(last) = last {
                    cur = last;
                } else {
                    return false;
                }
            }
            _ => return false,
        }
    }
}
