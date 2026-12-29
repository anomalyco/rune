//! Strict 0-ULP parity, origin-step preservation, settled-stack fast-out, shifted-sibling
//! coalescing, and warm zero-allocation tests for `virtual_rows` flings (`#7978`).

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use crate::el::virtual_list::{SCENE_ORIGIN_SPAN, VIRTUAL_REBASE_THRESHOLD};
use super::{reset_shifted_sibling_bulk_copy_stats, shifted_sibling_bulk_copy_stats};
use crate::{
    Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, TextStyle, WheelEvent, col, row, text,
};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    for _ in 0..240 {
        if !rt.frame(1.0 / 120.0) && rt.wake_deadline().is_none() {
            break;
        }
    }
}

fn list_scene_origin<S: 'static>(rt: &Runtime<S>, list_key: &str) -> f64 {
    let suffix = format!("/{list_key}");
    rt.commit
        .virtuals
        .iter()
        .find(|(path, _)| path.as_str() == list_key || path.ends_with(&suffix))
        .map_or(0.0, |(_, v)| v.scene_origin())
}

fn list_layout_origin<S: 'static>(rt: &Runtime<S>, list_key: &str) -> f64 {
    let suffix = format!("/{list_key}");
    rt.commit
        .virtuals
        .iter()
        .find(|(path, _)| path.as_str() == list_key || path.ends_with(&suffix))
        .map_or(0.0, |(_, v)| v.layout_origin)
}

fn list_window_range<S: 'static>(rt: &Runtime<S>, list_key: &str) -> std::ops::Range<usize> {
    let suffix = format!("/{list_key}");
    rt.commit
        .virtuals
        .iter()
        .find(|(path, _)| path.as_str() == list_key || path.ends_with(&suffix))
        .map_or(0..0, |(_, v)| v.range.clone())
}

fn list_mounted_rows<S: 'static>(rt: &Runtime<S>, list_key: &str) -> usize {
    list_window_range(rt, list_key).len()
}

fn assert_bit_exact_parity<S: 'static>(rt: &Runtime<S>, fresh: &Runtime<S>, label: &str) {
    let a = bytemuck::cast_slice::<crate::render::Instance, u8>(&rt.instances);
    let b = bytemuck::cast_slice::<crate::render::Instance, u8>(&fresh.instances);
    assert_eq!(a.len(), b.len(), "{label}: instance byte count differs");
    assert_eq!(a, b, "{label}: instances differ (must be 0-ULP byte-identical)");

    assert_eq!(rt.paint.drawn.len(), fresh.paint.drawn.len(), "{label}: drawn len differs");
    for (idx, (d1, d2)) in rt.paint.drawn.iter().zip(&fresh.paint.drawn).enumerate() {
        assert_eq!(
            d1.map(f32::to_bits),
            d2.map(f32::to_bits),
            "{label}: drawn[{idx}] differs ({d1:?} vs {d2:?})"
        );
    }

    assert_eq!(rt.hit.hits.len(), fresh.hit.hits.len(), "{label}: hit count differs");
    for (idx, ((id1, r1), (id2, r2))) in rt.hit.hits.iter().zip(&fresh.hit.hits).enumerate() {
        assert_eq!(id1, id2, "{label}: hit[{idx}] id differs");
        assert_eq!(
            r1.map(f32::to_bits),
            r2.map(f32::to_bits),
            "{label}: hit[{idx}] rect differs ({r1:?} vs {r2:?})"
        );
    }
    assert_eq!(rt.paint.seen, fresh.paint.seen, "{label}: seen flags differ");
}

