//! Host-side tests for Android `EditorInfo` mapping, secret-field soft-keyboard entry,
//! `InputMode::None` suppression, keyboard switching/restart, re-tap keyboard restore, and
//! `preserve_focus_on_press(true)` buttons.

use crate::edit::{Ime, TextEdit};
use crate::{Autocapitalize, Autofill, Cx, El, Env, InputMode, Key, KeyEvent, Runtime, TextStyle, TouchPhase, col, el, text_input};

use super::editor::*;
use super::input::{IME_ACTION_DONE, TextInputAction, apply_text_input, commit_text_event, composing_text_event, map_editor_action};
use super::machine::{self, Effect, Event, State};

fn base_options() -> i32 {
    IME_FLAG_NO_EXTRACT_UI | IME_FLAG_NO_FULLSCREEN
}

fn attach_resumed_host() -> State {
    let mut host = State::default();
    let _ = machine::step(&mut host, Event::Resumed);
    let _ = machine::step(
        &mut host,
        Event::SurfaceCreated {
            width_px: 1080,
            height_px: 2400,
            scale: 3.0,
            dark: true,
        },
    );
    let _ = machine::step(&mut host, Event::Frame);
    host
}

fn sync_host<S: 'static>(rt: &mut Runtime<S>, host: &mut State) -> Vec<Effect> {
    let snap = sample_editor(rt.core_mut());
    machine::step(
        host,
        Event::FrameDone {
            drew: true,
            animating: false,
            wake_after_secs: None,
            editor: snap.config,
            ime_restart: snap.reset,
            field_tap: snap.field_tap,
        },
    )
    .into_iter()
    .collect()
}

fn tap_key<S: 'static>(rt: &mut Runtime<S>, id: u64, key: &str, t: f64) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing key {key:?}"));
    rt.touch(id, TouchPhase::Started, x, y, t);
    rt.frame(0.016);
    rt.touch(id, TouchPhase::Ended, x, y, t + 0.04);
    rt.frame(0.016);
}

#[test]
fn editor_config_maps_every_input_mode_single_line_and_secure_combination() {
    let base = base_options();

    // Default multi-line text field keeps multi-line Return (no IME_ACTION_DONE).
    assert_eq!(
        editor_config(InputMode::Text, false, false, None),
        Some(EditorConfig {
            input_type: 0x2_0001,
            ime_options: base,
            autofill: None,
            accepts_content: false,
        }),
    );
    // Single-line text field gets IME_ACTION_DONE.
    assert_eq!(
        editor_config(InputMode::Text, true, false, None),
        Some(EditorConfig {
            input_type: 0x01,
            ime_options: base | IME_ACTION_DONE,
            autofill: None,
            accepts_content: false,
        }),
    );

    // Semantic input modes match Android InputType hex values.
    assert_eq!(
        editor_config(InputMode::Email, true, false, None),
        Some(EditorConfig {
            input_type: 0x21,
            ime_options: base | IME_ACTION_DONE,
            autofill: None,
            accepts_content: false,
        }),
    );
    assert_eq!(
        editor_config(InputMode::Url, true, false, None),
        Some(EditorConfig {
            input_type: 0x11,
            ime_options: base | IME_ACTION_DONE,
            autofill: None,
            accepts_content: false,
        }),
    );
    assert_eq!(
        editor_config(InputMode::Numeric, true, false, None),
        Some(EditorConfig {
            input_type: 0x02,
            ime_options: base | IME_ACTION_DONE,
            autofill: None,
            accepts_content: false,
        }),
    );
    assert_eq!(
        editor_config(InputMode::Decimal, true, false, None),
        Some(EditorConfig {
            input_type: 0x2002,
            ime_options: base | IME_ACTION_DONE,
            autofill: None,
            accepts_content: false,
        }),
    );
    assert_eq!(
        editor_config(InputMode::Tel, true, false, None),
        Some(EditorConfig {
            input_type: 0x03,
            ime_options: base | IME_ACTION_DONE,
            autofill: None,
            accepts_content: false,
        }),
    );
    // Search always uses IME_ACTION_SEARCH (whether single_line is set or not).
    assert_eq!(
        editor_config(InputMode::Search, true, false, None),
        Some(EditorConfig {
            input_type: 0x01,
            ime_options: base | IME_ACTION_SEARCH,
            autofill: None,
            accepts_content: false,
        }),
    );
    assert_eq!(
        editor_config(InputMode::Search, false, false, None),
        Some(EditorConfig {
            input_type: 0x01,
            ime_options: base | IME_ACTION_SEARCH,
            autofill: None,
            accepts_content: false,
        }),
    );

    // Password (single-line) uses TYPE_TEXT_VARIATION_PASSWORD + NO_PERSONALIZED_LEARNING + DONE.
    assert_eq!(
        editor_config(InputMode::Text, true, true, None),
        Some(EditorConfig {
            input_type: 0x81,
            ime_options: base | IME_FLAG_NO_PERSONALIZED_LEARNING | IME_ACTION_DONE,
            autofill: None,
            accepts_content: false,
        }),
    );
    // Multi-line secret note/key preserves multi-line + password + NO_PERSONALIZED_LEARNING.
    assert_eq!(
        editor_config(InputMode::Text, false, true, None),
        Some(EditorConfig {
            input_type: 0x2_0081,
            ime_options: base | IME_FLAG_NO_PERSONALIZED_LEARNING,
            autofill: None,
            accepts_content: false,
        }),
    );
    // Secret numeric PIN pad uses TYPE_CLASS_NUMBER | TYPE_NUMBER_VARIATION_PASSWORD (0x12).
    assert_eq!(
        editor_config(InputMode::Numeric, true, true, None),
        Some(EditorConfig {
            input_type: 0x12,
            ime_options: base | IME_FLAG_NO_PERSONALIZED_LEARNING | IME_ACTION_DONE,
            autofill: None,
            accepts_content: false,
        }),
    );
    // Secret decimal preserves both number password and decimal flag (0x2012).
    assert_eq!(
        editor_config(InputMode::Decimal, true, true, None),
        Some(EditorConfig {
            input_type: 0x2012,
            ime_options: base | IME_FLAG_NO_PERSONALIZED_LEARNING | IME_ACTION_DONE,
            autofill: None,
            accepts_content: false,
        }),
    );

    // InputMode::None raises no soft keyboard (plain or secure).
    assert_eq!(editor_config(InputMode::None, true, false, None), None);
    assert_eq!(editor_config(InputMode::None, false, false, None), None);
    assert_eq!(editor_config(InputMode::None, true, true, None), None);
}

