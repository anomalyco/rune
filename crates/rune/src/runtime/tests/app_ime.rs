use super::*;
use crate::{Key, KeyEvent, Mods, TextEdit, TextStyle, text_input};

#[derive(Default)]
struct Editor {
    /// What `App::on_ime` and `on_key` heard, in order.
    log: Vec<String>,
    field: TextEdit,
    /// The app's editor draws its caret (and so has the input method).
    caret: bool,
}

fn view(s: &Editor, _: &mut Cx<Editor>) -> El {
    col().size(300.0, 200.0).children([
        text_input(&s.field, TextStyle::new(14.0, 400.0)).key("field").size(200.0, 30.0).on_edit(|s: &mut Editor| &mut s.field),
        el().key("page").size(300.0, 100.0)
            .on_key_up(|s: &mut Editor, ev, _| { s.log.push(format!("up {:?}", ev.key)); true })
            .children(s.caret.then(|| el().key("caret").absolute(40.0, 20.0).size(2.0, 18.0).ime_cursor())),
    ])
}

fn editor() -> Runtime<Editor> {
    let mut rt = Runtime::new(Editor { caret: true, ..Default::default() }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.hooks.on_ime = Some(|s, ev, _| { s.log.push(format!("{ev:?}")); true });
    rt.on_key = Some(|s, ev, _| { s.log.push(format!("key {:?}", ev.key)); true });
    rt.frame(0.0);
    rt
}

fn press(rt: &mut Runtime<Editor>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(0.0);
}

fn release(rt: &mut Runtime<Editor>, key: Key) {
    rt.key_up(KeyEvent { key, mods: Mods::default() });
    rt.frame(0.0);
}

#[test]
fn an_ime_cursor_turns_the_input_method_on_at_its_rect_unless_a_field_has_focus() {
    let mut rt = editor();
    assert_eq!(rt.ime_area, Some([40.0, 50.0, 2.0, 18.0]), "the caret's drawn rect, below the 30 pt field");
    rt.update(|s, _| s.field.focused = true);
    rt.frame(0.0);
    let field = rt.ime_area.expect("the field's caret");
    assert!(field[1] < 30.0, "a focused field's caret wins: {field:?}");
    rt.update(|s, _| { s.field.focused = false; s.caret = false; });
    rt.frame(0.0);
    assert_eq!(rt.ime_area, None, "no caret, no input method");
}

#[test]
fn the_app_hears_the_composition_and_typing_arrives_once() {
    let mut rt = editor();
    press(&mut rt, Key::Text("a".into()));
    rt.ime(Ime::Enabled);
    rt.ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
    rt.frame(0.0);
    press(&mut rt, Key::Enter);
    press(&mut rt, Key::Escape);
    rt.ime(Ime::Commit("家".into()));
    rt.frame(0.0);
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.log, [
        "key Text(\"a\")", "Enabled", "Preedit(\"か\", Some((0, 3)), [])", "Commit(\"家\")", "key Enter",
    ], "plain typing is a key; Return and Escape mid-composition are the input method's");
}

#[test]
fn a_focused_field_takes_the_input_method_but_the_apps_composition_ends_in_the_app() {
    let mut rt = editor();
    rt.ime(Ime::Preedit("か".into(), None, Vec::new()));
    rt.frame(0.0);
    rt.update(|s, _| s.field.focused = true);
    rt.frame(0.0);
    // Turning the input method over to the field ends the app's composition.
    rt.ime(Ime::Preedit(String::new(), None, Vec::new()));
    rt.ime(Ime::Disabled);
    rt.ime(Ime::Preedit("ね".into(), None, Vec::new()));
    rt.ime(Ime::Commit("猫".into()));
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["Preedit(\"か\", None, [])", "Preedit(\"\", None, [])", "Disabled"]);
    assert_eq!(rt.state.field.text, "猫", "the field's own composition stays the field's");
}

#[test]
fn without_on_ime_an_ime_cursor_hears_nothing() {
    let mut rt = editor();
    rt.hooks.on_ime = None;
    rt.ime(Ime::Preedit("か".into(), None, Vec::new()));
    rt.frame(0.0);
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.log, ["key Enter"], "nothing composing holds Return back");
}

#[test]
fn ime_disabled_ends_app_composition_and_restores_keys_and_releases() {
    let mut rt = editor();
    rt.ime(Ime::Preedit("^".into(), Some((0, 1)), Vec::new()));
    rt.frame(0.0);
    // Caret disappears mid-composition; the platform turns IME off with Ime::Disabled alone.
    rt.update(|s, _| s.caret = false);
    rt.frame(0.0);
    assert_eq!(rt.ime_area, None);
    rt.ime(Ime::Disabled);
    rt.frame(0.0);
    release(&mut rt, Key::Text("a".into()));
    press(&mut rt, Key::Enter);
    release(&mut rt, Key::Enter);
    press(&mut rt, Key::Escape);
    release(&mut rt, Key::Escape);
    assert_eq!(rt.state.log, [
        r#"Preedit("^", Some((0, 1)), [])"#,
        r#"Preedit("", None, [])"#,
        "Disabled",
        r#"up Text("a")"#,
        "key Enter",
        "up Enter",
        "key Escape",
        "up Escape",
    ]);
}

