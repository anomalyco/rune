//! Deterministic unit and headless `Runtime` tests for #3998:
//! - Single-`Rc` opaque handles: `InputPressHandler`, `LinkHandler`, `LinkSecondaryHandler`, and
//!   `LinkHoverHandler` (plus `El::on_input_press_handler` and `El::on_link*_handler`).
//! - Composable `El::chain_on_*_handler` setters for the `#3995` overwrite-only slots:
//!   `chain_on_pointer_move_local_handler`, `chain_on_physical_input_handler`,
//!   `chain_on_wheel_handler`, `chain_on_magnify_handler`, and `chain_on_a11y_action_handler`.

use std::any::TypeId;
use std::cell::RefCell;
use std::mem::size_of;
use std::rc::Rc;

use crate::states::States;
use crate::{
    A11yActionHandler, Cx, Drag, DragHandler, EditLens, El, Env, InputPress, InputPressHandler,
    Key, KeyEvent, Link, LinkFocusHandler, LinkHandler, LinkHoverHandler, LinkSecondaryHandler,
    MagnifyEvent, MagnifyHandler, Mods, Phase, PhysicalInput, PhysicalInputHandler,
    PhysicalKeyCode, PointerEvent, PointerHandler, PointerPress, Runtime, StateAccess, TextEdit,
    TextStyle, Tx, TxHandler, WheelEvent, WheelHandler, col, el, text, text_input,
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

fn sample_input_press() -> InputPress {
    let point = PointerPress { x: 24.0, y: 12.0 };
    let pointer = { let mut _v = PointerEvent::default(); _v.x = 14.0; _v.y = 6.0; _v.w = 120.0; _v.h = 24.0; _v.window_x = 24.0; _v.window_y = 12.0; _v };
    InputPress::new(point, pointer, Some(3), Some(3), Mods::default(), 1)
}

#[test]
fn extra_handles_sizes_reexports_clone_ptr_eq_and_debug() {
    assert_eq!(size_of::<El>(), 160);
    assert!(size_of::<Tx>() <= 400);

    let rc_size = size_of::<Rc<dyn Fn()>>();
    assert_eq!(size_of::<InputPressHandler>(), rc_size);
    assert_eq!(size_of::<LinkHandler>(), rc_size);
    assert_eq!(size_of::<LinkSecondaryHandler>(), rc_size);
    assert_eq!(size_of::<LinkHoverHandler>(), rc_size);
    assert_eq!(size_of::<LinkFocusHandler>(), rc_size);

    fn assert_same<A: 'static, B: 'static>() {
        assert_eq!(TypeId::of::<A>(), TypeId::of::<B>());
    }
    assert_same::<crate::el::InputPressHandler, InputPressHandler>();
    assert_same::<crate::el::LinkHandler, LinkHandler>();
    assert_same::<crate::el::LinkSecondaryHandler, LinkSecondaryHandler>();
    assert_same::<crate::el::LinkHoverHandler, LinkHoverHandler>();
    assert_same::<crate::el::LinkFocusHandler, LinkFocusHandler>();

    let ip = InputPressHandler::any(|_, _| false);
    let lk = LinkHandler::any(|_, _| {});
    let ls = LinkSecondaryHandler::any(|_, _, _| {});
    let lh = LinkHoverHandler::any(|_, _, _| {});
    let lf = LinkFocusHandler::any(|_, _, _| {});

    assert!(ip.ptr_eq(&ip.clone()));
    assert!(!ip.ptr_eq(&InputPressHandler::any(|_, _| false)));
    assert!(lk.ptr_eq(&lk.clone()));
    assert!(!lk.ptr_eq(&LinkHandler::any(|_, _| {})));
    assert!(ls.ptr_eq(&ls.clone()));
    assert!(!ls.ptr_eq(&LinkSecondaryHandler::any(|_, _, _| {})));
    assert!(lh.ptr_eq(&lh.clone()));
    assert!(!lh.ptr_eq(&LinkHoverHandler::any(|_, _, _| {})));
    assert!(lf.ptr_eq(&lf.clone()));
    assert!(!lf.ptr_eq(&LinkFocusHandler::any(|_, _, _| {})));

    assert!(format!("{ip:?}").contains("InputPressHandler"));
    assert!(format!("{lk:?}").contains("LinkHandler"));
    assert!(format!("{ls:?}").contains("LinkSecondaryHandler"));
    assert!(format!("{lh:?}").contains("LinkHoverHandler"));
    assert!(format!("{lf:?}").contains("LinkFocusHandler"));
}

#[test]
fn extra_handles_new_any_from_erased_and_call() {
    #[derive(Default)]
    struct App {
        log: Vec<String>,
    }

    let any_log: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let mut app = App::default();
    let mut tx = Tx::default();
    let press = sample_input_press();
    let pp = PointerPress { x: 10.0, y: 20.0 };
    let rect = [1.0, 2.0, 30.0, 14.0];

    let ip_new = InputPressHandler::new(|s: &mut App, p, _| {
        s.log.push(format!("ip:new:{:?}", p.offset()));
        true
    });
    let al = any_log.clone();
    let ip_any = InputPressHandler::any(move |p, _| {
        al.borrow_mut().push(format!("ip:any:{}", p.clicks()));
        false
    });
    let ip_erased = InputPressHandler::from_erased(|s, p, _| {
        s.downcast::<App>().log.push(format!("ip:erased:{:.0}", p.point().x));
        true
    });
    assert!(ip_new.call(StateAccess::new(States::one(&mut app)), &press, &mut tx));
    assert!(!ip_any.call(StateAccess::new(States::one(&mut app)), &press, &mut tx));
    assert!(ip_erased.call(StateAccess::new(States::one(&mut app)), &press, &mut tx));

    let lk_new = LinkHandler::new(|s: &mut App, id, _| s.log.push(format!("lk:new:{id}")));
    let al = any_log.clone();
    let lk_any = LinkHandler::any(move |id, _| al.borrow_mut().push(format!("lk:any:{id}")));
    let lk_erased = LinkHandler::from_erased(|s, id, _| {
        s.downcast::<App>().log.push(format!("lk:erased:{id}"));
    });
    lk_new.call(StateAccess::new(States::one(&mut app)), "u1", &mut tx);
    lk_any.call(StateAccess::new(States::one(&mut app)), "u2", &mut tx);
    lk_erased.call(StateAccess::new(States::one(&mut app)), "u3", &mut tx);

    let ls_new = LinkSecondaryHandler::new(|s: &mut App, id, p, _| {
        s.log.push(format!("ls:new:{id}:{:.0}", p.x));
    });
    let al = any_log.clone();
    let ls_any = LinkSecondaryHandler::any(move |id, p, _| {
        al.borrow_mut().push(format!("ls:any:{id}:{:.0}", p.y));
    });
    let ls_erased = LinkSecondaryHandler::from_erased(|s, id, p, _| {
        s.downcast::<App>().log.push(format!("ls:erased:{id}:{:.0}", p.x));
    });
    ls_new.call(StateAccess::new(States::one(&mut app)), "s1", pp, &mut tx);
    ls_any.call(StateAccess::new(States::one(&mut app)), "s2", pp, &mut tx);
    ls_erased.call(StateAccess::new(States::one(&mut app)), "s3", pp, &mut tx);

    let lh_new = LinkHoverHandler::new(|s: &mut App, id, r, _| {
        s.log.push(format!("lh:new:{id:?}:{}", r.is_some()));
    });
    let al = any_log.clone();
    let lh_any = LinkHoverHandler::any(move |id, r, _| {
        al.borrow_mut().push(format!("lh:any:{id:?}:{}", r.is_some()));
    });
    let lh_erased = LinkHoverHandler::from_erased(|s, id, r, _| {
        s.downcast::<App>().log.push(format!("lh:erased:{id:?}:{}", r.is_some()));
    });
    lh_new.call(StateAccess::new(States::one(&mut app)), Some("h1"), Some(rect), &mut tx);
    lh_any.call(StateAccess::new(States::one(&mut app)), None, None, &mut tx);
    lh_erased.call(StateAccess::new(States::one(&mut app)), Some("h2"), Some(rect), &mut tx);

    let lf_new = LinkFocusHandler::new(|s: &mut App, id, r, _| {
        s.log.push(format!("lf:new:{id:?}:{}", r.is_some()));
    });
    let al = any_log.clone();
    let lf_any = LinkFocusHandler::any(move |id, r, _| {
        al.borrow_mut().push(format!("lf:any:{id:?}:{}", r.is_some()));
    });
    let lf_erased = LinkFocusHandler::from_erased(|s, id, r, _| {
        s.downcast::<App>().log.push(format!("lf:erased:{id:?}:{}", r.is_some()));
    });
    lf_new.call(StateAccess::new(States::one(&mut app)), Some("f1"), Some(rect), &mut tx);
    lf_any.call(StateAccess::new(States::one(&mut app)), None, None, &mut tx);
    lf_erased.call(StateAccess::new(States::one(&mut app)), Some("f2"), Some(rect), &mut tx);

    assert_eq!(
        app.log,
        [
            "ip:new:Some(3)",
            "ip:erased:24",
            "lk:new:u1",
            "lk:erased:u3",
            "ls:new:s1:10",
            "ls:erased:s3:10",
            "lh:new:Some(\"h1\"):true",
            "lh:erased:Some(\"h2\"):true",
            "lf:new:Some(\"f1\"):true",
            "lf:erased:Some(\"f2\"):true",
        ]
    );
    assert_eq!(
        *any_log.borrow(),
        ["ip:any:1", "lk:any:u2", "ls:any:s2:20", "lh:any:None:false", "lf:any:None:false"]
    );
}

#[test]
fn extra_setters_and_empty_chains_move_single_rc_and_noop_on_non_targets() {
    let ip = InputPressHandler::any(|_, _| false);
    let lk = LinkHandler::any(|_, _| {});
    let ls = LinkSecondaryHandler::any(|_, _, _| {});
    let lh = LinkHoverHandler::any(|_, _, _| {});
    let lf = LinkFocusHandler::any(|_, _, _| {});
    // Non-capturing `*::any` closures share a cached TLS `Rc` (drained on idle `rest()`),
    // so measure retention relative to each handle's initial strong count.
    let ip_base = Rc::strong_count(&ip.0);
    let lk_base = Rc::strong_count(&lk.0);
    let ls_base = Rc::strong_count(&ls.0);
    let lh_base = Rc::strong_count(&lh.0);
    let lf_base = Rc::strong_count(&lf.0);

    // Plain `el()` is neither text nor input: all five setters are no-ops and do not retain the Rc.
    let mut plain = el()
        .on_input_press_handler(ip.clone())
        .on_link_handler(lk.clone())
        .on_link_secondary_handler(ls.clone())
        .on_link_hover_handler(lh.clone())
        .on_link_focus_handler(lf.clone());
    assert!(plain.text.is_none());
    assert!(plain.cold.get_mut_if_some().is_none());
    assert_eq!(Rc::strong_count(&ip.0), ip_base);
    assert_eq!(Rc::strong_count(&lk.0), lk_base);
    assert_eq!(Rc::strong_count(&ls.0), ls_base);
    assert_eq!(Rc::strong_count(&lh.0), lh_base);
    assert_eq!(Rc::strong_count(&lf.0), lf_base);

    // `text(...)` ignores `on_input_press_handler` and moves link handler Rcs directly.
    let t = text("hello")
        .on_input_press_handler(ip.clone())
        .on_link_handler(lk.clone())
        .on_link_secondary_handler(ls.clone())
        .on_link_hover_handler(lh.clone())
        .on_link_focus_handler(lf.clone());
    assert_eq!(Rc::strong_count(&ip.0), ip_base);
    let tc = &t.text.as_ref().expect("text spec").cold;
    assert!(Rc::ptr_eq(&tc.on_link.as_ref().expect("on_link").0, &lk.0));
    assert!(Rc::ptr_eq(&tc.on_link_secondary.as_ref().expect("on_link_secondary").0, &ls.0));
    assert!(Rc::ptr_eq(&tc.on_link_hover.as_ref().expect("on_link_hover").0, &lh.0));
    assert!(Rc::ptr_eq(&tc.on_link_focus.as_ref().expect("on_link_focus").0, &lf.0));

    // `text_input(...)` moves `InputPressHandler`'s Rc directly with zero extra allocation.
    let edit = TextEdit::new("abc");
    let field = text_input(&edit, TextStyle::new(14.0, 400.0)).on_input_press_handler(ip.clone());
    let inp = field.cold.input.as_deref().expect("input spec");
    assert!(Rc::ptr_eq(inp.on_input_press.as_ref().expect("on_input_press"), &ip.0));
    assert_eq!(Rc::strong_count(&ip.0), ip_base + 1);

    // Empty-slot `chain_on_*_handler` calls move the caller's Rc directly with zero allocation.
    let ptr = PointerHandler::any(|_, _| {});
    let phys = PhysicalInputHandler::any(|_, _| false);
    let wheel = WheelHandler::any(|_, _| false);
    let mag = MagnifyHandler::any(|_, _| false);
    let a11y = A11yActionHandler::any(|_, _, _| false);
    let node = el()
        .chain_on_pointer_move_local_handler(ptr.clone())
        .chain_on_physical_input_handler(phys.clone())
        .chain_on_wheel_handler(wheel.clone())
        .chain_on_magnify_handler(mag.clone())
        .chain_on_a11y_action_handler(a11y.clone());
    assert!(Rc::ptr_eq(node.handlers.on_pointer_move.as_ref().expect("pointer_move"), &ptr.0));
    assert!(Rc::ptr_eq(node.cold.focus.physical.as_ref().expect("physical"), &phys.0));
    let g = node.handlers.gestures.as_deref().expect("gestures");
    assert!(Rc::ptr_eq(g.wheel.as_ref().expect("wheel"), &wheel.0));
    assert!(Rc::ptr_eq(g.magnify.as_ref().expect("magnify"), &mag.0));
    assert!(Rc::ptr_eq(node.handlers.on_a11y_action.as_ref().expect("a11y"), &a11y.0));
}

#[test]
fn erased_input_press_and_link_handlers_run_end_to_end_in_runtime() {
    #[derive(Default)]
    struct S {
        edit: TextEdit,
        claim_press: bool,
        input_presses: Vec<Option<usize>>,
        links: Vec<String>,
        link_secondary: Vec<(String, PointerPress)>,
        link_hovers: Vec<Option<String>>,
    }

    // Non-generic builder proves no `<S>` parameter is needed.
    fn rich_panel(
        edit: &TextEdit,
        lens: EditLens,
        on_ip: InputPressHandler,
        on_link: LinkHandler,
        on_sec: LinkSecondaryHandler,
        on_hover: LinkHoverHandler,
    ) -> El {
        col()
            .size(300.0, 140.0)
            .child(
                text_input(edit, TextStyle::new(14.0, 400.0))
                    .key("editor")
                    .size(240.0, 32.0)
                    .on_edit_handler(lens)
                    .on_input_press_handler(on_ip),
            )
            .child(
                text("Open docs now")
                    .key("doc-text")
                    .size(240.0, 32.0)
                    .link(Link::new(5..9, "https://example.com/docs"))
                    .on_link_handler(on_link)
                    .on_link_secondary_handler(on_sec)
                    .on_link_hover_handler(on_hover),
            )
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        rich_panel(
            &s.edit,
            EditLens::new(|s: &mut S| &mut s.edit),
            InputPressHandler::new(|s: &mut S, p, _| {
                s.input_presses.push(p.offset());
                s.claim_press
            }),
            LinkHandler::new(|s: &mut S, id, _| s.links.push(id.to_owned())),
            LinkSecondaryHandler::new(|s: &mut S, id, p, _| {
                s.link_secondary.push((id.to_owned(), p));
            }),
            LinkHoverHandler::new(|s: &mut S, id, _, _| {
                s.link_hovers.push(id.map(str::to_owned));
            }),
        )
    }

    let mut rt = Runtime::new(
        S { edit: TextEdit::new("hello world"), claim_press: true, ..S::default() },
        view,
        (300.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. Claimed `on_input_press_handler` fires and prevents focus/caret change.
    let ed_rect = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("editor")).unwrap().rect;
    rt.pointer_down(ed_rect[0] + 20.0, ed_rect[1] + ed_rect[3] * 0.5);
    rt.pointer_up(ed_rect[0] + 20.0, ed_rect[1] + ed_rect[3] * 0.5);
    rt.frame(0.0);
    assert_eq!(rt.state.input_presses.len(), 1);
    assert!(!rt.state.edit.focused);

    // 2. Declined `on_input_press_handler` lets focus move to the editor.
    rt.state.claim_press = false;
    rt.pointer_down(ed_rect[0] + 20.0, ed_rect[1] + ed_rect[3] * 0.5);
    rt.pointer_up(ed_rect[0] + 20.0, ed_rect[1] + ed_rect[3] * 0.5);
    rt.frame(0.0);
    assert_eq!(rt.state.input_presses.len(), 2);
    assert!(rt.state.edit.focused);

    // 3. Link hover enter, primary click, secondary click, and hover leave.
    let (lx, ly) = rt.find("https://example.com/docs").expect("link hit point");
    rt.pointer_move(lx, ly);
    rt.frame(0.0);
    assert_eq!(rt.state.link_hovers, [Some("https://example.com/docs".to_owned())]);

    rt.pointer_down(lx, ly);
    rt.pointer_up(lx, ly);
    rt.frame(0.0);
    assert_eq!(rt.state.links, ["https://example.com/docs"]);

    rt.secondary_down(lx, ly);
    rt.secondary_up(lx, ly);
    rt.frame(0.0);
    assert_eq!(rt.state.link_secondary.len(), 1);
    assert_eq!(rt.state.link_secondary[0].0, "https://example.com/docs");

    rt.pointer_leave();
    rt.frame(0.0);
    assert_eq!(
        rt.state.link_hovers,
        [Some("https://example.com/docs".to_owned()), None]
    );
}

#[test]
fn chain_on_pointer_move_local_order_flag_meet_and_runtime() {
    fn apply(mode: u8, tx: &mut Tx) {
        match mode {
            0 => tx.live_only(),
            1 => tx.local_only(),
            _ => {}
        }
    }

    let ev = { let mut _v = PointerEvent::default(); _v.x = 5.0; _v.y = 8.0; _v.window_x = 15.0; _v.window_y = 18.0; _v };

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
        let log: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
        let l1 = log.clone();
        let l2 = log.clone();
        let node = el()
            .on_pointer_move_local_handler(PointerHandler::new(move |_: &mut (), _, tx| {
                l1.borrow_mut().push("first");
                apply(first, tx);
            }))
            .chain_on_pointer_move_local_handler(PointerHandler::from_erased(move |_, _, tx| {
                l2.borrow_mut().push("second");
                apply(second, tx);
            }));
        let f = node.handlers.on_pointer_move.as_ref().expect("chained pointer move");
        let mut s = ();
        let mut tx = Tx::default();
        f(States::one(&mut s), ev, &mut tx);
        assert_eq!(*log.borrow(), ["first", "second"]);
        assert_eq!((tx.live_only, tx.local_only), (want_live, want_local));
    }

    // End-to-end headless Runtime dispatch across 3 chained layers.
    #[derive(Default)]
    struct App {
        log: Vec<&'static str>,
    }
    fn view(_: &App, _: &mut Cx<App>) -> El {
        el().key("pad")
            .size(100.0, 60.0)
            .chain_on_pointer_move_local_handler(PointerHandler::new(|s: &mut App, _, _| {
                s.log.push("m1");
            }))
            .chain_on_pointer_move_local_handler(PointerHandler::new(|s: &mut App, _, _| {
                s.log.push("m2");
            }))
            .chain_on_pointer_move_local_handler(PointerHandler::new(|s: &mut App, _, _| {
                s.log.push("m3");
            }))
    }
    let mut rt = Runtime::new(App::default(), view, (100.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(40.0, 30.0);
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["m1", "m2", "m3"]);
}

#[test]
fn chain_on_bool_handlers_short_circuit_and_tx_took_semantics() {
    struct WrongState;

    // PhysicalInputHandler: checked-cast decline on WrongState falls through to next handler;
    // speculative live_only/local_only on declined prev is cleared; clean decline preserves next's live_only.
    let log: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
    let l1 = log.clone();
    let l2 = log.clone();
    let phys_node = el()
        .on_physical_input_handler(PhysicalInputHandler::new(|_: &mut WrongState, _, _| true))
        .chain_on_physical_input_handler(PhysicalInputHandler::new(move |_: &mut (), _, tx| {
            l1.borrow_mut().push("p1");
            tx.live_only();
            tx.local_only();
            false
        }))
        .chain_on_physical_input_handler(PhysicalInputHandler::new(move |_: &mut (), _, _| {
            l2.borrow_mut().push("p2");
            true
        }));
    let pf = phys_node.cold.focus.physical.as_ref().expect("physical");
    let mut s = ();
    let mut tx = Tx::default();
    assert!(pf(States::one(&mut s), &key_input(PhysicalKeyCode::KeyA), &mut tx));
    assert_eq!(*log.borrow(), ["p1", "p2"]);
    assert!((!tx.live_only && !tx.local_only), "declined prev flags must be cleared");

    // Clean decline in prev allows consuming next to keep live_only.
    let wheel_live = el()
        .on_wheel_handler(WheelHandler::any(|_, _| false))
        .chain_on_wheel_handler(WheelHandler::any(|_, tx| {
            tx.live_only();
            true
        }));
    let wf = wheel_live.handlers.gestures.as_deref().unwrap().wheel.as_ref().unwrap();
    let mut tx = Tx::default();
    assert!(wf(States::one(&mut s), WheelEvent::new(0.0, 10.0), &mut tx));
    assert!(tx.live_only);

    // Declining next also clears its own speculative flags via Tx::took.
    let wheel_none = el()
        .on_wheel_handler(WheelHandler::any(|_, _| false))
        .chain_on_wheel_handler(WheelHandler::any(|_, tx| {
            tx.live_only();
            tx.local_only();
            false
        }));
    let wf = wheel_none.handlers.gestures.as_deref().unwrap().wheel.as_ref().unwrap();
    let mut tx = Tx::default();
    assert!(!wf(States::one(&mut s), WheelEvent::new(0.0, 10.0), &mut tx));
    assert!(!tx.live_only && !tx.local_only);

    // Magnify & A11yAction short-circuit when prev returns true (preserving live_only),
    // and clear speculative flags when prev declines.
    let hit = Rc::new(RefCell::new(false));
    let h2 = hit.clone();
    let mag_short = el()
        .on_magnify_handler(MagnifyHandler::any(|_, tx| {
            tx.live_only();
            true
        }))
        .chain_on_magnify_handler(MagnifyHandler::any(move |_, _| {
            *h2.borrow_mut() = true;
            true
        }));
    let mf = mag_short.handlers.gestures.as_deref().unwrap().magnify.as_ref().unwrap();
    let mut tx = Tx::default();
    assert!(mf(States::one(&mut s), MagnifyEvent::new(0.2), &mut tx));
    assert!(!*hit.borrow());
    assert!(tx.live_only);

    let a11y_node = el()
        .on_a11y_action_handler(A11yActionHandler::any(|_, _, tx| {
            tx.live_only();
            false
        }))
        .chain_on_a11y_action_handler(A11yActionHandler::any(|_, _, _| true));
    let af = a11y_node.handlers.on_a11y_action.as_ref().unwrap();
    let mut tx = Tx::default();
    assert!(af(States::one(&mut s), "k", rune_a11y::Action::Click, &mut tx));
    assert!(!tx.live_only && !tx.local_only);
}

#[test]
fn chain_on_bool_handlers_runtime_dispatch() {
    #[derive(Default)]
    struct S {
        take_first: bool,
        log: Vec<&'static str>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().size(120.0, 80.0).child(
            el().key("target")
                .size(120.0, 80.0)
                .role("listbox")
                .label("Target")
                .focusable(true)
            .on_physical_input_handler(PhysicalInputHandler::new(|s: &mut S, _, _| {
                s.log.push("phys1");
                s.take_first
            }))
            .chain_on_physical_input_handler(PhysicalInputHandler::new(|s: &mut S, _, _| {
                s.log.push("phys2");
                true
            }))
            .on_wheel_handler(WheelHandler::new(|s: &mut S, _, _| {
                s.log.push("w1");
                s.take_first
            }))
            .chain_on_wheel_handler(WheelHandler::new(|s: &mut S, _, _| {
                s.log.push("w2");
                true
            }))
            .on_magnify_handler(MagnifyHandler::new(|s: &mut S, _, _| {
                s.log.push("mag1");
                s.take_first
            }))
            .chain_on_magnify_handler(MagnifyHandler::new(|s: &mut S, _, _| {
                s.log.push("mag2");
                true
            }))
            .on_a11y_action_handler(A11yActionHandler::new(|s: &mut S, _, _, _| {
                s.log.push("a1");
                s.take_first
            }))
            .chain_on_a11y_action_handler(A11yActionHandler::new(|s: &mut S, _, _, _| {
                s.log.push("a2");
                true
            }))
            .child(
                el().key("item")
                    .size(100.0, 30.0)
                    .role("option")
                    .label("One")
                    .child(text("One")),
            ),
        )
    }

    let mut rt = Runtime::new(S::default(), view, (120.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("target", false));
    rt.frame(0.0);

    // First declines -> second runs for all 4 slots.
    rt.physical_key_input(
        key_input(PhysicalKeyCode::KeyA),
        KeyEvent::from(Key::Text("a".into())),
        Some('a'),
    );
    rt.wheel_event(WheelEvent::new(0.0, 12.0).at(40.0, 40.0));
    rt.magnify_event(MagnifyEvent::new(0.1).at(40.0, 40.0));
    assert!(rt.accessibility_action("item", rune_a11y::Action::Click, None));
    rt.frame(0.0);
    assert_eq!(
        rt.state.log,
        ["phys1", "phys2", "w1", "w2", "mag1", "mag2", "a1", "a2"]
    );

    // First consumes -> second is short-circuited for all 4 slots.
    rt.state.log.clear();
    rt.state.take_first = true;
    rt.physical_key_input(
        key_input(PhysicalKeyCode::KeyA),
        KeyEvent::from(Key::Text("a".into())),
        Some('a'),
    );
    rt.wheel_event(WheelEvent::new(0.0, 12.0).at(40.0, 40.0));
    rt.magnify_event(MagnifyEvent::new(0.1).at(40.0, 40.0));
    assert!(rt.accessibility_action("item", rune_a11y::Action::Click, None));
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["phys1", "w1", "mag1", "a1"]);
}

#[test]
fn chain_on_hover_and_drag_zero_alloc_order_reborrow_and_flag_meet() {
    fn apply(mode: u8, tx: &mut Tx) {
        match mode {
            0 => tx.live_only(),
            1 => tx.local_only(),
            _ => {}
        }
    }

    let hover_h = TxHandler::any(|_| {});
    let drag_h = DragHandler::any(|_, _| {});
    let empty = el()
        .chain_on_hover_handler(hover_h.clone())
        .chain_on_drag_handler(drag_h.clone());
    assert!(Rc::ptr_eq(
        empty.handlers.on_hover.as_ref().expect("hover"),
        &hover_h.0
    ));
    assert!(Rc::ptr_eq(
        empty.handlers.on_drag.as_ref().expect("drag"),
        &drag_h.0
    ));
    #[cfg(debug_assertions)]
    {
        assert!(empty.handlers.sites.hover.is_some());
        let first = el().on_hover_handler(hover_h);
        let first_site = first.handlers.sites.hover.expect("first hover site");
        let chained = first.chain_on_hover_handler(TxHandler::any(|_| {}));
        assert_eq!(chained.handlers.sites.hover, Some(first_site));
    }

    let mut drag = Drag {
        phase: Phase::Move,
        x: 12.0,
        y: 4.0,
        w: 100.0,
        h: 20.0,
        start_x: 0.0,
        start_y: 4.0,
        dx: 12.0,
        dy: 0.0,
        data: 0.0,
        data_xy: [0.0; 2],
        data_rect: [0.0; 4],
        clicks: 1,
        cancelled: false,
        escaped: false,
        rtl: false,
        touch: false,
        window: [12.0, 4.0],
        screen: None,
        edge: None,
        press_mods: Mods::default(),
        velocity: [0.0; 2],
        time: 0.0,
        frame_id: 0,
        telemetry: Default::default(),
    };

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
        let log: Rc<RefCell<Vec<&'static str>>> = Rc::default();
        let (h1, h2, d1, d2) = (
            Rc::clone(&log),
            Rc::clone(&log),
            Rc::clone(&log),
            Rc::clone(&log),
        );
        let node = el()
            .on_hover_handler(TxHandler::new(move |_: &mut (), tx| {
                h1.borrow_mut().push("h1");
                apply(first, tx);
            }))
            .chain_on_hover_handler(TxHandler::from_erased(move |_, tx| {
                h2.borrow_mut().push("h2");
                apply(second, tx);
            }))
            .on_drag_handler(DragHandler::new(move |_: &mut (), _, tx| {
                d1.borrow_mut().push("d1");
                apply(first, tx);
            }))
            .chain_on_drag_handler(DragHandler::from_erased(move |_, _, tx| {
                d2.borrow_mut().push("d2");
                apply(second, tx);
            }));

        let (mut s, mut tx) = ((), Tx::default());
        (node.handlers.on_hover.as_ref().expect("chained hover"))(States::one(&mut s), &mut tx);
        assert_eq!((tx.live_only, tx.local_only), (want_live, want_local));

        let mut tx = Tx::default();
        (node.handlers.on_drag.as_ref().expect("chained drag"))(
            States::one(&mut s),
            &mut drag,
            &mut tx,
        );
        assert_eq!((tx.live_only, tx.local_only), (want_live, want_local));
        assert_eq!(*log.borrow(), ["h1", "h2", "d1", "d2"]);
    }

    #[derive(Default)]
    struct StateA {
        order: Vec<&'static str>,
    }
    #[derive(Default)]
    struct StateB {
        order: Vec<&'static str>,
    }
    let shared: Rc<RefCell<Vec<&'static str>>> = Rc::default();
    let (s1, s2, s3, s4) = (
        Rc::clone(&shared),
        Rc::clone(&shared),
        Rc::clone(&shared),
        Rc::clone(&shared),
    );
    let node = el()
        .on_hover_handler(TxHandler::new(move |a: &mut StateA, _| {
            a.order.push("ha");
            s1.borrow_mut().push("ha");
        }))
        .chain_on_hover_handler(TxHandler::new(move |b: &mut StateB, _| {
            b.order.push("hb");
            s2.borrow_mut().push("hb");
        }))
        .on_drag_handler(DragHandler::new(move |a: &mut StateA, d, _| {
            d.data = 42.0;
            a.order.push("da");
            s3.borrow_mut().push("da");
        }))
        .chain_on_drag_handler(DragHandler::new(move |b: &mut StateB, d, _| {
            assert_eq!(d.data, 42.0);
            d.data = 99.0;
            b.order.push("db");
            s4.borrow_mut().push("db");
        }));

    let (mut a, mut b, mut tx) = (StateA::default(), StateB::default(), Tx::default());
    (node.handlers.on_hover.as_ref().expect("hover"))(States::two(&mut a, &mut b), &mut tx);
    (node.handlers.on_drag.as_ref().expect("drag"))(
        States::two(&mut a, &mut b),
        &mut drag,
        &mut tx,
    );
    assert_eq!(drag.data, 99.0);
    assert_eq!(*shared.borrow(), ["ha", "hb", "da", "db"]);
    assert_eq!(a.order, ["ha", "da"]);
    assert_eq!(b.order, ["hb", "db"]);
}
