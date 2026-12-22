use super::*;
use crate::el::GrowthSpec;

/// An active `Motion::Fold` expanding from `28 -> 500 pt` keeps gliding smoothly when a child row
/// appends (`500 -> 532 pt`) on an unprompted commit (`Commit::Unprompted`), instead of snapping
/// to `532 pt` in a single frame. An explicit `tx.instant()` (`Commit::Instant`) still snaps the
/// fold immediately.
#[test]
fn active_fold_preserves_motion_across_unprompted_append_while_explicit_instant_snaps() {
    #[derive(Default)]
    struct State {
        open: bool,
        extra_rows: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut fold = col()
            .key("fold")
            .w_full()
            .fold_glide(rune_motion::Spring::new(0.24, 0.0))
            .child(el().key("hdr").w_full().h(28.0));
        if s.open {
            fold = fold.child(el().key("body").w_full().h(472.0));
            for k in 0..s.extra_rows {
                fold = fold.child(el().key(format!("extra-{k}")).w_full().h(32.0));
            }
        }
        col().key("root").child(
            col().key("stack").w_full().growth(GrowthSpec::default()).children([
                el().key("above").w_full().h(40.0),
                fold,
                el().key("below").w_full().h(40.0),
            ]),
        )
    }

    let mut rt = Runtime::new(State::default(), view, (400.0, 900.0), Env::new(true, 1.0));
    rt.motion.motion_needs_cause = true;
    rt.frame(0.0);

    let fold_id = |rt: &Runtime<State>| {
        rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("fold")).expect("fold node").id
    };
    let fold_rect_h = |rt: &Runtime<State>| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some("fold")).expect("fold element").rect[3]
    };

    assert!((fold_rect_h(&rt) - 28.0).abs() < 0.01);

    // Open fold on a prompted animated commit (28 -> 500 pt).
    rt.update(|s, tx| {
        s.open = true;
        tx.animated();
    });
    for _ in 0..5 {
        rt.frame(1.0 / 120.0);
    }
    let id = fold_id(&rt);
    let mid_h = fold_rect_h(&rt);
    assert!(
        mid_h > 35.0 && mid_h < 450.0,
        "fold should be mid-flight around t=41.7ms, got {mid_h}"
    );
    assert!(rt.motion.grows[&id].moving(), "fold track must be actively moving");

    // Append a 32 pt child (500 -> 532 pt) on an unprompted commit (`Commit::Unprompted`).
    rt.update(|s, _| {
        s.extra_rows = 1;
    });
    rt.frame(1.0 / 120.0);

    let after_unprompted = fold_rect_h(&rt);
    let track = rt.motion.grows[&id];
    assert!(
        after_unprompted >= mid_h && after_unprompted < 500.0 && after_unprompted - mid_h < 60.0,
        "unprompted append must continue gliding smoothly without snapping: before={mid_h} after={after_unprompted}"
    );
    assert!((track.target - 532.0).abs() < 0.01, "target updated to 532 pt, got {}", track.target);
    assert!(track.moving(), "fold track must keep moving after unprompted retarget");

    // Explicit `tx.instant()` (`Commit::Instant`) with a height change still snaps immediately.
    rt.update(|s, tx| {
        s.extra_rows = 2;
        tx.instant();
    });
    rt.frame(1.0 / 120.0);

    let after_instant = fold_rect_h(&rt);
    let snapped = rt.motion.grows[&id];
    assert!(
        (after_instant - 564.0).abs() < 0.01,
        "explicit tx.instant() must snap immediately to 564 pt, got {after_instant}"
    );
    assert!(!snapped.moving(), "explicit tx.instant() must settle the fold track");
}

