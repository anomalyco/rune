/// The timeline moves underneath the new row. At 2x the clearance and the
/// destination remain in points, and the source can clear on the send frame.
#[derive(Default)]
struct Rising {
    sent: usize,
    typing: bool,
    wider: bool,
    growth: f32,
}

fn rising_view(sent: &Rising, _: &mut rune::Cx<Rising>) -> rune::El {
    use rune::{Color, ScrollSpec, col, el, text};
    let mut rows = col().w_full().child(el().h(800.0 + sent.growth));
    for key in ["first", "second"].iter().take(sent.sent) {
        rows = rows.child(col().key(*key).w(100.0).h(40.0).ml(if sent.wider { 295.0 } else { 260.0 })
            .fill(Color::WHITE).child(text("hello")));
    }
    let scroll = col().key("list").size(400.0, 480.0).scroll(ScrollSpec::default())
        .child(rows.child(el().h(110.0)));
    col().size(400.0, 600.0).child(scroll).child(el().h(28.0))
        // The editor persists and clears its text immediately on submission.
        .child(col().key("editor").h(40.0).instant_changes()
            .children((sent.sent == 0 || sent.typing).then(|| col().key("field").w(100.0).h(40.0).child(text("hello")))))
}

fn rising_send(rt: &mut rune::Runtime<Rising>) {
    rt.update(|sent, tx| {
        sent.sent += 1;
        sent.typing = false;
        tx.animated();
        tx.motion(rune_motion::Spring::new(0.36, 0.0));
        tx.scroll_to_glide("list", 0.0, f32::MAX, rune::ScrollGlide::new()
            .spring(rune_motion::Spring::new(0.225, 0.0)).pre_jump(false));
        tx.launch_rising("field", if sent.sent == 1 { "first" } else { "second" }, 106.0);
    });
}

fn rising_run() -> rune::motion_gate::Run<Rising> {
    let rt = rune::Runtime::new(Rising::default(), rising_view, (400.0, 600.0), rune::Env::new(true, 2.0));
    let mut run = rune::motion_gate::Run::new(rt, 120.0);
    run.idle(0.3);
    run.step();
    run
}

#[test]
fn rising_launch_motion_gate() {
    rune::motion_gate::gate_rows(vec![("rising-launch/scroll".into(), Box::new(|| {
        let mut run = rising_run();
        let frame = run.rec.frames;
        let source = run.rt.presented("field").unwrap().0;
        run.act("send", rising_send);
        let dest = run.rt.presented("first").unwrap().0;
        let track = |key: &str| run.rec.tracks.iter()
            .find(|t| t.path.rsplit('/').next() == Some(key)).unwrap().path.clone();
        let (from, to) = (track("field"), track("first"));
        run.rec.handover(frame, from, to, source, dest);
        run.step_n(10);
        let (early, _) = run.rt.presented("first").unwrap();
        assert!(early[1] < 450.0 && early[0] < 80.0, "rise before crossing: {early:?}");
        run.play(1.2);
        let (at, _) = run.rt.presented("first").unwrap();
        assert!((at[0] - 260.0).abs() < 0.5 && (at[1] - 330.0).abs() < 0.5, "land: {at:?}");
        run.quiet();
        run.play(0.4);
        run.rec
    }) as rune::motion_gate::Job)], &[]);
}

#[test]
fn rising_launch_does_not_restart_when_another_row_arrives() {
    let mut run = rising_run();
    run.act("send", rising_send);
    run.step_n(16);
    run.act("type", |rt| rt.update(|s, _| s.typing = true));
    let before = run.rt.presented("first").unwrap().0;
    run.act("send again", rising_send);
    let after = run.rt.presented("first").unwrap().0;
    assert!(after[0] >= before[0] - 0.5 && (after[1] - before[1]).abs() < 20.0, "{before:?} -> {after:?}");
    run.play(1.2);
    let first = run.rt.presented("first").unwrap().0;
    let second = run.rt.presented("second").unwrap().0;
    assert!((second[1] - first[1] - 40.0).abs() < 0.5);
}

