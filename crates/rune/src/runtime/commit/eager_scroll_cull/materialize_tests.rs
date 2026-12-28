//! Deterministic tests for `CulledShapeCache` scroll round-trips, `RELEASE_VIEWPORTS` hysteresis,
//! and progressive outward overscan budgeting in [`super::materialize`].

use std::time::Duration;

use super::super::NodeId;
use super::super::eager_scroll_cull_tests::{
    DT, ListState, ROW_H, assert_instances_bit_identical, node_by_key, paired_runtimes,
};
use super::{MANDATORY_OVERSCAN_VIEWPORTS, OVERSCAN_VIEWPORTS};
use crate::{Runtime, TextEdit};

fn make_list_state(count: usize) -> ListState {
    ListState {
        count,
        tick: 0,
        direct_scroll: false,
        auto_row: None,
        input_row: None,
        edit: TextEdit::new(""),
    }
}

fn viewport_id(rt: &Runtime<ListState>) -> NodeId {
    rt.core().commit.eager_scroll_cull.viewports()[0].vp_id
}

fn expected_band(count: usize, y0: f32, y1: f32) -> (usize, usize) {
    let mut s = 0usize;
    while s < count && ((s as f32) * ROW_H + ROW_H) < y0 {
        s += 1;
    }
    let mut e = s;
    while e < count && ((e as f32) * ROW_H) <= y1 {
        e += 1;
    }
    (s, e)
}

#[test]
fn four_pass_1000_row_scroll_roundtrip_zero_reshapes_and_bit_exact_paint() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let count = 1_000usize;
    let vp = (960.0_f32, 600.0_f32);
    let (mut culled, mut reference) = paired_runtimes(make_list_state(count), vp);
    assert!(!culled.core().commit.eager_scroll_cull.is_empty());

    let max_y = (count as f32) * ROW_H - vp.1;
    let step = 480.0_f32; // 0.8 * vp_h: every row crosses the visible viewport.
    let mut offsets = Vec::new();
    let mut y = 0.0_f32;
    while y < max_y {
        offsets.push(y);
        y += step;
    }
    offsets.push(max_y);

    #[cfg(feature = "text-full")]
    let mut shaped_after_pass1 = 0u32;
    for pass in 0..4usize {
        let len = offsets.len();
        for i in 0..len {
            let target_y = if pass % 2 == 0 {
                offsets[i]
            } else {
                offsets[len - 1 - i]
            };
            culled.update_if(|_, tx| {
                tx.scroll_to_y("vp", target_y);
                false
            });
            reference.update_if(|_, tx| {
                tx.scroll_to_y("vp", target_y);
                false
            });
            culled.frame(DT);
            reference.frame(DT);
            if i % 8 == 0 || i + 1 == len {
                assert_instances_bit_identical(
                    culled.instances(),
                    reference.instances(),
                    &format!("pass {pass} step {i} y={target_y}"),
                );
            }
        }
        if pass == 0 {
            #[cfg(feature = "text-full")]
            {
                shaped_after_pass1 = culled.core().text.shaped;
                assert!(
                shaped_after_pass1 >= count as u32,
                    "first pass must shape all {count} rows, got {shaped_after_pass1}",
                );
            }
            assert!(
                node_by_key(&culled, "title-10").text_layout().is_none(),
                "far-above row 10 must release NodeText::layout at bottom of list",
            );
        } else {
            #[cfg(feature = "text-full")]
            assert_eq!(
                culled.core().text.shaped,
                shaped_after_pass1,
                "pass {pass} must perform 0 reshapes (pass1={shaped_after_pass1}, now={})",
                culled.core().text.shaped,
            );
            if pass == 1 {
                assert!(node_by_key(&culled, "title-10").text_layout().is_some());
                assert!(node_by_key(&culled, "title-950").text_layout().is_none());
            }
        }
    }
}

