//! Deterministic unit and headless `Runtime` tests for #3990:
//! - Single-`Rc` opaque handles: `PointerHandler`, `PhysicalInputHandler`, `WheelHandler`,
//!   `MagnifyHandler`, and `A11yActionHandler`.
//! - Additive `El::*_handler` and `El::chain_on_*_handler` setters (pointer move/secondary,
//!   drop hover/move, physical input, wheel, magnify, a11y action, hover-change & input chains).
//! - Erased one-shot `Tx` completions (`popup_menu_erased`, `read_layout_erased`,
//!   `read_presented_erased`, `read_highlights_after_layout_with_erased`, `read_elements_erased`,
//!   and `after_presented_erased`).

use std::any::TypeId;
use std::cell::RefCell;
use std::mem::size_of;
use std::path::PathBuf;
use std::rc::Rc;

use crate::states::States;
use crate::{
    A11yActionHandler, BoolHandler, Color, Cx, EditLens, El, Env, HighlightLayoutBatch,
    HighlightLayoutQuery, Key, KeyEvent, MagnifyEvent, MagnifyHandler, Mods, PhysicalInput,
    PhysicalInputHandler, PhysicalKeyCode, PointerEvent, PointerHandler, PointerPress, PopupItem,
    PopupMenu, PopupMenuError, PresentedOutcome, Runtime, ScrollSpec, StateAccess, TextEdit,
    TextHighlight, TextStyle, Tx, TxHandler, WheelEvent, WheelHandler, col, el, text,
    text_input,
};

fn key_input(key: PhysicalKeyCode) -> PhysicalInput {
    PhysicalInput::Key {
        key,
        mods: Mods::default(),
        pressed: true,
        repeat: false,
        text: None,
        consumed_mods: Mods::default(),
    }
}

#[test]
fn new_handles_sizes_reexports_and_debug_invariants() {
    assert_eq!(size_of::<El>(), 160);
    assert!(size_of::<Tx>() <= 400);

    let rc_size = size_of::<Rc<dyn Fn()>>();
    assert_eq!(size_of::<PointerHandler>(), rc_size);
    assert_eq!(size_of::<PhysicalInputHandler>(), rc_size);
    assert_eq!(size_of::<WheelHandler>(), rc_size);
    assert_eq!(size_of::<MagnifyHandler>(), rc_size);
    assert_eq!(size_of::<A11yActionHandler>(), rc_size);

    fn assert_same<A: 'static, B: 'static>() {
        assert_eq!(TypeId::of::<A>(), TypeId::of::<B>());
    }
    assert_same::<crate::el::PointerHandler, PointerHandler>();
    assert_same::<crate::el::PhysicalInputHandler, PhysicalInputHandler>();
    assert_same::<crate::el::WheelHandler, WheelHandler>();
    assert_same::<crate::el::MagnifyHandler, MagnifyHandler>();
    assert_same::<crate::el::A11yActionHandler, A11yActionHandler>();

    let ph = PointerHandler::any(|_, _| {});
    let phys = PhysicalInputHandler::any(|_, _| false);
    let wh = WheelHandler::any(|_, _| false);
    let mh = MagnifyHandler::any(|_, _| false);
    let ah = A11yActionHandler::any(|_, _, _| false);

    assert!(ph.ptr_eq(&ph.clone()));
    assert!(!ph.ptr_eq(&PointerHandler::any(|_, _| {})));
    assert!(phys.ptr_eq(&phys.clone()));
    assert!(wh.ptr_eq(&wh.clone()));
    assert!(mh.ptr_eq(&mh.clone()));
    assert!(ah.ptr_eq(&ah.clone()));

    assert!(format!("{ph:?}").contains("PointerHandler"));
    assert!(format!("{phys:?}").contains("PhysicalInputHandler"));
    assert!(format!("{wh:?}").contains("WheelHandler"));
    assert!(format!("{mh:?}").contains("MagnifyHandler"));
    assert!(format!("{ah:?}").contains("A11yActionHandler"));
}

