//! Virtual body-row binding and opt-in per-row memoization for [`Table`](super::Table).

use std::any::TypeId;
use std::borrow::Cow;
use std::hash::Hash;
use std::rc::Rc;

use rune::memo::{PairHasher, cached};
use rune::{Align, BoolHandler, El, StateAccess, StateRef, Tx, TxHandler};

use super::super::render::{RowFocus, RowHeight, build_row_el, resolve_row_height};
use super::super::tree::{RowTreeBind, TreeVisuals};
use super::super::window::{ColumnItem, FrozenPin};
use super::super::{SortDir, TableColumn, TableRowNesting, TableStyle, Width};
use super::{RowSpec, TableRowOps, TableStateSlot};
use crate::tokens::kit::hash_anim_pair;

pub(in crate::containers::table) type RowVersionFn<S> = Rc<dyn Fn(&S, usize) -> (u64, u64)>;

const TABLE_ROW_MEMO_DOMAIN: &[u8] = b"rune-kit::Table::row::v1";

pub(super) struct VirtualRowVersions<'a> {
    pub(super) rows: Option<u64>,
    pub(super) heights: Option<u64>,
    pub(super) has_heights: bool,
    pub(super) memo: Option<(&'a str, Option<(&'a str, SortDir)>, TypeId, u8)>,
}

#[inline]
fn f32_bits(x: f32) -> u32 {
    if x == 0.0 {
        0
    } else if x.is_nan() {
        f32::NAN.to_bits()
    } else {
        x.to_bits()
    }
}

#[inline]
fn align_tag(a: Align) -> u8 {
    match a {
        Align::Start => 0,
        Align::Center => 1,
        Align::End => 2,
    }
}

fn hash_col(c: &TableColumn, w: Width, h: &mut PairHasher) {
    (c.id.as_str(), f32_bits(c.min), f32_bits(c.max), align_tag(c.align), c.row_header).hash(h);
    match w {
        Width::Fixed(px) => (0u8, f32_bits(px)).hash(h),
        Width::Flex(g) => (1u8, f32_bits(g)).hash(h),
    }
}

fn hash_frozen(pin: Option<FrozenPin>, h: &mut PairHasher) {
    match pin {
        None => 0u8.hash(h),
        Some(FrozenPin::Leading { inset, divider }) => (1u8, f32_bits(inset), divider).hash(h),
        Some(FrozenPin::Trailing { inset, divider }) => (2u8, f32_bits(inset), divider).hash(h),
    }
}

fn hash_tree_visuals(tv: &TreeVisuals, h: &mut PairHasher) {
    let TreeVisuals {
        column_index,
        indent,
        chevron,
        chevron_color,
        chevron_hover,
        chevron_radius,
        control_motion,
        hover_motion,
    } = *tv;
    (
        column_index,
        f32_bits(indent),
        std::ptr::from_ref::<rune::Icon>(chevron),
        chevron_color,
        chevron_hover,
        f32_bits(chevron_radius),
        f32_bits(control_motion.duration),
        f32_bits(control_motion.bounce),
    )
        .hash(h);
    hash_anim_pair(hover_motion, h);
}

fn hash_style(style: &TableStyle, h: &mut PairHasher) {
    let TableStyle {
        row_height,
        header_height: _,
        cell_pad,
        font,
        mono,
        header_font: _,
        text,
        muted,
        header_text: _,
        rule,
        selected,
        stripe,
    } = *style;
    (f32_bits(row_height), f32_bits(cell_pad), font, mono, text, muted, rule, selected, stripe).hash(h);
}

