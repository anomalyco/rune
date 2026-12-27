use super::*;

const PLATFORMS: [KeyPlatform; 3] = [KeyPlatform::Mac, KeyPlatform::Windows, KeyPlatform::Linux];

/// Expected `[Mac, Windows, Linux]` results of `primary_alone_on` for every combination of
/// `(cmd, ctrl, logo, alt, shift)` (bit 0..4 respectively) on targets where `cmd` repeats Ctrl
/// (Windows, Linux, Android).
const EXPECTED_OTHER: [[bool; 3]; 32] = [
    [true, true, true],    // 00: cmd=false ctrl=false logo=false alt=false shift=false
    [true, true, true],    // 01: cmd=true  ctrl=false logo=false alt=false shift=false
    [false, true, true],   // 02: cmd=false ctrl=true  logo=false alt=false shift=false
    [false, true, true],   // 03: cmd=true  ctrl=true  logo=false alt=false shift=false
    [true, false, false],  // 04: cmd=false ctrl=false logo=true  alt=false shift=false
    [false, false, false], // 05: cmd=true  ctrl=false logo=true  alt=false shift=false
    [false, false, false], // 06: cmd=false ctrl=true  logo=true  alt=false shift=false
    [false, false, false], // 07: cmd=true  ctrl=true  logo=true  alt=false shift=false
    [false, false, false], // 08: cmd=false ctrl=false logo=false alt=true  shift=false
    [false, false, false], // 09: cmd=true  ctrl=false logo=false alt=true  shift=false
    [false, false, false], // 10: cmd=false ctrl=true  logo=false alt=true  shift=false
    [false, false, false], // 11: cmd=true  ctrl=true  logo=false alt=true  shift=false
    [false, false, false], // 12: cmd=false ctrl=false logo=true  alt=true  shift=false
    [false, false, false], // 13: cmd=true  ctrl=false logo=true  alt=true  shift=false
    [false, false, false], // 14: cmd=false ctrl=true  logo=true  alt=true  shift=false
    [false, false, false], // 15: cmd=true  ctrl=true  logo=true  alt=true  shift=false
    [true, true, true],    // 16: cmd=false ctrl=false logo=false alt=false shift=true
    [true, true, true],    // 17: cmd=true  ctrl=false logo=false alt=false shift=true
    [false, true, true],   // 18: cmd=false ctrl=true  logo=false alt=false shift=true
    [false, true, true],   // 19: cmd=true  ctrl=true  logo=false alt=false shift=true
    [true, false, false],  // 20: cmd=false ctrl=false logo=true  alt=false shift=true
    [false, false, false], // 21: cmd=true  ctrl=false logo=true  alt=false shift=true
    [false, false, false], // 22: cmd=false ctrl=true  logo=true  alt=false shift=true
    [false, false, false], // 23: cmd=true  ctrl=true  logo=true  alt=false shift=true
    [false, false, false], // 24: cmd=false ctrl=false logo=false alt=true  shift=true
    [false, false, false], // 25: cmd=true  ctrl=false logo=false alt=true  shift=true
    [false, false, false], // 26: cmd=false ctrl=true  logo=false alt=true  shift=true
    [false, false, false], // 27: cmd=true  ctrl=true  logo=false alt=true  shift=true
    [false, false, false], // 28: cmd=false ctrl=false logo=true  alt=true  shift=true
    [false, false, false], // 29: cmd=true  ctrl=false logo=true  alt=true  shift=true
    [false, false, false], // 30: cmd=false ctrl=true  logo=true  alt=true  shift=true
    [false, false, false], // 31: cmd=true  ctrl=true  logo=true  alt=true  shift=true
];

