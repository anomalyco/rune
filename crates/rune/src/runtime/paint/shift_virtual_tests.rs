//! Paint-keep and scroll-shift tests for `virtual_rows` across mounted-window moves,
//! `SCENE_ORIGIN_SPAN` steps, `VIRTUAL_REBASE_THRESHOLD` rebasing, prepend/remove/height
//! mutations, nested row subtrees, and `virtual_sticky_headers`.

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use crate::el::virtual_list::SCENE_ORIGIN_SPAN;
use crate::{
    Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, TextStyle, WheelEvent, col, el, oklch,
    row, text,
};

fn first_row_index<S: 'static>(rt: &Runtime<S>, prefix: &str) -> Option<usize> {
    rt.elements()
        .iter()
        .find_map(|e| {
            if e.exiting {
                return None;
            }
            e.key.as_deref()?.strip_prefix(prefix)?.parse().ok()
        })
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    for _ in 0..40 {
        if !rt.frame(1.0 / 120.0) {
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

fn list_is_rebased<S: 'static>(rt: &Runtime<S>, list_key: &str) -> bool {
    let suffix = format!("/{list_key}");
    rt.commit
        .virtuals
        .iter()
        .find(|(path, _)| path.as_str() == list_key || path.ends_with(&suffix))
        .is_some_and(|(_, v)| v.is_rebased())
}

fn list_window_range<S: 'static>(rt: &Runtime<S>, list_key: &str) -> std::ops::Range<usize> {
    let suffix = format!("/{list_key}");
    rt.commit
        .virtuals
        .iter()
        .find(|(path, _)| path.as_str() == list_key || path.ends_with(&suffix))
        .map_or(0..0, |(_, v)| v.range.clone())
}

#[test]
fn virtual_rows_window_moves_copy_surviving_rows_and_match_fresh_across_scales() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    const ROW_H: f32 = 128.0;
    const VIEW_H: f32 = 512.0;
    const ROWS: usize = 200;
    const CELLS: usize = 6;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_overscan(2.0, 1.75)
            .virtual_rows(
                ROWS,
                ROW_H,
                |_: &(), at| format!("r{at}").into(),
                |_: &(), at| {
                    let cells = (0..CELLS).map(|c| {
                        col()
                            .w(48.0)
                            .child(text(format!("{at}.{c}")).font(TextStyle::new(10.0, 400.0)))
                    });
                    row().w_full().h(ROW_H).px(8.0).gap(6.0).children(cells)
                },
            );
        col().w_full().h_full().child(
            col()
                .key("table")
                .w_full()
                .h(VIEW_H)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    for scale in [1.0_f32, 1.25, 1.5, 2.0, 3.0] {
        // Phase 1: debug verify mode checks every copied subtree against fresh paint.
        let mut verify_rt = Runtime::new((), view, (390.0, VIEW_H), Env::new(true, scale));
        settle(&mut verify_rt);

        let mut prev_first = first_row_index(&verify_rt, "r");
        let mut prev_origin = list_scene_origin(&verify_rt, "rows");
        let mut verify_window_moves = 0usize;
        for step in 0..70 {
            let delta = if step < 50 { -128.0 } else { 128.0 };
            verify_rt.wheel(195.0, VIEW_H * 0.5, delta);
            verify_rt.frame(1.0 / 120.0);
            #[cfg(debug_assertions)]
            assert_eq!(
                verify_rt.paint.keep.or_init().verify_mismatches, 0,
                "scale={scale} step={step}: debug verify mismatch"
            );
            assert_eq!(
                verify_rt.paint_keep_mismatches(), 0,
                "scale={scale} step={step}: unified paint_keep_mismatches"
            );
            let now_first = first_row_index(&verify_rt, "r");
            let now_origin = list_scene_origin(&verify_rt, "rows");
            if now_first != prev_first && now_origin == prev_origin {
                verify_window_moves += 1;
                assert!(
                    verify_rt.paint.keep.or_init().last_kept * 2 >= verify_rt.stats.layout_nodes,
                    "scale={scale} step={step}: verify mode should copy surviving rows on window move ({prev_first:?} -> {now_first:?}), got {} of {}",
                    verify_rt.paint.keep.or_init().last_kept,
                    verify_rt.stats.layout_nodes
                );
            }
            prev_first = now_first;
            prev_origin = now_origin;
        }
        assert!(
            verify_window_moves >= 8,
            "scale={scale}: expected >=8 non-step window moves in verify phase, got {verify_window_moves}"
        );

        // Phase 2: force_copy execution vs fresh unskipped paint, crossing SCENE_ORIGIN_SPAN.
        let mut rt = Runtime::new((), view, (390.0, VIEW_H), Env::new(true, scale));
        let mut fresh = Runtime::new((), view, (390.0, VIEW_H), Env::new(true, scale));
        settle(&mut rt);
        settle(&mut fresh);
        rt.paint.keep.or_insert().force_copy = true;

        let mut prev_first = first_row_index(&rt, "r");
        let mut prev_origin = list_scene_origin(&rt, "rows");
        let mut down_window_moves = 0usize;
        let mut up_window_moves = 0usize;
        let mut saw_origin_step = false;
        for step in 0..85 {
            let delta = if step < 60 { -128.0 } else { 128.0 };
            rt.wheel(195.0, VIEW_H * 0.5, delta);
            rt.frame(1.0 / 120.0);
            fresh.wheel(195.0, VIEW_H * 0.5, delta);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 120.0);

            super::tests::assert_matches_fresh(
                &mut rt,
                &mut fresh,
                &format!("window-move scale={scale} step={step}"),
            );

            // Check every mounted row sits at its exact content offset minus scroll offset.
            let scroll_y = rt.scroll_offset_f64("table").map_or(0.0, |(_, y)| y);
            for e in rt.elements() {
                if e.exiting {
                    continue;
                }
                if let Some(at) = e.key.as_deref().and_then(|k| k.strip_prefix('r')?.parse::<usize>().ok()) {
                    let expected_y = at as f64 * f64::from(ROW_H) - scroll_y;
                    assert!(
                        (expected_y - f64::from(e.rect[1])).abs() < 0.05,
                        "scale={scale} step={step} row r{at}: expected y={expected_y}, got {}",
                        e.rect[1]
                    );
                }
            }

            // Parent-deduplicated InhCold stays compact across window moves and scroll shifts.
            assert!(
                rt.paint.inh_cold.len() <= 16,
                "scale={scale} step={step}: inh_cold grew to {}",
                rt.paint.inh_cold.len()
            );

            let now_first = first_row_index(&rt, "r");
            let now_origin = list_scene_origin(&rt, "rows");
            if now_origin != prev_origin {
                saw_origin_step = true;
            } else if now_first != prev_first {
                if step < 60 {
                    down_window_moves += 1;
                } else {
                    up_window_moves += 1;
                }
                assert!(
                    rt.paint.keep.or_init().last_kept * 2 >= rt.stats.layout_nodes,
                    "scale={scale} step={step}: expected surviving rows copied on window move ({prev_first:?} -> {now_first:?}), got {} of {}",
                    rt.paint.keep.or_init().last_kept,
                    rt.stats.layout_nodes
                );
            }
            prev_first = now_first;
            prev_origin = now_origin;
        }
        assert!(
            saw_origin_step,
            "scale={scale}: scroll must cross at least one SCENE_ORIGIN_SPAN ({SCENE_ORIGIN_SPAN}) step"
        );
        assert!(
            down_window_moves >= 8,
            "scale={scale}: expected >=8 downward non-step window moves, got {down_window_moves}"
        );
        assert!(
            up_window_moves >= 2,
            "scale={scale}: expected >=2 upward non-step window moves, got {up_window_moves}"
        );
    }
}

