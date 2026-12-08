//! Deterministic unit and headless `Runtime` tests for `StateAccess`, signature-named single-`Rc`
//! handler handles (`TxHandler`, `BoolHandler`, `KeyHandler`, `DragHandler`, `LayoutHandler`,
//! `StepHandler`, `ValueHandler`, `EditLens`), and `El::*_handler` / `El::chain_on_*_handler`.

use std::cell::RefCell;
use std::mem::size_of;
use std::rc::Rc;

use crate::states::States;
use crate::{
    BoolHandler, Cx, Drag, DragHandler, EditLens, El, Env, Key, KeyEvent, KeyHandler,
    LayoutHandler, Mods, Phase, Runtime, StateAccess, StepHandler, SwipeEdge, TextEdit, TextStyle,
    Tx, TxHandler, ValueHandler, accesskit, col, el, text, text_input,
};

fn element_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> crate::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
}

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let r = element_by_key(rt, key).rect;
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

fn send_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

fn dummy_drag(phase: Phase, x: f32) -> Drag {
    Drag {
        phase,
        x,
        y: 0.0,
        w: 100.0,
        h: 20.0,
        start_x: 0.0,
        start_y: 0.0,
        dx: x,
        dy: 0.0,
        data: 0.0,
        data_xy: [0.0; 2],
        data_rect: [0.0; 4],
        clicks: 1,
        cancelled: false,
        escaped: false,
        rtl: false,
        touch: false,
        window: [x, 0.0],
        screen: None,
        edge: None,
        press_mods: Mods::default(),
        velocity: [0.0; 2],
        time: 0.0,
        telemetry: Default::default(),
    }
}

#[test]
fn sizes_and_reexports_are_compact_and_unchanged() {
    assert_eq!(size_of::<El>(), 192);
    assert!(size_of::<Tx>() <= 400);

    // Every handle is a single fat-pointer `Rc<dyn Fn(...)>` with zero extra fields.
    let rc_size = size_of::<Rc<dyn Fn()>>();
    assert_eq!(size_of::<TxHandler>(), rc_size);
    assert_eq!(size_of::<BoolHandler>(), rc_size);
    assert_eq!(size_of::<KeyHandler>(), rc_size);
    assert_eq!(size_of::<DragHandler>(), rc_size);
    assert_eq!(size_of::<LayoutHandler>(), rc_size);
    assert_eq!(size_of::<StepHandler>(), rc_size);
    assert_eq!(size_of::<ValueHandler>(), rc_size);
    assert_eq!(size_of::<EditLens>(), rc_size);

    // Both `rune::*` and `rune::el::*` expose the same types.
    fn assert_same<A: 'static, B: 'static>() {
        assert_eq!(std::any::TypeId::of::<A>(), std::any::TypeId::of::<B>());
    }
    fn same_access<'a>(a: crate::el::StateAccess<'a>) -> StateAccess<'a> {
        a
    }
    let mut dummy = ();
    assert!(same_access(StateAccess::new(States::one(&mut dummy))).cast::<()>().is_some());
    assert_same::<crate::el::TxHandler, TxHandler>();
    assert_same::<crate::el::BoolHandler, BoolHandler>();
    assert_same::<crate::el::KeyHandler, KeyHandler>();
    assert_same::<crate::el::DragHandler, DragHandler>();
    assert_same::<crate::el::LayoutHandler, LayoutHandler>();
    assert_same::<crate::el::StepHandler, StepHandler>();
    assert_same::<crate::el::ValueHandler, ValueHandler>();
    assert_same::<crate::el::EditLens, EditLens>();
}

#[test]
fn state_access_cast_downcast_reborrow_and_debug() {
    struct App {
        value: i32,
    }
    struct Stage {
        tag: &'static str,
    }
    struct Unrelated;

    let mut app = App { value: 1 };
    let mut stage = Stage { tag: "init" };

    // Single-slot cast succeeds for `App` and returns `None` for mismatches.
    let access = StateAccess::new(States::one(&mut app));
    assert!(format!("{access:?}").contains("StateAccess"));
    assert!(access.cast::<Unrelated>().is_none());

    let mut access = StateAccess::new(States::two(&mut app, &mut stage));
    assert!(access.reborrow().cast::<Unrelated>().is_none());
    access.reborrow().downcast::<App>().value += 9;
    access.reborrow().downcast::<Stage>().tag = "updated";
    assert_eq!(access.cast::<Stage>().map(|s| s.tag), Some("updated"));

    assert_eq!(app.value, 10);
    assert_eq!(stage.tag, "updated");
}

#[test]
#[should_panic(expected = "handler registered for a different state type than the app's")]
fn state_access_downcast_panics_on_type_mismatch() {
    struct App;
    struct Other;
    let mut app = App;
    let access = StateAccess::new(States::one(&mut app));
    let _other: &mut Other = access.downcast::<Other>();
}