#[test]
fn constructors_call_and_physical_input_checked_cast_decline() {
    #[derive(Default)]
    struct Good {
        log: Vec<&'static str>,
    }
    struct Other;

    let mut good = Good::default();
    let mut other = Other;
    let mut tx = Tx::default();

    let ptr_new = PointerHandler::new(|s: &mut Good, p, _| {
        assert_eq!((p.x, p.y), (3.0, 4.0));
        s.log.push("ptr-new");
    });
    let ptr_erased = PointerHandler::from_erased(|s, p, _| {
        assert_eq!(p.window(), PointerPress { x: 13.0, y: 14.0 });
        s.downcast::<Good>().log.push("ptr-erased");
    });
    let ev = { let mut _v = PointerEvent::default(); _v.x = 3.0; _v.y = 4.0; _v.window_x = 13.0; _v.window_y = 14.0; _v };
    ptr_new.call(StateAccess::new(States::one(&mut good)), ev, &mut tx);
    ptr_erased.call(StateAccess::new(States::one(&mut good)), ev, &mut tx);

    // PhysicalInputHandler::new matches El::on_physical_input: checked cast declines on mismatch.
    let phys_new = PhysicalInputHandler::new(|s: &mut Good, ev, _| {
        if matches!(ev, PhysicalInput::FocusLost) {
            s.log.push("phys-focus-lost");
            return true;
        }
        false
    });
    assert!(!phys_new.call(
        StateAccess::new(States::one(&mut other)),
        &PhysicalInput::FocusLost,
        &mut tx,
    ));
    assert!(phys_new.call(
        StateAccess::new(States::one(&mut good)),
        &PhysicalInput::FocusLost,
        &mut tx,
    ));

    let wheel_h = WheelHandler::from_erased(|s, ev, _| {
        s.downcast::<Good>().log.push("wheel");
        ev.dy < 0.0
    });
    assert!(wheel_h.call(
        StateAccess::new(States::one(&mut good)),
        { let mut _v = WheelEvent::default(); _v.dy = -10.0; _v },
        &mut tx,
    ));

    let mag_h = MagnifyHandler::new(|s: &mut Good, ev, _| {
        s.log.push("mag");
        ev.delta > 0.0
    });
    assert!(mag_h.call(
        StateAccess::new(States::one(&mut good)),
        MagnifyEvent::new(0.25),
        &mut tx,
    ));

    let a11y_h = A11yActionHandler::from_erased(|s, key, action, _| {
        assert_eq!(key, "row-1");
        assert_eq!(action, rune_a11y::Action::Click);
        s.downcast::<Good>().log.push("a11y");
        true
    });
    assert!(a11y_h.call(
        StateAccess::new(States::one(&mut good)),
        "row-1",
        rune_a11y::Action::Click,
        &mut tx,
    ));

    assert_eq!(good.log, ["ptr-new", "ptr-erased", "phys-focus-lost", "wheel", "mag", "a11y"]);
}

#[test]
fn setters_store_single_rc_directly_without_extra_allocation() {
    let pm = PointerHandler::any(|_, _| {});
    let sp = PointerHandler::any(|_, _| {});
    let dm = PointerHandler::any(|_, _| {});
    let dmw = PointerHandler::any(|_, _| {});
    let dh = BoolHandler::any(|_, _| {});
    let drh = BoolHandler::any(|_, _| {});
    let dhw = BoolHandler::any(|_, _| {});
    let hc = BoolHandler::any(|_, _| {});
    let phys = PhysicalInputHandler::any(|_, _| false);
    let wh = WheelHandler::any(|_, _| false);
    let mh = MagnifyHandler::any(|_, _| false);
    let ah = A11yActionHandler::any(|_, _, _| false);

    let node = el()
        .on_pointer_move_local_handler(pm.clone())
        .on_secondary_press_local_handler(sp.clone())
        .on_drop_move_handler(dm.clone())
        .on_drop_move_within_handler(dmw.clone())
        .on_drop_hover_handler(dh.clone())
        .on_drop_rejected_hover_handler(drh.clone())
        .on_drop_hover_within_handler(dhw.clone())
        .chain_on_hover_change_handler(hc.clone())
        .on_physical_input_handler(phys.clone())
        .on_wheel_handler(wh.clone())
        .on_magnify_handler(mh.clone())
        .on_a11y_action_handler(ah.clone());

    let h = node.handlers.get().unwrap();
    assert!(Rc::ptr_eq(h.on_pointer_move.as_ref().unwrap(), &pm.0));
    assert!(Rc::ptr_eq(h.on_secondary_press.as_ref().unwrap(), &sp.0));
    assert!(Rc::ptr_eq(h.on_hover_change.as_ref().unwrap(), &hc.0));
    assert!(Rc::ptr_eq(h.on_a11y_action.as_ref().unwrap(), &ah.0));
    #[cfg(debug_assertions)]
    {
        assert!(h.sites.pointer_move.is_some());
        assert!(h.sites.hover_change.is_some());
    }
    let drop = h.drop.as_ref().unwrap();
    assert!(Rc::ptr_eq(drop.on_move.as_ref().unwrap(), &dm.0));
    assert!(Rc::ptr_eq(drop.on_move_within.as_ref().unwrap(), &dmw.0));
    assert!(Rc::ptr_eq(drop.on_hover.as_ref().unwrap(), &dh.0));
    assert!(Rc::ptr_eq(drop.on_reject_hover.as_ref().unwrap(), &drh.0));
    assert!(Rc::ptr_eq(drop.on_hover_within.as_ref().unwrap(), &dhw.0));
    let gestures = h.gestures.as_ref().unwrap();
    assert!(Rc::ptr_eq(gestures.wheel.as_ref().unwrap(), &wh.0));
    assert!(Rc::ptr_eq(gestures.magnify.as_ref().unwrap(), &mh.0));
    assert!(Rc::ptr_eq(node.cold.focus.physical.as_ref().unwrap(), &phys.0));

    // Empty `chain_on_secondary_press_local_handler` moves Rc directly.
    let sp_empty = el().chain_on_secondary_press_local_handler(sp.clone());
    assert!(Rc::ptr_eq(sp_empty.handlers.get().unwrap().on_secondary_press.as_ref().unwrap(), &sp.0));

    // Empty input chains move Rc directly on `text_input` and are no-ops on plain `el()`.
    let edit = TextEdit::default();
    let ch = TxHandler::any(|_| {});
    let sel = TxHandler::any(|_| {});
    let inp_el = text_input(&edit, TextStyle::new(14.0, 400.0))
        .chain_on_input_change_handler(ch.clone())
        .chain_on_input_selection_handler(sel.clone());
    let inp = inp_el.cold.input.as_deref().unwrap();
    assert!(Rc::ptr_eq(inp.change.as_ref().unwrap(), &ch.0));
    assert!(Rc::ptr_eq(inp.selection_change.as_ref().unwrap(), &sel.0));

    let plain = el()
        .chain_on_input_change_handler(ch)
        .chain_on_input_selection_handler(sel);
    assert!(plain.cold.input.is_none());
}

