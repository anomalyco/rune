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

fn distant_rising_launch() -> rune::Runtime<Rising> {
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
        tx.launch_rising("field", "rows/row-180/bubble", 106.0);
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