#[test]
fn hysteresis_retains_within_2_5_viewports_and_releases_past_threshold() {
    let count = 200usize;
    let vp_h = 340.0_f32; // exactly 10 rows of 34 pt
    let (mut culled, _reference) = paired_runtimes(make_list_state(count), (960.0, vp_h));
    let vp_id = viewport_id(&culled);
    let unlimited = Duration::from_secs(60);

    // Row 10 (y = 340..374) starts materialized inside the initial 1.0x overscan window.
    assert!(node_by_key(&culled, "title-10").text_layout().is_some());
    assert!(!node_by_key(&culled, "title-10").deferred_offscreen());

    // Step smoothly down so the retained band stays contiguous with the mandatory band.
    for &scroll_y in &[408.0_f64, 816.0_f64, 1_122.0_f64] {
        culled
            .core_mut()
            .scroll
            .scrolls
            .entry(vp_id)
            .or_default()
            .offset = scroll_y;
        culled
            .core_mut()
            .materialize_eager_scroll_culls_within(unlimited, usize::MAX);
    }

    // At scroll_y = 1122:
    // - Row 10 bottom is 374 -> 748 pt (2.2 vp) above viewport: past 1.0 vp, inside 2.5 vp -> KEPT.
    // - Row 5 bottom is 204 -> 918 pt (2.7 vp) above viewport: past 2.5 vp -> RELEASED.
    // - Row 1 bottom is 68 -> 1054 pt (3.1 vp) above viewport: past 2.5 vp -> RELEASED.
    // - Row 0 is pinned -> KEPT.
    assert!(
        node_by_key(&culled, "title-10").text_layout().is_some()
            && !node_by_key(&culled, "title-10").deferred_offscreen(),
        "row 10 at 2.2 vp above viewport must be retained by 2.5 vp hysteresis",
    );
    for &k in &[1usize, 5usize] {
        let n = node_by_key(&culled, &format!("title-{k}"));
        assert!(
            n.text_layout().is_none() && n.deferred_offscreen(),
            "row {k} past 2.5 vp above viewport must be released",
        );
    }
    assert!(
        node_by_key(&culled, "title-0").text_layout().is_some(),
        "pinned row 0 must remain materialized",
    );

    // Scroll further to 1530: row 10 is now 1156 pt (3.4 vp) above viewport -> RELEASED.
    culled
        .core_mut()
        .scroll
        .scrolls
        .entry(vp_id)
        .or_default()
        .offset = 1_530.0;
    culled
        .core_mut()
        .materialize_eager_scroll_culls_within(unlimited, usize::MAX);
    let row10 = node_by_key(&culled, "title-10");
    assert!(
        row10.text_layout().is_none() && row10.deferred_offscreen(),
        "row 10 at 3.4 vp above viewport must be released once past 2.5 vp",
    );
    assert!(node_by_key(&culled, "title-0").text_layout().is_some());
}

