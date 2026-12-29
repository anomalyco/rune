//! Regression tests verifying `field_menu_pick` re-checks `.secure()`, `El::spellcheck_skip`,
//! and atomic `Mark::Pill` exclusions before executing cached spelling actions (`learn-spelling`
//! and `suggestion-*`) if the field changed while its context menu was open.

use std::ops::Range;

use super::FieldMenu;
use crate::{Cx, El, Env, Key, KeyEvent, Runtime, TextEdit, TextStyle, col, text_input};

fn style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn fake_checker(s: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(pos) = s[from..].find("wrnog") {
        let start = from + pos;
        let end = start + "wrnog".len();
        out.push((start, end));
        from = end;
    }
    out
}

struct State {
    edit: TextEdit,
    secure_field: bool,
    secure_parent: bool,
    skip: Vec<Range<usize>>,
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let mut field = text_input(&s.edit, style())
        .key("field")
        .label("Field")
        .w(360.0)
        .h(60.0)
        .spellcheck(true)
        .spellcheck_skip(s.skip.clone())
        .on_edit(|s: &mut State| &mut s.edit);
    if s.secure_field {
        field = field.secure();
    }
    let mut root = col().size(400.0, 100.0);
    if s.secure_parent {
        root = root.secure();
    }
    root.child(field)
}

fn make_runtime() -> Runtime<State> {
    let mut edit = TextEdit::new("Hello wrnog world").rich();
    edit.focused = true;
    edit.set_selection(6, 11);
    let mut rt = Runtime::new(
        State {
            edit,
            secure_field: false,
            secure_parent: false,
            skip: Vec::new(),
        },
        view,
        (400.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt
}

fn field_path(rt: &Runtime<State>) -> String {
    rt.tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some("field"))
        .expect("field node")
        .path
        .as_str()
        .to_owned()
}

fn pick_cached_suggestion(rt: &mut Runtime<State>, path: &str) {
    let cached = FieldMenu {
        path: path.into(),
        word: Some((6, 11, "wrnog".into())),
        suggestions: vec!["wrong".into()].into_boxed_slice(),
        toggle: None,
        languages: None,
        custom_pick: None,
        copy_text: None,
    };
    let (core, mut app) = rt.split_mut();
    let mut tx = core.transaction(&app);
    core.field_menu_pick(&mut app, cached, "suggestion-0", &mut tx);
}

#[test]
fn field_menu_pick_rechecks_secure_and_skip_before_learn_spelling() {
    let _guard = crate::spell::with_test_misspelled(fake_checker);
    let mut rt = make_runtime();

    let open_and_check_rejected = |rt: &mut Runtime<State>, mutate: fn(&mut State), label: &str| {
        rt.state.secure_field = false;
        rt.state.secure_parent = false;
        rt.state.skip.clear();
        rt.state.edit = TextEdit::new("Hello wrnog world").rich();
        rt.state.edit.focused = true;
        rt.state.edit.set_selection(6, 11);
        rt.invalidate();
        rt.frame(1.0 / 60.0);

        rt.key(KeyEvent::from(Key::ContextMenu));
        rt.frame(1.0 / 60.0);
        assert!(
            rt.popup_menu().is_some_and(|m| m.find("learn-spelling").is_some()),
            "{label}: expected Learn Spelling before mutation"
        );

        mutate(&mut rt.state);
        rt.invalidate();
        rt.frame(1.0 / 60.0);

        let learns_before = crate::spell::thread_learn_count();
        rt.resolve_popup(Some("learn-spelling")).expect("resolve open field menu");
        assert_eq!(
            crate::spell::thread_learn_count(),
            learns_before,
            "{label}: Learn Spelling must not run after field changed while menu was open"
        );
    };

    open_and_check_rejected(&mut rt, |s| s.secure_parent = true, "ancestor secure");
    open_and_check_rejected(&mut rt, |s| s.secure_field = true, "field secure");
    open_and_check_rejected(&mut rt, |s| s.skip = vec![6..11], "spellcheck_skip");
    open_and_check_rejected(
        &mut rt,
        |s| {
            s.edit.replace_with_pill(6..11, "tag:wrnog", "wrnog");
        },
        "pill replacement",
    );

    // Positive control: unchanged, non-secure, un-excluded range executes Learn Spelling.
    rt.state.secure_field = false;
    rt.state.secure_parent = false;
    rt.state.skip.clear();
    rt.state.edit = TextEdit::new("Hello wrnog world").rich();
    rt.state.edit.focused = true;
    rt.state.edit.set_selection(6, 11);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent::from(Key::ContextMenu));
    rt.frame(1.0 / 60.0);
    let learns_before = crate::spell::thread_learn_count();
    rt.resolve_popup(Some("learn-spelling")).expect("resolve valid field menu");
    assert_eq!(
        crate::spell::thread_learn_count(),
        learns_before + 1,
        "valid un-excluded range must execute Learn Spelling"
    );
}