/// An active `Motion::Fold` expanding inside a detached (`!pinned`) virtual scrollport must not be
/// reset via `GrowTrack::restarted(h)` when `apply_keeps` drains `keeps` and invokes
/// `commit_virtual_scroll(app, &Tx::default())` (causing `row_reading` to be true).
#[test]
fn active_fold_in_detached_virtual_scrollport_survives_row_reading_virtual_commit() {
    fn view(open: &bool, _: &mut Cx<bool>) -> El {
        let is_open = *open;
        let rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                40,
                80.0,
                |_: &bool, i| {
                    if i == 20 {
                        std::borrow::Cow::Borrowed("fold")
                    } else {
                        std::borrow::Cow::Owned(format!("row-{i}"))
                    }
                },
                move |_: &bool, i| {
                    if i == 20 {
                        let mut group = col().w_full().child(el().key("hdr").w_full().h(28.0));
                        if is_open {
                            group = group.child(el().key("body").w_full().h(472.0));
                        }
                        col()
                            .w_full()
                            .fold_glide(rune_motion::Spring::new(0.24, 0.0))
                            .child(group)
                    } else {
                        el().w_full().h(80.0)
                    }
                },
            );
        col()
            .key("scroll")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: true })
            .child(rows)
    }

    let mut rt = Runtime::new(false, view, (300.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // Detach the stick_bottom viewport in the middle of the virtual list with row 20 in view.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 1550.0));
    for _ in 0..4 {
        rt.frame(1.0 / 120.0);
    }
    let scroll_id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("scroll")).expect("scroll").id;
    assert!(!rt.scroll.scrolls[&scroll_id].pinned(), "scrollport must start detached");

    // Start expanding the fold while holding it on screen.
    rt.update(|open, tx| {
        *open = true;
        tx.keep_on_screen("fold");
        tx.animated();
    });
    for _ in 0..3 {
        rt.frame(1.0 / 120.0);
    }
    let fold_id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("fold")).expect("fold").id;
    let before = rt.motion.grows[&fold_id];
    assert!(
        before.h > 30.0 && before.h < 450.0 && before.v > 0.0 && before.moving(),
        "fold must be mid-flight before virtual scroll commit: {before:?}"
    );
    assert!(!rt.scroll.scrolls[&scroll_id].pinned(), "scrollport must remain detached");

    // Reproduce `apply_keeps` draining `keeps` and running `commit_virtual_scroll(app, &Tx::default())`,
    // which evaluates `reader == true && reading == true && row_reading == true`.
    let commits_before = rt.commit.commits;
    rt.with_scoped_driver(|core, app| {
        let keeps = core.scroll.requests.take_keeps();
        core.commit_virtual_scroll(app, &Tx::default());
        core.scroll.requests.restore_keeps(keeps);
    });
    assert!(rt.commit.commits > commits_before, "commit_virtual_scroll must run a commit");

    let after = rt.motion.grows[&fold_id];
    assert!(
        (after.h - before.h).abs() < 1e-3 && after.h < 450.0,
        "row_reading must not snap active fold via restarted(h): before={} after={}",
        before.h,
        after.h
    );
    assert!(after.v > 0.0 && after.moving(), "active fold velocity and motion must be preserved: {after:?}");

    // Confirm the fold finishes gliding cleanly to its full 500 pt target.
    for _ in 0..120 {
        rt.frame(1.0 / 120.0);
    }
    let final_h = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("fold")).expect("fold").rect[3];
    assert!((final_h - 500.0).abs() < 0.5, "fold must settle to 500 pt, got {final_h}");
    assert!(!rt.animating, "runtime must settle cleanly");
}

