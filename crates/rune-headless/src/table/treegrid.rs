use rune::{Direction, Key, KeyEvent};

/// Hierarchy metadata for one visible row in a nested table (`role="treegrid"`).
///
/// `depth` is 0-based and maps to 1-based ARIA `aria-level` (`depth + 1`). `expanded` is
/// `Some(true)` for an open branch, `Some(false)` for a closed branch, and `None` for a leaf row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TableRowNesting {
    depth: u32,
    expanded: Option<bool>,
    span_columns: bool,
    parent: Option<usize>,
}

impl TableRowNesting {
    /// Hierarchy metadata for a row at 0-based `depth` (`expanded`: `Some(open)` for a branch,
    /// `None` for a leaf).
    pub const fn new(depth: u32, expanded: Option<bool>) -> Self {
        Self { depth, expanded, span_columns: false, parent: None }
    }

    /// A leaf row at 0-based `depth` (no disclosure chevron and no `aria-expanded` state).
    pub const fn leaf(depth: u32) -> Self {
        Self::new(depth, None)
    }

    /// A collapsible branch (group) row at 0-based `depth`.
    pub const fn branch(depth: u32, expanded: bool) -> Self {
        Self::new(depth, Some(expanded))
    }

    /// Marks this row as spanning all visible columns (`aria-colspan`).
    pub const fn span_columns(mut self, span: bool) -> Self {
        self.span_columns = span;
        self
    }

    /// Explicitly identifies this row's visible parent row index for collapse/parent navigation,
    /// overriding the default backwards scan for the nearest preceding row with smaller depth.
    pub const fn parent(mut self, row: usize) -> Self {
        self.parent = Some(row);
        self
    }

    /// 0-based nesting depth (`0` for top-level rows; exposed as 1-based `aria-level`).
    pub const fn depth(self) -> u32 {
        self.depth
    }

    /// `Some(true)` for an open branch, `Some(false)` for a closed branch, or `None` for a leaf.
    pub const fn expanded(self) -> Option<bool> {
        self.expanded
    }

    /// Whether this row is a collapsible branch (`expanded().is_some()`).
    pub const fn is_branch(self) -> bool {
        self.expanded.is_some()
    }

    /// Whether this row spans all visible columns.
    pub const fn is_spanned(self) -> bool {
        self.span_columns
    }

    /// Explicit visible parent row index set via [`Self::parent`], if any.
    pub const fn parent_row(self) -> Option<usize> {
        self.parent
    }
}

/// Finds the first visible child row immediately following `parent`, if any.
pub fn first_child_row(
    parent: usize,
    parent_depth: u32,
    len: usize,
    nesting_at: impl Fn(usize) -> TableRowNesting,
) -> Option<usize> {
    if parent >= len {
        return None;
    }
    let next = parent.checked_add(1)?;
    if next >= len {
        return None;
    }
    let child = nesting_at(next);
    let is_child = match child.parent_row() {
        Some(p) => p == parent,
        None => child.depth() > parent_depth,
    };
    is_child.then_some(next)
}

/// Finds the visible parent row of `cur_idx`, respecting an explicit [`TableRowNesting::parent_row`]
/// override or scanning backward for the nearest preceding row with smaller depth.
pub fn parent_row_of(
    cur_idx: usize,
    cur: TableRowNesting,
    len: usize,
    nesting_at: impl Fn(usize) -> TableRowNesting,
) -> Option<usize> {
    if cur_idx >= len {
        return None;
    }
    if let Some(p) = cur.parent_row() {
        return (p < len && p != cur_idx).then_some(p);
    }
    if cur.depth() == 0 {
        return None;
    }
    (0..cur_idx).rev().find(|&j| nesting_at(j).depth() < cur.depth())
}

/// Action decoded for horizontal arrow keys inside a treegrid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeGridKeyAction {
    Ignored,
    Consume,
    Toggle { row: usize, open: bool },
    Move { target: usize },
}

/// Decodes `Left` / `Right` (RTL-aware) inside a `treegrid`: expand closed branch, move to first
/// child of open branch, collapse open branch, or move to parent row.
pub fn decide_treegrid_key(
    ev: &KeyEvent,
    dir: Direction,
    key_repeat: bool,
    cursor_row: usize,
    len: usize,
    nesting_at: impl Fn(usize) -> TableRowNesting,
) -> TreeGridKeyAction {
    if !matches!(ev.key, Key::Left | Key::Right)
        || ev.mods.shift
        || ev.mods.cmd
        || ev.mods.alt
        || ev.mods.ctrl
        || cursor_row >= len
    {
        return TreeGridKeyAction::Ignored;
    }
    let expand_key = match dir {
        Direction::Rtl => ev.key == Key::Left,
        Direction::Ltr | Direction::Auto => ev.key == Key::Right,
    };
    let cur = nesting_at(cursor_row);
    if expand_key {
        match cur.expanded() {
            Some(false) if key_repeat => TreeGridKeyAction::Consume,
            Some(false) => TreeGridKeyAction::Toggle { row: cursor_row, open: true },
            Some(true) => match first_child_row(cursor_row, cur.depth(), len, nesting_at) {
                Some(target) => TreeGridKeyAction::Move { target },
                None => TreeGridKeyAction::Ignored,
            },
            None => TreeGridKeyAction::Ignored,
        }
    } else if cur.expanded() == Some(true) {
        if key_repeat {
            TreeGridKeyAction::Consume
        } else {
            TreeGridKeyAction::Toggle { row: cursor_row, open: false }
        }
    } else {
        match parent_row_of(cursor_row, cur, len, nesting_at) {
            Some(target) => TreeGridKeyAction::Move { target },
            None => TreeGridKeyAction::Ignored,
        }
    }
}
