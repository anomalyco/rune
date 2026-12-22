//! Deterministic parity and cache-reuse tests for `presented_cursor`: `SpatialGrid`-backed
//! merged hit queries, `HitEntry::local_idx` unified hit indices, `PresentedRunCache` reuse, and
//! Windows zero-alloc `window_drag_hit_at` parity across overlapping base controls, retained
//! layers, drop targets, and portals.

use std::ops::ControlFlow;

use rune_motion::{NodeId, Vec2};

use super::grid::GRID_THRESHOLD;
use super::*;
use crate::present::{HitQuery, RetainedLayerId, RetainedLayerSpec};
use crate::{Color, Cx, El, Env, OverlayTarget, Runtime, el};

const PORTAL_HOST: OverlayTarget = OverlayTarget::new("portal-host");
const BG: Color = Color { r: 0.08, g: 0.09, b: 0.12, a: 1.0 };
const CARD: Color = Color { r: 0.20, g: 0.24, b: 0.32, a: 1.0 };
const POPOVER: Color = Color { r: 0.85, g: 0.30, b: 0.25, a: 1.0 };

/// Independent linear-scan oracle matching the pre-grid / pre-`local_idx` painter merge over
/// `core.hit.hits` and `PresentedFrame::hit_order`, returning every hit at `(x, y)` with its
/// exact `(unified_k, NodeId, rect)` in front-to-back order.
fn brute_presented_hits_rev(core: &RuntimeCore, x: f32, y: f32) -> Vec<(usize, NodeId, [f32; 4])> {
    let slice = &core.hit.hits;
    let base_len = slice.len();
    let Some(bridge) = core.paint.present.as_deref() else {
        return slice
            .iter()
            .enumerate()
            .rev()
            .filter(|&(_, &(id, r))| core.hit_contains(id, r, x, y))
            .map(|(k, &(id, r))| (k, id, r))
            .collect();
    };
    let point = Vec2::new(x, y);
    let query = HitQuery::hover(point, core.present_event_time_s());
    let selected = bridge.select_frame_for_query(&query).ok();
    let mut prefix = Vec::with_capacity(bridge.contents.len());
    let mut total_targets = 0usize;
    for c in &bridge.contents {
        prefix.push(total_targets);
        total_targets += c.targets.len();
    }
    let mut runs: Vec<(usize, usize, usize, usize, usize)> = Vec::new();
    if let Some((frame, _, _)) = selected.as_ref() {
        let entries = &frame.hit_order;
        let mut i = 0usize;
        while i < entries.len() {
            let (layer, start) = (entries[i].layer, i);
            i += 1;
            while i < entries.len() && entries[i].layer == layer {
                i += 1;
            }
            let Some(ci) = bridge.contents.iter().position(|c| c.layer_id == layer) else { continue };
            runs.push((ci, bridge.contents[ci].hit_slot.min(base_len), prefix[ci], start, i));
        }
        runs.sort_by_key(|r| std::cmp::Reverse(r.1));
    }

    let mut out = Vec::new();
    let (mut ri, mut c_end, mut rem_targets) = (0usize, bridge.contents.len(), total_targets);
    for base_idx in (0..=base_len).rev() {
        if let Some((ref frame, _, ref targets)) = selected {
            let reg = targets.as_ref();
            while ri < runs.len() && runs[ri].1 == base_idx {
                let (ci, hit_slot, prefix_targets, start, end) = runs[ri];
                ri += 1;
                let content = &bridge.contents[ci];
                if content.is_occluded_at(point) { continue; }
                let entries = &frame.hit_order[start..end];
                if entries.first().is_some_and(|e| reg.check_layer(e.layer, e.layer_generation).is_err()) {
                    continue;
                }
                let mut local_cursor = content.targets.len();
                for entry in entries {
                    let local_idx = content.targets[..local_cursor]
                        .iter()
                        .rposition(|t| t.target == entry.target)
                        .map_or(0, |idx| {
                            local_cursor = idx;
                            idx
                        });
                    if !entry.clipped_rect.contains(point)
                        || reg.check_target(entry.target, entry.target_generation).is_err()
                    {
                        continue;
                    }
                    let id = NodeId(entry.target.0);
                    let r = entry.clipped_rect.edges();
                    if core.hit_contains(id, r, x, y) {
                        out.push((hit_slot + prefix_targets + local_idx, id, r));
                    }
                }
            }
        }
        if base_idx > 0 {
            let k = base_idx - 1;
            while c_end > 0 && bridge.contents[c_end - 1].hit_slot.min(base_len) > k {
                c_end -= 1;
                rem_targets = rem_targets.saturating_sub(bridge.contents[c_end].targets.len());
            }
            let (id, r) = slice[k];
            if core.hit_contains(id, r, x, y) {
                out.push((k + rem_targets, id, r));
            }
        }
    }
    out
}

