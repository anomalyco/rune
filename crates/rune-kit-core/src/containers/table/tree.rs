//! Collapsible nested rows (`role("treegrid")`), disclosure chevrons, and tree keyboard
//! navigation for [`Table`](super::Table).

use std::f32::consts::FRAC_PI_2;
use std::rc::Rc;

use rune::{Anim, Color, Cursor, El, Icon, KeyEvent, Spring, Tx, el, icon};
use rune_headless::table::{TreeGridKeyAction, decide_treegrid_key};

pub use rune_headless::table::TableRowNesting;

use super::view::{GetFn, GetMutFn, LenFn, RowActFn, RowIdFn, Table};
use super::TableColumn;
use crate::Kit;

/// Default horizontal indentation added per nesting level (matches [`crate::TreeStyle::from_kit`]).
pub(super) const DEFAULT_TREE_INDENT: f32 = 14.0;
/// Square hit box size for the disclosure chevron lane (matches [`crate::TreeItem`]).
const CHEVRON_SIZE: f32 = 16.0;
/// Disclosure chevron glyph size (matches the table header sort chevron).
const CHEVRON_ICON: f32 = 14.0;
/// Space between the disclosure chevron lane and the tree column's cell content.
const TREE_GAP: f32 = 4.0;
/// Fixed horizontal width added to the tree column for the disclosure chevron lane plus gap.
pub(super) const TREE_CHROME_BASE: f32 = CHEVRON_SIZE + TREE_GAP;

pub(super) type NestingFn<S> = Rc<dyn Fn(&S, usize) -> TableRowNesting>;
pub(super) type ToggleFn<S> = Rc<dyn Fn(&mut S, &str, bool, &mut Tx)>;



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

/// Resolves the visible column index that hosts tree indentation and the disclosure chevron.
pub(super) fn resolve_tree_column_index(
    cols: &[TableColumn],
    tree_column: Option<&str>,
) -> usize {
    tree_column
        .and_then(|id| cols.iter().position(|c| c.id == id))
        .unwrap_or(0)
}

/// Resolves theme tokens and the visible column index holding the tree disclosure chrome.
pub(super) fn resolve_tree_visuals(
    k: &Kit,
    cols: &[TableColumn],
    tree_column: Option<&str>,
    indent: f32,
) -> TreeVisuals {
    let column_index = resolve_tree_column_index(cols, tree_column);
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
    get_mut: Option<GetMutFn<S>>,
    len: LenFn<S>,
    row_id: RowIdFn<S>,
    nesting: NestingFn<S>,
    on_toggle: Option<ToggleFn<S>>,
) -> El {
    chevron.on_press(move |s: &mut S, tx: &mut Tx| {
        if get_mut.as_ref().is_some_and(|gm| gm(s).is_none()) {
            return;
        }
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
    pub(super) table_key: String,
    pub(super) nesting: NestingFn<S>,
    pub(super) on_select: Option<RowActFn<S>>,
    pub(super) on_toggle: Option<ToggleFn<S>>,
}

/// Handles `Left` / `Right` tree navigation on a nested table, returning `false` so callers can
/// fall back to sideways scrolling when the key has no tree action on the current cursor row.
pub(super) fn handle_tree_key<S: 'static>(
    s: &mut S,
    ev: &KeyEvent,
    h: &TreeKeyCtx<S>,
    tx: &mut Tx,
) -> bool {
    if (h.get_mut)(s).is_none() || (h.get)(s).is_none() {
        return false;
    }
    let n = (h.len)(s);
    if n == 0 {
        return false;
    }
    let s_ref: &S = &*s;
    let Some(cursor) = (h.get)(s_ref).and_then(|st| st.cursor_row(n, &|j| (h.row_id)(s_ref, j))) else {
        return false;
    };
    match decide_treegrid_key(ev, tx.key_direction(), tx.key_repeat(), cursor, n, |j| (h.nesting)(s, j)) {
        TreeGridKeyAction::Ignored => false,
        TreeGridKeyAction::Consume => {
            tx.live_only();
            true
        }
        TreeGridKeyAction::Toggle { row, open } => {
            if (h.get_mut)(s).is_none() || (h.get)(s).is_none() {
                return false;
            }
            if let Some(f) = &h.on_toggle {
                let id = (h.row_id)(s, row).into_owned();
                f(s, &id, open, tx);
            } else {
                tx.live_only();
            }
            true
        }
        TreeGridKeyAction::Move { target } => {
            if (h.get_mut)(s).is_none() {
                return false;
            }
            let id = (h.row_id)(s, target).into_owned();
            let Some(st) = (h.get_mut)(s) else {
                return false;
            };
            st.move_cursor_to(target, id.clone(), &h.table_key, tx);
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
    /// # extern crate rune_kit_core as rune_kit;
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