/// Resizing the viewport while an active fold is expanding inside a detached (`!pinned`) virtual
/// scrollport must still snap the fold even when its target height does not change across the
/// resize (`(h - g.target).abs() <= 1e-4`).
#[test]
fn resized_snaps_detached_active_fold_even_with_unchanged_target_height() {
    fn view(open: &bool, _: &mut Cx<bool>) -> El {
        let is_open = *open;
        let rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                40,
                80.0,
                |_: &bool, i| {
                    if i == 20 {
                        std::borrow::Cow::Borrowed("fold")
                    } else {
                        std::borrow::Cow::Owned(format!("row-{i}"))
                    }
                },
                move |_: &bool, i| {
                    if i == 20 {
                        let mut group = col().w_full().child(el().key("hdr").w_full().h(28.0));
                        if is_open {
                            group = group.child(el().key("body").w_full().h(472.0));
                        }
                        col()
                            .w_full()
                            .fold_glide(rune_motion::Spring::new(0.24, 0.0))
                            .child(group)
                    } else {
                        el().w_full().h(80.0)
                    }
                },
            );
        col()
            .key("scroll")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: true })
            .child(rows)
    }

    let mut rt = Runtime::new(false, view, (300.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 1550.0));
    for _ in 0..4 {
        rt.frame(1.0 / 120.0);
    }
    let scroll_id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("scroll")).expect("scroll").id;
    assert!(!rt.scroll.scrolls[&scroll_id].pinned(), "scrollport must start detached");

    rt.update(|open, tx| {
        *open = true;
        tx.keep_on_screen("fold");
        tx.animated();
    });
    for _ in 0..3 {
        rt.frame(1.0 / 120.0);
    }
    let fold_id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("fold")).expect("fold").id;
    let mid = rt.motion.grows[&fold_id];
    assert!(mid.h > 30.0 && mid.h < 450.0 && mid.moving(), "fold must be mid-flight before resize: {mid:?}");

    // Resize width only: fold target remains 500.0 pt (`(h - g.target).abs() <= 1e-4`).
    rt.set_viewport((360.0, 600.0), 1.0);
    rt.frame(1.0 / 120.0);

    let after = rt.motion.grows[&fold_id];
    assert!(
        (after.h - 500.0).abs() < 0.5 && !after.moving(),
        "viewport resize must snap detached active fold even with unchanged target height: {after:?}"
    );
}

/// The card, its painted corner arcs and its footer have one bottom even mid-reversal.
#[test]
fn rounded_card_and_footer_follow_the_same_edge_through_a_fold_reversal() {
    fn view(open: &bool, _: &mut Cx<bool>) -> El {
        let card = col().key("card").w_full().stretch_bottom()
            .fill(crate::Color::WHITE).radius(10.0)
            .child(el().key("words").w_full().h(if *open { 492.0 } else { 120.0 }))
            .child(el().key("footer").w_full().h(28.0).ride_bottom(0.0));
        col().key("root").child(
            col().key("rows").w_full().growth(GrowthSpec::default())
                .child(col().key("fold").w_full().fold_glide(rune_motion::Spring::new(0.20, 0.0))
                    .fold_feather(0.0).pt(12.0).child(card).child(el().h(8.0)))
                .child(el().key("next").h(22.0))
        )
    }
    for scale in [1.0, 1.5, 2.0] {
        let mut rt = Runtime::new(false, view, (480.0, 760.0), Env::new(true, scale));
        rt.frame(0.0);
        let mut moving = 0;
        // Reverse twice mid-flight, then give the stack's own frame spring 750 ms
        // to settle. It can outlast the fold by a few ticks at higher scales.
        for (open, ticks) in [(true, 7), (false, 4), (true, 90), (false, 90)] {
            rt.update(move |state, tx| { *state = open; tx.animated(); });
            for _ in 0..ticks {
                rt.frame(1.0 / 120.0);
                let elements = rt.elements();
                let rect = |key: &str| elements.iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
                let footer = rect("footer");
                let bottom = rect("next")[1] - 8.0;
                let bg = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.radii[3] > 0.0).unwrap();
                let edge = (bg.rect[1] + bg.rect[3]) / scale;
                assert!((edge - bottom).abs() <= 0.51, "card {edge}, row {bottom} at {scale}x");
                assert!((footer[1] + footer[3] - bottom).abs() <= 0.51, "footer {footer:?}, row {bottom}");
                assert!(bg.clip[3] >= edge * scale - 0.51, "rounded edge clipped off");
                assert_eq!(bg.radii[2..], [10.0 * scale; 2]);
                assert_eq!(rect("words")[1], 12.0, "stretching the card must not slide its contents");
                moving += usize::from(bottom > 161.0 && bottom < 531.0);
            }
        }
        assert!(moving > 10);
        assert!(!rt.animating, "stack still active after closing at {scale}x");
    }
}

