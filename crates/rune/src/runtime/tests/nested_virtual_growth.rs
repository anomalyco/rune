use super::*;
use std::borrow::Cow;

use crate::VirtualFill;

const TOL: f32 = 1.0 / 16.0;

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

fn assert_rect_eq(actual: [f32; 4], expected: [f32; 4], eps: f32, tag: &str) {
    for c in 0..4 {
        assert!(
            (actual[c] - expected[c]).abs() <= eps,
            "{tag}: rect[{c}] drifted: actual={actual:?} expected={expected:?}"
        );
    }
}

#[test]
fn shashwat_exact_tree_scrolled_up_send_and_gradual_streaming_growth_keeps_reply_in_view() {
    struct State {
        rows: Vec<f32>,
        fill: VirtualFill,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rows = col()
            .key("thread-rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_fill(s.fill)
            .virtual_rows(
                s.rows.len(),
                80.0,
                |_: &State, i| Cow::Owned(format!("m{i}")),
                |s: &State, i| el().w_full().h(s.rows[i]).arrives_whole(),
            );
        let thread = col()
            .key("thread")
            .w_full()
            .pt(24.0)
            .pb(40.0)
            .child(rows)
            .child(el().key("tail-sentinel").w_full().h(0.0));
        col()
            .key("root")
            .size(800.0, 664.3)
            .child(el().key("header").w_full().h(44.0))
            .child(
                col()
                    .key("scroll")
                    .w_full()
                    .h(620.3)
                    .scroll(ScrollSpec { stick_bottom: true })
                    .child(thread),
            )
    }

    for fill in [VirtualFill::Budgeted, VirtualFill::Eager] {
        let mut rt = Runtime::new(
            State { rows: vec![80.0; 16], fill },
            view,
            (800.0, 664.3),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert_eq!(rt.scroll_pinned("scroll"), Some(true), "fill={fill:?}: initial pin");

        // 1. Scroll up away from the bottom.
        rt.wheel(400.0, 300.0, 480.0);
        for _ in 0..90 {
            rt.frame(1.0 / 60.0);
            if !rt.animating {
                break;
            }
        }
        assert_eq!(
            rt.scroll_pinned("scroll"),
            Some(false),
            "fill={fill:?}: wheel up must detach bottom pin"
        );

        // 2. Send a message + initial reply while scrolled up and re-pin to bottom.
        rt.update(|s, tx| {
            s.rows.push(80.0);
            s.rows.push(44.0);
            tx.scroll_to_bottom_instant("scroll");
        });
        rt.frame(0.0);
        for _ in 0..90 {
            rt.frame(1.0 / 60.0);
            if !rt.animating {
                break;
            }
        }
        assert_eq!(
            rt.scroll_pinned("scroll"),
            Some(true),
            "fill={fill:?}: send must jump to bottom and pin"
        );

        let reply_key = format!("m{}", rt.state.rows.len() - 1);
        let expected_bottom = 664.3 - 40.0;

        // 3. Gradual streaming climb of the reply row up to 984.3 pt over 230 frames.
        for step in 1..=230 {
            let target_h = 44.0 + (984.3 - 44.0) * (step as f32 / 230.0);
            rt.update(move |s, _| {
                if let Some(last) = s.rows.last_mut() {
                    *last = target_h;
                }
            });
            rt.frame(1.0 / 60.0);
            assert_eq!(
                rt.scroll_pinned("scroll"),
                Some(true),
                "fill={fill:?} step={step}: lost bottom pin during streaming climb"
            );
            let reply = rect_of(&rt, &reply_key);
            let bottom = reply[1] + reply[3];
            assert!(
                bottom <= 664.3 + 0.5 && (bottom - expected_bottom).abs() <= 1.0,
                "fill={fill:?} step={step}: reply bottom={bottom} escaped view (rect={reply:?})"
            );
        }

        // 4. Let remaining growth spring settle cleanly in view.
        for f in 0..180 {
            rt.frame(1.0 / 60.0);
            assert_eq!(
                rt.scroll_pinned("scroll"),
                Some(true),
                "fill={fill:?} settle={f}: lost bottom pin"
            );
            let reply = rect_of(&rt, &reply_key);
            let bottom = reply[1] + reply[3];
            assert!(
                bottom <= 664.3 + 0.5 && (bottom - expected_bottom).abs() <= 1.0,
                "fill={fill:?} settle={f}: reply bottom={bottom} escaped view (rect={reply:?})"
            );
            if !rt.animating {
                break;
            }
        }
        assert!(!rt.animating, "fill={fill:?}: expected settled state");
        let reply = rect_of(&rt, &reply_key);
        assert!(
            (reply[3] - 984.3).abs() <= 0.5,
            "fill={fill:?}: final reply height={} != 984.3",
            reply[3]
        );
        assert!(
            ((reply[1] + reply[3]) - expected_bottom).abs() <= 0.5,
            "fill={fill:?}: final reply bottom={} != {expected_bottom}",
            reply[1] + reply[3]
        );
    }
}

#[test]
fn nested_virtual_growth_single_step_jump_delegates_to_arrives_whole_without_overshoot() {
    struct State {
        last_h: f32,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        let spring = Spring::new(0.18, 0.0);
        let spec = GrowthSpec { spring, ..GrowthSpec::default() };
        let inner = col()
            .key("inner")
            .w_full()
            .growth(spec)
            .virtual_rows(
                30,
                40.0,
                |_: &State, i| Cow::Owned(format!("r{i}")),
                |s: &State, i| {
                    if i == 29 {
                        el().w_full().h(s.last_h).arrives_whole()
                    } else {
                        el().w_full().h(40.0)
                    }
                },
            );
        let outer = col()
            .key("outer")
            .w_full()
            .growth(spec)
            .children([
                col().key("outer-group").w_full().arrives_whole().child(inner),
                el().key("footer").w_full().h(32.0),
            ]);
        col()
            .key("scroll")
            .size(480.0, 420.0)
            .scroll(ScrollSpec { stick_bottom: true })
            .child(outer)
    }

    for scale in [1.0_f32, 1.8125] {
        let mut rt = Runtime::new(State { last_h: 40.0 }, view, (480.0, 420.0), Env::new(true, scale));
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        assert_eq!(rt.scroll_pinned("scroll"), Some(true));
        assert_eq!(rt.paint_keep_mismatches(), 0);
        let base_footer_y = rect_of(&rt, "footer")[1];

        rt.update(|s, tx| {
            s.last_h = 540.0;
            tx.animated();
        });
        let mut prev_h = 40.0_f32;
        let mut intermediate = 0usize;
        for f in 0..240 {
            rt.frame(if f == 0 { 0.0 } else { 1.0 / 120.0 });
            let tag = format!("scale={scale} f={f}");
            assert_eq!(rt.paint_keep_mismatches(), 0, "{tag}: PaintKeep mismatch");
            assert_eq!(rt.scroll_pinned("scroll"), Some(true), "{tag}: lost bottom pin");
            let group_h = rect_of(&rt, "outer-group")[3];
            let inner_h = rect_of(&rt, "inner")[3];
            let row_h = rect_of(&rt, "r29")[3];
            let footer_y = rect_of(&rt, "footer")[1];
            assert!(
                (group_h - inner_h).abs() <= 0.5,
                "{tag}: outer-group h={group_h} diverged from inner h={inner_h}"
            );
            assert!(
                (footer_y - base_footer_y).abs() <= 0.5,
                "{tag}: footer_y={footer_y} drifted from {base_footer_y}"
            );
            assert!(
                row_h >= prev_h - TOL && row_h <= 540.0 + 0.5,
                "{tag}: non-monotonic or overshot row_h={row_h} prev={prev_h}"
            );
            if row_h > 45.0 && row_h < 535.0 {
                intermediate += 1;
            }
            prev_h = row_h;
            if !rt.animating && f > 6 {
                break;
            }
        }
        assert!(intermediate > 5, "scale={scale}: expected smooth growth frames, got {intermediate}");
        assert!(!rt.animating, "scale={scale}: expected settled state");
        assert!((rect_of(&rt, "r29")[3] - 540.0).abs() <= 0.5);
    }
}

#[test]
fn visible_trailing_sibling_after_virtual_rows_in_non_growth_thread_stays_stationary_and_hittable() {
    struct State {
        last_h: f32,
        clicks: usize,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        let rows = col()
            .key("thread-rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                20,
                40.0,
                |_: &State, i| Cow::Owned(format!("row-{i}")),
                |s: &State, i| {
                    if i == 19 {
                        el().w_full().h(s.last_h).arrives_whole()
                    } else {
                        el().w_full().h(40.0)
                    }
                },
            );
        let btn = el()
            .key("trailing-btn")
            .w_full()
            .h(28.0)
            .fill(Color::WHITE)
            .on_press(|s: &mut State| s.clicks += 1);
        let thread = col()
            .key("thread")
            .w_full()
            .pt(16.0)
            .pb(20.0)
            .child(rows)
            .child(btn);
        col()
            .key("scroll")
            .size(480.0, 420.0)
            .scroll(ScrollSpec { stick_bottom: true })
            .child(thread)
    }

    for scale in [1.0_f32, 1.8125] {
        let mut rt = Runtime::new(
            State { last_h: 40.0, clicks: 0 },
            view,
            (480.0, 420.0),
            Env::new(true, scale),
        );
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        assert_eq!(rt.scroll_pinned("scroll"), Some(true));
        assert_eq!(rt.paint_keep_mismatches(), 0);
        let base_btn = rect_of(&rt, "trailing-btn");
        let cx = base_btn[0] + base_btn[2] * 0.5;
        let cy = base_btn[1] + base_btn[3] * 0.5;
        let mut expected_clicks = 0usize;
        let mut click_btn = |rt: &mut Runtime<State>, tag: &str| {
            rt.pointer_move(cx, cy);
            rt.pointer_down(cx, cy);
            rt.pointer_up(cx, cy);
            rt.frame(0.0);
            expected_clicks += 1;
            assert_eq!(rt.state.clicks, expected_clicks, "{tag}: trailing-btn click missed");
            assert_eq!(rt.paint_keep_mismatches(), 0, "{tag}: PaintKeep mismatch after click");
            assert_rect_eq(rect_of(rt, "trailing-btn"), base_btn, 1e-3, tag);
        };

        rt.update(|s, tx| {
            s.last_h = 260.0;
            tx.animated();
        });
        for f in 0..150 {
            rt.frame(if f == 0 { 0.0 } else { 1.0 / 60.0 });
            let tag = format!("scale={scale} f={f}");
            assert_eq!(rt.paint_keep_mismatches(), 0, "{tag}: PaintKeep mismatch");
            assert_eq!(rt.scroll_pinned("scroll"), Some(true), "{tag}: lost bottom pin");
            assert_rect_eq(rect_of(&rt, "trailing-btn"), base_btn, 1e-3, &tag);
            let hit = rt.element_at(cx, cy);
            assert_eq!(
                hit.as_ref().and_then(|h| h.key()),
                Some("trailing-btn"),
                "{tag}: element_at({cx}, {cy}) missed trailing-btn: {hit:?}"
            );
            if matches!(f, 0 | 4) {
                click_btn(&mut rt, &format!("{tag} click"));
            }
            if !rt.animating && f > 6 {
                break;
            }
        }
        click_btn(&mut rt, &format!("scale={scale} idle"));
    }
}

#[test]
fn detached_scroll_still_snaps_growing_virtual_row_to_preserve_reader_anchor() {
    struct State {
        rows: Vec<f32>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rows = col()
            .key("thread-rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                s.rows.len(),
                60.0,
                |_: &State, i| Cow::Owned(format!("r{i}")),
                |s: &State, i| el().w_full().h(s.rows[i]).arrives_whole(),
            );
        let thread = col().key("thread").w_full().pt(24.0).pb(40.0).child(rows);
        col()
            .key("scroll")
            .size(480.0, 360.0)
            .scroll(ScrollSpec { stick_bottom: true })
            .child(thread)
    }

    let mut rt = Runtime::new(
        State { rows: vec![60.0; 30] },
        view,
        (480.0, 360.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.scroll_pinned("scroll"), Some(true));

    rt.wheel(240.0, 180.0, 600.0);
    for _ in 0..120 {
        rt.frame(1.0 / 60.0);
        if !rt.animating {
            break;
        }
    }
    assert_eq!(rt.scroll_pinned("scroll"), Some(false));

    let (anchor_idx, anchor_key, anchor_y) = rt
        .elements()
        .into_iter()
        .filter_map(|e| {
            let key = e.key?;
            let idx: usize = key.strip_prefix('r')?.parse().ok()?;
            (idx >= 4 && e.rect[1] >= 100.0 && e.rect[1] <= 240.0).then_some((idx, key, e.rect[1]))
        })
        .next()
        .expect("expected visible anchor row");

    let grow_idx = anchor_idx - 4;
    let grow_key = format!("r{grow_idx}");
    rt.update(|s, _| s.rows[grow_idx] = 260.0);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.scroll_pinned("scroll"), Some(false));
    let grown = rect_of(&rt, &grow_key);
    assert!(
        (grown[3] - 260.0).abs() <= 0.5,
        "detached reader must snap growing virtual row immediately: got h={}",
        grown[3]
    );
    let anchor_after = rect_of(&rt, &anchor_key);
    assert!(
        (anchor_after[1] - anchor_y).abs() <= 0.5,
        "reader anchor drifted: before={anchor_y}, after={}",
        anchor_after[1]
    );
}

fn find_virtual<'a, S: 'static>(
    rt: &'a Runtime<S>,
    suffix: &str,
) -> (&'a str, &'a crate::el::virtual_list::VirtualList) {
    rt.commit
        .virtuals
        .iter()
        .find(|(p, _)| p.ends_with(suffix))
        .map(|(p, v)| (p.as_str(), v))
        .unwrap_or_else(|| panic!("missing virtual list ending with {suffix:?}"))
}

fn node_of<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a Node {
    rt.tree
        .walk_nodes()
        .map(|(_, n)| n)
        .find(|n| n.key.as_deref() == Some(key) && !n.geom_flags.is_exiting())
        .unwrap_or_else(|| panic!("missing live node {key:?}"))
}

fn grow_height_of<S: 'static>(rt: &Runtime<S>, key: &str) -> f32 {
    let id = node_of(rt, key).id;
    rt.motion.grows.get(&id).unwrap_or_else(|| panic!("missing GrowTrack for {key:?}")).h
}

#[test]
fn ride_bottom_nested_virtual_mounts_bottom_rows_while_parent_grows() {
    struct State {
        open: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut card = col()
            .key("card")
            .w_full()
            .fold_glide(Spring::new(0.28, 0.0))
            .child(el().key("hdr").w_full().h(28.0));
        if s.open {
            let diff = col()
                .key("diff")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_rows(
                    200,
                    20.0,
                    |_: &State, i| Cow::Owned(format!("d{i}")),
                    |_: &State, _| el().w_full().h(20.0),
                );
            card = card.child(col().key("body").w_full().ride_bottom(f32::NEG_INFINITY).child(diff));
        }
        let mut outer = col().key("outer").w_full().growth(GrowthSpec::default());
        for i in 0..12 {
            outer = outer.child(el().key(format!("p{i}")).w_full().h(80.0));
        }
        outer = outer.child(card);
        col().key("scroll").size(600.0, 400.0).scroll(ScrollSpec { stick_bottom: true }).child(outer)
    }

    let mut rt = Runtime::new(State { open: false }, view, (600.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.scroll_pinned("scroll"), Some(true));

    rt.update(|s, tx| {
        s.open = true;
        tx.animated();
    });
    rt.frame(1.0 / 60.0);
    let gh0 = grow_height_of(&rt, "card");
    assert!(gh0 < 2000.0, "expected card still actively growing on frame 1, got g.h={gh0}");
    let (_, diff) = find_virtual(&rt, "/diff");
    assert_eq!(diff.range.end, 200, "ride_bottom list must mount bottom rows, got {:?}", diff.range);
    assert!(diff.range.start > 0, "ride_bottom list must not anchor at row 0, got {:?}", diff.range);

    for f in 0..30 {
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.scroll_pinned("scroll"), Some(true), "frame {f}: lost bottom pin");
        let (_, diff) = find_virtual(&rt, "/diff");
        assert!(!diff.passed(), "frame {f}: diff unexpectedly marked passed");
        assert_eq!(diff.range.end, 200, "frame {f}: lost bottom rows ({:?})", diff.range);
    }
}

#[test]
fn double_nested_virtual_in_ride_bottom_records_row_height_and_grows_monotonically() {
    struct State {
        open: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let open = s.open;
        let timeline = col()
            .key("timeline")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                11,
                100.0,
                |_: &State, i| Cow::Owned(if i == 10 { "c-0".to_owned() } else { format!("m{i}") }),
                move |_: &State, i| {
                    if i < 10 {
                        return el().w_full().h(100.0);
                    }
                    let mut card = col()
                        .w_full()
                        .fold_glide(Spring::new(0.32, 0.0))
                        .child(el().key("hdr").w_full().h(28.0));
                    if open {
                        let rows = col()
                            .key("rows")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                8,
                                36.0,
                                |_: &State, r| Cow::Owned(format!("r{r}")),
                                |_: &State, r| {
                                    if r == 0 {
                                        col().w_full().child(
                                            col()
                                                .key("diff")
                                                .w_full()
                                                .growth(GrowthSpec::default())
                                                .virtual_rows(
                                                    200,
                                                    20.0,
                                                    |_: &State, l| Cow::Owned(format!("l{l}")),
                                                    |_: &State, _| el().w_full().h(20.0),
                                                ),
                                        )
                                    } else {
                                        el().w_full().h(36.0)
                                    }
                                },
                            );
                        card = card.child(
                            col().key("steps").w_full().ride_bottom(f32::NEG_INFINITY).child(rows),
                        );
                    }
                    card
                },
            );
        col().key("scroll").size(800.0, 600.0).scroll(ScrollSpec { stick_bottom: true }).child(timeline)
    }

    let mut rt = Runtime::new(State { open: false }, view, (800.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.scroll_pinned("scroll"), Some(true));

    rt.update(|s, tx| {
        s.open = true;
        tx.animated();
    });
    rt.frame(1.0 / 60.0);

    let (_, rows) = find_virtual(&rt, "/rows");
    let row0_h = rows.measured_height(0).expect("rows must record row 0 measured height on pass 1");
    assert!((row0_h - 4000.0).abs() <= 1.0, "row 0 height stuck at {row0_h}, expected 4000.0");
    assert!(rows.extent() >= 4250.0, "rows extent collapsed to {}", rows.extent());
    assert!(!rows.passed() && !rows.range.is_empty(), "rows evicted: passed={} range={:?}", rows.passed(), rows.range);
    let (_, diff) = find_virtual(&rt, "/diff");
    assert_eq!(diff.range.end, 200, "diff must mount bottom lines on frame 1, got {:?}", diff.range);
    assert!(diff.range.start > 0, "diff must not mount from line 0 on frame 1, got {:?}", diff.range);

    let mut prev_gh = grow_height_of(&rt, "c-0");
    assert!(
        prev_gh < 1.5 * 600.0,
        "expected c-0 to start actively growing below 1.5 * viewport (900 pt), got {prev_gh}"
    );
    let mut crossed_threshold = false;
    for f in 1..=45 {
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.scroll_pinned("scroll"), Some(true), "frame {f}: lost bottom pin");
        let gh = grow_height_of(&rt, "c-0");
        assert!(gh >= prev_gh - 0.5, "frame {f}: g.h oscillated backward from {prev_gh} to {gh}");
        if gh > 1.5 * 600.0 {
            crossed_threshold = true;
        }
        prev_gh = gh;
        let (_, rows) = find_virtual(&rt, "/rows");
        assert!(!rows.passed(), "frame {f}: rows set passed=true at g.h={gh}");
        assert!(!rows.range.is_empty(), "frame {f}: rows evicted all rows at g.h={gh}");
        assert!(rows.extent() >= 4250.0, "frame {f}: rows extent collapsed to {}", rows.extent());
        let (_, diff) = find_virtual(&rt, "/diff");
        assert_eq!(diff.range.end, 200, "frame {f}: diff lost bottom rows ({:?}) at g.h={gh}", diff.range);
    }
    assert!(crossed_threshold, "expected g.h to cross 1.5 * viewport (900 pt), ended at {prev_gh}");
}

