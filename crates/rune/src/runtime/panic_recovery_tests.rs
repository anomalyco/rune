use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use crate::runtime::panic_recovery::{REPEAT_WINDOW_SECS, RecoveryEffect, RecoveryEvent, RecoveryState, step};
use crate::{App, AppSpec, Env, Key, KeyEvent, Mods, PanicPhase, PhysicalInput, Runtime, Tx, WindowSpec, col, el, memo, text};

fn has_key<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    rt.core().tree.nodes.iter().any(|n| n.key.as_deref() == Some(key) && !rt.core().is_exiting(n.id))
}

fn text_of<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<String> {
    rt.core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .and_then(|n| n.text.as_ref().map(|t| t.content.clone()))
}

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("expected element {key:?} in tree"));
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.016);
}

#[test]
fn state_machine_transitions_healthy_panicked_recovering_and_repeat_window() {
    let mut state = RecoveryState::Healthy;

    // First panic transitions Healthy -> Panicked(count=1, repeat=false).
    let eff = step(&mut state, RecoveryEvent::Panicked { phase: PanicPhase::View, message: "boom".into(), now: 1.0 });
    assert_eq!(eff.into_iter().collect::<Vec<_>>(), vec![RecoveryEffect::NotifyApp, RecoveryEffect::Rebuild]);
    let RecoveryState::Panicked { report } = &state else { panic!("expected Panicked") };
    assert_eq!(report.phase(), PanicPhase::View);
    assert_eq!(report.message(), "boom");
    assert_eq!(report.count(), 1);
    assert!(!report.is_repeat());
    assert_eq!(report.details(), "[view] boom");

    // Recover transitions Panicked -> Recovering.
    let eff = step(&mut state, RecoveryEvent::Recover { now: 2.0 });
    assert_eq!(eff.into_iter().collect::<Vec<_>>(), vec![RecoveryEffect::Rebuild]);
    assert!(matches!(state, RecoveryState::Recovering { recovered_at, prior_count: 1 } if recovered_at == 2.0));

    // Second panic within REPEAT_WINDOW_SECS flags is_repeat() and increments count.
    let eff = step(&mut state, RecoveryEvent::Panicked { phase: PanicPhase::View, message: "boom again".into(), now: 2.5 });
    assert_eq!(eff.into_iter().collect::<Vec<_>>(), vec![RecoveryEffect::NotifyApp, RecoveryEffect::Rebuild]);
    let RecoveryState::Panicked { report } = &state else { panic!("expected Panicked") };
    assert_eq!(report.count(), 2);
    assert!(report.is_repeat());
    assert_eq!(report.details(), "[view] boom again (repeated 2x)");

    // Recover again, survive past REPEAT_WINDOW_SECS -> HealthyBuild clears back to Healthy.
    let _ = step(&mut state, RecoveryEvent::Recover { now: 3.0 });
    let _ = step(&mut state, RecoveryEvent::HealthyBuild { now: 3.0 + REPEAT_WINDOW_SECS - 0.1 });
    assert!(matches!(state, RecoveryState::Recovering { .. }));
    let _ = step(&mut state, RecoveryEvent::HealthyBuild { now: 3.0 + REPEAT_WINDOW_SECS });
    assert_eq!(state, RecoveryState::Healthy);

    // A fresh panic after returning to Healthy starts again at count = 1, repeat = false.
    let _ = step(&mut state, RecoveryEvent::Panicked { phase: PanicPhase::Handler, message: "later".into(), now: 20.0 });
    let RecoveryState::Panicked { report } = &state else { panic!("expected Panicked") };
    assert_eq!(report.count(), 1);
    assert!(!report.is_repeat());
}