#[test]
fn field_menu_pick_rechecks_secure_and_skip_before_suggestion_replace() {
    let _guard = crate::spell::with_test_misspelled(fake_checker);
    let mut rt = make_runtime();
    let path = field_path(&rt);

    // 1. Ancestor becomes `.secure()` while menu is open -> suggestion rejected.
    rt.state.secure_parent = true;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    pick_cached_suggestion(&mut rt, &path);
    assert_eq!(rt.state.edit.text, "Hello wrnog world");

    // 2. Field becomes `.secure()` while menu is open -> suggestion rejected.
    rt.state.secure_parent = false;
    rt.state.secure_field = true;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    pick_cached_suggestion(&mut rt, &path);
    assert_eq!(rt.state.edit.text, "Hello wrnog world");

    // 3. Target range becomes excluded via `El::spellcheck_skip` -> suggestion rejected.
    rt.state.secure_field = false;
    rt.state.skip = vec![6..11];
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    pick_cached_suggestion(&mut rt, &path);
    assert_eq!(rt.state.edit.text, "Hello wrnog world");

    // 4. Target range becomes an atomic `Mark::Pill` -> suggestion rejected.
    rt.state.skip.clear();
    rt.state.edit.replace_with_pill(6..11, "tag:wrnog", "wrnog");
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    pick_cached_suggestion(&mut rt, &path);
    assert_eq!(rt.state.edit.text, "Hello wrnog world");

    // 5. Positive control: non-secure, un-excluded range accepts the cached suggestion.
    rt.state.edit = TextEdit::new("Hello wrnog world");
    rt.state.edit.focused = true;
    rt.state.edit.set_selection(6, 11);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    pick_cached_suggestion(&mut rt, &path);
    assert_eq!(rt.state.edit.text, "Hello wrong world");
}

