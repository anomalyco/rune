//! Host-runnable unit tests for iOS `UITextInputTraits` overrides (`El::autocapitalize` and
//! `El::autocorrect`), secure-field clamping, trait equality, and deferred `reloadInputViews`.

use crate::edit::TextEdit;
use crate::{
    Autocapitalize, Cx, El, Env, InputMode, Runtime, TextStyle, TouchPhase, col, text_input,
};

use super::session::{SessionEffect, SessionManager, sample_runtime};
use super::traits::{
    TextTraits, UI_KEYBOARD_TYPE_DEFAULT, UI_KEYBOARD_TYPE_EMAIL_ADDRESS,
    UI_TEXT_AUTOCAPITALIZATION_ALL_CHARACTERS, UI_TEXT_AUTOCAPITALIZATION_NONE,
    UI_TEXT_AUTOCAPITALIZATION_SENTENCES, UI_TEXT_AUTOCAPITALIZATION_WORDS,
    UI_TEXT_AUTOCORRECTION_DEFAULT, UI_TEXT_AUTOCORRECTION_NO, UI_TEXT_AUTOCORRECTION_YES,
    UI_TEXT_SMART_DEFAULT, UI_TEXT_SMART_NO, UI_TEXT_SPELL_CHECKING_DEFAULT,
    UI_TEXT_SPELL_CHECKING_NO, UI_TEXT_SPELL_CHECKING_YES,
};

const ALL_MODES: [InputMode; 8] = [
    InputMode::Text,
    InputMode::Email,
    InputMode::Url,
    InputMode::Search,
    InputMode::Numeric,
    InputMode::Decimal,
    InputMode::Tel,
    InputMode::None,
];

#[test]
fn ios_autocapitalize_and_autocorrect_defaults_and_overrides() {
    for mode in ALL_MODES {
        for single_line in [false, true] {
            for secure in [false, true] {
                assert_eq!(
                    TextTraits::from_field_with_overrides(
                        mode, single_line, secure, false, None, None, None, None,
                    ),
                    TextTraits::from_field(mode, single_line, secure, false, None, None),
                    "unset overrides must preserve defaults for {mode:?} single={single_line} secure={secure}",
                );
            }
        }
    }

    for (cap, expected) in [
        (Autocapitalize::None, UI_TEXT_AUTOCAPITALIZATION_NONE),
        (Autocapitalize::Words, UI_TEXT_AUTOCAPITALIZATION_WORDS),
        (Autocapitalize::Sentences, UI_TEXT_AUTOCAPITALIZATION_SENTENCES),
        (Autocapitalize::Characters, UI_TEXT_AUTOCAPITALIZATION_ALL_CHARACTERS),
    ] {
        let t = TextTraits::from_field_with_overrides(
            InputMode::Text, true, false, false, None, None, Some(cap), None,
        )
        .unwrap();
        assert_eq!(t.keyboard_type, UI_KEYBOARD_TYPE_DEFAULT);
        assert_eq!(t.autocapitalization_type, expected, "unexpected cap for {cap:?}");
        assert_eq!(t.autocorrection_type, UI_TEXT_AUTOCORRECTION_DEFAULT);
        assert_eq!(t.spell_checking_type, UI_TEXT_SPELL_CHECKING_DEFAULT);
        assert_eq!(t.smart_quotes_type, UI_TEXT_SMART_DEFAULT);
    }

    let off = TextTraits::from_field_with_overrides(
        InputMode::Text, true, false, false, None, None, None, Some(false),
    )
    .unwrap();
    assert_eq!(off.autocapitalization_type, UI_TEXT_AUTOCAPITALIZATION_SENTENCES);
    assert_eq!(off.autocorrection_type, UI_TEXT_AUTOCORRECTION_NO);
    assert_eq!(off.spell_checking_type, UI_TEXT_SPELL_CHECKING_NO);
    assert_eq!(off.smart_quotes_type, UI_TEXT_SMART_NO);
    assert_eq!(off.smart_dashes_type, UI_TEXT_SMART_NO);
    assert_eq!(off.smart_insert_delete_type, UI_TEXT_SMART_NO);

    let on_email = TextTraits::from_field_with_overrides(
        InputMode::Email,
        true,
        false,
        false,
        None,
        None,
        Some(Autocapitalize::Words),
        Some(true),
    )
    .unwrap();
    assert_eq!(on_email.keyboard_type, UI_KEYBOARD_TYPE_EMAIL_ADDRESS);
    assert_eq!(on_email.autocapitalization_type, UI_TEXT_AUTOCAPITALIZATION_WORDS);
    assert_eq!(on_email.autocorrection_type, UI_TEXT_AUTOCORRECTION_YES);
    assert_eq!(on_email.spell_checking_type, UI_TEXT_SPELL_CHECKING_YES);
    assert_eq!(on_email.smart_quotes_type, UI_TEXT_SMART_DEFAULT);
    assert_eq!(on_email.smart_dashes_type, UI_TEXT_SMART_DEFAULT);
    assert_eq!(on_email.smart_insert_delete_type, UI_TEXT_SMART_DEFAULT);

    assert_eq!(
        TextTraits::from_field_with_overrides(
            InputMode::None,
            true,
            false,
            false,
            None,
            None,
            Some(Autocapitalize::Characters),
            Some(true),
        ),
        None,
    );
}

