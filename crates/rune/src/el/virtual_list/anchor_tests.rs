//! Unit and headless `Runtime` tests for [`ScrollAnchor`], [`VirtualList::splice_keys`],
//! wide `f64` coordinate rebasing, prepend stability, late height growth above the anchor
//! (0.0 device-pixel drift), streaming tail pin/unpin, XY widest-row horizontal range, and
//! keyed focus/selection preservation across splices.

use std::borrow::Cow;

use super::*;
use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, WheelEvent, col, el, text};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    for _ in 0..32 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

fn element_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> crate::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("expected live element keyed {key:?}"))
}

fn rect_quad_y<S: 'static>(rt: &Runtime<S>, key: &str, scale: f32) -> f32 {
    let e = element_by_key(rt, key);
    let [x, y, w, h] = e.rect.map(|v| v * scale);
    rt.instances
        .iter()
        .find(|q| {
            let [a, b, c, d] = q.rect;
            q.kind() == Some(crate::render::Kind::Rect)
                && ((a + c * 0.5) - (x + w * 0.5)).abs() < 2.0
                && ((b + d * 0.5) - (y + h * 0.5)).abs() < 2.0
        })
        .unwrap_or_else(|| panic!("expected rect quad for {key:?}"))
        .rect[1]
}

#[test]
fn scroll_anchor_capture_resolve_and_viewport_conversions() {
    let mut idx = RowExtentIndex::with_gap(10, 40.0, 5.0);
    idx.set_extent(2, 100.0);
    // Row 0: 0..40, row 1: 45..85, row 2: 90..190, row 3: 195..235 (with pad_start = 10 -> +10).
    let cam = 128.5; // 28.5 pt into row 2 (which starts at 10 + 90 = 100.0).
    let anchor = ScrollAnchor::capture(&idx, cam, 10.0, |r| Some(format!("row-{r}"))).unwrap();
    assert_eq!(anchor.key(), "row-2");
    assert_eq!(anchor.local_offset(), 28.5);
    assert_eq!(anchor.viewport_relative_start(), -28.5);

    let round = ScrollAnchor::from_viewport_offset("row-2", anchor.viewport_relative_start());
    assert_eq!(round, anchor);

    // Prepend 3 rows (2 default 40pt + 1 explicit 75pt) + 3 gaps of 5pt = 170pt shift.
    idx.prepend([None, Some(75.0), None]);
    let new_cam = anchor.resolve(&idx, 10.0, |k| (k == "row-2").then_some(5)).unwrap();
    assert_eq!(new_cam, cam + 170.0);
    assert_eq!(anchor.delta(&idx, 10.0, cam, |k| (k == "row-2").then_some(5)), 170.0);

    // Late height growth on row 1 (above row-2 at index 5) shifts camera by exact growth.
    idx.set_extent(1, 200.0); // +125.0 pt
    let after_grow = anchor.resolve(&idx, 10.0, |k| (k == "row-2").then_some(5)).unwrap();
    assert_eq!(after_grow, cam + 170.0 + 125.0);

    // Negative local_offset when row starts below viewport top (inside pad_start).
    let top_anchor = ScrollAnchor::capture(&idx, 2.0, 10.0, |r| Some(format!("r{r}"))).unwrap();
    assert_eq!(top_anchor.local_offset(), -8.0);
    assert_eq!(top_anchor.viewport_relative_start(), 8.0);

    // Non-finite values sanitize to 0.0.
    assert_eq!(ScrollAnchor::new("k", f64::NAN).local_offset(), 0.0);
    assert_eq!(ScrollAnchor::from_viewport_offset("k", f64::INFINITY).local_offset(), 0.0);
    assert_eq!(ScrollAnchor::from_viewport_offset("k", -0.0).local_offset().to_bits(), 0.0_f64.to_bits());
}

