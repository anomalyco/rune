//! Host-runnable unit tests for iOS `UITextContentType` (`El::autofill`) mapping, trait
//! equality, deferred `reloadInputViews` invalidation, and responder rotation.

use crate::edit::TextEdit;
use crate::{Autofill, Cx, El, Env, ImePurpose, InputMode, Runtime, TextStyle, TouchPhase, col, text_input};

use super::session::{SessionEffect, SessionManager, sample_runtime};
use super::traits::{TextTraits, UI_KEYBOARD_TYPE_NUMBER_PAD, ui_text_content_type_symbol};

const ALL_VARIANTS: [(Autofill, Option<&str>); 14] = [
    (Autofill::Off, None),
    (Autofill::Username, Some("UITextContentTypeUsername")),
    (Autofill::Email, Some("UITextContentTypeEmailAddress")),
    (Autofill::CurrentPassword, Some("UITextContentTypePassword")),
    (Autofill::NewPassword, Some("UITextContentTypeNewPassword")),
    (Autofill::OneTimeCode, Some("UITextContentTypeOneTimeCode")),
    (Autofill::Name, Some("UITextContentTypeName")),
    (Autofill::GivenName, Some("UITextContentTypeGivenName")),
    (Autofill::FamilyName, Some("UITextContentTypeFamilyName")),
    (Autofill::Organization, Some("UITextContentTypeOrganizationName")),
    (Autofill::Tel, Some("UITextContentTypeTelephoneNumber")),
    (Autofill::Url, Some("UITextContentTypeURL")),
    (Autofill::StreetAddress, Some("UITextContentTypeFullStreetAddress")),
    (Autofill::PostalCode, Some("UITextContentTypePostalCode")),
];

#[test]
fn ios_autofill_maps_every_variant_and_none() {
    let none = TextTraits::from_field(InputMode::Numeric, true, false, false, None, None).unwrap();
    assert_eq!(none.autofill, None);
    assert_eq!(none.text_content_type_symbol(), None);

    for (variant, expected_symbol) in ALL_VARIANTS {
        assert_eq!(
            ui_text_content_type_symbol(variant),
            expected_symbol,
            "unexpected UIKit symbol for {variant:?}",
        );
        let plain =
            TextTraits::from_field(InputMode::Text, true, false, false, None, Some(variant))
                .unwrap();
        assert_eq!(plain.autofill, Some(variant));
        assert_eq!(plain.text_content_type_symbol(), expected_symbol);

        // Secure fields must also preserve autofill (passwords and secure OTPs).
        let secure =
            TextTraits::from_field(InputMode::Numeric, true, true, false, None, Some(variant))
                .unwrap();
        assert!(secure.secure_text_entry);
        assert_eq!(secure.autofill, Some(variant));
        assert_eq!(secure.text_content_type_symbol(), expected_symbol);
    }

    // InputMode::None still suppresses the soft keyboard even with an autofill hint.
    assert_eq!(
        TextTraits::from_field(
            InputMode::None,
            true,
            false,
            false,
            None,
            Some(Autofill::OneTimeCode),
        ),
        None,
    );

    // App-owned ime_cursor editors leave autofill unset.
    for purpose in [ImePurpose::Normal, ImePurpose::Password, ImePurpose::Terminal] {
        assert_eq!(TextTraits::for_app(purpose).autofill, None);
        assert_eq!(TextTraits::for_app(purpose).text_content_type_symbol(), None);
    }
}

#[test]
fn ios_traits_equality_detects_autofill_changes() {
    let plain_num =
        TextTraits::from_field(InputMode::Numeric, true, false, false, None, None).unwrap();
    let otp_num = TextTraits::from_field(
        InputMode::Numeric,
        true,
        false,
        false,
        None,
        Some(Autofill::OneTimeCode),
    )
    .unwrap();
    let off_num =
        TextTraits::from_field(InputMode::Numeric, true, false, false, None, Some(Autofill::Off))
            .unwrap();

    assert_eq!(otp_num.keyboard_type, UI_KEYBOARD_TYPE_NUMBER_PAD);
    assert_ne!(plain_num, otp_num);
    assert_ne!(plain_num, off_num);
    assert_ne!(otp_num, off_num);
    assert_eq!(
        otp_num,
        TextTraits::from_field(
            InputMode::Numeric,
            true,
            false,
            false,
            None,
            Some(Autofill::OneTimeCode),
        )
        .unwrap(),
    );
}

#[test]
fn ios_editing_objc_bridge_links_every_mapped_content_type_symbol() {
    let src = include_str!("input/editing.rs");
    assert!(src.contains("sel!(textContentType)"));
    for (_, symbol) in ALL_VARIANTS {
        if let Some(sym) = symbol {
            let decl = format!("static {sym}: &'static NSString;");
            assert!(
                src.contains(&decl),
                "editing.rs must link UIKit extern static `{sym}`",
            );
            assert!(
                src.contains(&format!("Some({sym})")),
                "editing.rs must return `Some({sym})` from ti_text_content_type",
            );
        }
    }
}

