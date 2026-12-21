//! Outlined cold 2D virtual-grid, horizontal padding, resize-proportion, and full-rekey helpers
//! for `Measurement::window`.

use super::*;
use crate::el::virtual_list::{GridFullRow, RowKey, VirtualGridSpec, VirtualList, VirtualParkEnv};
use crate::el::virtual_rows::RowSource;

pub(super) const DISABLED_GRID_X: scroll_ctx::GridXPre<'static> = scroll_ctx::GridXPre {
    ext_path: None, meas_w: 0.0, prev_sx_hidden: false, prev_sx: None, raw_x: 0.0, ok: false,
};

pub(super) struct GridXInput<'a> {
    pub(super) scroll_ctx: ScrollCtx<'a>, pub(super) scroll_x: Option<ScrollCtx<'a>>,
    pub(super) horizontal: bool, pub(super) has_scroll: bool, pub(super) is_rtl: bool, pub(super) relayout: bool,
}

#[derive(Clone, Copy)]
pub(super) struct GridColSnapshot {
    pad_l: f32, pad_r: f32, cell_w: f32, col_gap: f32, vp_w: f32, left: f64, ok: bool,
}

impl GridColSnapshot {
    #[cold] #[inline(never)]
    pub(super) fn capture(v: &VirtualList) -> Self {
        Self {
            pad_l: v.pad_left, pad_r: v.pad_right, cell_w: v.grid_cell_w, col_gap: v.grid_col_gap,
            vp_w: v.grid_viewport_w, left: v.grid_left, ok: v.grid_col_window_ok,
        }
    }
}

pub(super) struct GridSetupInput<'a> {
    pub(super) gs: VirtualGridSpec, pub(super) list: Option<usize>,
    pub(super) el_bound_w: f32, pub(super) scroll_bound_w: f32,
    pub(super) relayout: bool, pub(super) grid_x_pre: scroll_ctx::GridXPre<'a>,
}

pub(super) struct GridSetupOut {
    pub(super) cols: usize, pub(super) full_rows: Option<std::rc::Rc<[GridFullRow]>>, pub(super) col_sx_changed: bool,
}

pub(super) struct ResizePredictInput<'a> {
    pub(super) scroll_path: &'a str, pub(super) scroll_ctx: ScrollCtx<'a>, pub(super) list: Option<usize>,
    pub(super) heights_changed: bool, pub(super) held: bool, pub(super) owned: bool, pub(super) tx: &'a Tx,
}

pub(super) struct RebuildKeysInput<'a> {
    pub(super) source: Option<&'a RowSource>, pub(super) frame0_prefix_cap: Option<usize>,
    pub(super) prefetched_last: Option<RowKey>, pub(super) list: Option<usize>,
    pub(super) anchor_offset: Option<f64>, pub(super) tx: &'a Tx,
}

#[cold] #[inline(never)]
pub(super) fn resolve_grid_x<'a>(m: &Measurement<'_>, el: &El, input: GridXInput<'a>) -> scroll_ctx::GridXPre<'a> {
    scroll_ctx::resolve_grid_x_prelayout(
        m, el, true, input.horizontal, input.has_scroll, input.is_rtl,
        input.scroll_ctx, input.scroll_x, input.relayout,
    )
}

#[cold] #[inline(never)]
pub(super) fn restored_viewport(
    v: &VirtualList, horizontal: bool, exact_extent: Option<f32>,
    park_env: VirtualParkEnv, first: f32, viewport: (f32, f32),
) -> Option<f32> {
    (exact_extent.is_none() && v.horizontal == horizontal && v.last_measured_viewport.is_finite()
        && v.last_measured_viewport > 0.0 && v.measured_env() == Some(park_env))
    .then(|| {
        let win_extent = if horizontal { viewport.0 } else { viewport.1 };
        v.last_measured_viewport.min(first.min(win_extent))
    })
}

#[cold] #[inline(never)]
pub(super) fn apply_horizontal_padding(v: &mut VirtualList, el_pad: Rect<LengthPercentage>) {
    v.pad_top = el_pad.top.resolve_to_option(None).unwrap_or(0.0);
    v.pad_bottom = el_pad.bottom.resolve_to_option(None).unwrap_or(0.0);
    v.pad_left = el_pad.left.resolve_to_option(None).expect("virtual stack padding must be in points");
    v.pad_right = el_pad.right.resolve_to_option(None).expect("virtual stack padding must be in points");
}

