//! Collapsible nested rows (`role("treegrid")`), disclosure chevrons, and tree keyboard
//! navigation for [`Table`](super::Table).

use std::f32::consts::FRAC_PI_2;
use std::rc::Rc;

use rune::{Anim, Color, Cursor, Direction, El, Icon, Key, KeyEvent, Spring, Tx, el, icon};

use super::view::{GetFn, GetMutFn, LenFn, RowActFn, RowIdFn, Table};
use super::{TableColumn, TableState};
use crate::Kit;

/// Default horizontal indentation added per nesting level (matches [`crate::TreeStyle::from_kit`]).
pub(super) const DEFAULT_TREE_INDENT: f32 = 14.0;
/// Square hit box size for the disclosure chevron lane (matches [`crate::TreeItem`]).
const CHEVRON_SIZE: f32 = 16.0;
/// Disclosure chevron glyph size (matches the table header sort chevron).
const CHEVRON_ICON: f32 = 14.0;
/// Space between the disclosure chevron lane and the tree column's cell content.
const TREE_GAP: f32 = 4.0;

pub(super) type NestingFn<S> = Rc<dyn Fn(&S, usize) -> TableRowNesting>;
pub(super) type ToggleFn<S> = Rc<dyn Fn(&mut S, &str, bool, &mut Tx)>;

/// Hierarchy metadata for one visible row in a nested [`Table`] (`role("treegrid")`).
///
/// Return this from [`Table::row_nesting`] to turn a flat grid into a collapsible treegrid.
/// `depth` is 0-based (matching [`crate::TreeRow::depth`]) and maps to 1-based ARIA
/// `aria-level` (`depth + 1`). `expanded` is `Some(true)` for an open branch, `Some(false)` for a
/// closed branch, and `None` for a leaf row.
///
/// ```
/// use rune_kit::TableRowNesting;
///
/// let group = TableRowNesting::branch(0, true);
/// assert_eq!(group.depth(), 0);
/// assert_eq!(group.expanded(), Some(true));
/// assert!(group.is_branch());
/// assert!(!group.is_spanned());
///
/// let leaf = TableRowNesting::leaf(1).parent(0);
/// assert_eq!(leaf.depth(), 1);
/// assert_eq!(leaf.expanded(), None);
/// assert!(!leaf.is_branch());
/// assert_eq!(leaf.parent_row(), Some(0));
/// ```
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

    /// A collapsible branch (group) row at 0-based `depth` (`expanded`: whether its children are
    /// currently shown).
    pub const fn branch(depth: u32, expanded: bool) -> Self {
        Self::new(depth, Some(expanded))
    }

    /// Render this row as a single full-width `gridcell` carrying
    /// [`El::column_span`](rune::El::column_span) across all visible columns, populated from the
    /// tree column's [`Cell`](super::Cell) after its indent and disclosure chevron.
    ///
    /// Off by default so group rows keep normal per-column cells for column-aligned totals.
    pub const fn span_columns(mut self, span: bool) -> Self {
        self.span_columns = span;
        self
    }

    /// Explicitly identify this row's visible parent row index for `Left` (or `Right` in RTL)
    /// navigation, overriding the default backwards scan for the nearest preceding row with a
    /// smaller depth.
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

    /// Whether this row spans all visible columns via [`El::column_span`](rune::El::column_span).
    pub const fn is_spanned(self) -> bool {
        self.span_columns
    }

    /// Explicit visible parent row index set via [`Self::parent`], if any.
    pub const fn parent_row(self) -> Option<usize> {
        self.parent
    }
}

/// Resolved tree presentation tokens shared across mounted rows in a single table build.
#[derive(Clone, Copy)]
pub(super) struct TreeVisuals {
    /// Index into the visible columns list that hosts indentation and the disclosure chevron.
    pub(super) column_index: usize,
    pub(super) indent: f32,
    pub(super) chevron: &'static Icon,
    pub(super) chevron_color: Color,
    pub(super) chevron_hover: Color,
    pub(super) chevron_radius: f32,
    pub(super) control_motion: Spring,
    pub(super) hover_motion: Option<(Anim, Anim)>,
}

