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

    fn view(s: &State, _: &mut Cx<State>) -> El {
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

    fn view(s: &State, _: &mut Cx<State>) -> El {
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
            (idx >= 3 && e.rect[1] >= 100.0 && e.rect[1] <= 240.0).then_some((idx, key, e.rect[1]))
        })
        .next()
        .expect("expected visible anchor row");

    let grow_idx = anchor_idx - 2;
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