#[test]
fn default_opt_out_panics_normally_in_view_poll_handler_and_update() {
    // 1. View panic unwinds normally when recover_panics is off.
    let spec = AppSpec::new("optout-view", (320.0, 200.0), || (), |_, _| -> crate::El { panic!("view boom") });
    let mut rt = App::new(spec).headless_runtime((320.0, 200.0), Env::default());
    assert!(catch_unwind(AssertUnwindSafe(|| { rt.frame(0.0); })).is_err(), "view panic must unwind by default");

    // 2. Poll panic unwinds normally.
    let mut spec = AppSpec::new("optout-poll", (320.0, 200.0), || (), |_, _| el());
    spec.poll = Some(|_, _, _| panic!("poll boom"));
    let mut rt = App::new(spec).headless_runtime((320.0, 200.0), Env::default());
    assert!(catch_unwind(AssertUnwindSafe(|| { rt.frame(0.0); })).is_err(), "poll panic must unwind by default");

    // 3. Handler panic unwinds normally.
    let spec = AppSpec::new("optout-press", (320.0, 200.0), || (), |_, _| {
        el().key("btn").size(80.0, 40.0).on_press(|_: &mut ()| panic!("press boom"))
    });
    let mut rt = App::new(spec).headless_runtime((320.0, 200.0), Env::default());
    rt.frame(0.0);
    assert!(catch_unwind(AssertUnwindSafe(|| click_key(&mut rt, "btn"))).is_err(), "handler panic must unwind by default");

    // 4. Update panic unwinds normally.
    let spec = AppSpec::new("optout-update", (320.0, 200.0), || (), |_, _| el());
    let mut rt = App::new(spec).headless_runtime((320.0, 200.0), Env::default());
    assert!(catch_unwind(AssertUnwindSafe(|| rt.update(|_, _| panic!("update boom")))).is_err(), "update panic must unwind by default");
}

#[test]
fn view_panic_shows_default_fallback_copy_and_reload_recovers() {
    struct State { broken: bool }
    let spec = AppSpec::new(
        "view-recover",
        (640.0, 400.0),
        || State { broken: true },
        |s: &State, _| {
            if s.broken { panic!("view exploded"); }
            col().key("healthy-root").child(text("All good").key("healthy-text"))
        },
    );
    let mut rt = App::new(spec).recover_panics(true).headless_runtime((640.0, 400.0), Env::default());
    rt.frame(0.0);

    assert!(has_key(&rt, "rune-panic-fallback"), "default fallback UI must mount");
    assert!(!has_key(&rt, "healthy-root"));
    let report = rt.panic_report().expect("active panic report").clone();
    assert_eq!(report.phase(), PanicPhase::View);
    assert_eq!(report.message(), "view exploded");
    assert_eq!(report.count(), 1);
    assert!(!report.is_repeat());
    assert_eq!(text_of(&rt, "rune-panic-heading").as_deref(), Some("Something went wrong in this window"));
    assert_eq!(text_of(&rt, "rune-panic-details").as_deref(), Some("[view] view exploded"));

    // Clicking Copy details puts the formatted details into copy_request.
    click_key(&mut rt, "rune-panic-copy");
    assert_eq!(rt.copy_request.as_ref().map(|c| c.content().text()), Some("[view] view exploded"));

    // Fix state and click Reload -> recovers back to the healthy view.
    rt.state.broken = false;
    click_key(&mut rt, "rune-panic-reload");
    assert!(rt.panic_report().is_none(), "panic state must clear on reload");
    assert!(has_key(&rt, "healthy-root"), "healthy view must render after reload");
    assert!(!has_key(&rt, "rune-panic-fallback"));
}

#[test]
fn view_panic_custom_fallback_and_state_reset_recovery() {
    struct State { broken: bool, resets: u32 }
    let spec = AppSpec::new(
        "custom-fallback",
        (640.0, 400.0),
        || State { broken: true, resets: 0 },
        |s: &State, _| {
            if s.broken { panic!("bad state"); }
            text(format!("ok {}", s.resets)).key("ok-label")
        },
    );
    let mut rt = App::new(spec)
        .recover_panics_with(|_, report, _| {
            col().key("custom-root")
                .child(text(report.message().to_owned()).key("custom-msg"))
                .child(
                    el().key("reset-btn").size(120.0, 40.0)
                        .on_press(|s: &mut State, tx: &mut Tx| {
                            s.broken = false;
                            s.resets += 1;
                            tx.recover_panic();
                        })
                        .child(text("Reset")),
                )
        })
        .headless_runtime((640.0, 400.0), Env::default());

    rt.frame(0.0);
    assert!(has_key(&rt, "custom-root"));
    assert_eq!(text_of(&rt, "custom-msg").as_deref(), Some("bad state"));

    click_key(&mut rt, "reset-btn");
    assert!(rt.panic_report().is_none());
    assert_eq!(text_of(&rt, "ok-label").as_deref(), Some("ok 1"));
}

