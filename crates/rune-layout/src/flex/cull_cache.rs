//! Cached child-eligibility scan and uniform culled-run dispatch for [`super::cull`].

use crate::geom::{Point, Rect, Size};
use crate::scratch::{compute_scrollable_overflow_contribution, sum_axis_gaps};
use crate::store::cull::{first_overflow_row_y, uniform_culled_run_end};
use crate::store::{BoxLayout, CullCacheKey, LayoutStore, UniformCulledRun};
use crate::style::LayoutStyle;
use crate::types::{AlignItems, Layout};

use super::cull::{CullResumeState, ResolvedRow, resolve_child_fixed_vertical, resolve_row};

struct CullScanResult {
    all_same: bool,
    has_pct_margin: bool,
    first_child: u32,
    content_h: f32,
    uniform_row: Option<ResolvedRow>,
}

fn scan_culled_children(
    styles: &[LayoutStyle],
    curr_children: &[u32],
    c_start: u32,
    count: usize,
    gap: f32,
    inset: Rect<f32>,
    inset_h: f32,
    inner_w_opt: Option<f32>,
    align_items: AlignItems,
    whole_rows: bool,
) -> Option<CullScanResult> {
    let mut total_h = 0.0f32;
    let mut cur_y = inset.top;
    let mut last_full: Option<(usize, ResolvedRow)> = None;
    let mut last_vert: Option<(usize, f32, Rect<f32>)> = None;
    let mut all_same = true;
    let mut has_pct_margin = false;
    for k in 0..count {
        let ci = curr_children[c_start as usize + k] as usize;
        let cs = &styles[ci];
        let (ch, margin) = if let Some(inner_w) = inner_w_opt {
            let row = if let Some((pi, pr)) = last_full
                && cs.bits_eq(&styles[pi])
            {
                pr
            } else {
                if last_full.is_some() {
                    all_same = false;
                }
                let r = resolve_row(cs, inner_w, inset.left, align_items, whole_rows)?;
                let rm = cs.margin();
                has_pct_margin |=
                    !rm.top.into_raw().is_length() || !rm.bottom.into_raw().is_length();
                last_full = Some((ci, r));
                r
            };
            (row.ch, row.margin)
        } else if let Some((pi, pch, pm)) = last_vert
            && cs.bits_eq(&styles[pi])
        {
            (pch, pm)
        } else {
            if last_vert.is_some() {
                all_same = false;
            }
            let (ch, _, _, margin, _) = resolve_child_fixed_vertical(cs, None, whole_rows)?;
            last_vert = Some((ci, ch, margin));
            (ch, margin)
        };
        let gap_before = if k == 0 { 0.0 } else { gap };
        let row_y = cur_y + gap_before + margin.top;
        let row_end = row_y + ch;
        let mv = margin.vertical_axis_sum();
        cur_y += gap_before + mv + ch;
        if !row_y.is_finite() || !row_end.is_finite() || !cur_y.is_finite() {
            return None;
        }
        total_h += ch + mv;
    }
    total_h += sum_axis_gaps(gap, count);
    let content_h = total_h + inset_h;
    if !content_h.is_finite() {
        return None;
    }
    Some(CullScanResult {
        all_same,
        has_pct_margin,
        first_child: curr_children[c_start as usize],
        content_h,
        uniform_row: if all_same {
            last_full.map(|(_, r)| r)
        } else {
            None
        },
    })
}