/// When a new `0 -> 32 pt` nested growth row appends on an unprompted commit (`Commit::Unprompted`)
/// inside an `El::ride_bottom` container while the enclosing fold is actively opening, the nested
/// row must start from `0 pt` rather than snapping to `32 pt`, and `ride_bottom` must subtract its
/// unrevealed height so existing visible siblings are not yanked `-32 pt` upward behind the header.
#[test]
fn ride_bottom_accounts_for_unrevealed_nested_growth_row_without_yanking_siblings() {
    struct State {
        open: bool,
        count: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut fold = col()
            .key("fold")
            .w_full()
            .fold_glide(rune_motion::Spring::new(0.24, 0.0))
            .child(el().key("hdr").w_full().h(28.0));
        if s.open {
            let mut inner = col().key("inner").w_full().growth(GrowthSpec::default());
            for k in 0..s.count {
                inner = inner.child(el().key(format!("step-{k}")).w_full().h(32.0));
            }
            fold = fold.child(col().key("body").w_full().ride_bottom(f32::NEG_INFINITY).child(inner));
        }
        col().key("root").child(
            col().key("outer").w_full().growth(GrowthSpec::default()).children([
                el().key("before").w_full().h(40.0),
                fold,
                el().key("after").w_full().h(40.0),
            ]),
        )
    }

    let y_of = |rt: &Runtime<State>, key: &str| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).expect(key).rect[1]
    };
    let h_of = |rt: &Runtime<State>, key: &str| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).expect(key).rect[3]
    };

    let mut rt = Runtime::new(State { open: false, count: 10 }, view, (400.0, 900.0), Env::new(true, 1.0));
    rt.motion.motion_needs_cause = true;
    rt.frame(0.0);

    // Open fold (28 -> 348 pt) and step into mid-open.
    rt.update(|s, tx| {
        s.open = true;
        tx.animated();
    });
    for _ in 0..4 {
        rt.frame(1.0 / 120.0);
    }
    let fold_h_before = h_of(&rt, "fold");
    let step9_y_before = y_of(&rt, "step-9");
    assert!(
        fold_h_before > 40.0 && fold_h_before < 300.0,
        "fold must be mid-open before nested append, got {fold_h_before}"
    );
    // `step-9` rides flush with `fold`'s presented bottom (`40.0 + fold_h_before`).
    assert!(
        ((step9_y_before + 32.0) - (40.0 + fold_h_before)).abs() < 0.5,
        "step-9 bottom ({}) should match fold bottom ({})",
        step9_y_before + 32.0,
        40.0 + fold_h_before
    );

    // Append a new 32 pt nested growth row mid-open on an actual unprompted commit (`Tx::default()`).
    rt.update(|s, _| {
        s.count = 11;
    });
    rt.frame(0.0);

    let step9_y_after = y_of(&rt, "step-9");
    let step10_h = h_of(&rt, "step-10");
    assert!(
        step10_h < 0.5,
        "unprompted nested row inside active outer fold must mount at 0 pt before stepping, got {step10_h}"
    );
    assert!(
        (step9_y_after - step9_y_before).abs() < 0.5,
        "existing visible sibling must not jump -32 pt upward when nested row mounts at 0 pt: before={step9_y_before} after={step9_y_after}"
    );

    // Advance to rest: `step-9` must never take a sudden upward jump, and the fold settles cleanly.
    let mut prev_y = step9_y_after;
    for frame in 1..=120 {
        rt.frame(1.0 / 120.0);
        let cur_y = y_of(&rt, "step-9");
        assert!(
            cur_y >= prev_y - 12.0,
            "frame {frame}: step-9 jumped upward from {prev_y} to {cur_y}"
        );
        prev_y = cur_y;
    }
    assert!((h_of(&rt, "fold") - 380.0).abs() < 0.5, "fold settles to 380 pt");
    assert!((y_of(&rt, "step-0") - 68.0).abs() < 0.5, "step-0 rests directly below header");
    assert!(!rt.animating, "runtime settles after nested append");

    // Appending another 32 pt nested growth row once the fold is already settled must neither yank
    // siblings upward nor push `body` downward below the header.
    let step0_before = y_of(&rt, "step-0");
    rt.update(|s, tx| {
        s.count = 12;
        tx.animated();
    });
    rt.frame(0.0);
    let step0_after = y_of(&rt, "step-0");
    assert!(
        (step0_after - step0_before).abs() < 0.5,
        "settled fold nested append must keep step-0 pinned below header: before={step0_before} after={step0_after}"
    );
}