#[test]
fn desktop_right_click_blank_space_does_not_select_misspelled_word() {
    let _guard = crate::spell::with_test_misspelled(fake_checker);
    let mut rt = make_runtime();
    assert!(
        !rt.core().host.text_menus,
        "desktop test runtime must have host.text_menus == false"
    );

    rt.state.edit = TextEdit::new("hello wrnog");
    rt.state.edit.focused = true;
    rt.state.edit.set_caret(0);
    rt.invalidate();
    rt.frame(1.0 / 60.0);

    let (gx, gy, rect) = {
        let c = rt.core();
        let i = c
            .tree
            .find_slot(|n| n.key.as_deref() == Some("field"))
            .unwrap();
        let n = c.tree.node(i);
        let (spec, flow, s) = (
            n.text().unwrap(),
            n.text_layout().unwrap().view(),
            c.env.scale,
        );
        let rect = c.drawn_box(i);
        let [ox, oy] =
            crate::runtime::text_origin(c.node_inset(n), spec, flow, rect, s, 1.0);
        let bb = flow.caret(7, crate::text::Affinity::Downstream, 1.5 * s);
        (ox + bb.x0 / s + 1.0, oy + ((bb.y0 + bb.y1) * 0.5) / s, rect)
    };

    // 1. Right-click blank space to the right of trailing misspelled "wrnog": collapsed caret,
    //    no Learn Spelling, and secondary_claim stays "field".
    let right_x = rect[0] + rect[2] - 12.0;
    rt.pointer_move(right_x, gy);
    rt.secondary_down(right_x, gy);
    assert_eq!(
        rt.core().secondary_claim(),
        "field",
        "blank space past misspelled word must not claim app menu"
    );
    rt.secondary_up(right_x, gy);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.edit.range(),
        (11, 11),
        "blank space right-click must leave a collapsed caret"
    );
    assert!(
        rt.popup_menu()
            .expect("field menu opens on blank trailing space")
            .find("learn-spelling")
            .is_none(),
        "blank space right-click must not offer Learn Spelling",
    );
    rt.resolve_popup(None).expect("dismiss trailing-blank menu");

    // 2. Right-click blank space below line 0 (horizontally over "wrnog"): also collapsed caret.
    rt.state.edit.set_caret(0);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let below_y = (gy + 32.0).min(rect[1] + rect[3] - 4.0);
    rt.pointer_move(gx, below_y);
    rt.secondary_down(gx, below_y);
    assert_eq!(
        rt.core().secondary_claim(),
        "field",
        "blank space below misspelled word must not claim app menu"
    );
    rt.secondary_up(gx, below_y);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.edit.range(),
        (11, 11),
        "below-text right-click must leave a collapsed caret"
    );
    assert!(
        rt.popup_menu()
            .expect("field menu opens below text")
            .find("learn-spelling")
            .is_none(),
        "below-text right-click must not offer Learn Spelling",
    );
    rt.resolve_popup(None).expect("dismiss below-text menu");

    // 3. Right-click directly on "wrnog"'s glyphs: selects "wrnog", claims "app", and offers Learn Spelling.
    rt.pointer_move(gx, gy);
    rt.secondary_down(gx, gy);
    assert_eq!(
        rt.core().secondary_claim(),
        "app",
        "direct right-click on misspelled word must claim app menu"
    );
    rt.secondary_up(gx, gy);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.edit.range(),
        (6, 11),
        "direct right-click on misspelled word must select it"
    );
    assert!(
        rt.popup_menu()
            .expect("field menu opens on misspelled word")
            .find("learn-spelling")
            .is_some(),
        "direct right-click on misspelled word must offer Learn Spelling",
    );
    rt.resolve_popup(None)
        .expect("dismiss misspelled-word menu");
}

