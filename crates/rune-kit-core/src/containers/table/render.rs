//! Header and body row rendering for [`Table`](super::Table).

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use rune::{Align, BoolHandler, Color, Cursor, El, el, icon, row, text};

use super::fit::FitTarget;
use super::resize::KEYBOARD_RESIZE_STEP;
use super::tree::{self, RowTreeBind, TreeVisuals};
use super::view::{Layout, RowSpec, Table, TableBind};
use super::window::{self, ColumnItem, ColumnPlan};
use super::{Cell, CellContent, ColumnResizeMode, SortDir, TableColumn, TableState, TableStyle, Width};
use crate::{FocusRingMetrics, Kit};

pub(super) type HeaderCellFn<S> = Rc<dyn Fn(&S, &str, &Kit) -> Option<El>>;
pub(super) type RowHeightFn<S> = Rc<dyn Fn(&S, usize) -> Option<f32>>;

/// Pre-built focus-within handlers shared across mounted rows while column windowing is active.
#[derive(Default)]
pub(super) struct RowFocus {
    pub(super) items: Vec<Option<BoolHandler>>,
    pub(super) spanned: Option<BoolHandler>,
}

/// Resolved vertical sizing applied to a single mounted body row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum RowHeight {
    /// Fixed height in points (`.h(h)` on the row, `.h_full()` on cells).
    Fixed(f32),
    /// Content-measured height with a minimum floor (`.min_h(min)` on the row; cells stretch to
    /// the tallest sibling so opaque frozen-column fills cover the full row height).
    Auto { min: f32 },
}

/// Computes the vertical sizing mode for a body row from an optional per-row height override
/// (`None` when no `virtual_row_heights` callback is attached, `Some(None)` when it returned
/// `None`, `Some(Some(h))` when it returned a height), `auto_row_height`, and `style.row_height`.
pub(super) fn resolve_row_height(
    override_height: Option<Option<f32>>,
    auto_row_height: bool,
    default_row_height: f32,
) -> RowHeight {
    match override_height {
        None if auto_row_height => RowHeight::Auto { min: default_row_height },
        None => RowHeight::Fixed(default_row_height),
        Some(h) => match h.filter(|v| v.is_finite()).map(|v| v.max(0.0)) {
            Some(px) if !auto_row_height => RowHeight::Fixed(px),
            Some(px) => RowHeight::Auto { min: px },
            None => RowHeight::Auto { min: default_row_height },
        },
    }
}

/// Builds a lazy per-column custom header resolver giving `header_el` precedence over
/// `header_cell`, invoked only for mounted columns.
pub(super) fn resolve_header_fn<'a, S>(
    header_els: &'a mut HashMap<String, El>,
    header_cell: Option<&'a HeaderCellFn<S>>,
    s: &'a S,
    k: &'a Kit,
) -> impl FnMut(&str) -> Option<El> + 'a {
    move |col_id| header_els.remove(col_id).or_else(|| header_cell.and_then(|f| f(s, col_id, k)))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_row_el(
    st: Option<&TableState>,
    id: &str,
    i: usize,
    row_height: RowHeight,
    spec: &RowSpec,
    cell: &dyn Fn(&str) -> Cell,
    focus: &RowFocus,
    row_tree: Option<RowTreeBind<'_>>,
) -> El {
    let style = &spec.style;
    let selected = spec.interactive_grid && st.is_some_and(|s| s.is_selected(id));
    let mut r = rune_headless::table::aria_row(
        row().key(id),
        spec.interactive_grid.then_some(selected),
        Some(i + 2),
        row_tree.as_ref().map(|rt| rt.nesting),
    )
    .w_full();
    let stretch_cells = match row_height {
        RowHeight::Fixed(h) => {
            r = r.h(h).center_y();
            false
        }
        RowHeight::Auto { min } => {
            r = r.min_h(min);
            true
        }
    };
    let frozen_fill = if selected {
        r = r.fill(style.selected);
        window::opaque_over(spec.bg, style.selected)
    } else if spec.zebra && i % 2 == 1 {
        r = r.fill(style.stripe).hover(style.stripe.mix(style.selected, 0.5));
        if let Some((enter, exit)) = spec.hover_motion {
            r = r.token_hover_motion(enter, exit);
        }
        window::opaque_over(spec.bg, style.stripe)
    } else {
        r = r.hover(style.stripe.mix(style.selected, 0.5));
        if let Some((enter, exit)) = spec.hover_motion {
            r = r.token_hover_motion(enter, exit);
        }
        Color { a: 1.0, ..spec.bg }
    };
    if spec.interactive_grid && spec.cursor_outline && st.is_some_and(|s| s.multi && s.cursor.as_deref() == Some(id)) {
        r = r.outline(1.0, -1.0, spec.focus);
    }
    if let (Some(rt), Some(tv)) = (&row_tree, &spec.tree)
        && rt.nesting.is_spanned()
    {
        if let Some(c) = spec.cols.get(tv.column_index) {
            let mut el = spanned_cell_el(c, cell(&c.id), stretch_cells, spec, tv, rt)
                .key(c.id.as_str())
                .column_span(spec.cols.len())
                .column_index(1);
            if let Some(h) = focus.spanned.as_ref() {
                el = el.on_focus_within_change_handler(h.clone());
            }
            r = r.child(el);
        }
        return r;
    }
    r.reserve_children_pooled(spec.plan.items.len());
    for (item_idx, item) in spec.plan.items.iter().enumerate() {
        match *item {
            ColumnItem::Spacer { spacer_index, width } => {
                r.push_child(window::spacer_el(spacer_index, width));
            }
            ColumnItem::Col { index: j, frozen, .. } => {
                let c = &spec.cols[j];
                let col_tree = row_tree.as_ref().filter(|_| spec.tree.is_some_and(|tv| tv.column_index == j));
                let mut el = cell_el(c, spec.sizes[j], cell(&c.id), stretch_cells, spec, col_tree)
                    .key(c.id.as_str())
                    .column_index(j + 1);
                if let Some(pin) = frozen {
                    el = window::apply_frozen(el, pin, frozen_fill, style.rule);
                }
                if let Some(h) = focus.items.get(item_idx).and_then(Option::as_ref) {
                    el = el.on_focus_within_change_handler(h.clone());
                }
                r.push_child(el);
            }
        }
    }
    r
}