struct Form {
    notes: TextEdit,
    email: TextEdit,
    url: TextEdit,
    search: TextEdit,
    numeric: TextEdit,
    decimal: TextEdit,
    tel: TextEdit,
    password: TextEdit,
    pin: TextEdit,
    none_mode: TextEdit,
    read_only: TextEdit,
    submitted: Vec<String>,
    preserve_taps: usize,
    regular_taps: usize,
}

impl Default for Form {
    fn default() -> Self {
        Self {
            notes: TextEdit::new(""),
            email: TextEdit::new(""),
            url: TextEdit::new(""),
            search: TextEdit::new(""),
            numeric: TextEdit::new(""),
            decimal: TextEdit::new(""),
            tel: TextEdit::new(""),
            password: TextEdit::new("").secure(),
            pin: TextEdit::new("").secure(),
            none_mode: TextEdit::new(""),
            read_only: TextEdit::new("fixed"),
            submitted: Vec::new(),
            preserve_taps: 0,
            regular_taps: 0,
        }
    }
}

fn form_view(s: &Form, _: &mut Cx<Form>) -> El {
    let st = TextStyle::new(14.0, 400.0);
    col()
        .size(360.0, 800.0)
        .child(
            text_input(&s.notes, st)
                .key("notes")
                .size(280.0, 36.0)
                .on_edit(|f: &mut Form| &mut f.notes),
        )
        .child(
            text_input(&s.email, st)
                .key("email")
                .single_line()
                .input_mode(InputMode::Email)
                .size(280.0, 32.0)
                .on_edit(|f: &mut Form| &mut f.email),
        )
        .child(
            text_input(&s.url, st)
                .key("url")
                .single_line()
                .input_mode(InputMode::Url)
                .size(280.0, 32.0)
                .on_edit(|f: &mut Form| &mut f.url),
        )
        .child(
            text_input(&s.search, st)
                .key("search")
                .single_line()
                .input_mode(InputMode::Search)
                .size(280.0, 32.0)
                .on_edit(|f: &mut Form| &mut f.search),
        )
        .child(
            text_input(&s.numeric, st)
                .key("numeric")
                .single_line()
                .input_mode(InputMode::Numeric)
                .size(280.0, 32.0)
                .on_edit(|f: &mut Form| &mut f.numeric),
        )
        .child(
            text_input(&s.decimal, st)
                .key("decimal")
                .single_line()
                .input_mode(InputMode::Decimal)
                .size(280.0, 32.0)
                .on_edit(|f: &mut Form| &mut f.decimal),
        )
        .child(
            text_input(&s.tel, st)
                .key("tel")
                .single_line()
                .input_mode(InputMode::Tel)
                .size(280.0, 32.0)
                .on_edit(|f: &mut Form| &mut f.tel),
        )
        .child(
            text_input(&s.password, st)
                .key("password")
                .single_line()
                .secure()
                .size(280.0, 32.0)
                .on_edit(|f: &mut Form| &mut f.password)
                .on_submit(|f: &mut Form, _| f.submitted.push(f.password.text.clone())),
        )
        .child(
            text_input(&s.pin, st)
                .key("pin")
                .single_line()
                .secure()
                .input_mode(InputMode::Numeric)
                .size(280.0, 32.0)
                .on_edit(|f: &mut Form| &mut f.pin),
        )
        .child(
            text_input(&s.none_mode, st)
                .key("none_mode")
                .single_line()
                .input_mode(InputMode::None)
                .size(280.0, 32.0)
                .on_edit(|f: &mut Form| &mut f.none_mode),
        )
        .child(
            text_input(&s.read_only, st)
                .key("read_only")
                .single_line()
                .read_only(true)
                .size(280.0, 32.0)
                .on_edit(|f: &mut Form| &mut f.read_only),
        )
        .child(
            el().key("keep_btn")
                .role("button")
                .focusable(true)
                .preserve_focus_on_press(true)
                .size(120.0, 36.0)
                .on_press(|f: &mut Form| f.preserve_taps += 1),
        )
        .child(
            el().key("regular_btn")
                .role("button")
                .focusable(true)
                .size(120.0, 36.0)
                .on_press(|f: &mut Form| f.regular_taps += 1),
        )
}