#[test]
fn ime_disabled_without_empty_preedit_unblocks_keys_and_field_handoff() {
    let mut rt = editor();
    // Switching input source sends Ime::Disabled alone while the caret is still present.
    rt.ime(Ime::Preedit("^".into(), None, Vec::new()));
    rt.frame(0.0);
    rt.ime(Ime::Disabled);
    rt.frame(0.0);
    press(&mut rt, Key::Enter);
    release(&mut rt, Key::Enter);
    assert_eq!(rt.state.log, [
        r#"Preedit("^", None, [])"#,
        r#"Preedit("", None, [])"#,
        "Disabled",
        "key Enter",
        "up Enter",
    ]);

    // Focusing a text field when the platform sends only Ime::Disabled still hands off cleanly.
    rt.state.log.clear();
    rt.ime(Ime::Preedit("か".into(), None, Vec::new()));
    rt.frame(0.0);
    rt.update(|s, _| s.field.focused = true);
    rt.frame(0.0);
    rt.ime(Ime::Disabled);
    rt.ime(Ime::Preedit("ね".into(), None, Vec::new()));
    rt.ime(Ime::Commit("猫".into()));
    rt.frame(0.0);
    assert_eq!(rt.state.log, [
        r#"Preedit("か", None, [])"#,
        r#"Preedit("", None, [])"#,
        "Disabled",
    ]);
    assert_eq!(rt.state.field.text, "猫");
}

#[test]
fn ime_disabled_after_commit_keeps_confirm_release_suppressed() {
    let mut rt = editor();
    rt.ime(Ime::Preedit("か".into(), None, Vec::new()));
    rt.frame(0.0);
    // Return confirms the composition; Windows sends Preedit(""), Commit, then Disabled.
    press(&mut rt, Key::Enter);
    rt.ime(Ime::Preedit(String::new(), None, Vec::new()));
    rt.ime(Ime::Commit("家".into()));
    rt.ime(Ime::Disabled);
    rt.frame(0.0);
    release(&mut rt, Key::Enter);
    press(&mut rt, Key::Enter);
    release(&mut rt, Key::Enter);
    assert_eq!(rt.state.log, [
        r#"Preedit("か", None, [])"#,
        r#"Preedit("", None, [])"#,
        r#"Commit("家")"#,
        "Disabled",
        "key Enter",
        "up Enter",
    ]);
}

#[test]
fn empty_preedit_without_composition_does_not_snap_scroll_back_to_caret() {
    struct Page {
        field: TextEdit,
    }
    fn page_view(s: &Page, _: &mut Cx<Page>) -> El {
        col().key("viewport").size(300.0, 120.0).scroll(crate::ScrollSpec { stick_bottom: false }).child(
            text_input(&s.field, TextStyle::new(14.0, 400.0).lh(20.0))
                .key("field")
                .label("Field")
                .w_full()
                .on_edit(|s: &mut Page| &mut s.field),
        )
    }
    let scroll_y = |rt: &Runtime<Page>| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some("field")).unwrap().scrolled[1]
    };

    let mut field = TextEdit::new((1..=80).map(|i| format!("Line {i}\n")).collect::<String>());
    field.focused = true;
    field.set_caret(0);
    let mut rt = Runtime::new(Page { field }, page_view, (300.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(scroll_y(&rt), 0.0);

    // Wheel-scroll far past the caret on line 1.
    rt.wheel(150.0, 60.0, -400.0);
    rt.frame(1.0 / 60.0);
    let scrolled = scroll_y(&rt);
    assert!(scrolled > 200.0, "wheel scrolled past the caret: {scrolled}");

    // Wayland's text-input protocol replies to set_ime_cursor_area with an empty preedit.
    // While nothing is composing, it is a no-op and must leave the scroll offset alone.
    let commits_before = rt.core().commit.commits;
    rt.ime(Ime::Preedit(String::new(), None, Vec::new()));
    rt.frame(1.0 / 60.0);
    assert_eq!(scroll_y(&rt), scrolled, "empty preedit outside composition must not trigger caret_follow");
    assert_eq!(rt.core().commit.commits, commits_before, "empty preedit outside composition must not commit");

    // A real composition still brings the caret back into view, and an empty preedit still cancels it.
    rt.ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.field.preedit(), Some(("か", Some((0, 3)))));
    assert!(scroll_y(&rt) < 20.0, "active composition follows the caret back into view");

    rt.ime(Ime::Preedit(String::new(), None, Vec::new()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.field.preedit(), None, "empty preedit cancels an open composition");
}

#[test]
fn empty_commit_without_composition_keeps_scroll_and_double_click_while_ending_open_composition() {
    struct Page {
        field: TextEdit,
    }
    fn page_view(s: &Page, _: &mut Cx<Page>) -> El {
        col().key("viewport").size(300.0, 120.0).scroll(crate::ScrollSpec { stick_bottom: false }).child(
            text_input(&s.field, TextStyle::new(14.0, 400.0).lh(20.0))
                .key("field")
                .label("Field")
                .w_full()
                .on_edit(|s: &mut Page| &mut s.field),
        )
    }
    let scroll_y = |rt: &Runtime<Page>| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some("field")).unwrap().scrolled[1]
    };

    let text: String = (1..=80).map(|i| format!("alpha line {i}\n")).collect();
    let mut field = TextEdit::new(text.clone());
    field.focused = true;
    field.set_caret(0);
    let mut rt = Runtime::new(Page { field }, page_view, (300.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(scroll_y(&rt), 0.0);

    // 1. An empty commit arriving between the two clicks of a double-click must not clear
    // the click count.
    let field_rect = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("field")).unwrap().rect;
    let pt = (field_rect[0] + 12.0, field_rect[1] + 10.0);
    rt.pointer_down(pt.0, pt.1);
    rt.pointer_up(pt.0, pt.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.field.anchor, rt.state.field.focus, "first click places a caret");

    rt.ime(Ime::Commit(String::new()));
    rt.frame(1.0 / 60.0);

    rt.pointer_down(pt.0, pt.1);
    rt.pointer_up(pt.0, pt.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.field.selected(), w("alpha"), "empty commit outside composition must not break double-click");

    // 2. Wheel-scroll far past the caret on line 1; an empty commit outside composition must
    // neither trigger caret_follow nor commit a frame.
    rt.wheel(150.0, 60.0, -400.0);
    rt.frame(1.0 / 60.0);
    let scrolled = scroll_y(&rt);
    assert!(scrolled > 200.0, "wheel scrolled past the caret: {scrolled}");

    let commits_before = rt.core().commit.commits;
    rt.ime(Ime::Commit(String::new()));
    rt.frame(1.0 / 60.0);
    assert_eq!(scroll_y(&rt), scrolled, "empty commit outside composition must not trigger caret_follow");
    assert_eq!(rt.core().commit.commits, commits_before, "empty commit outside composition must not commit");

    // 3. An empty commit while a composition is open must still end that composition without
    // inserting text.
    rt.ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.field.preedit(), Some(("か", Some((0, 3)))));

    rt.ime(Ime::Commit(String::new()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.field.preedit(), None, "empty commit ends an open composition");
    assert_eq!(rt.state.field.text, text, "empty commit inserts no text");
}