#[test]
fn virtual_rows_5001_fling_preserves_origin_steps_zero_ulp_and_zero_alloc_across_scales() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    const ROWS: usize = 5_001;
    const ROW_H: f32 = 40.0; // 200,040 pt total (> 40 * 4,096 pt and > 131,072 pt rebase)
    const VIEW_H: f32 = 480.0;
    const CELLS: usize = 4;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                ROWS,
                ROW_H,
                |_: &(), at| format!("r{at}").into(),
                |_: &(), at| {
                    let bg = if at % 2 == 0 {
                        Color { r: 0.13, g: 0.14, b: 0.17, a: 1.0 }
                    } else {
                        Color { r: 0.16, g: 0.17, b: 0.21, a: 1.0 }
                    };
                    let cells = (0..CELLS).map(|c| {
                        col()
                            .w(64.0)
                            .child(text(format!("{at}:{c}")).font(TextStyle::new(11.0, 400.0)))
                    });
                    row()
                        .w_full()
                        .h(ROW_H)
                        .px(8.0)
                        .gap(6.0)
                        .fill(bg)
                        .on_press(|_: &mut ()| {})
                        .children(cells)
                },
            )
            .virtual_overscan(2.0, 0.5);
        col().w_full().h_full().child(
            col()
                .key("table")
                .w_full()
                .h(VIEW_H)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    for scale in [1.0_f32, 1.25, 1.5, 2.0] {
        let mut verify_rt = Runtime::new((), view, (360.0, VIEW_H), Env::new(true, scale));
        let mut copy_rt = Runtime::new((), view, (360.0, VIEW_H), Env::new(true, scale));
        let mut fresh = Runtime::new((), view, (360.0, VIEW_H), Env::new(true, scale));
        verify_rt.set_paint_keep_strict(true);
        verify_rt.set_paint_keep_copies(false);
        copy_rt.set_paint_keep_copies(true);
        for r in [&mut verify_rt, &mut copy_rt, &mut fresh] {
            r.set_wheel_glide(false);
            settle(r);
        }

        let mut prev_origin = list_scene_origin(&copy_rt, "rows");
        let mut prev_range = list_window_range(&copy_rt, "rows");
        let mut origin_steps = 0usize;
        let mut saw_rebased = false;

        // 512 * 360 pt = 184,320 pt -> crosses 4,096 pt >40 times and 131,072 pt rebase threshold.
        for step in 0..512 {
            let delta = -360.0_f32;
            let ev = WheelEvent::new(0.0, delta).at(180.0, VIEW_H * 0.5).notch(true);
            verify_rt.wheel_event(ev);
            verify_rt.frame(1.0 / 120.0);
            copy_rt.wheel_event(ev);
            copy_rt.frame(1.0 / 120.0);
            fresh.wheel_event(ev);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 120.0);

            assert_eq!(
                verify_rt.paint_keep_mismatches(),
                0,
                "scale={scale} step={step}: verify mode mismatch"
            );
            let label = format!("fling5001 scale={scale} step={step}");
            assert_bit_exact_parity(&copy_rt, &fresh, &label);
            assert_bit_exact_parity(&verify_rt, &fresh, &format!("{label} (verify)"));

            let now_range = list_window_range(&copy_rt, "rows");
            let now_origin = list_scene_origin(&copy_rt, "rows");
            if now_origin != prev_origin {
                origin_steps += 1;
                let copy_hits = copy_rt.core().cache_counts().paint_hits as usize;
                let verify_hits = verify_rt.core().cache_counts().paint_hits as usize;
                let total = copy_rt.stats.layout_nodes;
                // `SelectBudget::Scroll` (`INDEXED_BUDGET = 0.5`, 6 rows/frame vs 9 rows/step) caps
                // the mounted window at 42 rows (381 nodes), and `shift::plan` only reuses
                // `Offscreen -> Offscreen` and strictly interior `Visible -> Visible` rows (15 rows
                // = 135 / 381 on both steady-state and origin-step frames). Match
                // `shift_virtual_tests.rs`'s non-crossing surviving-row floor so every origin step
                // still rejects full-window invalidation without demanding reuse of newly mounted
                // or viewport-crossing rows.
                let nodes_per_row = 1 + CELLS * 2;
                let boundary_rows = 2 * ((delta.abs() / ROW_H).ceil() as usize + 1) + 1;
                let surviving_rows = now_range
                    .end
                    .min(prev_range.end)
                    .saturating_sub(now_range.start.max(prev_range.start));
                let min_kept = surviving_rows.saturating_sub(boundary_rows) * nodes_per_row;
                assert!(
                    min_kept > 0 && copy_hits >= min_kept,
                    "{label}: surviving non-crossing rows must stay kept across SCENE_ORIGIN_SPAN ({prev_origin} -> {now_origin}), got {copy_hits} / {total} (min {min_kept})"
                );
                assert!(
                    verify_hits >= min_kept,
                    "{label}: verify mode must keep surviving non-crossing rows across SCENE_ORIGIN_SPAN ({prev_origin} -> {now_origin}), got {verify_hits} / {total} (min {min_kept})"
                );
            }
            if list_layout_origin(&copy_rt, "rows") >= VIRTUAL_REBASE_THRESHOLD {
                saw_rebased = true;
            }
            // Each visible `.fill(bg)` row intersecting the viewport plus the ±2 px snap margin
            // (`build.rs`) emits one distinct `snap_parent` `InhCold` (`pixel_snap::frames`).
            // Bound those entries to the visible+margin window (forbidding duplicates) and keep
            // all remaining non-`snap_parent` entries—viewport, optional rebased list, and any
            // cleared-`snap_parent` miss past the 8-entry tail lookup window—within the original
            // `<= 8` overhead budget.
            let max_visible_snap_rows = (VIEW_H as usize).div_ceil(ROW_H as usize) + 2;
            let cold = &copy_rt.paint.inh_cold;
            let (mut snap_entries, mut distinct_snap, mut non_snap) = (0usize, 0usize, 0usize);
            for (idx, entry) in cold.iter().enumerate() {
                if entry.snap_parent.is_some() {
                    snap_entries += 1;
                    if !cold[..idx].contains(entry) {
                        distinct_snap += 1;
                    }
                } else {
                    non_snap += 1;
                }
            }
            assert_eq!(
                snap_entries, distinct_snap,
                "{label}: duplicate snap_parent InhCold entries ({snap_entries} total, {distinct_snap} distinct)"
            );
            assert!(
                distinct_snap <= max_visible_snap_rows,
                "{label}: distinct snap_parent InhCold entries grew to {distinct_snap} (expected <= {max_visible_snap_rows})"
            );
            assert!(
                non_snap <= 8,
                "{label}: non-snap inh_cold overhead grew to {non_snap} (expected <= 8; total={})",
                cold.len()
            );
            prev_range = now_range;
            prev_origin = now_origin;
        }
        assert!(
            origin_steps > 40,
            "scale={scale}: expected >40 SCENE_ORIGIN_SPAN ({SCENE_ORIGIN_SPAN}) steps, got {origin_steps}"
        );
        assert!(
            saw_rebased,
            "scale={scale}: expected fling to cross VIRTUAL_REBASE_THRESHOLD ({VIRTUAL_REBASE_THRESHOLD})"
        );

        // Warm non-committing fling frames must perform 0 heap allocations inside `build()`.
        for _ in 0..8 {
            let ev = WheelEvent::new(0.0, 12.0).at(180.0, VIEW_H * 0.5).notch(true);
            copy_rt.wheel_event(ev);
            copy_rt.frame(1.0 / 120.0);
        }
        let mut checked_zero_alloc = 0usize;
        for step in 0..6 {
            let commits_before = copy_rt.commit.commits;
            let ev = WheelEvent::new(0.0, 12.0).at(180.0, VIEW_H * 0.5).notch(true);
            copy_rt.wheel_event(ev);
            let before = crate::tooling::test_alloc::allocs();
            copy_rt.frame(1.0 / 120.0);
            let delta = crate::tooling::test_alloc::allocs() - before;
            if copy_rt.commit.commits == commits_before {
                checked_zero_alloc += 1;
                assert_eq!(
                    delta, 0,
                    "scale={scale} warm step={step}: warm non-committing fling frame allocated {delta} times"
                );
            }
        }
        assert!(
            checked_zero_alloc >= 3,
            "scale={scale}: expected >=3 warm non-committing fling frames, got {checked_zero_alloc}"
        );
    }
}

