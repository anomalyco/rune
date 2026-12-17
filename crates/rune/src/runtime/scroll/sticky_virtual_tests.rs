//! White-box runtime tests for `El::virtual_sticky_headers`:
//! `CommitKind::Remount` fast path, pinned-header reuse, and `PaintKeep` / `PaintShift` parity.
#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};

use super::*;
use crate::{Cx, Env, GrowthSpec, Runtime, ScrollSpec, col, oklch, row, text};

thread_local! {
    static STICKY_VIEWS: Cell<u32> = const { Cell::new(0) };
    static STICKY_BUILT: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

fn sticky_remount_view(_: &(), _: &mut Cx<()>) -> El {
    STICKY_VIEWS.set(STICKY_VIEWS.get() + 1);
    col().w_full().h_full().child(
        col()
            .key("scroll")
            .w(320.0)
            .h(200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .px(8.0)
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        300,
                        24.0,
                        |_: &(), i| Cow::Owned(format!("r{i}")),
                        |_: &(), i| {
                            STICKY_BUILT.with_borrow_mut(|b| b.push(i));
                            if i % 100 == 0 {
                                row()
                                    .w_full()
                                    .h(30.0)
                                    .fill(oklch(0.26, 0.02, 260.0))
                                    .sticky_top(0.0)
                                    .child(text(format!("Section {}", i / 100)))
                            } else {
                                row()
                                    .w_full()
                                    .h(24.0)
                                    .fill(oklch(0.18, 0.01, 260.0))
                                    .child(text(format!("Row {i}")))
                            }
                        },
                    )
                    .virtual_sticky_headers([0, 100, 200])
                    .virtual_overscan(0.5, 0.25),
            ),
    )
}

fn shown_elements<S>(rt: &Runtime<S>) -> Vec<(String, [i32; 4], Option<String>)> {
    let mut out: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| e.visible[2] > 0.0 && e.visible[3] > 0.0 && !e.virtual_extent)
        .map(|e| (e.path, e.rect.map(|x| (x * 100.0).round() as i32), e.text))
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

