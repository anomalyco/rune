use serde_json::json;

use crate::input::host_events::{KeyInput, keyboard_core, keyboard_core_with_host_code};
use crate::{
    Cx, El, Env, HostKeyCode, Key, KeyEvent, Mods, NativeKeyCode, PhysicalInput, PhysicalKey,
    PhysicalKeyCode, Runtime, TextEdit, TextStyle, Tx, col, el, text_input,
};

#[test]
fn host_key_code_size_and_tx_size_stay_bounded() {
    assert!(std::mem::size_of::<HostKeyCode>() <= 8);
    assert!(std::mem::size_of::<Option<HostKeyCode>>() <= 8);
    assert!(
        std::mem::size_of::<Tx>() <= 400,
        "Tx grew past 400 bytes: {}",
        std::mem::size_of::<Tx>()
    );
    let tx = Tx::default();
    assert_eq!(tx.host_key_code(), None);
    assert!(tx.cold.is_none(), "reading host_key_code on default Tx must not box TxCold");
}

#[test]
fn host_key_code_digits_punctuation_numpad_and_unknown_helpers() {
    for d in 0u8..=9 {
        let dom = format!("Digit{d}");
        let code = HostKeyCode::from_dom_code(&dom).expect("top-row digit");
        assert_eq!(code.as_str(), Some(dom.as_str()));
        assert_eq!(code.digit(), Some(d));
        assert_eq!(code.main_digit(), Some(d));
        assert_eq!(code.numpad_digit(), None);
        assert!(!code.is_numpad());
        assert!(!code.is_backquote());
        assert!(!code.is_minus());
        assert!(!code.is_equal());
        assert_eq!(code.to_string(), dom);
        assert_eq!(
            HostKeyCode::from_physical_key(code.physical_key().unwrap()),
            Some(code)
        );

        let pad_dom = format!("Numpad{d}");
        let pad = HostKeyCode::from_dom_code(&pad_dom).expect("numpad digit");
        assert_eq!(pad.as_str(), Some(pad_dom.as_str()));
        assert_eq!(pad.digit(), Some(d));
        assert_eq!(pad.main_digit(), None);
        assert_eq!(pad.numpad_digit(), Some(d));
        assert!(pad.is_numpad());
        assert_eq!(pad.to_string(), pad_dom);
    }

    let backquote = HostKeyCode::from_dom_code("Backquote").unwrap();
    assert!(backquote.is_backquote());
    assert!(!backquote.is_minus());
    assert!(!backquote.is_equal());
    assert_eq!(backquote.digit(), None);
    assert_eq!(backquote.as_str(), Some("Backquote"));

    let minus = HostKeyCode::from_dom_code("Minus").unwrap();
    assert!(minus.is_minus());
    assert!(!minus.is_backquote());
    assert!(!minus.is_equal());
    assert_eq!(minus.as_str(), Some("Minus"));

    let equal = HostKeyCode::from_dom_code("Equal").unwrap();
    assert!(equal.is_equal());
    assert!(!equal.is_minus());
    assert_eq!(equal.as_str(), Some("Equal"));

    let numpad_sub = HostKeyCode::from_dom_code("NumpadSubtract").unwrap();
    assert!(numpad_sub.is_numpad());
    assert!(!numpad_sub.is_minus());
    assert_eq!(numpad_sub.digit(), None);

    // Legacy browser aliases normalize to canonical W3C codes.
    let os_left = HostKeyCode::from_dom_code("OSLeft").unwrap();
    assert_eq!(os_left.physical_key(), Some(PhysicalKeyCode::SuperLeft));
    assert_eq!(os_left.as_str(), Some("MetaLeft"));
    let vol_up = HostKeyCode::from_dom_code("VolumeUp").unwrap();
    assert_eq!(vol_up.physical_key(), Some(PhysicalKeyCode::AudioVolumeUp));
    assert_eq!(vol_up.as_str(), Some("AudioVolumeUp"));

    // Unmapped PhysicalKeyCode and unknown/invalid DOM strings return None.
    assert_eq!(HostKeyCode::from_physical_key(PhysicalKeyCode::Meta), None);
    for bad in ["", "Unidentified", "UnknownKey", "digit1", "SuperLeft", "1", "KeyA+KeyB"] {
        assert_eq!(HostKeyCode::from_dom_code(bad), None, "should reject {bad:?}");
    }
}