/// Expected `[Mac, Windows, Linux]` results of `primary_alone_on` on macOS, where `cmd` repeats
/// `logo` (⌘).
const EXPECTED_MACOS: [[bool; 3]; 32] = [
    [true, true, true],    // 00: cmd=false ctrl=false logo=false alt=false shift=false
    [true, true, true],    // 01: cmd=true  ctrl=false logo=false alt=false shift=false
    [false, true, true],   // 02: cmd=false ctrl=true  logo=false alt=false shift=false
    [false, false, false], // 03: cmd=true  ctrl=true  logo=false alt=false shift=false
    [true, false, false],  // 04: cmd=false ctrl=false logo=true  alt=false shift=false
    [true, false, false],  // 05: cmd=true  ctrl=false logo=true  alt=false shift=false
    [false, false, false], // 06: cmd=false ctrl=true  logo=true  alt=false shift=false
    [false, false, false], // 07: cmd=true  ctrl=true  logo=true  alt=false shift=false
    [false, false, false], // 08: cmd=false ctrl=false logo=false alt=true  shift=false
    [false, false, false], // 09: cmd=true  ctrl=false logo=false alt=true  shift=false
    [false, false, false], // 10: cmd=false ctrl=true  logo=false alt=true  shift=false
    [false, false, false], // 11: cmd=true  ctrl=true  logo=false alt=true  shift=false
    [false, false, false], // 12: cmd=false ctrl=false logo=true  alt=true  shift=false
    [false, false, false], // 13: cmd=true  ctrl=false logo=true  alt=true  shift=false
    [false, false, false], // 14: cmd=false ctrl=true  logo=true  alt=true  shift=false
    [false, false, false], // 15: cmd=true  ctrl=true  logo=true  alt=true  shift=false
    [true, true, true],    // 16: cmd=false ctrl=false logo=false alt=false shift=true
    [true, true, true],    // 17: cmd=true  ctrl=false logo=false alt=false shift=true
    [false, true, true],   // 18: cmd=false ctrl=true  logo=false alt=false shift=true
    [false, false, false], // 19: cmd=true  ctrl=true  logo=false alt=false shift=true
    [true, false, false],  // 20: cmd=false ctrl=false logo=true  alt=false shift=true
    [true, false, false],  // 21: cmd=true  ctrl=false logo=true  alt=false shift=true
    [false, false, false], // 22: cmd=false ctrl=true  logo=true  alt=false shift=true
    [false, false, false], // 23: cmd=true  ctrl=true  logo=true  alt=false shift=true
    [false, false, false], // 24: cmd=false ctrl=false logo=false alt=true  shift=true
    [false, false, false], // 25: cmd=true  ctrl=false logo=false alt=true  shift=true
    [false, false, false], // 26: cmd=false ctrl=true  logo=false alt=true  shift=true
    [false, false, false], // 27: cmd=true  ctrl=true  logo=false alt=true  shift=true
    [false, false, false], // 28: cmd=false ctrl=false logo=true  alt=true  shift=true
    [false, false, false], // 29: cmd=true  ctrl=false logo=true  alt=true  shift=true
    [false, false, false], // 30: cmd=false ctrl=true  logo=true  alt=true  shift=true
    [false, false, false], // 31: cmd=true  ctrl=true  logo=true  alt=true  shift=true
];

/// Expected `[Mac, Windows, Linux]` results of `primary_alone_on` on wasm32, where `cmd` can
/// repeat either `ctrl` or `logo`.
const EXPECTED_WASM: [[bool; 3]; 32] = [
    [true, true, true],    // 00: cmd=false ctrl=false logo=false alt=false shift=false
    [true, true, true],    // 01: cmd=true  ctrl=false logo=false alt=false shift=false
    [false, true, true],   // 02: cmd=false ctrl=true  logo=false alt=false shift=false
    [false, true, true],   // 03: cmd=true  ctrl=true  logo=false alt=false shift=false
    [true, false, false],  // 04: cmd=false ctrl=false logo=true  alt=false shift=false
    [true, false, false],  // 05: cmd=true  ctrl=false logo=true  alt=false shift=false
    [false, false, false], // 06: cmd=false ctrl=true  logo=true  alt=false shift=false
    [false, false, false], // 07: cmd=true  ctrl=true  logo=true  alt=false shift=false
    [false, false, false], // 08: cmd=false ctrl=false logo=false alt=true  shift=false
    [false, false, false], // 09: cmd=true  ctrl=false logo=false alt=true  shift=false
    [false, false, false], // 10: cmd=false ctrl=true  logo=false alt=true  shift=false
    [false, false, false], // 11: cmd=true  ctrl=true  logo=false alt=true  shift=false
    [false, false, false], // 12: cmd=false ctrl=false logo=true  alt=true  shift=false
    [false, false, false], // 13: cmd=true  ctrl=false logo=true  alt=true  shift=false
    [false, false, false], // 14: cmd=false ctrl=true  logo=true  alt=true  shift=false
    [false, false, false], // 15: cmd=true  ctrl=true  logo=true  alt=true  shift=false
    [true, true, true],    // 16: cmd=false ctrl=false logo=false alt=false shift=true
    [true, true, true],    // 17: cmd=true  ctrl=false logo=false alt=false shift=true
    [false, true, true],   // 18: cmd=false ctrl=true  logo=false alt=false shift=true
    [false, true, true],   // 19: cmd=true  ctrl=true  logo=false alt=false shift=true
    [true, false, false],  // 20: cmd=false ctrl=false logo=true  alt=false shift=true
    [true, false, false],  // 21: cmd=true  ctrl=false logo=true  alt=false shift=true
    [false, false, false], // 22: cmd=false ctrl=true  logo=true  alt=false shift=true
    [false, false, false], // 23: cmd=true  ctrl=true  logo=true  alt=false shift=true
    [false, false, false], // 24: cmd=false ctrl=false logo=false alt=true  shift=true
    [false, false, false], // 25: cmd=true  ctrl=false logo=false alt=true  shift=true
    [false, false, false], // 26: cmd=false ctrl=true  logo=false alt=true  shift=true
    [false, false, false], // 27: cmd=true  ctrl=true  logo=false alt=true  shift=true
    [false, false, false], // 28: cmd=false ctrl=false logo=true  alt=true  shift=true
    [false, false, false], // 29: cmd=true  ctrl=false logo=true  alt=true  shift=true
    [false, false, false], // 30: cmd=false ctrl=true  logo=true  alt=true  shift=true
    [false, false, false], // 31: cmd=true  ctrl=true  logo=true  alt=true  shift=true
];