#[test]
fn progressive_outward_budget_keeps_contiguous_band_and_zero_blank_visible_rows() {
    let count = 300usize;
    let vp_h = 340.0_f32;
    let (mut culled, _reference) = paired_runtimes(make_list_state(count), (960.0, vp_h));
    let vp_id = viewport_id(&culled);
    let unlimited = Duration::from_secs(60);

    // Jump to row 150 (y = 5100) with a deterministic cap of 4 extra overscan rows.
    let jump1 = 5_100.0_f32;
    let mand1 = expected_band(
        count,
        (jump1 - vp_h * MANDATORY_OVERSCAN_VIEWPORTS).max(0.0),
        (jump1 + vp_h + vp_h * MANDATORY_OVERSCAN_VIEWPORTS).max(0.0),
    );
    let mat1 = expected_band(
        count,
        (jump1 - vp_h * OVERSCAN_VIEWPORTS).max(0.0),
        (jump1 + vp_h + vp_h * OVERSCAN_VIEWPORTS).max(0.0),
    );
    assert!(
        (mand1.1 - mand1.0) + 4 < (mat1.1 - mat1.0),
        "test viewport must have > 4 overscan rows beyond mandatory band",
    );

    culled
        .core_mut()
        .scroll
        .scrolls
        .entry(vp_id)
        .or_default()
        .offset = f64::from(jump1);
    assert!(
        culled
            .core_mut()
            .materialize_eager_scroll_culls_within(unlimited, 4)
    );

    let (a_start, a_end, mat_y0, mat_y1, has_deferred, needs_more) = {
        let e = &culled.core().commit.eager_scroll_cull.viewports()[0];
        (
            e.active_start as usize,
            e.active_end as usize,
            e.mat_y0,
            e.mat_y1,
            e.has_deferred,
            e.needs_materialize(jump1, vp_h),
        )
    };
    assert_eq!(a_end - a_start, (mand1.1 - mand1.0) + 4);
    assert!(
        a_start < mand1.0 && a_end > mand1.1,
        "outward overscan must expand both edges around [{}, {}), got [{a_start}, {a_end})",
        mand1.0,
        mand1.1,
    );
    assert!(a_start >= mat1.0 && a_end <= mat1.1);
    assert!(has_deferred);
    assert!(needs_more, "unfinished overscan must keep needs_materialize true while stationary");
    assert!(culled.core().commit.eager_scroll_cull.viewports()[0].overscan_incomplete);
    assert_eq!(mat_y0.to_bits(), ((a_start as f32) * ROW_H).to_bits());
    assert_eq!(mat_y1.to_bits(), ((a_end as f32) * ROW_H).to_bits());

    for k in 0..count {
        let title = node_by_key(&culled, &format!("title-{k}"));
        if k == 0 || (k >= a_start && k < a_end) {
            assert!(
                !title.deferred_offscreen() && title.text_layout().is_some(),
                "row {k} inside active band [{a_start}, {a_end}) (or pinned) must be live",
            );
        } else {
            assert!(
                title.deferred_offscreen() && title.text_layout().is_none(),
                "unpinned row {k} outside active band [{a_start}, {a_end}) must be deferred",
            );
        }
    }

    // Successive budgeted calls at the same stationary offset converge to full `mat1`.
    let mut prev_len = a_end - a_start;
    for _ in 0..16 {
        if !culled.core().commit.eager_scroll_cull.viewports()[0].overscan_incomplete {
            break;
        }
        assert!(
            culled
                .core_mut()
                .materialize_eager_scroll_culls_within(unlimited, 4)
        );
        let e = &culled.core().commit.eager_scroll_cull.viewports()[0];
        let cur_len = (e.active_end - e.active_start) as usize;
        assert!(cur_len > prev_len && cur_len <= prev_len + 4);
        prev_len = cur_len;
    }
    {
        let e = &culled.core().commit.eager_scroll_cull.viewports()[0];
        assert!(!e.overscan_incomplete);
        assert!(!e.needs_materialize(jump1, vp_h));
        assert_eq!((e.active_start as usize, e.active_end as usize), mat1);
    }

    // Jump to row 200 (y = 6800) with 0 extra overscan rows: only mandatory band materializes,
    // all visible rows (200..210) stay live, and `frame()` wakes until full `mat2` converges.
    let jump2 = 6_800.0_f32;
    let mand2 = expected_band(
        count,
        (jump2 - vp_h * MANDATORY_OVERSCAN_VIEWPORTS).max(0.0),
        (jump2 + vp_h + vp_h * MANDATORY_OVERSCAN_VIEWPORTS).max(0.0),
    );
    let mat2 = expected_band(
        count,
        (jump2 - vp_h * OVERSCAN_VIEWPORTS).max(0.0),
        (jump2 + vp_h + vp_h * OVERSCAN_VIEWPORTS).max(0.0),
    );
    culled
        .core_mut()
        .scroll
        .scrolls
        .entry(vp_id)
        .or_default()
        .offset = f64::from(jump2);
    assert!(
        culled
            .core_mut()
            .materialize_eager_scroll_culls_within(unlimited, 0)
    );
    {
        let e = &culled.core().commit.eager_scroll_cull.viewports()[0];
        assert_eq!((e.active_start as usize, e.active_end as usize), mand2);
        assert!(e.overscan_incomplete);
        assert!(e.needs_materialize(jump2, vp_h));
    }
    for k in 200..210 {
        let title = node_by_key(&culled, &format!("title-{k}"));
        assert!(
            !title.deferred_offscreen() && title.text_layout().is_some(),
            "visible row {k} must never be blank even with 0 extra overscan budget",
        );
    }
    for _ in 0..32 {
        let animating = culled.frame(DT);
        if culled.core().commit.eager_scroll_cull.has_incomplete_overscan() {
            assert!(animating, "frame() must keep waking while overscan is incomplete");
        } else {
            break;
        }
    }
    let e = &culled.core().commit.eager_scroll_cull.viewports()[0];
    assert!(!e.overscan_incomplete);
    assert!(!e.needs_materialize(jump2, vp_h));
    assert_eq!((e.active_start as usize, e.active_end as usize), mat2);
}
#[test]
fn superseded_reveal_releases_previously_revealed_offscreen_row_on_jump() {
    let count = 400usize;
    let vp_h = 340.0_f32;
    let (mut culled, _reference) = paired_runtimes(make_list_state(count), (960.0, vp_h));
    let vp_id = viewport_id(&culled);
    let unlimited = Duration::from_secs(60);

    assert!(
        node_by_key(&culled, "title-300").deferred_offscreen()
            && node_by_key(&culled, "title-300").text_layout().is_none()
    );

    // Reveal row 300 while scrolled at row 0: must materialize row 300 without bridging
    // `active_start..active_end` across the deferred gap.
    culled
        .core_mut()
        .materialize_deferred_for_reveal(None, "row-300", None);
    assert!(
        !node_by_key(&culled, "title-300").deferred_offscreen()
            && node_by_key(&culled, "title-300").text_layout().is_some()
    );
    {
        let e = &culled.core().commit.eager_scroll_cull.viewports()[0];
        assert!(
            e.active_end < 100,
            "reveal must not expand contiguous active_end across gap, got {}",
            e.active_end,
        );
        assert_eq!(e.revealed_rows, vec![300]);
    }

    // Redirect scroll to row 100 (row 300 is far past 2.5 vp): row 300 must be released with
    // zero stranded materialized rows outside the active band (excluding pinned row 0).
    culled
        .core_mut()
        .scroll
        .scrolls
        .entry(vp_id)
        .or_default()
        .offset = f64::from(100.0 * ROW_H);
    assert!(
        culled
            .core_mut()
            .materialize_eager_scroll_culls_within(unlimited, usize::MAX)
    );
    let (a_start, a_end) = {
        let e = &culled.core().commit.eager_scroll_cull.viewports()[0];
        assert!(
            e.revealed_rows.is_empty(),
            "revealed_rows must drain once superseded row 300 is released, got {:?}",
            e.revealed_rows,
        );
        (e.active_start as usize, e.active_end as usize)
    };
    for k in 0..count {
        let title = node_by_key(&culled, &format!("title-{k}"));
        if k == 0 || (k >= a_start && k < a_end) {
            assert!(!title.deferred_offscreen() && title.text_layout().is_some());
        } else {
            assert!(
                title.deferred_offscreen() && title.text_layout().is_none(),
                "unpinned row {k} must not be stranded materialized outside [{a_start}, {a_end})",
            );
        }
    }
}