/// Looks up or populates the sparse [`crate::store::CulledColumnCache`] entry for `list_slot`.
#[inline]
pub(super) fn resolve_or_cache_cull_scan(
    store: &mut LayoutStore,
    list_slot: u32,
    c_start: u32,
    count: usize,
    gap: f32,
    inset: Rect<f32>,
    inset_h: f32,
    inner_w_opt: Option<f32>,
    align_items: AlignItems,
    whole_rows: bool,
) -> Option<(f32, Option<ResolvedRow>)> {
    let key = CullCacheKey {
        list_slot,
        child_start: c_start,
        count: count as u32,
        whole_rows,
        gap_bits: gap.to_bits(),
        inset_top_bits: inset.top.to_bits(),
        inset_h_bits: inset_h.to_bits(),
        inset_left_bits: inset.left.to_bits(),
        inner_w_bits: inner_w_opt.map(f32::to_bits),
        align_items,
    };
    if let Some(cached) = store.match_cull_column_cache(&key) {
        let uniform = match inner_w_opt.filter(|_| cached.all_same) {
            Some(inner_w) => Some(resolve_row(
                &store.styles[cached.first_child as usize],
                inner_w,
                inset.left,
                align_items,
                whole_rows,
            )?),
            None => None,
        };
        #[cfg(debug_assertions)]
        if count <= 1024 {
            let fresh = scan_culled_children(
                &store.styles,
                &store.curr_children,
                c_start,
                count,
                gap,
                inset,
                inset_h,
                inner_w_opt,
                align_items,
                whole_rows,
            )
            .expect("CulledColumnCache hit must remain eligible on fresh scan");
            debug_assert_eq!(fresh.all_same, cached.all_same);
            debug_assert_eq!(fresh.content_h.to_bits(), cached.content_h.to_bits());
        }
        return Some((cached.content_h, uniform));
    }
    let scan = scan_culled_children(
        &store.styles,
        &store.curr_children,
        c_start,
        count,
        gap,
        inset,
        inset_h,
        inner_w_opt,
        align_items,
        whole_rows,
    )?;
    store.upsert_cull_column_cache(
        &key,
        scan.has_pct_margin,
        scan.all_same,
        scan.first_child,
        scan.content_h,
    );
    Some((scan.content_h, scan.uniform_row))
}

/// Applies a contiguous run of culled uniform rows starting at `k` and folds overflow once.
pub(super) fn step_uniform_culled_run(
    store: &mut LayoutStore,
    s: &mut CullResumeState,
    list_slot: u32,
    k: u32,
    first_row_y: f32,
    u: ResolvedRow,
) {
    debug_assert!(k > 0);
    let step = (s.gap + u.margin.vertical_axis_sum()) + u.ch;
    let pins = &store.scroll_cull_targets[s.target_idx].pinned_children;
    let run_end = uniform_culled_run_end(
        pins,
        s.pin_cursor,
        s.count,
        k,
        s.y,
        first_row_y,
        s.gap,
        u.margin.top,
        step,
        u.ch,
        s.mat_y0,
        s.mat_y1,
    );
    let base_box = BoxLayout::from_layout(&Layout {
        order: 0,
        location: Point { x: u.cx, y: 0.0 },
        size: Size {
            width: u.cw,
            height: u.ch,
        },
        scrollable_overflow_rect: Rect::ZERO,
        scrollbar_size: Size::ZERO,
        border: u.border,
        padding: u.pad,
        margin: u.margin,
    });
    let start_y = s.y;
    let (end_y, last_row_y) = store.apply_uniform_culled_run(&UniformCulledRun {
        list_slot,
        child_start: s.child_start,
        from: k,
        to: run_end,
        start_y,
        gap: s.gap,
        margin_top: u.margin.top,
        step,
        base_box,
    });
    let count = run_end - k;
    let ox = u.cx - s.border.left;
    if u.cw > 0.0
        && u.ch > 0.0
        && (!s.is_scroll || ox + u.cw > 0.0)
        && let Some(fy) = first_overflow_row_y(
            start_y,
            s.gap,
            u.margin.top,
            step,
            count,
            first_row_y,
            last_row_y,
            s.border.top,
            u.ch,
            s.is_scroll,
        )
    {
        let child_ov = Rect {
            left: 0.0,
            top: 0.0,
            right: u.cw,
            bottom: u.ch,
        };
        let child_sz = Size {
            width: u.cw,
            height: u.ch,
        };
        s.overflow_rect = s
            .overflow_rect
            .union(compute_scrollable_overflow_contribution(
                Point {
                    x: ox,
                    y: fy - s.border.top,
                },
                child_sz,
                child_ov,
                u.cov,
                u.contain,
                s.is_scroll,
            ));
        if count > 1 && last_row_y.to_bits() != fy.to_bits() {
            s.overflow_rect = s
                .overflow_rect
                .union(compute_scrollable_overflow_contribution(
                    Point {
                        x: ox,
                        y: last_row_y - s.border.top,
                    },
                    child_sz,
                    child_ov,
                    u.cov,
                    u.contain,
                    s.is_scroll,
                ));
        }
    }
    s.y = end_y;
    s.cursor = run_end;
    s.culled_count += count;
}