#[test]
fn panicking_custom_fallback_falls_back_to_builtin_ui() {
    let spec = AppSpec::new("double-panic", (640.0, 400.0), || (), |_, _| panic!("primary boom"));
    let mut rt = App::new(spec)
        .recover_panics_with(|_, _, _| panic!("fallback boom too"))
        .headless_runtime((640.0, 400.0), Env::default());
    rt.frame(0.0);
    assert!(has_key(&rt, "rune-panic-fallback"), "must fall back to built-in UI if custom fallback panics");
    assert_eq!(rt.panic_report().map(|r| r.message()), Some("primary boom"));
}

#[test]
fn rapid_repeat_view_panic_keeps_fallback_without_looping() {
    struct State { calls: Rc<Cell<u32>>, broken: bool }
    let calls = Rc::new(Cell::new(0));
    let calls_init = calls.clone();
    let spec = AppSpec::new(
        "repeat-panic",
        (640.0, 400.0),
        || State { calls: Rc::new(Cell::new(0)), broken: true },
        |s: &State, _| {
            s.calls.set(s.calls.get() + 1);
            if s.broken { panic!("still broken"); }
            el().key("ok")
        },
    );
    let mut rt = App::new(spec)
        .init(move || State { calls: calls_init, broken: true })
        .recover_panics(true)
        .headless_runtime((640.0, 400.0), Env::default());

    rt.frame(0.0);
    assert_eq!(calls.get(), 1);
    assert_eq!(rt.panic_report().unwrap().count(), 1);
    assert!(!rt.panic_report().unwrap().is_repeat());

    // Additional frames while panicked must NOT call view again.
    rt.invalidate();
    rt.frame(0.5);
    rt.invalidate();
    rt.frame(0.5);
    assert_eq!(calls.get(), 1, "panicked window must not loop calling broken view");

    // Reload soon after while still broken -> tries once, catches repeat panic, stays latched.
    click_key(&mut rt, "rune-panic-reload");
    assert_eq!(calls.get(), 2);
    let report = rt.panic_report().expect("still panicked");
    assert_eq!(report.count(), 2);
    assert!(report.is_repeat());
    assert_eq!(text_of(&rt, "rune-panic-heading").as_deref(), Some("Something keeps going wrong in this window"));

    rt.invalidate();
    rt.frame(0.5);
    assert_eq!(calls.get(), 2, "repeat panic must keep fallback latched without looping");
}

#[test]
fn view_panic_inside_memo_and_virtual_rows_cleans_up_scopes() {
    struct State { panic_memo: bool, panic_row: bool }
    let spec = AppSpec::new(
        "memo-virtual",
        (640.0, 400.0),
        || State { panic_memo: true, panic_row: false },
        |s: &State, _| {
            let top = memo("hdr", (s.panic_memo,), || {
                if s.panic_memo { panic!("memo exploded"); }
                text("header")
            });
            let panic_row = s.panic_row;
            let list = col().key("list").growth(crate::GrowthSpec::default()).virtual_rows(10, 24.0, |_: &State, i| format!("r{i}").into(), move |_: &State, i| {
                if panic_row && i == 0 { panic!("row exploded"); }
                text(format!("row {i}")).h(24.0)
            });
            let scroller = col().key("scroller").h(200.0).scroll(crate::ScrollSpec::default()).child(list);
            col().key("ok-wrap").w_full().h_full().child(top).child(scroller)
        },
    );
    let mut rt = App::new(spec).recover_panics(true).headless_runtime((640.0, 400.0), Env::default());

    // Panic inside memo.
    rt.frame(0.0);
    assert!(has_key(&rt, "rune-panic-fallback"));
    assert_eq!(rt.panic_report().unwrap().message(), "memo exploded");

    // Recover into a panic inside virtual_rows.
    rt.state.panic_memo = false;
    rt.state.panic_row = true;
    rt.recover_panic();
    rt.frame(0.1);
    assert!(has_key(&rt, "rune-panic-fallback"));
    assert_eq!(rt.panic_report().unwrap().message(), "row exploded");
    assert!(rt.panic_report().unwrap().is_repeat());

    // Recover cleanly: memo scope and virtual rows work normally.
    rt.state.panic_row = false;
    rt.recover_panic();
    rt.frame(0.1);
    assert!(rt.panic_report().is_none());
    assert!(has_key(&rt, "hdr"));
    assert!(has_key(&rt, "r0"));
}