#[test]
fn host_key_code_native_and_winit_bridge() {
    assert_eq!(HostKeyCode::from_native_key_code(NativeKeyCode::Unidentified), None);
    assert_eq!(
        HostKeyCode::from_physical(PhysicalKey::Unidentified(NativeKeyCode::Unidentified)),
        None
    );
    assert_eq!(
        HostKeyCode::from_winit_physical(winit::keyboard::PhysicalKey::Unidentified(
            winit::keyboard::NativeKeyCode::Unidentified,
        )),
        None
    );

    let cases = [
        (
            winit::keyboard::NativeKeyCode::Windows(0x0002),
            NativeKeyCode::Windows(0x0002),
            "Windows(0x2)",
        ),
        (
            winit::keyboard::NativeKeyCode::MacOS(0x0012),
            NativeKeyCode::MacOS(0x0012),
            "MacOS(0x12)",
        ),
        (
            winit::keyboard::NativeKeyCode::Xkb(10),
            NativeKeyCode::Xkb(10),
            "Xkb(0xa)",
        ),
        (
            winit::keyboard::NativeKeyCode::Android(8),
            NativeKeyCode::Android(8),
            "Android(0x8)",
        ),
    ];
    for (winit_native, rune_native, display) in cases {
        let from_winit = HostKeyCode::from_winit_physical(
            winit::keyboard::PhysicalKey::Unidentified(winit_native),
        )
        .expect("native code");
        let from_phys = HostKeyCode::from_physical(PhysicalKey::Unidentified(rune_native))
            .expect("physical native code");
        assert_eq!(from_winit, from_phys);
        assert_eq!(from_winit.native_key_code(), Some(rune_native));
        assert_eq!(from_winit.physical_key(), None);
        assert_eq!(from_winit.as_str(), None);
        assert_eq!(from_winit.digit(), None);
        assert!(!from_winit.is_backquote());
        assert!(!from_winit.is_minus());
        assert!(!from_winit.is_equal());
        assert!(!from_winit.is_numpad());
        assert_eq!(from_winit.to_string(), display);
    }

    let winit_digit1 = HostKeyCode::from_winit_physical(winit::keyboard::PhysicalKey::Code(
        PhysicalKeyCode::Digit1,
    ))
    .unwrap();
    assert_eq!(winit_digit1.as_str(), Some("Digit1"));
    assert_eq!(winit_digit1.digit(), Some(1));
    assert_eq!(winit_digit1.native_key_code(), None);
}

