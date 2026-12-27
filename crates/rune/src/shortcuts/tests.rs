use super::{
    LinuxEnv, ShortcutError, open_linux_backend, x11_keyboard_mapping_count, x11_numlock_keycodes,
    x11_numlock_mask,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    Portal,
    X11,
}

struct Case {
    name: &'static str,
    env: LinuxEnv<'static>,
    portal: Result<Choice, ShortcutError>,
    x11: Result<Choice, ShortcutError>,
    expect: Result<Choice, ShortcutError>,
    tried_portal: bool,
    tried_x11: bool,
}

#[test]
fn linux_backend_selection_uses_portal_under_xwayland_and_keeps_x11_fallback() {
    let portal_err = || Err(ShortcutError::Backend("portal refused".into()));
    let x11_err = || Err(ShortcutError::Backend("x11 refused".into()));
    let cases = [
        Case {
            name: "native Wayland without DISPLAY uses portal",
            env: LinuxEnv { wayland: true, session_type: Some("wayland"), wayland_display: Some("wayland-0"), display: None, dbus: true },
            portal: Ok(Choice::Portal),
            x11: Ok(Choice::X11),
            expect: Ok(Choice::Portal),
            tried_portal: true,
            tried_x11: false,
        },
        Case {
            name: "native Wayland with XWayland DISPLAY still never falls back to X11 on portal failure",
            env: LinuxEnv { wayland: true, session_type: Some("wayland"), wayland_display: Some("wayland-0"), display: Some(":0"), dbus: true },
            portal: portal_err(),
            x11: Ok(Choice::X11),
            expect: portal_err(),
            tried_portal: true,
            tried_x11: false,
        },
        Case {
            name: "native Wayland without dbus is unsupported and skips X11",
            env: LinuxEnv { wayland: true, session_type: Some("wayland"), wayland_display: Some("wayland-0"), display: Some(":0"), dbus: false },
            portal: Ok(Choice::Portal),
            x11: Ok(Choice::X11),
            expect: Err(ShortcutError::Unsupported),
            tried_portal: false,
            tried_x11: false,
        },
        Case {
            name: "native Wayland nested inside an X11 session still uses portal",
            env: LinuxEnv { wayland: true, session_type: Some("x11"), wayland_display: Some("wayland-0"), display: Some(":0"), dbus: true },
            portal: Ok(Choice::Portal),
            x11: Ok(Choice::X11),
            expect: Ok(Choice::Portal),
            tried_portal: true,
            tried_x11: false,
        },
        Case {
            name: "XWayland via unset WAYLAND_DISPLAY in a Wayland session uses portal",
            env: LinuxEnv { wayland: false, session_type: Some("wayland"), wayland_display: None, display: Some(":0"), dbus: true },
            portal: Ok(Choice::Portal),
            x11: Ok(Choice::X11),
            expect: Ok(Choice::Portal),
            tried_portal: true,
            tried_x11: false,
        },
        Case {
            name: "XWayland via empty WAYLAND_DISPLAY in a Wayland session uses portal",
            env: LinuxEnv { wayland: false, session_type: Some("wayland"), wayland_display: Some(""), display: Some(":0"), dbus: true },
            portal: Ok(Choice::Portal),
            x11: Ok(Choice::X11),
            expect: Ok(Choice::Portal),
            tried_portal: true,
            tried_x11: false,
        },
        Case {
            name: "XWayland via WINIT_UNIX_BACKEND=x11 in a Wayland session uses portal",
            env: LinuxEnv { wayland: false, session_type: Some("wayland"), wayland_display: Some("wayland-0"), display: Some(":0"), dbus: true },
            portal: Ok(Choice::Portal),
            x11: Ok(Choice::X11),
            expect: Ok(Choice::Portal),
            tried_portal: true,
            tried_x11: false,
        },
        Case {
            name: "XWayland with mixed-case XDG_SESSION_TYPE uses portal",
            env: LinuxEnv { wayland: false, session_type: Some("Wayland"), wayland_display: None, display: Some(":0"), dbus: true },
            portal: Ok(Choice::Portal),
            x11: Ok(Choice::X11),
            expect: Ok(Choice::Portal),
            tried_portal: true,
            tried_x11: false,
        },
        Case {
            name: "XWayland in a tty-started Wayland compositor (WAYLAND_DISPLAY set, no XDG_SESSION_TYPE) uses portal",
            env: LinuxEnv { wayland: false, session_type: None, wayland_display: Some("wayland-0"), display: Some(":0"), dbus: true },
            portal: Ok(Choice::Portal),
            x11: Ok(Choice::X11),
            expect: Ok(Choice::Portal),
            tried_portal: true,
            tried_x11: false,
        },
        Case {
            name: "XWayland falls back to X11 when portal is absent",
            env: LinuxEnv { wayland: false, session_type: Some("wayland"), wayland_display: None, display: Some(":0"), dbus: true },
            portal: Err(ShortcutError::Unsupported),
            x11: Ok(Choice::X11),
            expect: Ok(Choice::X11),
            tried_portal: true,
            tried_x11: true,
        },
        Case {
            name: "XWayland falls back to X11 when portal refuses",
            env: LinuxEnv { wayland: false, session_type: Some("wayland"), wayland_display: Some("wayland-0"), display: Some(":0"), dbus: true },
            portal: portal_err(),
            x11: Ok(Choice::X11),
            expect: Ok(Choice::X11),
            tried_portal: true,
            tried_x11: true,
        },
        Case {
            name: "XWayland returns X11 error when both portal and X11 fail",
            env: LinuxEnv { wayland: false, session_type: Some("wayland"), wayland_display: None, display: Some(":0"), dbus: true },
            portal: Err(ShortcutError::Unsupported),
            x11: x11_err(),
            expect: x11_err(),
            tried_portal: true,
            tried_x11: true,
        },
        Case {
            name: "XWayland without dbus feature keeps X11 behaviour",
            env: LinuxEnv { wayland: false, session_type: Some("wayland"), wayland_display: None, display: Some(":0"), dbus: false },
            portal: Ok(Choice::Portal),
            x11: Ok(Choice::X11),
            expect: Ok(Choice::X11),
            tried_portal: false,
            tried_x11: true,
        },
        Case {
            name: "XWayland without DISPLAY keeps portal error when portal fails",
            env: LinuxEnv { wayland: false, session_type: Some("wayland"), wayland_display: None, display: None, dbus: true },
            portal: portal_err(),
            x11: Ok(Choice::X11),
            expect: portal_err(),
            tried_portal: true,
            tried_x11: false,
        },
        Case {
            name: "real X11 session opens X11 directly without touching the portal",
            env: LinuxEnv { wayland: false, session_type: Some("x11"), wayland_display: None, display: Some(":0"), dbus: true },
            portal: Ok(Choice::Portal),
            x11: Ok(Choice::X11),
            expect: Ok(Choice::X11),
            tried_portal: false,
            tried_x11: true,
        },
        Case {
            name: "explicit X11 session ignores a stale WAYLAND_DISPLAY",
            env: LinuxEnv { wayland: false, session_type: Some("x11"), wayland_display: Some("wayland-0"), display: Some(":0"), dbus: true },
            portal: Ok(Choice::Portal),
            x11: Ok(Choice::X11),
            expect: Ok(Choice::X11),
            tried_portal: false,
            tried_x11: true,
        },
        Case {
            name: "X11 session without XDG_SESSION_TYPE (startx) opens X11 directly",
            env: LinuxEnv { wayland: false, session_type: None, wayland_display: None, display: Some(":0"), dbus: true },
            portal: Ok(Choice::Portal),
            x11: Ok(Choice::X11),
            expect: Ok(Choice::X11),
            tried_portal: false,
            tried_x11: true,
        },
        Case {
            name: "X11 session with empty WAYLAND_DISPLAY opens X11 directly",
            env: LinuxEnv { wayland: false, session_type: None, wayland_display: Some(""), display: Some(":0"), dbus: true },
            portal: Ok(Choice::Portal),
            x11: Ok(Choice::X11),
            expect: Ok(Choice::X11),
            tried_portal: false,
            tried_x11: true,
        },
        Case {
            name: "no Wayland session and no DISPLAY is unsupported without calling X11",
            env: LinuxEnv { wayland: false, session_type: Some("x11"), wayland_display: None, display: None, dbus: true },
            portal: Ok(Choice::Portal),
            x11: Ok(Choice::X11),
            expect: Err(ShortcutError::Unsupported),
            tried_portal: false,
            tried_x11: false,
        },
        Case {
            name: "empty DISPLAY with no Wayland session is unsupported",
            env: LinuxEnv { wayland: false, session_type: None, wayland_display: None, display: Some(""), dbus: true },
            portal: Ok(Choice::Portal),
            x11: Ok(Choice::X11),
            expect: Err(ShortcutError::Unsupported),
            tried_portal: false,
            tried_x11: false,
        },
    ];

    for case in cases {
        let mut tried_portal = false;
        let mut tried_x11 = false;
        let got = open_linux_backend(
            case.env,
            || { tried_portal = true; case.portal },
            || { tried_x11 = true; case.x11 },
        );
        assert_eq!(got, case.expect, "{}: backend result", case.name);
        assert_eq!(tried_portal, case.tried_portal, "{}: tried_portal", case.name);
        assert_eq!(tried_x11, case.tried_x11, "{}: tried_x11", case.name);
    }
}