#[test]
fn virtual_sticky_headers_use_remount_fast_path_and_reuse_pinned_header() {
    let mut rt = Runtime::new((), sticky_remount_view, (320.0, 200.0), Env::new(true, 1.0));
    let mut full = Runtime::new((), sticky_remount_view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    full.frame(0.0);
    while rt.frame(1.0 / 120.0) {}
    while full.frame(1.0 / 120.0) {}

    let list_path = "#0/scroll/rows";
    let initial_rebuilds = rt.stats.rebuilds;
    let mut steady_pinned_remounts = 0u32;
    let mut saw_sec0_pinned = false;
    let mut saw_sec1_pinned = false;

    // Scroll down across section 0 into section 1 (40 steps * 80pt = 3200pt).
    for step in 0..40 {
        let views0 = STICKY_VIEWS.get();
        STICKY_BUILT.with_borrow_mut(Vec::clear);
        let remounts0 = rt.stats.remounts;
        let was_pinned = rt.commit.virtuals[list_path].pinned_headers.clone();

        rt.wheel(160.0, 100.0, -80.0);
        rt.frame(1.0 / 120.0);

        assert_eq!(STICKY_VIEWS.get() - views0, 0, "down step {step}: scroll must not re-run view");
        assert_eq!(rt.stats.rebuilds, initial_rebuilds, "down step {step}: must stay on Remount fast path");
        let built = STICKY_BUILT.with_borrow_mut(std::mem::take);
        let v = &rt.commit.virtuals[list_path];
        if v.pinned_headers.as_slice() == [0] {
            saw_sec0_pinned = true;
        }
        if v.pinned_headers.as_slice() == [100] {
            saw_sec1_pinned = true;
        }
        if rt.stats.remounts > remounts0
            && !was_pinned.is_empty()
            && was_pinned == v.pinned_headers
        {
            steady_pinned_remounts += 1;
            for pinned in was_pinned.iter() {
                assert!(
                    !built.contains(&pinned),
                    "down step {step}: staying pinned header {pinned} must move in place without rebuilding (built={built:?})"
                );
            }
        }

        // Reference runtime forces a full rebuild; visible elements and rects must match identically.
        full.commit.set_reuse_scale(f32::NAN);
        full.wheel(160.0, 100.0, -80.0);
        full.frame(1.0 / 120.0);
        assert_eq!(shown_elements(&rt), shown_elements(&full), "down step {step}: remount vs rebuild parity");
    }

    assert!(saw_sec0_pinned, "must have pinned header 0 out-of-window");
    assert!(saw_sec1_pinned, "must have pinned header 100 out-of-window");
    assert!(steady_pinned_remounts >= 5, "expected steady pinned remounts, got {steady_pinned_remounts}");
    assert!(rt.stats.remounts >= 10, "expected virtual remounts, got {}", rt.stats.remounts);

    // Scroll all the way back up to offset 0, still without a single view rebuild.
    for step in 0..40 {
        let views0 = STICKY_VIEWS.get();
        rt.wheel(160.0, 100.0, 80.0);
        rt.frame(1.0 / 120.0);
        assert_eq!(STICKY_VIEWS.get() - views0, 0, "up step {step}: scroll up must not re-run view");
        assert_eq!(rt.stats.rebuilds, initial_rebuilds, "up step {step}: must stay on Remount fast path");

        full.commit.set_reuse_scale(f32::NAN);
        full.wheel(160.0, 100.0, 80.0);
        full.frame(1.0 / 120.0);
        assert_eq!(shown_elements(&rt), shown_elements(&full), "up step {step}: remount vs rebuild parity");
    }
    assert!(rt.commit.virtuals[list_path].pinned_headers.is_empty(), "back at top, header 0 is in range");
}

#[test]
fn virtual_sticky_headers_paint_keep_and_shift_are_bit_exact() {
    let mut rt = Runtime::new((), sticky_remount_view, (320.0, 200.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    while rt.frame(1.0 / 120.0) {}

    // Exercise small and large scroll steps through pinned, push-out, section switch, and return.
    for delta in [-15.0, -15.0, -300.0, -300.0, -15.0, -15.0, -1750.0, -10.0, -10.0, -10.0, -300.0, 300.0, 10.0, 10.0, 1750.0, 600.0] {
        rt.wheel(160.0, 100.0, delta);
        rt.frame(1.0 / 120.0);
    }
    assert_eq!(rt.paint_keep_mismatches(), 0, "PaintKeep / PaintShift check mismatches");

    // Also exercise actual PaintKeep/PaintShift copies (not just debug verify).
    let mut copy_rt = Runtime::new((), sticky_remount_view, (320.0, 200.0), Env::new(true, 1.0));
    let mut fresh_rt = Runtime::new((), sticky_remount_view, (320.0, 200.0), Env::new(true, 1.0));
    copy_rt.core_mut().paint.keep_mut().force_copy = true;
    copy_rt.frame(0.0);
    fresh_rt.frame(0.0);
    while copy_rt.frame(1.0 / 120.0) {}
    while fresh_rt.frame(1.0 / 120.0) {}
    for step in 0..12 {
        fresh_rt.core_mut().paint.keep_mut().off_once = true;
        copy_rt.wheel(160.0, 100.0, -40.0);
        fresh_rt.wheel(160.0, 100.0, -40.0);
        copy_rt.frame(1.0 / 120.0);
        fresh_rt.frame(1.0 / 120.0);
        assert_eq!(copy_rt.instances.len(), fresh_rt.instances.len(), "step {step}: instance count parity");
        assert_eq!(shown_elements(&copy_rt), shown_elements(&fresh_rt), "step {step}: drawn rects parity");
    }
}

fn nested_sticky_view(_: &(), _: &mut Cx<()>) -> El {
    STICKY_VIEWS.set(STICKY_VIEWS.get() + 1);
    let levels = [
        (0, 0u8),
        (1, 1),
        (2, 2),
        (20, 2),
        (40, 1),
        (60, 0),
    ];
    col().w_full().h_full().child(
        col()
            .key("scroll")
            .w(320.0)
            .h(240.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .selection_group(true)
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        100,
                        24.0,
                        |_: &(), i| Cow::Owned(format!("r{i}")),
                        |_: &(), i| {
                            STICKY_BUILT.with_borrow_mut(|b| b.push(i));
                            let (h, label, lum) = match i {
                                0 | 60 => (30.0, format!("Group {i}"), 0.30),
                                1 | 40 => (24.0, format!("Sub {i}"), 0.25),
                                2 | 20 => (20.0, format!("Leaf {i}"), 0.21),
                                _ => (24.0, format!("Row {i}"), 0.16),
                            };
                            row()
                                .w_full()
                                .h(h)
                                .fill(oklch(lum, 0.02, 260.0))
                                .child(text(label).selectable(true))
                        },
                    )
                    .virtual_sticky_header_levels(levels)
                    .virtual_overscan(0.5, 0.25),
            ),
    )
}

fn elem_y<S>(rt: &Runtime<S>, key: &str) -> f32 {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("expected element {key} mounted"))
        .rect[1]
}

#[test]
fn nested_two_and_three_level_sticky_stacking_push_out_and_paint_order() {
    let mut rt = Runtime::new((), nested_sticky_view, (320.0, 240.0), Env::new(true, 1.0));
    rt.set_wheel_glide(false);
    rt.frame(0.0);
    while rt.frame(1.0 / 120.0) {}

    let scroll_to = |rt: &mut Runtime<()>, y: f64| {
        rt.update(|_, tx| tx.scroll_to_instant_f64("scroll", 0.0, y));
        rt.frame(1.0 / 120.0);
        while rt.frame(1.0 / 120.0) {}
    };

    // At scroll 0, headers sit in natural flow: 0, 30, 54.
    assert!((elem_y(&rt, "r0") - 0.0).abs() < 0.5);
    assert!((elem_y(&rt, "r1") - 30.0).abs() < 0.5);
    assert!((elem_y(&rt, "r2") - 54.0).abs() < 0.5);

    // Inside depth-2 section r2: all 3 levels stack vertically at 0, 30, 54.
    scroll_to(&mut rt, 200.0);
    assert!((elem_y(&rt, "r0") - 0.0).abs() < 0.5, "d0 y={}", elem_y(&rt, "r0"));
    assert!((elem_y(&rt, "r1") - 30.0).abs() < 0.5, "d1 y={}", elem_y(&rt, "r1"));
    assert!((elem_y(&rt, "r2") - 54.0).abs() < 0.5, "d2 y={}", elem_y(&rt, "r2"));

    // Sibling depth-2 header r20 (at doc y = 482) pushes r2 smoothly behind r1 while r0 & r1 stay put.
    scroll_to(&mut rt, 418.0);
    assert!((elem_y(&rt, "r0") - 0.0).abs() < 0.5, "r0 stays at 0 during d2 push-out");
    assert!((elem_y(&rt, "r1") - 30.0).abs() < 0.5, "r1 stays at 30 during d2 push-out");
    assert!((elem_y(&rt, "r2") - 44.0).abs() < 0.5, "r2 pushes to 44, got {}", elem_y(&rt, "r2"));
    assert!((elem_y(&rt, "r20") - 64.0).abs() < 0.5, "r20 sits at 64, got {}", elem_y(&rt, "r20"));

    // Once inside r20's section, r20 replaces r2 at y = 54 under r0 (0) and r1 (30).
    scroll_to(&mut rt, 550.0);
    assert!((elem_y(&rt, "r0") - 0.0).abs() < 0.5);
    assert!((elem_y(&rt, "r1") - 30.0).abs() < 0.5);
    assert!((elem_y(&rt, "r20") - 54.0).abs() < 0.5, "r20 stuck at 54, got {}", elem_y(&rt, "r20"));

    // Sibling depth-1 header r40 (doc y = 958) pushes both r20 (d2) and r1 (d1) while r0 stays at 0.
    scroll_to(&mut rt, 916.0);
    assert!((elem_y(&rt, "r0") - 0.0).abs() < 0.5, "r0 stays at 0 during d1 push-out");
    assert!((elem_y(&rt, "r1") - 18.0).abs() < 0.5, "r1 pushes to 18, got {}", elem_y(&rt, "r1"));
    assert!((elem_y(&rt, "r20") - 22.0).abs() < 0.5, "r20 pushes to 22, got {}", elem_y(&rt, "r20"));
    assert!((elem_y(&rt, "r40") - 42.0).abs() < 0.5, "r40 at 42, got {}", elem_y(&rt, "r40"));

    // Paint order: shallower sticky depth paints on top of deeper sticky depth and normal rows.
    let order = rt.core().paint.layer_paint_order();
    let paint_pos = |key: &str| {
        let ni = rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some(key)).unwrap() as u32;
        order.iter().position(|&idx| idx == ni).unwrap()
    };
    assert!(paint_pos("r41") < paint_pos("r20"), "d2 sticky paints above normal row");
    assert!(paint_pos("r20") < paint_pos("r1"), "d1 sticky paints above d2 sticky");
    assert!(paint_pos("r1") < paint_pos("r0"), "d0 sticky paints above d1 sticky");

    // Inside r0 > r40 (2-level stack): r0 at 0, r40 at 30, and old d1/d2 headers cleared.
    scroll_to(&mut rt, 1100.0);
    assert!((elem_y(&rt, "r0") - 0.0).abs() < 0.5);
    assert!((elem_y(&rt, "r40") - 30.0).abs() < 0.5);
    let list_path = "#0/scroll/rows";
    assert!(!rt.commit.virtuals[list_path].pinned_headers.contains(1));
    assert!(!rt.commit.virtuals[list_path].pinned_headers.contains(20));

    // Parent depth-0 header r60 (doc y = 1438) pushes out the entire child stack (r40 + r0).
    scroll_to(&mut rt, 1423.0);
    assert!((elem_y(&rt, "r0") - (-15.0)).abs() < 0.5, "r0 pushed to -15, got {}", elem_y(&rt, "r0"));
    assert!((elem_y(&rt, "r40") - (-9.0)).abs() < 0.5, "r40 pushed to -9, got {}", elem_y(&rt, "r40"));
    assert!((elem_y(&rt, "r60") - 15.0).abs() < 0.5, "r60 at 15, got {}", elem_y(&rt, "r60"));

    // Inside r60: r60 sticks at 0; r0 and r40 are completely cleared.
    scroll_to(&mut rt, 1650.0);
    assert!((elem_y(&rt, "r60") - 0.0).abs() < 0.5);
    assert!(!rt.commit.virtuals[list_path].pinned_headers.contains(0));
    assert!(!rt.commit.virtuals[list_path].pinned_headers.contains(40));
}