fn make_form() -> Runtime<Form> {
    let mut rt = Runtime::new(Form::default(), form_view, (360.0, 800.0), Env::new(true, 3.0));
    rt.frame(0.0);
    rt
}

#[test]
fn password_field_raises_password_keyboard_accepts_committed_text_and_drops_preedit() {
    let mut rt = make_form();
    let mut host = attach_resumed_host();
    assert!(sync_host(&mut rt, &mut host).is_empty());

    // Tap the password field -> Android raises password keyboard with NO_PERSONALIZED_LEARNING,
    // while desktop rt.ime_area stays None.
    tap_key(&mut rt, 1, "password", 0.0);
    assert!(rt.has_secure_focus());
    assert!(rt.ime_area.is_none(), "desktop ime_area must stay None on secure fields");

    let expected_pw = EditorConfig {
        input_type: 0x81,
        ime_options: base_options() | IME_FLAG_NO_PERSONALIZED_LEARNING | IME_ACTION_DONE,
        autofill: None,
        accepts_content: false,
    };
    assert_eq!(
        sync_host(&mut rt, &mut host),
        [Effect::SetIme {
            editor: Some(expected_pw),
            restart: true,
        }],
    );

    // Proof that raw Ime::Commit directly into TextEdit::ime drops on a secure field.
    rt.ime(Ime::Commit("dropped".into()));
    rt.frame(0.016);
    assert_eq!(rt.state.password.text, "");

    // Through Android InputConnection commitText, committed text routes as Key::Text into the
    // secure field.
    assert!(apply_text_input(
        rt.core_mut(),
        TextInputAction::Ime(commit_text_event("s3cr".into())),
    ));
    assert!(apply_text_input(
        rt.core_mut(),
        TextInputAction::Ime(commit_text_event("et!".into())),
    ));
    rt.frame(0.016);
    assert_eq!(rt.state.password.text, "s3cret!");

    // Stray setComposingText / finishComposingText from a keyboard are ignored on secure fields.
    assert!(!apply_text_input(
        rt.core_mut(),
        TextInputAction::Ime(composing_text_event("abc".into(), 1)),
    ));
    assert!(!apply_text_input(
        rt.core_mut(),
        TextInputAction::FinishCompositionFromIme,
    ));
    rt.frame(0.016);
    assert_eq!(rt.state.password.text, "s3cret!");
    assert_eq!(rt.state.password.preedit(), None);

    // deleteSurroundingText removes characters from the password field.
    assert!(apply_text_input(
        rt.core_mut(),
        TextInputAction::DeleteSurrounding { before: 1, after: 0 },
    ));
    rt.frame(0.016);
    assert_eq!(rt.state.password.text, "s3cret");

    // IME_ACTION_DONE submits the password field as Return.
    let done = map_editor_action(IME_ACTION_DONE).unwrap();
    assert!(apply_text_input(
        rt.core_mut(),
        TextInputAction::key_down(done, false),
    ));
    rt.frame(0.016);
    assert_eq!(rt.state.submitted, ["s3cret"]);
}