#[test]
fn single_line_vertical_padding_and_empty_geometry_fall_back_consistently() {
    let _guard = crate::spell::with_test_misspelled(fake_checker);

    struct PadState {
        single: TextEdit,
        empty_geom: TextEdit,
    }

    fn pad_view(s: &PadState, _: &mut Cx<PadState>) -> El {
        col()
            .size(400.0, 200.0)
            .child(
                text_input(&s.single, style())
                    .key("single")
                    .label("Single")
                    .single_line()
                    .w(360.0)
                    .h(80.0)
                    .spellcheck(true)
                    .on_edit(|s: &mut PadState| &mut s.single),
            )
            .child(
                text_input(&s.empty_geom, style())
                    .key("empty-geom")
                    .label("EmptyGeom")
                    .single_line()
                    .text_geometry(Vec::<crate::TextGeometryLine>::new())
                    .w(360.0)
                    .h(40.0)
                    .spellcheck(true)
                    .on_edit(|s: &mut PadState| &mut s.empty_geom),
            )
    }

    let mut single = TextEdit::new("hello wrnog");
    single.focused = true;
    single.set_caret(0);
    let mut rt = Runtime::new(
        PadState {
            single,
            empty_geom: TextEdit::new("hello wrnog"),
        },
        pad_view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let probe = |rt: &Runtime<PadState>, key: &str| {
        let c = rt.core();
        let i = c
            .tree
            .find_slot(|n| n.key.as_deref() == Some(key))
            .unwrap();
        let n = c.tree.node(i);
        let (spec, flow, s) = (
            n.text().unwrap(),
            n.text_layout().unwrap().view(),
            c.env.scale,
        );
        let rect = c.drawn_box(i);
        let [ox, oy] =
            crate::runtime::text_origin(c.node_inset(n), spec, flow, rect, s, 1.0);
        let bb = flow.caret(7, crate::text::Affinity::Downstream, 1.5 * s);
        (
            ox + bb.x0 / s + 1.0,
            oy + ((bb.y0 + bb.y1) * 0.5) / s,
            oy + bb.y1 / s,
            rect,
        )
    };

    // 1. Single-line field: clicking in vertical padding below "wrnog" must neither select it
    //    nor claim "app_field" (caret placement still lands on the line).
    let (sx, sy, s_bottom, s_rect) = probe(&rt, "single");
    let pad_y = s_rect[1] + s_rect[3] - 4.0;
    assert!(
        pad_y > s_bottom + 4.0,
        "test point pad_y={pad_y} must sit strictly below line bottom {s_bottom}"
    );
    rt.pointer_move(sx, pad_y);
    rt.secondary_down(sx, pad_y);
    assert_eq!(
        rt.core().secondary_claim_web(),
        "field",
        "vertical padding below single-line misspelled word must not claim app_field"
    );
    rt.secondary_up(sx, pad_y);
    rt.frame(1.0 / 60.0);
    let r = rt.state.single.range();
    assert_eq!(
        r.0, r.1,
        "vertical padding right-click must leave a collapsed caret, got {r:?}"
    );
    assert!(
        rt.popup_menu()
            .expect("single-line menu opens in vertical padding")
            .find("learn-spelling")
            .is_none(),
        "vertical padding right-click must not offer Learn Spelling"
    );
    rt.resolve_popup(None).expect("dismiss padding menu");

    // 2. Single-line field: direct right-click on "wrnog"'s glyphs still selects it and claims "app_field".
    rt.pointer_move(sx, sy);
    rt.secondary_down(sx, sy);
    assert_eq!(rt.core().secondary_claim_web(), "app_field");
    rt.secondary_up(sx, sy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.single.range(), (6, 11));
    assert!(
        rt.popup_menu()
            .expect("single-line menu opens on word")
            .find("learn-spelling")
            .is_some()
    );
    rt.resolve_popup(None).expect("dismiss word menu");

    // 3. Empty custom text_geometry falls back to shaped layout identically on web and desktop.
    rt.update(|_, tx| tx.focus("empty-geom", false));
    rt.frame(1.0 / 60.0);
    let (ex, ey, _, e_rect) = probe(&rt, "empty-geom");
    rt.pointer_move(ex, ey);
    rt.secondary_down(ex, ey);
    assert_eq!(
        rt.core().secondary_claim_web(),
        "app_field",
        "empty text_geometry must fall back to shaped layout for web secondary claim"
    );
    rt.secondary_up(ex, ey);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.empty_geom.range(), (6, 11));
    rt.resolve_popup(None).expect("dismiss empty-geom menu");

    rt.state.empty_geom.set_caret(0);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let e_right = e_rect[0] + e_rect[2] - 12.0;
    rt.pointer_move(e_right, ey);
    rt.secondary_down(e_right, ey);
    assert_eq!(rt.core().secondary_claim_web(), "field");
    rt.secondary_up(e_right, ey);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.empty_geom.range(), (11, 11));
    rt.resolve_popup(None)
        .expect("dismiss empty-geom blank menu");
}