#[test]
fn reduced_motion_skips_the_rising_launch() {
    let mut run = rising_run();
    run.rt.set_system_reduced_motion(true);
    run.act("send", rising_send);
    let at = run.rt.presented("first").unwrap().0;
    assert!((at[0] - 260.0).abs() < 0.5, "did not skip launch: {at:?}");
}

fn distant_rising_launch() -> rune::Runtime<Rising> { distant_return(true) }

fn distant_return(fly: bool) -> rune::Runtime<Rising> {
    use rune::{ScrollSpec, col, el, text};
    let mut rt = rune::Runtime::new(Rising::default(), |state, _| {
        let sent = state.sent > 0;
        let left = if state.wider { 295.0 } else { 260.0 };
        let rows = col().key("rows").w_full().growth(rune::GrowthSpec::default()).virtual_rows(
            180 + usize::from(sent), 40.0, |_: &Rising, i| format!("row-{i}").into(),
            move |_: &Rising, i| if i < 180 { el().h(40.0) } else {
                col().w_full().h(40.0).child(text("hello").key("bubble").ml(left))
            },
        );
        col().size(400.0, 600.0)
            .child(col().key("list").size(400.0, 480.0).scroll(ScrollSpec::default()).child(rows))
            .child(el().h(28.0))
            .child(col().key("editor").h(40.0).instant_changes()
                .children((!sent).then(|| text("hello").key("field"))))
    }, (400.0, 600.0), rune::Env::new(true, 2.0));
    rt.frame(0.0);
    assert!(rt.presented("row-179").is_none());
    rt.update(|sent, tx| {
        sent.sent = 1;
        tx.animated();
        tx.motion(rune_motion::Spring::new(0.36, 0.0));
        tx.scroll_to_glide("list", 0.0, f32::MAX, rune::ScrollGlide::new()
            .spring(rune_motion::Spring::new(0.225, 0.0)).pre_jump(false));
        if fly { tx.launch_rising("field", "rows/row-180/bubble", 106.0); }
    });
    rt
}

#[test]
fn rising_launch_pins_only_the_distant_destination() {
    let mut rt = distant_rising_launch();
    for k in 0..165 {
        rt.frame(1.0 / 120.0);
        let b = rt.presented("bubble").unwrap_or_else(|| panic!("missing at {k}")).0;
        // The virtual list changes scene origin mid-flight. Its origin
        // must not be counted again when the bubble leaves the guard.
        assert!((401.5..515.0).contains(&b[1]), "outside the flight at {k}: {b:?}");
        if k >= 20 { assert!(b[1] <= 440.5, "passed the row at {k}: {b:?}"); }
        if k >= 100 { assert!((b[1] - 440.0).abs() < 0.1, "landing at {k}: {b:?}"); }
        if k == 0 {
            assert!(b[0] < 2.0 && b[1] > 490.0, "takeoff {b:?}");
            assert!(rt.presented("row-90").is_none());
            assert_eq!(rt.elements().iter().filter(|e| e.path.ends_with("/bubble")).count(), 1);
        }
    }
    assert_eq!(rt.scroll_at_bottom("list"), Some(true));
    assert!(!rt.animating());
}

#[test]
fn a_distant_retarget_stays_above_the_dock_and_in_the_viewport() {
    let mut rt = distant_rising_launch();
    for _ in 0..5 { rt.frame(1.0 / 120.0); }
    rt.update(|s, tx| {
        s.wider = true;
        tx.animated();
        tx.motion(rune_motion::Spring::new(0.36, 0.0));
    });
    for k in 0..165 {
        rt.frame(1.0 / 120.0);
        let b = rt.presented("bubble").unwrap().0;
        // Field top 508, lift 106, final row top 440.
        assert!((401.5..515.0).contains(&b[1]), "overshot at {k}: {b:?}");
    }
    let b = rt.presented("bubble").unwrap().0;
    assert!((b[0] - 295.0).abs() < 0.5 && (b[1] - 440.0).abs() < 0.5, "land: {b:?}");
    assert!(!rt.animating());
}