#[test]
fn switching_between_field_kinds_restarts_input_and_none_mode_hides_keyboard() {
    let mut rt = make_form();
    let mut host = attach_resumed_host();
    let base = base_options();

    let sequence: [(&str, i32, i32); 8] = [
        ("notes", 0x2_0001, base),
        ("email", 0x21, base | IME_ACTION_DONE),
        ("url", 0x11, base | IME_ACTION_DONE),
        ("search", 0x01, base | IME_ACTION_SEARCH),
        ("numeric", 0x02, base | IME_ACTION_DONE),
        ("decimal", 0x2002, base | IME_ACTION_DONE),
        ("tel", 0x03, base | IME_ACTION_DONE),
        ("pin", 0x12, base | IME_FLAG_NO_PERSONALIZED_LEARNING | IME_ACTION_DONE),
    ];

    for (idx, (key, expected_type, expected_opts)) in sequence.into_iter().enumerate() {
        tap_key(&mut rt, (idx + 1) as u64, key, idx as f64 * 0.2);
        let expected = EditorConfig {
            input_type: expected_type,
            ime_options: expected_opts,
            autofill: None,
            accepts_content: false,
        };
        assert_eq!(
            sync_host(&mut rt, &mut host),
            [Effect::SetIme {
                editor: Some(expected),
                restart: true,
            }],
            "field {key:?} must restart input with expected EditorInfo",
        );
        // Steady frame emits no redundant SetIme.
        rt.frame(0.016);
        assert!(sync_host(&mut rt, &mut host).is_empty(), "steady frame on {key:?}");
    }

    // Switching to InputMode::None closes the soft keyboard, while hardware keys still type.
    tap_key(&mut rt, 20, "none_mode", 4.0);
    assert_eq!(
        sync_host(&mut rt, &mut host),
        [Effect::SetIme {
            editor: None,
            restart: true,
        }],
    );
    assert_eq!(host.ime_editor, None);

    // Re-tapping InputMode::None keeps the keyboard away.
    tap_key(&mut rt, 21, "none_mode", 4.2);
    assert!(sync_host(&mut rt, &mut host).is_empty());

    // Hardware key still reaches the InputMode::None field.
    rt.key(KeyEvent::from(Key::Text("9".into())));
    rt.frame(0.016);
    assert_eq!(rt.state.none_mode.text, "9");

    // Read-only field also keeps the soft keyboard away.
    tap_key(&mut rt, 22, "read_only", 4.5);
    assert!(sync_host(&mut rt, &mut host).is_empty());
}

#[test]
fn tapping_already_focused_field_reshows_keyboard_without_restarting() {
    let mut rt = make_form();
    let mut host = attach_resumed_host();

    // First tap focuses email and opens keyboard with restart = true.
    tap_key(&mut rt, 1, "email", 0.0);
    let email_cfg = EditorConfig {
        input_type: 0x21,
        ime_options: base_options() | IME_ACTION_DONE,
        autofill: None,
        accepts_content: false,
    };
    assert_eq!(
        sync_host(&mut rt, &mut host),
        [Effect::SetIme {
            editor: Some(email_cfg),
            restart: true,
        }],
    );

    // Simulate Back hiding the soft keyboard while the field keeps focus in Rune
    // (Android's IME consumes the first Back press; keyboard_inset drops to 0).
    let _ = machine::step(
        &mut host,
        Event::InsetsChanged {
            safe_area_px: [0; 4],
            keyboard_px: 0,
            scale: 3.0,
        },
    );
    assert!(rt.state.email.focused);

    // Tapping the same focused field again reports field_tap -> re-shows keyboard with restart=false.
    tap_key(&mut rt, 2, "email", 0.5);
    assert_eq!(
        sync_host(&mut rt, &mut host),
        [Effect::SetIme {
            editor: Some(email_cfg),
            restart: false,
        }],
    );

    // Next steady frame emits nothing (field_tap was consumed).
    rt.frame(0.016);
    assert!(sync_host(&mut rt, &mut host).is_empty());

    // Same re-tap behaviour works for a focused password field.
    tap_key(&mut rt, 3, "password", 1.0);
    let pw_cfg = EditorConfig {
        input_type: 0x81,
        ime_options: base_options() | IME_FLAG_NO_PERSONALIZED_LEARNING | IME_ACTION_DONE,
        autofill: None,
        accepts_content: false,
    };
    assert_eq!(
        sync_host(&mut rt, &mut host),
        [Effect::SetIme {
            editor: Some(pw_cfg),
            restart: true,
        }],
    );
    tap_key(&mut rt, 4, "password", 1.5);
    assert_eq!(
        sync_host(&mut rt, &mut host),
        [Effect::SetIme {
            editor: Some(pw_cfg),
            restart: false,
        }],
    );
}