#[test]
fn app_composition_wipes_preedit_on_drop() {
    use crate::tooling::test_alloc::{ReleaseCheck, watch_release};
    let comp = crate::runtime::input::app_ime::AppComposition::Composing("ime-secret-preedit".to_owned());
    let (ptr, len) = match &comp {
        crate::runtime::input::app_ime::AppComposition::Composing(s) => (s.as_ptr(), s.len()),
        _ => unreachable!(),
    };
    let (_, check) = watch_release(ptr, len, || drop(comp));
    assert_eq!(check, ReleaseCheck::Zeroed, "AppComposition::drop must wipe preedit buffer");
}

#[test]
fn ime_option_as_alt_modes_reach_runtime_and_default_text_fields_keep_none() {
    #[derive(Default)]
    struct Terminal {
        field: TextEdit,
        caret: bool,
        inert_caret: bool,
        caret_first: bool,
        mode: Option<crate::OptionAsAlt>,
        legacy_bool: Option<bool>,
    }
    fn view(s: &Terminal, _: &mut Cx<Terminal>) -> El {
        let field = text_input(&s.field, TextStyle::new(14.0, 400.0))
            .key("field")
            .label("Field")
            .size(200.0, 30.0)
            .on_edit(|s: &mut Terminal| &mut s.field);
        let caret = s.caret.then(|| {
            let mut c = el().key("caret").absolute(40.0, 20.0).size(2.0, 18.0).ime_cursor();
            if let Some(mode) = s.mode {
                c = c.ime_option_as_alt_mode(mode);
            }
            if let Some(on) = s.legacy_bool {
                c = c.ime_option_as_alt(on);
            }
            if s.inert_caret {
                c = c.inert();
            }
            c
        });
        let mut root = col().size(300.0, 200.0);
        if s.caret_first {
            root = root.children(caret).child(field);
        } else {
            root = root.child(field).children(caret);
        }
        root
    }

    let mut rt = Runtime::new(Terminal { caret: true, ..Default::default() }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.core().edit.ime_option_as_alt, crate::OptionAsAlt::None, "plain ime_cursor defaults to None");

    for mode in [
        crate::OptionAsAlt::None,
        crate::OptionAsAlt::Left,
        crate::OptionAsAlt::Right,
        crate::OptionAsAlt::Both,
    ] {
        rt.update(|s, _| { s.mode = Some(mode); s.legacy_bool = None; });
        rt.frame(0.0);
        assert_eq!(rt.core().edit.ime_option_as_alt, mode, "ime_option_as_alt_mode({mode:?}) reaches runtime");
    }

    // Legacy bool builder keeps true => Both and false => None.
    rt.update(|s, _| { s.mode = None; s.legacy_bool = Some(true); });
    rt.frame(0.0);
    assert_eq!(rt.core().edit.ime_option_as_alt, crate::OptionAsAlt::Both);
    rt.update(|s, _| { s.legacy_bool = Some(false); });
    rt.frame(0.0);
    assert_eq!(rt.core().edit.ime_option_as_alt, crate::OptionAsAlt::None);

    // Focused text_input always resets OptionAsAlt to None, even when painted AFTER an ime_cursor
    // that asked for OptionAsAlt::Left.
    rt.update(|s, _| {
        s.caret_first = true;
        s.mode = Some(crate::OptionAsAlt::Left);
        s.legacy_bool = None;
        s.field.focused = true;
    });
    rt.frame(0.0);
    assert!(rt.ime_area.is_some());
    assert_eq!(
        rt.core().edit.ime_option_as_alt,
        crate::OptionAsAlt::None,
        "focused text_input that asks for nothing keeps OptionAsAlt::None"
    );

    // An inert ime_cursor never claims IME or OptionAsAlt.
    rt.update(|s, _| { s.field.focused = false; s.inert_caret = true; });
    rt.frame(0.0);
    assert_eq!(rt.ime_area, None);
    assert_eq!(rt.core().edit.ime_option_as_alt, crate::OptionAsAlt::None);

    // Removing the caret resets OptionAsAlt back to None.
    rt.update(|s, _| { s.inert_caret = false; });
    rt.frame(0.0);
    assert_eq!(rt.core().edit.ime_option_as_alt, crate::OptionAsAlt::Left);
    rt.update(|s, _| { s.caret = false; });
    rt.frame(0.0);
    assert_eq!(rt.ime_area, None);
    assert_eq!(rt.core().edit.ime_option_as_alt, crate::OptionAsAlt::None);
}