/// Side-by-side nested growth stacks inside a horizontal row within an `El::ride_bottom` container
/// must combine by maximum parallel contribution rather than summing both stacks' deficits into 2x.
#[test]
fn ride_bottom_side_by_side_nested_stacks_do_not_overcount() {
    struct State {
        open: bool,
        count: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut fold = col()
            .key("fold")
            .w_full()
            .fold_glide(rune_motion::Spring::new(0.24, 0.0))
            .child(el().key("hdr").w_full().h(28.0));
        if s.open {
            let mut left = col().key("left").w(180.0).growth(GrowthSpec::default());
            let mut right = col().key("right").w(180.0).growth(GrowthSpec::default());
            for k in 0..s.count {
                left = left.child(el().key(format!("left-{k}")).w_full().h(32.0));
                right = right.child(el().key(format!("right-{k}")).w_full().h(32.0));
            }
            let pair = crate::row().key("pair").w_full().child(left).child(right);
            fold = fold.child(col().key("body").w_full().ride_bottom(f32::NEG_INFINITY).child(pair));
        }
        col().key("root").child(
            col().key("outer").w_full().growth(GrowthSpec::default()).children([
                el().key("before").w_full().h(40.0),
                fold,
                el().key("after").w_full().h(40.0),
            ]),
        )
    }

    let y_of = |rt: &Runtime<State>, key: &str| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).expect(key).rect[1]
    };

    let mut rt = Runtime::new(State { open: false, count: 10 }, view, (400.0, 900.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.update(|s, tx| {
        s.open = true;
        tx.animated();
    });
    for _ in 0..4 {
        rt.frame(1.0 / 120.0);
    }
    let left9_before = y_of(&rt, "left-9");

    // Append one 32 pt row to both side-by-side stacks simultaneously: layout grows +32 pt, not +64 pt.
    rt.update(|s, tx| {
        s.count = 11;
        tx.animated();
    });
    rt.frame(0.0);

    let left9_after = y_of(&rt, "left-9");
    assert!(
        (left9_after - left9_before).abs() < 0.5,
        "side-by-side stacks must not overcount deficit into +32 pt downward jump: before={left9_before} after={left9_after}"
    );
}

/// A collapsing nested growth row (`64 -> 32 pt`) inside an `El::ride_bottom` container while the
/// enclosing fold is opening must preserve its signed negative deficit so visible siblings do not
/// jump `+32 pt` downward before the inner spring advances.
#[test]
fn ride_bottom_collapsing_nested_row_does_not_jump_siblings_downward() {
    struct State {
        open: bool,
        tall_last: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut fold = col()
            .key("fold")
            .w_full()
            .fold_glide(rune_motion::Spring::new(0.24, 0.0))
            .child(el().key("hdr").w_full().h(28.0));
        if s.open {
            let mut inner = col().key("inner").w_full().growth(GrowthSpec::default());
            for k in 0..9 {
                inner = inner.child(el().key(format!("step-{k}")).w_full().h(32.0));
            }
            inner = inner.child(el().key("step-9").w_full().h(if s.tall_last { 64.0 } else { 32.0 }));
            fold = fold.child(col().key("body").w_full().ride_bottom(f32::NEG_INFINITY).child(inner));
        }
        col().key("root").child(
            col().key("outer").w_full().growth(GrowthSpec::default()).children([
                el().key("before").w_full().h(40.0),
                fold,
                el().key("after").w_full().h(40.0),
            ]),
        )
    }

    let y_of = |rt: &Runtime<State>, key: &str| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).expect(key).rect[1]
    };

    let mut rt = Runtime::new(State { open: false, tall_last: true }, view, (400.0, 900.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.update(|s, tx| {
        s.open = true;
        tx.animated();
    });
    for _ in 0..4 {
        rt.frame(1.0 / 120.0);
    }
    let step8_before = y_of(&rt, "step-8");

    // Collapse the bottom nested row from 64 -> 32 pt mid-open.
    rt.update(|s, tx| {
        s.tall_last = false;
        tx.animated();
    });
    rt.frame(0.0);

    let step8_after = y_of(&rt, "step-8");
    assert!(
        (step8_after - step8_before).abs() < 0.5,
        "collapsing nested row must not jump siblings downward before inner spring moves: before={step8_before} after={step8_after}"
    );

    for _ in 0..120 {
        rt.frame(1.0 / 120.0);
    }
    assert!(!rt.animating, "runtime settles after nested collapse");
}

/// Growth stacks inside a nested scrollport (including when a growth row itself is a scrollport)
/// must not leak their unrevealed height into an enclosing `El::ride_bottom` offset.
#[test]
fn ride_bottom_ignores_nested_scrollport_growth_rows() {
    struct State {
        open: bool,
        scroll_count: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut fold = col()
            .key("fold")
            .w_full()
            .fold_glide(rune_motion::Spring::new(0.24, 0.0))
            .child(el().key("hdr").w_full().h(28.0));
        if s.open {
            let mut scroll_inner = col().key("scroll-inner").w_full().growth(GrowthSpec::default());
            for k in 0..s.scroll_count {
                scroll_inner = scroll_inner.child(el().key(format!("srow-{k}")).w_full().h(32.0));
            }
            let scroll_row = col()
                .key("scroll-row")
                .w_full()
                .h(200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(scroll_inner);
            let inner = col()
                .key("inner")
                .w_full()
                .growth(GrowthSpec::default())
                .child(scroll_row)
                .child(el().key("tail").w_full().h(120.0));
            fold = fold.child(col().key("body").w_full().ride_bottom(f32::NEG_INFINITY).child(inner));
        }
        col().key("root").child(
            col().key("outer").w_full().growth(GrowthSpec::default()).children([
                el().key("before").w_full().h(40.0),
                fold,
                el().key("after").w_full().h(40.0),
            ]),
        )
    }

    let y_of = |rt: &Runtime<State>, key: &str| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).expect(key).rect[1]
    };

    let mut rt = Runtime::new(State { open: false, scroll_count: 8 }, view, (400.0, 900.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.update(|s, tx| {
        s.open = true;
        tx.animated();
    });
    for _ in 0..4 {
        rt.frame(1.0 / 120.0);
    }
    let tail_before = y_of(&rt, "tail");

    // Append 4 rows (+128 pt) inside the fixed-height scrollport growth row: outer layout is unchanged.
    rt.update(|s, tx| {
        s.scroll_count = 12;
        tx.animated();
    });
    rt.frame(0.0);

    let tail_after = y_of(&rt, "tail");
    assert!(
        (tail_after - tail_before).abs() < 0.5,
        "unrevealed growth inside a scrollport growth row must not shift enclosing ride_bottom siblings: before={tail_before} after={tail_after}"
    );
}

/// Invalidating between animation frames while a `virtual_rows` `fold_glide` row expands must keep
/// the next sibling mounted while its animated top stays inside the viewport (even when the
/// sibling is taller than `overscan * viewport`), then unmount it cleanly once the expanding row
/// pushes it past `viewport + overscan` or the viewport scrolls away.
#[test]
fn virtual_rows_keeps_visible_sibling_below_expanding_fold_glide_after_invalidate() {
    struct ListState {
        expanding_h: f32,
        sibling_h: f32,
    }
    fn build_view(_: &ListState, _: &mut Cx<ListState>) -> El {
        let list = col()
            .w_full()
            .key("items")
            .growth(GrowthSpec::default())
            .virtual_rows(
                40,
                40.0,
                |_: &ListState, i| format!("item-{i}").into(),
                |s: &ListState, i| {
                    let h = match i {
                        16 => s.expanding_h,
                        17 => s.sibling_h,
                        _ => 40.0,
                    };
                    col()
                        .w_full()
                        .h(h)
                        .fold_glide(rune_motion::Spring::new(0.30, 0.0))
                        .child(el().key(format!("hdr-{i}")).w_full().h(40.0))
                },
            )
            .virtual_rows_version(())
            .virtual_overscan(0.5, 0.25);
        col()
            .key("vp")
            .size(400.0, 400.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(list)
    }

    let dt = 1.0 / 60.0;
    let run_pair = |invalidate_mid_glide: bool| {
        let mut rt = Runtime::new(
            ListState {
                expanding_h: 40.0,
                sibling_h: 201.0,
            },
            build_view,
            (400.0, 400.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 480.0));
        for _ in 0..40 {
            rt.frame(dt);
        }
        rt.update(|s, tx| {
            s.expanding_h = 2400.0;
            tx.animated();
            tx.keep_on_screen("hdr-16");
        });
        rt.frame(dt);
        if invalidate_mid_glide {
            rt.invalidate();
        }
        rt.frame(dt);
        rt
    };

    let baseline = run_pair(false);
    let mut invalidated = run_pair(true);

    let (base_exp, _) = baseline
        .presented("item-16")
        .expect("baseline expanding row");
    let (base_sib, _) = baseline.presented("item-17").expect("baseline sibling row");
    let (inv_exp, _) = invalidated
        .presented("item-16")
        .expect("invalidated expanding row");
    let (inv_sib, _) = invalidated
        .presented("item-17")
        .expect("sibling taller than overscan (201 > 200) must stay mounted while visible");
    let (inv_hdr, _) = invalidated
        .presented("hdr-17")
        .expect("sibling header must stay mounted while visible");

    let exp_bottom = inv_exp[1] + inv_exp[3];
    assert!(
        exp_bottom < 400.0,
        "expanding row bottom should still be inside 400 pt viewport on frame 2, got {exp_bottom}"
    );
    assert!(
        (inv_sib[1] - exp_bottom).abs() < 1.0 && (inv_hdr[1] - exp_bottom).abs() < 1.0,
        "sibling and header must track expanding bottom edge ({exp_bottom}): sib={} hdr={}",
        inv_sib[1],
        inv_hdr[1]
    );
    assert!(
        ((base_exp[1] + base_exp[3]) - exp_bottom).abs() < 1.0
            && (base_sib[1] - inv_sib[1]).abs() < 1.0,
        "invalidated frame 2 must match non-invalidated baseline"
    );

    // Once the expanding row settles past viewport + overscan (600 pt), the sibling unmounts cleanly.
    for _ in 0..180 {
        invalidated.frame(dt);
    }
    let (settled_exp, _) = invalidated
        .presented("item-16")
        .expect("settled expanding row");
    assert!(settled_exp[1] + settled_exp[3] > 600.0);
    invalidated.invalidate();
    invalidated.frame(dt);
    assert!(
        invalidated.presented("item-17").is_none(),
        "sibling must unmount once expanded past viewport + overscan"
    );
    assert!(
        invalidated
            .elements()
            .iter()
            .all(|e| e.key.as_deref() != Some("item-17") || e.exiting)
    );
}

/// Remount retries (`full_virtual_window = true`) and measurement retries whose `node_index` holds
/// stale provisional indices after `recycle_pass()` must still keep a visible 201 pt sibling
/// mounted below an expanding `fold_glide` row, while non-finite viewport/limit inputs return early.
#[test]
fn virtual_rows_fold_glide_retry_and_stale_node_index_keep_visible_sibling() {
    struct State {
        expanding_h: f32,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        let list = col()
            .w_full()
            .key("items")
            .growth(GrowthSpec::default())
            .virtual_rows(
                40,
                40.0,
                |_: &State, i| format!("item-{i}").into(),
                |s: &State, i| {
                    let h = match i {
                        16 => s.expanding_h,
                        17 => 201.0,
                        _ => 40.0,
                    };
                    col()
                        .w_full()
                        .h(h)
                        .fold_glide(rune_motion::Spring::new(0.30, 0.0))
                        .child(el().key(format!("hdr-{i}")).w_full().h(40.0))
                },
            )
            .virtual_rows_version(())
            .virtual_overscan(0.5, 0.25);
        col()
            .key("vp")
            .size(400.0, 400.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(list)
    }
    let dt = 1.0 / 60.0;
    let start_expanding = || {
        let mut rt = Runtime::new(
            State { expanding_h: 40.0 },
            view,
            (400.0, 400.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 480.0));
        for _ in 0..40 {
            rt.frame(dt);
        }
        rt.update(|s, tx| {
            s.expanding_h = 2400.0;
            tx.animated();
            tx.keep_on_screen("hdr-16");
        });
        rt.frame(dt);
        rt.core_mut().note_drawn_rows();
        rt
    };

    // 1. Remount retry (`full_virtual_window = true`) uses `SelectBudget::None` over settled
    //    heights and must still invoke `extend_for_active_growth` to keep item-17 mounted.
    let mut rt_retry = start_expanding();
    {
        let (core, app) = rt_retry.split_mut();
        let (m, text) = core.measurement(&app, true);
        let outcome = m.remount_virtuals(
            text,
            crate::runtime::commit::remount::RemountBoundaryEnv::default(),
            true,
        );
        assert!(matches!(
            outcome,
            crate::runtime::commit::remount::RemountOutcome::Measured(_)
        ));
    }
    assert!(
        rt_retry.core().commit.virtuals["vp/items"]
            .range
            .contains(&17),
        "full_virtual_window = true remount retry must keep visible 201 pt sibling mounted"
    );

    // 2. Stale provisional `node_index` (wrong slot and out-of-bounds slot) falls back to scanning
    //    committed `nodes` by `NodeId`, and non-finite viewport/offset inputs return early safely.
    let rt_stale = start_expanding();
    let core = rt_stale.core();
    let list_idx = core
        .tree
        .find_slot(|n| n.path == "vp/items")
        .expect("list node");
    let item16_id = core
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .find(|n| n.key.as_deref() == Some("item-16"))
        .expect("item-16")
        .id;
    let item17_id = core
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .find(|n| n.key.as_deref() == Some("item-17"))
        .expect("item-17")
        .id;
    assert_ne!(core.tree.node(0).id, item16_id);
    let mut stale_index = crate::runtime::node_index::NodeIndex::default();
    stale_index.insert(item16_id, 0);
    stale_index.insert(item17_id, core.tree.live_len() + 10);

    let mut v = core.commit.virtuals["vp/items"].clone();
    v.select_with(
        480.0,
        false,
        crate::el::virtual_list::SelectBudget::None,
        true,
    );
    let shrunk = v.range.clone();
    assert!(
        !shrunk.contains(&17),
        "settled-height select_with drops 201 pt sibling when overscan is 200 pt"
    );

    for (bad_vp, bad_off) in [
        (f32::NAN, 480.0),
        (f32::INFINITY, 480.0),
        (400.0, f64::NAN),
        (400.0, f64::INFINITY),
        (400.0, f64::NEG_INFINITY),
    ] {
        let mut probe = v.clone();
        probe.viewport = bad_vp;
        crate::runtime::virtual_list::window::extend_for_active_growth(
            &mut probe,
            Some(list_idx),
            &core.tree.nodes,
            &stale_index,
            Some(&core.motion),
            bad_off,
            false,
        );
        assert_eq!(probe.range, shrunk);
    }

    crate::runtime::virtual_list::window::extend_for_active_growth(
        &mut v,
        Some(list_idx),
        &core.tree.nodes,
        &stale_index,
        Some(&core.motion),
        480.0,
        false,
    );
    assert!(
        v.range.contains(&17),
        "stale node_index fallback must keep visible 201 pt sibling mounted during fold_glide"
    );
}