/// Sizes a header or body cell to its column.
fn sized(e: El, c: &TableColumn, w: Width) -> El {
    c.apply_width(e, w)
}

/// Aligns a cell container horizontally according to its column's [`Align`]. Shared between
/// [`Table`] and [`crate::EditableGrid`].
pub(crate) fn justify_cell(e: El, a: Align) -> El {
    match a {
        Align::Start => e,
        Align::Center => e.justify_center(),
        Align::End => e.justify_end(),
    }
}

/// Builds a truncated, tooltip-enabled display element for a [`Cell`] shared by [`Table`] and
/// [`crate::EditableGrid`]. Passes `&str` to [`text`] before moving `String` into
/// `help_when_truncated`, keeping short cell strings inline with zero extra allocation.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_cell_content(
    align: Align,
    cell: Cell,
    font: rune::TextStyle,
    mono: rune::TextStyle,
    text_color: Color,
    muted_color: Color,
    selectable: bool,
    selection: Color,
) -> El {
    match cell.content {
        CellContent::Text(t) => {
            let color = cell.color.unwrap_or(if cell.muted { muted_color } else { text_color });
            let e = text(t.as_str())
                .font(if cell.mono { mono } else { font })
                .color(color)
                .align(align)
                .truncate()
                .shrink()
                .min_w(0.0)
                .help_when_truncated(t);
            if selectable { e.selectable(true).selection_color(selection) } else { e }
        }
        CellContent::El(e) => e,
    }
}

/// Compact `Copy` header-sort chevron tokens shared between [`Table`] and [`crate::EditableGrid`].
#[derive(Clone, Copy)]
pub(crate) struct HeaderSortTokens {
    pub(crate) chevron_up: &'static rune::Icon,
    pub(crate) chevron_down: &'static rune::Icon,
    pub(crate) chevron_size: f32,
    pub(crate) hover: Color,
}

impl HeaderSortTokens {
    pub(crate) fn from_kit(k: &Kit) -> Self {
        Self {
            chevron_up: k.glyph.chevron_up,
            chevron_down: k.glyph.chevron_down,
            chevron_size: k.text_size(14.0),
            hover: k.c.hover,
        }
    }
}