#[test]
fn splice_keys_preserves_anchor_heights_focus_and_selection_keys() {
    let mut v = VirtualList { viewport: 100.0, pad_top: 12.0, ..Default::default() };
    v.set_estimate(20.0);
    v.set_gap(4.0);
    v.set_keys((0..20).map(|i| format!("r{i}")).collect(), 1, None);
    v.set_height("r5", 50.0);
    v.set_height("r10", 60.0);
    v.set_no_anchor("r0", true);
    v.focused_row = Some("r10".into());
    v.selected_row = Some("r12".into());
    v.select(v.pad_start_f64() + v.prefix(8) + 7.5, false, None);

    let cam = v.pad_start_f64() + v.prefix(8) + 7.5;
    let old_r8_local = v.local_row_offset(8, cam);
    assert_eq!(old_r8_local, -7.5);
    assert_eq!(v.local_row_bounds(8, cam), Some((-7.5, 12.5)));
    assert_eq!(v.capture_anchor(cam), Some(ScrollAnchor::new("r8", 7.5)));
    assert_eq!(v.extent_index().len(), 20);

    // Duplicate against surviving row or within replacement is rejected without mutation.
    assert!(v.splice_keys(1..2, vec!["r10".into()], None, 2, Some(cam)).is_none());
    assert!(v.splice_keys(1..2, vec!["x".into(), "x".into()], None, 2, Some(cam)).is_none());
    assert!(v.splice_keys(std::ops::Range { start: 10, end: 5 }, vec![], None, 2, Some(cam)).is_none());
    assert!(v.splice_keys(0..21, vec![], None, 2, Some(cam)).is_none());
    assert!(v.splice_keys(0..0, vec!["x".into()], Some(&[]), 2, Some(cam)).is_none());
    assert_eq!(v.keys.len(), 20);

    // Re-inserting the same key being removed in `range` is valid.
    assert!(v.splice_keys(1..2, vec!["r1".into()], Some(&[Some(30.0)]), 2, Some(cam)).is_some());
    assert_eq!(v.height("r1"), 30.0);

    // Prepend 3 variable-height rows: anchor stays on r8 at exact within-row offset 7.5.
    let cam = v.pad_start_f64() + v.prefix(8) + 7.5;
    let prep_exts = [Some(100.0), None, Some(45.0)];
    let anchor = v
        .prepend_keys(vec!["p0".into(), "p1".into(), "p2".into()], Some(&prep_exts), 3, Some(cam))
        .expect("unique prepend")
        .expect("visible anchor");
    assert_eq!(anchor, ScrollAnchor::new("r8", 7.5));
    let new_cam = v.resolve_anchor(&anchor).expect("r8 survives");
    // Added: (100 + 4) + (20 + 4) + (45 + 4) = 177.0.
    assert_eq!(new_cam - cam, 177.0);
    assert_eq!(v.local_row_offset(v.index_of("r8").unwrap(), new_cam), -7.5);

    // Measured heights, no_anchor flag, keyed focus, and selection key survive shifted indices.
    assert_eq!(v.index_of("r5"), Some(8));
    assert_eq!(v.height("r5"), 50.0);
    assert_eq!(v.index_of("r10"), Some(13));
    assert_eq!(v.height("r10"), 60.0);
    assert_eq!(v.focused_row.as_deref(), Some("r10"));
    assert_eq!(v.selected_row.as_deref(), Some("r12"));
    assert_eq!(v.index_of(v.focused_row.as_deref().unwrap()), Some(13));
    assert_eq!(v.index_of(v.selected_row.as_deref().unwrap()), Some(15));
    assert!(v.is_row_no_anchor(v.index_of("r0").unwrap()));

    // Mid-list delete removing r8 promotes surviving r9 inside the viewport as anchor.
    let r8_idx = v.index_of("r8").unwrap();
    let r9_before = v.pad_start_f64() + v.prefix(r8_idx + 1);
    let mid_anchor = v
        .splice_keys(r8_idx..r8_idx + 1, Vec::new(), None, 4, Some(new_cam))
        .expect("valid delete")
        .expect("r9 survives in viewport");
    assert_eq!(mid_anchor.key(), "r9");
    assert_eq!(mid_anchor.local_offset(), new_cam - r9_before);

    // Mid-list insert strictly below the viewport keeps anchor delta at 0.0.
    let tail_cam = v.resolve_anchor(&mid_anchor).unwrap();
    let tail_pos = v.keys.len() - 1;
    let below_anchor = v
        .splice_keys(tail_pos..tail_pos, vec!["below".into()], Some(&[Some(300.0)]), 5, Some(tail_cam))
        .unwrap()
        .unwrap();
    assert_eq!(v.resolve_anchor(&below_anchor).unwrap(), tail_cam);
}

