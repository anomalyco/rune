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

    let make_offer = || {
        |state: StateRef<'_>| {
            let app = state.cast::<DragApp>()?;
            app.offer.then(|| DragItem::new().text(app.label.as_str()))
        }
    };

    fn view_drag(_: &DragApp, _: &mut Cx<DragApp>) -> El {
        col().size(200.0, 120.0)
            .child(state_drag_tile("from-state", |state: StateRef<'_>| {
                let app = state.cast::<DragApp>()?;
                app.offer.then(|| DragItem::new().text(app.label.as_str()))
            }))
            .child(static_drag_tile("from-any", "static-payload"))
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
        move |_, _: &mut Cx<OtherApp>| {
            col().size(200.0, 120.0)
                .child(
                    state_drag_tile("mismatch", make_offer())
                        .on_press(|s: &mut OtherApp| s.presses += 1),
                )
                .child(static_drag_tile("any-other", "cross-state-payload"))
        },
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