#[test]
fn handler_panic_drops_tx_shows_fallback_and_recovers() {
    struct State { panic_press: bool, panic_key: bool, panic_drag: bool, panic_mount: bool, mount_armed: bool, clicks: u32 }
    let mut spec = AppSpec::new(
        "handler-recover",
        (640.0, 400.0),
        || State { panic_press: true, panic_key: false, panic_drag: false, panic_mount: false, mount_armed: false, clicks: 0 },
        |s: &State, _| {
            let mut root = col().key("app-root").w_full().h_full()
                .child(
                    el().key("btn").size(100.0, 40.0).on_press(|s: &mut State, tx: &mut Tx| {
                        tx.copy("should be dropped");
                        tx.quit();
                        if s.panic_press { panic!("press exploded"); }
                        s.clicks += 1;
                    }),
                )
                .child(
                    el().key("drag-box").size(100.0, 40.0).on_drag(|s: &mut State, _d, tx| {
                        tx.copy("drag dropped");
                        if s.panic_drag { panic!("drag exploded"); }
                    }),
                );
            if s.mount_armed {
                root = root.child(
                    el().key("mounter").size(20.0, 20.0).on_mount(|s: &mut State, tx| {
                        tx.copy("mount dropped");
                        if s.panic_mount { panic!("mount exploded"); }
                    }),
                );
            }
            root
        },
    );
    spec.on_key = Some(|s: &mut State, _ev, tx| {
        tx.copy("key dropped");
        if s.panic_key { panic!("key exploded"); }
        true
    });

    let mut rt = App::new(spec)
        .on_focus(|_s, focused, tx| { tx.copy("focus dropped"); if !focused { panic!("focus exploded"); } })
        .on_visibility(|_s, vis, tx| { tx.copy("vis dropped"); if !vis { panic!("vis exploded"); } })
        .on_modifiers(|_s, mods, tx| { tx.copy("mods dropped"); if mods.alt { panic!("mods exploded"); } })
        .recover_panics(true)
        .headless_runtime((640.0, 400.0), Env::default());
    rt.frame(0.0);

    // 1. on_press panic drops its Tx (copy + quit) and mounts fallback.
    click_key(&mut rt, "btn");
    assert!(has_key(&rt, "rune-panic-fallback"));
    assert!(rt.copy_request.is_none(), "panicking handler Tx::copy must be dropped");
    assert!(rt.shell_request.is_none(), "panicking handler Tx::quit must be dropped");
    assert_eq!(rt.panic_report().unwrap().phase(), PanicPhase::Handler);
    assert_eq!(rt.panic_report().unwrap().message(), "press exploded");

    // Recover and verify normal press works.
    rt.state.panic_press = false;
    rt.recover_panic();
    rt.frame(0.016);
    assert!(has_key(&rt, "app-root"));

    // 2. on_key panic drops Tx and shows fallback.
    rt.state.panic_key = true;
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(0.016);
    assert!(has_key(&rt, "rune-panic-fallback"));
    assert!(rt.copy_request.is_none());
    assert_eq!(rt.panic_report().unwrap().message(), "key exploded");

    rt.state.panic_key = false;
    rt.recover_panic();
    rt.frame(0.016);

    // 3. on_drag panic drops Tx and shows fallback.
    rt.state.panic_drag = true;
    let (dx, dy) = rt.find("drag-box").unwrap();
    rt.pointer_move(dx, dy);
    rt.pointer_down(dx, dy);
    rt.frame(0.016);
    assert!(has_key(&rt, "rune-panic-fallback"));
    assert!(rt.copy_request.is_none());
    assert_eq!(rt.panic_report().unwrap().message(), "drag exploded");
    rt.pointer_up(dx, dy);

    rt.state.panic_drag = false;
    rt.recover_panic();
    rt.frame(0.016);

    // 4. on_mount panic drops Tx and shows fallback.
    rt.state.mount_armed = true;
    rt.state.panic_mount = true;
    rt.invalidate();
    rt.frame(0.016);
    assert!(has_key(&rt, "rune-panic-fallback"));
    assert!(rt.copy_request.is_none());
    assert_eq!(rt.panic_report().unwrap().message(), "mount exploded");

    rt.state.panic_mount = false;
    rt.state.mount_armed = false;
    rt.recover_panic();
    rt.frame(0.016);

    // 5. on_focus panic drops Tx and shows fallback.
    rt.window_focus(false);
    rt.frame(0.016);
    assert!(has_key(&rt, "rune-panic-fallback"));
    assert!(rt.copy_request.is_none());
    assert_eq!(rt.panic_report().unwrap().message(), "focus exploded");

    rt.recover_panic();
    rt.frame(0.016);

    // 6. on_visibility panic drops Tx and shows fallback.
    rt.set_live_visible(false);
    rt.frame(0.016);
    assert!(has_key(&rt, "rune-panic-fallback"));
    assert!(rt.copy_request.is_none());
    assert_eq!(rt.panic_report().unwrap().message(), "vis exploded");

    rt.recover_panic();
    rt.frame(0.016);

    // 7. on_modifiers (physical_observation) panic drops Tx and shows fallback.
    rt.physical_observation(PhysicalInput::Modifiers(Mods { alt: true, ..Mods::default() }));
    rt.frame(0.016);
    assert!(has_key(&rt, "rune-panic-fallback"));
    assert!(rt.copy_request.is_none());
    assert_eq!(rt.panic_report().unwrap().message(), "mods exploded");
}