#[test]
fn non_ride_bottom_and_clamped_or_stretch_growing_parent_and_steady_state_unchanged() {
    #[derive(Clone, Copy)]
    enum Mode {
        Plain,
        Stretch,
        ClampedAtTop,
    }
    struct State {
        open: bool,
        mode: Mode,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut card = col()
            .key("card")
            .w_full()
            .fold_glide(Spring::new(0.28, 0.0))
            .child(el().key("hdr").w_full().h(28.0));
        if s.open {
            let diff = col()
                .key("diff")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_rows(
                    200,
                    20.0,
                    |_: &State, i| Cow::Owned(format!("d{i}")),
                    |_: &State, _| el().w_full().h(20.0),
                );
            let body = col().key("body").w_full().child(diff);
            let body = match s.mode {
                Mode::Plain => body,
                Mode::Stretch => body.stretch_bottom(),
                Mode::ClampedAtTop => body.ride_bottom(28.0),
            };
            card = card.child(body);
        }
        let mut outer = col().key("outer").w_full().growth(GrowthSpec::default());
        for i in 0..12 {
            outer = outer.child(el().key(format!("p{i}")).w_full().h(80.0));
        }
        outer = outer.child(card);
        col().key("scroll").size(600.0, 400.0).scroll(ScrollSpec { stick_bottom: true }).child(outer)
    }

    for mode in [Mode::Plain, Mode::Stretch, Mode::ClampedAtTop] {
        let mut rt = Runtime::new(State { open: false, mode }, view, (600.0, 400.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.update(|s, tx| {
            s.open = true;
            tx.animated();
        });
        rt.frame(1.0 / 60.0);
        let (_, diff) = find_virtual(&rt, "/diff");
        assert_eq!(diff.range.start, 0, "early growth must keep top rows mounted, got {:?}", diff.range);

        for _ in 0..240 {
            rt.frame(1.0 / 60.0);
            if !rt.animating {
                break;
            }
        }
        assert!(!rt.animating, "expected growth animation to settle");
        assert_eq!(rt.scroll_pinned("scroll"), Some(true));
        let (_, diff) = find_virtual(&rt, "/diff");
        assert_eq!(diff.range.end, 200, "steady-state bottom-pinned list must mount tail, got {:?}", diff.range);
    }
}

#[test]
fn enclosing_growth_does_not_clamp_negative_eff_top_for_ride_bottom() {
    use crate::runtime::virtual_list::enclosing_growth::{
        TreeGrowthMode, at_in_tree_state, locate_in_tree_state, project_in_tree_state,
    };

    struct State {
        open: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut card = col()
            .key("card")
            .w_full()
            .fold_glide(Spring::new(0.4, 0.0))
            .child(el().key("hdr").w_full().h(28.0));
        if s.open {
            let diff = col()
                .key("diff")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_rows(
                    200,
                    20.0,
                    |_: &State, i| Cow::Owned(format!("d{i}")),
                    |_: &State, _| el().w_full().h(20.0),
                );
            card = card.child(col().key("body").w_full().ride_bottom(f32::NEG_INFINITY).child(diff));
        }
        let outer = col()
            .key("outer")
            .w_full()
            .growth(GrowthSpec::default())
            .children([el().key("pad").w_full().h(72.0), card]);
        col().key("scroll").size(400.0, 300.0).scroll(ScrollSpec { stick_bottom: true }).child(outer)
    }

    let mut rt = Runtime::new(State { open: false }, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.open = true;
        tx.animated();
    });
    rt.frame(1.0 / 60.0);

    let (diff_path, diff_ref) = find_virtual(&rt, "/diff");
    assert_eq!(diff_ref.range.end, 200, "short-timeline ride_bottom must mount bottom rows, got {:?}", diff_ref.range);
    let list_idx = rt.tree.index_of_path(diff_path).expect("diff node");
    let scroll_idx = rt.tree.index_of_path(&diff_ref.scroll_path).expect("scroll node");
    let geom = rt.tree.geom(&rt.commit.layout);
    let proj = project_in_tree_state(&rt.tree, geom, list_idx, scroll_idx, &rt.motion, TreeGrowthMode::Applied);
    assert!(proj.unsettled, "expected unsettled enclosing growth projection");
    assert!(proj.dy < -2000.0, "expected deeply negative ride_bottom dy, got {}", proj.dy);
    assert!(diff_ref.top + proj.dy < 0.0, "expected top + dy < 0, got top={} dy={}", diff_ref.top, proj.dy);

    for raw_scroll in [0.0, 500.0] {
        let expected = (raw_scroll - (diff_ref.top + proj.dy)).max(0.0);
        let (off, pinned) = at_in_tree_state(
            &rt.tree, geom, list_idx, scroll_idx, Some(&rt.motion), diff_ref,
            raw_scroll, true, TreeGrowthMode::Applied,
        );
        assert!(!pinned);
        assert!(
            (off - expected).abs() <= 1e-6,
            "raw_scroll={raw_scroll}: expected unclamped offset {expected}, got {off} (top={}, dy={})",
            diff_ref.top, proj.dy
        );
        let mut cloned = diff_ref.clone();
        let (loc_off, loc_pinned) = locate_in_tree_state(
            &rt.tree, geom, list_idx, scroll_idx, Some(&rt.motion), &mut cloned,
            raw_scroll, true, TreeGrowthMode::Applied,
        );
        assert!(!loc_pinned);
        assert!((loc_off - expected).abs() <= 1e-6);
    }
}

fn node_id_of<S: 'static>(rt: &Runtime<S>, key: &str) -> NodeId { node_of(rt, key).id }
fn node_path_of<S: 'static>(rt: &Runtime<S>, key: &str) -> String { node_of(rt, key).path.to_string() }

#[test]
fn nested_move_riders_on_growth_row_stop_apply_both_shifts() {
    use crate::growth::GrowTrack;
    use crate::runtime::virtual_list::enclosing_growth::{
        EnclosingGrowth, GrowthLink, GrowthRowLink, PrelayoutInput, RideBottomLink,
        TreeGrowthMode, project_in_tree_state, project_prelayout,
    };

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let diff = col().key("diff").w_full().growth(GrowthSpec::default())
            .virtual_rows(100, 20.0, |_: &(), i| Cow::Owned(format!("d{i}")), |_: &(), _| el().w_full().h(20.0));
        let child = col().key("child").w_full().ride_bottom(f32::NEG_INFINITY).child(diff);
        let inner_row = col().key("inner_row").w_full().ride_bottom(f32::NEG_INFINITY).child(child);
        let inner_stack = col().key("inner_stack").w_full().growth(GrowthSpec::default())
            .children([el().key("sib").w_full().h(100.0), inner_row]);
        let outer_row = col().key("outer_row").w_full().children([el().key("hdr").w_full().h(28.0), inner_stack]);
        let outer_stack = col().key("outer_stack").w_full().growth(GrowthSpec::default()).child(outer_row);
        col().key("scroll").size(600.0, 400.0).scroll(ScrollSpec { stick_bottom: true }).child(outer_stack)
    }

    let mut rt = Runtime::new((), view, (600.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let outer_stack_id = node_id_of(&rt, "outer_stack");
    let outer_row_id = node_id_of(&rt, "outer_row");
    let inner_row_id = node_id_of(&rt, "inner_row");
    let sib_id = node_id_of(&rt, "sib");
    let outer_stack_path = node_path_of(&rt, "outer_stack");
    let outer_row_path = node_path_of(&rt, "outer_row");
    let inner_stack_path = node_path_of(&rt, "inner_stack");
    let inner_row_path = node_path_of(&rt, "inner_row");
    let child_path = node_path_of(&rt, "child");

    // `sib` lags by 60 pt (`40` vs `100`), `inner_row` lags by 1500 pt (`500` vs `2000`),
    // so `inner_stack` deficit is 1560 pt. `outer_row` presents `1760 - 1560 = 200 pt`
    // against `2128 pt` layout. `apply_ride_bottom_cold` gives `child` `-1500` against
    // `inner_row` and `inner_row` `-1928` against `outer_row` (absorbing `sib`'s `-60`),
    // for a combined shift of `-3428 pt`.
    rt.motion.grows.insert(sib_id, GrowTrack::settled(40.0));
    rt.motion.grows.insert(inner_row_id, GrowTrack::settled(500.0));
    rt.motion.grows.insert(outer_row_id, GrowTrack::settled(1760.0));
    rt.motion.stacks.get_mut(&outer_stack_id).expect("outer stack").nested_deficits.insert(outer_row_id, 1560.0);

    let (diff_path, diff_ref) = find_virtual(&rt, "/diff");
    let list_idx = rt.tree.index_of_path(diff_path).expect("diff node");
    let scroll_idx = rt.tree.index_of_path(&diff_ref.scroll_path).expect("scroll node");
    let geom = rt.tree.geom(&rt.commit.layout);
    let expected_dy = -3428.0f64;

    let applied = project_in_tree_state(&rt.tree, geom, list_idx, scroll_idx, &rt.motion, TreeGrowthMode::Applied);
    assert!(applied.unsettled);
    assert!((applied.dy - expected_dy).abs() <= 1e-3, "Applied dy={} != {expected_dy}", applied.dy);

    let mut tx = Tx::default();
    tx.animated();
    let pre = project_in_tree_state(
        &rt.tree, geom, list_idx, scroll_idx, &rt.motion,
        TreeGrowthMode::PreApply { tx: Some(&tx), first: false, reduced_motion: false, viewport: (600.0, 400.0), geom },
    );
    assert!(pre.unsettled);
    assert!((pre.dy - expected_dy).abs() <= 1e-3, "PreApply dy={} != {expected_dy}", pre.dy);

    let neg_inf = f32::NEG_INFINITY.to_bits();
    let outer_link = GrowthLink {
        row: Some(GrowthRowLink { stack_path: &outer_stack_path, row_path: &outer_row_path, virtual_mount: false, is_ride_stop: true }),
        ride: None,
        prev: EnclosingGrowth::Empty,
    };
    let inner_link = GrowthLink {
        row: Some(GrowthRowLink { stack_path: &inner_stack_path, row_path: &inner_row_path, virtual_mount: false, is_ride_stop: true }),
        ride: Some(RideBottomLink { path: &inner_row_path, min_top_bits: neg_inf }),
        prev: EnclosingGrowth::Linked(&outer_link),
    };
    let child_link = GrowthLink {
        row: None,
        ride: Some(RideBottomLink { path: &child_path, min_top_bits: neg_inf }),
        prev: EnclosingGrowth::Linked(&inner_link),
    };
    let eff_top = project_prelayout(PrelayoutInput {
        enclosing: EnclosingGrowth::Linked(&child_link), list_path: diff_path, list_committed: Some(list_idx),
        prev_scroll: Some(scroll_idx), prior_list_extent: diff_ref.extent(), trusts_estimates: false,
        nodes: &rt.tree.nodes, geom, path_ids: &rt.tree.path_ids, node_index: &rt.tree.node_index,
        motion: Some(&rt.motion), virtuals: &rt.commit.virtuals, v: diff_ref, raw_scroll: 0.0,
        held: true, tx: &tx, first: false, reduced_motion: false, viewport: (600.0, 400.0),
    })
    .expect("prelayout must report unsettled");
    let expected_eff_top = diff_ref.top + expected_dy;
    assert!((eff_top - expected_eff_top).abs() <= 1e-3, "prelayout eff_top={eff_top} != {expected_eff_top}");
}

#[test]
fn pre_apply_ride_bottom_counts_newly_closing_nested_row() {
    use crate::growth::GrowTrack;
    use crate::runtime::virtual_list::enclosing_growth::{TreeGrowthMode, project_in_tree_state};

    struct State {
        show_keep: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut inner_stack = col().key("inner_stack").w_full().gap(8.0).growth(GrowthSpec::default());
        if s.show_keep {
            inner_stack = inner_stack.child(el().key("keep").w_full().h(100.0));
        }
        let list = col().key("list").w_full().growth(GrowthSpec::default())
            .virtual_rows(40, 20.0, |_: &State, i| Cow::Owned(format!("l{i}")), |_: &State, _| el().w_full().h(20.0));
        let steps = col().key("steps").w_full().ride_bottom(f32::NEG_INFINITY).children([inner_stack, list]);
        let outer_row = col().key("outer_row").w_full().children([el().key("hdr").w_full().h(28.0), steps]);
        let outer_stack = col().key("outer_stack").w_full().growth(GrowthSpec::default()).child(outer_row);
        col().key("scroll").size(400.0, 300.0).scroll(ScrollSpec { stick_bottom: true }).child(outer_stack)
    }

    let tall_id = NodeId(999_999);
    let mut anim_tx = Tx::default();
    anim_tx.animated();

    // Case 1: removing a 2000 pt row while a 100 pt sibling survives (`gap = 8` included).
    let mut rt = Runtime::new(State { show_keep: true }, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let outer_row_id = node_id_of(&rt, "outer_row");
    let inner_stack_id = node_id_of(&rt, "inner_stack");
    rt.motion.grows.insert(tall_id, GrowTrack::settled(2000.0));
    rt.motion.stacks.get_mut(&inner_stack_id).expect("inner stack").order.insert(0, tall_id);
    rt.motion.grows.insert(outer_row_id, GrowTrack::settled(2936.0));
    let (list_path, list_ref) = find_virtual(&rt, "/list");
    let list_idx = rt.tree.index_of_path(list_path).expect("list node");
    let scroll_idx = rt.tree.index_of_path(&list_ref.scroll_path).expect("scroll node");
    {
        let geom = rt.tree.geom(&rt.commit.layout);
        let proj = project_in_tree_state(
            &rt.tree, geom, list_idx, scroll_idx, &rt.motion,
            TreeGrowthMode::PreApply { tx: Some(&anim_tx), first: false, reduced_motion: false, viewport: (400.0, 300.0), geom },
        );
        assert!(proj.dy.abs() <= 1e-3, "newly closing 2000 pt row must not inject spurious shift: dy={}", proj.dy);
    }

    // While outer_row is also actively growing (`500` vs `2936`), deficit still offsets layout.
    rt.motion.grows.get_mut(&outer_row_id).unwrap().h = 500.0;
    let geom = rt.tree.geom(&rt.commit.layout);
    let proj_grow = project_in_tree_state(
        &rt.tree, geom, list_idx, scroll_idx, &rt.motion,
        TreeGrowthMode::PreApply { tx: Some(&anim_tx), first: false, reduced_motion: false, viewport: (400.0, 300.0), geom },
    );
    assert!(
        (proj_grow.dy - (500.0 - 2936.0)).abs() <= 1e-3,
        "expected dy=-2436.0 while outer_row grows, got {}",
        proj_grow.dy
    );

    // Case 2: removing the sole row (`live_count == 0`, no trailing gap) with nested deficit 400 pt.
    let mut rt_empty = Runtime::new(State { show_keep: false }, view, (400.0, 300.0), Env::new(true, 1.0));
    rt_empty.frame(0.0);
    let outer_row_id = node_id_of(&rt_empty, "outer_row");
    let inner_stack_id = node_id_of(&rt_empty, "inner_stack");
    rt_empty.motion.grows.insert(tall_id, GrowTrack::settled(2000.0));
    let inner = rt_empty.motion.stacks.get_mut(&inner_stack_id).expect("inner stack");
    inner.order.push(tall_id);
    inner.nested_deficits.insert(tall_id, 400.0);
    // `outer_row` layout is `28 + 800 = 828`; sole newly closing row has `eff_h = 1600`, no gap.
    rt_empty.motion.grows.insert(outer_row_id, GrowTrack::settled(2428.0));
    let (list_path, list_ref) = find_virtual(&rt_empty, "/list");
    let list_idx = rt_empty.tree.index_of_path(list_path).expect("list node");
    let scroll_idx = rt_empty.tree.index_of_path(&list_ref.scroll_path).expect("scroll node");
    let geom = rt_empty.tree.geom(&rt_empty.commit.layout);
    let proj_empty = project_in_tree_state(
        &rt_empty.tree, geom, list_idx, scroll_idx, &rt_empty.motion,
        TreeGrowthMode::PreApply { tx: Some(&anim_tx), first: false, reduced_motion: false, viewport: (400.0, 300.0), geom },
    );
    assert!(proj_empty.dy.abs() <= 1e-3, "sole newly closing row dy={} != 0.0", proj_empty.dy);
}