#[test]
fn nested_sticky_headers_remount_fast_path_paint_keep_and_selection_parity() {
    let mut rt = Runtime::new((), nested_sticky_view, (320.0, 240.0), Env::new(true, 1.0));
    let mut full = Runtime::new((), nested_sticky_view, (320.0, 240.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    full.frame(0.0);
    while rt.frame(1.0 / 120.0) {}
    while full.frame(1.0 / 120.0) {}

    let list_path = "#0/scroll/rows";
    let initial_rebuilds = rt.stats.rebuilds;
    let mut saw_3_level_pinned = false;
    let mut saw_2_level_pinned = false;
    let mut reused_outer_hdr = 0u32;

    // Scroll down across all 3 levels, sibling push-outs, and parent push-out, then back up.
    for (dir, delta) in [("down", -70.0), ("up", 70.0)] {
        for step in 0..32 {
            let views0 = STICKY_VIEWS.get();
            STICKY_BUILT.with_borrow_mut(Vec::clear);
            let remounts0 = rt.stats.remounts;
            let was_pinned_0 = rt.commit.virtuals[list_path].pinned_headers.contains(0);

            rt.wheel(160.0, 120.0, delta);
            rt.frame(1.0 / 120.0);

            assert_eq!(STICKY_VIEWS.get() - views0, 0, "{dir} step {step}: scroll must not re-run view");
            assert_eq!(rt.stats.rebuilds, initial_rebuilds, "{dir} step {step}: must stay on Remount fast path");

            let built = STICKY_BUILT.with_borrow_mut(std::mem::take);
            let pinned = &rt.commit.virtuals[list_path].pinned_headers;
            if pinned.len() == 3 {
                saw_3_level_pinned = true;
            }
            if pinned.len() == 2 {
                saw_2_level_pinned = true;
            }
            if rt.stats.remounts > remounts0 && was_pinned_0 && pinned.contains(0) {
                reused_outer_hdr += 1;
                assert!(
                    !built.contains(&0),
                    "{dir} step {step}: staying pinned outer header 0 must reuse without rebuild (built={built:?})"
                );
            }

            full.commit.set_reuse_scale(f32::NAN);
            full.wheel(160.0, 120.0, delta);
            full.frame(1.0 / 120.0);
            assert_eq!(shown_elements(&rt), shown_elements(&full), "{dir} step {step}: remount vs rebuild parity");
        }
    }

    assert!(saw_3_level_pinned, "must exercise 3-level pinned ancestor stack");
    assert!(saw_2_level_pinned, "must exercise 2-level pinned ancestor stack");
    assert!(reused_outer_hdr >= 3, "outer pinned header must reuse in place across inner transitions");
    assert_eq!(rt.paint_keep_mismatches(), 0, "PaintKeep / PaintShift strict mismatches");

    // Selection across pinned multi-depth headers + mounted rows stays consistent.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 680.0));
    rt.frame(1.0 / 120.0);
    while rt.frame(1.0 / 120.0) {}
    let v = &rt.commit.virtuals[list_path];
    assert_eq!(v.pinned_headers.as_slice(), &[0, 1, 20]);
    for h in [0, 1, 20] {
        assert!(v.is_mounted(h), "pinned ancestor {h} must report mounted for selection");
    }
    rt.update(|_, tx| tx.select_all_text("rows"));
    rt.frame(1.0 / 120.0);
    let copied = rt.selected_text().unwrap_or_default();
    assert!(copied.contains("Group 0"), "selection must include pinned depth-0 header: {copied:?}");
    assert!(copied.contains("Sub 1"), "selection must include pinned depth-1 header: {copied:?}");
    assert!(copied.contains("Leaf 20"), "selection must include pinned depth-2 header: {copied:?}");
}

#[test]
fn nested_virtual_sticky_push_out_clips_paint_and_hits_below_ancestor_inset() {
    fn inset_nested_view(_: &usize, _: &mut Cx<usize>) -> El {
        col().w_full().h_full().child(
            col()
                .key("scroll")
                .w(320.0)
                .h(240.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("rows")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            80,
                            24.0,
                            |_: &usize, i| Cow::Owned(format!("r{i}")),
                            |_: &usize, i| match i {
                                0 => row()
                                    .w_full()
                                    .h(28.0)
                                    .fill(oklch(0.30, 0.0, 0.0))
                                    .sticky_top(32.0)
                                    .child(text("H0")),
                                1 => row()
                                    .w_full()
                                    .h(48.0)
                                    .fill(oklch(0.62, 0.25, 29.0))
                                    .sticky_top(0.0)
                                    .on_press(|hits: &mut usize, tx: &mut crate::Tx| {
                                        *hits += 1;
                                        tx.live_only();
                                    })
                                    .child(text("H1")),
                                20 => row()
                                    .w_full()
                                    .h(28.0)
                                    .fill(oklch(0.25, 0.0, 0.0))
                                    .sticky_top(0.0)
                                    .child(text("H2")),
                                _ => row()
                                    .w_full()
                                    .h(24.0)
                                    .fill(oklch(0.16, 0.0, 0.0))
                                    .child(text(format!("Row {i}"))),
                            },
                        )
                        .virtual_sticky_header_levels([(0, 0u8), (1, 1), (20, 1)])
                        .virtual_overscan(0.5, 0.25),
                ),
        )
    }

    let is_h1_fill = |fill: [f32; 4]| fill[0] > 0.4 && fill[0] - fill[2] > 0.25 && fill[3] > 0.9;
    let click_at = |rt: &mut Runtime<usize>, x: f32, y: f32| {
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 120.0);
    };

    for scale in [1.0f32, 1.5f32] {
        let mut rt = Runtime::new(0usize, inset_nested_view, (320.0, 240.0), Env::new(true, scale));
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        while rt.frame(1.0 / 120.0) {}

        let scroll_to = |rt: &mut Runtime<usize>, y: f64| {
            rt.update(|_, tx| tx.scroll_to_instant_f64("scroll", 0.0, y));
            rt.frame(1.0 / 120.0);
            while rt.frame(1.0 / 120.0) {}
        };

        // Steady stacked: H0 stuck at [32, 60), H1 stuck at [60, 108).
        scroll_to(&mut rt, 200.0);
        assert!((elem_y(&rt, "r0") - 32.0).abs() < 0.5, "scale={scale}: H0 at 32");
        assert!((elem_y(&rt, "r1") - 60.0).abs() < 0.5, "scale={scale}: H1 at 60");

        // Partial push-out: H2 at doc 508 -> at scroll=432, H1 sits at [28, 76), poking into [0, 32).
        scroll_to(&mut rt, 432.0);
        assert!((elem_y(&rt, "r0") - 32.0).abs() < 0.5, "scale={scale}: H0 stays at 32");
        assert!((elem_y(&rt, "r1") - 28.0).abs() < 0.5, "scale={scale}: H1 pushed to 28");

        let min_clip_px = 60.0 * scale - 1e-3;
        let h1_clips: Vec<f32> = rt
            .instances()
            .iter()
            .filter(|inst| is_h1_fill(inst.fill))
            .map(|inst| inst.clip[1])
            .collect();
        assert!(!h1_clips.is_empty(), "scale={scale}: partially visible H1 must emit paint instance");
        assert!(
            h1_clips.iter().all(|&top| top >= min_clip_px),
            "scale={scale}: H1 paint clip top must stay >= {min_clip_px}, got {h1_clips:?}",
        );

        // Scaled capture pass (`paint_at_scale`) must apply the exact same ancestor clip top.
        let scaled = rt.paint_at_scale(1.5).expect("paint_at_scale(1.5)");
        let scaled_h1_clips: Vec<f32> = scaled
            .instances
            .iter()
            .filter(|inst| is_h1_fill(inst.fill))
            .map(|inst| inst.clip[1])
            .collect();
        assert!(!scaled_h1_clips.is_empty());
        assert!(
            scaled_h1_clips.iter().all(|&top| top >= 60.0 * 1.5 - 1e-3),
            "scaled H1 paint clip top must stay >= 90.0 px, got {scaled_h1_clips:?}",
        );

        // Clicks inside [0, 32) above H0 must miss H1 even though H1's unclipped box starts at y=28.
        click_at(&mut rt, 160.0, 29.0);
        assert_eq!(rt.state, 0, "scale={scale}: click in [0, 32) must miss clipped H1");
        // Click below H0 (at y=68 in visible [60, 76) band) must still hit H1.
        click_at(&mut rt, 160.0, 68.0);
        assert_eq!(rt.state, 1, "scale={scale}: click in visible H1 band must hit H1");

        // Fully pushed behind/above H0: at scroll=448, H1 sits at [12, 60).
        scroll_to(&mut rt, 448.0);
        assert!(
            rt.instances()
                .iter()
                .filter(|inst| is_h1_fill(inst.fill))
                .all(|inst| inst.clip[1] >= min_clip_px),
            "scale={scale}: fully pushed H1 must never paint above {min_clip_px}",
        );
        click_at(&mut rt, 160.0, 20.0);
        assert_eq!(rt.state, 1, "scale={scale}: click at y=20 in [0, 32) must miss pushed H1");
        assert_eq!(rt.paint_keep_mismatches(), 0, "scale={scale}: PaintKeep strict mismatches");
    }
    // Odd 61 pt ancestor bottom (ins0=32 + h0=29) at 1.5x rounds to 92 px in both live and scaled passes.
    fn inset_61pt_view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().h_full().child(
            col()
                .key("scroll")
                .w(320.0)
                .h(240.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("rows")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            80,
                            24.0,
                            |_: &(), i| Cow::Owned(format!("r{i}")),
                            |_: &(), i| match i {
                                0 => row().w_full().h(29.0).fill(oklch(0.30, 0.0, 0.0)).sticky_top(32.0).child(text("H0")),
                                1 => row().w_full().h(48.0).fill(oklch(0.62, 0.25, 29.0)).sticky_top(0.0).child(text("H1")),
                                20 => row().w_full().h(28.0).fill(oklch(0.25, 0.0, 0.0)).sticky_top(0.0).child(text("H2")),
                                _ => row().w_full().h(24.0).fill(oklch(0.16, 0.0, 0.0)).child(text(format!("Row {i}"))),
                            },
                        )
                        .virtual_sticky_header_levels([(0, 0u8), (1, 1), (20, 1)])
                        .virtual_overscan(0.5, 0.25),
                ),
        )
    }

    for live_scale in [1.0f32, 1.5f32] {
        let mut rt = Runtime::new((), inset_61pt_view, (320.0, 240.0), Env::new(true, live_scale));
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        while rt.frame(1.0 / 120.0) {}
        rt.update(|_, tx| tx.scroll_to_instant_f64("scroll", 0.0, 432.0));
        rt.frame(1.0 / 120.0);
        while rt.frame(1.0 / 120.0) {}

        let scaled = rt.paint_at_scale(1.5).expect("paint_at_scale(1.5) for 61 pt ancestor");
        let clips: Vec<f32> = scaled
            .instances
            .iter()
            .filter(|inst| is_h1_fill(inst.fill))
            .map(|inst| inst.clip[1])
            .collect();
        assert!(!clips.is_empty(), "live_scale={live_scale}: H1 must emit paint instance at 1.5x");
        assert!(
            clips.iter().all(|&top| (top - 92.0).abs() < 1e-3),
            "live_scale={live_scale}: 61 pt ancestor at 1.5x must clip H1 at 92 px (not 91.5 px), got {clips:?}",
        );
        if (live_scale - 1.5).abs() < 1e-3 {
            let live_clips: Vec<f32> = rt
                .instances()
                .iter()
                .filter(|inst| is_h1_fill(inst.fill))
                .map(|inst| inst.clip[1])
                .collect();
            assert!(!live_clips.is_empty());
            assert!(
                live_clips.iter().all(|&top| (top - 92.0).abs() < 1e-3),
                "live 1.5x 61 pt ancestor must clip H1 at 92 px, got {live_clips:?}",
            );
        }
        assert_eq!(rt.paint_keep_mismatches(), 0);
    }
}