#[test]
fn rising_launch_releases_the_offscreen_row_after_a_wheel_interrupts() {
    let mut rt = distant_rising_launch();
    for _ in 0..4 { rt.frame(1.0 / 120.0); }
    assert!(rt.presented("bubble").is_some());
    rt.wheel_event(rune::WheelEvent::new(0.0, 80.0).at(200.0, 150.0));
    for _ in 0..180 { rt.frame(1.0 / 120.0); }
    assert_eq!(rt.scroll_at_bottom("list"), Some(false));
    assert!(rt.presented("bubble").is_none(), "offscreen pin survived landing");
    assert!(!rt.animating());
}

#[test]
fn rising_launch_yields_to_wheel() {
    let mut run = rising_run();
    run.act("send", rising_send);
    run.step_n(15);
    run.act("wheel", |rt| rt.wheel(100.0, 100.0, 270.0));
    let mut crossed = false;
    for frame in 0..144 {
        run.step();
        let row = run.rt.elements().into_iter().find(|e| e.path.ends_with("/first")).unwrap();
        let drawn = run.rt.presented("first").unwrap().0;
        crossed |= drawn[1] > 480.0;
        assert!(row.visible[3] <= 0.5 || row.visible[1] + row.visible[3] <= 480.5,
            "frame {frame}: visible through the field: {:?}", row.visible);
    }
    assert!(crossed);
    assert_eq!(run.rt.scroll_at_bottom("list"), Some(false));
    assert!(!run.rt.animating());
}

#[test]
fn a_same_tick_resize_keeps_the_wheel_displacement() {
    let mut run = rising_run();
    run.act("send", rising_send);
    run.step_n(15);
    run.act("wheel", |rt| rt.wheel(100.0, 100.0, 140.0));
    run.step_n(2);
    let rt = &mut run.rt;
    let before = rt.presented("first").unwrap().0;
    assert!(before[1] > 480.0, "wheel did not pull the row below the list: {before:?}");
    rt.update(|s, tx| {
        s.wider = true;
        tx.animated();
        tx.motion(rune_motion::Spring::new(0.36, 0.0));
    });
    rt.frame(0.0);
    let after = rt.presented("first").unwrap().0;
    assert!((after[1] - before[1]).abs() < 0.02, "lost the wheel on repaint: {before:?} -> {after:?}");
}

#[test]
fn rising_launch_retargets_from_drawn_position() {
    let mut run = rising_run();
    run.act("send", rising_send);
    run.step_n(11);
    let before = run.rt.presented("first").unwrap().0;
    run.act("widen", |rt| rt.update(|s, tx| {
        s.wider = true;
        tx.animated();
        tx.motion(rune_motion::Spring::new(0.36, 0.0));
    }));
    let after = run.rt.presented("first").unwrap().0;
    assert!((after[0] - before[0]).abs() < 20.0 && (after[1] - before[1]).abs() < 20.0, "{before:?} -> {after:?}");
    run.play(1.4);
    assert!((run.rt.presented("first").unwrap().0[0] - 295.0).abs() < 0.5);
}

#[test]
fn a_retarget_before_clearance_still_lifts() {
    let mut run = rising_run();
    run.act("send", rising_send);
    run.step_n(2);
    let before = run.rt.presented("first").unwrap().0;
    run.act("stream and widen", |rt| rt.update(|s, tx| {
        s.wider = true;
        s.growth = 96.0;
        tx.animated();
        tx.motion(rune_motion::Spring::new(0.36, 0.0));
    }));
    let mut y = before[1];
    for frame in 0..15 {
        let p = run.rt.presented("first").unwrap().0;
        assert!(p[1] <= y + 0.5, "sank at {frame}: {y} -> {p:?}");
        y = p[1];
        run.step();
    }
    assert!(y < 440.0, "never cleared: {y}");
}

/// An insertion can still be opening when a second message leaves the same editor.
/// The end of the list is already following; its new last row is not full height yet.
#[test]
fn a_second_rising_launch_clears_the_first_while_its_row_opens() {
    // At 120 Hz these are 75 and 150 ms between send events.
    for gap in [9, 18] {
        for leading in [889.0, 8428.0, 20428.0] { follow_up(gap, leading, None, 37.0); }
    }
}