fn brute_collect_both(core: &RuntimeCore, x: f32, y: f32) -> Vec<usize> {
    let mut seen = HashSet::default();
    let mut out = Vec::new();
    let mut push = |id: NodeId, r: [f32; 4]| {
        if core.hit_contains(id, r, x, y)
            && let Some(&i) = core.tree.node_index.get(&id)
            && seen.insert(i)
        {
            out.push(i);
        }
    };
    let hits_rev = brute_presented_hits_rev(core, x, y);
    let drops = &core.hit.drop_hits;
    let mut hi = 0usize;
    let mut di = drops.len();
    while hi < hits_rev.len() || di > 0 {
        let h_key = hits_rev.get(hi).map(|&(k, _, _)| k);
        let d_key = di.checked_sub(1).map(|j| core.unified_drop_seq(drops[j].2, j));
        let take_drop = match (h_key, d_key) {
            (Some(hk), Some(dk)) => dk > hk,
            (None, Some(_)) => true,
            (Some(_), None) => false,
            (None, None) => break,
        };
        if take_drop {
            di -= 1;
            let (id, r, _) = drops[di];
            push(id, r);
        } else {
            let (_, id, r) = hits_rev[hi];
            hi += 1;
            push(id, r);
        }
    }
    out
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn presented_cursor_matches_linear_oracle_across_grid_retained_layers_and_portals() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut root = el().key("root").w_full().h_full().fill(BG);

        // 1. Background grid exceeding GRID_THRESHOLD so SpatialGrid is exercised for base hits.
        for i in 0..(GRID_THRESHOLD + 24) {
            let col = (i % 12) as f32;
            let row = (i / 12) as f32;
            let mut tile = el()
                .key(format!("bg-{i}"))
                .absolute(col * 36.0, row * 36.0)
                .size(34.0, 34.0)
                .on_press(|_: &mut ()| {});
            if i % 9 == 0 {
                tile = tile.on_drop_text(|_: &mut (), _, _| {});
            }
            root = root.child(tile);
        }

        // 1b. Drop-only target directly before ret-low (same hit_slot, d < drop_slot).
        root = root.child(
            el().key("drop-below-ret")
                .absolute(64.0, 56.0)
                .size(90.0, 70.0)
                .on_drop_text(|_: &mut (), _, _| {}),
        );

        // 2. Lower retained layer (translated over background tiles, multiple sibling hit targets).
        root = root.child(
            el().key("ret-low")
                .absolute(40.0, 40.0)
                .size(160.0, 120.0)
                .fill(CARD)
                .on_press(|_: &mut ()| {})
                .child(
                    el().key("ret-low-a")
                        .absolute(8.0, 8.0)
                        .size(70.0, 40.0)
                        .on_press(|_: &mut ()| {}),
                )
                .child(
                    el().key("ret-low-b")
                        .absolute(60.0, 30.0)
                        .size(80.0, 60.0)
                        .on_press(|_: &mut ()| {}),
                )
                .retained_layer(
                    RetainedLayerSpec::new(RetainedLayerId(101))
                        .with_translation(Vec2::new(24.0, 16.0)),
                ),
        );

        // 3. Mid-z base control + drop target sitting between the two retained layers, plus a
        //    portal whose popover mounts into the top-level PORTAL_HOST above everything.
        root = root.child(
            el().key("mid-base")
                .absolute(100.0, 90.0)
                .size(140.0, 90.0)
                .on_press(|_: &mut ()| {})
                .on_drop_text(|_: &mut (), _, _| {})
                .portal(
                    PORTAL_HOST,
                    el().key("portal-popover")
                        .absolute(120.0, 100.0)
                        .size(120.0, 80.0)
                        .fill(POPOVER)
                        .on_press(|_: &mut ()| {})
                        .child(
                            el().key("portal-btn")
                                .absolute(16.0, 16.0)
                                .size(88.0, 40.0)
                                .on_press(|_: &mut ()| {}),
                        ),
                ),
        );

        // 4. Higher retained layer overlapping both ret-low and mid-base, still beneath portal-popover.
        root = root.child(
            el().key("ret-high")
                .absolute(110.0, 80.0)
                .size(150.0, 110.0)
                .fill(CARD)
                .on_press(|_: &mut ()| {})
                .child(
                    el().key("ret-high-btn")
                        .absolute(20.0, 20.0)
                        .size(90.0, 50.0)
                        .on_press(|_: &mut ()| {}),
                )
                .retained_layer(
                    RetainedLayerSpec::new(RetainedLayerId(102))
                        .with_translation(Vec2::new(-10.0, 12.0)),
                ),
        );

        // 4b. Drop-only overlay directly above ret-high (same hit_slot, d >= drop_slot; must win over ret-high!).
        root = root.child(
            el().key("drop-above-ret")
                .absolute(105.0, 95.0)
                .size(110.0, 70.0)
                .on_drop_text(|_: &mut (), _, _| {}),
        );

        // 5. Topmost overlay target hosting the portal popover.
        root.child(
            el().key("portal-host")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .overlay_target(PORTAL_HOST),
        )
    }

    let mut rt = Runtime::new((), view, (480.0, 320.0), Env::new(true, 1.0));
    let _ = rt.frame(0.0);
    let core = rt.core();
    assert!(core.paint.has_active_retained_layers(), "both retained layers must be active");
    assert!(core.hit.hits.len() >= GRID_THRESHOLD, "base hits must engage SpatialGrid");

    // Verify dense sample grid covering background tiles, both retained layers, mid-z base hits,
    // drop targets, and the topmost portal popover.
    let mut hit_portal = false;
    let mut hit_ret_high = false;
    let mut hit_ret_low = false;
    for ix in 0..16 {
        for iy in 0..12 {
            let x = 10.0 + ix as f32 * 28.0;
            let y = 10.0 + iy as f32 * 25.0;

            let expected = brute_presented_hits_rev(core, x, y);
            let mut actual = Vec::new();
            let _ = core.find_hit_with_presented(x, y, |k, id, r| {
                if core.hit_contains(id, r, x, y) {
                    actual.push((k, id, r));
                }
                None::<()>
            });
            assert_eq!(actual, expected, "find_hit_with_presented diverged at ({x}, {y})");

            let mut actual_rev_ids = Vec::new();
            core.for_each_hit_rev_with_presented(x, y, |id, r| {
                if core.hit_contains(id, r, x, y) {
                    actual_rev_ids.push((id, r));
                }
                ControlFlow::Continue(())
            });
            let expected_rev_ids: Vec<_> = expected.iter().map(|&(_, id, r)| (id, r)).collect();
            assert_eq!(actual_rev_ids, expected_rev_ids, "for_each_hit_rev diverged at ({x}, {y})");

            let mut actual_fwd = Vec::new();
            core.for_each_hit_with_presented(x, y, |id, r| {
                if core.hit_contains(id, r, x, y) {
                    actual_fwd.push((id, r));
                }
            });
            let expected_fwd: Vec<_> = expected_rev_ids.iter().copied().rev().collect();
            assert_eq!(actual_fwd, expected_fwd, "for_each_hit ascending diverged at ({x}, {y})");

            assert_eq!(
                core.top_hit_index_at(x, y),
                expected.first().map(|&(k, id, _)| (k, id)),
                "top_hit_index_at unified index diverged at ({x}, {y})",
            );

            let mut actual_both = Vec::new();
            core.collect_hits_at(
                x,
                y,
                true,
                true,
                |id| core.tree.node_index.get(&id).copied(),
                &mut actual_both,
            );
            assert_eq!(
                actual_both,
                brute_collect_both(core, x, y),
                "collect_hits_at(true, true) diverged at ({x}, {y})",
            );

            if let Some((_, top_id)) = core.top_hit_index_at(x, y)
                && let Some(&ni) = core.tree.node_index.get(&top_id)
            {
                match core.tree.nodes[ni].key.as_deref() {
                    Some("portal-btn") | Some("portal-popover") => hit_portal = true,
                    Some("ret-high-btn") | Some("ret-high") => hit_ret_high = true,
                    Some("ret-low-a") | Some("ret-low-b") | Some("ret-low") => hit_ret_low = true,
                    _ => {}
                }
            }
        }
    }

    assert!(hit_portal, "sample grid must hit portal popover above retained layers");
    assert!(hit_ret_high, "sample grid must hit upper retained layer");
    assert!(hit_ret_low, "sample grid must hit lower retained layer");
    assert_eq!(
        core.hit.grids.borrow().as_ref().expect("grid built").hits.rebuilds,
        1,
        "base SpatialGrid must build once and reuse across all queries",
    );
    // Drop-only overlay above ret-high beats ret-high at (112, 102) (outside portal-popover [120..240]).
    let drop_above_idx = core.tree.nodes.iter().position(|n| n.key.as_deref() == Some("drop-above-ret")).expect("drop-above-ret");
    let ret_high_idx = core.tree.nodes.iter().position(|n| n.key.as_deref() == Some("ret-high")).expect("ret-high");
    let mut drop_overlay_hits = Vec::new();
    core.collect_hits_at(112.0, 102.0, true, true, |id| core.tree.node_index.get(&id).copied(), &mut drop_overlay_hits);
    let pos_drop = drop_overlay_hits.iter().position(|&i| i == drop_above_idx).expect("drop-above-ret hit");
    let pos_ret = drop_overlay_hits.iter().position(|&i| i == ret_high_idx).expect("ret-high hit");
    assert!(pos_drop < pos_ret, "drop-only overlay painted after ret-high must precede ret-high: {drop_overlay_hits:?}");
    assert_eq!(
        core.top_drop_or_hit_at(112.0, 102.0, |id| core.tree.node_index.get(&id).copied()),
        Some(drop_above_idx),
        "top_drop_or_hit_at must pick drop-only overlay above ret-high",
    );

    assert_eq!(
        core.presented_runs_rebuilds(),
        1,
        "PresentedRunCache must build once for the frame and reuse across all queries",
    );
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn presented_run_cache_invalidates_on_target_and_layer_order_changes_with_same_base_len() {
    struct MultiState {
        extra_target: bool,
        swap_order: bool,
    }
    fn view(s: &MultiState, _: &mut Cx<MultiState>) -> El {
        let mut root = el().key("root").w_full().h_full().fill(BG);
        for i in 0..(GRID_THRESHOLD + 8) {
            let col = (i % 12) as f32;
            let row = (i / 12) as f32;
            root = root.child(
                el().key(format!("bg-{i}"))
                    .absolute(col * 30.0, row * 30.0)
                    .size(28.0, 28.0)
                    .on_press(|_: &mut MultiState| {}),
            );
        }
        let mut layer_a = el()
            .key("layer-a")
            .absolute(40.0, 40.0)
            .size(140.0, 100.0)
            .fill(CARD)
            .on_press(|_: &mut MultiState| {});
        if s.extra_target {
            layer_a = layer_a.child(
                el().key("layer-a-extra")
                    .absolute(20.0, 20.0)
                    .size(80.0, 50.0)
                    .on_press(|_: &mut MultiState| {}),
            );
        }
        let layer_a = layer_a.retained_layer(RetainedLayerSpec::new(RetainedLayerId(301)));
        let layer_b = el()
            .key("layer-b")
            .absolute(60.0, 50.0)
            .size(140.0, 100.0)
            .fill(POPOVER)
            .on_press(|_: &mut MultiState| {})
            .retained_layer(RetainedLayerSpec::new(RetainedLayerId(302)));
        if s.swap_order {
            root.child(layer_b).child(layer_a)
        } else {
            root.child(layer_a).child(layer_b)
        }
    }

    let mut rt = Runtime::new(
        MultiState { extra_target: false, swap_order: false },
        view,
        (400.0, 280.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    let base_len_0 = rt.core().hit.hits.len();
    assert!(base_len_0 >= GRID_THRESHOLD);

    let check_frame = |rt: &Runtime<MultiState>, label: &str| {
        let core = rt.core();
        for &(x, y) in &[(50.0, 50.0), (80.0, 75.0), (150.0, 100.0), (220.0, 60.0)] {
            let expected = brute_presented_hits_rev(core, x, y);
            let mut actual = Vec::new();
            let _ = core.find_hit_with_presented(x, y, |k, id, r| {
                if core.hit_contains(id, r, x, y) { actual.push((k, id, r)); }
                None::<()>
            });
            assert_eq!(actual, expected, "{label}: parity mismatch at ({x}, {y})");
        }
    };

    check_frame(&rt, "frame0");
    assert_eq!(rt.core().presented_runs_rebuilds(), 1);
    let top_0 = rt.core().top_hit_id_at(80.0, 75.0).and_then(|id| rt.core().tree.nodes[rt.core().tree.node_index[&id]].key.as_deref());
    assert_eq!(top_0, Some("layer-b"));

    // Frame 1: add a retained target inside layer-a while keeping base_len identical.
    rt.update(|s, _| s.extra_target = true);
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().hit.hits.len(), base_len_0, "base_len must stay identical");
    check_frame(&rt, "frame1-extra-target");
    assert_eq!(rt.core().presented_runs_rebuilds(), 2, "run cache must invalidate when retained targets change");

    // Frame 2: swap layer order so layer-a + layer-a-extra sit above layer-b with identical base_len.
    rt.update(|s, _| s.swap_order = true);
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().hit.hits.len(), base_len_0, "base_len must stay identical");
    check_frame(&rt, "frame2-swapped-order");
    assert_eq!(rt.core().presented_runs_rebuilds(), 3, "run cache must invalidate when layer order swaps");
    let top_2 = rt.core().top_hit_id_at(80.0, 75.0).and_then(|id| rt.core().tree.nodes[rt.core().tree.node_index[&id]].key.as_deref());
    assert_eq!(top_2, Some("layer-a-extra"));
}