/// Builds the default title + optional sort-chevron header row shared between [`Table`] and
/// [`crate::EditableGrid`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_header_title(
    title: &str,
    font: rune::TextStyle,
    sorted: Option<SortDir>,
    active_color: Color,
    idle_color: Color,
    tokens: HeaderSortTokens,
    with_keys: bool,
    with_truncated_tooltip: bool,
) -> El {
    let mut label = text(title)
        .font(font)
        .color(if sorted.is_some() { active_color } else { idle_color })
        .truncate()
        .shrink()
        .min_w(0.0);
    if with_keys {
        label = label.key("title");
    }
    if with_truncated_tooltip {
        label = label.help_when_truncated(title);
    }
    let mut inner = row().gap(2.0).center_y().min_w(0.0).shrink().child(label).a11y_hidden();
    if with_keys {
        inner = inner.key("inner");
    }
    if let Some(d) = sorted {
        let glyph = if d == SortDir::Ascending { tokens.chevron_up } else { tokens.chevron_down };
        let mut chev = icon(glyph, tokens.chevron_size).color(active_color);
        if with_keys {
            chev = chev.key("sort");
        }
        inner = inner.child(chev);
    }
    inner
}

fn cell_inner(c: &TableColumn, cell: Cell, style: &TableStyle, selectable: bool, selection: Color) -> El {
    render_cell_content(c.align, cell, style.font, style.mono, style.text, style.muted, selectable, selection)
}

fn make_cell_box(c: &TableColumn, cell_label: Option<String>, interactive_grid: bool) -> El {
    if c.row_header {
        rune_headless::table::aria_row_header(row(), cell_label.unwrap_or_default(), None)
    } else {
        let mut b = rune_headless::table::aria_cell(row(), interactive_grid, None, None);
        if let Some(lbl) = cell_label {
            b = b.label(lbl);
        }
        b
    }
}

fn cell_el(c: &TableColumn, w: Width, mut cell: Cell, stretch: bool, spec: &RowSpec, row_tree: Option<&RowTreeBind<'_>>) -> El {
    let style = &spec.style;
    let cell_label = cell.label.take();
    let inner = cell_inner(c, cell, style, spec.selectable_cells, spec.selection);
    let mut cell_box = make_cell_box(c, cell_label, spec.interactive_grid);
    if !stretch {
        cell_box = cell_box.h_full();
    }
    let base = justify_cell(sized(cell_box.px(style.cell_pad).center_y().clip_soft(0.0), c, w), c.align);
    match (row_tree, &spec.tree) {
        (Some(rt), Some(tv)) => tree::prepend_tree_chrome(base, rt.nesting, tv, rt.bind_toggle).child(inner),
        _ => base.child(inner),
    }
}