#[test]
fn a_tall_launch_stops_at_its_row_without_dropping_back() {
    follow_up(130, 630.0, None, 1200.0);
}

#[test]
fn wheel_takeover_clips_both_flights_to_the_list() {
    // Catch the first launch while the second is still in the editor,
    // or as it clears. A taller destination has farther to go.
    follow_up(5, 630.0, Some((1, 8.0)), 37.0);
    follow_up(9, 520.0, Some((1, 8.0)), 37.0);
    follow_up(5, 630.0, Some((1, -3.0)), 37.0);
    follow_up(9, 630.0, Some((5, 8.0)), 37.0);
    follow_up(9, 630.0, Some((2, 18.0)), 37.0);
    follow_up(9, 630.0, Some((5, 8.0)), 120.0);
}

// A negative distance adds a matching reverse gesture after the pull.
fn follow_up(gap: usize, leading: f32, wheel: Option<(usize, f32)>, height: f32) {
    use rune::{Color, Env, GrowthSpec, Runtime, ScrollGlide, ScrollSpec, col, el, text};
    let mut rt = Runtime::new((0usize, leading, height), |(n, _, height), _: &mut rune::Cx<(usize, f32, f32)>| {
        let rows = col().key("rows").w_full().growth(GrowthSpec::default())
            .virtual_rows(*n + 2, *height + 4.0,
                |(n, _, _): &(usize, f32, f32), j| if j > *n { "tail".into() } else { ["leading", "first", "second"][j].into() },
                |(n, h, height): &(usize, f32, f32), j| {
                    if j == 0 { return el().h(*h); }
                    if j > *n { return el().h(86.0); }
                    let w = if j == 1 { 122.48 } else { 160.05 };
                    col().w_full().h(*height + 4.0).pt(4.0).child(col().key("bubble").w(w).h(*height)
                        .ml(468.0 - w).fill(Color::WHITE).child(text("one")))
                });
        let list = col().key("list").size(516.0, 555.0).scroll(ScrollSpec { stick_bottom: true }).child(rows);
        col().size(516.0, 680.0)
            .child(list)
            .child(el().h(8.0))
            .child(col().key("editor").ml(40.0).h(37.0).instant_changes()
                .child(text("one").key("field")))
    }, (516.0, 680.0), Env::new(true, 2.0));
    rt.set_system_reduced_motion(false);
    let tick = 1.0 / 120.0;
    for _ in 0..90 { rt.frame(tick); }
    rt.update(|_, tx| tx.scroll_to_y("list", 0.0));
    for _ in 0..90 { rt.frame(tick); }
    for target in ["first/bubble", "second/bubble"] {
        rt.update(move |n, tx| {
            n.0 += 1;
            tx.animated();
            tx.follow_edge();
            tx.motion(rune_motion::Spring::new(0.36, 0.0));
            tx.scroll_to_glide("list", 0.0, f32::MAX, ScrollGlide::new()
                .spring(rune_motion::Spring::new(0.225, 0.0)).pre_jump(false));
            tx.launch_rising("field", target, 106.0);
        });
        let mut last_y = 563.0;
        let mut left = false;
        let mut remaining = f32::INFINITY;
        for k in 0..if target == "first/bubble" { gap } else { 130 } {
            if let Some((start, dy)) = wheel && target == "second/bubble" && (start..start + 6).contains(&k) {
                rt.wheel(200.0, 200.0, dy.abs());
            }
            if let Some((start, dy)) = wheel && dy < 0.0 && target == "second/bubble"
                && (start + 8..start + 14).contains(&k)
            {
                rt.wheel(200.0, 200.0, dy);
            }
            rt.frame(tick);
            let b = rt.presented(target).unwrap().0;
            if k == 0 {
                assert!(b[0] < 50.0 && b[1] > 563.0 - height.max(106.0) * 0.125, "missing launch {target}: {b:?}");
            }
            if target == "first/bubble" {
                assert!(b[1] <= last_y + 0.02, "first send dipped at {gap}/{k}: {last_y} -> {b:?}");
                last_y = b[1];
                continue;
            }
            if let Some((start, dy)) = wheel {
                let row = rt.elements().into_iter().find(|e| e.path.ends_with("/second/bubble")).unwrap();
                // All wheel deltas point away. The remaining lift mustn't bring
                // a hidden row back through the bottom after the hand stops.
                assert!(dy < 0.0 || !left || row.visible[3] < 0.02, "reappeared at {gap}/{k}: {:?}", row.visible);
                left |= row.visible[3] < 0.01;
                if dy < 0.0 && k >= start + 8 {
                    assert!(b[1] >= last_y - 8.0, "jump on reversing the wheel at {k}: {last_y} -> {b:?}");
                }
                let clears = if height > 106.0 { 15 } else { 5 };
                if k >= clears {
                    let expected = (555.0 - b[1]).clamp(0.0, b[3]);
                    assert!((row.visible[3] - expected).abs() < 0.02,
                        "frame {k}: visible over editor: {:?}", row.visible);
                }
                if height == 37.0 && start == 2 && k == 3 {
                    assert!(row.visible[3] > 1.0 && row.visible[3] < 36.0,
                        "the clip should already be closing: {:?}", row.visible);
                }
            } else {
                assert!(b[1] <= last_y + 0.02, "second send dipped at {gap}/{k}: {last_y} -> {b:?}");
            }
            last_y = b[1];
            if let Some((a, _)) = rt.presented("first/bubble") {
                if let Some((start, dy)) = wheel && dy > 0.0 && k >= start + 5 && height == 37.0 {
                    // Once the wheel stops, the first row should only get closer
                    // to its landing, even when the second launch is still rising.
                    let end = leading + 4.0 - rt.scroll_offset_f64("list").unwrap().1 as f32;
                    let distance = (a[1] - end).abs();
                    assert!(distance <= remaining + 0.02, "passed the row at {gap}/{k}: {a:?} vs {end}");
                    remaining = distance;
                }
                if b[0] + b[2] > a[0] {
                    assert!(b[1] >= a[1] + a[3] + 1.98, "touching at {gap}/{k}: {a:?} {b:?}");
                }
            } else {
                // A tall settled first row may leave the default 0.75 vp overscan once the second
                // row scrolls it well above the 555 pt viewport.
                let scroll_y = rt.scroll_offset_f64("list").unwrap().1 as f32;
                let first_bottom = leading + 4.0 + height - scroll_y;
                assert!(
                    wheel.is_none() && first_bottom <= 0.0,
                    "first/bubble unmounted while still in range at {gap}/{k}: bottom={first_bottom}",
                );
                assert!(b[1] >= first_bottom + 1.98, "touching unmounted first at {gap}/{k}: {first_bottom} {b:?}");
            }
        }
    }
    if wheel.is_some() { assert_eq!(rt.scroll_at_bottom("list"), Some(false)); return; }
    // The flight lands on a growing row. A tall row can take longer
    // than the flight to open; it must keep following the stack.
    if height > 480.0 {
        let mut y = rt.presented("second/bubble").unwrap().0[1];
        for _ in 0..480 {
            rt.frame(tick);
            let next = rt.presented("second/bubble").unwrap().0[1];
            assert!(next <= y + 0.02, "dropped after landing: {y} -> {next}");
            y = next;
            if (y + height + 86.0 - 555.0).abs() < 0.1 { break; }
        }
    }
    let last = rt.presented("second/bubble").unwrap().0;
    assert!((last[1] + height + 86.0 - 555.0).abs() < 0.1, "missed landing {last:?}");
}