#[test]
fn stale_epoch_node_layout_is_not_parked_on_commit_deferral() {
    let (mut culled, _reference) = paired_runtimes(make_list_state(200), (960.0, 340.0));
    let (r10_start, epoch0, orig_sans, orig_mono) = {
        let core = culled.core();
        let s = core
            .tree
            .find_slot(|n| n.key.as_deref() == Some("row-10"))
            .unwrap();
        let (sans, mono) = core.text.families();
        (s, core.text.text_epoch(), sans.to_owned(), mono.to_owned())
    };
    assert_eq!(node_by_key(&culled, "title-10").text_epoch(), epoch0);
    assert!(node_by_key(&culled, "title-10").text_layout().is_some());

    // Advance the font epoch and drop shaped caches while row 10 still holds its old layout.
    let next_sans = if orig_sans == "monospace" {
        "sans-serif"
    } else {
        "monospace"
    };
    assert!(culled.core_mut().text.set_families(next_sans, &orig_mono));
    let epoch1 = culled.core().text.text_epoch();
    assert_ne!(epoch1, epoch0);

    {
        let core = culled.core_mut();
        let lm = core.tree.split_layout_mut();
        super::defer_offscreen_row(
            &mut core.commit.layout,
            lm.nodes,
            lm.topo,
            &mut core.text,
            r10_start,
        );
    }
    let title10 = node_by_key(&culled, "title-10");
    assert!(title10.deferred_offscreen() && title10.text_layout().is_none());

    // Re-materializing row 10 must freshly shape both `title-10` and `meta-10` rather than
    // reusing the stale-epoch layout from `CulledShapeCache`.
    #[cfg(feature = "text-full")]
    let shaped_before = culled.core().text.shaped;
    assert!(culled.core_mut().ensure_row_materialized(r10_start));
    #[cfg(feature = "text-full")]
    assert!(
        culled.core().text.shaped >= shaped_before + 2,
        "stale-epoch row 10 must reshape cleanly (before={shaped_before}, after={})",
        culled.core().text.shaped,
    );
    assert_eq!(node_by_key(&culled, "title-10").text_epoch(), epoch1);

    // Restore original font families so shared thread-local state stays clean.
    culled.core_mut().text.set_families(&orig_sans, &orig_mono);
}

#[test]
fn idle_rest_excludes_pinned_row_zero_and_clears_revealed_rows() {
    let count = 1_000usize;
    let vp_h = 340.0_f32;
    let (mut culled, _reference) = paired_runtimes(make_list_state(count), (960.0, vp_h));

    // Jump deep into the list (row 900) and finish painting so `paint.seen()` reflects row 900.
    let target_y = 900.0 * ROW_H;
    culled.update_if(|_, tx| {
        tx.scroll_to_y("vp", target_y);
        false
    });
    for _ in 0..32 {
        culled.frame(DT);
        if !culled.core().commit.eager_scroll_cull.has_incomplete_overscan() {
            break;
        }
    }

    // Reveal a far-offscreen row (row 500) prior to entering idle rest.
    culled
        .core_mut()
        .materialize_deferred_for_reveal(None, "row-500", None);
    assert!(node_by_key(&culled, "title-500").text_layout().is_some());
    assert_eq!(
        culled.core().commit.eager_scroll_cull.viewports()[0].revealed_rows,
        vec![500],
    );

    culled.rest();
    assert!(
        node_by_key(&culled, "title-500").deferred_offscreen()
            && node_by_key(&culled, "title-500").text_layout().is_none(),
        "idle rest must defer revealed offscreen row 500",
    );
    assert!(
        node_by_key(&culled, "title-0").text_layout().is_some(),
        "pinned row 0 must remain materialized at idle rest",
    );
    let e = &culled.core().commit.eager_scroll_cull.viewports()[0];
    assert!(e.revealed_rows.is_empty());
    assert!(!e.overscan_incomplete);
    assert!(
        e.active_start >= 850 && e.active_start <= 910,
        "idle rest must exclude offscreen pinned row 0 from active_start (got {})",
        e.active_start,
    );
}
#[test]
fn reveal_redirected_within_overscan_releases_old_reveal_and_splits_offscreen_run() {
    let count = 400usize;
    let vp_h = 340.0_f32;
    let (mut culled, _reference) = paired_runtimes(make_list_state(count), (960.0, vp_h));
    let vp_id = viewport_id(&culled);
    let unlimited = Duration::from_secs(60);

    let (prev_start, prev_end) = {
        let e = &culled.core().commit.eager_scroll_cull.viewports()[0];
        (e.active_start, e.active_end)
    };

    // Reveal row 300 while scrolled at row 0.
    culled
        .core_mut()
        .materialize_deferred_for_reveal(None, "row-300", None);
    assert!(
        !node_by_key(&culled, "title-300").deferred_offscreen()
            && node_by_key(&culled, "title-300").text_layout().is_some()
    );

    let (idx_290, idx_300) = {
        let tree = &culled.core().tree;
        let find = |k: &str| tree.find_slot(|n| n.key.as_deref() == Some(k)).unwrap();
        let (i290, i299, i300, i301) = (find("row-290"), find("row-299"), find("row-300"), find("row-301"));
        let e = &culled.core().commit.eager_scroll_cull.viewports()[0];
        assert_eq!(e.revealed_rows, vec![300]);
        // `unpinned_offscreen_run_at_tree` must exclude the revealed row at both start and interior.
        assert_eq!(e.unpinned_offscreen_run_at_tree(tree, i300), None);
        let before = e
            .unpinned_offscreen_run_at_tree(tree, i290)
            .expect("deferred run starting before revealed row 300");
        assert_eq!(before, (i290, tree.subtree_skip_next(i299).unwrap_or(tree.live_len())));
        assert!(before.1 <= i300);
        let after = e
            .unpinned_offscreen_run_at_tree(tree, i301)
            .expect("deferred run starting after revealed row 300");
        assert_eq!(after.0, i301);
        (i290, i300)
    };

    // Redirect scroll to row 5 (y = 170), strictly inside the existing 1.0 vp overscan band
    // where `needs_materialize` is false: row 300 must still be released without spinning wakes.
    let row5_y = 5.0 * ROW_H;
    assert!(
        !culled.core().commit.eager_scroll_cull.viewports()[0].needs_materialize(row5_y, vp_h),
        "row 5 must stay inside existing overscan trigger margin",
    );
    culled
        .core_mut()
        .scroll
        .scrolls
        .entry(vp_id)
        .or_default()
        .offset = f64::from(row5_y);
    let materialized = culled
        .core_mut()
        .materialize_eager_scroll_culls_within(unlimited, usize::MAX);
    assert!(!materialized);

    let title300 = node_by_key(&culled, "title-300");
    assert!(
        title300.deferred_offscreen() && title300.text_layout().is_none(),
        "row 300 must be released when redirected to row 5 inside existing overscan",
    );
    let tree = &culled.core().tree;
    let e = &culled.core().commit.eager_scroll_cull.viewports()[0];
    assert!(e.revealed_rows.is_empty());
    assert_eq!((e.active_start, e.active_end), (prev_start, prev_end));
    let merged = e
        .unpinned_offscreen_run_at_tree(tree, idx_290)
        .expect("offscreen run must merge past released row 300");
    assert!(merged.1 > idx_300);
}