#[test]
fn field_menu_custom_copy_skips_snapshot_and_deferred_non_copy_clears_pending() {
    use crate::{App, AppSpec, ClipboardContent, FieldMenuRequest, Tx, el};
    struct S {
        show: bool,
        custom_copy: bool,
        edit: TextEdit,
        menu: Option<FieldMenuRequest>,
    }
    fn v(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().size(320.0, 120.0);
        if s.show {
            let mut f = text_input(&s.edit, style()).key("f").size(220.0, 32.0).on_edit(|s: &mut S| &mut s.edit);
            if s.custom_copy {
                f = f.on_input_copy(|_: &mut S, _, _| Some(ClipboardContent::new("TRANSFORMED")));
            }
            root = root.child(f);
        }
        if s.menu.is_some() {
            root = root.child(el().key("m").size(80.0, 40.0).modal_tx(true, |s: &mut S, tx: &mut Tx| {
                s.menu = None;
                tx.resolve_field_menu(None);
            }));
        }
        root
    }
    let init = || {
        let mut edit = TextEdit::new("secret-raw");
        edit.focused = true;
        edit.set_selection(0, "secret-raw".len());
        S { show: true, custom_copy: true, edit, menu: None }
    };
    let board = crate::clipboard::memory();
    let mut rt = App::new(AppSpec::new("fm-policy", (320.0, 120.0), init, v))
        .on_field_menu(|s: &mut S, req: FieldMenuRequest, _| s.menu = Some(req))
        .headless_runtime((320.0, 120.0), Env::new(true, 1.0));
    rt.core_mut().host.force_field_menu_fallback = true;
    rt.use_clipboard(&board);
    rt.frame(0.0);

    // 1. Custom on_input_copy never snapshots copy_text; deferred Copy on unmount cancels and clears pending.
    rt.key(KeyEvent::from(Key::ContextMenu));
    rt.frame(0.0);
    assert_eq!(rt.core().host.field_menu_fallback.as_ref().unwrap().field.copy_text, None);
    rt.update(|s, tx| { s.show = false; s.menu = None; tx.resolve_field_menu(Some("copy")); });
    rt.frame(0.0);
    assert!(board.content().is_none());
    assert!(rt.core().host.field_menu_fallback.is_none());

    // 2. Deferred Cut and Paste on an unmounted field discard pending menu and snapshot after modal closes.
    for action in ["cut", "paste"] {
        rt.update(|s, _| {
            s.show = true; s.custom_copy = false; s.edit = TextEdit::new("hello");
            s.edit.focused = true; s.edit.set_selection(0, 5);
        });
        rt.frame(0.0);
        rt.key(KeyEvent::from(Key::ContextMenu));
        rt.frame(0.0);
        assert_eq!(rt.core().host.field_menu_fallback.as_ref().unwrap().field.copy_text.as_deref(), Some("hello"));
        rt.update(|s, tx| { s.show = false; s.menu = None; tx.resolve_field_menu(Some(action)); });
        rt.frame(0.0);
        assert!(rt.core().host.field_menu_fallback.is_none(), "deferred {action} must clear pending menu");
        assert_eq!(rt.state.edit.text, "hello");
        assert!(board.content().is_none());
    }
}