#[cfg(target_os = "windows")]
#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn windows_drag_hit_at_matches_drag_hits_with_retained_controls_and_grid() {
    struct DragState {
        zoom: f32,
    }
    fn view(s: &DragState, cx: &mut Cx<DragState>) -> El {
        if s.zoom > 0.0 {
            cx.zoom(s.zoom);
        }
        let mut root = el().key("root").w_full().h_full().fill(BG)
            .child(
                el().key("bar")
                    .absolute(0.0, 0.0)
                    .size(340.0, 40.0)
                    .window_drag()
                    .child(
                        el().key("ret-btn")
                            .absolute(10.0, 4.0)
                            .size(70.0, 32.0)
                            .on_press(|_: &mut DragState| {})
                            .retained_layer(
                                RetainedLayerSpec::new(RetainedLayerId(201))
                                    .with_translation(Vec2::new(100.0, 0.0)),
                            ),
                    ),
            )
            .child(
                el().key("bar-thresh")
                    .absolute(200.0, 0.0)
                    .size(70.0, 40.0)
                    .window_drag_thresholded(),
            )
            .child(
                el().key("bar-only")
                    .absolute(340.0, 0.0)
                    .size(140.0, 40.0)
                    .window_drag_only(),
            );
        for i in 0..(GRID_THRESHOLD + 16) {
            let col = (i % 10) as f32;
            let row = (i / 10) as f32;
            root = root.child(
                el().key(format!("cell-{i}"))
                    .absolute(col * 44.0, 48.0 + row * 24.0)
                    .size(40.0, 20.0)
                    .on_press(|_: &mut DragState| {}),
            );
        }
        root
    }

    let mut rt = Runtime::new(DragState { zoom: 0.0 }, view, (480.0, 320.0), Env::new(true, 1.0));
    let _ = rt.frame(0.0);
    let core = rt.core();
    let drag_hits = core.window_drag_hits();

    // Uncovered titlebar drags, drag-only reports double_click=false, translated retained button and body stay Client.
    use crate::runtime::DragHitKind;
    assert_eq!(core.window_drag_hit_at(30.0, 20.0), DragHitKind::Caption { double_click: true });
    assert_eq!(core.window_drag_hit_at(140.0, 20.0), DragHitKind::Client);
    assert_eq!(core.window_drag_hit_at(235.0, 20.0), DragHitKind::Client);
    assert_eq!(core.window_drag_hit_at(300.0, 20.0), DragHitKind::Caption { double_click: true });
    assert_eq!(core.window_drag_hit_at(400.0, 20.0), DragHitKind::Caption { double_click: false });
    assert_eq!(core.window_drag_hit_at(100.0, 100.0), DragHitKind::Client);

    for ix in 0..24 {
        for iy in 0..8 {
            let x = 5.0 + ix as f32 * 20.0;
            let y = 5.0 + iy as f32 * 12.0;
            assert_eq!(
                core.window_drag_hit_at(x, y),
                crate::runtime::drag_hit_at(&drag_hits, x, y),
                "window_drag_hit_at diverged from drag_hit_at at ({x}, {y})",
            );
        }
    }
    assert_eq!(
        core.presented_runs_rebuilds(),
        1,
        "PresentedRunCache must build once across window_drag_hits + all window_drag_hit_at queries",
    );

    // Non-power-of-two zoom (1.1x) parity across titlebar and translated retained button edges.
    rt.update(|s, _| s.zoom = 1.1);
    let _ = rt.frame(1.0 / 60.0);
    let core_z = rt.core();
    let drag_hits_z = core_z.window_drag_hits();
    for ix in 0..24 {
        for iy in 0..8 {
            let x = 5.0 + ix as f32 * 21.0;
            let y = 5.0 + iy as f32 * 13.0;
            assert_eq!(
                core_z.window_drag_hit_at(x, y),
                crate::runtime::drag_hit_at(&drag_hits_z, x, y),
                "1.1x zoom window_drag_hit_at diverged at ({x}, {y})",
            );
        }
    }
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn presented_local_space_grid_matches_linear_scan_across_scroll_offsets_without_rebuilding() {
    use crate::present::{PopulatedRange, ScrollConfig};
    use crate::{ScrollSpec, col};

    const ROW_COUNT: usize = GRID_THRESHOLD + 48;
    const LAYER_ID: RetainedLayerId = RetainedLayerId(305);

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let total_h = (ROW_COUNT as f32) * 24.0;
        let spec = RetainedLayerSpec::new(LAYER_ID)
            .with_scroll(ScrollConfig::vertical(PopulatedRange::vertical(0.0, total_h), 0.0));
        let mut sc = col()
            .key("scroll-host")
            .absolute(20.0, 40.0)
            .size(300.0, 240.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .retained_layer(spec);
        for idx in 0..ROW_COUNT {
            sc = sc.child(
                el().key(format!("ret-row-{idx}"))
                    .size(300.0, 24.0)
                    .fill(CARD)
                    .on_press(|_: &mut ()| {}),
            );
        }
        el().key("root").size(360.0, 320.0).fill(BG).child(sc)
    }

    let snapped_scroll_y = |core: &RuntimeCore| -> f32 {
        let bridge = core.paint.present.as_deref().expect("present bridge active");
        let (frame, _, _) = bridge
            .select_frame_for_query(&HitQuery::hover(
                Vec2::new(120.0, 140.0),
                core.present_event_time_s(),
            ))
            .expect("presented frame selected");
        frame
            .layer(LAYER_ID)
            .expect("retained scroll layer sampled")
            .snapped_scroll_offset
            .y
    };

    let check_probes = |core: &RuntimeCore, label: &str| {
        for iy in 0..16 {
            for ix in 0..8 {
                let x = 10.0 + ix as f32 * 44.0;
                let y = 20.0 + iy as f32 * 18.0;
                let expected = brute_presented_hits_rev(core, x, y);
                let mut rev = Vec::new();
                let _ = core.find_hit_with_presented(x, y, |k, id, r| {
                    rev.push((k, id, r));
                    None::<()>
                });
                assert_eq!(rev, expected, "{label}: rev mismatch at ({x}, {y})");

                let mut fwd = Vec::new();
                core.for_each_hit_with_presented(x, y, |id, r| fwd.push((id, r)));
                let expected_fwd: Vec<(NodeId, [f32; 4])> =
                    expected.iter().rev().map(|&(_, id, r)| (id, r)).collect();
                assert_eq!(fwd, expected_fwd, "{label}: fwd mismatch at ({x}, {y})");
            }
        }
    };

    let mut rt = Runtime::new((), view, (360.0, 320.0), Env::new(true, 1.0));
    let _ = rt.frame(0.0);

    let scroll_y_0 = snapped_scroll_y(rt.core());
    check_probes(rt.core(), "scroll-0");
    assert_eq!(
        rt.core().presented_layer_grid_rebuilds(),
        1,
        "initial query must build the local-space retained target grid exactly once"
    );

    // Advance scroll via wheel ticks without changing retained content: local-space grid must
    // match the linear oracle at every scroll offset with zero additional layer-grid rebuilds.
    let mut saw_scroll_change = false;
    for step in 1..=6 {
        rt.wheel(120.0, 140.0, -72.0);
        let _ = rt.frame((step as f64) * (1.0 / 60.0));
        if (snapped_scroll_y(rt.core()) - scroll_y_0).abs() > 1.0 {
            saw_scroll_change = true;
        }
        check_probes(rt.core(), &format!("scroll-{step}"));
    }
    assert!(
        saw_scroll_change,
        "wheel ticks must advance the retained layer's snapped_scroll_offset (stayed at {scroll_y_0})"
    );
    assert_eq!(
        rt.core().presented_layer_grid_rebuilds(),
        1,
        "local-space retained target grid must stay at 1 build across PoseOnly scroll ticks"
    );
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn presented_layer_grid_rebuilds_when_invisible_target_moves_with_same_content_key() {
    const LAYER_ID: RetainedLayerId = RetainedLayerId(306);

    struct State {
        moved: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut layer = el()
            .key("layer")
            .absolute(20.0, 40.0)
            .size(300.0, 240.0)
            .fill(CARD);
        for idx in 0..(GRID_THRESHOLD + 8) {
            let col = (idx % 20) as f32;
            let row = (idx / 20) as f32;
            layer = layer.child(
                el().key(format!("tile-{idx}"))
                    .absolute(col * 12.0, row * 12.0)
                    .size(10.0, 10.0)
                    .fill(POPOVER)
                    .on_press(|_: &mut State| {}),
            );
        }
        // Invisible hit target (no fill/border => zero GPU instances): moving it preserves
        // `RetainedLayerContent::key` while changing `targets` geometry.
        layer = layer
            .child(
                el().key("ghost-hit")
                    .absolute(if s.moved { 200.0 } else { 20.0 }, 120.0)
                    .size(48.0, 28.0)
                    .on_press(|_: &mut State| {}),
            )
            .retained_layer(RetainedLayerSpec::new(LAYER_ID));
        el().key("root").size(360.0, 320.0).fill(BG).child(layer)
    }

    let content_key = |rt: &Runtime<State>| {
        rt.core()
            .paint
            .present
            .as_deref()
            .expect("present bridge active")
            .contents
            .iter()
            .find(|c| c.layer_id == LAYER_ID)
            .expect("retained layer captured")
            .key
    };
    fn top_hit_key(rt: &Runtime<State>, x: f32, y: f32) -> Option<&str> {
        rt.core().top_hit_id_at(x, y).and_then(|id| {
            let &ni = rt.core().tree.node_index.get(&id)?;
            rt.core().tree.nodes[ni].key.as_deref()
        })
    }
    let check_point = |rt: &Runtime<State>, x: f32, y: f32, label: &str| {
        let expected = brute_presented_hits_rev(rt.core(), x, y);
        let mut actual = Vec::new();
        let _ = rt.core().find_hit_with_presented(x, y, |k, id, r| {
            actual.push((k, id, r));
            None::<()>
        });
        assert_eq!(actual, expected, "{label}: rev hit mismatch at ({x}, {y})");
    };

    let mut rt = Runtime::new(State { moved: false }, view, (360.0, 320.0), Env::new(true, 1.0));
    let _ = rt.frame(0.0);

    let key_before = content_key(&rt);
    let old_pt = (52.0, 172.0);
    let new_pt = (232.0, 172.0);
    check_point(&rt, old_pt.0, old_pt.1, "before-old");
    check_point(&rt, new_pt.0, new_pt.1, "before-new");
    assert_eq!(top_hit_key(&rt, old_pt.0, old_pt.1), Some("ghost-hit"));
    assert_eq!(top_hit_key(&rt, new_pt.0, new_pt.1), None);
    assert_eq!(rt.core().presented_layer_grid_rebuilds(), 1);

    rt.update(|s, tx| {
        tx.instant();
        s.moved = true;
    });
    let _ = rt.frame(1.0 / 60.0);

    assert_eq!(
        content_key(&rt),
        key_before,
        "moving an invisible hit target must preserve LayerContentKey"
    );
    check_point(&rt, new_pt.0, new_pt.1, "after-new");
    check_point(&rt, old_pt.0, old_pt.1, "after-old");
    assert_eq!(
        rt.core().presented_layer_grid_rebuilds(),
        2,
        "layer target grid must rebuild when invisible target geometry changes under the same key"
    );
    assert_eq!(top_hit_key(&rt, new_pt.0, new_pt.1), Some("ghost-hit"));
    assert_eq!(top_hit_key(&rt, old_pt.0, old_pt.1), None);
}