#[test]
fn virtual_rows_rebased_past_threshold_copies_surviving_rows_across_window_moves() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    const ROW_H: f32 = 64.0;
    const VIEW_H: f32 = 512.0;
    const ROWS: usize = 4_000; // 256,000 pt > VIRTUAL_REBASE_THRESHOLD (131,072 pt)

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            // Keep the 2.0 vp window this test's >=50% surviving-node copy ratio expects.
            .virtual_overscan(2.0, 1.75)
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
            );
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
        let mut rt = Runtime::new((), view, (360.0, VIEW_H), Env::new(true, scale));
        let mut fresh = Runtime::new((), view, (360.0, VIEW_H), Env::new(true, scale));
        let jump_and_settle = |r: &mut Runtime<()>| {
            r.set_wheel_glide(false);
            settle(r);
            r.update(|_, tx| tx.scroll_to_instant_f64("table", 0.0, 160_000.0));
            settle(r);
        };
        jump_and_settle(&mut rt);
        jump_and_settle(&mut fresh);
        assert!(
            list_is_rebased(&rt, "rows"),
            "scale={scale}: list at 160,000 pt must be rebased"
        );
        rt.paint.keep.or_insert().force_copy = true;

        let mut prev_first = first_row_index(&rt, "r");
        let mut prev_origin = list_scene_origin(&rt, "rows");
        let mut copied_window_moves = 0usize;
        let mut saw_origin_step = false;
        for step in 0..55 {
            rt.wheel_event(WheelEvent::new(0.0, -128.0).at(180.0, VIEW_H * 0.5).notch(true));
            rt.frame(1.0 / 120.0);
            fresh.wheel_event(WheelEvent::new(0.0, -128.0).at(180.0, VIEW_H * 0.5).notch(true));
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 120.0);

            assert!(list_is_rebased(&rt, "rows"), "scale={scale} step={step}: must remain rebased");
            super::tests::assert_matches_fresh(
                &mut rt,
                &mut fresh,
                &format!("rebased scale={scale} step={step}"),
            );

            let scroll_y = rt.scroll_offset_f64("table").map_or(0.0, |(_, y)| y);
            for e in rt.elements() {
                if e.exiting {
                    continue;
                }
                if let Some(at) = e.key.as_deref().and_then(|k| k.strip_prefix('r')?.parse::<usize>().ok()) {
                    let expected_y = at as f64 * f64::from(ROW_H) - scroll_y;
                    assert!(
                        (expected_y - f64::from(e.rect[1])).abs() < 0.05,
                        "scale={scale} step={step} row r{at}: expected y={expected_y}, got {}",
                        e.rect[1]
                    );
                }
            }

            let now_first = first_row_index(&rt, "r");
            let now_origin = list_scene_origin(&rt, "rows");
            if now_origin != prev_origin {
                saw_origin_step = true;
            } else if now_first != prev_first {
                copied_window_moves += 1;
                assert!(
                    rt.paint.keep.or_init().last_kept * 2 >= rt.stats.layout_nodes,
                    "rebased scale={scale} step={step}: expected surviving rows copied on window move ({prev_first:?} -> {now_first:?}), got {} of {}",
                    rt.paint.keep.or_init().last_kept,
                    rt.stats.layout_nodes
                );
            }
            prev_first = now_first;
            prev_origin = now_origin;
        }
        assert!(saw_origin_step, "scale={scale}: rebased scroll must cross a SCENE_ORIGIN_SPAN step");
        assert!(
            copied_window_moves >= 6,
            "scale={scale}: expected >=6 copied rebased window moves, got {copied_window_moves}"
        );
    }
}