#[test]
fn keyboard_context_menu_offers_spelling_for_collapsed_caret_on_misspelled_word() {
    let _guard = crate::spell::with_test_misspelled(fake_checker);
    let mut rt = make_runtime();
    let path = field_path(&rt);

    let reset = |rt: &mut Runtime<State>| {
        rt.state.secure_field = false;
        rt.state.secure_parent = false;
        rt.state.skip.clear();
        rt.state.edit = TextEdit::new("Hello wrnog world").rich();
        rt.state.edit.focused = true;
    };
    let triggers = [
        ("ContextMenu", KeyEvent::from(Key::ContextMenu)),
        (
            "Shift+F10",
            KeyEvent {
                key: Key::Function(10),
                mods: crate::Mods { shift: true, ..crate::Mods::default() },
            },
        ),
    ];

    // 1. Collapsed caret at start, middle, and end of "wrnog" (6..11) offers spelling items
    //    while keeping the caret collapsed (so Cut/Copy stay disabled and Escape/Paste are safe).
    for (label, ev) in triggers {
        for caret in [6, 8, 11] {
            reset(&mut rt);
            rt.state.edit.set_caret(caret);
            rt.invalidate();
            rt.frame(1.0 / 60.0);

            rt.key(ev.clone());
            rt.frame(1.0 / 60.0);
            assert_eq!(
                rt.state.edit.range(),
                (caret, caret),
                "{label} at caret {caret} must keep the caret collapsed"
            );
            let menu = rt.popup_menu().expect("keyboard field menu opens");
            assert!(
                menu.find("learn-spelling").is_some(),
                "{label} at caret {caret} must offer Learn Spelling"
            );
            assert!(
                menu.find("suggestion-0").is_some() || menu.find("no-guesses").is_some(),
                "{label} at caret {caret} must offer suggestions or No Guesses"
            );
            assert!(!menu.find("cut").unwrap().is_enabled());
            assert!(!menu.find("copy").unwrap().is_enabled());
            rt.resolve_popup(None).expect("dismiss keyboard field menu");
        }
    }

    // 2. Collapsed caret outside "wrnog", or partial/multi-word selections, do not offer spelling.
    for (a, b) in [(5, 5), (12, 12), (6, 8), (0, 11)] {
        reset(&mut rt);
        rt.state.edit.set_selection(a, b);
        rt.invalidate();
        rt.frame(1.0 / 60.0);

        rt.key(KeyEvent::from(Key::ContextMenu));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.edit.range(), (a, b));
        let menu = rt.popup_menu().expect("keyboard field menu opens");
        assert!(menu.find("learn-spelling").is_none(), "range ({a}, {b}) must not offer Learn Spelling");
        assert!(menu.find("suggestion-0").is_none() && menu.find("no-guesses").is_none());
        rt.resolve_popup(None).expect("dismiss keyboard field menu");
    }

    // 3. Exclusions (secure field/ancestor, spellcheck_skip, pill, extra caret) suppress spelling.
    let exclusions: [(&str, fn(&mut State)); 5] = [
        ("secure field", |s| s.secure_field = true),
        ("secure ancestor", |s| s.secure_parent = true),
        ("spellcheck_skip", |s| s.skip = vec![6..11]),
        ("pill", |s| { s.edit.replace_with_pill(6..11, "tag:wrnog", "wrnog"); s.edit.set_caret(6); }),
        ("extra caret", |s| { s.edit.add_caret(0); }),
    ];
    for (label, mutate) in exclusions {
        reset(&mut rt);
        rt.state.edit.set_caret(8);
        mutate(&mut rt.state);
        rt.invalidate();
        rt.frame(1.0 / 60.0);

        rt.key(KeyEvent::from(Key::ContextMenu));
        rt.frame(1.0 / 60.0);
        let menu = rt.popup_menu().expect("keyboard field menu opens");
        assert!(menu.find("learn-spelling").is_none(), "{label} must not offer Learn Spelling");
        rt.resolve_popup(None).expect("dismiss keyboard field menu");
    }

    // 4. Active IME preedit suppresses collapsed-caret spelling lookup.
    reset(&mut rt);
    rt.state.edit.set_caret(8);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    rt.ime(crate::Ime::Preedit("x".into(), None, Vec::new()));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent::from(Key::ContextMenu));
    rt.frame(1.0 / 60.0);
    if let Some(menu) = rt.popup_menu() {
        assert!(menu.find("learn-spelling").is_none(), "active preedit must not offer Learn Spelling");
        rt.resolve_popup(None).expect("dismiss preedit menu");
    }

    // 5. Picking Learn Spelling and picking a suggestion both work from a collapsed caret.
    reset(&mut rt);
    rt.state.edit.set_caret(8);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent::from(Key::ContextMenu));
    rt.frame(1.0 / 60.0);
    let learns_before = crate::spell::thread_learn_count();
    rt.resolve_popup(Some("learn-spelling")).expect("resolve Learn Spelling");
    assert_eq!(crate::spell::thread_learn_count(), learns_before + 1);

    reset(&mut rt);
    rt.state.edit.set_caret(8);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    pick_cached_suggestion(&mut rt, &path);
    assert_eq!(rt.state.edit.text, "Hello wrong world");

    // 6. Custom El::field_menu receives misspelled_word = Some((6, 11)) with hit_offset = None.
    struct HookState {
        edit: TextEdit,
        seen: Vec<crate::FieldMenuContext>,
    }
    fn hook_view(s: &HookState, _: &mut Cx<HookState>) -> El {
        text_input(&s.edit, style())
            .key("hook-field")
            .w(300.0)
            .h(40.0)
            .spellcheck(true)
            .on_edit(|s: &mut HookState| &mut s.edit)
            .field_menu(
                |s: &mut HookState, ctx, menu| {
                    s.seen.push(ctx.clone());
                    menu
                },
                |_: &mut HookState, _, _, _| {},
            )
    }
    let mut edit = TextEdit::new("Hello wrnog world");
    edit.focused = true;
    edit.set_caret(8);
    let mut hrt = Runtime::new(HookState { edit, seen: Vec::new() }, hook_view, (320.0, 80.0), Env::new(true, 1.0));
    hrt.frame(0.0);
    hrt.key(KeyEvent::from(Key::ContextMenu));
    hrt.frame(1.0 / 60.0);
    let ctx = hrt.state.seen.last().expect("field_menu hook called");
    assert_eq!(ctx.hit_offset(), None);
    assert_eq!(ctx.caret(), 8);
    assert_eq!(ctx.selection(), (8, 8));
    assert_eq!(ctx.misspelled_word(), Some((6, 11)));
}