#[test]
fn single_rc_pointer_identity_across_clone_install_and_empty_chain() {
    let tx_h = TxHandler::any(|_| {});
    let tx_h2 = tx_h.clone();
    assert!(tx_h.ptr_eq(&tx_h2));
    assert!(!tx_h.ptr_eq(&TxHandler::any(|_| {})));

    let bool_h = BoolHandler::any(|_, _| {});
    let key_h = KeyHandler::any(|_, _| false);
    let drag_h = DragHandler::any(|_, _| {});
    let layout_h = LayoutHandler::any(|_, _| {});
    let step_h = StepHandler::any(|_, _| {});
    let value_h = ValueHandler::any(|_, _| {});
    let lens_h = EditLens::new(|s: &mut TextEdit| s);

    // Direct `on_*_handler` installation reuses the exact inner `Rc` with zero double-wrapping.
    let node = el()
        .on_press_handler(tx_h.clone())
        .on_double_press_handler(tx_h.clone())
        .on_middle_press_handler(tx_h.clone())
        .on_hover_handler(tx_h.clone())
        .on_drag_start_handler(tx_h.clone())
        .on_escape_handler(tx_h.clone())
        .on_mount_handler(tx_h.clone())
        .on_growth_settled_handler(tx_h.clone())
        .on_focus_lost_handler(tx_h.clone())
        .modal_handler(true, tx_h.clone())
        .a11y_action_handler("open", "Open", tx_h.clone())
        .on_focus_change_handler(bool_h.clone())
        .on_focus_within_change_handler(bool_h.clone())
        .on_hover_change_handler(bool_h.clone())
        .on_visible_handler(bool_h.clone())
        .on_window_focus_handler(bool_h.clone())
        .on_step_limit_handler(bool_h.clone())
        .on_spellcheck_handler(true, bool_h.clone())
        .on_key_handler(key_h.clone())
        .on_key_preview_handler(key_h.clone())
        .on_key_up_handler(key_h.clone())
        .key_layer_handler(key_h.clone())
        .key_layer_up_handler(key_h.clone())
        .on_drag_handler(drag_h.clone())
        .on_edge_drag_handler(SwipeEdge::Left, 16.0, drag_h.clone())
        .on_layout_handler(layout_h.clone())
        .on_drawn_layout_handler(layout_h.clone())
        .on_step_handler(step_h.clone())
        .on_set_value_handler(value_h.clone());

    let h = node.handlers.get().expect("handlers allocated");
    assert!(Rc::ptr_eq(h.on_press.as_ref().unwrap(), &tx_h.0));
    assert!(Rc::ptr_eq(h.on_double_press.as_ref().unwrap(), &tx_h.0));
    assert!(Rc::ptr_eq(h.on_middle_press.as_ref().unwrap(), &tx_h.0));
    assert!(Rc::ptr_eq(h.on_hover.as_ref().unwrap(), &tx_h.0));
    assert!(Rc::ptr_eq(h.on_drag_start.as_ref().unwrap(), &tx_h.0));
    assert!(Rc::ptr_eq(h.on_escape.as_ref().unwrap(), &tx_h.0));
    assert!(Rc::ptr_eq(h.on_mount.as_ref().unwrap(), &tx_h.0));
    assert!(Rc::ptr_eq(h.on_growth_settled.as_ref().unwrap(), &tx_h.0));
    assert!(Rc::ptr_eq(node.cold.focus.focus_lost.as_ref().unwrap(), &tx_h.0));
    assert!(Rc::ptr_eq(h.modal.as_ref().unwrap().dismiss.as_ref().unwrap(), &tx_h.0));
    assert!(Rc::ptr_eq(&h.custom_a11y_actions.as_ref().unwrap()[0].handler, &tx_h.0));

    assert!(Rc::ptr_eq(h.on_focus_change.as_ref().unwrap(), &bool_h.0));
    assert!(Rc::ptr_eq(h.on_focus_within_change.as_ref().unwrap(), &bool_h.0));
    assert!(Rc::ptr_eq(h.on_hover_change.as_ref().unwrap(), &bool_h.0));
    assert!(Rc::ptr_eq(h.on_visible.as_ref().unwrap(), &bool_h.0));
    assert!(Rc::ptr_eq(h.on_window_focus.as_ref().unwrap(), &bool_h.0));
    assert!(Rc::ptr_eq(node.cold.focus.step_limit.as_ref().unwrap(), &bool_h.0));
    let (spell_on, spell_fn) = h.on_spellcheck.as_ref().unwrap();
    assert!(*spell_on);
    assert!(Rc::ptr_eq(spell_fn, &bool_h.0));

    assert!(Rc::ptr_eq(node.cold.focus.key.as_ref().unwrap(), &key_h.0));
    assert!(Rc::ptr_eq(node.cold.focus.key_preview.as_ref().unwrap(), &key_h.0));
    assert!(Rc::ptr_eq(node.cold.focus.key_up.as_ref().unwrap(), &key_h.0));
    assert!(Rc::ptr_eq(h.key_layer.as_ref().unwrap(), &key_h.0));
    assert!(Rc::ptr_eq(h.key_layer_up.as_ref().unwrap(), &key_h.0));

    assert!(Rc::ptr_eq(h.on_drag.as_ref().unwrap(), &drag_h.0));
    let (edge_w, edge_fn) = h.edge_drags.as_ref().unwrap().get(SwipeEdge::Left).unwrap();
    assert_eq!(*edge_w, 16.0);
    assert!(Rc::ptr_eq(edge_fn, &drag_h.0));

    assert!(Rc::ptr_eq(h.on_layout.as_ref().unwrap(), &layout_h.0));
    assert!(Rc::ptr_eq(h.on_drawn_layout.as_ref().unwrap(), &layout_h.0));
    assert!(Rc::ptr_eq(node.cold.focus.step.as_ref().unwrap(), &step_h.0));
    assert!(Rc::ptr_eq(node.cold.focus.set_value.as_ref().unwrap(), &value_h.0));

    // Text-input slots reuse exact `Rc` pointers too.
    let edit = TextEdit::new("hi");
    let field = text_input(&edit, TextStyle::new(14.0, 400.0))
        .on_edit_handler(lens_h.clone())
        .on_submit_handler(tx_h.clone())
        .on_input_change_handler(tx_h.clone())
        .on_input_selection_handler(tx_h.clone())
        .on_input_key_handler(key_h.clone());
    let inp = field.cold.input.as_deref().expect("input spec");
    assert!(Rc::ptr_eq(inp.access.as_ref().unwrap(), &lens_h.0));
    assert!(Rc::ptr_eq(inp.submit.as_ref().unwrap(), &tx_h.0));
    assert!(Rc::ptr_eq(inp.change.as_ref().unwrap(), &tx_h.0));
    assert!(Rc::ptr_eq(inp.selection_change.as_ref().unwrap(), &tx_h.0));
    assert!(Rc::ptr_eq(inp.key.as_ref().unwrap(), &key_h.0));

    // Empty-slot `chain_on_*_handler` moves the exact `Rc` straight in with zero extra wrapping.
    let empty_chained = el()
        .chain_on_press_handler(tx_h.clone())
        .chain_on_focus_change_handler(bool_h.clone())
        .chain_on_focus_within_change_handler(bool_h.clone())
        .chain_on_layout_handler(layout_h.clone())
        .chain_on_drawn_layout_handler(layout_h.clone())
        .chain_on_key_handler(key_h.clone())
        .chain_on_key_preview_handler(key_h.clone());
    let ch = empty_chained.handlers.get().expect("handlers allocated");
    assert!(Rc::ptr_eq(ch.on_press.as_ref().unwrap(), &tx_h.0));
    assert!(Rc::ptr_eq(ch.on_focus_change.as_ref().unwrap(), &bool_h.0));
    assert!(Rc::ptr_eq(ch.on_focus_within_change.as_ref().unwrap(), &bool_h.0));
    assert!(Rc::ptr_eq(ch.on_layout.as_ref().unwrap(), &layout_h.0));
    assert!(Rc::ptr_eq(ch.on_drawn_layout.as_ref().unwrap(), &layout_h.0));
    assert!(Rc::ptr_eq(empty_chained.cold.focus.key.as_ref().unwrap(), &key_h.0));
    assert!(Rc::ptr_eq(empty_chained.cold.focus.key_preview.as_ref().unwrap(), &key_h.0));
}