#[test]
fn virtual_rows_prepend_remove_and_dynamic_height_keep_anchor_and_match_fresh() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    const VIEW_H: f32 = 400.0;

    #[derive(Clone)]
    struct State {
        ids: Vec<u64>,
        heights: Vec<f32>,
        next_id: u64,
        version: u64,
    }

    impl State {
        fn initial() -> Self {
            Self {
                ids: (0..220).collect(),
                heights: vec![64.0; 220],
                next_id: 220,
                version: 1,
            }
        }
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .instant_changes()
            .virtual_overscan(2.0, 1.75)
            .virtual_rows(
                s.ids.len(),
                64.0,
                |s: &State, i| format!("item-{}", s.ids[i]).into(),
                |s: &State, i| {
                    let id = s.ids[i];
                    let h = s.heights[i];
                    col()
                        .w_full()
                        .h(h)
                        .px(8.0)
                        .fill(if id % 2 == 0 {
                            Color { r: 0.14, g: 0.15, b: 0.18, a: 1.0 }
                        } else {
                            Color { r: 0.18, g: 0.19, b: 0.22, a: 1.0 }
                        })
                        .child(text(format!("Row #{id} ({h:.0}pt)")).font(TextStyle::new(12.0, 400.0)))
                },
            )
            .virtual_rows_version(s.version)
            .virtual_row_heights(|s: &State, i| s.heights[i])
            .virtual_row_heights_version(s.version);
        col().w_full().h_full().child(
            col()
                .key("scroll")
                .w_full()
                .h(VIEW_H)
                .scroll(ScrollSpec { stick_bottom: false })
                .scroll_anchor()
                .child(list),
        )
    }

    let mut rt = Runtime::new(State::initial(), view, (360.0, VIEW_H), Env::new(true, 1.5));
    let mut fresh = Runtime::new(State::initial(), view, (360.0, VIEW_H), Env::new(true, 1.5));
    for r in [&mut rt, &mut fresh] {
        r.set_wheel_glide(false);
        settle(r);
        r.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 6_000.0));
        settle(r);
    }
    rt.paint.keep.or_insert().force_copy = true;

    let find_y = |r: &Runtime<State>, key: &str| -> f32 {
        r.elements()
            .iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("expected mounted row {key}"))
            .rect[1]
    };
    let visible_anchor = rt
        .elements()
        .into_iter()
        .find(|e| {
            !e.exiting
                && e.key.as_deref().is_some_and(|k| k.starts_with("item-"))
                && e.rect[1] >= 0.0
                && e.rect[1] < VIEW_H * 0.5
        })
        .expect("visible anchor row");
    let anchor_key = visible_anchor.key.unwrap();
    let anchor_y0 = visible_anchor.rect[1];

    // 1. Prepend 20 rows above the viewport: scroll anchor keeps anchor_key stationary.
    for r in [&mut rt, &mut fresh] {
        r.update(|s, _| {
            let mut new_ids = Vec::with_capacity(20 + s.ids.len());
            let mut new_h = Vec::with_capacity(20 + s.heights.len());
            for _ in 0..20 {
                new_ids.push(s.next_id);
                s.next_id += 1;
                new_h.push(72.0);
            }
            new_ids.extend_from_slice(&s.ids);
            new_h.extend_from_slice(&s.heights);
            s.ids = new_ids;
            s.heights = new_h;
            s.version += 1;
        });
    }
    rt.frame(1.0 / 120.0);
    fresh.paint.keep.or_insert().off_once = true;
    fresh.frame(1.0 / 120.0);
    super::tests::assert_matches_fresh(&mut rt, &mut fresh, "after prepend");
    assert!(
        (find_y(&rt, &anchor_key) - anchor_y0).abs() < 0.5,
        "prepend shifted anchored row {anchor_key}: {} vs {anchor_y0}",
        find_y(&rt, &anchor_key)
    );

    // 2. Remove 15 leading rows above the viewport: scroll anchor still holds anchor_key.
    for r in [&mut rt, &mut fresh] {
        r.update(|s, _| {
            s.ids.drain(0..15);
            s.heights.drain(0..15);
            s.version += 1;
        });
    }
    rt.frame(1.0 / 120.0);
    fresh.paint.keep.or_insert().off_once = true;
    fresh.frame(1.0 / 120.0);
    super::tests::assert_matches_fresh(&mut rt, &mut fresh, "after remove");
    assert!(
        (find_y(&rt, &anchor_key) - anchor_y0).abs() < 0.5,
        "remove shifted anchored row {anchor_key}: {} vs {anchor_y0}",
        find_y(&rt, &anchor_key)
    );

    // 3. Dynamically grow a mounted row's height below the anchor row.
    let target_id: u64 = anchor_key.strip_prefix("item-").unwrap().parse().unwrap();
    for r in [&mut rt, &mut fresh] {
        r.update(|s, _| {
            let idx = s.ids.iter().position(|&id| id == target_id).unwrap();
            s.heights[idx + 1] = 160.0;
            s.version += 1;
        });
    }
    rt.frame(1.0 / 120.0);
    fresh.paint.keep.or_insert().off_once = true;
    fresh.frame(1.0 / 120.0);
    super::tests::assert_matches_fresh(&mut rt, &mut fresh, "after dynamic height change");

    // 4. Subsequent scrolling across window moves resumes copying surviving rows cleanly.
    let mut prev_first = first_row_index(&rt, "item-");
    let mut prev_origin = list_scene_origin(&rt, "rows");
    let mut copied_moves = 0usize;
    for step in 0..35 {
        rt.wheel_event(WheelEvent::new(0.0, -100.0).at(180.0, VIEW_H * 0.5).notch(true));
        rt.frame(1.0 / 120.0);
        fresh.wheel_event(WheelEvent::new(0.0, -100.0).at(180.0, VIEW_H * 0.5).notch(true));
        fresh.paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 120.0);
        super::tests::assert_matches_fresh(&mut rt, &mut fresh, &format!("post-mutation step={step}"));

        let now_first = first_row_index(&rt, "item-");
        let now_origin = list_scene_origin(&rt, "rows");
        if now_first != prev_first && now_origin == prev_origin {
            copied_moves += 1;
            assert!(
                rt.paint.keep.or_init().last_kept * 2 >= rt.stats.layout_nodes,
                "post-mutation step={step}: expected surviving rows copied on window move, got {} of {}",
                rt.paint.keep.or_init().last_kept,
                rt.stats.layout_nodes
            );
        }
        prev_first = now_first;
        prev_origin = now_origin;
    }
    assert!(copied_moves >= 4, "expected >=4 copied window moves after mutations, got {copied_moves}");
}