#[test]
fn x11_numlock_keycodes_guards_zero_stride_and_u8_overflow() {
    const XK_NUM_LOCK: u32 = 0xff7f;

    // Normal X11 layout: min_keycode = 8, stride = 4, XK_Num_Lock at keycode 77 (index 69).
    let mut keysyms = vec![0u32; 80 * 4];
    keysyms[69 * 4 + 1] = XK_NUM_LOCK;
    assert_eq!(x11_numlock_keycodes(8, 4, &keysyms), vec![77]);

    // keysyms_per_keycode == 0 must never panic with slice::chunks(0).
    assert_eq!(x11_numlock_keycodes(8, 0, &[]), Vec::<u8>::new());
    assert_eq!(x11_numlock_keycodes(8, 0, &[XK_NUM_LOCK, XK_NUM_LOCK]), Vec::<u8>::new());

    // min_keycode + index reaching and exceeding u8::MAX must include 255 and stop cleanly
    // without panicking in debug or wrapping around to low keycodes in release.
    let overflow_syms = vec![0, 0, 0, 0, 0, XK_NUM_LOCK, XK_NUM_LOCK, XK_NUM_LOCK];
    // indices 0..=5 -> keycodes 250..=255; indices 6..=7 would be 256..=257 and must be ignored.
    assert_eq!(x11_numlock_keycodes(250, 1, &overflow_syms), vec![255]);

    // More than 256 chunks must not truncate `index as u8`.
    let mut huge = vec![0u32; 300];
    huge[247] = XK_NUM_LOCK; // 8 + 247 == 255 (valid)
    huge[248] = XK_NUM_LOCK; // 8 + 248 == 256 (overflow, ignored)
    huge[260] = XK_NUM_LOCK; // would have truncated to 4 -> 8 + 4 == 12!
    assert_eq!(x11_numlock_keycodes(8, 1, &huge), vec![255]);

    // Keyboard mapping span calculation avoids u8 overflow/underflow.
    assert_eq!(x11_keyboard_mapping_count(8, 255), 248);
    assert_eq!(x11_keyboard_mapping_count(0, 255), 255);
    assert_eq!(x11_keyboard_mapping_count(10, 5), 0);

    // Modifier mask handles normal Mod2 (row 4 -> 1 << 4 = 16), zero stride, and >8 rows.
    let mut mod_keys = vec![0u8; 8 * 2];
    mod_keys[4 * 2] = 77;
    assert_eq!(x11_numlock_mask(&[77], 2, &mod_keys), 1 << 4);
    assert_eq!(x11_numlock_mask(&[77], 0, &mod_keys), 0);
    let oversized_mods = vec![77u8; 32];
    assert_eq!(x11_numlock_mask(&[77], 1, &oversized_mods), 0x00ff);
}