#[test]
fn all_constructors_call_and_debug_work_for_every_handle_type() {
    #[derive(Default)]
    struct S {
        log: Vec<String>,
        edit: TextEdit,
    }

    let mut s = S { log: Vec::new(), edit: TextEdit::new("base") };
    let mut tx = Tx::default();
    let ev = KeyEvent { key: Key::Enter, mods: Mods::default() };
    let mut drag = dummy_drag(Phase::Move, 12.0);
    let any_hits = Rc::new(RefCell::new(Vec::<&'static str>::new()));

    // TxHandler
    let t_new = TxHandler::new(|s: &mut S, _| s.log.push("tx:new".into()));
    let ah = any_hits.clone();
    let t_any = TxHandler::any(move |_| ah.borrow_mut().push("tx:any"));
    let t_erased = TxHandler::from_erased(|st, _| st.downcast::<S>().log.push("tx:erased".into()));
    assert!(format!("{t_new:?}").contains("TxHandler"));
    t_new.call(StateAccess::new(States::one(&mut s)), &mut tx);
    t_any.call(StateAccess::new(States::one(&mut s)), &mut tx);
    t_erased.call(StateAccess::new(States::one(&mut s)), &mut tx);

    // BoolHandler
    let b_new = BoolHandler::new(|s: &mut S, v, _| s.log.push(format!("bool:new:{v}")));
    let ah = any_hits.clone();
    let b_any = BoolHandler::any(move |v, _| ah.borrow_mut().push(if v { "bool:any:t" } else { "bool:any:f" }));
    let b_erased = BoolHandler::from_erased(|st, v, _| st.downcast::<S>().log.push(format!("bool:erased:{v}")));
    assert!(format!("{b_new:?}").contains("BoolHandler"));
    b_new.call(StateAccess::new(States::one(&mut s)), true, &mut tx);
    b_any.call(StateAccess::new(States::one(&mut s)), false, &mut tx);
    b_erased.call(StateAccess::new(States::one(&mut s)), true, &mut tx);

    // KeyHandler
    let k_new = KeyHandler::new(|s: &mut S, _, _| { s.log.push("key:new".into()); true });
    let ah = any_hits.clone();
    let k_any = KeyHandler::any(move |_, _| { ah.borrow_mut().push("key:any"); false });
    let k_erased = KeyHandler::from_erased(|st, _, _| { st.downcast::<S>().log.push("key:erased".into()); true });
    assert!(format!("{k_new:?}").contains("KeyHandler"));
    assert!(k_new.call(StateAccess::new(States::one(&mut s)), &ev, &mut tx));
    assert!(!k_any.call(StateAccess::new(States::one(&mut s)), &ev, &mut tx));
    assert!(k_erased.call(StateAccess::new(States::one(&mut s)), &ev, &mut tx));

    // DragHandler
    let d_new = DragHandler::new(|s: &mut S, d, _| s.log.push(format!("drag:new:{}", d.x as i32)));
    let ah = any_hits.clone();
    let d_any = DragHandler::any(move |_, _| ah.borrow_mut().push("drag:any"));
    let d_erased = DragHandler::from_erased(|st, d, _| st.downcast::<S>().log.push(format!("drag:erased:{}", d.x as i32)));
    assert!(format!("{d_new:?}").contains("DragHandler"));
    d_new.call(StateAccess::new(States::one(&mut s)), &mut drag, &mut tx);
    d_any.call(StateAccess::new(States::one(&mut s)), &mut drag, &mut tx);
    d_erased.call(StateAccess::new(States::one(&mut s)), &mut drag, &mut tx);

    // LayoutHandler
    let l_new = LayoutHandler::new(|s: &mut S, r, _| s.log.push(format!("layout:new:{}", r[2] as i32)));
    let ah = any_hits.clone();
    let l_any = LayoutHandler::any(move |_, _| ah.borrow_mut().push("layout:any"));
    let l_erased = LayoutHandler::from_erased(|st, r, _| st.downcast::<S>().log.push(format!("layout:erased:{}", r[3] as i32)));
    assert!(format!("{l_new:?}").contains("LayoutHandler"));
    l_new.call(StateAccess::new(States::one(&mut s)), [0.0, 0.0, 80.0, 24.0], &mut tx);
    l_any.call(StateAccess::new(States::one(&mut s)), [0.0, 0.0, 80.0, 24.0], &mut tx);
    l_erased.call(StateAccess::new(States::one(&mut s)), [0.0, 0.0, 80.0, 24.0], &mut tx);

    // StepHandler
    let st_new = StepHandler::new(|s: &mut S, d, _| s.log.push(format!("step:new:{d}")));
    let ah = any_hits.clone();
    let st_any = StepHandler::any(move |_, _| ah.borrow_mut().push("step:any"));
    let st_erased = StepHandler::from_erased(|st, d, _| st.downcast::<S>().log.push(format!("step:erased:{d}")));
    assert!(format!("{st_new:?}").contains("StepHandler"));
    st_new.call(StateAccess::new(States::one(&mut s)), 1, &mut tx);
    st_any.call(StateAccess::new(States::one(&mut s)), -1, &mut tx);
    st_erased.call(StateAccess::new(States::one(&mut s)), 10, &mut tx);

    // ValueHandler
    let v_new = ValueHandler::new(|s: &mut S, v, _| s.log.push(format!("val:new:{}", v as i32)));
    let ah = any_hits.clone();
    let v_any = ValueHandler::any(move |_, _| ah.borrow_mut().push("val:any"));
    let v_erased = ValueHandler::from_erased(|st, v, _| st.downcast::<S>().log.push(format!("val:erased:{}", v as i32)));
    assert!(format!("{v_new:?}").contains("ValueHandler"));
    v_new.call(StateAccess::new(States::one(&mut s)), 42.0, &mut tx);
    v_any.call(StateAccess::new(States::one(&mut s)), 0.0, &mut tx);
    v_erased.call(StateAccess::new(States::one(&mut s)), 99.0, &mut tx);

    // EditLens (verifying lifetime tie on both `new` and `from_erased`)
    let e_new = EditLens::new(|s: &mut S| &mut s.edit);
    let e_erased = EditLens::from_erased(|st| &mut st.downcast::<S>().edit);
    assert!(format!("{e_new:?}").contains("EditLens"));
    assert!(e_new.ptr_eq(&e_new.clone()));
    e_new.call(StateAccess::new(States::one(&mut s))).insert("!");
    e_erased.call(StateAccess::new(States::one(&mut s))).insert("?");
    assert_eq!(s.edit.text, "base!?");

    assert_eq!(
        s.log,
        [
            "tx:new",
            "tx:erased",
            "bool:new:true",
            "bool:erased:true",
            "key:new",
            "key:erased",
            "drag:new:12",
            "drag:erased:12",
            "layout:new:80",
            "layout:erased:24",
            "step:new:1",
            "step:erased:10",
            "val:new:42",
            "val:erased:99",
        ]
    );
    assert_eq!(
        *any_hits.borrow(),
        ["tx:any", "bool:any:f", "key:any", "drag:any", "layout:any", "step:any", "val:any"]
    );
}

// Completely non-generic component helper (acceptance test 1 from #3892).
fn my_button(key: &str, label: &str, on_press: TxHandler) -> El {
    el().key(key)
        .label(label)
        .size(100.0, 36.0)
        .focusable(true)
        .on_press_handler(on_press)
        .child(text(label))
}

#[test]
fn non_generic_button_works_across_two_state_types_and_activation_paths() {
    #[derive(Default)]
    struct CounterA {
        count: usize,
    }
    #[derive(Default)]
    struct CounterB {
        events: Vec<&'static str>,
    }

    // Role promotes default `"group"` to `"button"`, while explicit roles and background press stay intact.
    assert_eq!(my_button("b", "Save", TxHandler::any(|_| {})).role_name(), "button");
    assert_eq!(el().role("menuitem").on_press_handler(TxHandler::any(|_| {})).role_name(), "menuitem");
    let bg = el().on_background_press_handler(TxHandler::any(|_| {}));
    assert_eq!(bg.role_name(), "group");
    assert!(!bg.cold.focus.enabled);

    let mut in_place = el();
    in_place.set_on_press_handler(TxHandler::any(|_| {}));
    assert_eq!(in_place.role_name(), "button");

    fn view_a(_: &CounterA, _: &mut Cx<CounterA>) -> El {
        col().size(200.0, 100.0).child(my_button(
            "go",
            "Go",
            TxHandler::new(|s: &mut CounterA, _| s.count += 1),
        ))
    }
    fn view_b(_: &CounterB, _: &mut Cx<CounterB>) -> El {
        col().size(200.0, 100.0).child(my_button(
            "go",
            "Go",
            TxHandler::new(|s: &mut CounterB, _| s.events.push("pressed")),
        ))
    }

    // State A: pointer click + keyboard Space + assistive-tech Click.
    let mut rt_a = Runtime::new(CounterA::default(), view_a, (200.0, 100.0), Env::new(true, 1.0));
    rt_a.frame(0.0);
    click_key(&mut rt_a, "go");
    assert_eq!(rt_a.state.count, 1);

    rt_a.update(|_, tx| tx.focus("go", true));
    rt_a.frame(0.0);
    send_key(&mut rt_a, Key::Text(" ".into()));
    assert_eq!(rt_a.state.count, 2);

    assert!(rt_a.accessibility_action("go", accesskit::Action::Click, None));
    rt_a.frame(1.0 / 60.0);
    assert_eq!(rt_a.state.count, 3);

    // State B: reuses the exact same non-generic `my_button`.
    let mut rt_b = Runtime::new(CounterB::default(), view_b, (200.0, 100.0), Env::new(true, 1.0));
    rt_b.frame(0.0);
    click_key(&mut rt_b, "go");
    assert_eq!(rt_b.state.events, ["pressed"]);
}

// Non-generic text field helper (acceptance test 2 from #3892).
fn my_text_field(
    key: &str,
    edit: &TextEdit,
    lens: EditLens,
    on_change: TxHandler,
    on_submit: TxHandler,
    on_key: KeyHandler,
) -> El {
    text_input(edit, TextStyle::new(14.0, 400.0))
        .key(key)
        .single_line()
        .size(180.0, 32.0)
        .on_edit_handler(lens)
        .on_input_change_handler(on_change)
        .on_submit_handler(on_submit)
        .on_input_key_handler(on_key)
}

#[test]
fn non_generic_text_field_supports_edit_lens_from_erased_change_key_and_submit() {
    #[derive(Default)]
    struct Form {
        draft: TextEdit,
        changes: usize,
        submitted: Vec<String>,
        blocked_x: usize,
    }

    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        let lens = EditLens::from_erased(|st| &mut st.downcast::<Form>().draft);
        let on_change = TxHandler::new(|s: &mut Form, _| s.changes += 1);
        let on_submit = TxHandler::new(|s: &mut Form, _| s.submitted.push(s.draft.text.clone()));
        let on_key = KeyHandler::new(|s: &mut Form, ev, _| {
            if matches!(&ev.key, Key::Text(t) if t == "x") {
                s.blocked_x += 1;
                return true;
            }
            false
        });
        col()
            .size(240.0, 80.0)
            .child(my_text_field("name", &s.draft, lens, on_change, on_submit, on_key))
    }

    // Installing input handlers on a plain `el()` is a safe no-op.
    let plain = el()
        .on_edit_handler(EditLens::new(|s: &mut Form| &mut s.draft))
        .on_submit_handler(TxHandler::any(|_| {}))
        .on_input_change_handler(TxHandler::any(|_| {}))
        .on_input_selection_handler(TxHandler::any(|_| {}))
        .on_input_key_handler(KeyHandler::any(|_, _| false));
    assert!(plain.cold.input.is_none());

    let mut rt = Runtime::new(Form::default(), view, (240.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("name", true));
    rt.frame(0.0);

    send_key(&mut rt, Key::Text("a".into()));
    send_key(&mut rt, Key::Text("x".into()));
    send_key(&mut rt, Key::Text("b".into()));
    send_key(&mut rt, Key::Enter);

    assert_eq!(rt.state.draft.text, "ab");
    assert_eq!(rt.state.changes, 2);
    assert_eq!(rt.state.blocked_x, 1);
    assert_eq!(rt.state.submitted, ["ab"]);
}

#[test]
fn non_generic_controls_fire_key_focus_drag_layout_step_and_value_handlers() {
    #[derive(Default)]
    struct App {
        mounted: usize,
        focus_log: Vec<bool>,
        within_log: Vec<bool>,
        hover_log: Vec<bool>,
        window_focus_log: Vec<bool>,
        key_hits: Vec<&'static str>,
        drag_phases: Vec<Phase>,
        layout_rects: Vec<[f32; 4]>,
        drawn_rects: Vec<[f32; 4]>,
        value: f64,
        changes: usize,
    }

    // Synthesized non-generic slider helper mirroring `rune-kit` without a `Typed<S>` trampoline.
    fn my_slider(
        key: &str,
        value: f64,
        lens: Rc<dyn for<'a> Fn(StateAccess<'a>) -> &'a mut f64>,
        on_change: TxHandler,
    ) -> El {
        let l_step = lens.clone();
        let c_step = on_change.clone();
        let step_h = StepHandler::from_erased(move |mut s, delta, tx| {
            let v = l_step(s.reborrow());
            *v = (*v + f64::from(delta) * 5.0).clamp(0.0, 100.0);
            c_step.call(s, tx);
        });

        let l_limit = lens.clone();
        let c_limit = on_change.clone();
        let limit_h = BoolHandler::from_erased(move |mut s, max, tx| {
            *l_limit(s.reborrow()) = if max { 100.0 } else { 0.0 };
            c_limit.call(s, tx);
        });

        let val_h = ValueHandler::from_erased(move |mut s, target, tx| {
            *lens(s.reborrow()) = target;
            on_change.call(s, tx);
        });

        el().key(key)
            .size(120.0, 24.0)
            .range_value(value, 0.0, 100.0)
            .on_step_handler(step_h)
            .on_step_limit_handler(limit_h)
            .on_set_value_handler(val_h)
    }

    // `on_step_handler` promotes default `"group"` to `"slider"` and respects `focusable(false)`.
    let slider_el = el().on_step_handler(StepHandler::any(|_, _| {}));
    assert_eq!(slider_el.role_name(), "slider");
    assert!(slider_el.cold.focus.enabled);
    let opted_out = el().focusable(false).on_step_handler(StepHandler::any(|_, _| {}));
    assert!(!opted_out.cold.focus.enabled);

    // `on_edge_drag_handler` clamps negative and non-finite widths to 0.0.
    let edge_el = el()
        .on_edge_drag_handler(SwipeEdge::Left, -5.0, DragHandler::any(|_, _| {}))
        .on_edge_drag_handler(SwipeEdge::Right, f32::NAN, DragHandler::any(|_, _| {}));
    let edges = edge_el.handlers.get().unwrap().edge_drags.as_ref().unwrap();
    assert_eq!(edges.get(SwipeEdge::Left).unwrap().0, 0.0);
    assert_eq!(edges.get(SwipeEdge::Right).unwrap().0, 0.0);

    fn f64_lens<F: for<'a> Fn(StateAccess<'a>) -> &'a mut f64 + 'static>(
        f: F,
    ) -> Rc<dyn for<'a> Fn(StateAccess<'a>) -> &'a mut f64> {
        Rc::new(f)
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let slider_lens = f64_lens(|st| &mut st.downcast::<App>().value);
        let on_change = TxHandler::new(|a: &mut App, _| a.changes += 1);
        col()
            .key("root")
            .size(300.0, 200.0)
            .on_window_focus_handler(BoolHandler::new(|a: &mut App, f, _| a.window_focus_log.push(f)))
            .on_mount_handler(TxHandler::new(|a: &mut App, _| a.mounted += 1))
            .on_focus_within_change_handler(BoolHandler::new(|a: &mut App, w, _| a.within_log.push(w)))
            .child(
                el().key("pad")
                    .size(100.0, 40.0)
                    .focusable(true)
                    .on_focus_change_handler(BoolHandler::new(|a: &mut App, f, _| a.focus_log.push(f)))
                    .on_hover_change_handler(BoolHandler::new(|a: &mut App, h, _| a.hover_log.push(h)))
                    .on_key_preview_handler(KeyHandler::new(|a: &mut App, ev, _| {
                        if matches!(&ev.key, Key::Text(t) if t == "p") {
                            a.key_hits.push("preview");
                            return true;
                        }
                        false
                    }))
                    .on_key_handler(KeyHandler::new(|a: &mut App, ev, _| {
                        if matches!(&ev.key, Key::Text(t) if t == "k") {
                            a.key_hits.push("key");
                            return true;
                        }
                        false
                    }))
                    .on_key_up_handler(KeyHandler::new(|a: &mut App, ev, _| {
                        if matches!(&ev.key, Key::Text(t) if t == "k") {
                            a.key_hits.push("up");
                            return true;
                        }
                        false
                    }))
                    .on_drag_handler(DragHandler::new(|a: &mut App, d, _| a.drag_phases.push(d.phase)))
                    .on_layout_handler(LayoutHandler::new(|a: &mut App, r, _| a.layout_rects.push(r)))
                    .on_drawn_layout_handler(LayoutHandler::new(|a: &mut App, r, _| a.drawn_rects.push(r))),
            )
            .child(my_slider("slider", s.value, slider_lens, on_change))
    }

    let mut rt = Runtime::new(App::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.mounted, 1);
    assert!(!rt.state.layout_rects.is_empty());
    assert!(!rt.state.drawn_rects.is_empty());

    // Hover + drag on `pad` (one frame per phase for deterministic delivery).
    rt.pointer_move(20.0, 20.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(20.0, 20.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(45.0, 20.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(45.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.hover_log, [true]);
    assert_eq!(rt.state.drag_phases, [Phase::Down, Phase::Move, Phase::Up]);

    // Focus, preview, key down/up.
    rt.update(|_, tx| tx.focus("pad", true));
    rt.frame(0.0);
    send_key(&mut rt, Key::Text("p".into()));
    send_key(&mut rt, Key::Text("k".into()));
    assert!(rt.key_up(KeyEvent { key: Key::Text("k".into()), mods: Mods::default() }));
    rt.frame(0.0);
    assert_eq!(rt.state.key_hits, ["preview", "key", "up"]);
    assert_eq!(rt.state.focus_log, [true]);
    assert_eq!(rt.state.within_log, [true]);

    // Slider synthesized handlers: step (+5), step limit (End -> 100, Home -> 0), SetValue (37.5).
    rt.update(|_, tx| tx.focus("slider", true));
    rt.frame(0.0);
    assert_eq!(rt.state.focus_log, [true, false]);
    assert_eq!(rt.state.within_log, [true]);
    send_key(&mut rt, Key::Right);
    assert_eq!(rt.state.value, 5.0);
    send_key(&mut rt, Key::End);
    assert_eq!(rt.state.value, 100.0);
    send_key(&mut rt, Key::Home);
    assert_eq!(rt.state.value, 0.0);
    assert!(rt.accessibility_action(
        "slider",
        accesskit::Action::SetValue,
        Some(accesskit::ActionData::NumericValue(37.5)),
    ));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.value, 37.5);
    assert_eq!(rt.state.changes, 4);

    // Blur clears focus-within; window deactivation notifies `on_window_focus_handler`.
    rt.update(|_, tx| tx.blur());
    rt.frame(0.0);
    assert_eq!(rt.state.within_log, [true, false]);
    rt.window_focus(false);
    rt.frame(0.0);
    assert_eq!(rt.state.window_focus_log, [false]);
}

#[test]
fn handler_chaining_interoperates_with_typed_chain_and_merges_tx_flags() {
    #[derive(Default)]
    struct S {
        log: Vec<&'static str>,
    }

    // Role promotion only on empty slot; chaining onto background press preserves `"group"`.
    assert_eq!(el().chain_on_press_handler(TxHandler::any(|_| {})).role_name(), "button");
    assert_eq!(
        el().on_background_press_handler(TxHandler::any(|_| {}))
            .chain_on_press_handler(TxHandler::any(|_| {}))
            .role_name(),
        "group"
    );

    // Interop: typed `on_press_tx` -> erased `chain_on_press_handler` -> typed `chain_on_press_tx`.
    let node = el()
        .on_press_tx(|s: &mut S, tx| {
            s.log.push("typed-1");
            tx.live_only();
        })
        .chain_on_press_handler(TxHandler::new(|s: &mut S, tx| {
            s.log.push("erased-2");
            tx.local_only();
        }))
        .chain_on_press_tx(|s: &mut S, tx| {
            s.log.push("typed-3");
            tx.live_only();
        });

    let mut s = S::default();
    let mut tx = Tx::default();
    (node.handlers.get().unwrap().on_press.as_ref().unwrap())(States::one(&mut s), &mut tx);
    assert_eq!(s.log, ["typed-1", "erased-2", "typed-3"]);
    // `live_only` meets with `local_only` -> `!live_only && local_only`.
    assert!(!tx.live_only);
    assert!(tx.local_only);

    // Bubble `chain_on_key_handler`: existing inner runs first; declined clears `live_only`.
    s.log.clear();
    let key_node = el()
        .on_key_handler(KeyHandler::new(|s: &mut S, _, tx| {
            s.log.push("inner");
            tx.live_only();
            false
        }))
        .chain_on_key_handler(KeyHandler::new(|s: &mut S, _, _| {
            s.log.push("outer");
            true
        }));
    let mut tx = Tx::default();
    let ev = KeyEvent { key: Key::Escape, mods: Mods::default() };
    assert!((key_node.cold.focus.key.as_ref().unwrap())(States::one(&mut s), &ev, &mut tx));
    assert_eq!(s.log, ["inner", "outer"]);
    assert!(!tx.live_only);

    // Capture `chain_on_key_preview_handler`: newly chained outer runs first; declined clears `live_only`.
    s.log.clear();
    let preview_node = el()
        .on_key_preview_handler(KeyHandler::new(|s: &mut S, _, _| {
            s.log.push("inner");
            true
        }))
        .chain_on_key_preview_handler(KeyHandler::new(|s: &mut S, _, tx| {
            s.log.push("outer");
            tx.live_only();
            false
        }));
    let mut tx = Tx::default();
    assert!((preview_node.cold.focus.key_preview.as_ref().unwrap())(
        States::one(&mut s),
        &ev,
        &mut tx
    ));
    assert_eq!(s.log, ["outer", "inner"]);
    assert!(!tx.live_only);

    // Focus/within/layout/drawn-layout `chain_on_*_handler` preserve registration order.
    s.log.clear();
    let void_node = el()
        .on_focus_change_handler(BoolHandler::new(|s: &mut S, _, _| s.log.push("f1")))
        .chain_on_focus_change_handler(BoolHandler::new(|s: &mut S, _, _| s.log.push("f2")))
        .on_focus_within_change_handler(BoolHandler::new(|s: &mut S, _, _| s.log.push("w1")))
        .chain_on_focus_within_change_handler(BoolHandler::new(|s: &mut S, _, _| s.log.push("w2")))
        .on_layout_handler(LayoutHandler::new(|s: &mut S, _, _| s.log.push("l1")))
        .chain_on_layout_handler(LayoutHandler::new(|s: &mut S, _, _| s.log.push("l2")))
        .on_drawn_layout_handler(LayoutHandler::new(|s: &mut S, _, _| s.log.push("d1")))
        .chain_on_drawn_layout_handler(LayoutHandler::new(|s: &mut S, _, _| s.log.push("d2")));
    let vh = void_node.handlers.get().unwrap();
    let mut tx = Tx::default();
    (vh.on_focus_change.as_ref().unwrap())(States::one(&mut s), true, &mut tx);
    (vh.on_focus_within_change.as_ref().unwrap())(States::one(&mut s), true, &mut tx);
    (vh.on_layout.as_ref().unwrap())(States::one(&mut s), [0.0; 4], &mut tx);
    (vh.on_drawn_layout.as_ref().unwrap())(States::one(&mut s), [0.0; 4], &mut tx);
    assert_eq!(s.log, ["f1", "f2", "w1", "w2", "l1", "l2", "d1", "d2"]);

    #[cfg(debug_assertions)]
    {
        assert!(vh.sites.layout.is_some());
        assert!(vh.sites.drawn_layout.is_some());
    }
}

#[test]
fn two_state_playground_dispatch_and_erased_reborrow_composition() {
    #[derive(Default)]
    struct ControlsState {
        ticks: usize,
    }
    #[derive(Default)]
    struct StageState {
        pressed: usize,
        edit: TextEdit,
    }

    // Acceptance test 3 from #3892: `TxHandler::new::<StageState>` resolves via `States::two`.
    let stage_press = TxHandler::new(|s: &mut StageState, _| s.pressed += 1);
    let controls_press = TxHandler::new(|c: &mut ControlsState, _| c.ticks += 1);
    let combined = TxHandler::from_erased({
        let sp = stage_press.clone();
        let cp = controls_press.clone();
        move |mut state, tx| {
            sp.call(state.reborrow(), tx);
            cp.call(state, tx);
        }
    });

    let chained = el()
        .on_press_handler(stage_press)
        .chain_on_press_handler(controls_press);
    let lens = EditLens::from_erased(|st| &mut st.downcast::<StageState>().edit);

    let mut app_controls = ControlsState::default();
    let mut stage = StageState { pressed: 0, edit: TextEdit::new("ok") };
    let mut tx = Tx::default();

    (chained.handlers.get().unwrap().on_press.as_ref().unwrap())(
        States::two(&mut app_controls, &mut stage),
        &mut tx,
    );
    combined.call(StateAccess::new(States::two(&mut app_controls, &mut stage)), &mut tx);
    lens.call(StateAccess::new(States::two(&mut app_controls, &mut stage))).insert("!");

    assert_eq!(stage.pressed, 2);
    assert_eq!(app_controls.ticks, 2);
    assert_eq!(stage.edit.text, "ok!");

    // Dropped stage simulation via `StateAccess::cast`: safely skips instead of panicking.
    let soft_focus_lost = TxHandler::from_erased(|st, _| {
        if let Some(stage) = st.cast::<StageState>() {
            stage.pressed += 100;
        }
    });
    let lost_el = el().on_focus_lost_handler(soft_focus_lost);
    (lost_el.cold.focus.focus_lost.as_ref().unwrap())(States::one(&mut app_controls), &mut tx);
    assert_eq!(stage.pressed, 2);
}

#[test]
fn a11y_action_handler_dedupes_by_id_and_ignores_empty_inputs() {
    let h1 = TxHandler::any(|_| {});
    let h2 = TxHandler::any(|_| {});
    let node = el()
        .a11y_action_handler("", "Label", h1.clone())
        .a11y_action_handler("id", "   ", h1.clone())
        .a11y_action_handler("open", "Open", h1)
        .a11y_action_handler("open", "Open item", h2.clone());
    let actions = node.handlers.get().unwrap().custom_a11y_actions.as_ref().unwrap();
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].id, "open");
    assert_eq!(actions[0].label, "Open item");
    assert!(Rc::ptr_eq(&actions[0].handler, &h2.0));
}