#[derive(Default)]
struct SurfaceLog {
    moves: Vec<PointerEvent>,
    secondary: Vec<PointerEvent>,
    physical: Vec<(&'static str, bool)>,
    fallback_keys: Vec<Key>,
    wheels: Vec<(f32, bool)>,
    outer_wheels: usize,
    magnifies: Vec<(f32, bool)>,
    outer_magnifies: usize,
    a11y: Vec<(String, rune_a11y::Action, bool)>,
    outer_a11y: usize,
}

/// Non-generic component shared unchanged across two unrelated `Runtime<S>` types.
struct SurfaceHooks {
    on_move: PointerHandler,
    on_secondary: PointerHandler,
    on_physical: PhysicalInputHandler,
    on_fallback_key: crate::KeyHandler,
    on_wheel: WheelHandler,
    on_outer_wheel: WheelHandler,
    on_magnify: MagnifyHandler,
    on_outer_magnify: MagnifyHandler,
    on_a11y: A11yActionHandler,
    on_outer_a11y: A11yActionHandler,
}

fn non_generic_surface(hooks: SurfaceHooks) -> El {
    el().key("outer")
        .size(300.0, 240.0)
        .on_wheel_handler(hooks.on_outer_wheel)
        .on_magnify_handler(hooks.on_outer_magnify)
        .on_a11y_action_handler(hooks.on_outer_a11y)
        // Layout 80x40 translated to (20, 20), scaled 2x about top-left => drawn [20, 20, 160, 80].
        .child(
            el().key("canvas")
                .absolute(20.0, 20.0)
                .size(80.0, 40.0)
                .scale(2.0)
                .origin(0.0, 0.0)
                .focusable(true)
                .on_pointer_move_local_handler(hooks.on_move)
                .on_secondary_press_local_handler(hooks.on_secondary)
                .on_physical_input_handler(hooks.on_physical)
                .on_key_handler(hooks.on_fallback_key)
                .on_wheel_handler(hooks.on_wheel)
                .on_magnify_handler(hooks.on_magnify),
        )
        .child(
            col().key("list")
                .absolute(20.0, 120.0)
                .size(120.0, 80.0)
                .role("listbox")
                .label("Items")
                .on_a11y_action_handler(hooks.on_a11y)
                .child(el().key("item-1").size(120.0, 30.0).role("option").label("One").child(text("One")))
                .child(el().key("item-2").size(120.0, 30.0).role("option").label("Two").child(text("Two"))),
        )
}

fn hooks_for<S: 'static>(proj: fn(&mut S) -> &mut SurfaceLog) -> SurfaceHooks {
    SurfaceHooks {
        on_move: PointerHandler::new(move |s: &mut S, p, _| proj(s).moves.push(p)),
        on_secondary: PointerHandler::new(move |s: &mut S, p, _| proj(s).secondary.push(p)),
        on_physical: PhysicalInputHandler::new(move |s: &mut S, ev, _| {
            let (tag, take) = match ev {
                PhysicalInput::Key { key: PhysicalKeyCode::KeyA, .. } => ("A", true),
                PhysicalInput::Key { key: PhysicalKeyCode::KeyB, .. } => ("B", false),
                PhysicalInput::FocusLost => ("FocusLost", false),
                _ => return false,
            };
            proj(s).physical.push((tag, take));
            take
        }),
        on_fallback_key: crate::KeyHandler::new(move |s: &mut S, ev, _| {
            proj(s).fallback_keys.push(ev.key.clone());
            true
        }),
        on_wheel: WheelHandler::new(move |s: &mut S, ev, _| {
            let take = ev.dy < 0.0;
            proj(s).wheels.push((ev.dy, take));
            take
        }),
        on_outer_wheel: WheelHandler::new(move |s: &mut S, _, _| {
            proj(s).outer_wheels += 1;
            true
        }),
        on_magnify: MagnifyHandler::new(move |s: &mut S, ev, _| {
            let take = ev.delta > 0.0;
            proj(s).magnifies.push((ev.delta, take));
            take
        }),
        on_outer_magnify: MagnifyHandler::new(move |s: &mut S, _, _| {
            proj(s).outer_magnifies += 1;
            true
        }),
        on_a11y: A11yActionHandler::new(move |s: &mut S, key, action, _| {
            let take = key == "item-1";
            proj(s).a11y.push((key.to_owned(), action, take));
            take
        }),
        on_outer_a11y: A11yActionHandler::new(move |s: &mut S, _, _, _| {
            proj(s).outer_a11y += 1;
            true
        }),
    }
}