#[test]
fn settled_virtual_rows_leaves_growth_vecs_empty_while_active_growth_populates_bit_identically() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    struct State {
        tall: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let tall = s.tall;
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                200,
                40.0,
                |_: &State, at| format!("r{at}").into(),
                move |_: &State, at| {
                    let h = if tall && at == 2 { 112.0 } else { 40.0 };
                    row()
                        .w_full()
                        .h(h)
                        .px(8.0)
                        .child(text(format!("row {at}")).font(TextStyle::new(11.0, 400.0)))
                },
            )
            .virtual_rows_version(tall);
        col().w_full().h_full().child(
            col()
                .key("table")
                .w_full()
                .h(400.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    let mut rt = Runtime::new(State { tall: false }, view, (360.0, 400.0), Env::new(true, 2.0));
    let mut fresh = Runtime::new(State { tall: false }, view, (360.0, 400.0), Env::new(true, 2.0));
    rt.set_paint_keep_copies(true);
    settle(&mut rt);
    settle(&mut fresh);

    // 1. Settled virtual_rows must leave row_dy / row_h / row_mask empty across settled scroll.
    assert!(rt.paint.row_dy.is_empty(), "settled virtual_rows must leave row_dy empty");
    assert!(rt.paint.row_h.is_empty(), "settled virtual_rows must leave row_h empty");
    assert!(rt.paint.row_mask.is_empty(), "settled virtual_rows must leave row_mask empty");

    let ev = WheelEvent::new(0.0, -40.0).at(180.0, 200.0).notch(true);
    rt.wheel_event(ev);
    rt.frame(1.0 / 120.0);
    fresh.wheel_event(ev);
    fresh.paint.keep.or_insert().off_once = true;
    fresh.frame(1.0 / 120.0);
    assert!(rt.paint.row_dy.is_empty() && rt.paint.row_h.is_empty() && rt.paint.row_mask.is_empty());
    assert_bit_exact_parity(&rt, &fresh, "settled virtual_rows scroll");

    // 2. Active animated growth must populate row_dy / row_h / row_mask bit-identically.
    rt.update(|s, tx| { s.tall = true; tx.keep_on_screen("r2"); tx.animated(); });
    fresh.update(|s, tx| { s.tall = true; tx.keep_on_screen("r2"); tx.animated(); });
    let mut saw_active = false;
    for step in 0..20 {
        rt.frame(1.0 / 60.0);
        fresh.paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 60.0);
        assert_bit_exact_parity(&rt, &fresh, &format!("active growth step={step}"));
        if !rt.paint.row_h.is_empty() {
            saw_active = true;
            assert_eq!(rt.paint.row_dy.len(), rt.tree.live_len());
            assert_eq!(rt.paint.row_h.len(), rt.tree.live_len());
            assert_eq!(rt.paint.row_mask.len(), rt.tree.live_len());
            assert_eq!(rt.paint.row_dy, fresh.paint.row_dy, "active growth row_dy must match fresh");
            assert_eq!(rt.paint.row_h, fresh.paint.row_h, "active growth row_h must match fresh");
            assert_eq!(rt.paint.row_mask, fresh.paint.row_mask, "active growth row_mask must match fresh");
        }
    }
    assert!(saw_active, "active animated growth must populate row_dy/row_h/row_mask");

    // 3. Once growth settles again, row_dy / row_h / row_mask return to empty.
    settle(&mut rt);
    assert!(rt.paint.row_dy.is_empty() && rt.paint.row_h.is_empty() && rt.paint.row_mask.is_empty());
}

