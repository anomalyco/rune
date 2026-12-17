//! Tests for suppressing a text field's built-in context menu via `El::without_field_menu()`
//! or by returning an empty `PopupMenu` from `El::field_menu(...)`.
use crate::input::host_events::{ButtonAction, MouseButtonInput, mouse_button_core};
use crate::{
    App, AppSpec, Cx, El, Env, FieldMenuRequest, Key, KeyEvent, Mods, PointerButton, PopupItem,
    PopupMenu, PopupMenuRequest, Runtime, TextEdit, TextStyle, Tx, col, el, text_input,
};

fn drawn_byte_pt<S: 'static>(rt: &Runtime<S>, key: &str, byte: usize) -> (f32, f32) {
    let i = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some(key)).unwrap();
    let n = &rt.tree.nodes[i];
    let spec = n.text().unwrap();
    let flow = n.text_layout().unwrap().view();
    let s = rt.env.scale;
    let rect = rt.drawn_box(i);
    let [ox, oy] = crate::runtime::text_origin(rt.tree.tables.node_inset(n), spec, flow, rect, s, 1.0);
    let bb = flow.caret(byte, crate::text::Affinity::Downstream, 1.5 * s);
    (ox + bb.x0 / s + 0.25, oy + ((bb.y0 + bb.y1) * 0.5) / s)
}

fn right_click_at<S: 'static>(rt: &mut Runtime<S>, x: f32, y: f32) {
    rt.pointer_move(x, y);
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(1.0 / 60.0);
}

fn send_ctrl_click<S: 'static>(rt: &mut Runtime<S>, x: f32, y: f32) {
    let ctrl = Mods { ctrl: true, ..Mods::default() };
    let mut control_click = false;
    rt.pointer_move(x, y);
    rt.physical_input(crate::PhysicalInput::Modifiers(ctrl));
    {
        let (core, mut app) = rt.split_mut();
        let down = mouse_button_core(
            core,
            &mut app,
            MouseButtonInput {
                x,
                y,
                button: PointerButton::Primary,
                pressed: true,
                mods: ctrl,
                ctrl_click_is_secondary: true,
                queue_mods_on_primary_down: true,
            },
            &mut control_click,
        );
        assert_eq!(down, ButtonAction::SecondaryDown);
    }
    assert!(control_click);
    {
        let (core, mut app) = rt.split_mut();
        let up = mouse_button_core(
            core,
            &mut app,
            MouseButtonInput {
                x,
                y,
                button: PointerButton::Primary,
                pressed: false,
                mods: ctrl,
                ctrl_click_is_secondary: true,
                queue_mods_on_primary_down: true,
            },
            &mut control_click,
        );
        assert_eq!(up, ButtonAction::SecondaryUp);
    }
    assert!(!control_click);
    rt.physical_input(crate::PhysicalInput::Modifiers(Mods::default()));
    rt.frame(1.0 / 60.0);
}