#[test]
fn poll_panic_drops_tx_skips_poll_while_panicked_and_recovers() {
    struct State { panic_poll: bool, polls: u32 }
    let mut spec = AppSpec::new(
        "poll-recover",
        (640.0, 400.0),
        || State { panic_poll: true, polls: 0 },
        |s: &State, _| text(format!("polls={}", s.polls)).key("polls"),
    );
    spec.poll = Some(|s: &mut State, _clock, tx| {
        s.polls += 1;
        tx.copy("poll dropped");
        if s.panic_poll { panic!("poll exploded"); }
        true
    });

    let mut rt = App::new(spec).recover_panics(true).headless_runtime((640.0, 400.0), Env::default());
    rt.frame(0.0);
    assert!(has_key(&rt, "rune-panic-fallback"));
    assert!(rt.copy_request.is_none());
    assert_eq!(rt.panic_report().unwrap().phase(), PanicPhase::Poll);
    assert_eq!(rt.panic_report().unwrap().message(), "poll exploded");
    assert_eq!(rt.state.polls, 1);

    // Subsequent frames while panicked must skip poll (no panic spam).
    rt.frame(0.016);
    rt.frame(0.016);
    assert_eq!(rt.state.polls, 1, "poll must pause while window is in fallback");

    // Recovering resumes polling.
    rt.state.panic_poll = false;
    rt.recover_panic();
    rt.frame(0.016);
    assert!(rt.panic_report().is_none());
    assert_eq!(rt.state.polls, 2);
    assert_eq!(text_of(&rt, "polls").as_deref(), Some("polls=2"));

    // Hidden poll panic is caught too.
    rt.state.panic_poll = true;
    rt.copy_request = None;
    assert!(rt.poll_hidden());
    assert!(rt.copy_request.is_none());
    assert_eq!(rt.panic_report().unwrap().phase(), PanicPhase::Poll);
}

#[test]
fn update_and_update_if_panic_drops_tx_and_recovers() {
    let spec = AppSpec::new("update-recover", (640.0, 400.0), || 0u32, |n, _| text(format!("n={n}")).key("n"));
    let mut rt = App::new(spec).recover_panics(true).headless_runtime((640.0, 400.0), Env::default());
    rt.frame(0.0);

    rt.update(|_, tx| {
        tx.copy("update dropped");
        panic!("update exploded");
    });
    rt.frame(0.016);
    assert!(has_key(&rt, "rune-panic-fallback"));
    assert!(rt.copy_request.is_none());
    assert_eq!(rt.panic_report().unwrap().phase(), PanicPhase::Update);
    assert_eq!(rt.panic_report().unwrap().message(), "update exploded");

    rt.recover_panic();
    rt.frame(0.016);
    assert!(has_key(&rt, "n"));

    let stale = rt.update_if(|_, tx| {
        tx.copy("update_if dropped");
        panic!("update_if exploded");
    });
    assert!(stale);
    rt.frame(0.016);
    assert!(has_key(&rt, "rune-panic-fallback"));
    assert!(rt.copy_request.is_none());
    assert_eq!(rt.panic_report().unwrap().message(), "update_if exploded");
}