fn count_materialized_titles<S: 'static>(rt: &Runtime<S>, scope: Option<&str>) -> usize {
    rt.core()
        .tree
        .iter_nodes()
        .filter(|n| {
            n.key.as_deref().is_some_and(|k| k.starts_with("title-"))
                && scope.is_none_or(|s| n.path.as_str().split('/').any(|seg| seg == s))
                && (!n.deferred_offscreen() || n.text_layout().is_some())
        })
        .count()
}

fn assert_title_deferred<S: 'static>(rt: &Runtime<S>, key: &str) {
    let n = node_by_key(rt, key);
    assert!(n.deferred_offscreen() && n.text_layout().is_none(), "{key} must stay deferred");
}

fn assert_title_materialized<S: 'static>(rt: &Runtime<S>, key: &str) {
    let n = node_by_key(rt, key);
    assert!(!n.deferred_offscreen() && n.text_layout().is_some(), "{key} must be materialized");
}

fn node_in_scope<'a, S: 'static>(
    rt: &'a Runtime<S>,
    scope: &str,
    key: &str,
) -> &'a crate::runtime::types::Node {
    rt.core()
        .tree
        .iter_nodes()
        .find(|n| {
            n.key.as_deref() == Some(key) && n.path.as_str().split('/').any(|seg| seg == scope)
        })
        .unwrap_or_else(|| panic!("missing node {key:?} in scope {scope:?}"))
}

#[test]
fn scroll_requests_keep_eager_cull_active_for_instant_missing_glide_and_bottom() {
    let (mut culled, mut reference) = paired_runtimes(make_list_state(1_000), (960.0, 340.0));
    let vp_path = node_by_key(&culled, "vp").path.as_str().to_owned();

    // 1. Instant center reveal to far row 500: target + window materialize, offset matches ref.
    for rt in [&mut culled, &mut reference] {
        rt.update(|s, tx| {
            s.tick += 1;
            tx.scroll_center_in_instant("vp", "row-500");
        });
        rt.frame(DT);
    }
    let y_culled = culled.scroll_offset_f64("vp").expect("culled offset").1;
    let y_ref = reference.scroll_offset_f64("vp").expect("ref offset").1;
    assert!((y_culled - y_ref).abs() <= 0.5, "row-500 offset mismatch: {y_culled} vs {y_ref}");
    assert!(!culled.core().commit.eager_scroll_cull.is_empty());
    assert_title_materialized(&culled, "title-500");
    assert_title_deferred(&culled, "title-10");
    assert_title_deferred(&culled, "title-950");
    assert!(count_materialized_titles(&culled, None) < 120);

    // 2. Missing target key keeps offset unchanged and leaves eager scroll cull intact.
    culled.update(|s, tx| {
        s.tick += 1;
        tx.scroll_center_in_instant("vp", "r9999");
    });
    culled.frame(DT);
    assert_eq!(culled.scroll_offset_f64("vp").expect("culled offset").1, y_culled);
    assert!(!culled.core().commit.eager_scroll_cull.is_empty());
    assert_title_deferred(&culled, "title-10");
    assert_title_deferred(&culled, "title-950");
    assert!(count_materialized_titles(&culled, None) < 120);

    // 3. Animated reveal to row 320 keeps `owns(&vp_path)` true across a mid-glide commit:
    //    only row 320 is pinned, and `static_pinned` stays clean once the glide settles.
    culled.update_if(|_, tx| {
        tx.scroll_center_in("vp", "row-320");
        false
    });
    culled.frame(DT);
    assert!(culled.core().scroll.requests.owns(&vp_path));
    culled.update(|s, _| s.tick += 1);
    culled.frame(DT);
    assert!(!culled.core().commit.eager_scroll_cull.is_empty());
    assert!(culled.core().commit.eager_scroll_cull.viewports()[0].pinned_children.contains(&320));
    assert_title_materialized(&culled, "title-320");
    assert!(count_materialized_titles(&culled, None) < 120);
    for _ in 0..360 {
        if !culled.frame(DT) {
            break;
        }
    }
    culled.update(|s, _| s.tick += 1);
    culled.frame(DT);
    assert!(!culled.core().scroll.requests.owns(&vp_path));
    assert!(culled.core().commit.eager_scroll_cull.viewports()[0].pinned_children.is_empty());

    // 4. Instant scroll to bottom: reaches max offset, materializes tail, keeps head deferred.
    for rt in [&mut culled, &mut reference] {
        rt.update(|s, tx| {
            s.tick += 1;
            tx.scroll_to_bottom_instant("vp");
        });
        rt.frame(DT);
    }
    let y_bot = culled.scroll_offset_f64("vp").expect("culled bottom").1;
    let y_bot_ref = reference.scroll_offset_f64("vp").expect("ref bottom").1;
    let y_max = culled.scroll_max_f64("vp").expect("culled max").1;
    assert!((y_bot - y_bot_ref).abs() <= 0.5 && (y_bot - y_max).abs() <= 0.5);
    assert!(!culled.core().commit.eager_scroll_cull.is_empty());
    assert_title_materialized(&culled, "title-999");
    assert_title_deferred(&culled, "title-10");
    assert_title_deferred(&culled, "title-500");
    assert!(count_materialized_titles(&culled, None) < 120);
}