#[test]
fn ime_purpose_reaches_runtime_and_default_text_fields_keep_normal() {
    #[derive(Default)]
    struct Terminal {
        field: TextEdit,
        caret: bool,
        inert_caret: bool,
        caret_first: bool,
        purpose: Option<crate::ImePurpose>,
    }
    fn view(s: &Terminal, _: &mut Cx<Terminal>) -> El {
        let field = text_input(&s.field, TextStyle::new(14.0, 400.0))
            .key("field")
            .label("Field")
            .size(200.0, 30.0)
            .on_edit(|s: &mut Terminal| &mut s.field);
        let caret = s.caret.then(|| {
            let mut c = el().key("caret").absolute(40.0, 20.0).size(2.0, 18.0).ime_cursor();
            if let Some(purpose) = s.purpose {
                c = c.ime_purpose(purpose);
            }
            if s.inert_caret {
                c = c.inert();
            }
            c
        });
        let mut root = col().size(300.0, 200.0);
        if s.caret_first {
            root = root.children(caret).child(field);
        } else {
            root = root.child(field).children(caret);
        }
        root
    }

    let mut rt = Runtime::new(Terminal { caret: true, ..Default::default() }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.core().edit.ime_purpose, crate::ImePurpose::Normal, "plain ime_cursor defaults to Normal");

    for purpose in [crate::ImePurpose::Normal, crate::ImePurpose::Password, crate::ImePurpose::Terminal] {
        rt.update(|s, _| { s.purpose = Some(purpose); });
        rt.frame(0.0);
        assert_eq!(rt.core().edit.ime_purpose, purpose, "ime_purpose({purpose:?}) reaches runtime");
    }

    // Focused text_input always resets ime_purpose to Normal, even when painted AFTER a terminal caret.
    rt.update(|s, _| {
        s.caret_first = true;
        s.purpose = Some(crate::ImePurpose::Terminal);
        s.field.focused = true;
    });
    rt.frame(0.0);
    assert!(rt.ime_area.is_some());
    assert_eq!(rt.core().edit.ime_purpose, crate::ImePurpose::Normal);

    // An inert ime_cursor never claims IME or ime_purpose.
    rt.update(|s, _| { s.field.focused = false; s.inert_caret = true; });
    rt.frame(0.0);
    assert_eq!(rt.ime_area, None);
    assert_eq!(rt.core().edit.ime_purpose, crate::ImePurpose::Normal);

    // Removing the caret resets ime_purpose back to Normal.
    rt.update(|s, _| { s.inert_caret = false; });
    rt.frame(0.0);
    assert_eq!(rt.core().edit.ime_purpose, crate::ImePurpose::Terminal);
    rt.update(|s, _| { s.caret = false; });
    rt.frame(0.0);
    assert_eq!(rt.ime_area, None);
    assert_eq!(rt.core().edit.ime_purpose, crate::ImePurpose::Normal);
}

#[test]
fn memo_reuse_updates_when_ime_purpose_changes() {
    struct S {
        purpose: crate::ImePurpose,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        // The memoized subtree has a constant dep key, and the caller attaches .ime_purpose(...)
        // to the memo placeholder root; memo_reuse same_el_cold must detect the change.
        let _ = cx;
        let caret = crate::memo("caret-memo", (), || el().key("caret").absolute(12.0, 16.0).size(2.0, 18.0).ime_cursor())
            .ime_purpose(s.purpose);
        el().size(200.0, 100.0).child(caret)
    }

    let mut rt = Runtime::new(S { purpose: crate::ImePurpose::Normal }, view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.core().edit.ime_purpose, crate::ImePurpose::Normal);

    rt.update(|s, tx| { s.purpose = crate::ImePurpose::Terminal; tx.instant(); });
    rt.frame(0.0);
    assert_eq!(rt.core().edit.ime_purpose, crate::ImePurpose::Terminal);

    rt.update(|s, tx| { s.purpose = crate::ImePurpose::Normal; tx.instant(); });
    rt.frame(0.0);
    assert_eq!(rt.core().edit.ime_purpose, crate::ImePurpose::Normal);
}