#[test]
fn on_panic_hook_runs_survives_hook_panic_and_prevents_repeat_loop() {
    struct State { broken: bool, seen: Vec<(PanicPhase, String, bool)>, panic_in_hook: bool, auto_recover: bool }
    let spec = AppSpec::new(
        "on-panic-hook",
        (640.0, 400.0),
        || State { broken: true, seen: Vec::new(), panic_in_hook: false, auto_recover: true },
        |s: &State, _| {
            if s.broken { panic!("view broken"); }
            el().key("healthy")
        },
    );
    let mut rt = App::new(spec)
        .on_panic(|s, report, tx| {
            s.seen.push((report.phase(), report.message().to_owned(), report.is_repeat()));
            if s.panic_in_hook { panic!("hook itself panicked"); }
            if s.auto_recover {
                // Even if an app unconditionally tries to recover in on_panic, repeat protection
                // must stop it on the second panic.
                tx.recover_panic();
            }
        })
        .headless_runtime((640.0, 400.0), Env::default());

    // Frame 1: first view panic -> on_panic runs with repeat=false and calls tx.recover_panic().
    rt.frame(0.0);
    assert_eq!(rt.state.seen.len(), 1);
    assert_eq!(rt.state.seen[0], (PanicPhase::View, "view broken".into(), false));

    // Frame 2: retries view -> panics again within repeat window -> on_panic sees repeat=true
    // and its tx.recover_panic() is ignored so the fallback stays latched!
    rt.frame(0.1);
    assert_eq!(rt.state.seen.len(), 2);
    assert_eq!(rt.state.seen[1], (PanicPhase::View, "view broken".into(), true));
    assert!(rt.panic_report().is_some(), "fallback must stay latched on repeat panic");
    assert!(has_key(&rt, "rune-panic-fallback"));

    // Frame 3: stays latched; on_panic does not fire again.
    rt.frame(0.1);
    assert_eq!(rt.state.seen.len(), 2);

    // If on_panic itself panics, the window still stays alive in fallback.
    rt.state.panic_in_hook = true;
    rt.recover_panic();
    rt.frame(0.1);
    assert!(has_key(&rt, "rune-panic-fallback"));
}

#[test]
fn multi_window_isolation_and_window_spec_builders() {
    struct State { broken: bool }
    let make_spec = |name: &'static str| {
        AppSpec::new(name, (400.0, 300.0), || State { broken: false }, |s: &State, _| {
            if s.broken { panic!("window A failed"); }
            text("window healthy").key("healthy-window")
        })
    };

    let win_a = WindowSpec::from_app("a", App::new(make_spec("A")).init(|| State { broken: true })).recover_panics(true);
    let win_b = WindowSpec::new("b", make_spec("B")).recover_panics(true);

    let mut rt_a = win_a.app.headless_runtime((400.0, 300.0), Env::default());
    let mut rt_b = win_b.app.headless_runtime((400.0, 300.0), Env::default());

    rt_a.frame(0.0);
    rt_b.frame(0.0);

    assert!(has_key(&rt_a, "rune-panic-fallback"), "window A shows fallback");
    assert!(rt_a.panic_report().is_some());
    assert!(has_key(&rt_b, "healthy-window"), "window B stays healthy");
    assert!(rt_b.panic_report().is_none());
}

#[test]
fn non_string_panic_payload_formats_cleanly() {
    let spec = AppSpec::new("non-str", (400.0, 300.0), || (), |_, _| -> crate::El { std::panic::panic_any(42usize) });
    let mut rt = App::new(spec).recover_panics(true).headless_runtime((400.0, 300.0), Env::default());
    rt.frame(0.0);
    assert_eq!(rt.panic_report().map(|r| r.message()), Some("<non-string panic>"));
    assert!(has_key(&rt, "rune-panic-fallback"));
}
