//! End-to-end headless `Runtime` tests for type-erased `El` setters (#7364):
//! `El::on_mount_any`, `El::on_intersection_handler`, `El::drag_out_handler`,
//! `El::drag_out_any`, `El::on_anim_complete_handler`, and `El::on_anim_complete_any`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::{
    AnimExt, Curve, Cx, DragItem, Easing, El, Env, IntersectionEntry, IntersectionSpec, Live,
    Runtime, StateAccess, StateRef, Tx, col, el,
};

const DT: f64 = 1.0 / 60.0;

fn run_to_rest<S: 'static>(rt: &mut Runtime<S>, max_frames: usize) {
    for _ in 0..max_frames {
        if !rt.frame(DT) {
            break;
        }
    }
}

/// Non-generic helper constructing a mount-observing element without naming concrete `S`.
fn mount_tracker(key: &str, live: Live<f32>, hits: Rc<Cell<usize>>, live_only: bool) -> El {
    el().key(key).size(80.0, 24.0).on_mount_any(move |tx: &mut Tx| {
        hits.set(hits.get() + 1);
        live.set(hits.get() as f32);
        if live_only {
            tx.live_only();
        }
    })
}

#[test]
fn on_mount_any_fires_once_per_mount_across_state_types_and_honors_live_only() {
    struct AppA {
        show: bool,
        tick: usize,
        builds: Cell<usize>,
        mounted: Live<f32>,
        hits: Rc<Cell<usize>>,
    }
    struct AppB {
        mounted: Live<f32>,
        hits: Rc<Cell<usize>>,
    }

    fn view_a(s: &AppA, _: &mut Cx<AppA>) -> El {
        s.builds.set(s.builds.get() + 1);
        let _ = s.tick;
        col().size(200.0, 80.0).children(
            s.show
                .then(|| mount_tracker("badge", s.mounted.clone(), s.hits.clone(), true)),
        )
    }

    fn view_b(s: &AppB, _: &mut Cx<AppB>) -> El {
        col().size(200.0, 80.0).child(mount_tracker(
            "badge",
            s.mounted.clone(),
            s.hits.clone(),
            false,
        ))
    }

    let mounted_a = Live::new(0.0_f32);
    let hits_a = Rc::new(Cell::new(0));
    let mut rt_a = Runtime::new(
        AppA {
            show: true,
            tick: 0,
            builds: Cell::new(0),
            mounted: mounted_a.clone(),
            hits: hits_a.clone(),
        },
        view_a,
        (200.0, 80.0),
        Env::new(true, 1.0),
    );
    rt_a.frame(0.0);
    assert_eq!(hits_a.get(), 1);
    assert_eq!(mounted_a.get(), 1.0);
    assert_eq!(rt_a.stats.commits, 1, "live_only mount must skip follow-up commit");
    assert_eq!(rt_a.state.builds.get(), 1, "live_only mount must not trigger an extra rebuild");

    // Unrelated state update does not re-fire on_mount_any while element remains mounted.
    rt_a.update(|s, _| s.tick += 1);
    rt_a.frame(DT);
    assert_eq!(hits_a.get(), 1);

    // Unmounting and remounting fires on_mount_any again.
    rt_a.update(|s, _| s.show = false);
    rt_a.frame(DT);
    rt_a.update(|s, _| s.show = true);
    rt_a.frame(DT);
    assert_eq!(hits_a.get(), 2);
    assert_eq!(mounted_a.get(), 2.0);

    // Same non-generic builder works unchanged in a second runtime with a different state type.
    let mounted_b = Live::new(0.0_f32);
    let hits_b = Rc::new(Cell::new(0));
    let mut rt_b = Runtime::new(
        AppB { mounted: mounted_b.clone(), hits: hits_b.clone() },
        view_b,
        (200.0, 80.0),
        Env::new(true, 1.0),
    );
    rt_b.frame(0.0);
    assert_eq!(hits_b.get(), 1);
    assert_eq!(mounted_b.get(), 1.0);
}