#[test]
fn keep_on_screen_and_scroll_anchor_fallback_pin_without_undef_all() {
    use crate::{Color, Cx, El, Env, ScrollSpec, TextStyle, col, row, text};

    #[derive(Clone)]
    struct AnchorState { ids: Vec<usize>, tick: u64 }

    fn view(s: &AnchorState, _: &mut Cx<AnchorState>) -> El {
        let style = TextStyle::new(13.0, 400.0);
        let bg = Color { r: 0.06, g: 0.07, b: 0.09, a: 1.0 };
        let rows = s.ids.iter().map(|&id| {
            row().key(format!("row-{id}")).w_full().h(ROW_H).fill(bg).child(
                text(format!("Row {id:04} tick {}", s.tick))
                    .key(format!("title-{id}"))
                    .font(style)
                    .color(Color::WHITE),
            )
        });
        col().w_full().h_full().fill(bg).child(
            col().key("vp").w_full().grow(1.0).min_h(0.0).scroll_anchor()
                .scroll(ScrollSpec { stick_bottom: false })
                .child(col().key("rows").w_full().children(rows)),
        )
    }

    let vp = (960.0_f32, 340.0_f32);
    let init = AnchorState { ids: (200..800).collect(), tick: 0 };
    let mut culled = Runtime::new(init.clone(), view, vp, Env::new(true, 1.0));
    let mut reference = Runtime::new(init, view, vp, Env::new(true, 1.0));
    culled.set_paint_keep_strict(true);
    reference.core_mut().commit.eager_scroll_cull.disable_for_test = true;
    for rt in [&mut culled, &mut reference] {
        rt.frame(0.0);
        rt.update(|_, tx| tx.scroll_to_y("vp", 20.0 * ROW_H));
        rt.frame(DT);
    }

    let y0 = culled.scroll_offset_f64("vp").expect("culled y0").1;

    // 1. Explicit `keep_on_screen` on nested child `title-220` while prepending 100 rows pushes
    //    `row-220` past the old overscan band: anchor + visible neighbors materialize same-frame.
    for rt in [&mut culled, &mut reference] {
        rt.update(|s, tx| {
            tx.instant();
            tx.keep_on_screen("title-220");
            s.ids.splice(0..0, 100..200);
            s.tick += 1;
        });
        rt.frame(DT);
    }
    let y1 = culled.scroll_offset_f64("vp").expect("culled y1").1;
    let y1_ref = reference.scroll_offset_f64("vp").expect("ref y1").1;
    let expected_y1 = y0 + 100.0 * f64::from(ROW_H);
    assert!((y1 - expected_y1).abs() <= 0.5, "keep_on_screen shift mismatch: {y1} vs {expected_y1}");
    assert!((y1 - y1_ref).abs() <= 0.5, "keep_on_screen offset mismatch: {y1} vs {y1_ref}");
    assert!(!culled.core().commit.eager_scroll_cull.is_empty());
    assert_title_materialized(&culled, "title-220");
    assert_title_materialized(&culled, "title-225");
    assert_title_deferred(&culled, "title-110");
    assert_title_deferred(&culled, "title-750");
    assert!(count_materialized_titles(&culled, None) < 120);

    // Let `ModeEvent::Step` drain `hand.direct` -> `hand.scrolling` set by `follow_keeps`'s
    // `keep_moved()` (mirrors `tests/integration/scroll_anchor.rs`) so `anchor_holds()` re-arms.
    for rt in [&mut culled, &mut reference] {
        for _ in 0..4 {
            rt.frame(DT);
        }
        let core = rt.core();
        let vp_idx = core.tree.find_slot(|n| n.key.as_deref() == Some("vp")).expect("vp");
        assert!(core.scroll.anchor_holds_tree(&core.tree, vp_idx));
    }

    // 2. `scroll_anchor` with primary `row-220` removed + 100 rows prepended: fallback `row-221`
    //    holds position, visible neighbors materialize, and cull stays active.
    for rt in [&mut culled, &mut reference] {
        rt.update(|s, tx| {
            tx.instant();
            s.ids.retain(|&id| id != 220);
            s.ids.splice(0..0, 0..100);
            s.tick += 1;
        });
        rt.frame(DT);
    }
    let y2 = culled.scroll_offset_f64("vp").expect("culled y2").1;
    let y2_ref = reference.scroll_offset_f64("vp").expect("ref y2").1;
    let expected_y2 = y1 + 99.0 * f64::from(ROW_H);
    assert!((y2 - expected_y2).abs() <= 0.5, "scroll_anchor shift mismatch: {y2} vs {expected_y2}");
    assert!((y2 - y2_ref).abs() <= 0.5, "scroll_anchor fallback mismatch: {y2} vs {y2_ref}");
    assert!(!culled.core().commit.eager_scroll_cull.is_empty());
    assert_title_materialized(&culled, "title-221");
    assert_title_materialized(&culled, "title-225");
    assert_title_deferred(&culled, "title-10");
    assert!(count_materialized_titles(&culled, None) < 120);

    // 3. `scroll_to_bottom_instant` while `scroll_anchor` captures a pre-commit `Keep` (from the
    //    middle and when already at bottom) keeps eager scroll cull enabled.
    for _ in 0..2 {
        for _ in 0..4 {
            culled.frame(DT);
        }
        let core = culled.core();
        let vp_idx = core.tree.find_slot(|n| n.key.as_deref() == Some("vp")).expect("vp");
        assert!(core.scroll.anchor_holds_tree(&core.tree, vp_idx));
        culled.update(|s, tx| {
            s.tick += 1;
            tx.scroll_to_bottom_instant("vp");
        });
        culled.frame(DT);
        assert!(!culled.core().commit.eager_scroll_cull.is_empty());
        assert_title_materialized(&culled, "title-799");
        assert_title_deferred(&culled, "title-10");
        assert!(count_materialized_titles(&culled, None) < 120);
    }
}