struct OtpForm {
    plain_num: TextEdit,
    otp: TextEdit,
    otp_hint: Option<Autofill>,
}

fn otp_view(s: &OtpForm, _: &mut Cx<OtpForm>) -> El {
    let style = TextStyle::new(16.0, 400.0);
    let plain_field = text_input(&s.plain_num, style)
        .key("plain")
        .label("Plain number")
        .size(260.0, 40.0)
        .single_line()
        .input_mode(InputMode::Numeric)
        .on_edit(|st: &mut OtpForm| &mut st.plain_num);
    let mut otp_field = text_input(&s.otp, style)
        .key("otp")
        .label("Verification code")
        .size(260.0, 40.0)
        .single_line()
        .input_mode(InputMode::Numeric)
        .on_edit(|st: &mut OtpForm| &mut st.otp);
    if let Some(hint) = s.otp_hint {
        otp_field = otp_field.autofill(hint);
    }
    col().size(320.0, 200.0).gap(12.0).child(plain_field).child(otp_field)
}

fn tap(rt: &mut Runtime<OtpForm>, id: u64, key: &str, t: f64) {
    let (x, y) = rt.find(key).unwrap();
    rt.touch(id, TouchPhase::Started, x, y, t);
    rt.frame(0.016);
    rt.touch(id, TouchPhase::Ended, x, y, t + 0.04);
    rt.frame(0.016);
}

#[test]
fn ios_session_manager_rotates_on_focus_switch_and_reloads_on_dynamic_autofill_change() {
    let state = OtpForm {
        plain_num: TextEdit::default(),
        otp: TextEdit::default(),
        otp_hint: Some(Autofill::OneTimeCode),
    };
    let mut rt = Runtime::new(state, otp_view, (320.0, 200.0), Env::new(true, 3.0));
    rt.frame(0.0);
    let mut mgr = SessionManager::default();

    // 1. Focus plain numeric field -> autofill = None.
    tap(&mut rt, 1, "plain", 0.0);
    let out1 = mgr.sync(sample_runtime(rt.core_mut()));
    assert!(matches!(
        out1.effects.as_slice(),
        [SessionEffect::OpenResponder { traits, .. }] if traits.autofill.is_none()
    ));
    let id1 = mgr.active().unwrap().id;

    // 2. Focus OTP numeric field -> retires old responder and opens new one with OneTimeCode.
    tap(&mut rt, 2, "otp", 0.2);
    let out2 = mgr.sync(sample_runtime(rt.core_mut()));
    assert!(matches!(
        out2.effects.as_slice(),
        [
            SessionEffect::RetireResponder { id, resign: false },
            SessionEffect::OpenResponder { traits, .. },
        ] if *id == id1 && traits.autofill == Some(Autofill::OneTimeCode)
    ));
    let id2 = mgr.active().unwrap().id;
    assert_ne!(id1, id2);

    // 3. Steady frame emits no redundant effects.
    rt.frame(0.016);
    assert!(mgr.sync(sample_runtime(rt.core_mut())).effects.is_empty());

    // 4. Changing autofill hint in place while idle triggers ReloadTraits (reloadInputViews).
    rt.update(|s, _| s.otp_hint = Some(Autofill::Email));
    rt.frame(0.016);
    let out3 = mgr.sync(sample_runtime(rt.core_mut()));
    assert!(matches!(
        out3.effects.as_slice(),
        [SessionEffect::ReloadTraits { id, traits }]
            if *id == id2 && traits.autofill == Some(Autofill::Email)
    ));

    // 5. Changing autofill hint while composing defers ReloadTraits until composition finishes.
    let comp = mgr
        .mutate(id2, |d| d.set_marked_text("123", (3, 0)))
        .expect("active session must accept set_marked_text");
    for edit in comp.edits {
        rt.core_mut().queue_keyboard_edit(comp.target.clone(), edit);
    }
    rt.frame(0.016);
    assert!(mgr.sync(sample_runtime(rt.core_mut())).effects.is_empty());
    rt.update(|s, _| s.otp_hint = Some(Autofill::OneTimeCode));
    rt.frame(0.016);
    let out4 = mgr.sync(sample_runtime(rt.core_mut()));
    assert!(
        !out4
            .effects
            .iter()
            .any(|e| matches!(e, SessionEffect::ReloadTraits { .. })),
        "ReloadTraits must be deferred during active composition: {:?}",
        out4.effects,
    );
    let outcome = mgr.mutate(id2, |d| d.unmark_text()).unwrap();
    assert!(matches!(
        outcome.reload_traits,
        Some((id, traits)) if id == id2 && traits.autofill == Some(Autofill::OneTimeCode)
    ));
}