#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")),
))]
#[test]
fn shortcut_keycaps_follow_active_xkb_layout_and_generation() {
    use winit::unix::xkb::{
        XkbContext, XkbKeymap, XkbState, clear_active_layout, publish_keymap_layout,
    };

    const US_FR_KEYMAP: &str = r#"xkb_keymap {
        xkb_keycodes "us_fr" {
            minimum = 8; maximum = 255;
            <AE01> = 10;
            <AE02> = 11;
            <AD01> = 24;
            <AD11> = 34;
            <LFSH> = 50;
            <SPCE> = 65;
        };
        xkb_types "us_fr" {
            type "ONE_LEVEL" { modifiers = none; level_name[Level1] = "Any"; };
            type "TWO_LEVEL" {
                modifiers = Shift;
                map[Shift] = Level2;
                level_name[Level1] = "Base";
                level_name[Level2] = "Shift";
            };
        };
        xkb_compat "us_fr" {};
        xkb_symbols "us_fr" {
            name[group1] = "US";
            name[group2] = "FR";
            key <LFSH> { type = "ONE_LEVEL", [ Shift_L ] };
            key <SPCE> { type = "ONE_LEVEL", [ space ] };
            key <AE01> { type = "TWO_LEVEL", [ 1, exclam ], [ ampersand, 1 ] };
            key <AE02> { type = "TWO_LEVEL", [ 2, at ], [ eacute, 2 ] };
            key <AD01> { type = "TWO_LEVEL", [ q, Q ], [ a, A ] };
            key <AD11> { type = "TWO_LEVEL", [ bracketleft, braceleft ], [ dead_circumflex, dead_diaeresis ] };
            modifier_map Shift { <LFSH> };
        };
    };"#;

    struct ClearGuard;
    impl Drop for ClearGuard {
        fn drop(&mut self) {
            clear_active_layout();
        }
    }

    let Some(context) = XkbContext::new() else {
        assert!(std::env::var_os("CI").is_none(), "libxkbcommon.so must be loadable on Linux CI");
        return;
    };
    let _labels = crate::labels::test_lock();
    crate::set_labels(|_| None);
    rune::ensure_el_hooks();
    clear_active_layout();
    let _clear = ClearGuard;

    let parse = |s: &str| s.parse::<rune::Shortcut>().unwrap();
    let mut seen = None;

    // Without a loaded keymap, keycaps stay on US labels.
    assert_eq!(parse("ctrl+1").keycaps(), ["Ctrl", "1"]);
    let gen0 = rune::keyboard_layout_generation();
    assert!(!rune_el::shortcuts::keys::poll_keyboard_layout_change(&mut seen));
    assert_eq!(seen, Some(gen0));

    let keymap = XkbKeymap::new_from_str(&context, US_FR_KEYMAP).expect("compile US/FR keymap");
    let mut state = XkbState::new(&keymap).expect("create xkb state");
    state.update_mask(0, 0, 0, 0, 0, 1);
    assert!(publish_keymap_layout(&keymap, &state));

    // Host poll observes the layout change once and advances the generation.
    assert!(rune_el::shortcuts::keys::poll_keyboard_layout_change(&mut seen));
    assert!(!rune_el::shortcuts::keys::poll_keyboard_layout_change(&mut seen));
    assert_eq!(rune::keyboard_layout_generation(), gen0 + 1);

    // AZERTY labels apply to keycaps(), while menu_keycaps(), named keys, and unmapped keys keep
    // their canonical labels.
    assert_eq!(parse("ctrl+1").keycaps(), ["Ctrl", "&"]);
    assert_eq!(parse("ctrl+2").keycaps(), ["Ctrl", "É"]);
    assert_eq!(parse("ctrl+q").keycaps(), ["Ctrl", "A"]);
    assert_eq!(parse("ctrl+[").keycaps(), ["Ctrl", "^"]);
    assert_eq!(parse("ctrl+k").keycaps(), ["Ctrl", "K"]);
    assert_eq!(parse("ctrl+space").keycaps(), ["Ctrl", "Space"]);
    assert_eq!(parse("ctrl+1").menu_keycaps(), ["Ctrl", "1"]);
    assert_eq!(parse("ctrl+q").menu_keycaps(), ["Ctrl", "Q"]);

    // Switching back to group 0 restores US labels and bumps generation again.
    state.update_mask(0, 0, 0, 0, 0, 0);
    assert!(publish_keymap_layout(&keymap, &state));
    assert!(rune_el::shortcuts::keys::poll_keyboard_layout_change(&mut seen));
    assert_eq!(parse("ctrl+1").keycaps(), ["Ctrl", "1"]);
}