#[test]
fn web_key_propagates_dom_code_for_digits_numpad_punctuation_aliases_and_unknown() {
    type Seen = Vec<(Key, Option<PhysicalKeyCode>, Option<HostKeyCode>, bool)>;
    fn view(_: &Seen, _: &mut Cx<Seen>) -> El {
        el().size(100.0, 100.0)
    }
    let mut rt = Runtime::new(Seen::new(), view, (100.0, 100.0), Env::default());
    rt.on_key = Some(|s, ev, tx| {
        s.push((ev.key.clone(), tx.physical_key(), tx.host_key_code(), tx.key_repeat()));
        true
    });
    rt.frame(0.0);

    // Shifted/non-US logical keys still deliver their W3C host code fallback.
    for (key, code, repeat) in [
        ("&", "Digit1", false),
        ("1", "Numpad1", true),
        ("`", "Backquote", false),
        ("-", "Minus", false),
        ("=", "Equal", false),
        ("x", "OSLeft", false),
        ("x", "UnknownVendorCode", false),
        ("y", "", false),
        ("z", "Unidentified", false),
    ] {
        rt.web_key(&json!({
            "kind": "key",
            "key": key,
            "code": code,
            "meta": true,
            "ctrl": true,
            "repeat": repeat,
        }));
        rt.frame(0.0);
    }

    assert_eq!(rt.state.len(), 9);
    assert_eq!(rt.state[0].2.and_then(HostKeyCode::digit), Some(1));
    assert_eq!(rt.state[0].2.and_then(HostKeyCode::main_digit), Some(1));
    assert_eq!(rt.state[0].2.and_then(HostKeyCode::as_str), Some("Digit1"));
    assert!(!rt.state[0].3);

    assert_eq!(rt.state[1].2.and_then(HostKeyCode::digit), Some(1));
    assert_eq!(rt.state[1].2.and_then(HostKeyCode::numpad_digit), Some(1));
    assert_eq!(rt.state[1].2.and_then(HostKeyCode::as_str), Some("Numpad1"));
    assert!(rt.state[1].3);

    assert!(rt.state[2].2.is_some_and(HostKeyCode::is_backquote));
    assert!(rt.state[3].2.is_some_and(HostKeyCode::is_minus));
    assert!(rt.state[4].2.is_some_and(HostKeyCode::is_equal));

    // Legacy alias populates host_key_code fallback without altering physical_key().
    assert_eq!(rt.state[5].1, None);
    assert_eq!(rt.state[5].2.and_then(HostKeyCode::as_str), Some("MetaLeft"));

    // Unknown, empty, and Unidentified DOM codes report None for both physical and host codes.
    for idx in 6..9 {
        assert_eq!(rt.state[idx].1, None);
        assert_eq!(rt.state[idx].2, None);
    }
}

#[test]
fn native_keyboard_core_propagates_physical_and_native_fallback_codes() {
    #[derive(Default)]
    struct S {
        downs: Vec<(Key, Option<PhysicalKeyCode>, Option<HostKeyCode>, bool)>,
        ups: Vec<(Key, Option<PhysicalKeyCode>, Option<HostKeyCode>)>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().size(100.0, 100.0)
            .focusable(true)
            .key("box")
            .on_key(|s: &mut S, ev, tx| {
                s.downs.push((ev.key.clone(), tx.physical_key(), tx.host_key_code(), tx.key_repeat()));
                true
            })
            .on_key_up(|s: &mut S, ev, tx| {
                s.ups.push((ev.key.clone(), tx.physical_key(), tx.host_key_code()));
                true
            })
    }
    let mut rt = Runtime::new(S::default(), view, (100.0, 100.0), Env::default());
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("box", true));
    rt.frame(0.0);

    // 1. Standard physical key press on native backend derives HostKeyCode without allocating.
    {
        let (core, mut app) = rt.split_mut();
        assert!(keyboard_core(
            core,
            &mut app,
            KeyInput {
                physical: Some(PhysicalKeyCode::Digit3),
                logical: Some(KeyEvent { key: Key::Command('3'), mods: Mods { cmd: true, ..Mods::default() } }),
                base: Some('3'),
                mods: Mods { cmd: true, ..Mods::default() },
                pressed: true,
                repeat: false,
                unhandled: None,
                text: None,
                consumed_mods: Mods::default(),
            },
        ));
    }
    rt.frame(0.0);

    // 2. Unidentified physical key with a native scancode (e.g. Linux XKB / Windows) propagates
    //    host_key_code on press, repeat, and release while keeping tx.physical_key() == None.
    let xkb = HostKeyCode::from_native_key_code(NativeKeyCode::Xkb(10)).unwrap();
    for (pressed, repeat) in [(true, false), (true, true), (false, false)] {
        let (core, mut app) = rt.split_mut();
        assert!(keyboard_core_with_host_code(
            core,
            &mut app,
            KeyInput {
                physical: None,
                logical: Some(KeyEvent { key: Key::Text("1".into()), mods: Mods::default() }),
                base: None,
                mods: Mods::default(),
                pressed,
                repeat,
                unhandled: None,
                text: None,
                consumed_mods: Mods::default(),
            },
            None,
            crate::edit::KeyCommands::default(),
            Some(xkb),
        ));
        rt.frame(0.0);
    }

    // 3. Unidentified key with no host code keeps both None.
    {
        let (core, mut app) = rt.split_mut();
        assert!(keyboard_core_with_host_code(
            core,
            &mut app,
            KeyInput {
                physical: None,
                logical: Some(KeyEvent { key: Key::Text("a".into()), mods: Mods::default() }),
                base: None,
                mods: Mods::default(),
                pressed: true,
                repeat: false,
                unhandled: None,
                text: None,
                consumed_mods: Mods::default(),
            },
            None,
            crate::edit::KeyCommands::default(),
            None,
        ));
    }
    rt.frame(0.0);

    assert_eq!(rt.state.downs.len(), 4);
    assert_eq!(rt.state.downs[0].1, Some(PhysicalKeyCode::Digit3));
    assert_eq!(rt.state.downs[0].2, HostKeyCode::from_dom_code("Digit3"));
    assert_eq!(rt.state.downs[1].1, None);
    assert_eq!(rt.state.downs[1].2, Some(xkb));
    assert!(!rt.state.downs[1].3);
    assert_eq!(rt.state.downs[2].1, None);
    assert_eq!(rt.state.downs[2].2, Some(xkb));
    assert!(rt.state.downs[2].3);
    assert_eq!(rt.state.downs[3].1, None);
    assert_eq!(rt.state.downs[3].2, None);

    assert_eq!(rt.state.ups.len(), 1);
    assert_eq!(rt.state.ups[0].1, None);
    assert_eq!(rt.state.ups[0].2, Some(xkb));
}