#[test]
fn ios_secure_fields_clamp_autocapitalize_and_autocorrect() {
    for mode in ALL_MODES {
        if matches!(mode, InputMode::None) {
            continue;
        }
        for cap in [
            None,
            Some(Autocapitalize::None),
            Some(Autocapitalize::Words),
            Some(Autocapitalize::Sentences),
            Some(Autocapitalize::Characters),
        ] {
            for corr in [None, Some(false), Some(true)] {
                let t = TextTraits::from_field_with_overrides(
                    mode, true, true, false, None, None, cap, corr,
                )
                .unwrap();
                assert!(t.secure_text_entry);
                assert_eq!(t.autocapitalization_type, UI_TEXT_AUTOCAPITALIZATION_NONE);
                assert_eq!(t.autocorrection_type, UI_TEXT_AUTOCORRECTION_NO);
                assert_eq!(t.spell_checking_type, UI_TEXT_SPELL_CHECKING_NO);
                assert_eq!(t.smart_quotes_type, UI_TEXT_SMART_NO);
                assert_eq!(t.smart_dashes_type, UI_TEXT_SMART_NO);
                assert_eq!(t.smart_insert_delete_type, UI_TEXT_SMART_NO);
            }
        }
    }
}

#[test]
fn ios_editing_objc_bridge_forwards_autocap_and_autocorrect_selectors() {
    let src = include_str!("input/editing.rs");
    for selector in [
        "sel!(autocorrectionType)",
        "sel!(autocapitalizationType)",
        "sel!(spellCheckingType)",
        "sel!(smartQuotesType)",
        "sel!(smartDashesType)",
        "sel!(smartInsertDeleteType)",
    ] {
        assert!(src.contains(selector), "editing.rs must register {selector}");
    }
}

struct UserForm {
    user: TextEdit,
    cap: Option<Autocapitalize>,
    corr: Option<bool>,
}

fn user_view(s: &UserForm, _: &mut Cx<UserForm>) -> El {
    let mut field = text_input(&s.user, TextStyle::new(16.0, 400.0))
        .key("user")
        .label("Username")
        .size(260.0, 40.0)
        .single_line()
        .on_edit(|st: &mut UserForm| &mut st.user);
    if let Some(cap) = s.cap {
        field = field.autocapitalize(cap);
    }
    if let Some(corr) = s.corr {
        field = field.autocorrect(corr);
    }
    col().size(320.0, 120.0).child(field)
}

fn tap(rt: &mut Runtime<UserForm>, id: u64, key: &str, t: f64) {
    let (x, y) = rt.find(key).unwrap();
    rt.touch(id, TouchPhase::Started, x, y, t);
    rt.frame(0.016);
    rt.touch(id, TouchPhase::Ended, x, y, t + 0.04);
    rt.frame(0.016);
}

#[test]
fn ios_session_reloads_and_defers_autocap_autocorrect_during_composition() {
    let mut rt = Runtime::new(
        UserForm {
            user: TextEdit::default(),
            cap: Some(Autocapitalize::None),
            corr: Some(false),
        },
        user_view,
        (320.0, 120.0),
        Env::new(true, 3.0),
    );
    rt.frame(0.0);
    let mut mgr = SessionManager::default();

    tap(&mut rt, 1, "user", 0.0);
    let out1 = mgr.sync(sample_runtime(rt.core_mut()));
    assert!(matches!(
        out1.effects.as_slice(),
        [SessionEffect::OpenResponder { traits, .. }]
            if traits.keyboard_type == UI_KEYBOARD_TYPE_DEFAULT
                && traits.autocapitalization_type == UI_TEXT_AUTOCAPITALIZATION_NONE
                && traits.autocorrection_type == UI_TEXT_AUTOCORRECTION_NO
                && traits.spell_checking_type == UI_TEXT_SPELL_CHECKING_NO
                && traits.smart_quotes_type == UI_TEXT_SMART_NO
    ));
    let id = mgr.active().unwrap().id;

    rt.update(|s, _| {
        s.cap = Some(Autocapitalize::Words);
        s.corr = Some(true);
    });
    rt.frame(0.016);
    let out2 = mgr.sync(sample_runtime(rt.core_mut()));
    assert!(matches!(
        out2.effects.as_slice(),
        [SessionEffect::ReloadTraits { id: sid, traits }]
            if *sid == id
                && traits.autocapitalization_type == UI_TEXT_AUTOCAPITALIZATION_WORDS
                && traits.autocorrection_type == UI_TEXT_AUTOCORRECTION_YES
                && traits.spell_checking_type == UI_TEXT_SPELL_CHECKING_YES
    ));

    let comp = mgr
        .mutate(id, |d| d.set_marked_text("abc", (3, 0)))
        .expect("active session must accept set_marked_text");
    for edit in comp.edits {
        rt.core_mut().queue_keyboard_edit(comp.target.clone(), edit);
    }
    rt.frame(0.016);
    assert!(mgr.sync(sample_runtime(rt.core_mut())).effects.is_empty());

    rt.update(|s, _| {
        s.cap = Some(Autocapitalize::Characters);
        s.corr = Some(false);
    });
    rt.frame(0.016);
    let out3 = mgr.sync(sample_runtime(rt.core_mut()));
    assert!(
        !out3
            .effects
            .iter()
            .any(|e| matches!(e, SessionEffect::ReloadTraits { .. })),
        "ReloadTraits must be deferred during active composition: {:?}",
        out3.effects,
    );

    let outcome = mgr.mutate(id, |d| d.unmark_text()).unwrap();
    assert!(matches!(
        outcome.reload_traits,
        Some((sid, traits))
            if sid == id
                && traits.autocapitalization_type == UI_TEXT_AUTOCAPITALIZATION_ALL_CHARACTERS
                && traits.autocorrection_type == UI_TEXT_AUTOCORRECTION_NO
    ));
}