#[cold] #[inline(never)]
pub(super) fn grid_col_needs(
    v: &VirtualList, prev: GridColSnapshot, grid_x_pre: &scroll_ctx::GridXPre<'_>, col_sx_changed: bool,
) -> (bool, f64, bool) {
    let geom_changed = prev.ok != v.grid_col_window_ok || col_sx_changed
        || prev.cell_w.to_bits() != v.grid_cell_w.to_bits()
        || prev.col_gap.to_bits() != v.grid_col_gap.to_bits()
        || prev.pad_l.to_bits() != v.pad_left.to_bits()
        || prev.pad_r.to_bits() != v.pad_right.to_bits()
        || (v.grid_viewport_w - prev.vp_w).abs() > 1e-3
        || (v.grid_left - prev.left).abs() > 1e-3;
    let local_x = grid_x_pre.raw_x - v.grid_left;
    (geom_changed, local_x, v.grid_col_window_ok && v.needs_col_window(local_x, v.grid_viewport_w))
}

#[cold] #[inline(never)]
pub(super) fn update_grid_col_window(v: &mut VirtualList, force_all: bool, held_window: bool, grid_local_x: f64) {
    if force_all || !v.grid_col_window_ok { v.reset_col_window(); }
    else if held_window && !v.col_range.is_empty() && v.col_range.end <= v.grid_cols { v.sync_grid_col_padding(); }
    else { v.select_cols(grid_local_x, v.grid_viewport_w); }
}