#[test]
fn preserve_focus_on_press_keeps_keyboard_open_while_regular_button_closes_it() {
    let mut rt = make_form();
    let mut host = attach_resumed_host();

    tap_key(&mut rt, 1, "notes", 0.0);
    let notes_cfg = EditorConfig::default_multiline();
    assert_eq!(
        sync_host(&mut rt, &mut host),
        [Effect::SetIme {
            editor: Some(notes_cfg),
            restart: true,
        }],
    );

    // Tapping a button with preserve_focus_on_press(true) fires on_press and leaves focus +
    // soft keyboard untouched with zero SetIme chatter.
    tap_key(&mut rt, 2, "keep_btn", 0.4);
    assert_eq!(rt.state.preserve_taps, 1);
    assert!(rt.state.notes.focused);
    assert!(sync_host(&mut rt, &mut host).is_empty());
    assert_eq!(host.ime_editor, Some(notes_cfg));

    // Tapping a normal focusable button follows Rune's cross-platform focus rule: moves focus
    // to the button and closes the soft keyboard.
    tap_key(&mut rt, 3, "regular_btn", 0.8);
    assert_eq!(rt.state.regular_taps, 1);
    assert!(!rt.state.notes.focused);
    assert_eq!(
        sync_host(&mut rt, &mut host),
        [Effect::SetIme {
            editor: None,
            restart: true,
        }],
    );
    assert_eq!(host.ime_editor, None);
}

#[test]
fn app_owned_ime_cursor_still_gets_default_multiline_keyboard() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(360.0, 200.0)
            .child(el().key("caret").size(2.0, 18.0).ime_cursor())
    }

    let mut rt = Runtime::new((), view, (360.0, 200.0), Env::new(true, 3.0));
    rt.frame(0.0);
    assert!(rt.ime_area.is_some());
    assert_eq!(
        active_editor_config(rt.core()),
        Some(EditorConfig::default_multiline()),
    );
}

#[test]
fn android_autofill_maps_every_variant_none_and_off() {
    let cases: [(Autofill, Option<&str>, bool); 14] = [
        (Autofill::Off, None, true),
        (Autofill::Username, Some("username"), false),
        (Autofill::Email, Some("emailAddress"), false),
        (Autofill::CurrentPassword, Some("password"), false),
        (Autofill::NewPassword, Some("newPassword"), false),
        (Autofill::OneTimeCode, Some("smsOTPCode"), false),
        (Autofill::Name, Some("personName"), false),
        (Autofill::GivenName, Some("personGivenName"), false),
        (Autofill::FamilyName, Some("personFamilyName"), false),
        (Autofill::Organization, None, false),
        (Autofill::Tel, Some("phoneNumber"), false),
        (Autofill::Url, None, false),
        (Autofill::StreetAddress, Some("streetAddress"), false),
        (Autofill::PostalCode, Some("postalCode"), false),
    ];

    let unset = editor_config(InputMode::Numeric, true, false, None).unwrap();
    assert_eq!(unset.autofill, None);
    assert_eq!(unset.autofill_hint(), None);
    assert!(!unset.autofill_off());

    for (variant, expected_hint, expected_off) in cases {
        assert_eq!(
            android_autofill_hint(variant),
            expected_hint,
            "unexpected Android autofill hint for {variant:?}",
        );
        let cfg = editor_config(InputMode::Text, true, false, Some(variant)).unwrap();
        assert_eq!(cfg.autofill, Some(variant));
        assert_eq!(cfg.autofill_hint(), expected_hint);
        assert_eq!(cfg.autofill_off(), expected_off);

        let secure_cfg = editor_config(InputMode::Numeric, true, true, Some(variant)).unwrap();
        assert_eq!(secure_cfg.autofill, Some(variant));
        assert_eq!(secure_cfg.autofill_hint(), expected_hint);
        assert_eq!(secure_cfg.autofill_off(), expected_off);
    }

    assert_eq!(
        editor_config(InputMode::None, true, false, Some(Autofill::OneTimeCode)),
        None,
    );
}