#[test]
fn virtual_rows_sticky_headers_and_nested_subtrees_across_window_moves_match_fresh() {
    const VIEW_H: f32 = 320.0;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .px(8.0)
            .growth(GrowthSpec::default())
            .virtual_rows(
                300,
                40.0,
                |_: &(), i| format!("r{i}").into(),
                |_: &(), i| {
                    if i % 100 == 0 {
                        row()
                            .w_full()
                            .h(32.0)
                            .fill(oklch(0.28, 0.03, 250.0))
                            .sticky_top(0.0)
                            .child(text(format!("Section {}", i / 100)).font(TextStyle::new(13.0, 600.0)))
                    } else {
                        col().w_full().h(40.0).px(4.0).child(
                            row()
                                .w_full()
                                .h(36.0)
                                .gap(8.0)
                                .fill(oklch(0.18, 0.01, 250.0))
                                .child(el().size(12.0, 12.0).fill(oklch(0.65, 0.12, 220.0)))
                                .child(text(format!("Nested item {i}")).font(TextStyle::new(12.0, 400.0))),
                        )
                    }
                },
            )
            .virtual_sticky_headers([0, 100, 200])
            .virtual_overscan(1.0, 0.25);
        col().w_full().h_full().child(
            col()
                .key("scroll")
                .w_full()
                .h(VIEW_H)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    for scale in [1.0_f32, 1.5] {
        let mut rt = Runtime::new((), view, (360.0, VIEW_H), Env::new(true, scale));
        let mut fresh = Runtime::new((), view, (360.0, VIEW_H), Env::new(true, scale));
        rt.set_wheel_glide(false);
        fresh.set_wheel_glide(false);
        settle(&mut rt);
        settle(&mut fresh);
        rt.paint.keep.or_insert().force_copy = true;

        let mut prev_range = list_window_range(&rt, "rows");
        let mut prev_origin = list_scene_origin(&rt, "rows");
        let mut copied_window_moves = 0usize;
        let mut saw_sec0_stuck = false;
        let mut saw_sec1_stuck = false;
        let mut saw_origin_step = false;

        for step in 0..80 {
            let delta = if step < 60 { -100.0 } else { 100.0 };
            rt.wheel_event(WheelEvent::new(0.0, delta).at(180.0, VIEW_H * 0.5).notch(true));
            rt.frame(1.0 / 120.0);
            fresh.wheel_event(WheelEvent::new(0.0, delta).at(180.0, VIEW_H * 0.5).notch(true));
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 120.0);

            super::tests::assert_matches_fresh(
                &mut rt,
                &mut fresh,
                &format!("sticky scale={scale} step={step}"),
            );

            let scroll_y = rt.scroll_offset_f64("scroll").map_or(0.0, |(_, y)| y);
            if (600.0..3_200.0).contains(&scroll_y) {
                let hdr = rt
                    .elements()
                    .into_iter()
                    .find(|e| !e.exiting && e.key.as_deref() == Some("r0"))
                    .expect("section 0 sticky header must remain mounted");
                assert!(
                    hdr.rect[1].abs() < 0.5,
                    "scale={scale} step={step}: r0 should stick at y=0, got {}",
                    hdr.rect[1]
                );
                saw_sec0_stuck = true;
            }
            if (4_600.0..7_200.0).contains(&scroll_y) {
                let hdr = rt
                    .elements()
                    .into_iter()
                    .find(|e| !e.exiting && e.key.as_deref() == Some("r100"))
                    .expect("section 1 sticky header must remain mounted");
                assert!(
                    hdr.rect[1].abs() < 0.5,
                    "scale={scale} step={step}: r100 should stick at y=0, got {}",
                    hdr.rect[1]
                );
                saw_sec1_stuck = true;
            }

            let now_range = list_window_range(&rt, "rows");
            let now_origin = list_scene_origin(&rt, "rows");
            if now_origin != prev_origin {
                saw_origin_step = true;
            } else if now_range.start != prev_range.start {
                copied_window_moves += 1;
                let boundary_rows = 2 * ((delta.abs() / 40.0_f32).ceil() as usize + 1) + 1;
                let interior_surviving_rows = now_range
                    .clone()
                    .filter(|r| prev_range.contains(r) && r % 100 != 0)
                    .count()
                    .saturating_sub(boundary_rows);
                let min_copied = interior_surviving_rows * 4;
                assert!(
                    rt.paint.keep.or_init().last_kept >= min_copied && rt.paint.keep.or_init().last_kept >= 24,
                    "sticky scale={scale} step={step}: expected interior surviving nested rows copied on window move ({:?} -> {:?}), got {} (min {min_copied}, {} total)",
                    prev_range, now_range, rt.paint.keep.or_init().last_kept, rt.stats.layout_nodes
                );
            }
            prev_range = now_range;
            prev_origin = now_origin;
        }
        assert!(saw_sec0_stuck, "scale={scale}: expected section 0 header to stick");
        assert!(saw_sec1_stuck, "scale={scale}: expected section 1 header to stick past origin step");
        assert!(saw_origin_step, "scale={scale}: expected sticky scroll to cross SCENE_ORIGIN_SPAN");
        assert!(
            copied_window_moves >= 8,
            "scale={scale}: expected >=8 copied window moves with sticky headers, got {copied_window_moves}"
        );
    }
}