fn exercise_surface<S: 'static>(
    mut rt: Runtime<S>,
    read: fn(&S) -> &SurfaceLog,
) {
    rt.frame(0.0);

    // 1. Local + .window() pointer move under translation (20, 20) and scale 2x.
    // Window point (100, 60) -> local ((100 - 20) / 2, (60 - 20) / 2) = (40, 20).
    rt.pointer_move(100.0, 60.0);
    rt.frame(0.0);
    let moved = *read(&rt.state).moves.last().expect("pointer move delivered");
    assert_eq!((moved.x, moved.y, moved.w, moved.h), (40.0, 20.0, 80.0, 40.0));
    assert_eq!(moved.window(), PointerPress { x: 100.0, y: 60.0 });

    // 2. Mouse secondary press under translation + scale.
    rt.secondary_down(60.0, 40.0);
    rt.secondary_up(60.0, 40.0);
    rt.frame(0.0);
    let sec_mouse = read(&rt.state).secondary[0];
    assert_eq!((sec_mouse.x, sec_mouse.y), (20.0, 10.0));
    assert_eq!(sec_mouse.window(), PointerPress { x: 60.0, y: 40.0 });
    assert!(!sec_mouse.touch());

    // 3. Focus canvas and verify physical input consume suppresses logical fallback,
    // decline lets logical fallback reach on_key_handler, and FocusLost is delivered.
    rt.update(|_, tx| tx.focus("canvas", false));
    rt.frame(0.0);
    rt.physical_key_input(
        key_input(PhysicalKeyCode::KeyA),
        KeyEvent::from(Key::Text("a".into())),
        Some('a'),
    );
    rt.physical_key_input(
        key_input(PhysicalKeyCode::KeyB),
        KeyEvent::from(Key::Text("b".into())),
        Some('b'),
    );
    rt.physical_input(PhysicalInput::FocusLost);
    rt.frame(0.0);
    assert_eq!(
        read(&rt.state).physical,
        [("A", true), ("B", false), ("FocusLost", false)]
    );
    assert_eq!(read(&rt.state).fallback_keys, [Key::Text("b".into())]);

    // 4. Wheel consume (dy < 0) vs decline (dy > 0 bubbles to outer handler).
    rt.wheel_event(WheelEvent::new(0.0, -40.0).at(60.0, 40.0));
    rt.frame(0.0);
    assert_eq!(read(&rt.state).outer_wheels, 0);
    assert_eq!(read(&rt.state).wheels.len(), 1);
    rt.wheel_event(WheelEvent::new(0.0, 40.0).at(60.0, 40.0));
    rt.frame(0.0);
    assert_eq!(read(&rt.state).outer_wheels, 1);
    assert_eq!(read(&rt.state).wheels.len(), 2);

    // 5. Magnify consume (delta > 0) vs decline (delta < 0 bubbles to outer handler).
    rt.magnify_event(MagnifyEvent::new(0.25).at(60.0, 40.0));
    rt.frame(0.0);
    assert_eq!(read(&rt.state).outer_magnifies, 0);
    rt.magnify_event(MagnifyEvent::new(-0.1).at(60.0, 40.0));
    rt.frame(0.0);
    assert_eq!(read(&rt.state).outer_magnifies, 1);
    assert_eq!(read(&rt.state).magnifies.len(), 2);

    // 6. on_a11y_action_handler consume vs decline bubbling to outer container.
    assert!(rt.accessibility_action("item-1", rune_a11y::Action::Click, None));
    rt.frame(0.0);
    assert_eq!(read(&rt.state).outer_a11y, 0);
    assert!(rt.accessibility_action("item-2", rune_a11y::Action::Click, None));
    rt.frame(0.0);
    assert_eq!(read(&rt.state).outer_a11y, 1);
    assert_eq!(
        read(&rt.state).a11y,
        [
            ("item-1".to_owned(), rune_a11y::Action::Click, true),
            ("item-2".to_owned(), rune_a11y::Action::Click, false),
        ]
    );
}