#[test]
fn private_input_reaches_runtime_memo_and_ime_sync() {
    assert!(el().private_input(false).cold.is_empty(), "private_input(false) must not allocate cold storage");

    struct S {
        private: bool,
        field: TextEdit,
        show_field: bool,
        field_private: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let caret = crate::memo("priv-caret", (), || {
            el().key("caret").absolute(12.0, 16.0).size(2.0, 18.0).ime_cursor()
        })
        .private_input(s.private);
        let mut root = el().size(200.0, 100.0).child(caret);
        if s.show_field {
            root = root.child(
                text_input(&s.field, TextStyle::new(14.0, 400.0))
                    .key("f").size(160.0, 28.0).single_line()
                    .private_input(s.field_private)
                    .on_edit(|st: &mut S| &mut st.field),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        S { private: false, field: TextEdit::default(), show_field: false, field_private: false },
        view, (200.0, 100.0), Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!rt.core().ime_private());

    rt.update(|s, tx| { s.private = true; tx.instant(); });
    rt.frame(0.0);
    assert!(rt.core().ime_private());

    // Focused ordinary text_input overrides a private ime_cursor, and turning it on flips back.
    rt.update(|s, tx| { s.show_field = true; s.field.focused = true; tx.instant(); });
    rt.frame(0.0);
    assert!(!rt.core().ime_private());
    rt.update(|s, tx| { s.field_private = true; tx.instant(); });
    rt.frame(0.0);
    assert!(rt.core().ime_private());
}

/// A field the app lays out (`El::text_geometry`): the input method's area follows the app's
/// lines, not the field's own layout, the clause being converted too; screen readers' caret too.
#[test]
fn a_field_the_app_lays_out_puts_the_input_method_where_its_lines_say() {
    struct S {
        field: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        // "Hello world" as the app draws it: "Hello " on one line, "world" under it, wider apart
        // than the field's own font would set it.
        let lines = vec![
            crate::TextGeometryLine { range: 0..6, rect: [10.0, 5.0, 60.0, 20.0], carets: vec![10.0, 16.0, 22.0, 28.0, 34.0, 40.0, 46.0] },
            crate::TextGeometryLine { range: 6..11, rect: [10.0, 25.0, 50.0, 20.0], carets: vec![10.0, 20.0, 30.0, 40.0, 50.0, 60.0] },
        ];
        col().size(300.0, 200.0).child(text_input(&s.field, TextStyle::new(14.0, 400.0)).key("field").size(200.0, 60.0).on_edit(|s: &mut S| &mut s.field).text_geometry(lines))
    }
    let mut field = TextEdit::new("Hello world".to_string());
    field.set_selection(7, 7);
    let mut rt = Runtime::new(S { field }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.update(|s, _| s.field.focused = true);
    rt.frame(0.0);
    assert_eq!(rt.ime_area, Some([20.0, 25.0, 2.0, 20.0]), "the caret after \"w\", on the app's second line");
    let i = rt.core().focused_index().expect("the field has focus");
    assert_eq!(rt.core().caret_rect_in_tree(i), Some([20.0, 25.0, 1.5, 20.0]));
    // At a line's end: the next line's start.
    rt.update(|s, _| s.field.set_selection(6, 6));
    rt.frame(0.0);
    assert_eq!(rt.ime_area, Some([10.0, 25.0, 2.0, 20.0]));
}

/// The caret of a field the app lays out, under an ancestor drawn shifted (a page in a viewer
/// that moves its content with an offset): where the geometry says on the drawn field, the same
/// place as its input method area. It was on the layout box, 12 points above the drawn line.
#[test]
fn a_field_the_app_lays_out_reports_its_caret_where_it_is_drawn() {
    struct S {
        field: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let lines = vec![crate::TextGeometryLine { range: 0..5, rect: [10.0, 5.0, 50.0, 20.0], carets: vec![10.0, 20.0, 30.0, 40.0, 50.0, 60.0] }];
        let field = text_input(&s.field, TextStyle::new(14.0, 400.0)).key("field").size(200.0, 60.0).on_edit(|s: &mut S| &mut s.field).text_geometry(lines);
        col().size(300.0, 200.0).child(el().key("page").size(300.0, 100.0).offset(0.0, 12.0).child(field))
    }
    let mut field = TextEdit::new("Hello".to_string());
    field.set_selection(2, 2);
    let mut rt = Runtime::new(S { field }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.update(|s, _| s.field.focused = true);
    rt.frame(0.0);
    rt.frame(0.0);
    let area = rt.ime_area.expect("the field's input method area");
    assert_eq!(area, [30.0, 17.0, 2.0, 20.0], "the caret after \"He\", on the field drawn 12 points down");
    let i = rt.core().focused_index().expect("the field has focus");
    assert_eq!(rt.core().caret_rect_in_tree(i), Some([30.0, 17.0, 1.5, 20.0]), "the caret where the geometry and the input method area put it");
}

/// A clause being converted that ends where the app's line breaks: the input method's area
/// spans it on its own line, not the 2-point caret the next line's start would leave.
#[test]
fn a_clause_ending_at_the_apps_line_break_spans_its_line() {
    struct S {
        field: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let lines = vec![
            crate::TextGeometryLine { range: 0..6, rect: [10.0, 5.0, 60.0, 20.0], carets: vec![10.0, 16.0, 22.0, 28.0, 34.0, 40.0, 46.0] },
            crate::TextGeometryLine { range: 6..11, rect: [10.0, 25.0, 50.0, 20.0], carets: vec![10.0, 20.0, 30.0, 40.0, 50.0, 60.0] },
        ];
        col().size(300.0, 200.0).child(text_input(&s.field, TextStyle::new(14.0, 400.0)).key("field").size(200.0, 60.0).on_edit(|s: &mut S| &mut s.field).text_geometry(lines))
    }
    let mut field = TextEdit::new("world".to_string());
    field.set_selection(0, 0);
    let mut rt = Runtime::new(S { field }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.update(|s, _| s.field.focused = true);
    rt.frame(0.0);
    // "Hello " composed before "world", all of it the clause being converted.
    rt.ime(Ime::Enabled);
    rt.ime(Ime::Preedit("Hello ".into(), Some((0, 6)), Vec::new()));
    rt.frame(0.0);
    assert_eq!(rt.ime_area, Some([10.0, 5.0, 36.0, 20.0]), "under the clause, to its line's end");
}

#[test]
fn mouse_down_in_same_app_ime_editor_commits_preedit_before_press_and_sets_reset() {
    #[derive(Default)]
    struct Terminal {
        log: Vec<String>,
    }
    fn term_view(_: &Terminal, _: &mut Cx<Terminal>) -> El {
        el().key("term")
            .size(240.0, 120.0)
            .focusable(true)
            .press_on_down()
            .on_press(|s: &mut Terminal| s.log.push("press".into()))
            .child(el().key("caret").absolute(20.0, 20.0).size(2.0, 18.0).ime_cursor())
    }
    let mut rt = Runtime::new(Terminal::default(), term_view, (240.0, 120.0), Env::new(true, 1.0));
    rt.hooks.on_ime = Some(|s, ev, _| { s.log.push(format!("{ev:?}")); true });
    rt.on_key = Some(|s, ev, _| { s.log.push(format!("key:{:?}", ev.key)); true });
    rt.frame(0.0);

    let (tx, ty) = rt.find("term").unwrap();
    // Focus the custom terminal once so subsequent clicks inside it do not move focus.
    rt.pointer_down(tx, ty);
    rt.pointer_up(tx, ty);
    rt.frame(0.0);
    let focus_gen_before = rt.core().focus_gen();
    rt.core_mut().edit.ime_reset = false;
    rt.state.log.clear();

    // 1. Active App::on_ime preedit + primary mouse-down in the same terminal (no focus move):
    //    commits preedit ahead of on_press, requests host IME reset, and unblocks Enter/Escape.
    rt.ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
    rt.frame(0.0);
    assert!(rt.core().edit.app_ime_composing());
    assert!(!rt.core().edit.ime_reset);

    rt.pointer_down(tx + 12.0, ty + 4.0);
    rt.pointer_up(tx + 12.0, ty + 4.0);
    rt.frame(0.0);
    assert_eq!(rt.core().focus_gen(), focus_gen_before, "click inside same editor must not move focus");
    assert!(!rt.core().edit.app_ime_composing(), "mouse-down must finish AppComposition");
    assert!(rt.core().edit.ime_reset, "finishing App::on_ime preedit must set ime_reset for the host");
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(
        rt.state.log,
        [
            r#"Preedit("か", Some((0, 3)), [])"#,
            r#"Commit("か")"#,
            "press",
            "key:Enter",
        ]
    );

    // 2. Same-turn queued Preedit followed immediately by pointer_down (no intervening frame).
    rt.core_mut().edit.ime_reset = false;
    rt.state.log.clear();
    rt.ime(Ime::Preedit("ね".into(), Some((0, 3)), Vec::new()));
    rt.pointer_down(tx + 4.0, ty + 4.0);
    rt.pointer_up(tx + 4.0, ty + 4.0);
    rt.frame(0.0);
    assert!(!rt.core().edit.app_ime_composing());
    assert!(rt.core().edit.ime_reset);
    assert_eq!(
        rt.state.log,
        [
            r#"Preedit("ね", Some((0, 3)), [])"#,
            r#"Commit("ね")"#,
            "press",
        ]
    );

    // 3. Same-turn Preedit + Commit + pointer_down (e.g. macOS WinitView flushing marked text
    //    before MouseInput) must not double-commit or request a spurious ime_reset.
    rt.core_mut().edit.ime_reset = false;
    rt.state.log.clear();
    rt.ime(Ime::Preedit("ほ".into(), Some((0, 3)), Vec::new()));
    rt.ime(Ime::Preedit(String::new(), None, Vec::new()));
    rt.ime(Ime::Commit("帆".into()));
    rt.pointer_down(tx + 6.0, ty + 4.0);
    rt.pointer_up(tx + 6.0, ty + 4.0);
    rt.frame(0.0);
    assert!(!rt.core().edit.ime_reset, "already-committed preedit must not request redundant reset");
    assert_eq!(
        rt.state.log,
        [
            r#"Preedit("ほ", Some((0, 3)), [])"#,
            r#"Preedit("", None, [])"#,
            r#"Commit("帆")"#,
            "press",
        ]
    );

    // 4. Idle click with no active composition emits no Commit and leaves ime_reset clear.
    rt.state.log.clear();
    rt.pointer_down(tx + 8.0, ty + 4.0);
    rt.pointer_up(tx + 8.0, ty + 4.0);
    rt.frame(0.0);
    assert!(!rt.core().edit.ime_reset);
    assert_eq!(rt.state.log, ["press"]);
}

#[test]
fn right_click_middle_click_and_preserve_focus_finish_app_and_field_compositions() {
    #[derive(Default)]
    struct Page {
        field: TextEdit,
        log: Vec<String>,
        keep_clicks: usize,
    }
    fn page_view(s: &Page, _: &mut Cx<Page>) -> El {
        col().size(320.0, 220.0).children([
            text_input(&s.field, TextStyle::new(14.0, 400.0))
                .key("field")
                .size(200.0, 36.0)
                .on_edit(|s: &mut Page| &mut s.field),
            el().key("keep")
                .size(120.0, 36.0)
                .preserve_focus_on_press(true)
                .on_press(|s: &mut Page| s.keep_clicks += 1),
            el().key("editor")
                .size(200.0, 60.0)
                .hit()
                .child(el().key("caret").absolute(12.0, 12.0).size(2.0, 18.0).ime_cursor()),
        ])
    }
    let mut rt = Runtime::new(Page::default(), page_view, (320.0, 220.0), Env::new(true, 1.0));
    rt.hooks.on_ime = Some(|s, ev, _| { s.log.push(format!("{ev:?}")); true });
    rt.frame(0.0);

    let (fx, fy) = rt.find("field").unwrap();
    let (kx, ky) = rt.find("keep").unwrap();
    let (ex, ey) = rt.find("editor").unwrap();

    // Right-click inside custom App::on_ime editor commits preedit and sets ime_reset.
    rt.ime(Ime::Preedit("あ".into(), Some((0, 3)), Vec::new()));
    rt.frame(0.0);
    rt.core_mut().edit.ime_reset = false;
    rt.secondary_down(ex, ey);
    rt.secondary_up(ex, ey);
    rt.frame(0.0);
    assert!(!rt.core().edit.app_ime_composing());
    assert!(rt.core().edit.ime_reset);
    assert_eq!(rt.state.log.last().map(String::as_str), Some(r#"Commit("あ")"#));

    // Middle-click inside custom App::on_ime editor commits preedit and sets ime_reset.
    rt.ime(Ime::Preedit("い".into(), Some((0, 3)), Vec::new()));
    rt.frame(0.0);
    rt.core_mut().edit.ime_reset = false;
    rt.button_down(ex, ey, crate::PointerButton::Middle);
    rt.button_up(ex, ey, crate::PointerButton::Middle);
    rt.frame(0.0);
    assert!(!rt.core().edit.app_ime_composing());
    assert!(rt.core().edit.ime_reset);
    assert_eq!(rt.state.log.last().map(String::as_str), Some(r#"Commit("い")"#));

    // Clicking a preserve_focus_on_press button finishes App::on_ime preedit.
    rt.ime(Ime::Preedit("う".into(), Some((0, 3)), Vec::new()));
    rt.frame(0.0);
    rt.core_mut().edit.ime_reset = false;
    rt.pointer_down(kx, ky);
    rt.pointer_up(kx, ky);
    rt.frame(0.0);
    assert!(!rt.core().edit.app_ime_composing());
    assert!(rt.core().edit.ime_reset);
    assert_eq!(rt.state.keep_clicks, 1);
    assert_eq!(rt.state.log.last().map(String::as_str), Some(r#"Commit("う")"#));

    // Clicking empty space below the children finishes App::on_ime preedit.
    rt.ime(Ime::Preedit("え".into(), Some((0, 3)), Vec::new()));
    rt.frame(0.0);
    rt.core_mut().edit.ime_reset = false;
    rt.pointer_down(300.0, 205.0);
    rt.pointer_up(300.0, 205.0);
    rt.frame(0.0);
    assert!(!rt.core().edit.app_ime_composing());
    assert!(rt.core().edit.ime_reset);
    assert_eq!(rt.state.log.last().map(String::as_str), Some(r#"Commit("え")"#));

    // Built-in text_input: right-click, middle-click, and preserve_focus_on_press all commit
    // preedit and request ime_reset while keeping field focus on preserve_focus_on_press.
    rt.pointer_down(fx, fy);
    rt.pointer_up(fx, fy);
    rt.frame(0.0);
    assert!(rt.state.field.focused);

    rt.ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
    rt.frame(0.0);
    rt.core_mut().edit.ime_reset = false;
    rt.secondary_down(fx, fy);
    rt.frame(0.0);
    assert_eq!(rt.state.field.preedit(), None, "right mouse-down itself commits field preedit");
    assert_eq!(rt.state.field.text, "か");
    assert!(rt.core().edit.ime_reset);
    // Release off the field so no fallback context menu modal interferes with the next step.
    rt.secondary_up(300.0, 205.0);
    rt.frame(0.0);

    rt.ime(Ime::Preedit("き".into(), Some((0, 3)), Vec::new()));
    rt.frame(0.0);
    rt.core_mut().edit.ime_reset = false;
    rt.pointer_down(kx, ky);
    rt.pointer_up(kx, ky);
    rt.frame(0.0);
    assert!(rt.state.field.focused, "preserve_focus_on_press keeps the field focused");
    assert_eq!(rt.state.field.preedit(), None);
    assert_eq!(rt.state.field.text, "かき");
    assert!(rt.core().edit.ime_reset);
    assert_eq!(rt.state.keep_clicks, 2);

    rt.ime(Ime::Preedit("く".into(), Some((0, 3)), Vec::new()));
    rt.frame(0.0);
    rt.core_mut().edit.ime_reset = false;
    rt.button_down(ex, ey, crate::PointerButton::Middle);
    rt.button_up(ex, ey, crate::PointerButton::Middle);
    rt.frame(0.0);
    assert_eq!(rt.state.field.preedit(), None);
    assert_eq!(rt.state.field.text, "かきく");
    assert!(rt.core().edit.ime_reset);
}

/// IME candidate area positioning in a standard `text_input` with display transforms
/// (`.conceal` and expanding `.replace_range`) uses `display_preedit_start()`, not the raw
/// model caret byte offset `range().0`.
#[test]
fn ime_area_uses_display_preedit_start_with_conceal_and_replace_range() {
    struct S {
        field: TextEdit,
        expand: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let field = text_input(&s.field, TextStyle::new(14.0, 400.0))
            .key("field")
            .size(320.0, 30.0)
            .on_edit(|s: &mut S| &mut s.field);
        let field = if s.expand {
            field.replace_range(0..1, "LONG_PREFIX")
        } else {
            field.conceal([0..2])
        };
        col().size(360.0, 120.0).child(field)
    }

    // 1. Concealed prefix ("AB" hidden from "ABCD", caret at model byte 4, preedit "xy" -> "CDxy").
    let mut field = TextEdit::new("ABCD".to_string());
    field.focused = true;
    field.set_caret(4);
    let mut rt = Runtime::new(S { field, expand: false }, view, (360.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.ime(Ime::Enabled);
    rt.ime(Ime::Preedit("xy".into(), Some((0, 2)), vec![crate::Clause::new(0..2).target()]));
    rt.frame(0.0);

    let field_x = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("field")).unwrap().rect[0];
    let node = rt.core().tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("field")).unwrap();
    let inp = node.input.as_ref().unwrap();
    assert_eq!(node.text().unwrap().display_str(Some(inp)), "CDxy");
    assert_eq!(inp.edit.display_preedit_start(), 2);
    let layout = node.text_layout().unwrap().view();
    let x_start = field_x + layout.caret(2, inp.edit.affinity, 0.0).x0;
    let x_end = field_x + layout.caret(4, inp.edit.affinity, 0.0).x0;
    let expected_w = x_end - x_start;
    let area = rt.ime_area.expect("ime_area during concealed preedit");
    assert!(expected_w > 4.0, "expected non-trivial clause width for \"xy\", got {expected_w}");
    assert!(
        (area[0] - x_start).abs() < 0.5,
        "concealed ime_area.x must start at display byte 2 (after \"CD\"), got {area:?}, expected x={x_start}"
    );
    assert!(
        (area[2] - expected_w).abs() < 0.5,
        "concealed ime_area.w must span \"xy\" rather than fallback 2.0, got {area:?}, expected w={expected_w}"
    );

    // 2. Expanding replacement ("A" -> "LONG_PREFIX" in "ABCD", caret at model byte 4 -> "LONG_PREFIXBCDxy").
    rt.update(|s, _| s.expand = true);
    rt.frame(0.0);

    let field_x = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("field")).unwrap().rect[0];
    let node = rt.core().tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("field")).unwrap();
    let inp = node.input.as_ref().unwrap();
    assert_eq!(node.text().unwrap().display_str(Some(inp)), "LONG_PREFIXBCDxy");
    assert_eq!(inp.edit.display_preedit_start(), 14);
    let layout = node.text_layout().unwrap().view();
    let x_model = field_x + layout.caret(4, inp.edit.affinity, 0.0).x0;
    let x_start = field_x + layout.caret(14, inp.edit.affinity, 0.0).x0;
    let x_end = field_x + layout.caret(16, inp.edit.affinity, 0.0).x0;
    let expected_w = x_end - x_start;
    let area = rt.ime_area.expect("ime_area during replace_range preedit");
    assert!(x_start > x_model, "display_preedit_start must sit past expanded replacement");
    assert!(
        (area[0] - x_start).abs() < 0.5,
        "replace_range ime_area.x must start at display byte 14, got {area:?}, expected x={x_start}"
    );
    assert!(
        (area[2] - expected_w).abs() < 0.5,
        "replace_range ime_area.w must span \"xy\", got {area:?}, expected w={expected_w}"
    );
}

/// IME candidate area positioning in an `El::text_geometry` field with concealed prefix bytes
/// maps the target clause from `display_preedit_start()` onto the app's `TextGeometryLine` carets.
#[test]
fn ime_area_text_geometry_uses_display_preedit_start_with_conceal() {
    struct S {
        field: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        // Displayed text during composition is "CDxy" ("AB" concealed from "ABCD", caret at 4).
        let lines = vec![crate::TextGeometryLine {
            range: 0..4,
            rect: [10.0, 5.0, 56.0, 20.0],
            carets: vec![10.0, 20.0, 30.0, 48.0, 66.0],
        }];
        col().size(300.0, 120.0).child(
            text_input(&s.field, TextStyle::new(14.0, 400.0))
                .key("field")
                .size(200.0, 40.0)
                .conceal([0..2])
                .on_edit(|s: &mut S| &mut s.field)
                .text_geometry(lines),
        )
    }

    let mut field = TextEdit::new("ABCD".to_string());
    field.focused = true;
    field.set_caret(4);
    let mut rt = Runtime::new(S { field }, view, (300.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.ime(Ime::Enabled);
    rt.ime(Ime::Preedit("xy".into(), Some((0, 2)), vec![crate::Clause::new(0..2).target()]));
    rt.frame(0.0);

    // Target clause "xy" sits at display bytes 2..4 -> carets[2]=30.0 to carets[4]=66.0 (width 36.0).
    assert_eq!(rt.ime_area, Some([30.0, 5.0, 36.0, 20.0]));
}

/// A double-click's word as selected: on Windows with the space after it (`selectable::with_trailing_space`).
fn w(word: &str) -> String {
    if cfg!(target_os = "windows") { format!("{word} ") } else { word.to_owned() }
}