#[test]
fn scoped_reveal_and_request_pin_merging_stay_isolated() {
    use super::cache::{RowSpan, merge_scroll_request_pins};
    use super::eligibility::row_matches_reveal;
    use crate::runtime::scroll::requests::Requests;
    use crate::runtime::scroll::reveal::{GlideRevealState, ScrollReveal};
    use crate::runtime::scroll::sticky::keeps::{Hold, Keep, KeepCandidate, Reveal};
    use crate::{Color, Cx, El, Env, ScrollSpec, TextStyle, col, row, text};

    #[derive(Clone, Default)]
    struct DualState { tick: u64 }

    fn pane(scope: &str, vp_key: &str, tick: u64) -> El {
        let style = TextStyle::new(13.0, 400.0);
        let bg = Color { r: 0.06, g: 0.07, b: 0.09, a: 1.0 };
        let rows = (0..400usize).map(|i| {
            row().key(format!("row-{i}")).w_full().h(ROW_H).fill(bg).child(
                text(format!("{scope} {i:03} t{tick}")).key(format!("title-{i}")).font(style).color(Color::WHITE),
            )
        });
        col().key(scope).grow(1.0).h_full().min_h(0.0).child(
            col().key(vp_key).w_full().grow(1.0).min_h(0.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(col().key("rows").w_full().children(rows)),
        )
    }

    fn view(s: &DualState, _: &mut Cx<DualState>) -> El {
        row().w_full().h_full().child(pane("scope-a", "vp-a", s.tick)).child(pane("scope-b", "vp-b", s.tick))
    }

    let mut rt = Runtime::new(DualState::default(), view, (960.0, 340.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.core().commit.eager_scroll_cull.viewports().len(), 2);

    rt.update(|s, tx| {
        s.tick += 1;
        tx.scroll_center_in_instant("scope-b", "row-300");
    });
    rt.frame(DT);
    assert_eq!(rt.scroll_offset_f64("vp-a").expect("vp-a").1, 0.0);
    assert!(rt.scroll_offset_f64("vp-b").expect("vp-b").1 > 9_000.0);
    assert!(node_in_scope(&rt, "scope-a", "title-300").deferred_offscreen());
    let b300 = node_in_scope(&rt, "scope-b", "title-300");
    assert!(!b300.deferred_offscreen() && b300.text_layout().is_some());
    assert!(node_in_scope(&rt, "scope-b", "title-10").deferred_offscreen());
    assert!(count_materialized_titles(&rt, Some("scope-b")) < 120);

    // Direct pin-merging: Keep (nested path, hold, fallbacks, row 0), Reveal (viewport + scope),
    // GlideRevealState, sorting, and deduplication against pre-existing pins.
    let (vp_a_path, vp_a_id, list_idx, rows, p0, p150_title, p180, p210) = {
        let tree = &rt.core().tree;
        let vp_node = node_in_scope(&rt, "scope-a", "vp-a");
        let vp_id = vp_node.id;
        let vp_path = vp_node.path.as_str().to_owned();
        let entry = rt.core().commit.eager_scroll_cull.viewports().iter()
            .find(|v| v.vp_id == vp_id).expect("vp-a cull entry");
        let list_idx = entry.list_idx();
        let rows: Vec<_> = tree
            .children(list_idx)
            .map(|cur| RowSpan { row_slot: cur as u32 })
            .collect();
        let path_a = |k| node_in_scope(&rt, "scope-a", k).path.as_str().to_owned();
        (vp_path, vp_id, list_idx, rows, path_a("row-0"), path_a("title-150"), path_a("row-180"), path_a("row-210"))
    };
    let mut reqs = Requests::default();
    reqs.keeps.push(Keep {
        path: p150_title.into(),
        viewport: vp_a_path.as_str().into(),
        was: 0.0,
        virtual_row: None,
        hold: Some(Hold { path: p180.into(), inset: 0.0, just_finished_give: false, just_finished_shut_frames: 0 }),
        fallbacks: vec![
            KeepCandidate { path: p210.into(), was: 34.0, virtual_row: None },
            KeepCandidate { path: p0.into(), was: 0.0, virtual_row: None },
            KeepCandidate { path: format!("{vp_a_path}/rows/row-9999").into(), was: 0.0, virtual_row: None },
        ],
        explicit: true,
        viewport_was: None,
    });
    let mk_rev = |scope: Option<&str>, key: &str, vp: &str| Reveal {
        scope: scope.map(str::to_owned), key: key.into(), highlight: None,
        viewport: vp.into(), center: true, align: None, detach: false, at_end: false, focus: false,
    };
    reqs.reveals.push(mk_rev(Some("scope-a"), "row-260", &vp_a_path));
    reqs.reveals.push(mk_rev(Some("scope-b"), "row-270", &vp_a_path));
    reqs.reveals.push(mk_rev(None, "row-280", "scope-b/vp-b"));
    reqs.glide_reveal = GlideRevealState::Approaching {
        id: vp_a_id, viewport: vp_a_path.clone(),
        reveal: ScrollReveal::center(Some("scope-a".into()), "row-320".into(), true),
        detached: false, estimated_end: 0.0, passes_left: 4, launch_frame: None,
    };
    let tree = &rt.core().tree;
    assert!(row_matches_reveal(tree, rows[260].row_slot as usize, Some("scope-a"), "row-260", None));
    assert!(!row_matches_reveal(tree, rows[260].row_slot as usize, Some("scope-b"), "row-260", None));
    // Do not pre-pin 150 so the nested `Keep.path` match (`title-150`) is genuinely exercised.
    let mut pinned = vec![200];
    merge_scroll_request_pins(tree, list_idx, &rows, &vp_a_path, &reqs, &mut pinned);
    assert_eq!(pinned, vec![150, 180, 200, 210, 260, 320]);
    // Verify deduplication separately (idempotent re-merge and pre-existing duplicate targets).
    merge_scroll_request_pins(tree, list_idx, &rows, &vp_a_path, &reqs, &mut pinned);
    assert_eq!(pinned, vec![150, 180, 200, 210, 260, 320]);
    let mut dup_pinned = vec![150, 200, 260];
    merge_scroll_request_pins(tree, list_idx, &rows, &vp_a_path, &reqs, &mut dup_pinned);
    assert_eq!(dup_pinned, vec![150, 180, 200, 210, 260, 320]);
}

#[test]
fn headless_frame_completes_eager_scroll_cull_overscan_in_one_frame() {
    let count = 1_000usize;
    let vp_h = 340.0_f32;
    let (mut culled, _reference) = paired_runtimes(make_list_state(count), (960.0, vp_h));
    let vp_id = viewport_id(&culled);
    assert!(!culled.core().uses_wall_clock_budgets());

    // Simulate a truncated overscan slice at row 500 (zero budget, zero extra rows), then step
    // one headless frame: it must finish the entire overscan band without yielding on wall time.
    let jump = 500.0 * ROW_H;
    culled.core_mut().scroll.scrolls.entry(vp_id).or_default().offset = f64::from(jump);
    assert!(culled.core_mut().materialize_eager_scroll_culls_within(Duration::ZERO, 0));
    assert!(culled.core().commit.eager_scroll_cull.has_incomplete_overscan());

    let busy = culled.frame(DT);
    assert!(!culled.core().commit.eager_scroll_cull.has_incomplete_overscan());
    assert!(
        !busy && culled.animating_reasons().is_empty(),
        "headless overscan drain must settle in 1 frame, got busy={busy} reasons={:?}",
        culled.animating_reasons(),
    );

    // Jumping directly to row 900 must likewise complete overscan in one headless frame.
    culled.update_if(|_, tx| {
        tx.scroll_to_y("vp", 900.0 * ROW_H);
        tx.instant();
        false
    });
    let jump_busy = culled.frame(DT);
    assert!(!culled.core().commit.eager_scroll_cull.has_incomplete_overscan());
    assert!(
        !jump_busy && culled.animating_reasons().is_empty(),
        "headless scroll jump must settle overscan in 1 frame, got busy={jump_busy} reasons={:?}",
        culled.animating_reasons(),
    );
}