/// Per-row nesting metadata and chevron toggle binder passed to row rendering.
pub(super) struct RowTreeBind<'a> {
    pub(super) nesting: TableRowNesting,
    pub(super) bind_toggle: &'a dyn Fn(El) -> El,
}

/// Resolves theme tokens and the visible column index holding the tree disclosure chrome.
pub(super) fn resolve_tree_visuals(
    k: &Kit,
    cols: &[TableColumn],
    tree_column: Option<&str>,
    indent: f32,
) -> TreeVisuals {
    let column_index = tree_column
        .and_then(|id| cols.iter().position(|c| c.id == id))
        .unwrap_or(0);
    TreeVisuals {
        column_index,
        indent,
        chevron: k.glyph.chevron_down,
        chevron_color: k.c.icon_muted,
        chevron_hover: k.c.hover,
        chevron_radius: k.radius.sm,
        control_motion: k.motion.control,
        hover_motion: k.motion.hover,
    }
}

/// Appends the row's leading indent spacer, disclosure chevron (or inert spacer on leaves), and
/// trailing gap inside a `gridcell` `row()` before the cell's own content.
///
/// Using flex children instead of physical left padding lets `Direction::Rtl` mirror indentation
/// to the right edge automatically alongside [`El::mirror_in_rtl`] on the chevron glyph.
pub(super) fn prepend_tree_chrome(
    mut cell: El,
    nest: TableRowNesting,
    tv: &TreeVisuals,
    bind_toggle: &dyn Fn(El) -> El,
) -> El {
    let indent_w = nest.depth() as f32 * tv.indent;
    if indent_w > 0.0 {
        cell = cell.child(el().key("indent").w(indent_w).min_w(indent_w).h(0.0).a11y_hidden());
    }
    let mut chevron = el()
        .key("chevron")
        .size(CHEVRON_SIZE, CHEVRON_SIZE)
        .min_w(CHEVRON_SIZE)
        .center()
        .a11y_hidden();
    if let Some(open) = nest.expanded() {
        let glyph = icon(tv.chevron, CHEVRON_ICON)
            .key("glyph")
            .color(tv.chevron_color)
            .icon_rotation(if open { 0.0 } else { -FRAC_PI_2 })
            // A closed branch's chevron points along the line: left, right to left.
            .mirror_in_rtl()
            .motion(tv.control_motion);
        chevron = chevron
            .radius(tv.chevron_radius)
            .cursor(Cursor::Pointer)
            .hover(tv.chevron_hover)
            .focusable(false)
            .preserve_focus_on_press(true)
            .child(glyph);
        if let Some((enter, exit)) = tv.hover_motion {
            chevron = chevron.token_hover_motion(enter, exit);
        }
        chevron = bind_toggle(chevron);
    }
    cell.child(chevron)
        .child(el().key("tree-gap").w(TREE_GAP).min_w(TREE_GAP).h(0.0).a11y_hidden())
}

/// Attaches the isolated disclosure-chevron press handler so clicking or double-clicking a branch
/// chevron toggles only `on_toggle` without firing row selection (`on_select`) or activation
/// (`on_open`).
pub(super) fn bind_chevron_toggle<S: 'static>(
    chevron: El,
    i: usize,
    len: LenFn<S>,
    row_id: RowIdFn<S>,
    nesting: NestingFn<S>,
    on_toggle: Option<ToggleFn<S>>,
) -> El {
    chevron.on_press_tx(move |s: &mut S, tx: &mut Tx| {
        if i >= len(s) {
            tx.live_only();
            return;
        }
        let Some(open) = nesting(s, i).expanded() else {
            tx.live_only();
            return;
        };
        if let Some(f) = &on_toggle {
            let id = row_id(s, i).into_owned();
            f(s, &id, !open, tx);
        } else {
            tx.live_only();
        }
    })
}