#[test]
fn virtual_rows_fractional_scales_shift_copy_with_nonzero_origin_and_match_fresh() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    const ROW_H: f32 = 48.0;
    const VIEW_H: f32 = 480.0;
    const ROWS: usize = 4_000; // 192,000 pt > VIRTUAL_REBASE_THRESHOLD (131,072 pt)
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
                            .w(68.0)
                            .child(text(format!("{at}:{c}")).font(TextStyle::new(11.0, 400.0)))
                    });
                    row().w_full().h(ROW_H).px(8.0).gap(6.0).fill(bg).children(cells)
                },
            );
        col().w_full().h_full().child(
            col()
                .key("table")
                .w_full()
                .h(VIEW_H)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    // Cover non-dyadic fractional scales (1.1x Windows, 1.8x macOS) alongside 1.25x, 1.5x, 2.0x
    // across three non-zero virtual origins: first SCENE_ORIGIN_SPAN (4,096 pt), half-quantum
    // boundary at 1.8x (32,768 pt), and rebased past VIRTUAL_REBASE_THRESHOLD (160,000 pt).
    for scale in [1.1_f32, 1.25, 1.5, 1.8, 2.0] {
        let mut saw_phase_err = false;
        for start_y in [6_000.0_f64, 34_800.0_f64, 160_000.0_f64] {
            let mut strict = Runtime::new((), view, (360.0, VIEW_H), Env::new(true, scale));
            let mut rt = Runtime::new((), view, (360.0, VIEW_H), Env::new(true, scale));
            let mut fresh = Runtime::new((), view, (360.0, VIEW_H), Env::new(true, scale));
            strict.set_paint_keep_strict(true);
            for r in [&mut strict, &mut rt, &mut fresh] {
                r.set_wheel_glide(false);
                settle(r);
                r.update(|_, tx| tx.scroll_to_instant_f64("table", 0.0, start_y));
                settle(r);
            }
            assert!(
                list_scene_origin(&rt, "rows") > 0.0,
                "scale={scale} start_y={start_y}: expected non-zero virtual_origin"
            );
            if start_y >= 160_000.0 {
                assert!(
                    list_is_rebased(&rt, "rows"),
                    "scale={scale} start_y={start_y}: expected rebased virtual list"
                );
            }
            rt.paint.keep.or_insert().force_copy = true;

            let mut prev_origin = list_scene_origin(&rt, "rows");
            let mut steady_steps = 0usize;
            let mut kept_total = 0usize;
            let mut nodes_total = 0usize;
            for step in 0..24 {
                let delta = if step < 18 { -60.0 } else { 60.0 };
                strict.wheel_event(WheelEvent::new(0.0, delta).at(180.0, VIEW_H * 0.5).notch(true));
                strict.frame(1.0 / 120.0);
                rt.wheel_event(WheelEvent::new(0.0, delta).at(180.0, VIEW_H * 0.5).notch(true));
                rt.frame(1.0 / 120.0);
                fresh.wheel_event(WheelEvent::new(0.0, delta).at(180.0, VIEW_H * 0.5).notch(true));
                fresh.paint.keep.or_insert().off_once = true;
                fresh.frame(1.0 / 120.0);

                assert_eq!(
                    strict.paint_keep_mismatches(),
                    0,
                    "scale={scale} start_y={start_y} step={step}: strict check_shifted mismatch"
                );
                let label = format!("fractional scale={scale} start_y={start_y} step={step}");
                super::tests::assert_matches_fresh(&mut rt, &mut fresh, &label);
                for (idx, (&d1, &d2)) in rt.paint.drawn.iter().zip(&fresh.paint.drawn).enumerate() {
                    assert_eq!(
                        d1[1], d2[1],
                        "{label}: drawn[{idx}].y must match bit-for-bit ({d1:?} vs {d2:?})"
                    );
                }
                assert!(
                    rt.paint.inh_cold.len() <= 16,
                    "{label}: inh_cold grew to {}",
                    rt.paint.inh_cold.len()
                );
                if rt.paint.inh_cold.iter().any(|c| c.snap_phase_err != 0.0) {
                    saw_phase_err = true;
                }

                let now_origin = list_scene_origin(&rt, "rows");
                if now_origin == prev_origin {
                    steady_steps += 1;
                    kept_total += rt.paint.keep.or_init().last_kept;
                    nodes_total += rt.stats.layout_nodes;
                }
                prev_origin = now_origin;
            }
            assert!(
                steady_steps >= 10,
                "scale={scale} start_y={start_y}: expected >=10 steady scroll steps, got {steady_steps}"
            );
            assert!(
                kept_total * 100 >= nodes_total * 60,
                "scale={scale} start_y={start_y}: expected >=60% PaintKeep scroll-shift hit rate, got {kept_total}/{nodes_total}"
            );
        }
        if (scale - 1.1).abs() < 1e-4 || (scale - 1.8).abs() < 1e-4 {
            assert!(
                saw_phase_err,
                "scale={scale}: expected non-zero snap_phase_err across virtual origins"
            );
        }
    }
}