impl Measurement<'_> {
    #[cold] #[inline(never)]
    pub(super) fn configure_grid(&mut self, path: &str, el: &El, input: GridSetupInput<'_>) -> GridSetupOut {
        let v = self.virtuals.get_mut(path).expect("inserted above");
        let (col_gap, row_gap) = crate::el::virtual_list::grid_gaps(&el.style);
        if let Some(undo) = self.splice_undo.as_mut() && v.gap_val() != row_gap {
            undo.promote_full(path, v);
        }
        v.set_gap(row_gap);
        v.grid_cell_w = input.gs.cell_w; v.grid_col_gap = col_gap; v.grid_fixed_cols = input.gs.cols;
        let prev_w = |li: usize| types::NodeGeom::prev(
            self.layout, self.prev_overrides, self.exiting_boxes, self.hidden_boxes, self.prev_origins,
        ).w(&self.nodes[li]);
        let avail_w = if !self.pass.trusts_estimates() && let Some(w) = v.grid_measured_width { w }
            else if !input.relayout && let Some(li) = input.list && !self.nodes[li].hidden() && prev_w(li) > 0.0 { prev_w(li) }
            else if input.el_bound_w.is_finite() { input.el_bound_w }
            else if input.scroll_bound_w.is_finite() { input.scroll_bound_w }
            else { self.viewport.0 };
        v.grid_avail_w = avail_w;
        let cols = input.gs.cols_for_width(avail_w, v.pad_left, v.pad_right, col_gap);
        let full_rows = el.cold.virtual_grid_full_rows.clone();
        if v.keys.is_empty() {
            v.grid_cols = cols; v.grid_full_rows = full_rows.clone();
            v.col_range = 0..cols; v.pad_left_grid = 0.0; v.pad_right_grid = 0.0;
        }
        let col_sx_changed = if input.grid_x_pre.ok {
            v.grid_col_window_ok = true;
            let changed = v.set_grid_scroll_x_path(input.grid_x_pre.ext_path);
            if self.pass.trusts_estimates() {
                if !(input.grid_x_pre.prev_sx_hidden && v.grid_viewport_w > 0.0) {
                    v.grid_viewport_w = input.grid_x_pre.meas_w;
                }
                if let (Some(li), Some(sxi)) = (input.list, input.grid_x_pre.prev_sx)
                    && !self.nodes[li].hidden() && !self.nodes[sxi].hidden()
                {
                    v.grid_left = f64::from(self.prev_origins[li][0] - self.prev_origins[sxi][0]).max(0.0);
                } else if input.list.is_none() {
                    v.grid_left = 0.0;
                }
            }
            changed
        } else {
            v.grid_col_window_ok = false; v.grid_viewport_w = 0.0; v.grid_left = 0.0;
            v.set_grid_scroll_x_path(None)
        };
        GridSetupOut { cols, full_rows, col_sx_changed }
    }

    #[cold] #[inline(never)]
    pub(super) fn predict_resize_proportion(&mut self, path: &str, offset: &mut f64, input: ResizePredictInput<'_>) -> bool {
        let Some(&scroll_id) = self.path_ids.get(input.scroll_path) else { return false };
        let v = self.virtuals.get_mut(path).expect("inserted above");
        let prev = types::NodeGeom::prev(
            self.layout, self.prev_overrides, self.exiting_boxes, self.hidden_boxes, self.prev_origins,
        );
        let Some(new_scroll) = self.resize_proportions.predict(resize_proportion::PredictInput {
            committing: self.committing, hold_windows: self.hold_windows, trusts_estimates: self.pass.trusts_estimates(),
            viewport: self.viewport, root_old_size: self.nodes.first().map(|r| prev.size(r)),
            old_list_h: input.list.map(|li| prev.h(&self.nodes[li])), scroll_id, scroll_ctx: input.scroll_ctx,
            list_path: path, heights_changed: input.heights_changed, held: input.held, owned: input.owned,
            tx: input.tx, touch_scroll: *self.touch_scroll, nodes: self.nodes,
        }, v, self.scrolls) else { return false };
        v.anchor = None;
        *offset = v.locate(new_scroll, false).0;
        true
    }

    #[cold] #[inline(never)]
    pub(super) fn rebuild_window_keys(
        &mut self, path: &str, el: &El, input: RebuildKeysInput<'_>,
    ) -> (Option<(RowKey, f64)>, Vec<(usize, String)>) {
        let state = self.app.states_ref();
        let v = self.virtuals.get_mut(path).expect("inserted above");
        let mut had_unkeyed = false;
        let keys: Vec<RowKey> = match input.source {
            Some(rows) => match input.frame0_prefix_cap {
                Some(cap) => rows.collect_keys_range(state, 0..cap),
                None => match input.prefetched_last {
                    Some(last) => {
                        let mut out = Vec::with_capacity(rows.count);
                        rows.collect_keys_range_into(state, 0..rows.count - 1, &mut out);
                        out.push(last);
                        out
                    }
                    None => rows.collect_keys(state),
                },
            },
            None => el.children.iter().enumerate().map(|(i, c)| match c.key.as_deref() {
                Some(k) => RowKey::from(k),
                None => { had_unkeyed = true; RowKey::from(format!("__unkeyed_{i}")) }
            }).collect(),
        };
        if had_unkeyed {
            scroll_ctx::warn_virtual_once(
                &mut self.key_diagnostics.warnings,
                format!("unkeyed-virtual:{path}"),
                format!("virtual stack at {path:?} has unkeyed row children; give virtual rows stable keys"),
            );
        }
        let skip_anchor = super::skip_anchor_on_reorder(
            self.nodes, input.list, input.tx, self.reduced_motion, input.anchor_offset, keys.len() == v.keys.len(),
        );
        if let Some(undo) = self.splice_undo.as_mut() { undo.promote_full(path, v); }
        let (memo, notify_dropped) = (&mut *self.memo, self.committing && input.source.is_some());
        let (anchor, renamed) = v.set_keys_deduping_notifying(keys, self.commits, input.anchor_offset, skip_anchor, |dropped_key| {
            if notify_dropped {
                match dropped_key {
                    Some(key) => crate::memo::note_dropped_virtual_row_active(memo, crate::memo::virtual_row_tag(path, key)),
                    None => crate::memo::note_dropped_virtual_rows_overflow_active(memo),
                }
            }
        });
        let mut renamed_children = Vec::new();
        if !renamed.is_empty() {
            if input.source.is_none() && !had_unkeyed {
                renamed_children = renamed.iter().map(|(i, _)| (*i, v.keys[*i].as_str().to_owned())).collect();
            }
            self.key_diagnostics.record_virtual_duplicates(path, v.keys.len(), &renamed);
        }
        if had_unkeyed {
            renamed_children = el.children.iter().enumerate()
                .filter(|(i, c)| c.key.as_bytes() != Some(v.keys[*i].as_bytes()))
                .map(|(i, _)| (i, v.keys[i].as_str().to_owned()))
                .collect();
        }
        (anchor, renamed_children)
    }
}