#[test]
fn runtime_wide_f64_origin_rebasing_distinguishes_one_pt_rows_and_wheel_steps_past_320m() {
    // 10,000 rows * 32,000 pt = 320,000,000 pt (same logical offset as 10M * 32 pt, where
    // `f32` ULP is 32.0 pt!), followed by consecutive 1.0-pt rows and 32.0-pt tail rows.
    const LEAD_ROWS: usize = 10_000;
    const LEAD_H: f32 = 32_000.0;
    const ONE_PT_ROWS: usize = 20;
    const TAIL_ROWS: usize = 20;
    const TOTAL_ROWS: usize = LEAD_ROWS + ONE_PT_ROWS + TAIL_ROWS;
    const BASE_Y: f64 = (LEAD_ROWS as f64) * (LEAD_H as f64); // 320,000,000.0

    struct S {
        clicked: Vec<String>,
    }

    fn row_h(i: usize) -> f32 {
        if i < LEAD_ROWS {
            LEAD_H
        } else if i < LEAD_ROWS + ONE_PT_ROWS {
            1.0
        } else {
            32.0
        }
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().key("scroll").size(240.0, 120.0).scroll(ScrollSpec::default()).child(
            col()
                .key("rows")
                .w_full()
                .growth(GrowthSpec::default())
                .instant_changes()
                .virtual_overscan(0.0, 0.0)
                .virtual_rows_version(1u32)
                .virtual_rows(
                    TOTAL_ROWS,
                    32.0,
                    |_: &S, i| format!("r{i}").into(),
                    |_: &S, i| {
                        let key = format!("r{i}");
                        let h = row_h(i);
                        el().w_full()
                            .h(h)
                            .fill(Color::WHITE)
                            .on_press(move |s: &mut S| s.clicked.push(key.clone()))
                    },
                )
                .virtual_row_heights(|_: &S, i| row_h(i))
                .virtual_row_heights_version(1u32),
        )
    }

    let mut rt = Runtime::new(S { clicked: Vec::new() }, view, (240.0, 120.0), Env::new(true, 1.0));
    settle(&mut rt);
    // Settle lazy initial reconciliation via `ExactNeed::All` before asserting exact scroll max.
    rt.update(|_, tx| tx.scroll_to_y("scroll", 0.0));
    settle(&mut rt);

    // Authoritative max_y preserves exact f64 precision far beyond 2^24 pt.
    let expected_total = BASE_Y + (ONE_PT_ROWS as f64) * 1.0 + (TAIL_ROWS as f64) * 32.0;
    let (_, max_y) = rt.scroll_max_f64("scroll").expect("scroll max");
    assert_eq!(max_y, expected_total - 120.0);

    // Jump straight to 320,000,000.0 pt where the consecutive 1-pt rows begin.
    rt.update(|_, tx| tx.scroll_to_y_f64("scroll", BASE_Y));
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("scroll"), Some((0.0, BASE_Y)));
    assert!(rt.commit.virtuals()["scroll/rows"].is_rebased(), "expected rebased virtual window");

    let r0 = element_by_key(&rt, &format!("r{LEAD_ROWS}"));
    let r1 = element_by_key(&rt, &format!("r{}", LEAD_ROWS + 1));
    let r2 = element_by_key(&rt, &format!("r{}", LEAD_ROWS + 2));
    assert_eq!(r0.rect[1], 0.0);
    assert_eq!(r1.rect[1], 1.0);
    assert_eq!(r2.rect[1], 2.0);
    assert_eq!(r1.rect[1] - r0.rect[1], 1.0);
    assert_eq!(r2.rect[1] - r1.rect[1], 1.0);

    // Hit-test clicks distinguish adjacent 1-pt rows at y = 320,000,000 pt.
    rt.pointer_move(40.0, 1.5);
    rt.pointer_down(40.0, 1.5);
    rt.pointer_up(40.0, 1.5);
    rt.frame(0.0);
    assert_eq!(rt.state.clicked.last().map(String::as_str), Some("r10001"));

    // A single 1-pt wheel step moves the logical f64 camera origin and painted row Y by exact 1 pt.
    rt.wheel_event(WheelEvent::new(0.0, -1.0).at(40.0, 40.0).precise(true));
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("scroll"), Some((0.0, BASE_Y + 1.0)));

    let r1_after = element_by_key(&rt, &format!("r{}", LEAD_ROWS + 1));
    let r2_after = element_by_key(&rt, &format!("r{}", LEAD_ROWS + 2));
    assert_eq!(r1_after.rect[1], 0.0, "1-pt wheel step must shift r10001 from 1.0 to 0.0");
    assert_eq!(r2_after.rect[1], 1.0, "1-pt wheel step must shift r10002 from 2.0 to 1.0");

    // Clicking the same viewport coordinate (y = 1.5) now hits the next 1-pt row (`r10002`).
    rt.pointer_move(40.0, 1.5);
    rt.pointer_down(40.0, 1.5);
    rt.pointer_up(40.0, 1.5);
    rt.frame(0.0);
    assert_eq!(rt.state.clicked.last().map(String::as_str), Some("r10002"));
}