#[test]
fn inh_keys_scroll_err_invariance_and_quantize_rigid_y_parity() {
    use crate::runtime::paint::inh::{Inh, InhCold, InhMod, inh_keys, quantize_rigid_y};
    use crate::runtime::paint::pixel_snap::quantize_px;

    let inh = Inh { dy: -120.0, rigid: [0.0, -120.0], ..Inh::default() };
    let base_cold = InhCold { in_scroll: true, snap_phase: 0.25, snap_phase_err: -0.003, ..InhCold::DEFAULT };
    let no_clips = (crate::render::NO_CLIP, crate::render::NO_CLIP);
    let (full0, base0) = inh_keys(&inh, &InhMod::DEFAULT, &base_cold, false, no_clips);

    // Equal small scroll_dy_err and scroll_rigid_err keep inh_base invariant across scroll steps,
    // while inh_full differs so unshifted keep_copy never aliases sub-ULP residual mutations.
    let shifted_cold = InhCold {
        scroll_dy_err: 1.5e-5,
        scroll_rigid_err: 1.5e-5,
        ..base_cold
    };
    let (shifted_full, shifted_base) = inh_keys(&inh, &InhMod::DEFAULT, &shifted_cold, false, no_clips);
    assert_eq!(shifted_base, base0);
    assert_ne!(shifted_full, full0);

    // Non-rigid virtual_sub_err delta stays invariant under different common scroll residuals
    // in inh_base, while differing in inh_full and from zero non-rigid error.
    let sub1 = InhCold {
        scroll_dy_err: 1.5e-5 + 2.5e-6,
        scroll_rigid_err: 1.5e-5,
        ..base_cold
    };
    let sub2 = InhCold {
        scroll_dy_err: -3.2e-5 + 2.5e-6,
        scroll_rigid_err: -3.2e-5,
        ..base_cold
    };
    assert_eq!(inh_keys(&inh, &InhMod::DEFAULT, &sub1, false, no_clips).1, inh_keys(&inh, &InhMod::DEFAULT, &sub2, false, no_clips).1);
    assert_ne!(inh_keys(&inh, &InhMod::DEFAULT, &sub1, false, no_clips).0, inh_keys(&inh, &InhMod::DEFAULT, &sub2, false, no_clips).0);
    assert_ne!(inh_keys(&inh, &InhMod::DEFAULT, &sub1, false, no_clips).1, base0);

    // Large residuals (>= 1/1024 pt) still hash verbatim so sub-ULP steps at huge offsets never
    // alias in unshifted keep_copy.
    let large_cold = InhCold {
        scroll_dy_err: 1.0 / 256.0,
        scroll_rigid_err: 1.0 / 256.0,
        ..base_cold
    };
    assert_ne!(inh_keys(&inh, &InhMod::DEFAULT, &large_cold, false, no_clips).1, base0);

    // Changing snap_phase_err still invalidates inh_base.
    let diff_phase = InhCold { snap_phase_err: -0.004, ..base_cold };
    assert_ne!(inh_keys(&inh, &InhMod::DEFAULT, &diff_phase, false, no_clips).1, base0);

    // quantize_rigid_y matches legacy quantize_px when residuals are zero.
    for scale in [1.1_f32, 1.25, 1.5, 1.8, 2.0] {
        assert_eq!(
            quantize_rigid_y(-312.5, 0.0, 0.25, 0.0, scale).to_bits(),
            quantize_px(-312.5 * scale + 0.25).to_bits()
        );
    }
}