#[test]
fn primary_alone_matches_truth_table_for_all_modifier_combinations_and_platforms() {
    let table = if cfg!(all(target_arch = "wasm32", target_os = "unknown")) {
        &EXPECTED_WASM
    } else if cfg!(any(target_os = "macos", target_os = "ios")) {
        &EXPECTED_MACOS
    } else {
        &EXPECTED_OTHER
    };

    for bits in 0u8..32 {
        let mods = Mods {
            cmd: bits & 1 != 0,
            ctrl: bits & 2 != 0,
            logo: bits & 4 != 0,
            alt: bits & 8 != 0,
            shift: bits & 16 != 0,
        };
        for (idx, platform) in PLATFORMS.into_iter().enumerate() {
            assert_eq!(
                primary_alone_on(mods, platform),
                table[bits as usize][idx],
                "bits={bits:02} {mods:?} on {platform:?}"
            );
        }
        assert_eq!(
            primary_alone(mods),
            primary_alone_on(mods, KeyPlatform::current()),
            "current() wrapper mismatch for bits={bits:02} {mods:?}"
        );
    }
}

#[test]
fn fold_merges_primary_alias_per_platform() {
    for bits in 0u8..64 {
        assert_eq!(fold(bits, KeyPlatform::Mac), if bits & SUPER != 0 { (bits & !SUPER) | PRIMARY } else { bits });
        assert_eq!(fold(bits, KeyPlatform::Windows), if bits & CTRL != 0 { (bits & !CTRL) | PRIMARY } else { bits });
        assert_eq!(fold(bits, KeyPlatform::Linux), if bits & CTRL != 0 { (bits & !CTRL) | PRIMARY } else { bits });
    }
}

#[test]
fn is_command_chord_matches_platform_alt_and_altgr_conventions() {
    let text = |s: &str, mods: Mods| KeyEvent { key: Key::Text(s.into()), mods };
    let cases = [
        // Plain and Shift text (including Linux and Windows Right-Alt AltGr) always types.
        (text("d", Mods::default()), [false, false, false]),
        (text("D", Mods { shift: true, ..Mods::default() }), [false, false, false]),
        // Alt alone (or with Shift) types on macOS (Option), but is a chord elsewhere.
        (text("d", Mods { alt: true, ..Mods::default() }), [false, true, true]),
        (text("D", Mods { alt: true, shift: true, ..Mods::default() }), [false, true, true]),
        // Alt+Logo is Option+⌘ on macOS and Alt+Super elsewhere: a command chord on every platform.
        (text("d", Mods { alt: true, logo: true, ..Mods::default() }), [true, true, true]),
        // Logo+Shift (⌘⇧K) and Logo+Space (⌘Space) are command chords on macOS, not off macOS.
        (text("K", Mods { logo: true, shift: true, ..Mods::default() }), [true, false, false]),
        (text(" ", Mods { logo: true, ..Mods::default() }), [true, false, false]),
        // Ctrl+Alt is AltGr off macOS (types), but a command chord on macOS.
        (text("€", Mods { ctrl: true, cmd: true, alt: true, ..Mods::default() }), [true, false, false]),
        (text("€", Mods { ctrl: true, alt: true, ..Mods::default() }), [true, false, false]),
        // Cmd or Ctrl without Alt is always a command chord.
        (text(" ", Mods { cmd: true, ..Mods::default() }), [true, true, true]),
        (text("a", Mods { ctrl: true, ..Mods::default() }), [true, true, true]),
        // Non-text keys are never text command chords.
        (KeyEvent { key: Key::Left, mods: Mods { alt: true, ..Mods::default() } }, [false, false, false]),
    ];
    for (ev, want) in cases {
        for (idx, platform) in PLATFORMS.into_iter().enumerate() {
            assert_eq!(
                ev.is_command_chord_on(platform),
                want[idx],
                "{ev:?} on {platform:?}"
            );
        }
        assert_eq!(ev.is_command_chord(), ev.is_command_chord_on(KeyPlatform::current()), "{ev:?}");
    }
}