#[test]
fn shifted_sibling_coalescing_absorbs_mounted_rows_and_bounds_inh_cold_before_and_after_rebase() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    const ROWS: usize = 5_001;
    const ROW_H: f32 = 40.0;
    const VIEW_H: f32 = 480.0;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                ROWS,
                ROW_H,
                |_: &(), at| format!("r{at}").into(),
                |_: &(), at| {
                    let cells = (0..4).map(|c| {
                        col()
                            .w(64.0)
                            .child(text(format!("{at}:{c}")).font(TextStyle::new(11.0, 400.0)))
                    });
                    row().w_full().h(ROW_H).px(8.0).gap(6.0).children(cells)
                },
            )
            .virtual_overscan(2.0, 0.5);
        col().w_full().h_full().child(
            col()
                .key("table")
                .w_full()
                .h(VIEW_H)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    for scale in [1.0_f32, 1.5, 2.0] {
        for (tag, start_y, want_rebased) in [
            ("below-rebase", 16_000.0_f64, false),
            ("above-rebase", 156_000.0_f64, true),
        ] {
            let mut rt = Runtime::new((), view, (360.0, VIEW_H), Env::new(true, scale));
            let mut fresh = Runtime::new((), view, (360.0, VIEW_H), Env::new(true, scale));
            for r in [&mut rt, &mut fresh] {
                r.set_wheel_glide(false);
                settle(r);
                r.update(|_, tx| tx.scroll_to_instant_f64("table", 0.0, start_y));
                settle(r);
            }
            let layout_origin = list_layout_origin(&rt, "rows");
            assert_eq!(
                layout_origin >= VIRTUAL_REBASE_THRESHOLD,
                want_rebased,
                "scale={scale} {tag}: expected leading layout_origin rebase={want_rebased}, got {layout_origin}"
            );
            rt.set_paint_keep_copies(true);

            // Execute one clean fling step and verify coalescing bulk-copy count, absorption >= 80%,
            // bounded inh_cold (<= 8), and 0-ULP parity against fresh paint.
            reset_shifted_sibling_bulk_copy_stats();
            let ev = WheelEvent::new(0.0, -40.0).at(180.0, VIEW_H * 0.5).notch(true);
            rt.wheel_event(ev);
            rt.frame(1.0 / 120.0);
            fresh.wheel_event(ev);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 120.0);

            assert_bit_exact_parity(&rt, &fresh, &format!("coalesce scale={scale} {tag}"));
            let (bulk_copies, absorbed) = shifted_sibling_bulk_copy_stats();
            let mounted = list_mounted_rows(&rt, "rows");
            assert!(
                (1..=4).contains(&bulk_copies),
                "scale={scale} {tag}: expected 1..=4 shifted sibling bulk copies, got {bulk_copies} (absorbed={absorbed}/{mounted})"
            );
            assert!(
                absorbed * 100 >= mounted * 80,
                "scale={scale} {tag}: expected >= 80% mounted rows absorbed, got {absorbed}/{mounted}"
            );
            assert!(
                rt.paint.inh_cold.len() <= 8,
                "scale={scale} {tag}: expected inh_cold.len() <= 8, got {}",
                rt.paint.inh_cold.len()
            );
        }
    }
}