/// Computes the shared 128-bit digest of all table-level inputs read by mounted body rows.
#[inline(never)]
fn spec_digest(
    spec: &RowSpec,
    root_key: &str,
    sort: Option<(&str, SortDir)>,
    state_type_id: TypeId,
    handler_mask: u8,
) -> (u64, u64) {
    let RowSpec {
        cols,
        sizes,
        plan,
        style,
        bg,
        zebra,
        cursor_outline,
        selectable_cells,
        selection,
        focus,
        hover_motion,
        tree,
        auto_row_height,
        interactive_grid,
        built_gen: _,
    } = spec;
    let mut h = PairHasher::new();
    TABLE_ROW_MEMO_DOMAIN.hash(&mut h);
    (root_key, state_type_id, handler_mask, rune::labels::epoch(), rune::text::font_epoch(), sort).hash(&mut h);
    (cols.len(), plan.windowing_active, plan.frozen_active, plan.items.len()).hash(&mut h);
    for item in &plan.items {
        match *item {
            ColumnItem::Spacer { spacer_index, width } => {
                (0u8, spacer_index, f32_bits(width)).hash(&mut h);
            }
            ColumnItem::Col { index, frozen, in_base_window } => {
                (1u8, index, in_base_window).hash(&mut h);
                hash_frozen(frozen, &mut h);
                hash_col(&cols[index], sizes[index], &mut h);
            }
        }
    }
    match tree {
        None => 0u8.hash(&mut h),
        Some(tv) => {
            1u8.hash(&mut h);
            hash_tree_visuals(tv, &mut h);
            if let Some(c) = cols.get(tv.column_index) {
                hash_col(c, sizes[tv.column_index], &mut h);
            }
        }
    }
    hash_style(style, &mut h);
    (*bg, *zebra, *cursor_outline, *selectable_cells, *selection, *focus, *auto_row_height, *interactive_grid)
        .hash(&mut h);
    hash_anim_pair(*hover_motion, &mut h);
    h.finish128()
}

#[allow(clippy::too_many_arguments)]
fn row_digest(
    base: (u64, u64),
    id: &str,
    i: usize,
    user_ver: (u64, u64),
    selected: bool,
    is_cursor: bool,
    row_height: RowHeight,
    nesting: Option<TableRowNesting>,
) -> (u64, u64) {
    let mut h = PairHasher::new();
    (base, id, i, user_ver, selected, is_cursor).hash(&mut h);
    match row_height {
        RowHeight::Fixed(px) => (0u8, f32_bits(px)).hash(&mut h),
        RowHeight::Auto { min } => (1u8, f32_bits(min)).hash(&mut h),
    }
    match nesting {
        None => 0u8.hash(&mut h),
        Some(n) => (1u8, n.depth(), n.expanded(), n.is_spanned(), n.parent_row()).hash(&mut h),
    }
    h.finish128()
}

fn pin_row_key<F: for<'a> Fn(StateRef<'a>, usize) -> Cow<'a, str> + 'static>(f: F) -> F {
    f
}

#[inline(never)]
fn handle_row_press(ops: &dyn TableRowOps, mut s: StateAccess<'_>, i: usize, tx: &mut Tx) {
    let mods = tx.mods();
    let plan = {
        let s_ref = s.as_state_ref();
        let TableStateSlot::Present(st) = ops.state_ref(s_ref) else { return };
        let n = ops.len(s_ref);
        if i >= n {
            return;
        }
        st.plan_click(i, n, mods, &|j| ops.row_id(s_ref, j))
    };
    let Some(slot) = ops.state_mut(s.reborrow()) else { return };
    let id = slot.apply_click(i, mods, plan);
    ops.on_select(s, &id, tx);
}