#[test]
fn edit_command_recognizes_shift_and_ctrl_insert_off_macos_only() {
    let ins = |mods: Mods| KeyEvent { key: Key::Insert, mods };
    // On macOS/iOS hosts, `cmd` alongside `ctrl` repeats `logo` (`PRIMARY | SUPER` off macOS);
    // on Linux, Windows, and wasm32 hosts, `ctrl` + `cmd` folds to `PRIMARY`.
    let ctrl_cmd_copy = if cfg!(any(target_os = "macos", target_os = "ios")) {
        [None, None, None]
    } else {
        [None, Some('c'), Some('c')]
    };
    let cases = [
        // Shift+Insert pastes and Ctrl+Insert copies on Windows and Linux, never on macOS.
        (ins(Mods { shift: true, ..Mods::default() }), [None, Some('v'), Some('v')]),
        (ins(Mods { ctrl: true, ..Mods::default() }), [None, Some('c'), Some('c')]),
        (ins(Mods { ctrl: true, cmd: true, ..Mods::default() }), ctrl_cmd_copy),
        // Bare Insert is not an edit shortcut on any platform.
        (ins(Mods::default()), [None, None, None]),
        // Extra modifiers leave Insert for apps to bind.
        (ins(Mods { shift: true, ctrl: true, cmd: true, ..Mods::default() }), [None, None, None]),
        (ins(Mods { shift: true, ctrl: true, ..Mods::default() }), [None, None, None]),
        (ins(Mods { shift: true, cmd: true, ..Mods::default() }), [None, None, None]),
        (ins(Mods { shift: true, alt: true, ..Mods::default() }), [None, None, None]),
        (ins(Mods { shift: true, logo: true, ..Mods::default() }), [None, None, None]),
        (ins(Mods { ctrl: true, alt: true, ..Mods::default() }), [None, None, None]),
        (ins(Mods { ctrl: true, logo: true, ..Mods::default() }), [None, None, None]),
        (ins(Mods { alt: true, ..Mods::default() }), [None, None, None]),
        (ins(Mods { logo: true, ..Mods::default() }), [None, None, None]),
        // Existing Key::Command chords keep their rules on every platform.
        (KeyEvent { key: Key::Command('v'), mods: Mods::default() }, [Some('v'), Some('v'), Some('v')]),
        (KeyEvent { key: Key::Command('v'), mods: Mods { shift: true, ..Mods::default() } }, [None, None, None]),
        (KeyEvent { key: Key::Command('z'), mods: Mods { shift: true, ..Mods::default() } }, [Some('z'), Some('z'), Some('z')]),
        (KeyEvent { key: Key::Command('v'), mods: Mods { alt: true, ..Mods::default() } }, [None, None, None]),
    ];
    for (ev, want) in cases {
        for (idx, platform) in PLATFORMS.into_iter().enumerate() {
            assert_eq!(
                ev.edit_command_on(platform),
                want[idx],
                "{ev:?} on {platform:?}"
            );
        }
        assert_eq!(ev.edit_command(), ev.edit_command_on(KeyPlatform::current()), "{ev:?}");
    }
}