/// Handler bundle captured by the root key listener when [`Table::row_nesting`] is active.
pub(super) struct TreeKeyCtx<S> {
    pub(super) get: GetFn<S>,
    pub(super) get_mut: GetMutFn<S>,
    pub(super) len: LenFn<S>,
    pub(super) row_id: RowIdFn<S>,
    pub(super) nesting: NestingFn<S>,
    pub(super) on_select: Option<RowActFn<S>>,
    pub(super) on_toggle: Option<ToggleFn<S>>,
}

#[derive(Debug, PartialEq, Eq)]
enum TreeKeyAction {
    Ignored,
    Consume,
    Toggle { id: String, open: bool },
    Move { target: usize, id: String },
}

fn first_child<S>(
    s: &S,
    parent: usize,
    parent_depth: u32,
    len: usize,
    nesting: &NestingFn<S>,
) -> Option<usize> {
    let next = parent + 1;
    if next >= len {
        return None;
    }
    let child = nesting(s, next);
    let is_child = match child.parent_row() {
        Some(p) => p == parent,
        None => child.depth() > parent_depth,
    };
    is_child.then_some(next)
}

fn find_parent<S>(
    s: &S,
    cur_idx: usize,
    cur: TableRowNesting,
    len: usize,
    nesting: &NestingFn<S>,
) -> Option<usize> {
    if let Some(p) = cur.parent_row() {
        return (p < len && p != cur_idx).then_some(p);
    }
    if cur.depth() == 0 {
        return None;
    }
    (0..cur_idx).rev().find(|&j| nesting(s, j).depth() < cur.depth())
}

fn decide_tree_key<S>(
    s: &S,
    ev: &KeyEvent,
    st: &TableState,
    len: usize,
    row_id: &RowIdFn<S>,
    nesting: &NestingFn<S>,
    tx: &Tx,
) -> TreeKeyAction {
    if !matches!(ev.key, Key::Left | Key::Right)
        || ev.mods.shift
        || ev.mods.cmd
        || ev.mods.alt
        || ev.mods.ctrl
    {
        return TreeKeyAction::Ignored;
    }
    let Some(r) = st.cursor_row(len, &|j| row_id(s, j)) else {
        return TreeKeyAction::Ignored;
    };
    let expand_key = match tx.key_direction() {
        Direction::Rtl => ev.key == Key::Left,
        Direction::Ltr | Direction::Auto => ev.key == Key::Right,
    };
    let cur = nesting(s, r);
    if expand_key {
        match cur.expanded() {
            Some(false) if tx.key_repeat() => TreeKeyAction::Consume,
            Some(false) => TreeKeyAction::Toggle { id: row_id(s, r).into_owned(), open: true },
            Some(true) => match first_child(s, r, cur.depth(), len, nesting) {
                Some(target) => TreeKeyAction::Move { target, id: row_id(s, target).into_owned() },
                None => TreeKeyAction::Ignored,
            },
            None => TreeKeyAction::Ignored,
        }
    } else if cur.expanded() == Some(true) {
        if tx.key_repeat() {
            TreeKeyAction::Consume
        } else {
            TreeKeyAction::Toggle { id: row_id(s, r).into_owned(), open: false }
        }
    } else {
        match find_parent(s, r, cur, len, nesting) {
            Some(target) => TreeKeyAction::Move { target, id: row_id(s, target).into_owned() },
            None => TreeKeyAction::Ignored,
        }
    }
}

/// Handles `Left` / `Right` tree navigation on a nested table, returning `false` so callers can
/// fall back to sideways scrolling when the key has no tree action on the current cursor row.
pub(super) fn handle_tree_key<S: 'static>(
    s: &mut S,
    ev: &KeyEvent,
    h: &TreeKeyCtx<S>,
    tx: &mut Tx,
) -> bool {
    let n = (h.len)(s);
    if n == 0 {
        return false;
    }
    match decide_tree_key(s, ev, (h.get)(s), n, &h.row_id, &h.nesting, tx) {
        TreeKeyAction::Ignored => false,
        TreeKeyAction::Consume => {
            tx.live_only();
            true
        }
        TreeKeyAction::Toggle { id, open } => {
            if let Some(f) = &h.on_toggle {
                f(s, &id, open, tx);
            } else {
                tx.live_only();
            }
            true
        }
        TreeKeyAction::Move { target, id } => {
            (h.get_mut)(s).move_cursor_to(target, id.clone(), tx);
            if let Some(f) = &h.on_select {
                f(s, &id, tx);
            }
            true
        }
    }
}