#[test]
fn virtual_rows_unboxed_shape_and_inner_scroll_strict_parity() {
    const ROW_H: f32 = 48.0;
    const VIEW_H: f32 = 384.0;
    const ROWS: usize = 300;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col().key("rows").w_full().growth(GrowthSpec::default()).virtual_rows(
            ROWS,
            ROW_H,
            |_: &(), at| format!("r{at}").into(),
            |_: &(), at| match at % 3 {
                0 => {
                    let shape = crate::Shape::new().rect([2.0, 2.0, 20.0, 12.0], Color::WHITE);
                    row().w_full().h(ROW_H).px(8.0).gap(8.0)
                        .child(el().size(28.0, 20.0).shape(shape))
                        .child(text(format!("shape-{at}")).font(TextStyle::new(11.0, 400.0)))
                }
                1 => row().w_full().h(ROW_H).px(8.0).child(
                    col().key(format!("inner-{at}")).size(140.0, 36.0)
                        .scroll(ScrollSpec { stick_bottom: false })
                        .child(el().size(140.0, 140.0).fill(oklch(0.24, 0.02, 240.0))),
                ),
                _ => col().w_full().h(ROW_H)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().size(200.0, 120.0).fill(oklch(0.20, 0.02, 210.0))),
            },
        );
        col().w_full().h_full().child(
            col().key("table").w_full().h(VIEW_H)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    for scale in [1.1_f32, 1.8] {
        let mut strict = Runtime::new((), view, (320.0, VIEW_H), Env::new(true, scale));
        let mut rt = Runtime::new((), view, (320.0, VIEW_H), Env::new(true, scale));
        let mut fresh = Runtime::new((), view, (320.0, VIEW_H), Env::new(true, scale));
        strict.set_paint_keep_strict(true);
        for r in [&mut strict, &mut rt, &mut fresh] { settle(r); }
        rt.paint.keep.or_insert().force_copy = true;

        // Transition from err == 0 (origin 0) across err != 0 (origin 4,096 pt) with inner scrolls.
        for r in [&mut strict, &mut rt, &mut fresh] {
            r.update(|_, tx| tx.scroll_to_instant_f64("table", 0.0, 6_000.0));
        }
        strict.frame(1.0 / 120.0);
        rt.frame(1.0 / 120.0);
        fresh.paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 120.0);
        assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale}: jump strict mismatch");
        super::tests::assert_matches_fresh(&mut rt, &mut fresh, &format!("shape/scroll jump scale={scale}"));

        // Scroll an inner panel, then scroll the outer virtual list in both directions.
        let inner_key = rt.elements().into_iter().find_map(|e| {
            e.key.filter(|k| k.starts_with("inner-"))
        });
        if let Some(key) = inner_key {
            for r in [&mut strict, &mut rt, &mut fresh] {
                let k = key.clone();
                r.update(move |_, tx| tx.scroll_to_instant(&k, 0.0, 24.0));
            }
        }
        for step in 0..16 {
            let delta = if step < 10 { -50.0 } else { 50.0 };
            strict.wheel(160.0, VIEW_H * 0.5, delta);
            strict.frame(1.0 / 120.0);
            rt.wheel(160.0, VIEW_H * 0.5, delta);
            rt.frame(1.0 / 120.0);
            fresh.wheel(160.0, VIEW_H * 0.5, delta);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 120.0);
            assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale} step={step}: strict mismatch");
            super::tests::assert_matches_fresh(&mut rt, &mut fresh, &format!("shape/scroll scale={scale} step={step}"));
        }
    }
}

