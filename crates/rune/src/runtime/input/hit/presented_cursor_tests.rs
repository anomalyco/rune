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
        let d_key = di.checked_sub(1).map(|j| core.unified_drop_seq(drops[j].2));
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

#[test]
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
    assert_eq!(
        core.presented_runs_rebuilds(),
        1,
        "PresentedRunCache must build once for the frame and reuse across all queries",
    );
}

#[cfg(target_os = "windows")]
#[test]
fn windows_drag_hit_at_matches_drag_hits_with_retained_controls_and_grid() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut root = el().key("root").w_full().h_full().fill(BG).child(
            el().key("bar")
                .absolute(0.0, 0.0)
                .size(480.0, 40.0)
                .window_drag()
                .child(
                    el().key("ret-btn")
                        .absolute(10.0, 4.0)
                        .size(70.0, 32.0)
                        .on_press(|_: &mut ()| {})
                        .retained_layer(
                            RetainedLayerSpec::new(RetainedLayerId(201))
                                .with_translation(Vec2::new(100.0, 0.0)),
                        ),
                ),
        );
        for i in 0..(GRID_THRESHOLD + 16) {
            let col = (i % 10) as f32;
            let row = (i / 10) as f32;
            root = root.child(
                el().key(format!("cell-{i}"))
                    .absolute(col * 44.0, 48.0 + row * 24.0)
                    .size(40.0, 20.0)
                    .on_press(|_: &mut ()| {}),
            );
        }
        root
    }

    let mut rt = Runtime::new((), view, (480.0, 320.0), Env::new(true, 1.0));
    let _ = rt.frame(0.0);
    let core = rt.core();
    let drag_hits = core.window_drag_hits();

    // Uncovered titlebar drags, translated retained button over titlebar stays HTCLIENT, body cells stay HTCLIENT.
    assert!(core.window_drag_hit_at(30.0, 20.0));
    assert!(!core.window_drag_hit_at(140.0, 20.0));
    assert!(core.window_drag_hit_at(300.0, 20.0));
    assert!(!core.window_drag_hit_at(100.0, 100.0));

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
}