/// Let the first bubble pass on the right while the viewport catches up.
/// Include a very long return: crossing too early also releases the vertical
/// clearance while the destination is still below the viewport.
#[test]
fn rising_launch_clears_a_neighbour_on_short_and_long_returns() {
    use rune::{Color, Cx, El, Env, Runtime, ScrollGlide, ScrollSpec, col, el, text};

    struct Stack {
        distance: f32,
        width: f32,
        sent: bool,
    }
    fn view(s: &Stack, _: &mut Cx<Stack>) -> El {
        let row = |key: &'static str, w: f32| {
            col().key(key).w_full().h(41.0)
                .child(col().key("bubble").w(w).h(37.0).ml(468.0 - w).fill(Color::WHITE).child(text("one")))
        };
        let rows = col().w_full().child(el().h(480.0 + s.distance - 41.0 - 48.0))
            .child(row("prior", 160.61))
            .children(s.sent.then(|| row("new", s.width)))
            .child(el().h(48.0));
        col().size(516.0, 680.0)
            .child(col().key("list").size(516.0, 480.0).scroll(ScrollSpec::default()).child(rows))
            .child(el().h(28.0))
            .child(col().key("editor").ml(40.0).h(37.0).instant_changes()
                .children((!s.sent).then(|| text("one").key("field"))))
    }

    let tick = 1.0 / 120.0;
    for (distance, width, resize) in [
        (302.0, 122.48, None), (461.0, 122.48, None), (1600.0, 193.18, None),
        (6760.0, 193.18, None), (144800.0, 193.18, None),
        (502.0, 122.48, Some(3)), (1600.0, 122.48, Some(6)), (20000.0, 193.18, Some(18)), (20000.0, 122.48, Some(3)),
    ] {
        let state = Stack { distance, width, sent: false };
        let mut rt = Runtime::new(state, view, (516.0, 680.0), Env::new(true, 2.0));
        rt.set_system_reduced_motion(false);
        for _ in 0..20 { rt.frame(tick); }
        rt.update(|s, tx| {
            s.sent = true;
            tx.animated();
            tx.motion(rune_motion::Spring::new(0.36, 0.0));
            tx.scroll_to_glide("list", 0.0, f32::MAX, ScrollGlide::new()
                .spring(rune_motion::Spring::new(0.225, 0.0)).pre_jump(false));
            tx.launch_rising("field", "new/bubble", 106.0);
        });
        let mut last = [40.0, 508.0];
        for k in 0..140 {
            if resize == Some(k) {
                // A wider destination moves left. A straight re-aim crosses the prior row.
                rt.update(|s, tx| {
                    s.width += 8.0;
                    tx.animated();
                    tx.motion(rune_motion::Spring::new(0.36, 0.0));
                });
            }
            // A late display tick advances existing springs before re-aiming.
            let gap = resize == Some(k) && distance >= 1600.0;
            if gap { rt.frame_after_gap(tick * 2.0); } else { rt.frame(tick); }
            let a = rt.presented("prior/bubble").unwrap().0;
            let b = rt.presented("new/bubble").unwrap().0;
            if k == 0 { assert!(b[1] > 470.0 && b[0] < 50.0, "missing launch {b:?}"); }
            assert!(b[0] >= last[0] - 0.02 && b[1] <= last[1] + 0.02, "reversed at {distance}/{k}: {last:?} -> {b:?}");
            if gap && k <= 6 {
                assert!(b[0] < 40.5 && last[1] - b[1] < 26.0, "resize skipped the lift: {last:?} -> {b:?}");
            }
            if b[0] + b[2] > a[0] && a[1] < 480.0 {
                assert!(b[1] >= a[1] + a[3], "overlap at {distance}/{k}: {a:?} {b:?}");
            }
            last = [b[0], b[1]];
        }
        assert!((last[0] + rt.state.width - 468.0).abs() < 0.1 && (last[1] - 391.0).abs() < 0.1, "landed at {last:?}");
    }
}

/// A follow-up that can't launch (for example, an attachment) still asks the
/// list to go to the end. Don't skip ahead or slow the return already underway.
#[test]
fn another_request_for_the_end_keeps_the_return() {
    for fly in [false, true] {
        compare_return(fly);
    }
}

fn compare_return(fly: bool) {
    let mut expected = distant_return(fly);
    let mut rt = distant_return(fly);
    for k in 0..120 {
        if k == 6 {
            rt.update(|_, tx| {
                tx.animated();
                tx.scroll_to("list", 0.0, f32::MAX);
            });
        }
        for run in [&mut expected, &mut rt] { run.frame(1.0 / 120.0); }
        let y = rt.scroll_offset_f64("list").unwrap().1;
        let control = expected.scroll_offset_f64("list").unwrap().1;
        assert!((y - control).abs() < 0.02, "return changed (fly={fly}) at {k}: {y} vs {control}");
    }
}