fn spanned_cell_el(c: &TableColumn, mut cell: Cell, stretch: bool, spec: &RowSpec, tv: &TreeVisuals, rt: &RowTreeBind<'_>) -> El {
    let style = &spec.style;
    let cell_label = cell.label.take();
    let inner = cell_inner(c, cell, style, spec.selectable_cells, spec.selection);
    let mut cell_box = make_cell_box(c, cell_label, spec.interactive_grid).w_full();
    if !stretch {
        cell_box = cell_box.h_full();
    }
    let base = justify_cell(cell_box.px(style.cell_pad).center_y().clip_soft(0.0), c.align);
    tree::prepend_tree_chrome(base, rt.nesting, tv, rt.bind_toggle).child(inner)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn header_row(
    k: &Kit,
    state: &TableState,
    layout: &Layout,
    plan: &ColumnPlan,
    style: &TableStyle,
    resize_mode: ColumnResizeMode,
    keyboard_resize: bool,
    resize_handle_hit_slop: f32,
    bind: &dyn TableBind,
    tree: Option<&TreeVisuals>,
    rows_path: Option<&Rc<str>>,
    overscan: f32,
    custom_header: &mut dyn FnMut(&str) -> Option<El>,
) -> El {
    let (columns, sizes) = (&layout.columns, &layout.sizes);
    let (dragged, held) = (state.dragged_column_in(columns), state.holding_column());
    let sort_tokens = HeaderSortTokens::from_kit(k);
    let mut rule = el().key("rule").pin(Some(0.0), None, Some(0.0), Some(0.0)).h(1.0).fill(style.rule).a11y_hidden();
    if plan.frozen_active {
        rule = rule.paint_order(1);
    }
    let mut header_base = row().key("header");
    header_base.reserve_children_pooled(1 + plan.items.len());
    let mut h = bind.bind_header_row_layout(
        rune_headless::table::aria_row(header_base, None, Some(1), None)
            .w_full()
            .h(style.header_height)
            .child(rule),
    );
    let last = columns.len().saturating_sub(1);
    let header_bg = Color { a: 1.0, ..k.c.bg_base };
    for item in &plan.items {
        let &ColumnItem::Col { index: j, frozen, .. } = item else {
            if let &ColumnItem::Spacer { spacer_index, width } = item {
                h = h.child(window::spacer_el(spacer_index, width));
            }
            continue;
        };
        let c = &columns[j];
        let sorted = state.sort().filter(|(id, _)| *id == c.id).map(|(_, d)| d);
        let custom = custom_header(&c.id);
        let is_custom = custom.is_some();
        let inner = if let Some(content) = custom {
            let mut r =
                justify_cell(row().key("inner").gap(2.0).center_y().min_w(0.0).grow(1.0).shrink(), c.align).child(content);
            if let Some(d) = sorted
                && c.sortable
            {
                let glyph = if d == SortDir::Ascending { sort_tokens.chevron_up } else { sort_tokens.chevron_down };
                r = r.child(icon(glyph, sort_tokens.chevron_size).key("sort").color(style.text).a11y_hidden());
            }
            r
        } else {
            render_header_title(
                &c.title,
                style.header_font,
                sorted,
                style.text,
                style.header_text,
                sort_tokens,
                true,
                true,
            )
        };
        let mut cell = justify_cell(
            sized(
                rune_headless::table::aria_column_header(row(), c.accessible_label().to_owned(), sorted, Some(j + 1)).h_full().px(style.cell_pad).center_y(),
                c,
                sizes[j],
            ),
            c.align,
        )
        .key(c.id.as_str())
        .child(inner);
        cell = bind.bind_header_layout(cell, Rc::clone(columns), j, plan.windowing_active);
        if let Some(pin) = frozen {
            cell = window::apply_frozen(cell, pin, header_bg, style.rule);
        }
        if c.sortable && bind.can_mutate_state() {
            let hover = if frozen.is_some() { window::opaque_over(header_bg, sort_tokens.hover) } else { sort_tokens.hover };
            cell = bind.bind_header_sort(
                k.apply_hover_motion(cell.cursor(Cursor::Pointer).hover(hover)),
                Rc::clone(columns),
                j,
            );
        }
        cell = bind.bind_header_secondary_press(cell, Rc::clone(columns), j);
        cell = bind.bind_header_reorder(cell, &c.id, Rc::clone(&layout.declared), layout.declared_id, held);
        if let Some((_, dx)) = dragged.filter(|&(from, _)| from == j) {
            // The dragged header follows the pointer over its neighbours.
            cell = cell.offset(dx, 0.0).raise().fill(k.c.bg_base).layer_opacity(0.9);
        }
        if c.resizable && bind.can_mutate_state() {
            let next_idx = match resize_mode {
                ColumnResizeMode::Pair => {
                    columns.get(j + 1).is_some_and(|n| n.resizable).then_some(j + 1)
                }
                ColumnResizeMode::Single => None,
            };
            let fit_target = FitTarget {
                style: *style,
                sort_chevron_w: sort_tokens.chevron_size.ceil(),
                has_custom_header: is_custom,
                tree_indent: tree.filter(|tv| tv.column_index == j).map(|tv| tv.indent),
                rows_path: rows_path.cloned(),
                overscan,
            };
            cell = cell.child(resize_handle(
                k,
                state,
                Rc::clone(columns),
                j,
                next_idx,
                fit_target,
                style.rule,
                j == last,
                keyboard_resize,
                resize_handle_hit_slop,
                bind,
            ));
        } else if j != last {
            cell = cell.child(el().key("rule").pin(None, Some(8.0), Some(0.0), Some(8.0)).w(1.0).fill(style.rule).a11y_hidden());
        }
        h = h.child(cell);
    }
    h
}

/// The drag target on a header cell's right edge: a hairline that trades width between this
/// column and its resizable right neighbour in [`ColumnResizeMode::Pair`] (or resizes this column
/// alone in [`ColumnResizeMode::Single`], when trailing, or beside a non-resizable column), clamped
/// to each column's bounds. A double click resets the affected column(s) unless a fit hook handles
/// it.
#[allow(clippy::too_many_arguments)]
fn resize_handle(
    k: &Kit,
    state: &TableState,
    columns: Rc<[TableColumn]>,
    left_idx: usize,
    right_idx: Option<usize>,
    fit_target: FitTarget,
    rule: Color,
    last: bool,
    keyboard_resize: bool,
    resize_handle_hit_slop: f32,
    bind: &dyn TableBind,
) -> El {
    let line = el().key("line").w(1.0).h_full().fill(if last { Color::TRANSPARENT } else { rule }).a11y_hidden();
    let (current, min, max) =
        state.resize_range(&columns[left_idx], right_idx.map(|ri| &columns[ri]));
    let mut handle = rune_headless::table::aria_resize_handle(
        row().key("resize"),
        columns[left_idx].accessible_label(),
    )
    .range_value(f64::from(current), f64::from(min), f64::from(max))
    .range_step(f64::from(KEYBOARD_RESIZE_STEP))
    .pin(None, Some(6.0), Some(-4.0), Some(6.0))
    .w(9.0)
    .justify_center()
    .cursor(Cursor::ResizeColumn)
    .hit_slop(resize_handle_hit_slop);
    if keyboard_resize {
        let fr = k.focus_ring_metrics_or(FocusRingMetrics::inset(2.0));
        handle = handle
            .description(rune::labels::label(rune::Label::ResizeColumnHint))
            .focusable(true)
            .focus_ring(fr.width, fr.offset, k.c.border_focus);
    } else {
        handle = handle.focusable(false);
    }
    bind.bind_resize(
        handle,
        columns,
        left_idx,
        right_idx,
        fit_target,
        keyboard_resize,
    )
    .child(line)
}

impl<S: 'static> Table<S> {
    /// Replaces the inner title content of mounted column headers with a custom element returned
    /// by `f(state, col_id, kit)`, keeping [`TableColumn`] non-generic.
    ///
    /// Return `Some(el)` to render custom content (such as `Select::build_trigger(k)` paired with
    /// `Select::build_overlay(k, &mut layer)`), or `None` to fall back to the default plain title.
    /// Under [`Self::virtual_columns`]`(true)`, `f` runs only for mounted visible columns.
    ///
    /// Custom header content omits `.a11y_hidden()` so interactive controls remain accessible while
    /// preserving the `columnheader` role, accessible label, resize handles, secondary press,
    /// column reorder drags, and the sort chevron when [`TableColumn::sortable`] is set. Per-column
    /// elements registered via [`Self::header_el`] take precedence over `header_cell`.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use std::borrow::Cow;
    /// use rune::text;
    /// use rune_kit::{Cell, Kit, Table, TableColumn, TableState};
    ///
    /// struct App { rows: Vec<String>, table: TableState }
    /// let app = App { rows: vec!["a".into()], table: TableState::new() };
    /// let k = Kit::neutral(true);
    /// let _el = Table::new(|s: &App| &s.table, |s: &mut App| &mut s.table, |s: &App| s.rows.len(), |s: &App, i| Cow::Borrowed(s.rows[i].as_str()))
    ///     .column(TableColumn::new("c0", "Column 0"))
    ///     .column(TableColumn::new("c1", "Column 1"))
    ///     .header_cell(|_s, col, _k| (col == "c0").then(|| text("Mapped")))
    ///     .cell(|s: &App, i, _| Cell::text(&s.rows[i]))
    ///     .build(&app, &k);
    /// ```
    pub fn header_cell(mut self, f: impl Fn(&S, &str, &Kit) -> Option<El> + 'static) -> Self {
        self.handlers.header_cell = Some(Rc::new(f));
        self
    }

    /// Sets an eager custom header element for `column` (by column id), useful for single-pass
    /// controls such as `Select::new(...).build(k, &mut layer)`.
    ///
    /// Follows the same accessibility, resize-handle, secondary-press, and sortable-chevron rules
    /// as [`Self::header_cell`]. Calling `header_el` more than once for the same column id replaces
    /// the previous element, and `header_el` takes precedence over [`Self::header_cell`] for that
    /// column.
    pub fn header_el(mut self, column: impl Into<String>, el: El) -> Self {
        self.core.header_els.insert(column.into(), el);
        self
    }

    /// Supplies per-row known heights in points, forwarding to [`El::virtual_row_heights`] so the
    /// scrollbar extent, visible-row window, and jump targets stay accurate before offscreen rows
    /// mount.
    ///
    /// Return either an `f32` or an `Option<f32>`:
    /// - `Some(h)` (finite, clamped to `>= 0.0`) fixes the mounted row to `.h(h)` by default, or
    ///   sets `.min_h(h)` when [`Self::auto_row_height`]`(true)` is also enabled.
    /// - `None` (or non-finite values) lets the mounted row auto-measure from its content with
    ///   `.min_h(style.row_height)` while using `style.row_height` as the unvisited estimate.
    ///
    /// Pair with [`Self::virtual_row_heights_version`] on large tables so steady frames skip
    /// rescanning offscreen rows.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use std::borrow::Cow;
    /// use rune_kit::{Cell, Kit, Table, TableColumn, TableState};
    ///
    /// struct Row { id: String, height: Option<f32> }
    /// struct App { rows: Vec<Row>, table: TableState }
    /// let app = App { rows: vec![Row { id: "r0".into(), height: Some(48.0) }], table: TableState::new() };
    /// let k = Kit::neutral(true);
    /// let _el = Table::new(|s: &App| &s.table, |s: &mut App| &mut s.table, |s: &App| s.rows.len(), |s: &App, i| Cow::Borrowed(s.rows[i].id.as_str()))
    ///     .column(TableColumn::new("name", "Name"))
    ///     .cell(|s: &App, i, _| Cell::text(&s.rows[i].id))
    ///     .virtual_row_heights(|s: &App, i| s.rows[i].height)
    ///     .build(&app, &k);
    /// ```
    pub fn virtual_row_heights<H: Into<Option<f32>>>(
        mut self,
        height: impl Fn(&S, usize) -> H + 'static,
    ) -> Self {
        self.handlers.row_heights = Some(Rc::new(move |s, i| height(s, i).into()));
        self
    }

    /// Sets the row-key version forwarded to [`El::virtual_rows_version`] so commits after
    /// unrelated state changes skip calling `row_id` for every row when `version` and the row
    /// count are unchanged. Bump `version` whenever rows are reordered, replaced, or any row's
    /// key changes while the row count stays the same.
    pub fn version(mut self, version: u64) -> Self {
        self.handlers.rows_version = Some(version);
        self
    }

    /// Enables opt-in per-row memoization so mounted body rows whose version and table inputs are
    /// unchanged are kept across commits instead of rebuilding their cells and handlers.
    ///
    /// The table combines the value returned by `f(state, i)` with the table's key, row id, row
    /// index (covering `aria-rowindex`, zebra parity, and press-handler indices), selection,
    /// multi-select cursor outline, sort, mounted column order/widths/window/frozen pins, resolved
    /// row height, tree nesting, and row-facing theme/style tokens. Include any other data read by
    /// [`Self::cell`] or [`Self::row`]—and any mutable captures held by [`Self::on_select`],
    /// [`Self::on_open`], or [`Self::on_toggle`]—in the returned version.
    ///
    /// Unlike [`Self::version`] (which skips rescanning row keys across the whole table),
    /// `row_version` runs only for currently mounted rows and skips rebuilding unchanged rows.
    /// Pair both on large tables for minimal commit work.
    pub fn row_version<V: Hash>(mut self, f: impl Fn(&S, usize) -> V + 'static) -> Self {
        self.handlers.row_version = Some(Rc::new(move |s, i| rune::memo::digest(&f(s, i))));
        self
    }

    /// Forwards a version hash to [`El::virtual_row_heights_version`] so steady frames skip the
    /// `0..count` height scan when `version` (along with row count, keys, scale, cross-axis size,
    /// and any tracked reads inside the callback) is unchanged. Bump `version` whenever any
    /// existing row's known height changes.
    pub fn virtual_row_heights_version(mut self, version: impl Hash) -> Self {
        let mut h = DefaultHasher::new();
        version.hash(&mut h);
        self.handlers.row_heights_version = Some(h.finish());
        self
    }

    /// Lets mounted body rows grow to fit wrapped or multi-line cell content without requiring a
    /// [`Self::virtual_row_heights`] callback (default `false`).
    ///
    /// When `true`, rows size with `.min_h(style.row_height)` (or `.min_h(h)` when
    /// [`Self::virtual_row_heights`] returns `Some(h)`) instead of a fixed `.h(..)`, and cells
    /// stretch vertically to the tallest cell in the row so opaque frozen-column fills cover the
    /// full row height. Unvisited rows use `style.row_height` (or the callback's `Some(h)`) as
    /// their initial estimate until mounted and measured.
    pub fn auto_row_height(mut self, on: bool) -> Self {
        self.core.auto_row_height = on;
        self
    }
}