#[test]
fn edit_command_recognizes_shift_delete_off_macos_only() {
    let del = |mods: Mods| KeyEvent { key: Key::Delete, mods };
    let cases = [
        // Shift+Delete cuts on Windows and Linux, never on macOS.
        (del(Mods { shift: true, ..Mods::default() }), [None, Some('x'), Some('x')]),
        // Bare Delete is not a cut shortcut on any platform.
        (del(Mods::default()), [None, None, None]),
        // Extra or non-Shift modifiers leave Delete out of edit_command.
        (del(Mods { shift: true, ctrl: true, cmd: true, ..Mods::default() }), [None, None, None]),
        (del(Mods { shift: true, ctrl: true, ..Mods::default() }), [None, None, None]),
        (del(Mods { shift: true, cmd: true, ..Mods::default() }), [None, None, None]),
        (del(Mods { shift: true, alt: true, ..Mods::default() }), [None, None, None]),
        (del(Mods { shift: true, logo: true, ..Mods::default() }), [None, None, None]),
        (del(Mods { ctrl: true, ..Mods::default() }), [None, None, None]),
        (del(Mods { alt: true, ..Mods::default() }), [None, None, None]),
        (del(Mods { logo: true, ..Mods::default() }), [None, None, None]),
    ];
    for (ev, want) in cases {
        for (idx, platform) in PLATFORMS.into_iter().enumerate() {
            assert_eq!(
                ev.edit_command_on(platform),
                want[idx],
                "{ev:?} on {platform:?}"
            );
        }
        assert_eq!(ev.edit_command(), ev.edit_command_on(KeyPlatform::current()), "{ev:?}");
    }
}

#[test]
fn browser_platform_detects_windows_mac_and_linux_with_uad_precedence() {
    let cases = [
        // Windows: userAgentData.platform and navigator.platform variants.
        (Some("Windows"), Some("Win32"), KeyPlatform::Windows),
        (Some("Windows"), None, KeyPlatform::Windows),
        (Some("windows"), Some("Linux x86_64"), KeyPlatform::Windows),
        (None, Some("Win32"), KeyPlatform::Windows),
        (None, Some("Win64"), KeyPlatform::Windows),
        (None, Some("WinCE"), KeyPlatform::Windows),
        (Some(""), Some("Win32"), KeyPlatform::Windows),
        (Some("   "), Some("Win32"), KeyPlatform::Windows),
        (Some("Unknown"), Some("Win32"), KeyPlatform::Windows),
        // Apple: macOS, iOS, and navigator.platform strings.
        (Some("macOS"), Some("MacIntel"), KeyPlatform::Mac),
        (Some("iOS"), None, KeyPlatform::Mac),
        (None, Some("MacIntel"), KeyPlatform::Mac),
        (None, Some("MacPPC"), KeyPlatform::Mac),
        (None, Some("Mac68K"), KeyPlatform::Mac),
        (None, Some("iPhone"), KeyPlatform::Mac),
        (None, Some("iPad"), KeyPlatform::Mac),
        (None, Some("iPod"), KeyPlatform::Mac),
        (Some(""), Some("MacIntel"), KeyPlatform::Mac),
        (Some("Unknown"), Some("iPhone"), KeyPlatform::Mac),
        // Linux and other non-Apple, non-Windows platforms stay Linux.
        (Some("Linux"), Some("Linux x86_64"), KeyPlatform::Linux),
        (Some("Linux"), Some("Win32"), KeyPlatform::Linux),
        (Some("Android"), Some("Linux armv8l"), KeyPlatform::Linux),
        (Some("Chrome OS"), Some("Linux x86_64"), KeyPlatform::Linux),
        (None, Some("Linux x86_64"), KeyPlatform::Linux),
        (None, Some("FreeBSD amd64"), KeyPlatform::Linux),
        (None, Some("Darwin"), KeyPlatform::Linux),
        (None, Some("日本語"), KeyPlatform::Linux),
        (None, Some(""), KeyPlatform::Linux),
        (None, None, KeyPlatform::Linux),
    ];
    for (uad, platform, want) in cases {
        assert_eq!(
            KeyPlatform::from_browser_platform(uad, platform),
            want,
            "userAgentData={uad:?}, platform={platform:?}"
        );
    }
}

#[test]
fn mods_constants_and_combinators() {
    assert!(Mods::NONE.is_empty());
    assert_eq!(Mods::NONE, Mods::default());
    assert!(!Mods::ALT.is_empty());
    assert!(Mods::CMD.primary());
    const CHORD: Mods = Mods::CTRL.union(Mods::SHIFT);
    assert_eq!(CHORD, Mods::CTRL | Mods::SHIFT);
    assert!(CHORD.ctrl && CHORD.shift && !CHORD.alt && !CHORD.cmd && !CHORD.logo);
    let mut acc = Mods::ALT;
    acc |= Mods::LOGO;
    assert_eq!(acc, Mods { alt: true, logo: true, ..Mods::NONE });
}