#[test]
fn host_key_code_reaches_capture_preview_element_and_app_handlers_and_clears_for_non_key_callbacks() {
    #[derive(Default)]
    struct S {
        edit: TextEdit,
        log: Vec<(&'static str, Option<PhysicalKeyCode>, Option<HostKeyCode>, bool)>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .size(200.0, 100.0)
            .on_key_preview(|s: &mut S, _, tx| {
                s.log.push(("preview", tx.physical_key(), tx.host_key_code(), tx.key_repeat()));
                false
            })
            .on_key(|s: &mut S, _, tx| {
                s.log.push(("el_key", tx.physical_key(), tx.host_key_code(), tx.key_repeat()));
                false
            })
            .on_key_up(|s: &mut S, _, tx| {
                s.log.push(("el_key_up", tx.physical_key(), tx.host_key_code(), tx.key_repeat()));
                true
            })
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("field")
                    .size(160.0, 32.0)
                    .on_edit(|s: &mut S| &mut s.edit)
                    .on_input_key(|s: &mut S, _, tx| {
                        s.log.push(("input_key", tx.physical_key(), tx.host_key_code(), tx.key_repeat()));
                        false
                    })
                    .on_input_change(|s: &mut S, tx| {
                        s.log.push(("input_change", tx.physical_key(), tx.host_key_code(), tx.key_repeat()));
                    }),
            )
    }
    let mut rt = Runtime::new(S::default(), view, (200.0, 100.0), Env::default());
    rt.hooks.on_key_capture = Some(|s, _, tx| {
        s.log.push(("capture", tx.physical_key(), tx.host_key_code(), tx.key_repeat()));
        false
    });
    rt.hooks.on_key_up_capture = Some(|s, _, tx| {
        s.log.push(("capture_up", tx.physical_key(), tx.host_key_code(), tx.key_repeat()));
        false
    });
    rt.core_mut().set_has_on_key_up_capture(true);
    rt.on_key = Some(|s, _, tx| {
        s.log.push(("app_key", tx.physical_key(), tx.host_key_code(), tx.key_repeat()));
        false
    });
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("field", true));
    rt.frame(0.0);

    // 1. Host-code-only press (physical_key is None, host_key_code is Some(Digit9)) reaches
    //    capture -> preview -> el_key -> input_key, then clears before on_input_change.
    let digit9 = HostKeyCode::from_dom_code("Digit9").unwrap();
    rt.key_with_host_code(KeyEvent { key: Key::Text("é".into()), mods: Mods::default() }, digit9);
    rt.frame(0.0);

    assert_eq!(
        rt.state.log,
        [
            ("capture", None, Some(digit9), false),
            ("preview", None, Some(digit9), false),
            ("el_key", None, Some(digit9), false),
            ("input_key", None, Some(digit9), false),
            ("input_change", None, None, false),
        ]
    );
    assert_eq!(rt.state.edit.text, "é");

    // 2. Unconsumed command chord and repeat reach app_key with host_key_code intact, and
    //    key_up_with_host_code reaches capture_up and el_key_up.
    rt.state.log.clear();
    let backquote = HostKeyCode::from_dom_code("Backquote").unwrap();
    let cmd_bq = KeyEvent { key: Key::Command('`'), mods: Mods { cmd: true, ..Mods::default() } };
    rt.repeat_key_with_host_code(cmd_bq.clone(), backquote);
    rt.frame(0.0);
    assert_eq!(
        rt.state.log,
        [
            ("capture", None, Some(backquote), true),
            ("preview", None, Some(backquote), true),
            ("el_key", None, Some(backquote), true),
            ("input_key", None, Some(backquote), true),
            ("app_key", None, Some(backquote), true),
        ]
    );

    rt.state.log.clear();
    assert!(rt.key_up_with_host_code(cmd_bq, backquote));
    rt.frame(0.0);
    assert_eq!(
        rt.state.log,
        [
            ("capture_up", None, Some(backquote), false),
            ("el_key_up", None, Some(backquote), false),
        ]
    );

    // 3. Bare Runtime::key preserves None with zero behavior change, and KeyEvent literal
    //    construction/destructuring stays identical.
    rt.state.log.clear();
    let ev = KeyEvent { key: Key::Function(5), mods: Mods::default() };
    let KeyEvent { key, mods } = ev.clone();
    assert_eq!(key, Key::Function(5));
    assert_eq!(mods, Mods::default());
    rt.key(ev);
    rt.frame(0.0);
    assert_eq!(
        rt.state.log,
        [
            ("capture", None, None, false),
            ("preview", None, None, false),
            ("el_key", None, None, false),
            ("input_key", None, None, false),
            ("app_key", None, None, false),
        ]
    );

    // 4. Runtime::key_with and physical_key_input also populate host_key_code automatically.
    rt.state.log.clear();
    let digit2 = HostKeyCode::from_physical_key(PhysicalKeyCode::Digit2).unwrap();
    rt.key_with(
        KeyEvent { key: Key::Command('2'), mods: Mods { cmd: true, ..Mods::default() } },
        PhysicalKeyCode::Digit2,
        Some('2'),
    );
    rt.frame(0.0);
    assert_eq!(
        rt.state.log.last(),
        Some(&("app_key", Some(PhysicalKeyCode::Digit2), Some(digit2), false))
    );

    rt.state.log.clear();
    let pad4 = HostKeyCode::from_physical_key(PhysicalKeyCode::Numpad4).unwrap();
    let cmd = Mods { cmd: true, ..Mods::default() };
    rt.physical_key_input(
        PhysicalInput::Key {
            key: PhysicalKeyCode::Numpad4,
            mods: cmd,
            pressed: true,
            repeat: true,
            text: None,
            consumed_mods: Mods::default(),
        },
        KeyEvent { key: Key::Command('4'), mods: cmd },
        Some('4'),
    );
    rt.frame(0.0);
    assert_eq!(
        rt.state.log.last(),
        Some(&("app_key", Some(PhysicalKeyCode::Numpad4), Some(pad4), true))
    );
}