use super::{ImeStep, ImeSync, ime_core, ime_sync_step, winit_ime_purpose};
use crate::{Cx, El, Env, Ime, ImePurpose, Runtime, TextEdit, TextStyle, col, el, text_input};

#[test]
fn ime_sync_publishes_terminal_purpose_once_and_restores_normal_on_field_focus() {
    #[derive(Default)]
    struct S {
        caret_x: f32,
        field: TextEdit,
        purpose: ImePurpose,
        show_caret: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(240.0, 120.0)
            .child(
                text_input(&s.field, TextStyle::new(14.0, 400.0))
                    .key("field")
                    .label("Field")
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut S| &mut s.field),
            )
            .children(s.show_caret.then(|| {
                el().key("caret")
                    .absolute(s.caret_x, 40.0)
                    .size(2.0, 18.0)
                    .ime_cursor()
                    .ime_purpose(s.purpose)
            }))
    }

    let mut rt = Runtime::new(
        S { caret_x: 16.0, purpose: ImePurpose::Terminal, show_caret: true, ..Default::default() },
        view,
        (240.0, 120.0),
        Env::default(),
    );
    rt.frame(0.0);

    let mut ime = ImeSync::default();
    let first = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert_eq!(
        first,
        ImeStep {
            cancel: false,
            set_allowed: Some(true),
            set_purpose: Some(ImePurpose::Terminal),
            cursor_area: Some([16.0, 40.0, 2.0, 18.0]),
        }
    );

    // Unchanged subsequent frames do not resend set_ime_purpose or cursor area.
    rt.frame(0.0);
    assert_eq!(
        ime_sync_step(rt.core_mut(), &mut ime, true),
        ImeStep { cancel: false, set_allowed: None, set_purpose: None, cursor_area: None }
    );

    // Moving the terminal caret sends only the new cursor area, not set_ime_purpose.
    rt.update(|s, tx| { s.caret_x = 48.0; tx.instant(); });
    rt.frame(0.0);
    assert_eq!(
        ime_sync_step(rt.core_mut(), &mut ime, true),
        ImeStep {
            cancel: false,
            set_allowed: None,
            set_purpose: None,
            cursor_area: Some([48.0, 40.0, 2.0, 18.0]),
        }
    );

    // Focusing an ordinary text field while IME stays enabled restores Normal once.
    let (fx, fy) = rt.find("field").unwrap();
    rt.pointer_down(fx, fy);
    rt.pointer_up(fx, fy);
    rt.frame(0.0);
    let to_field = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert_eq!(to_field.set_purpose, Some(ImePurpose::Normal));
    assert!(to_field.cursor_area.is_some());
    assert!(ime.is_enabled());

    // Subsequent unchanged frames on the ordinary field do not resend Normal.
    rt.frame(0.0);
    assert_eq!(
        ime_sync_step(rt.core_mut(), &mut ime, true),
        ImeStep { cancel: false, set_allowed: None, set_purpose: None, cursor_area: None }
    );

    // Returning focus to the terminal caret publishes Terminal again once.
    rt.update(|s, _| { s.field.focused = false; });
    rt.frame(0.0);
    let back = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert_eq!(back.set_purpose, Some(ImePurpose::Terminal));
    assert_eq!(back.cursor_area, Some([48.0, 40.0, 2.0, 18.0]));
    assert!(ime.is_enabled());

    rt.frame(0.0);
    assert_eq!(
        ime_sync_step(rt.core_mut(), &mut ime, true),
        ImeStep { cancel: false, set_allowed: None, set_purpose: None, cursor_area: None }
    );
}