#[test]
fn non_generic_surface_runs_under_two_unrelated_runtimes() {
    #[derive(Default)]
    struct AppAlpha {
        _tag: u64,
        log: SurfaceLog,
    }
    #[derive(Default)]
    struct AppBeta {
        _name: String,
        log: SurfaceLog,
    }

    fn view_alpha(_: &AppAlpha, _: &mut Cx<AppAlpha>) -> El {
        non_generic_surface(hooks_for(|s: &mut AppAlpha| &mut s.log))
    }
    fn view_beta(_: &AppBeta, _: &mut Cx<AppBeta>) -> El {
        non_generic_surface(hooks_for(|s: &mut AppBeta| &mut s.log))
    }

    let rt_a = Runtime::new(AppAlpha::default(), view_alpha, (300.0, 240.0), Env::new(true, 1.0));
    let rt_b = Runtime::new(AppBeta::default(), view_beta, (300.0, 240.0), Env::new(true, 1.0));
    exercise_surface(rt_a, |s| &s.log);
    exercise_surface(rt_b, |s| &s.log);
}

#[test]
fn keyboard_secondary_press_reaches_on_secondary_press_local_handler() {
    #[derive(Default)]
    struct S {
        presses: Vec<PointerEvent>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().size(200.0, 200.0).child(
            el().key("target")
                .absolute(10.0, 20.0)
                .size(100.0, 40.0)
                .focusable(true)
                .on_secondary_press_local_handler(PointerHandler::new(|s: &mut S, p, _| {
                    s.presses.push(p);
                })),
        )
    }
    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("target", false));
    rt.frame(0.0);
    rt.key(KeyEvent::from(Key::ContextMenu));
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Function(10), mods: Mods { shift: true, ..Mods::default() } });
    rt.frame(0.0);
    assert_eq!(rt.state.presses.len(), 2);
    assert_eq!(rt.state.presses[0].window(), PointerPress { x: 10.0, y: 60.0 });
    assert_eq!(rt.state.presses[1].window(), PointerPress { x: 10.0, y: 60.0 });
}