#[test]
fn runtime_prepend_and_late_height_growth_above_anchor_have_zero_device_pixel_drift() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    const SCALE: f32 = 2.0;

    struct Row {
        key: String,
        h: f32,
    }
    struct S {
        rows: Vec<Row>,
        version: u64,
        h_version: u64,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("scroll").size(260.0, 220.0).scroll(ScrollSpec::default()).child(
            col()
                .key("rows")
                .w_full()
                .growth(GrowthSpec::default())
                .instant_changes()
                .virtual_rows_version(s.version)
                .virtual_rows(
                    s.rows.len(),
                    40.0,
                    |s: &S, i| Cow::Borrowed(s.rows[i].key.as_str()),
                    |s: &S, i| {
                        let r = &s.rows[i];
                        let row = col().w_full().h(r.h);
                        if r.key == "r30" {
                            row.child(el().key("probe").size(20.0, 12.0).absolute(10.0, 20.0).fill(Color::WHITE))
                        } else {
                            row
                        }
                    },
                )
                .virtual_row_heights(|s: &S, i| s.rows[i].h)
                .virtual_row_heights_version(s.h_version),
        )
    }

    let rows: Vec<Row> = (0..80)
        .map(|i| Row { key: format!("r{i}"), h: 36.0 + (i % 4) as f32 * 8.0 })
        .collect();
    let mut rt = Runtime::new(S { rows, version: 0, h_version: 0 }, view, (260.0, 220.0), Env::new(true, SCALE));
    settle(&mut rt);

    // Position r30 partially scrolled off-screen (13.5 pt down inside r30) via ScrollAnchor.
    rt.update(|_, tx| tx.scroll_to_anchor(ScrollAnchor::new("r30", 13.5)));
    settle(&mut rt);

    let y0_px = rect_quad_y(&rt, "probe", SCALE);
    let r30_y0 = element_by_key(&rt, "r30").rect[1];
    assert_eq!(r30_y0, -13.5);

    // 1. Prepend 15 variable-height rows above the viewport -> 0.0 device-pixel drift.
    rt.update(|s, _| {
        let prep: Vec<Row> = (0..15)
            .map(|i| Row { key: format!("pre-{i}"), h: 28.0 + (i % 5) as f32 * 17.0 })
            .collect();
        s.rows.splice(0..0, prep);
        s.version += 1;
        s.h_version += 1;
    });
    settle(&mut rt);
    assert_eq!(rect_quad_y(&rt, "probe", SCALE) - y0_px, 0.0, "prepend drifted probe");
    assert_eq!(element_by_key(&rt, "r30").rect[1], r30_y0);

    // 2. Late image/math load growing an offscreen row AND a mounted row strictly above r30 -> 0.0 px drift.
    rt.update(|s, _| {
        s.rows[2].h += 240.0; // offscreen above anchor
        let r28 = s.rows.iter().position(|r| r.key == "r28").unwrap();
        s.rows[r28].h += 112.5; // mounted above anchor
        s.h_version += 1;
    });
    settle(&mut rt);
    assert_eq!(rect_quad_y(&rt, "probe", SCALE) - y0_px, 0.0, "late height growth drifted probe");
    assert_eq!(element_by_key(&rt, "r30").rect[1], r30_y0);
}