#[test]
fn without_field_menu_suppresses_menus_across_triggers_while_keeping_caret_selection_and_focus() {
    struct S {
        quiet: TextEdit,
        normal: TextEdit,
        custom_secondary: TextEdit,
        with_hook: TextEdit,
        selection_events: usize,
        ancestor_secondary: usize,
        explicit_secondary: usize,
        hook_calls: usize,
        pill_secondary: Vec<String>,
        manual_picks: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let st = TextStyle::new(14.0, 400.0);
        col()
            .size(400.0, 320.0)
            .padding(12.0)
            .gap(8.0)
            .on_secondary_press(|s: &mut S, _, _| s.ancestor_secondary += 1)
            .child(
                text_input(&s.quiet, st)
                    .key("quiet")
                    .size(300.0, 32.0)
                    .single_line()
                    .spellcheck(true)
                    .without_field_menu()
                    .on_edit(|s: &mut S| &mut s.quiet)
                    .on_input_selection(|s: &mut S, _| s.selection_events += 1)
                    .on_pill_secondary(|s: &mut S, id, _, _| {
                        s.pill_secondary.push(id.to_owned());
                        true
                    }),
            )
            .child(
                text_input(&s.normal, st)
                    .key("normal")
                    .size(300.0, 32.0)
                    .single_line()
                    .on_edit(|s: &mut S| &mut s.normal),
            )
            .child(
                text_input(&s.custom_secondary, st)
                    .key("custom")
                    .size(300.0, 32.0)
                    .single_line()
                    .without_field_menu()
                    .on_edit(|s: &mut S| &mut s.custom_secondary)
                    .on_secondary_press(|s: &mut S, _, _| s.explicit_secondary += 1),
            )
            .child(
                text_input(&s.with_hook, st)
                    .key("with-hook")
                    .size(300.0, 32.0)
                    .single_line()
                    .on_edit(|s: &mut S| &mut s.with_hook)
                    .field_menu(
                        |s: &mut S, _, menu| {
                            s.hook_calls += 1;
                            menu
                        },
                        |_: &mut S, _, _, _| {},
                    )
                    .without_field_menu(),
            )
            .child(el().key("other").size(80.0, 28.0).focusable(true))
    }

    let mut rt = Runtime::new(
        S {
            quiet: TextEdit::new("hello teh world"),
            normal: TextEdit::new("alpha beta"),
            custom_secondary: TextEdit::new("explicit"),
            with_hook: TextEdit::new("hooked"),
            selection_events: 0,
            ancestor_secondary: 0,
            explicit_secondary: 0,
            hook_calls: 0,
            pill_secondary: Vec::new(),
            manual_picks: 0,
        },
        view,
        (400.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);

    // 1. Secondary right-click on unfocused `quiet` focuses it, claims "app" on web, moves caret
    //    to the clicked byte, notifies `on_input_selection`, suppresses the menu, and does not
    //    leak to the ancestor's `on_secondary_press`.
    let pt2 = drawn_byte_pt(&rt, "quiet", 2);
    rt.pointer_move(pt2.0, pt2.1);
    rt.secondary_down(pt2.0, pt2.1);
    assert_eq!(
        rt.core().secondary_claim(),
        "app",
        "without_field_menu must claim app menu on web so browser context menu stays closed",
    );
    rt.secondary_up(pt2.0, pt2.1);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.quiet.focused, "secondary click focuses the field");
    assert_eq!(rt.state.quiet.range(), (2, 2), "secondary click places caret at clicked byte");
    assert_eq!(rt.state.selection_events, 1, "caret move notifies on_input_selection");
    assert!(rt.popup_menu().is_none(), "native field menu is suppressed");
    assert_eq!(rt.state.ancestor_secondary, 0, "must not bubble to ancestor on_secondary_press");

    // 2. Right-click inside an existing selection preserves the selection without opening a menu.
    rt.update(|s, _| s.quiet.set_selection(0, 5));
    rt.frame(1.0 / 60.0);
    let sel_before = rt.state.selection_events;
    let inside = drawn_byte_pt(&rt, "quiet", 3);
    right_click_at(&mut rt, inside.0, inside.1);
    assert_eq!(rt.state.quiet.range(), (0, 5), "in-selection right-click keeps selection");
    assert_eq!(rt.state.selection_events, sel_before);
    assert!(rt.popup_menu().is_none());
    assert_eq!(rt.state.ancestor_secondary, 0);

    // 3. macOS Control-click focuses from another control, moves caret, and suppresses menu.
    rt.update(|_, tx| tx.focus("other", false));
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.quiet.focused);
    let pt12 = drawn_byte_pt(&rt, "quiet", 12);
    send_ctrl_click(&mut rt, pt12.0, pt12.1);
    assert!(rt.state.quiet.focused, "macOS Ctrl-click focuses the field");
    assert_eq!(rt.state.quiet.range(), (12, 12), "macOS Ctrl-click places caret");
    assert!(rt.popup_menu().is_none(), "macOS Ctrl-click opens no menu");
    assert_eq!(rt.state.ancestor_secondary, 0);

    // 4. Right-click on a misspelled word selects that word when the host spellchecker flags it,
    //    still opening no menu.
    if let Some(expected_word) = crate::spell::misspelled_at(&rt.state.quiet.text, 7) {
        let mis_pt = drawn_byte_pt(&rt, "quiet", 7);
        right_click_at(&mut rt, mis_pt.0, mis_pt.1);
        assert_eq!(
            rt.state.quiet.range(),
            expected_word,
            "right-click on misspelled word selects the word even with without_field_menu",
        );
        assert!(rt.popup_menu().is_none(), "misspelled word right-click opens no menu");
    }

    // 5. Menu key and Shift+F10 on the focused field open no menu and do not bubble to ancestor.
    rt.update(|s, _| s.quiet.set_selection(0, 5));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent::from(Key::ContextMenu));
    rt.frame(1.0 / 60.0);
    assert!(rt.popup_menu().is_none(), "ContextMenu key opens no menu");
    assert_eq!(rt.state.quiet.range(), (0, 5));
    assert_eq!(rt.state.ancestor_secondary, 0);

    rt.key(KeyEvent {
        key: Key::Function(10),
        mods: Mods { shift: true, ..Mods::default() },
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.popup_menu().is_none(), "Shift+F10 opens no menu");
    assert_eq!(rt.state.quiet.range(), (0, 5));
    assert_eq!(rt.state.ancestor_secondary, 0);

    // 6. Touch `host.text_menus` word selection still selects a word on long-press release, while
    //    both long-press and `open_selection_text_menu` stay suppressed.
    rt.core_mut().host.text_menus = true;
    rt.update(|s, _| s.quiet.set_caret(0));
    rt.frame(1.0 / 60.0);
    let word_pt = drawn_byte_pt(&rt, "quiet", 12);
    right_click_at(&mut rt, word_pt.0, word_pt.1);
    assert_eq!(rt.state.quiet.range(), (10, 15), "touch word selection remains active");
    assert!(rt.popup_menu().is_none(), "touch text menu stays suppressed");
    {
        let (core, mut app) = rt.split_mut();
        assert!(!core.open_selection_text_menu(&mut app));
    }
    assert!(rt.popup_menu().is_none());
    rt.core_mut().host.text_menus = false;

    // 7. `on_pill_secondary` remains intact on a field with `without_field_menu()`.
    rt.update(|s, _| {
        s.quiet = TextEdit::new("");
        s.quiet.insert_pill("tag-1", "@Ada");
    });
    rt.frame(1.0 / 60.0);
    let pill_pt = {
        let i = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("quiet")).unwrap();
        let n = &rt.tree.nodes[i];
        let spec = n.text().unwrap();
        let flow = n.text_layout().unwrap().view();
        let s = rt.env.scale;
        let rect = rt.drawn_box(i);
        let [ox, oy] = crate::runtime::text_origin(rt.tree.tables.node_inset(n), spec, flow, rect, s, 1.0);
        let pill = &spec.cold.pills[0];
        let (bb, _) = flow.range_boxes(pill.start as usize, pill.end as usize, true)[0];
        (ox + ((bb.x0 + bb.x1) * 0.5) / s, oy + ((bb.y0 + bb.y1) * 0.5) / s)
    };
    right_click_at(&mut rt, pill_pt.0, pill_pt.1);
    assert_eq!(rt.state.pill_secondary, vec!["tag-1"]);
    assert!(rt.popup_menu().is_none());

    // 8. `without_field_menu()` skips calling an attached `El::field_menu` build closure.
    let hook_pt = drawn_byte_pt(&rt, "with-hook", 2);
    right_click_at(&mut rt, hook_pt.0, hook_pt.1);
    assert_eq!(rt.state.hook_calls, 0, "without_field_menu skips field_menu build hook");
    assert_eq!(rt.state.with_hook.range(), (2, 2));
    assert!(rt.popup_menu().is_none());

    // 9. Explicit `El::on_secondary_press` on the field still fires.
    let custom_pt = drawn_byte_pt(&rt, "custom", 2);
    right_click_at(&mut rt, custom_pt.0, custom_pt.1);
    assert_eq!(rt.state.explicit_secondary, 1);

    // 10. Sibling field without `without_field_menu()` and `Tx::popup_menu` keep working.
    let normal_pt = drawn_byte_pt(&rt, "normal", 2);
    right_click_at(&mut rt, normal_pt.0, normal_pt.1);
    assert!(rt.popup_menu().is_some(), "sibling field still opens its menu");
    assert!(rt.resolve_popup(None).is_ok());
    rt.frame(1.0 / 60.0);

    rt.update(|_, tx| {
        tx.popup_menu(
            PopupMenu::new().item(PopupItem::new("ok", "OK")),
            (20.0, 20.0),
            |s: &mut S, picked, _| {
                if picked == Some("ok") {
                    s.manual_picks += 1;
                }
            },
        );
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.popup_menu().is_some(), "other window popups remain unaffected");
    assert!(rt.resolve_popup(Some("ok")).is_ok());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.manual_picks, 1);
}