#[test]
fn drop_hover_and_move_erased_handlers_fire_on_file_drag() {
    #[derive(Default)]
    struct S {
        hover: Vec<bool>,
        reject_hover: Vec<bool>,
        hover_within: Vec<bool>,
        moves: Vec<(f32, f32)>,
        moves_within: Vec<(f32, f32)>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("wrapper")
            .size(200.0, 100.0)
            .on_drop_hover_within_handler(BoolHandler::new(|s: &mut S, over, _| {
                s.hover_within.push(over);
            }))
            .on_drop_move_within_handler(PointerHandler::new(|s: &mut S, p, _| {
                s.moves_within.push((p.x, p.y));
            }))
            .child(
                el().key("zone")
                    .absolute(10.0, 10.0)
                    .size(100.0, 80.0)
                    .on_drop_files(|_: &mut S, _, _| {})
                    .accepts_extensions(&["txt"])
                    .on_drop_hover_handler(BoolHandler::new(|s: &mut S, over, _| {
                        s.hover.push(over);
                    }))
                    .on_drop_rejected_hover_handler(BoolHandler::new(|s: &mut S, over, _| {
                        s.reject_hover.push(over);
                    }))
                    .on_drop_move_handler(PointerHandler::new(|s: &mut S, p, _| {
                        s.moves.push((p.x, p.y));
                    })),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Accepted drag enters and moves, then leaves.
    rt.drag_files(vec![PathBuf::from("note.txt")], Some((35.0, 30.0)));
    rt.frame(0.0);
    assert!(rt.drag_files_to(Some((55.0, 40.0))));
    rt.frame(0.0);
    rt.drag_files_leave();
    rt.frame(0.0);
    assert_eq!(rt.state.hover, [true, false]);
    assert_eq!(rt.state.hover_within, [true, false]);
    assert!(rt.state.moves.contains(&(25.0, 20.0)));
    assert!(rt.state.moves.contains(&(45.0, 30.0)));
    assert!(rt.state.moves_within.contains(&(35.0, 30.0)));
    assert!(rt.state.moves_within.contains(&(55.0, 40.0)));

    // Rejected extension drag triggers on_drop_rejected_hover_handler.
    rt.drag_files(vec![PathBuf::from("bad.png")], Some((35.0, 30.0)));
    rt.frame(0.0);
    rt.drag_files_leave();
    rt.frame(0.0);
    assert_eq!(rt.state.reject_hover, [true, false]);
}

#[test]
fn new_chains_preserve_order_reborrow_and_live_local_meet_semantics() {
    fn apply(mode: u8, tx: &mut Tx) {
        match mode {
            0 => tx.live_only(),
            1 => tx.local_only(),
            _ => {}
        }
    }

    let edit = TextEdit::default();
    let ev = { let mut _v = PointerEvent::default(); _v.x = 7.0; _v.y = 9.0; _v.window_x = 17.0; _v.window_y = 19.0; _v };

    for (first, second, want_live, want_local) in [
        (0, 0, true, false),
        (0, 1, false, true),
        (0, 2, false, false),
        (1, 0, false, true),
        (1, 1, false, true),
        (1, 2, false, false),
        (2, 0, false, false),
        (2, 1, false, false),
        (2, 2, false, false),
    ] {
        let hover_node = el()
            .on_hover_change_handler(BoolHandler::new(move |_: &mut (), _, tx| apply(first, tx)))
            .chain_on_hover_change_handler(BoolHandler::new(move |_: &mut (), _, tx| apply(second, tx)));
        let sec_node = el()
            .on_secondary_press_local_handler(PointerHandler::new(move |_: &mut (), _, tx| apply(first, tx)))
            .chain_on_secondary_press_local_handler(PointerHandler::new(move |_: &mut (), _, tx| apply(second, tx)));
        let inp_node = text_input(&edit, TextStyle::new(14.0, 400.0))
            .on_input_change_handler(TxHandler::new(move |_: &mut (), tx| apply(first, tx)))
            .chain_on_input_change_handler(TxHandler::new(move |_: &mut (), tx| apply(second, tx)))
            .on_input_selection_handler(TxHandler::new(move |_: &mut (), tx| apply(first, tx)))
            .chain_on_input_selection_handler(TxHandler::new(move |_: &mut (), tx| apply(second, tx)));

        let (mut s, mut tx) = ((), Tx::default());
        (hover_node.handlers.get().unwrap().on_hover_change.as_ref().unwrap())(States::one(&mut s), true, &mut tx);
        assert_eq!((tx.live_only, tx.local_only), (want_live, want_local));

        let mut tx = Tx::default();
        (sec_node.handlers.get().unwrap().on_secondary_press.as_ref().unwrap())(States::one(&mut s), ev, &mut tx);
        assert_eq!((tx.live_only, tx.local_only), (want_live, want_local));

        let inp = inp_node.cold.input.as_deref().unwrap();
        let mut tx = Tx::default();
        (inp.change.as_ref().unwrap())(States::one(&mut s), &mut tx);
        assert_eq!((tx.live_only, tx.local_only), (want_live, want_local));

        let mut tx = Tx::default();
        (inp.selection_change.as_ref().unwrap())(States::one(&mut s), &mut tx);
        assert_eq!((tx.live_only, tx.local_only), (want_live, want_local));
    }

    // Order + multi-state `States::two` reborrow across all 4 chains.
    #[derive(Default)]
    struct StateA {
        order: Vec<&'static str>,
    }
    #[derive(Default)]
    struct StateB {
        order: Vec<&'static str>,
    }
    let shared_order: Rc<RefCell<Vec<&'static str>>> = Rc::default();
    let o1 = Rc::clone(&shared_order);
    let o2 = Rc::clone(&shared_order);
    let o3 = Rc::clone(&shared_order);
    let o4 = Rc::clone(&shared_order);

    let h_node = el()
        .on_hover_change_handler(BoolHandler::new(move |a: &mut StateA, inside, _| {
            assert!(inside);
            a.order.push("hc-a");
            o1.borrow_mut().push("hc-a");
        }))
        .chain_on_hover_change_handler(BoolHandler::new(move |b: &mut StateB, inside, _| {
            assert!(inside);
            b.order.push("hc-b");
            o2.borrow_mut().push("hc-b");
        }))
        .on_secondary_press_local_handler(PointerHandler::new(move |a: &mut StateA, p, _| {
            assert_eq!((p.x, p.y), (7.0, 9.0));
            a.order.push("sp-a");
            o3.borrow_mut().push("sp-a");
        }))
        .chain_on_secondary_press_local_handler(PointerHandler::new(move |b: &mut StateB, p, _| {
            assert_eq!((p.x, p.y), (7.0, 9.0));
            b.order.push("sp-b");
            o4.borrow_mut().push("sp-b");
        }));

    let i_node = text_input(&edit, TextStyle::new(14.0, 400.0))
        .on_input_change_handler(TxHandler::new(|a: &mut StateA, _| a.order.push("ch-a")))
        .chain_on_input_change_handler(TxHandler::new(|b: &mut StateB, _| b.order.push("ch-b")))
        .on_input_selection_handler(TxHandler::new(|a: &mut StateA, _| a.order.push("sel-a")))
        .chain_on_input_selection_handler(TxHandler::new(|b: &mut StateB, _| b.order.push("sel-b")));

    let (mut a, mut b, mut tx) = (StateA::default(), StateB::default(), Tx::default());
    let h = h_node.handlers.get().unwrap();
    (h.on_hover_change.as_ref().unwrap())(States::two(&mut a, &mut b), true, &mut tx);
    (h.on_secondary_press.as_ref().unwrap())(States::two(&mut a, &mut b), ev, &mut tx);
    let inp = i_node.cold.input.as_deref().unwrap();
    (inp.change.as_ref().unwrap())(States::two(&mut a, &mut b), &mut tx);
    (inp.selection_change.as_ref().unwrap())(States::two(&mut a, &mut b), &mut tx);

    assert_eq!(*shared_order.borrow(), ["hc-a", "hc-b", "sp-a", "sp-b"]);
    assert_eq!(a.order, ["hc-a", "sp-a", "ch-a", "sel-a"]);
    assert_eq!(b.order, ["hc-b", "sp-b", "ch-b", "sel-b"]);
}

#[test]
fn chained_hover_and_input_handlers_run_in_order_in_runtime() {
    #[derive(Default)]
    struct S {
        edit: TextEdit,
        log: Vec<String>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(200.0, 120.0)
            .child(
                el().key("box")
                    .size(100.0, 40.0)
                    .on_hover_change_handler(BoolHandler::new(|s: &mut S, v, _| {
                        s.log.push(format!("h1:{v}"));
                    }))
                    .chain_on_hover_change_handler(BoolHandler::new(|s: &mut S, v, _| {
                        s.log.push(format!("h2:{v}"));
                    })),
            )
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("field")
                    .size(120.0, 30.0)
                    .on_edit_handler(EditLens::new(|s: &mut S| &mut s.edit))
                    .on_input_change_handler(TxHandler::new(|s: &mut S, _| s.log.push("c1".into())))
                    .chain_on_input_change_handler(TxHandler::new(|s: &mut S, _| s.log.push("c2".into())))
                    .on_input_selection_handler(TxHandler::new(|s: &mut S, _| s.log.push("s1".into())))
                    .chain_on_input_selection_handler(TxHandler::new(|s: &mut S, _| s.log.push("s2".into()))),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(20.0, 20.0);
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("field", false));
    rt.frame(0.0);
    rt.key(KeyEvent::from(Key::Text("a".into())));
    rt.frame(0.0);
    rt.key(KeyEvent::from(Key::Left));
    rt.frame(0.0);

    assert_eq!(rt.state.log[0..2], ["h1:true", "h2:true"]);
    let c1 = rt.state.log.iter().position(|x| x == "c1").unwrap();
    let c2 = rt.state.log.iter().position(|x| x == "c2").unwrap();
    assert_eq!(c2, c1 + 1);
    let s1 = rt.state.log.iter().position(|x| x == "s1").unwrap();
    let s2 = rt.state.log.iter().position(|x| x == "s2").unwrap();
    assert_eq!(s2, s1 + 1);
}

#[test]
fn tx_popup_menu_erased_delivers_pick_dismiss_unsupported_and_cast_skip_once() {
    #[derive(Default)]
    struct S {
        picks: Vec<Option<String>>,
        calls: usize,
    }
    struct DroppedStage;

    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("anchor").size(80.0, 30.0)
    }
    fn sample_menu() -> PopupMenu {
        PopupMenu::new()
            .item(PopupItem::new("copy", "Copy"))
            .item(PopupItem::new("paste", "Paste"))
    }

    // Take-once Tx::clone() cell semantics.
    let mut tx = Tx::default();
    tx.popup_menu_erased(sample_menu(), "anchor", |_, _, _| {});
    let cloned = tx.clone();
    assert!(cloned.cold().unwrap().popups[0].take().is_some());
    assert!(tx.cold().unwrap().popups[0].take().is_none());

    let mut rt = Runtime::new(S::default(), view, (160.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Pick.
    rt.update(|_, tx| {
        tx.popup_menu_erased(sample_menu(), "anchor", |st, picked, _| {
            let s = st.downcast::<S>();
            s.calls += 1;
            s.picks.push(picked.map(str::to_owned));
        });
    });
    rt.open_popup_headless();
    rt.resolve_popup(Some("copy")).unwrap();
    assert_eq!(rt.resolve_popup(None), Err(PopupMenuError::NotOpen));

    // 2. Dismiss.
    rt.update(|_, tx| {
        tx.popup_menu_erased(sample_menu(), "anchor", |st, picked, _| {
            let s = st.downcast::<S>();
            s.calls += 1;
            s.picks.push(picked.map(str::to_owned));
        });
    });
    rt.open_popup_headless();
    rt.resolve_popup(None).unwrap();

    // 3. Cannot open / unsupported anchor answers None once.
    rt.update(|_, tx| {
        tx.popup_menu_erased(sample_menu(), "missing-anchor", |st, picked, _| {
            let s = st.downcast::<S>();
            s.calls += 1;
            s.picks.push(picked.map(str::to_owned));
        });
    });
    rt.open_popup_headless();
    assert!(rt.popup_menu().is_none());

    // 4. Dropped stage cast skips cleanly without panicking.
    let skipped = Rc::new(RefCell::new(0usize));
    let skipped_cb = Rc::clone(&skipped);
    rt.update(move |_, tx| {
        tx.popup_menu_erased(sample_menu(), "anchor", move |st, _, _| {
            if st.cast::<DroppedStage>().is_none() {
                *skipped_cb.borrow_mut() += 1;
            }
        });
    });
    rt.open_popup_headless();
    rt.resolve_popup(Some("paste")).unwrap();

    assert_eq!(rt.state.calls, 3);
    assert_eq!(rt.state.picks, [Some("copy".to_owned()), None, None]);
    assert_eq!(*skipped.borrow(), 1);
}

#[test]
fn tx_geometry_elements_and_after_presented_erased_completions() {
    #[derive(Default)]
    struct S {
        layout: Option<Option<[f32; 4]>>,
        presented: Option<Option<([f32; 4], f32)>>,
        elements_count: Option<usize>,
        batch: Option<HighlightLayoutBatch>,
    }
    struct OtherState;

    fn view(_: &S, _: &mut Cx<S>) -> El {
        let body = col().w_full().children((0..6).map(|i| {
            text(format!("row {i} match"))
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .h(20.0)
                .text_highlight(TextHighlight::new(6..11, Color::WHITE).key(format!("m-{i}")))
        }));
        col().size(160.0, 60.0)
            .child(
                col().key("scroll")
                    .size(160.0, 60.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(body),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (160.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let wrong_casts = Rc::new(RefCell::new(0usize));
    let wc1 = Rc::clone(&wrong_casts);
    let wc2 = Rc::clone(&wrong_casts);
    let wc3 = Rc::clone(&wrong_casts);
    let wc4 = Rc::clone(&wrong_casts);

    rt.update(move |_, tx| {
        tx.read_layout_erased("scroll", |st, rect, _| st.downcast::<S>().layout = Some(rect));
        tx.read_presented_erased("scroll", |st, drawn, _| st.downcast::<S>().presented = Some(drawn));
        tx.read_elements_erased(|st, els, _| st.downcast::<S>().elements_count = Some(els.len()));
        tx.read_highlights_after_layout_with_erased(
            HighlightLayoutQuery::new("scroll", ["m-0", "m-2", "missing"]),
            |st, batch, tx| {
                st.downcast::<S>().batch = Some(batch);
                tx.live_only();
            },
        );
        // Verify cast::<OtherState>() skips cleanly.
        tx.read_layout_erased("scroll", move |st, _, _| {
            if st.cast::<OtherState>().is_none() { *wc1.borrow_mut() += 1; }
        });
        tx.read_presented_erased("scroll", move |st, _, _| {
            if st.cast::<OtherState>().is_none() { *wc2.borrow_mut() += 1; }
        });
        tx.read_elements_erased(move |st, _, _| {
            if st.cast::<OtherState>().is_none() { *wc3.borrow_mut() += 1; }
        });
        tx.read_highlights_after_layout_with_erased(
            HighlightLayoutQuery::new("scroll", ["m-0"]),
            move |st, _, _| {
                if st.cast::<OtherState>().is_none() { *wc4.borrow_mut() += 1; }
            },
        );
    });
    rt.frame(0.0);

    assert_eq!(rt.state.layout, Some(Some([0.0, 0.0, 160.0, 60.0])));
    assert_eq!(rt.state.presented, Some(Some(([0.0, 0.0, 160.0, 60.0], 1.0))));
    assert!(rt.state.elements_count.unwrap_or(0) > 0);
    let batch = rt.state.batch.as_ref().expect("highlight batch delivered");
    assert!(batch.highlights[0].is_some());
    assert!(batch.highlights[1].is_some());
    assert!(batch.highlights[2].is_none());
    assert_eq!(*wrong_casts.borrow(), 4);

    // after_presented_erased: take-once across clones + marks frame work + delivers outcome via StateAccess.
    let seen = Rc::new(RefCell::new(Vec::new()));
    let seen_cb = Rc::clone(&seen);
    let mut tx = Tx::default();
    tx.after_presented_erased(move |st, outcome, _| {
        assert!(st.cast::<OtherState>().is_none());
        seen_cb.borrow_mut().push(outcome);
    });
    assert!(tx.frame_work());
    let cloned = tx.clone();
    let req = tx.take_cold(|cold| &mut cold.after_presented).pop().unwrap();
    let cb = req.take().expect("first take succeeds");
    assert!(cloned.cold().unwrap().after_presented[0].take().is_none());
    let mut s = S::default();
    let mut out_tx = Tx::default();
    cb(States::one(&mut s), PresentedOutcome::Presented(None), &mut out_tx);
    assert_eq!(*seen.borrow(), [PresentedOutcome::Presented(None)]);
}