#[test]
fn tx_handler_try_new_matches_and_silently_skips_mismatched_state() {
    #[derive(Default)]
    struct App {
        hits: usize,
    }
    #[derive(Default)]
    struct Stage {
        hits: usize,
    }
    #[derive(Default)]
    struct Other {
        hits: usize,
    }

    assert_eq!(size_of::<El>(), 192);
    assert!(size_of::<Tx>() <= 400);
    assert_eq!(size_of::<TxHandler>(), size_of::<Rc<dyn Fn()>>());

    let side_effects = Rc::new(RefCell::new(0usize));
    let se = side_effects.clone();
    let app_h = TxHandler::try_new(move |s: &mut App, tx: &mut Tx| {
        s.hits += 1;
        *se.borrow_mut() += 1;
        tx.live_only();
    });
    let stage_h = TxHandler::try_new(|s: &mut Stage, _| s.hits += 1);

    let mut app = App::default();
    let mut stage = Stage::default();
    let mut other = Other::default();
    let mut tx = Tx::default();

    // Direct call on matching single-slot state invokes closure and passes `Tx`.
    app_h.call(StateAccess::new(States::one(&mut app)), &mut tx);
    assert_eq!(app.hits, 1);
    assert_eq!(*side_effects.borrow(), 1);
    assert!(tx.live_only);

    // Direct call on mismatched single-slot state silently skips without panicking or touching `Tx`.
    let mut tx = Tx::default();
    app_h.call(StateAccess::new(States::one(&mut other)), &mut tx);
    assert_eq!(app.hits, 1);
    assert_eq!(other.hits, 0);
    assert_eq!(*side_effects.borrow(), 1);
    assert!(!tx.live_only);

    // Two-slot `States::two` resolves both primary and secondary slots and skips absent types.
    app_h.call(StateAccess::new(States::two(&mut app, &mut stage)), &mut tx);
    stage_h.call(StateAccess::new(States::two(&mut app, &mut stage)), &mut tx);
    stage_h.call(StateAccess::new(States::one(&mut app)), &mut tx);
    assert_eq!(app.hits, 2);
    assert_eq!(stage.hits, 1);

    // Chained press handler: mismatched `try_new` skips, subsequent matching handler still runs.
    let chained = el()
        .on_press_handler(TxHandler::try_new(|s: &mut Stage, _| s.hits += 99))
        .chain_on_press_handler(TxHandler::try_new(|s: &mut Other, _| s.hits += 1));
    (chained.handlers.get().unwrap().on_press.as_ref().unwrap())(
        States::one(&mut other),
        &mut tx,
    );
    assert_eq!(stage.hits, 1);
    assert_eq!(other.hits, 1);

    // `on_focus_lost_handler` stores `try_new`'s single `Rc` directly without extra allocation.
    let lost_h = TxHandler::try_new(|s: &mut App, _| s.hits += 1);
    let lost_el = el().focusable(true).on_focus_lost_handler(lost_h.clone());
    assert!(Rc::ptr_eq(lost_el.cold.focus.focus_lost.as_ref().unwrap(), &lost_h.0));

    // End-to-end headless `Runtime`: focus loss runs on matching `Runtime<App>` and silently
    // no-ops on mismatched `Runtime<Other>`.
    let env = Env { system_dark: false, scale: 1.0 };
    let mut rt_match = Runtime::new(
        App::default(),
        |_, _: &mut Cx<App>| {
            col()
                .size(200.0, 100.0)
                .child(
                    el().key("a")
                        .size(100.0, 40.0)
                        .focusable(true)
                        .on_focus_lost_handler(TxHandler::try_new(|s: &mut App, _| s.hits += 1)),
                )
                .child(el().key("b").size(100.0, 40.0).focusable(true))
        },
        (200.0, 100.0),
        env,
    );
    rt_match.frame(0.0);
    click_key(&mut rt_match, "a");
    click_key(&mut rt_match, "b");
    assert_eq!(rt_match.state.hits, 1);

    #[derive(Default)]
    struct OtherTracked {
        skipped: Rc<RefCell<usize>>,
    }
    fn mismatch_view(s: &OtherTracked, _: &mut Cx<OtherTracked>) -> El {
        let sk = s.skipped.clone();
        col()
            .size(200.0, 100.0)
            .child(
                el().key("a")
                    .size(100.0, 40.0)
                    .focusable(true)
                    .on_focus_lost_handler(TxHandler::try_new(move |_: &mut App, _| {
                        *sk.borrow_mut() += 1;
                    })),
            )
            .child(el().key("b").size(100.0, 40.0).focusable(true))
    }
    let mut rt_mismatch = Runtime::new(OtherTracked::default(), mismatch_view, (200.0, 100.0), env);
    rt_mismatch.frame(0.0);
    click_key(&mut rt_mismatch, "a");
    click_key(&mut rt_mismatch, "b");
    assert_eq!(*rt_mismatch.state.skipped.borrow(), 0);
}