#[test]
fn runtime_streaming_tail_keeps_bottom_pin_until_user_scrolls_away() {
    struct S {
        count: usize,
        tail_h: f32,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("scroll").size(240.0, 200.0).scroll(ScrollSpec::stick_bottom()).child(
            col()
                .key("rows")
                .w_full()
                .growth(GrowthSpec::default())
                .instant_changes()
                .virtual_rows_append_only()
                .virtual_rows(
                    s.count,
                    32.0,
                    |_: &S, i| format!("m{i}").into(),
                    |s: &S, i| {
                        let h = if i + 1 == s.count { s.tail_h } else { 32.0 };
                        el().w_full().h(h).child(text(format!("msg {i}")))
                    },
                ),
        )
    }

    let mut rt = Runtime::new(S { count: 40, tail_h: 32.0 }, view, (240.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);
    assert_eq!(rt.scroll_pinned("scroll"), Some(true));
    assert_eq!(rt.scroll_at_bottom("scroll"), Some(true));

    // Appending while following keeps bottom pin active.
    rt.update(|s, _| {
        s.count += 10;
        s.tail_h = 80.0;
    });
    settle(&mut rt);
    assert_eq!(rt.scroll_pinned("scroll"), Some(true));
    assert_eq!(rt.scroll_at_bottom("scroll"), Some(true));

    // User wheel scrolls up -> immediately unpins.
    rt.wheel_event(WheelEvent::new(0.0, 180.0).at(50.0, 50.0).precise(true));
    settle(&mut rt);
    assert_eq!(rt.scroll_pinned("scroll"), Some(false));

    let anchored = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref().is_some_and(|k| k.starts_with('m')) && e.visible[3] > 0.0)
        .expect("visible message after scrolling up");
    let anchored_key = anchored.key.clone().unwrap();
    let anchored_y = anchored.rect[1];
    let offset_before = rt.scroll_offset_f64("scroll").unwrap().1;

    // Further tail streaming appends and tail growth leave user unpinned and anchored in place.
    rt.update(|s, _| {
        s.count += 15;
        s.tail_h = 160.0;
    });
    settle(&mut rt);
    assert_eq!(rt.scroll_pinned("scroll"), Some(false));
    assert_eq!(rt.scroll_offset_f64("scroll").unwrap().1, offset_before);
    assert_eq!(element_by_key(&rt, &anchored_key).rect[1], anchored_y);

    // Explicit jump to bottom re-engages bottom pin.
    rt.update(|_, tx| tx.scroll_to_bottom_instant("scroll"));
    settle(&mut rt);
    assert_eq!(rt.scroll_pinned("scroll"), Some(true));
    assert_eq!(rt.scroll_at_bottom("scroll"), Some(true));
}

#[test]
fn runtime_scroll_xy_preserves_widest_entering_diff_row_horizontal_range() {
    struct S;
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().key("vp").size(300.0, 200.0).scroll_xy().child(
            col()
                .key("diff")
                .growth(GrowthSpec::default())
                .instant_changes()
                .virtual_overscan(0.25, 0.1)
                .virtual_rows_version(1u32)
                .virtual_rows(
                    120,
                    24.0,
                    |_: &S, i| format!("line-{i}").into(),
                    |_: &S, i| {
                        let w = if i == 80 { 1_400.0 } else { 200.0 };
                        el().size(w, 24.0).fill(Color::WHITE)
                    },
                ),
        )
    }

    let mut rt = Runtime::new(S, view, (300.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);
    assert_eq!(rt.scroll_max_f64("vp").unwrap().0, 0.0, "initially only 200pt rows are mounted");

    let rebuilds_before = rt.stats.rebuilds;
    rt.update_if(|_, tx| {
        tx.scroll_to_y_f64("vp", 80.0 * 24.0);
        false
    });
    settle(&mut rt);

    assert_eq!(rt.stats.rebuilds, rebuilds_before, "scroll_xy remount stays on Remount fast path");
    assert!(rt.find("line-80").is_some(), "wide diff row must be mounted");
    let max_x = rt.scroll_max_f64("vp").unwrap().0;
    assert!(
        (max_x - 1_100.0).abs() < 1.0,
        "outer solve must widen horizontal scroll range to 1400 - 300 = 1100, got {max_x}"
    );
}