#[inline(never)]
fn build_table_row(
    ops: &Rc<dyn TableRowOps>,
    s: StateRef<'_>,
    i: usize,
    spec: &RowSpec,
    focus: &RowFocus,
    memo_base: Option<(u64, u64)>,
) -> El {
    let st = match ops.state_ref(s) {
        TableStateSlot::Present(st) => {
            st.note_built_row(spec.built_gen, i);
            Some(st)
        }
        TableStateSlot::Missing => return rune::row().h(spec.style.row_height),
        TableStateSlot::Static => None,
    };
    let id = ops.row_id(s, i);
    let resolved_h = resolve_row_height(ops.row_height_override(s, i), spec.auto_row_height, spec.style.row_height);
    let nesting = ops.row_nesting(s, i);
    let build = || {
        let bind_toggle = |chev: El| ops.bind_chevron_toggle(chev, i);
        let row_tree = nesting.map(|nesting| RowTreeBind { nesting, bind_toggle: &bind_toggle });
        let mut r = build_row_el(st, &id, i, resolved_h, spec, &|col| ops.cell(s, i, col), focus, row_tree);
        if spec.interactive_grid && ops.has_state() {
            let press_ops = Rc::clone(ops);
            r = r.on_press(TxHandler::from_erased(move |s, tx| handle_row_press(press_ops.as_ref(), s, i, tx)));
        }
        if ops.has_on_open() {
            let open_ops = Rc::clone(ops);
            r = r.on_double_press(TxHandler::from_erased(move |mut s, tx| {
                if !open_ops.is_live_or_static(s.reborrow()) {
                    return;
                }
                let s_ref = s.as_state_ref();
                if i < open_ops.len(s_ref) {
                    let id = open_ops.row_id(s_ref, i).into_owned();
                    open_ops.on_open(s, &id, tx);
                }
            }));
        }
        ops.decorate_row(s, i, r)
    };
    match memo_base {
        Some(base) => {
            let user_ver = ops.row_version(s, i);
            let selected = spec.interactive_grid && st.is_some_and(|s| s.is_selected(&id));
            let is_cursor = spec.interactive_grid
                && spec.cursor_outline
                && st.is_some_and(|s| s.multi && s.cursor.as_deref() == Some(id.as_ref()));
            let digest = row_digest(base, &id, i, user_ver, selected, is_cursor, resolved_h, nesting);
            cached(digest, build)
        }
        None => build(),
    }
}

fn col_focus_handler(ops: &Rc<dyn TableRowOps>, cols: &Rc<[TableColumn]>, idx: usize, in_base: bool) -> BoolHandler {
    let (ops, cols) = (Rc::clone(ops), Rc::clone(cols));
    BoolHandler::from_erased(move |s, within, tx| {
        if let Some(st) = ops.state_mut(s) {
            st.set_focused_column(&cols[idx].id, within, in_base, tx);
        }
    })
}

#[inline(never)]
pub(super) fn bind_virtual_rows_inner(
    rows: El,
    count: usize,
    spec: RowSpec,
    versions: VirtualRowVersions<'_>,
    ops: Rc<dyn TableRowOps>,
) -> El {
    let row_height = spec.style.row_height;
    let memo_base = versions
        .memo
        .map(|(root_key, sort, state_type_id, handler_mask)| spec_digest(&spec, root_key, sort, state_type_id, handler_mask));
    let focus = if count > 0 && spec.plan.windowing_active && ops.has_get_mut() {
        let items = spec
            .plan
            .items
            .iter()
            .map(|item| match *item {
                ColumnItem::Col { index, in_base_window, .. } => {
                    Some(col_focus_handler(&ops, &spec.cols, index, in_base_window))
                }
                ColumnItem::Spacer { .. } => None,
            })
            .collect();
        let spanned = spec
            .tree
            .filter(|tv| tv.column_index < spec.cols.len())
            .map(|tv| col_focus_handler(&ops, &spec.cols, tv.column_index, true));
        RowFocus { items, spanned }
    } else {
        RowFocus::default()
    };
    let (key_ops, build_ops) = (Rc::clone(&ops), Rc::clone(&ops));
    let mut rows = rows.virtual_rows_erased(
        count,
        row_height,
        pin_row_key(move |s, i| key_ops.row_key(s, i)),
        move |s, i| build_table_row(&build_ops, s, i, &spec, &focus, memo_base),
    );
    if let Some(version) = versions.rows {
        rows = rows.virtual_rows_version(version);
    }
    if versions.has_heights {
        rows = rows.virtual_row_heights_erased(move |s, i| {
            if matches!(ops.state_ref(s), TableStateSlot::Missing) {
                None
            } else {
                ops.row_height_override(s, i).flatten()
            }
        });
        if let Some(version) = versions.heights {
            rows = rows.virtual_row_heights_version(version);
        }
    }
    rows
}