#[test]
fn ime_sync_switches_purpose_while_ime_stays_enabled_without_reset() {
    struct S {
        purpose: Option<ImePurpose>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut caret = el().key("caret").absolute(20.0, 20.0).size(2.0, 18.0).ime_cursor();
        if let Some(p) = s.purpose {
            caret = caret.ime_purpose(p);
        }
        el().size(200.0, 100.0).child(caret)
    }

    // Ordinary ime_cursor() defaults to Normal and emits no redundant set_purpose on first enable.
    let mut rt = Runtime::new(S { purpose: None }, view, (200.0, 100.0), Env::default());
    rt.frame(0.0);
    let mut ime = ImeSync::default();
    assert_eq!(
        ime_sync_step(rt.core_mut(), &mut ime, true),
        ImeStep {
            cancel: false,
            set_allowed: Some(true),
            set_purpose: None,
            cursor_area: Some([20.0, 20.0, 2.0, 18.0]),
        }
    );

    // Switching Normal -> Terminal -> Password -> Normal while IME stays enabled without ime_reset.
    for next in [ImePurpose::Terminal, ImePurpose::Password, ImePurpose::Normal] {
        rt.update(|s, tx| { s.purpose = Some(next); tx.instant(); });
        rt.frame(0.0);
        assert_eq!(
            ime_sync_step(rt.core_mut(), &mut ime, true),
            ImeStep {
                cancel: false,
                set_allowed: None,
                set_purpose: Some(next),
                cursor_area: None,
            }
        );
        rt.frame(0.0);
        assert_eq!(
            ime_sync_step(rt.core_mut(), &mut ime, true),
            ImeStep { cancel: false, set_allowed: None, set_purpose: None, cursor_area: None }
        );
    }
}

#[test]
fn ime_sync_clear_resyncs_purpose_after_terminal_and_keeps_composition_working() {
    struct S {
        purpose: ImePurpose,
        heard: Vec<Ime>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        el().size(200.0, 100.0).child(
            el().key("caret")
                .absolute(10.0, 12.0)
                .size(2.0, 18.0)
                .ime_cursor()
                .ime_purpose(s.purpose),
        )
    }
    let mut rt = Runtime::new(
        S { purpose: ImePurpose::Terminal, heard: Vec::new() },
        view,
        (200.0, 100.0),
        Env::default(),
    );
    rt.hooks.on_ime = Some(|s, ime, _| { s.heard.push(ime.clone()); true });
    rt.frame(0.0);

    let mut ime = ImeSync::default();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert_eq!(step.set_purpose, Some(ImePurpose::Terminal));

    // IME composition (Preedit + Commit) works normally while Terminal purpose is active and
    // does not re-emit set_purpose.
    ime_core(rt.core_mut(), None, Ime::Preedit("に".into(), Some((0, 3)), Vec::new()));
    ime_core(rt.core_mut(), None, Ime::Commit("日".into()));
    rt.frame(0.0);
    assert_eq!(
        ime_sync_step(rt.core_mut(), &mut ime, true),
        ImeStep { cancel: false, set_allowed: None, set_purpose: None, cursor_area: None }
    );
    assert_eq!(
        rt.state.heard,
        vec![
            Ime::Preedit("に".into(), Some((0, 3)), Vec::new()),
            Ime::Commit("日".into()),
        ]
    );

    // Blur/recreation clear() after Terminal invalidates the cached purpose so returning to Normal
    // explicitly restores Normal on the window.
    ime.clear();
    rt.update(|s, tx| { s.purpose = ImePurpose::Normal; tx.instant(); });
    rt.frame(0.0);
    let after_clear = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert_eq!(after_clear.set_allowed, Some(true));
    assert_eq!(after_clear.set_purpose, Some(ImePurpose::Normal));

    // Clear() when the cached purpose is already Normal avoids a redundant Normal send on refocus.
    ime.clear();
    let refocus_normal = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert_eq!(refocus_normal.set_allowed, Some(true));
    assert_eq!(refocus_normal.set_purpose, None);
}

#[test]
fn winit_ime_purpose_maps_all_variants() {
    assert_eq!(winit_ime_purpose(ImePurpose::Normal), winit::window::ImePurpose::Normal);
    assert_eq!(winit_ime_purpose(ImePurpose::Password), winit::window::ImePurpose::Password);
    assert_eq!(winit_ime_purpose(ImePurpose::Terminal), winit::window::ImePurpose::Terminal);
}