#[test]
fn without_field_menu_suppresses_in_window_on_field_menu_and_on_popup_menu_fallbacks() {
    struct S {
        quiet: TextEdit,
        normal: TextEdit,
        field_reqs: Vec<FieldMenuRequest>,
        popup_reqs: Vec<PopupMenuRequest>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let st = TextStyle::new(14.0, 400.0);
        col()
            .size(320.0, 140.0)
            .padding(8.0)
            .gap(8.0)
            .child(
                text_input(&s.quiet, st)
                    .key("quiet")
                    .size(240.0, 32.0)
                    .single_line()
                    .without_field_menu()
                    .on_edit(|s: &mut S| &mut s.quiet),
            )
            .child(
                text_input(&s.normal, st)
                    .key("normal")
                    .size(240.0, 32.0)
                    .single_line()
                    .on_edit(|s: &mut S| &mut s.normal),
            )
    }

    let init = || S {
        quiet: TextEdit::new("launcher"),
        normal: TextEdit::new("regular"),
        field_reqs: Vec::new(),
        popup_reqs: Vec::new(),
    };

    // 1. `App::on_field_menu` fallback with `in_window_popup_menus(true)`.
    let mut rt = App::new(AppSpec::new("fm-suppress", (320.0, 140.0), init, view))
        .in_window_popup_menus(true)
        .on_field_menu(|s: &mut S, req, _| s.field_reqs.push(req))
        .headless_runtime((320.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let qpt = drawn_byte_pt(&rt, "quiet", 4);
    right_click_at(&mut rt, qpt.0, qpt.1);
    assert_eq!(rt.state.quiet.range(), (4, 4));
    assert!(rt.state.field_reqs.is_empty(), "on_field_menu must not fire for without_field_menu");
    assert!(rt.popup_menu().is_none());
    rt.key(KeyEvent::from(Key::ContextMenu));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Function(10), mods: Mods { shift: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.field_reqs.is_empty());

    // Sibling still triggers `on_field_menu`.
    let npt = drawn_byte_pt(&rt, "normal", 2);
    right_click_at(&mut rt, npt.0, npt.1);
    assert_eq!(rt.state.field_reqs.len(), 1);
    rt.update(|_, tx| tx.resolve_field_menu(None));
    rt.frame(1.0 / 60.0);

    // 2. `App::on_popup_menu` fallback (when `on_field_menu` is unset).
    let mut prt = App::new(AppSpec::new("pm-suppress", (320.0, 140.0), init, view))
        .in_window_popup_menus(true)
        .on_popup_menu(|s: &mut S, req, _| s.popup_reqs.push(req))
        .headless_runtime((320.0, 140.0), Env::new(true, 1.0));
    prt.core_mut().host.force_popup_menu_fallback = true;
    prt.frame(0.0);
    let qpt = drawn_byte_pt(&prt, "quiet", 3);
    right_click_at(&mut prt, qpt.0, qpt.1);
    assert_eq!(prt.state.quiet.range(), (3, 3));
    assert!(prt.state.popup_reqs.is_empty(), "on_popup_menu must not fire for without_field_menu");
    assert!(prt.popup_menu().is_none());

    let npt = drawn_byte_pt(&prt, "normal", 2);
    right_click_at(&mut prt, npt.0, npt.1);
    assert_eq!(prt.state.popup_reqs.len(), 1, "sibling still routes to on_popup_menu");
}

#[test]
fn empty_popup_menu_from_el_field_menu_suppresses_popup_and_commits_state() {
    struct S {
        edit: TextEdit,
        suppress: bool,
        builds: usize,
        picks: usize,
        fallback_reqs: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(320.0, 100.0).padding(8.0).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("dyn")
                .size(260.0, 32.0)
                .single_line()
                .spellcheck(true)
                .on_edit(|s: &mut S| &mut s.edit)
                .field_menu(
                    |s: &mut S, _, menu| {
                        s.builds += 1;
                        if s.suppress { PopupMenu::new() } else { menu }
                    },
                    |s: &mut S, _, _, _| s.picks += 1,
                ),
        )
    }

    // Native popup path.
    let mut rt = Runtime::new(
        S {
            edit: TextEdit::new("hello teh world"),
            suppress: true,
            builds: 0,
            picks: 0,
            fallback_reqs: 0,
        },
        view,
        (320.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let pt = drawn_byte_pt(&rt, "dyn", 3);
    right_click_at(&mut rt, pt.0, pt.1);
    assert!(rt.state.edit.focused);
    assert_eq!(rt.state.edit.range(), (3, 3), "caret still placed when field_menu returns empty");
    assert_eq!(rt.state.builds, 1);
    assert_eq!(rt.state.picks, 0);
    assert!(rt.popup_menu().is_none(), "empty PopupMenu must not queue native request");

    // In-selection right-click preserves selection, runs build, commits mutation, opens no menu.
    rt.update(|s, _| s.edit.set_selection(0, 5));
    rt.frame(1.0 / 60.0);
    let inside = drawn_byte_pt(&rt, "dyn", 2);
    right_click_at(&mut rt, inside.0, inside.1);
    assert_eq!(rt.state.edit.range(), (0, 5));
    assert_eq!(rt.state.builds, 2);
    assert!(rt.popup_menu().is_none());

    // Keyboard ContextMenu and Shift+F10 are suppressed too.
    rt.key(KeyEvent::from(Key::ContextMenu));
    rt.frame(1.0 / 60.0);
    assert!(rt.popup_menu().is_none());
    assert_eq!(rt.state.builds, 3);

    rt.key(KeyEvent { key: Key::Function(10), mods: Mods { shift: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    assert!(rt.popup_menu().is_none());
    assert_eq!(rt.state.builds, 4);

    // Turning suppression off allows the menu to open again.
    rt.update(|s, _| s.suppress = false);
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent::from(Key::ContextMenu));
    rt.frame(1.0 / 60.0);
    assert!(rt.popup_menu().is_some(), "non-empty menu opens normally");

    // Fallback `App::on_field_menu` path also suppresses empty menus.
    let mut frt = App::new(AppSpec::new(
        "empty-fm-fallback",
        (320.0, 100.0),
        || S {
            edit: TextEdit::new("hello"),
            suppress: true,
            builds: 0,
            picks: 0,
            fallback_reqs: 0,
        },
        view,
    ))
    .in_window_popup_menus(true)
    .on_field_menu(|s: &mut S, _, _| s.fallback_reqs += 1)
    .headless_runtime((320.0, 100.0), Env::new(true, 1.0));
    frt.frame(0.0);
    let fpt = drawn_byte_pt(&frt, "dyn", 2);
    right_click_at(&mut frt, fpt.0, fpt.1);
    assert_eq!(frt.state.edit.range(), (2, 2));
    assert_eq!(frt.state.builds, 1);
    assert_eq!(frt.state.fallback_reqs, 0, "empty PopupMenu must not invoke on_field_menu");
    assert!(frt.popup_menu().is_none());
}

#[test]
fn secondary_claim_web_requires_focused_field() {
    struct S { a: TextEdit, b: TextEdit, custom: TextEdit }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let st = TextStyle::new(14.0, 400.0);
        col()
            .size(320.0, 180.0)
            .gap(8.0)
            .child(text_input(&s.a, st).key("a").size(280.0, 32.0).single_line().without_field_menu().on_edit(|s: &mut S| &mut s.a))
            .child(text_input(&s.b, st).key("b").size(280.0, 32.0).single_line().without_field_menu().on_edit(|s: &mut S| &mut s.b))
            .child(
                text_input(&s.custom, st).key("custom").size(280.0, 32.0).single_line().without_field_menu()
                    .on_edit(|s: &mut S| &mut s.custom)
                    .on_secondary_press(|_: &mut S, _, _| {}),
            )
    }

    let mut rt = Runtime::new(
        S { a: TextEdit::new("alpha"), b: TextEdit::new("beta"), custom: TextEdit::new("gamma") },
        view,
        (320.0, 180.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (pa, pb, pc) = (drawn_byte_pt(&rt, "a", 1), drawn_byte_pt(&rt, "b", 1), drawn_byte_pt(&rt, "custom", 1));

    // No focused field: secondary_claim_web stays "app".
    rt.secondary_down(pa.0, pa.1);
    assert_eq!(rt.core().secondary_claim_web(), "app");
    assert_eq!(rt.core().secondary_claim(), "app");
    rt.core_mut().secondary_abandon();
    rt.secondary_up(pa.0, pa.1);

    // Focus field A: right-clicking B stays "app" (never arm A); right-clicking A returns "app_field".
    rt.update(|s, _| s.a.focused = true);
    rt.frame(0.0);
    rt.secondary_down(pb.0, pb.1);
    assert_eq!(rt.core().secondary_claim_web(), "app");
    rt.core_mut().secondary_abandon();
    rt.secondary_up(pb.0, pb.1);

    rt.secondary_down(pa.0, pa.1);
    assert_eq!(rt.core().secondary_claim_web(), "app_field");
    assert_eq!(rt.core().secondary_claim(), "app");
    rt.core_mut().secondary_abandon();
    rt.secondary_up(pa.0, pa.1);

    // Focused field with explicit on_secondary_press also yields "app_field" (still "app" for secondary_claim).
    rt.update(|s, _| { s.a.focused = false; s.custom.focused = true; });
    rt.frame(0.0);
    rt.secondary_down(pc.0, pc.1);
    assert_eq!(rt.core().secondary_claim_web(), "app_field");
    assert_eq!(rt.core().secondary_claim(), "app");
    rt.core_mut().secondary_abandon();
    rt.secondary_up(pc.0, pc.1);
}