impl<S: 'static> Table<S> {
    /// Enables collapsible nested rows (`role("treegrid")`), computing each mounted row's
    /// 0-based depth, optional branch open state, and optional full-width column span on demand.
    ///
    /// With nesting enabled:
    /// - The table root reports `role("treegrid")`, each row carries 1-based `level(depth + 1)`,
    ///   and branch rows carry `expanded(open)` (omitted on leaves).
    /// - The first visible column (or the one named by [`Self::tree_column`]) renders indentation
    ///   and a clickable disclosure chevron whose press fires [`Self::on_toggle`] without taking
    ///   over row selection (`on_select`) or activation (`on_open`).
    /// - `Right` (or `Left` in RTL) expands a closed branch or moves to its first visible child;
    ///   `Left` (or `Right` in RTL) collapses an open branch or jumps to its parent row,
    ///   including from a leaf. Otherwise both fall back to [`Self::scroll_wide`] sideways scroll.
    ///
    /// When unset, the table stays a flat `role("grid")` with existing `Left` / `Right` sideways
    /// scrolling unchanged.
    ///
    /// ```
    /// use std::borrow::Cow;
    /// use rune_kit::{Cell, Kit, Table, TableColumn, TableRowNesting, TableState};
    ///
    /// struct Row { id: String, name: String, depth: u32, open: Option<bool> }
    /// struct App { rows: Vec<Row>, table: TableState }
    /// let app = App {
    ///     rows: vec![
    ///         Row { id: "g0".into(), name: "Cluster".into(), depth: 0, open: Some(true) },
    ///         Row { id: "vm0".into(), name: "web-1".into(), depth: 1, open: None },
    ///     ],
    ///     table: TableState::new(),
    /// };
    /// let k = Kit::neutral(true);
    /// let _el = Table::new(|s: &App| &s.table, |s: &mut App| &mut s.table, |s: &App| s.rows.len(), |s: &App, i| Cow::Borrowed(s.rows[i].id.as_str()))
    ///     .column(TableColumn::new("name", "Name").flex(1.0))
    ///     .cell(|s: &App, i, _| Cell::text(&s.rows[i].name))
    ///     .row_nesting(|s: &App, i| TableRowNesting::new(s.rows[i].depth, s.rows[i].open))
    ///     .on_toggle(|_s: &mut App, _id, _open, _| {})
    ///     .build(&app, &k);
    /// ```
    pub fn row_nesting(mut self, f: impl Fn(&S, usize) -> TableRowNesting + 'static) -> Self {
        self.handlers.row_nesting = Some(Rc::new(f));
        self
    }

    /// Which column renders row indentation and the disclosure chevron when
    /// [`Self::row_nesting`] is active (by column id). Defaults to the first visible column; if
    /// the named column is hidden or unknown, falls back to the first visible column.
    pub fn tree_column(mut self, column: impl Into<String>) -> Self {
        self.core.tree_column = Some(column.into());
        self
    }

    /// Horizontal indentation in points added per nesting level when [`Self::row_nesting`] is
    /// active (default `14.0`, matching [`crate::TreeStyle::from_kit`]). Negative values clamp to
    /// `0.0`; non-finite values are ignored.
    pub fn tree_indent(mut self, indent: f32) -> Self {
        if indent.is_finite() {
            self.core.tree_indent = indent.max(0.0);
        }
        self
    }

    /// A branch row's disclosure chevron was clicked, or `Right` / `Left` (mirrored in RTL)
    /// requested expanding (`open == true`) or collapsing (`open == false`) it.
    ///
    /// Only invoked when [`Self::row_nesting`] is set; the app owns the rows and updates its
    /// expanded state and visible row list in response.
    pub fn on_toggle(mut self, f: impl Fn(&mut S, &str, bool, &mut Tx) + 'static) -> Self {
        self.handlers.on_toggle = Some(Rc::new(f));
        self
    }
}