/// Non-generic helper constructing an intersection-observing element without naming concrete `S`.
fn intersection_probe(
    key: &str,
    y: f32,
    spec: IntersectionSpec,
    on_hit: impl Fn(StateAccess<'_>, IntersectionEntry, &mut Tx) + 'static,
) -> El {
    el().key(key)
        .size(100.0, 40.0)
        .absolute(0.0, y)
        .on_intersection_handler(spec, on_hit)
}

#[test]
fn on_intersection_handler_mutates_matching_state_and_skips_mismatch() {
    #[derive(Default)]
    struct MatchApp {
        y: f32,
        ratios: Vec<f32>,
    }
    #[derive(Default)]
    struct OtherApp {
        missed: Rc<Cell<usize>>,
    }

    fn make_handler(
        missed: Option<Rc<Cell<usize>>>,
    ) -> impl for<'a> Fn(StateAccess<'a>, IntersectionEntry, &mut Tx) + 'static {
        move |state: StateAccess<'_>, entry: IntersectionEntry, _tx: &mut Tx| {
            if let Some(app) = state.cast::<MatchApp>() {
                app.ratios.push(entry.intersection_ratio);
            } else if let Some(counter) = &missed {
                counter.set(counter.get() + 1);
            }
        }
    }

    fn view_match(s: &MatchApp, _: &mut Cx<MatchApp>) -> El {
        el().size(200.0, 100.0)
            .instant_changes()
            .child(intersection_probe(
                "card",
                s.y,
                IntersectionSpec::new().thresholds(&[0.0, 0.25, 1.0]),
                make_handler(None),
            ))
    }

    fn view_other(s: &OtherApp, _: &mut Cx<OtherApp>) -> El {
        el().size(200.0, 100.0)
            .instant_changes()
            .child(intersection_probe(
                "card",
                10.0,
                IntersectionSpec::new().threshold(0.5),
                make_handler(Some(s.missed.clone())),
            ))
    }

    let mut rt = Runtime::new(
        MatchApp { y: 90.0, ratios: Vec::new() },
        view_match,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(DT);
    assert_eq!(rt.state.ratios, [0.25]);

    rt.update(|s, _| s.y = 60.0);
    rt.frame(DT);
    rt.frame(DT);
    assert_eq!(rt.state.ratios, [0.25, 1.0]);

    // Mismatched runtime state degrades cleanly via `StateAccess::cast` without panicking.
    let missed = Rc::new(Cell::new(0));
    let mut rt_other = Runtime::new(
        OtherApp { missed: missed.clone() },
        view_other,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_other.frame(0.0);
    rt_other.frame(DT);
    assert_eq!(missed.get(), 1);
}

/// Non-generic helper attaching `drag_out_handler` without naming concrete `S`.
fn state_drag_tile(
    key: &str,
    offer: impl Fn(StateRef<'_>) -> Option<DragItem> + 'static,
) -> El {
    el().key(key).size(100.0, 40.0).drag_out_handler(offer)
}

/// Non-generic helper attaching `drag_out_any` without naming concrete `S`.
fn static_drag_tile(key: &str, label: &'static str) -> El {
    el().key(key)
        .size(100.0, 40.0)
        .drag_out_any(move || Some(DragItem::new().text(label)))
}

#[test]
fn drag_out_handler_and_drag_out_any_work_without_naming_state_type() {
    #[derive(Default)]
    struct DragApp {
        offer: bool,
        label: String,
    }
    #[derive(Default)]
    struct OtherApp {
        presses: usize,
    }

    fn offer_from_drag_app(state: StateRef<'_>) -> Option<DragItem> {
        let app = state.cast::<DragApp>()?;
        app.offer.then(|| DragItem::new().text(app.label.as_str()))
    }

    fn view_drag(_: &DragApp, _: &mut Cx<DragApp>) -> El {
        col().size(200.0, 120.0)
            .child(state_drag_tile("from-state", offer_from_drag_app))
            .child(static_drag_tile("from-any", "static-payload"))
    }

    fn view_other(_: &OtherApp, _: &mut Cx<OtherApp>) -> El {
        col().size(200.0, 120.0)
            .child(
                state_drag_tile("mismatch", offer_from_drag_app)
                    .on_press(|s: &mut OtherApp| s.presses += 1),
            )
            .child(static_drag_tile("any-other", "cross-state-payload"))
    }

    let mut rt = Runtime::new(
        DragApp { offer: true, label: "state-payload".into() },
        view_drag,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let t = crate::drag_out::DRAG_THRESHOLD;

    // 1. `drag_out_handler` offers item when state enables it.
    rt.pointer_move(10.0, 10.0);
    rt.pointer_down(10.0, 10.0);
    rt.pointer_move(12.0 + t, 10.0);
    let start = rt.take_drag_out().expect("drag_out_handler should start drag");
    assert_eq!(start.item.plain_text(), Some("state-payload"));
    rt.pointer_up(12.0 + t, 10.0);
    rt.frame(DT);

    // 2. `drag_out_handler` declines when state disables it.
    rt.update(|s, _| s.offer = false);
    rt.frame(DT);
    rt.pointer_move(10.0, 10.0);
    rt.pointer_down(10.0, 10.0);
    rt.pointer_move(12.0 + t, 10.0);
    assert!(rt.take_drag_out().is_none(), "declined drag_out_handler should not start drag");
    rt.pointer_up(12.0 + t, 10.0);
    rt.frame(DT);

    // 3. `drag_out_any` offers static item regardless of app state.
    rt.pointer_move(10.0, 50.0);
    rt.pointer_down(10.0, 50.0);
    rt.pointer_move(12.0 + t, 50.0);
    let any_start = rt.take_drag_out().expect("drag_out_any should start drag");
    assert_eq!(any_start.item.plain_text(), Some("static-payload"));
    rt.pointer_up(12.0 + t, 50.0);
    rt.frame(DT);

    // 4. Mismatched state type: `drag_out_handler` returns `None` cleanly via `StateRef::cast`
    // while `drag_out_any` still succeeds in the same other runtime.
    let mut rt_other = Runtime::new(
        OtherApp::default(),
        view_other,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_other.frame(0.0);
    rt_other.pointer_move(10.0, 10.0);
    rt_other.pointer_down(10.0, 10.0);
    rt_other.pointer_move(12.0 + t, 10.0);
    assert!(rt_other.take_drag_out().is_none(), "mismatched StateRef::cast returns None");
    rt_other.pointer_up(12.0 + t, 10.0);
    rt_other.frame(DT);
    assert_eq!(rt_other.state.presses, 1, "declined drag_out preserves normal press");

    rt_other.pointer_move(10.0, 50.0);
    rt_other.pointer_down(10.0, 50.0);
    rt_other.pointer_move(12.0 + t, 50.0);
    let cross_start = rt_other.take_drag_out().expect("drag_out_any works across state types");
    assert_eq!(cross_start.item.plain_text(), Some("cross-state-payload"));
}

/// Non-generic helper attaching `on_anim_complete_handler` without naming concrete `S`.
fn animated_state_card(
    key: &str,
    opacity: f32,
    token: u64,
    on_done: impl Fn(StateAccess<'_>, u64, bool, &mut Tx) + 'static,
) -> El {
    el().key(key)
        .size(80.0, 40.0)
        .opacity(opacity)
        .opacity_motion(Curve::tween(0.24, Easing::LINEAR).completion(token))
        .on_anim_complete_handler(on_done)
}

/// Non-generic helper attaching `on_anim_complete_any` without naming concrete `S`.
fn animated_any_card(
    key: &str,
    opacity: f32,
    token: u64,
    log: Rc<RefCell<Vec<(u64, bool)>>>,
) -> El {
    el().key(key)
        .size(80.0, 40.0)
        .opacity(opacity)
        .opacity_motion(Curve::tween(0.12, Easing::LINEAR).completion(token))
        .on_anim_complete_any(move |tok, finished, tx| {
            log.borrow_mut().push((tok, finished));
            tx.live_only();
        })
}

#[test]
fn on_anim_complete_handler_and_any_fire_on_settle_retarget_and_mismatch() {
    #[derive(Default)]
    struct AnimApp {
        opacity: f32,
        token: u64,
        any_opacity: f32,
        handler_log: Vec<(u64, bool)>,
        any_log: Rc<RefCell<Vec<(u64, bool)>>>,
    }
    #[derive(Default)]
    struct OtherAnimApp {
        opacity: f32,
        missed: Rc<Cell<usize>>,
    }

    fn view(s: &AnimApp, _: &mut Cx<AnimApp>) -> El {
        col().size(200.0, 120.0)
            .child(animated_state_card(
                "state-card",
                s.opacity,
                s.token,
                |state: StateAccess<'_>, tok, finished, _| {
                    if let Some(app) = state.cast::<AnimApp>() {
                        app.handler_log.push((tok, finished));
                    }
                },
            ))
            .child(animated_any_card(
                "any-card",
                s.any_opacity,
                99,
                s.any_log.clone(),
            ))
    }

    let any_log = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        AnimApp {
            opacity: 1.0,
            token: 1,
            any_opacity: 1.0,
            handler_log: Vec::new(),
            any_log: any_log.clone(),
        },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Start both tweens.
    rt.update(|s, _| {
        s.opacity = 0.0;
        s.token = 1;
        s.any_opacity = 0.2;
    });
    assert!(rt.frame(0.05));
    assert!(rt.frame(0.05));
    assert!(rt.state.handler_log.is_empty());

    // Retarget state-card mid-flight -> token 1 reports `finished = false`, token 2 settles `true`.
    rt.update(|s, _| {
        s.opacity = 0.8;
        s.token = 2;
    });
    run_to_rest(&mut rt, 120);

    assert_eq!(rt.state.handler_log, [(1, false), (2, true)]);
    assert_eq!(*any_log.borrow(), [(99, true)]);

    // Mismatched state type safely skips via `StateAccess::cast` without panicking.
    let missed = Rc::new(Cell::new(0));
    let mut rt_other = Runtime::new(
        OtherAnimApp { opacity: 1.0, missed: missed.clone() },
        |s: &OtherAnimApp, _: &mut Cx<OtherAnimApp>| {
            let m = s.missed.clone();
            col().size(200.0, 120.0).child(animated_state_card(
                "mismatch-card",
                s.opacity,
                7,
                move |state: StateAccess<'_>, tok, finished, _| {
                    if let Some(app) = state.cast::<AnimApp>() {
                        app.handler_log.push((tok, finished));
                    } else {
                        assert_eq!((tok, finished), (7, true));
                        m.set(m.get() + 1);
                    }
                },
            ))
        },
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_other.frame(0.0);
    rt_other.update(|s, _| s.opacity = 0.25);
    run_to_rest(&mut rt_other, 120);
    assert_eq!(missed.get(), 1);
}

#[test]
fn secret_edit_lens_binds_secret_input_handles_fallible_none_and_stays_zero_alloc_on_non_input() {
    use crate::{
        Key, KeyEvent, Mods, SecretEditLens, SecretInput, SecretString, TextStyle, secret_input,
    };

    struct LockApp {
        password: SecretInput,
        pin: Option<SecretInput>,
        pw_lens: SecretEditLens,
        pin_lens: SecretEditLens,
    }

    fn erased_password_field(key: &str, secret: &SecretInput, lens: SecretEditLens) -> El {
        secret_input(secret, TextStyle::new(14.0, 400.0))
            .key(key)
            .size(180.0, 30.0)
            .on_secret_edit_handler(lens)
    }

    let typed = SecretEditLens::new(|s: &mut LockApp| &mut s.password);
    let typed_clone = typed.clone();
    let erased = SecretEditLens::from_erased(|s| &mut s.downcast::<LockApp>().password);
    assert!(typed.ptr_eq(&typed_clone));
    assert!(!typed.ptr_eq(&erased));
    assert_eq!(format!("{typed:?}"), "SecretEditLens { .. }");

    // Non-input elements must not allocate `ElCold` for erased or typed secret-edit setters.
    let plain = el().on_secret_edit_handler(typed.clone());
    assert!(plain.cold.get().is_none(), "on_secret_edit_handler must not allocate ElCold on non-inputs");
    let plain_typed = el().on_secret_edit(|s: &mut LockApp| &mut s.password);
    assert!(plain_typed.cold.get().is_none(), "on_secret_edit must not allocate ElCold on non-inputs");
    let plain_opt = el().on_secret_edit_opt(|s: &mut LockApp| s.pin.as_mut());
    assert!(plain_opt.cold.get().is_none(), "on_secret_edit_opt must not allocate ElCold on non-inputs");

    // End-to-end typing via `from_erased` and fallible `from_erased_opt`.
    let pw_lens = SecretEditLens::from_erased(|s| &mut s.downcast::<LockApp>().password);
    let pin_lens = SecretEditLens::from_erased_opt(|s| s.downcast::<LockApp>().pin.as_mut());
    let mut rt = Runtime::new(
        LockApp {
            password: SecretInput::empty(),
            pin: Some(SecretInput::empty()),
            pw_lens,
            pin_lens,
        },
        |s: &LockApp, _: &mut Cx<LockApp>| {
            let fallback = SecretInput::empty();
            let pin_ref = s.pin.as_ref().unwrap_or(&fallback);
            col()
                .size(220.0, 100.0)
                .child(erased_password_field("pw", &s.password, s.pw_lens.clone()))
                .child(erased_password_field("pin", pin_ref, s.pin_lens.clone()))
        },
        (220.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);

    let (x, y) = rt.find("pw").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(DT);
    rt.key(KeyEvent { key: Key::Text("s".into()), mods: Mods::default() });
    rt.frame(DT);
    assert!(rt.state.password.ct_eq_secret(&SecretString::from("s")));

    // Focus the fallible pin field, type once, then drop `pin` to `None` and verify typing declines cleanly.
    let (px, py) = rt.find("pin").unwrap();
    rt.pointer_down(px, py);
    rt.pointer_up(px, py);
    rt.frame(DT);
    rt.key(KeyEvent { key: Key::Text("4".into()), mods: Mods::default() });
    rt.frame(DT);
    assert!(rt.state.pin.as_ref().unwrap().ct_eq_secret(&SecretString::from("4")));

    rt.update(|s, _| s.pin = None);
    rt.frame(DT);
    rt.key(KeyEvent { key: Key::Text("2".into()), mods: Mods::default() });
    rt.frame(DT);
    assert!(rt.state.pin.is_none());
}

#[test]
fn back_gesture_handler_and_pointer_lock_handler_work_end_to_end_and_preserve_debug_site() {
    use crate::states::States;
    use crate::{
        BackGestureEvent, BackGestureHandler, BackSwipeEdge, Key, KeyEvent, PointerLockHandler,
    };

    struct NavApp {
        progress: f32,
        committed: usize,
        yaw: f32,
        pitch: f32,
        bg: Option<BackGestureHandler>,
        pl: Option<PointerLockHandler>,
    }

    impl Default for NavApp {
        fn default() -> Self {
            Self { progress: 0.0, committed: 0, yaw: 0.0, pitch: 0.0, bg: None, pl: None }
        }
    }

    let bg = BackGestureHandler::new(|s: &mut NavApp, ev, _| match ev {
        BackGestureEvent::Progressed { progress, .. } => {
            s.progress = progress;
            true
        }
        BackGestureEvent::Committed => {
            s.committed += 1;
            true
        }
        BackGestureEvent::Started { .. } => true,
        BackGestureEvent::Cancelled => {
            s.progress = 0.0;
            false
        }
    });
    assert!(bg.ptr_eq(&bg.clone()));
    assert_eq!(format!("{bg:?}"), "BackGestureHandler { .. }");

    let pl = PointerLockHandler::new(|s: &mut NavApp, [dx, dy], _| {
        s.yaw += dx;
        s.pitch += dy;
    });
    assert!(pl.ptr_eq(&pl.clone()));
    assert_eq!(format!("{pl:?}"), "PointerLockHandler { .. }");

    // Direct `call` + `any` + `from_erased` sanity checks.
    let mut probe = NavApp::default();
    let mut tx = Tx::default();
    assert!(bg.call(
        StateAccess::new(States::one(&mut probe)),
        BackGestureEvent::Progressed { progress: 0.25, touch_y: 12.0, edge: BackSwipeEdge::Left },
        &mut tx,
    ));
    assert_eq!(probe.progress, 0.25);
    let any_bg = BackGestureHandler::any(|_, _| true);
    assert!(any_bg.call(StateAccess::new(States::one(&mut probe)), BackGestureEvent::Committed, &mut tx));
    let any_pl_hits = Rc::new(Cell::new(0));
    let any_pl_hits_cb = any_pl_hits.clone();
    let any_pl = PointerLockHandler::any(move |_, _| any_pl_hits_cb.set(any_pl_hits_cb.get() + 1));
    any_pl.call(StateAccess::new(States::one(&mut probe)), [1.0, 2.0], &mut tx);
    assert_eq!(any_pl_hits.get(), 1);
    let erased_pl = PointerLockHandler::from_erased(|s, [dx, dy], _| {
        let a = s.downcast::<NavApp>();
        a.yaw += dx;
        a.pitch += dy;
    });
    erased_pl.call(StateAccess::new(States::one(&mut probe)), [3.0, -1.0], &mut tx);
    assert_eq!((probe.yaw, probe.pitch), (3.0, -1.0));

    // Debug `#[track_caller]` site preservation for both `pointer_lock` and `pointer_lock_handler`.
    #[cfg(debug_assertions)]
    {
        let expected_handler_line = line!() + 1;
        let e1 = el().pointer_lock_handler(pl.clone());
        assert_eq!(e1.handlers.sites.pointer_lock.unwrap().line(), expected_handler_line);

        let expected_typed_line = line!() + 1;
        let e2 = el().pointer_lock(|s: &mut NavApp, [dx, _], _| s.yaw += dx);
        assert_eq!(e2.handlers.sites.pointer_lock.unwrap().line(), expected_typed_line);
    }

    // End-to-end headless Runtime: back gesture + pointer lock capture/motion/Escape.
    let mut rt = Runtime::new(
        NavApp { bg: Some(bg), pl: Some(pl), ..NavApp::default() },
        |s: &NavApp, _: &mut Cx<NavApp>| {
            el().key("viewport")
                .size(200.0, 200.0)
                .on_back_gesture_handler(s.bg.clone().unwrap())
                .pointer_lock_handler(s.pl.clone().unwrap())
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    assert!(rt.back_gesture(BackGestureEvent::Progressed {
        progress: 0.6,
        touch_y: 80.0,
        edge: BackSwipeEdge::Right,
    }));
    assert_eq!(rt.state.progress, 0.6);
    assert!(!rt.back_gesture(BackGestureEvent::Cancelled));
    assert_eq!(rt.state.progress, 0.0);
    assert!(rt.back_gesture(BackGestureEvent::Committed));
    assert_eq!(rt.state.committed, 1);

    rt.pointer_down(100.0, 100.0);
    rt.pointer_motion(14.0, -5.0);
    rt.frame(0.0);
    assert!(rt.pointer_locked());
    assert_eq!((rt.state.yaw, rt.state.pitch), (14.0, -5.0));

    rt.key(KeyEvent::from(Key::Escape));
    assert!(!rt.pointer_locked());
}