#[test]
fn android_autofill_change_restarts_ime_and_samples_scaled_bounds() {
    struct OtpState {
        plain: TextEdit,
        otp: TextEdit,
        secret_pw: TextEdit,
        otp_hint: Option<Autofill>,
    }

    fn view(s: &OtpState, _: &mut Cx<OtpState>) -> El {
        let style = TextStyle::new(16.0, 400.0);
        let plain = text_input(&s.plain, style)
            .key("plain")
            .size(200.0, 40.0)
            .single_line()
            .input_mode(InputMode::Numeric)
            .on_edit(|st: &mut OtpState| &mut st.plain);
        let mut otp = text_input(&s.otp, style)
            .key("otp")
            .size(200.0, 40.0)
            .single_line()
            .input_mode(InputMode::Numeric)
            .on_edit(|st: &mut OtpState| &mut st.otp);
        if let Some(hint) = s.otp_hint {
            otp = otp.autofill(hint);
        }
        let pw = text_input(&s.secret_pw, style)
            .key("pw")
            .size(200.0, 40.0)
            .single_line()
            .secure()
            .autofill(Autofill::CurrentPassword)
            .on_edit(|st: &mut OtpState| &mut st.secret_pw);
        col().size(360.0, 240.0).gap(10.0).child(plain).child(otp).child(pw)
    }

    let state = OtpState {
        plain: TextEdit::default(),
        otp: TextEdit::default(),
        secret_pw: TextEdit::default(),
        otp_hint: Some(Autofill::OneTimeCode),
    };
    let mut rt = Runtime::new(state, view, (360.0, 240.0), Env::new(true, 3.0));
    rt.frame(0.0);
    let mut host = attach_resumed_host();

    // Tap plain numeric field -> autofill = None, bounds scaled by density 3.0.
    tap_key(&mut rt, 1, "plain", 0.0);
    let plain_snap = sample_editor(rt.core_mut());
    assert_eq!(plain_snap.config.unwrap().autofill, None);
    let [l, t, r, b] = plain_snap.bounds_px.expect("focused field should report pixel bounds");
    assert_eq!(r - l, 600);
    assert_eq!(b - t, 120);
    let e1: Vec<_> = machine::step(
        &mut host,
        Event::FrameDone {
            drew: true,
            animating: false,
            wake_after_secs: None,
            editor: plain_snap.config,
            ime_restart: plain_snap.reset,
            field_tap: plain_snap.field_tap,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(e1, [Effect::SetIme { editor: plain_snap.config, restart: true }]);

    // Tap OTP numeric field (same InputMode::Numeric, different autofill hint) -> restarts IME.
    tap_key(&mut rt, 2, "otp", 0.2);
    let otp_snap = sample_editor(rt.core_mut());
    let otp_cfg = otp_snap.config.unwrap();
    assert_eq!(otp_cfg.autofill, Some(Autofill::OneTimeCode));
    assert_eq!(otp_cfg.autofill_hint(), Some("smsOTPCode"));
    assert_ne!(otp_cfg, plain_snap.config.unwrap());
    assert_eq!(
        machine::step(
            &mut host,
            Event::FrameDone {
                drew: true,
                animating: false,
                wake_after_secs: None,
                editor: otp_snap.config,
                ime_restart: otp_snap.reset,
                field_tap: otp_snap.field_tap,
            },
        )
        .into_iter()
        .collect::<Vec<_>>(),
        [Effect::SetIme { editor: Some(otp_cfg), restart: true }],
    );

    // Changing autofill dynamically on the same focused field restarts IME even when reset=false.
    rt.update(|s, _| s.otp_hint = Some(Autofill::Off));
    rt.frame(0.016);
    let off_cfg = EditorConfig {
        input_type: otp_cfg.input_type,
        ime_options: otp_cfg.ime_options,
        autofill: Some(Autofill::Off),
        accepts_content: false,
    };
    assert!(off_cfg.autofill_off());
    assert_eq!(
        sync_host(&mut rt, &mut host),
        [Effect::SetIme { editor: Some(off_cfg), restart: true }],
    );

    // Secure password field preserves Autofill::CurrentPassword.
    tap_key(&mut rt, 3, "pw", 0.4);
    let pw_cfg = active_editor_config(rt.core()).unwrap();
    assert_eq!(pw_cfg.autofill, Some(Autofill::CurrentPassword));
    assert_eq!(pw_cfg.autofill_hint(), Some("password"));
}

#[test]
fn android_autocapitalize_and_autocorrect_flags_and_bit_collision_guard() {
    let modes = [
        InputMode::Text,
        InputMode::Email,
        InputMode::Url,
        InputMode::Search,
        InputMode::Numeric,
        InputMode::Decimal,
        InputMode::Tel,
        InputMode::None,
    ];
    for mode in modes {
        for single in [false, true] {
            for secure in [false, true] {
                assert_eq!(
                    editor_config_with_content(mode, single, secure, None, false, None, None),
                    editor_config(mode, single, secure, None),
                );
            }
        }
    }

    for (cap, bit) in [
        (Autocapitalize::None, 0),
        (Autocapitalize::Characters, TYPE_TEXT_FLAG_CAP_CHARACTERS),
        (Autocapitalize::Words, TYPE_TEXT_FLAG_CAP_WORDS),
        (Autocapitalize::Sentences, TYPE_TEXT_FLAG_CAP_SENTENCES),
    ] {
        let single =
            editor_config_with_content(InputMode::Text, true, false, None, false, Some(cap), None)
                .unwrap();
        assert_eq!(single.input_type, TYPE_CLASS_TEXT | bit);
        let multi =
            editor_config_with_content(InputMode::Text, false, false, None, false, Some(cap), None)
                .unwrap();
        assert_eq!(multi.input_type, TYPE_CLASS_TEXT | TYPE_TEXT_FLAG_MULTI_LINE | bit);
    }

    let off =
        editor_config_with_content(InputMode::Text, true, false, None, false, None, Some(false))
            .unwrap();
    assert_eq!(off.input_type, TYPE_CLASS_TEXT | TYPE_TEXT_FLAG_NO_SUGGESTIONS);
    assert_eq!(off.input_type & TYPE_TEXT_FLAG_AUTO_CORRECT, 0);

    let on = editor_config_with_content(
        InputMode::Text,
        true,
        false,
        None,
        false,
        Some(Autocapitalize::Words),
        Some(true),
    )
    .unwrap();
    assert_eq!(on.input_type, TYPE_CLASS_TEXT | TYPE_TEXT_FLAG_CAP_WORDS | TYPE_TEXT_FLAG_AUTO_CORRECT);
    assert_eq!(on.input_type & TYPE_TEXT_FLAG_NO_SUGGESTIONS, 0);

    // Non-text classes share bit positions with TYPE_TEXT_FLAG_CAP_* (e.g. DECIMAL == 0x2000).
    for (mode, expected) in [
        (InputMode::Numeric, TYPE_CLASS_NUMBER),
        (InputMode::Decimal, TYPE_CLASS_NUMBER | TYPE_NUMBER_FLAG_DECIMAL),
        (InputMode::Tel, TYPE_CLASS_PHONE),
    ] {
        for cap in [
            Autocapitalize::None,
            Autocapitalize::Characters,
            Autocapitalize::Words,
            Autocapitalize::Sentences,
        ] {
            for corr in [None, Some(false), Some(true)] {
                let cfg = editor_config_with_content(
                    mode, true, false, None, false, Some(cap), corr,
                )
                .unwrap();
                assert_eq!(cfg.input_type, expected, "{mode:?} must ignore {cap:?}/{corr:?}");
            }
        }
    }

    // Secure fields always ignore autocapitalize and autocorrect overrides.
    for mode in modes {
        if matches!(mode, InputMode::None) {
            assert_eq!(
                editor_config_with_content(
                    mode, true, false, None, false, Some(Autocapitalize::Words), Some(true),
                ),
                None,
            );
            continue;
        }
        let base = editor_config(mode, true, true, None).unwrap();
        let overridden = editor_config_with_content(
            mode, true, true, None, false, Some(Autocapitalize::Characters), Some(true),
        )
        .unwrap();
        assert_eq!(overridden, base, "secure {mode:?} must stay unchanged");
    }
}

#[test]
fn android_runtime_dynamic_autocap_and_autocorrect_restart_ime() {
    struct Form {
        field: TextEdit,
        cap: Option<Autocapitalize>,
        corr: Option<bool>,
    }
    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        let mut f = text_input(&s.field, TextStyle::new(16.0, 400.0))
            .key("field")
            .size(260.0, 40.0)
            .single_line()
            .on_edit(|st: &mut Form| &mut st.field);
        if let Some(cap) = s.cap {
            f = f.autocapitalize(cap);
        }
        if let Some(corr) = s.corr {
            f = f.autocorrect(corr);
        }
        col().size(320.0, 120.0).child(f)
    }

    let mut host = attach_resumed_host();
    let mut rt = Runtime::new(
        Form { field: TextEdit::default(), cap: Some(Autocapitalize::None), corr: Some(false) },
        view,
        (320.0, 120.0),
        Env::new(true, 3.0),
    );
    rt.frame(0.0);
    tap_key(&mut rt, 1, "field", 0.0);
    let initial = active_editor_config(rt.core()).unwrap();
    assert_eq!(initial.input_type, TYPE_CLASS_TEXT | TYPE_TEXT_FLAG_NO_SUGGESTIONS);
    let _ = sync_host(&mut rt, &mut host);

    rt.update(|s, _| {
        s.cap = Some(Autocapitalize::Sentences);
        s.corr = Some(true);
    });
    rt.frame(0.016);
    let updated = active_editor_config(rt.core()).unwrap();
    assert_eq!(
        updated.input_type,
        TYPE_CLASS_TEXT | TYPE_TEXT_FLAG_CAP_SENTENCES | TYPE_TEXT_FLAG_AUTO_CORRECT,
    );
    assert_eq!(
        sync_host(&mut rt, &mut host),
        [Effect::SetIme { editor: Some(updated), restart: true }],
    );
}

#[test]
fn android_private_input_sets_no_personalized_learning_without_masking() {
    struct Form {
        field: TextEdit,
        secret: TextEdit,
        private: bool,
        no_correct: bool,
        caret: Option<(bool, crate::ImePurpose)>,
    }
    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        if let Some((private, purpose)) = s.caret {
            return col().size(320.0, 120.0).child(
                el().key("caret").size(2.0, 18.0).ime_cursor().private_input(private).ime_purpose(purpose),
            );
        }
        let mut f = text_input(&s.field, TextStyle::new(16.0, 400.0))
            .key("field").size(260.0, 40.0).single_line()
            .private_input(s.private).on_edit(|st: &mut Form| &mut st.field);
        if s.no_correct { f = f.autocorrect(false); }
        let sec = text_input(&s.secret, TextStyle::new(16.0, 400.0))
            .key("secret").size(260.0, 40.0).single_line()
            .secure().private_input(false).on_edit(|st: &mut Form| &mut st.secret);
        col().size(320.0, 120.0).child(f).child(sec)
    }

    let base = base_options();
    let mut host = attach_resumed_host();
    let mut rt = Runtime::new(
        Form { field: TextEdit::default(), secret: TextEdit::default(), private: false, no_correct: false, caret: None },
        view, (320.0, 120.0), Env::new(true, 3.0),
    );
    rt.frame(0.0);
    tap_key(&mut rt, 1, "field", 0.0);
    let plain = active_editor_config(rt.core()).unwrap();
    assert_eq!((plain.input_type, plain.ime_options), (TYPE_CLASS_TEXT, base | IME_ACTION_DONE));
    let _ = sync_host(&mut rt, &mut host);

    rt.update(|s, _| s.private = true);
    rt.frame(0.016);
    let priv_cfg = active_editor_config(rt.core()).unwrap();
    assert_eq!((priv_cfg.input_type, priv_cfg.ime_options), (TYPE_CLASS_TEXT, base | IME_FLAG_NO_PERSONALIZED_LEARNING | IME_ACTION_DONE));
    assert_eq!(sync_host(&mut rt, &mut host), [Effect::SetIme { editor: Some(priv_cfg), restart: true }]);

    rt.update(|s, _| s.no_correct = true);
    rt.frame(0.032);
    let quiet = active_editor_config(rt.core()).unwrap();
    assert_eq!((quiet.input_type, quiet.ime_options), (TYPE_CLASS_TEXT | TYPE_TEXT_FLAG_NO_SUGGESTIONS, base | IME_FLAG_NO_PERSONALIZED_LEARNING | IME_ACTION_DONE));

    rt.update(|s, _| { s.private = false; s.no_correct = false; });
    rt.frame(0.048);
    assert_eq!(active_editor_config(rt.core()).unwrap().ime_options, base | IME_ACTION_DONE);

    tap_key(&mut rt, 2, "secret", 0.064);
    let sec = active_editor_config(rt.core()).unwrap();
    assert_eq!((sec.input_type, sec.ime_options), (TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_PASSWORD, base | IME_FLAG_NO_PERSONALIZED_LEARNING | IME_ACTION_DONE));

    for (private, purpose, expect_flag) in [
        (false, crate::ImePurpose::Normal, false),
        (true, crate::ImePurpose::Normal, true),
        (false, crate::ImePurpose::Password, true),
    ] {
        rt.update(|s, tx| { s.caret = Some((private, purpose)); tx.blur(); tx.instant(); });
        rt.frame(0.08);
        let cfg = active_editor_config(rt.core()).unwrap();
        assert_eq!(cfg.ime_options & IME_FLAG_NO_PERSONALIZED_LEARNING != 0, expect_flag, "caret ({private}, {purpose:?})");
    }
}