#[test]
fn virtual_rows_hits_unsnapped_and_rounded_borders_at_fractional_scales() {
    const ROW_H: f32 = 44.0;
    const VIEW_H: f32 = 440.0;
    const ROWS: usize = 300;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col().key("rows").w_full().growth(GrowthSpec::default()).virtual_rows(
            ROWS,
            ROW_H,
            |_: &(), at| format!("r{at}").into(),
            |_: &(), at| {
                let mut rw = row().w_full().h(ROW_H).px(8.0).gap(8.0)
                    .radius(6.0)
                    .border(1.0, oklch(0.42, 0.03, 250.0))
                    .fill(oklch(0.18, 0.01, 250.0))
                    .hover(oklch(0.24, 0.03, 250.0))
                    .on_press(|_: &mut ()| {})
                    .child(text(format!("Action row {at}")).font(TextStyle::new(11.0, 400.0)));
                if at % 4 == 3 {
                    rw = rw.child(el().pixel_snap(false).size(10.5, 10.5).fill(Color::WHITE));
                }
                rw
            },
        );
        col().w_full().h_full().child(
            col().key("table").w_full().h(VIEW_H)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    for scale in [1.1_f32, 1.8, 2.0] {
        let mut strict = Runtime::new((), view, (340.0, VIEW_H), Env::new(true, scale));
        let mut rt = Runtime::new((), view, (340.0, VIEW_H), Env::new(true, scale));
        let mut fresh = Runtime::new((), view, (340.0, VIEW_H), Env::new(true, scale));
        strict.set_paint_keep_strict(true);
        for r in [&mut strict, &mut rt, &mut fresh] {
            settle(r);
            r.update(|_, tx| tx.scroll_to_instant_f64("table", 0.0, 6_000.0));
            settle(r);
        }
        assert!(list_scene_origin(&rt, "rows") > 0.0, "scale={scale}: expected non-zero origin");
        rt.paint.keep.or_insert().force_copy = true;

        let mut prev_origin = list_scene_origin(&rt, "rows");
        let (mut kept_total, mut nodes_total, mut steady) = (0usize, 0usize, 0usize);
        for step in 0..24 {
            let delta = if step < 10 { -55.0 } else if step < 18 { 55.0 } else { -55.0 };
            strict.wheel(170.0, VIEW_H * 0.5, delta);
            strict.frame(1.0 / 120.0);
            rt.wheel(170.0, VIEW_H * 0.5, delta);
            rt.frame(1.0 / 120.0);
            fresh.wheel(170.0, VIEW_H * 0.5, delta);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 120.0);

            assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale} step={step}: strict mismatch");
            assert!(!rt.hit.hits.is_empty(), "scale={scale} step={step}: expected interactive hits");
            let label = format!("hits/unsnapped/rounded scale={scale} step={step}");
            super::tests::assert_matches_fresh(&mut rt, &mut fresh, &label);
            let now_origin = list_scene_origin(&rt, "rows");
            if now_origin == prev_origin {
                steady += 1;
                kept_total += rt.paint.keep.or_init().last_kept;
                nodes_total += rt.stats.layout_nodes;
            }
            prev_origin = now_origin;
        }
        assert!(steady >= 10 && kept_total * 100 >= nodes_total * 45,
            "scale={scale}: expected >=45% shift hit rate on interactive rounded rows, got {kept_total}/{nodes_total}");
    }
}
