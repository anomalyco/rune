use super::{DirectCommit, KeyDown, should_direct_commit};
use crate::edit::Ime;
use crate::input::host_events::{KeyInput, ime_core, keyboard_core};
use crate::{Cx, El, Env, Key, KeyEvent, Mods, PhysicalKeyCode, Runtime, TextEdit, TextStyle, text_input};

fn key(chars: Option<&str>) -> KeyDown {
    KeyDown {
        view: 1,
        chars: chars.map(str::to_owned),
        chars_ignoring_mods: chars.map(str::to_owned),
        ctrl: false,
        cmd: false,
        alt: false,
        option_as_alt: false,
    }
}

#[test]
fn full_width_punctuation_without_marked_text_commits() {
    for (ascii, fullwidth) in [
        (",", "，"),
        (".", "。"),
        ("?", "？"),
        ("!", "！"),
        (":", "："),
        (";", "；"),
        ("\"", "“"),
        ("'", "‘"),
        ("^", "……"),
        ("_", "——"),
        ("\\", "、"),
        ("[", "【"),
        (" ", "\u{3000}"),
    ] {
        assert!(
            should_direct_commit(&key(Some(ascii)), false, fullwidth),
            "expected {ascii:?} -> {fullwidth:?} to direct-commit"
        );
    }
}

#[test]
fn plain_typing_and_marked_text_and_shortcuts_stay_unchanged() {
    // Plain Latin and half-width punctuation match the key event's characters.
    for ch in ["a", "A", ",", ".", "?", " ", "ü", "й"] {
        assert!(!should_direct_commit(&key(Some(ch)), false, ch), "{ch:?}");
    }
    // Marked text is already committed by winit's own insertText: path.
    assert!(!should_direct_commit(&key(Some(",")), true, "，"));
    // Empty and control characters are never direct commits.
    for bad in ["", "\r", "\n", "\t", "\u{1b}", "\u{7f}", "，\n"] {
        assert!(!should_direct_commit(&key(Some(",")), false, bad), "{bad:?}");
    }
    // Cmd and Ctrl chords never turn into IME commits.
    let mut cmd = key(Some("c"));
    cmd.cmd = true;
    assert!(!should_direct_commit(&cmd, false, "ç"));
    let mut ctrl = key(Some("c"));
    ctrl.ctrl = true;
    assert!(!should_direct_commit(&ctrl, false, "ç"));
    // Option text whose characters already match the NSEvent stays on KeyboardInput.
    let mut opt = KeyDown {
        view: 1,
        chars: Some("å".into()),
        chars_ignoring_mods: Some("a".into()),
        ctrl: false,
        cmd: false,
        alt: true,
        option_as_alt: false,
    };
    assert!(!should_direct_commit(&opt, false, "å"));
    assert!(!should_direct_commit(&opt, false, "a"));
    // With Option-as-Alt enabled, Option chords stay on KeyboardInput even if IME inserts text.
    opt.option_as_alt = true;
    assert!(!should_direct_commit(&opt, false, "α"));
}

#[test]
fn direct_commit_scopes_to_active_view_and_clears_on_end() {
    let mut dc = DirectCommit::new();

    // Outside keyDown:, insertText: is ignored and never leaks to a later key.
    dc.record_insert(1, false, "，");
    assert_eq!(dc.take(1), None);

    // Inside keyDown: on view 1, a substituted insertText: is taken once by view 1 only.
    dc.begin(key(Some(",")));
    dc.record_insert(2, false, "。"); // wrong view
    assert_eq!(dc.take(1), None);
    dc.record_insert(1, false, "，");
    assert_eq!(dc.take(2), None);
    assert_eq!(dc.take(1), Some("，".into()));
    assert_eq!(dc.take(1), None);
    dc.end();

    // Unconsumed commits are dropped when keyDown: exits.
    dc.begin(key(Some(".")));
    dc.record_insert(1, false, "。");
    dc.end();
    assert_eq!(dc.take(1), None);

    // Multiple substituted inserts in one keyDown: concatenate in order.
    dc.begin(key(Some("[")));
    dc.record_insert(1, false, "「");
    dc.record_insert(1, false, "」");
    assert_eq!(dc.take(1), Some("「」".into()));
    dc.end();
}

#[test]
fn direct_commit_inserts_fullwidth_punctuation_into_focused_text_input() {
    #[derive(Default)]
    struct Form {
        edit: TextEdit,
        keys: Vec<Key>,
        ups: Vec<Key>,
    }
    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .key("f")
            .label("Field")
            .size(200.0, 40.0)
            .on_edit(|s: &mut Form| &mut s.edit)
            .on_key_up(|s: &mut Form, ev, _| { s.ups.push(ev.key.clone()); true })
    }
    let mut edit = TextEdit::new("");
    edit.focused = true;
    let mut rt = Runtime::new(Form { edit, keys: Vec::new(), ups: Vec::new() }, view, (200.0, 40.0), Env::default());
    rt.on_key = Some(|s, ev, _| { s.keys.push(ev.key.clone()); false });
    rt.frame(0.0);

    let mut dc = DirectCommit::new();

    // Simulate macOS Pinyin typing ',', '.', '?' without marked text: insertText: provides
    // full-width punctuation, so the matching KeyboardInput press routes as Ime::Commit and the
    // release of the key is suppressed.
    for (ascii, fullwidth, phys) in [
        (",", "，", PhysicalKeyCode::Comma),
        (".", "。", PhysicalKeyCode::Period),
        ("?", "？", PhysicalKeyCode::Slash),
    ] {
        dc.begin(key(Some(ascii)));
        dc.record_insert(1, false, fullwidth);
        if let Some(text) = dc.take(1) {
            ime_core(rt.core_mut(), None, Ime::Commit(text));
        } else {
            let (core, mut app) = rt.split_mut();
            keyboard_core(core, &mut app, KeyInput {
                physical: Some(phys),
                logical: Some(KeyEvent { key: Key::Text(ascii.into()), mods: Mods::default() }),
                base: ascii.chars().next(),
                mods: Mods::default(),
                pressed: true,
                repeat: false,
                unhandled: None,
                text: None,
                consumed_mods: Default::default(),
            });
        }
        dc.end();
        rt.frame(0.0);
        // Matching keyUp arrives after keyDown:.
        {
            let (core, mut app) = rt.split_mut();
            keyboard_core(core, &mut app, KeyInput {
                physical: Some(phys),
                logical: Some(KeyEvent { key: Key::Text(ascii.into()), mods: Mods::default() }),
                base: ascii.chars().next(),
                mods: Mods::default(),
                pressed: false,
                repeat: false,
                unhandled: None,
                text: None,
                consumed_mods: Default::default(),
            });
        }
        rt.frame(0.0);
    }

    // Plain ASCII 'a' (insertText: matches keyDown:) continues through KeyboardInput, typing
    // into the field and delivering its matching keyUp.
    dc.begin(key(Some("a")));
    dc.record_insert(1, false, "a");
    assert_eq!(dc.take(1), None);
    {
        let (core, mut app) = rt.split_mut();
        keyboard_core(core, &mut app, KeyInput {
            physical: Some(PhysicalKeyCode::KeyA),
            logical: Some(KeyEvent { key: Key::Text("a".into()), mods: Mods::default() }),
            base: Some('a'),
            mods: Mods::default(),
            pressed: true,
            repeat: false,
            unhandled: None,
            text: None,
            consumed_mods: Default::default(),
        });
    }
    dc.end();
    rt.frame(0.0);
    {
        let (core, mut app) = rt.split_mut();
        keyboard_core(core, &mut app, KeyInput {
            physical: Some(PhysicalKeyCode::KeyA),
            logical: Some(KeyEvent { key: Key::Text("a".into()), mods: Mods::default() }),
            base: Some('a'),
            mods: Mods::default(),
            pressed: false,
            repeat: false,
            unhandled: None,
            text: None,
            consumed_mods: Default::default(),
        });
    }
    rt.frame(0.0);

    // Cmd shortcut never direct-commits and still reaches on_key.
    let mut cmd_k = key(Some("k"));
    cmd_k.cmd = true;
    dc.begin(cmd_k);
    dc.record_insert(1, false, "˚");
    assert_eq!(dc.take(1), None);
    {
        let cmd_mods = Mods { cmd: true, ..Mods::default() };
        let (core, mut app) = rt.split_mut();
        keyboard_core(core, &mut app, KeyInput {
            physical: Some(PhysicalKeyCode::KeyK),
            logical: Some(KeyEvent { key: Key::Command('k'), mods: cmd_mods }),
            base: Some('k'),
            mods: cmd_mods,
            pressed: true,
            repeat: false,
            unhandled: None,
            text: None,
            consumed_mods: Default::default(),
        });
    }
    dc.end();
    rt.frame(0.0);

    assert_eq!(rt.state.edit.text, "，。？a");
    assert_eq!(rt.state.keys, [Key::Command('k')]);
    assert_eq!(rt.state.ups, [Key::Text("a".into())], "only non-IME key releases reach on_key_up");
}

#[test]
fn option_as_alt_matches_left_right_both_and_none_modifier_masks() {
    use super::{NX_DEVICELALTKEYMASK, NX_DEVICERALTKEYMASK, option_as_alt_matches};
    use crate::OptionAsAlt;

    let left = NX_DEVICELALTKEYMASK;
    let right = NX_DEVICERALTKEYMASK;
    let both = left | right;

    // Without Option held, no mode matches (even if stale device bits were present).
    for mode in [OptionAsAlt::None, OptionAsAlt::Left, OptionAsAlt::Right, OptionAsAlt::Both] {
        for bits in [0, left, right, both] {
            assert!(!option_as_alt_matches(mode, false, bits), "{mode:?} with alt=false bits={bits:#x}");
        }
    }

    // None never matches (default text fields always type the layout's Option characters).
    for bits in [0, left, right, both] {
        assert!(!option_as_alt_matches(OptionAsAlt::None, true, bits));
    }

    // Left matches only when NX_DEVICELALTKEYMASK is set.
    assert!(!option_as_alt_matches(OptionAsAlt::Left, true, 0));
    assert!(option_as_alt_matches(OptionAsAlt::Left, true, left));
    assert!(!option_as_alt_matches(OptionAsAlt::Left, true, right));
    assert!(option_as_alt_matches(OptionAsAlt::Left, true, both));

    // Right matches only when NX_DEVICERALTKEYMASK is set.
    assert!(!option_as_alt_matches(OptionAsAlt::Right, true, 0));
    assert!(!option_as_alt_matches(OptionAsAlt::Right, true, left));
    assert!(option_as_alt_matches(OptionAsAlt::Right, true, right));
    assert!(option_as_alt_matches(OptionAsAlt::Right, true, both));

    // Both matches whenever Option is held, even on synthetic events without device-side bits.
    for bits in [0, left, right, both] {
        assert!(option_as_alt_matches(OptionAsAlt::Both, true, bits));
    }
}

#[test]
fn direct_commit_keeps_unselected_option_key_composing_when_left_or_right_is_alt() {
    use super::{NX_DEVICELALTKEYMASK, NX_DEVICERALTKEYMASK, option_as_alt_matches};
    use crate::OptionAsAlt;

    // With OptionAsAlt::Left, left Option acts as Alt (suppresses direct commit) while right Option
    // keeps normal character/IME composition (e.g. German Option+5 -> '[' or IME substitution).
    let left_kd = KeyDown {
        view: 1,
        chars: Some("[".into()),
        chars_ignoring_mods: Some("5".into()),
        ctrl: false,
        cmd: false,
        alt: true,
        option_as_alt: option_as_alt_matches(OptionAsAlt::Left, true, NX_DEVICELALTKEYMASK),
    };
    assert!(!should_direct_commit(&left_kd, false, "「"));

    let right_kd = KeyDown {
        view: 1,
        chars: Some("[".into()),
        chars_ignoring_mods: Some("5".into()),
        ctrl: false,
        cmd: false,
        alt: true,
        option_as_alt: option_as_alt_matches(OptionAsAlt::Left, true, NX_DEVICERALTKEYMASK),
    };
    assert!(!right_kd.option_as_alt);
    assert!(should_direct_commit(&right_kd, false, "「"));
    // Layout character matching NSEvent.characters stays on KeyboardInput (types '[').
    assert!(!should_direct_commit(&right_kd, false, "["));
}

#[cfg(target_os = "macos")]
#[test]
fn winit_option_as_alt_maps_all_modes_and_resets_when_ime_disallowed() {
    use crate::OptionAsAlt;
    use crate::input::host_events::winit_option_as_alt;
    use winit::platform::macos::OptionAsAlt as WinitOpt;

    assert_eq!(winit_option_as_alt(true, OptionAsAlt::None), WinitOpt::None);
    assert_eq!(winit_option_as_alt(true, OptionAsAlt::Left), WinitOpt::OnlyLeft);
    assert_eq!(winit_option_as_alt(true, OptionAsAlt::Right), WinitOpt::OnlyRight);
    assert_eq!(winit_option_as_alt(true, OptionAsAlt::Both), WinitOpt::Both);
    for mode in [OptionAsAlt::None, OptionAsAlt::Left, OptionAsAlt::Right, OptionAsAlt::Both] {
        assert_eq!(winit_option_as_alt(false, mode), WinitOpt::None);
    }
}

#[test]
fn windows_ime_utf16_mapping_preserves_ascii_cjk_and_surrogate_pair_boundaries() {
    use super::{
        confirm_reconvert_range, parse_windows_clauses, reconvert_utf16_range,
        utf8_to_utf16_offset, utf16_to_utf8_ceil, utf16_to_utf8_floor,
    };
    use crate::edit::{Clause, ImeText};

    // Baseline ASCII & BMP CJK: must stay exact.
    let bmp = "ab漢字cd";
    assert_eq!(utf16_to_utf8_floor(bmp, 0), 0);
    assert_eq!(utf16_to_utf8_floor(bmp, 2), 2);
    assert_eq!(utf16_to_utf8_floor(bmp, 3), 5);
    assert_eq!(utf16_to_utf8_floor(bmp, 4), 8);
    assert_eq!(utf16_to_utf8_floor(bmp, 6), bmp.len());
    assert_eq!(utf8_to_utf16_offset(bmp, 5), 3);
    assert_eq!(utf8_to_utf16_offset(bmp, 8), 4);

    // Non-BMP surrogate pairs: "a😀漢字🎉b"
    // UTF-8 byte starts: 'a'@0(1), '😀'@1(4), '漢'@5(3), '字'@8(3), '🎉'@11(4), 'b'@15(1), end=16
    // UTF-16 unit starts: 'a'@0(1), '😀'@1(2), '漢'@3(1), '字'@4(1), '🎉'@5(2), 'b'@7(1), end=8
    let mixed = "a😀漢字🎉b";
    for u in 0..=10 {
        let floor = utf16_to_utf8_floor(mixed, u);
        let ceil = utf16_to_utf8_ceil(mixed, u);
        assert!(mixed.is_char_boundary(floor), "floor({u})={floor} not char boundary");
        assert!(mixed.is_char_boundary(ceil), "ceil({u})={ceil} not char boundary");
        assert!(floor <= ceil);
    }
    assert_eq!(utf16_to_utf8_floor(mixed, 1), 1);
    assert_eq!(utf16_to_utf8_floor(mixed, 2), 1); // mid-'😀' snaps down to '😀' start
    assert_eq!(utf16_to_utf8_ceil(mixed, 2), 5); // mid-'😀' snaps up to '😀' end
    assert_eq!(utf16_to_utf8_floor(mixed, 3), 5); // right after '😀' -> '漢'
    assert_eq!(utf16_to_utf8_floor(mixed, 6), 11); // mid-'🎉' snaps down to '🎉' start
    assert_eq!(utf16_to_utf8_ceil(mixed, 6), 15); // mid-'🎉' snaps up to '🎉' end
    assert_eq!(utf16_to_utf8_floor(mixed, 7), 15); // 'b'
    assert_eq!(utf16_to_utf8_floor(mixed, 8), 16);

    // UTF-8 -> UTF-16 round trip, including mid-UTF-8 byte offsets without panic.
    assert_eq!(utf8_to_utf16_offset(mixed, 1), 1);
    assert_eq!(utf8_to_utf16_offset(mixed, 2), 1);
    assert_eq!(utf8_to_utf16_offset(mixed, 4), 1);
    assert_eq!(utf8_to_utf16_offset(mixed, 5), 3);
    assert_eq!(utf8_to_utf16_offset(mixed, 11), 5);
    assert_eq!(utf8_to_utf16_offset(mixed, 15), 7);
    assert_eq!(utf8_to_utf16_offset(mixed, 16), 8);
    assert_eq!(utf8_to_utf16_offset(mixed, 99), 8);

    // IMR_CONFIRMRECONVERTSTRING with surrogate pair before and inside selection.
    assert_eq!(confirm_reconvert_range(mixed, 10, 2, 2), Some(11..15)); // "😀"
    assert_eq!(confirm_reconvert_range(mixed, 10, 6, 2), Some(15..21)); // "漢字" after emoji
    // Mid-surrogate boundaries must snap to valid UTF-8 boundaries instead of producing byte 4 (3 from start of emoji).
    assert_eq!(confirm_reconvert_range(mixed, 0, 2, 1), Some(1..5)); // high surrogate alone -> full "😀"
    assert_eq!(confirm_reconvert_range(mixed, 0, 4, 1), Some(1..5)); // low surrogate alone -> full "😀"
    assert_eq!(confirm_reconvert_range(mixed, 0, 4, 0), Some(1..1)); // empty caret mid-surrogate -> valid boundary
    // Odd byte offset or overflowing length is rejected.
    assert_eq!(confirm_reconvert_range(mixed, 0, 3, 1), None);
    assert_eq!(confirm_reconvert_range(mixed, 0, 2, u32::MAX), None);
    assert_eq!(confirm_reconvert_range(mixed, 0, 18, 1), None);

    // Round-trip IMR_RECONVERTSTRING -> IMR_CONFIRMRECONVERTSTRING across emoji.
    let ime_text = ImeText { text: mixed.into(), start: 4, selection: 5..11 }; // "漢字"
    let (start_u16, len_u16) = reconvert_utf16_range(&ime_text, false);
    assert_eq!((start_u16, len_u16), (3, 2));
    assert_eq!(
        confirm_reconvert_range(&ime_text.text, ime_text.start, start_u16 * 2, len_u16),
        Some(9..15),
    );
    // Document feed uses caret at selection.end after emoji.
    assert_eq!(reconvert_utf16_range(&ime_text, true), (5, 0));

    // GCS_COMPCLAUSE parsing with valid and mid-surrogate clause boundaries.
    let comp_bytes: Vec<u8> = mixed.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let bounds_bytes = |bs: &[u32]| -> Vec<u8> { bs.iter().flat_map(|b| b.to_le_bytes()).collect() };
    let attr = vec![0u8, 0, 0, 1, 1, 0, 0, 0];
    let (decoded, clauses) = parse_windows_clauses(
        &comp_bytes,
        &bounds_bytes(&[0, 3, 5, 8]),
        &attr,
        |a| a == 1,
    ).expect("valid UTF-16");
    assert_eq!(decoded, mixed);
    assert_eq!(clauses, vec![
        Clause::new(0..5),
        Clause::new(5..11).target(),
        Clause::new(11..16),
    ]);

    // A malformed IME splitting inside both surrogate pairs must still yield only valid UTF-8
    // non-empty, non-overlapping clauses covering valid char boundaries.
    let (_, split_clauses) = parse_windows_clauses(
        &comp_bytes,
        &bounds_bytes(&[0, 2, 6, 8]),
        &attr,
        |a| a == 1,
    ).expect("valid UTF-16");
    assert_eq!(split_clauses, vec![
        Clause::new(0..1),
        Clause::new(1..11),
        Clause::new(11..16),
    ]);
    for c in &split_clauses {
        assert!(decoded.is_char_boundary(c.range().start));
        assert!(decoded.is_char_boundary(c.range().end));
        assert!(c.range().start < c.range().end);
    }
}

#[test]
fn rtl_primary_lang_ids_match_windows_rtl_layouts() {
    use super::is_rtl_primary_lang_id;
    // Primary language IDs extracted via PRIMARYLANGID(LOWORD(hkl)) = (hkl as u16) & 0x03ff.
    for hkl in [0x0401u16, 0x0801, 0x040d, 0x0420, 0x0429, 0x045a, 0x0480] {
        assert!(is_rtl_primary_lang_id(hkl & 0x03ff), "expected RTL for HKL {hkl:#06x}");
    }
    for hkl in [0x0000u16, 0x0409, 0x0809, 0x0407, 0x0419, 0x0422, 0x0411, 0x0804] {
        assert!(!is_rtl_primary_lang_id(hkl & 0x03ff), "expected LTR for HKL {hkl:#06x}");
    }
}

/// Structural seam guard for #2746: vendored winit's Wayland `SeatHandler` must not destroy
/// `zwp_text_input_v3` in `remove_capability` (e.g. when a virtual touch device disappears),
/// and must detach it from windows and destroy it only in `remove_seat`.
#[test]
fn vendored_winit_wayland_seat_keeps_text_input_across_capability_removal() {
    let seat_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit/src/platform_impl/linux/wayland/seat/mod.rs"
    ))
    .expect("read vendor/winit Wayland seat/mod.rs");

    let handler = seat_rs
        .split("impl SeatHandler for WinitState")
        .nth(1)
        .and_then(|s| s.split("impl WinitState").next())
        .expect("SeatHandler impl in vendor/winit Wayland seat/mod.rs");

    let new_cap = handler
        .split("fn new_capability")
        .nth(1)
        .and_then(|s| s.split("fn remove_capability").next())
        .expect("new_capability body");
    let remove_cap = handler
        .split("fn remove_capability")
        .nth(1)
        .and_then(|s| s.split("fn new_seat").next())
        .expect("remove_capability body");
    let remove_seat = handler
        .split("fn remove_seat")
        .nth(1)
        .expect("remove_seat body");

    assert!(
        new_cap.contains("seat_state.text_input.is_none()"),
        "new_capability must still lazily bind zwp_text_input_v3 when absent",
    );
    assert!(
        !remove_cap.contains("text_input"),
        "remove_capability must never take or destroy zwp_text_input_v3: {remove_cap}",
    );
    assert!(
        remove_seat.contains("self.seats.remove(&seat.id()).and_then(|seat| seat.text_input)"),
        "remove_seat must extract the removed seat's zwp_text_input_v3",
    );
    assert!(
        remove_seat.contains("self.on_text_input_destroy(&text_input)")
            && remove_seat.contains("text_input.destroy()"),
        "remove_seat must detach text_input from windows and destroy it",
    );
    assert!(
        seat_rs.contains("fn on_text_input_destroy")
            && seat_rs.contains(".text_input_left(text_input)"),
        "WinitState::on_text_input_destroy must remove the destroyed proxy from windows",
    );

    let patch = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit.patch"
    ))
    .expect("read vendor/winit.patch");
    assert!(
        patch.contains("diff --git a/src/platform_impl/linux/wayland/seat/mod.rs")
            && patch.contains("-        if let Some(text_input) = seat_state.text_input.take() {")
            && patch.contains("+        if let Some(text_input) = self.seats.remove(&seat.id()).and_then(|seat| seat.text_input) {"),
        "vendor/winit.patch must record the Wayland seat text_input lifecycle fix",
    );
}

#[test]
fn wayland_seat_text_input_survives_capability_hotplug_until_seat_removed() {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Cap { Pointer, Keyboard, Touch }

    struct Seat {
        text_input: Option<u32>,
        pointer: bool,
        keyboard: bool,
        touch: bool,
    }

    struct Harness {
        next_ti: u32,
        seat: Option<Seat>,
        window_text_inputs: Vec<u32>,
        destroyed: Vec<u32>,
    }

    impl Harness {
        fn new() -> Self {
            Self {
                next_ti: 23,
                seat: Some(Seat { text_input: None, pointer: false, keyboard: false, touch: false }),
                window_text_inputs: Vec::new(),
                destroyed: Vec::new(),
            }
        }

        fn new_capability(&mut self, cap: Cap) {
            let Some(seat) = self.seat.as_mut() else { return };
            match cap {
                Cap::Pointer => seat.pointer = true,
                Cap::Keyboard => seat.keyboard = true,
                Cap::Touch => seat.touch = true,
            }
            if seat.text_input.is_none() {
                let id = self.next_ti;
                self.next_ti += 1;
                seat.text_input = Some(id);
            }
        }

        fn remove_capability(&mut self, cap: Cap) {
            let Some(seat) = self.seat.as_mut() else { return };
            // zwp_text_input_v3 is bound to wl_seat, not to any individual capability.
            match cap {
                Cap::Pointer => seat.pointer = false,
                Cap::Keyboard => seat.keyboard = false,
                Cap::Touch => seat.touch = false,
            }
        }

        fn enter_window(&mut self) {
            if let Some(id) = self.seat.as_ref().and_then(|s| s.text_input)
                && !self.window_text_inputs.contains(&id)
            {
                self.window_text_inputs.push(id);
            }
        }

        fn remove_seat(&mut self) {
            if let Some(id) = self.seat.take().and_then(|s| s.text_input) {
                self.window_text_inputs.retain(|&t| t != id);
                self.destroyed.push(id);
            }
        }

        fn live_window_text_inputs(&self) -> Vec<u32> {
            self.window_text_inputs
                .iter()
                .copied()
                .filter(|id| !self.destroyed.contains(id))
                .collect()
        }
    }

    let mut h = Harness::new();
    // Startup: wl_seat capabilities = 3 (Pointer + Keyboard) creates one zwp_text_input_v3 (#23).
    h.new_capability(Cap::Pointer);
    h.new_capability(Cap::Keyboard);
    h.enter_window();
    assert_eq!(h.seat.as_ref().unwrap().text_input, Some(23));
    assert_eq!(h.live_window_text_inputs(), vec![23]);

    // Virtual touch added (capabilities 3 -> 7) and removed (7 -> 3): #23 stays live and entered.
    h.new_capability(Cap::Touch);
    h.remove_capability(Cap::Touch);
    assert_eq!(h.seat.as_ref().unwrap().text_input, Some(23));
    assert!(h.destroyed.is_empty());
    assert_eq!(h.live_window_text_inputs(), vec![23]);

    // All capabilities transiently removed (3 -> 0) and Keyboard restored: still #23, no leak.
    h.remove_capability(Cap::Pointer);
    h.remove_capability(Cap::Keyboard);
    assert_eq!(h.seat.as_ref().unwrap().text_input, Some(23));
    assert!(h.destroyed.is_empty());
    h.new_capability(Cap::Keyboard);
    assert_eq!(h.seat.as_ref().unwrap().text_input, Some(23));
    assert_eq!(h.next_ti, 24);

    // Seat removal detaches #23 from the window and destroys it once.
    h.remove_seat();
    assert!(h.window_text_inputs.is_empty());
    assert_eq!(h.destroyed, vec![23]);
}

#[test]
fn macos_ime_telex_commit_with_space_and_cjk_commits_without_space_end_to_end() {
    #[derive(Default)]
    struct Form {
        edit: TextEdit,
        ups: Vec<Key>,
    }
    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .key("f")
            .label("Field")
            .size(240.0, 40.0)
            .on_edit(|s: &mut Form| &mut s.edit)
            .on_key_up(|s: &mut Form, ev, _| { s.ups.push(ev.key.clone()); true })
    }
    let mut edit = TextEdit::new("");
    edit.focused = true;
    let mut rt = Runtime::new(Form { edit, ups: Vec::new() }, view, (240.0, 40.0), Env::default());
    rt.frame(0.0);

    let mut dc = DirectCommit::new();

    // 1. Vietnamese Telex: preedit "việt", then Space commits "việt" and forwards Space as
    // KeyboardInput (Space press clears KeyReleases's IME eat state, so Space keyUp delivers).
    ime_core(rt.core_mut(), None, Ime::Preedit("việt".into(), Some((6, 6)), Vec::new()));
    rt.frame(0.0);
    dc.begin(key(Some(" ")));
    dc.record_insert(1, true, "việt"); // marked text -> winit commits, DirectCommit ignores
    ime_core(rt.core_mut(), None, Ime::Preedit(String::new(), None, Vec::new()));
    ime_core(rt.core_mut(), None, Ime::Commit("việt".into()));
    dc.record_insert(1, false, " "); // post-commit Space matches keyDown -> KeyboardInput
    assert_eq!(dc.take(1), None);
    {
        let (core, mut app) = rt.split_mut();
        keyboard_core(core, &mut app, KeyInput {
            physical: Some(PhysicalKeyCode::Space),
            logical: Some(KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() }),
            base: Some(' '),
            mods: Mods::default(),
            pressed: true,
            repeat: false,
            unhandled: None,
            text: Some(" ".into()),
            consumed_mods: Default::default(),
        });
    }
    dc.end();
    rt.frame(0.0);
    {
        let (core, mut app) = rt.split_mut();
        keyboard_core(core, &mut app, KeyInput {
            physical: Some(PhysicalKeyCode::Space),
            logical: Some(KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() }),
            base: Some(' '),
            mods: Mods::default(),
            pressed: false,
            repeat: false,
            unhandled: None,
            text: None,
            consumed_mods: Default::default(),
        });
    }
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "việt ");
    assert_eq!(rt.state.ups, [Key::Text(" ".into())]);

    // 2. Chinese Pinyin: preedit "ni hao", then Space confirms candidate #1 ("你好") and consumes
    // Space (no follow-up KeyboardInput(Space) press; the subsequent Space release is eaten).
    rt.state.ups.clear();
    ime_core(rt.core_mut(), None, Ime::Preedit("ni hao".into(), Some((6, 6)), Vec::new()));
    rt.frame(0.0);
    dc.begin(key(Some(" ")));
    dc.record_insert(1, true, "你好");
    ime_core(rt.core_mut(), None, Ime::Preedit(String::new(), None, Vec::new()));
    ime_core(rt.core_mut(), None, Ime::Commit("你好".into()));
    dc.end();
    rt.frame(0.0);
    {
        let (core, mut app) = rt.split_mut();
        keyboard_core(core, &mut app, KeyInput {
            physical: Some(PhysicalKeyCode::Space),
            logical: Some(KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() }),
            base: Some(' '),
            mods: Mods::default(),
            pressed: false,
            repeat: false,
            unhandled: None,
            text: None,
            consumed_mods: Default::default(),
        });
    }
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "việt 你好", "Pinyin Space commit must not append a space");
    assert!(rt.state.ups.is_empty(), "consumed Pinyin Space release must stay suppressed");

    // 3. Japanese Hiragana: Return confirms "日本" and consumes Return (no newline, no Return up).
    ime_core(rt.core_mut(), None, Ime::Preedit("日本".into(), Some((6, 6)), Vec::new()));
    rt.frame(0.0);
    ime_core(rt.core_mut(), None, Ime::Preedit(String::new(), None, Vec::new()));
    ime_core(rt.core_mut(), None, Ime::Commit("日本".into()));
    rt.frame(0.0);
    {
        let (core, mut app) = rt.split_mut();
        keyboard_core(core, &mut app, KeyInput {
            physical: Some(PhysicalKeyCode::Enter),
            logical: Some(KeyEvent { key: Key::Enter, mods: Mods::default() }),
            base: None,
            mods: Mods::default(),
            pressed: false,
            repeat: false,
            unhandled: None,
            text: None,
            consumed_mods: Default::default(),
        });
    }
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "việt 你好日本");
    assert!(rt.state.ups.is_empty());

    // 4. Commit followed by substituted full-width punctuation ("," -> "，") in the same keyDown:
    // winit clears marked_text on commit, DirectCommit sees has_marked_text == false for "，",
    // and the forwarded KeyboardInput routes as Ime::Commit("，").
    ime_core(rt.core_mut(), None, Ime::Preedit("강".into(), Some((3, 3)), Vec::new()));
    rt.frame(0.0);
    dc.begin(key(Some(",")));
    dc.record_insert(1, true, "강");
    ime_core(rt.core_mut(), None, Ime::Preedit(String::new(), None, Vec::new()));
    ime_core(rt.core_mut(), None, Ime::Commit("강".into()));
    dc.record_insert(1, false, "，");
    let direct = dc.take(1).expect("post-commit substituted punctuation direct-commits");
    ime_core(rt.core_mut(), None, Ime::Commit(direct));
    dc.end();
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "việt 你好日本강，");
}

/// Structural seam guard for #2763: vendored winit's macOS `WinitView` must clear
/// `marked_text` immediately inside `insertText:replacementRange:`, delegate IME key-down
/// state transitions to `platform_impl::macos_ime::MacosIme`, and record both in
/// `vendor/winit.patch`.
#[test]
fn vendored_winit_macos_view_uses_macos_ime_and_clears_marked_text_on_commit() {
    let view_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit/src/platform_impl/macos/view.rs"
    ))
    .expect("read vendor/winit macOS view.rs");

    assert!(
        view_rs.contains("use crate::platform_impl::macos_ime::{ImeState, InsertTextAction, MacosIme, MouseDownAction};"),
        "WinitView must import MacosIme state machine",
    );
    let insert_body = view_rs
        .split("fn insert_text")
        .nth(1)
        .and_then(|s| s.split("fn do_command_by_selector").next())
        .expect("insert_text body");
    assert!(
        insert_body.contains("InsertTextAction::CommitMarked")
            && insert_body.contains("*self.ivars().marked_text.borrow_mut() = NSMutableAttributedString::new();"),
        "insert_text must clear marked_text immediately on CommitMarked: {insert_body}",
    );
    let cmd_body = view_rs
        .split("fn do_command_by_selector")
        .nth(1)
        .and_then(|s| s.split("fn key_down").next())
        .expect("do_command_by_selector body");
    assert!(
        cmd_body.contains("ime.do_command_by_selector(has_marked_text, command == sel!(noop:))"),
        "do_command_by_selector must delegate to MacosIme with noop guard: {cmd_body}",
    );
    let key_down_body = view_rs
        .split("fn key_down")
        .nth(1)
        .and_then(|s| s.split("fn key_up").next())
        .expect("key_down body");
    assert!(
        key_down_body.contains("MacosIme::begin_key_down")
            && key_down_body.contains("ime.finish_key_down(old_ime_state)"),
        "key_down must bracket interpretKeyEvents with begin_key_down / finish_key_down",
    );

    let patch = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit.patch"
    ))
    .expect("read vendor/winit.patch");
    assert!(
        patch.contains("diff --git a/src/platform_impl/macos_ime.rs b/src/platform_impl/macos_ime.rs")
            && patch.contains("InsertTextAction::CommitMarked"),
        "vendor/winit.patch must record the macOS IME commit + follow-up key fix",
    );
}

/// Structural seam guard for #3090: vendored winit's macOS `WinitView::keyDown:` must not
/// disable IME on an input-source change while marked text is active, and `vendor/winit.patch`
/// must record the guard.
#[test]
fn vendored_winit_macos_key_down_guards_input_source_change_while_marked_text_active() {
    let view_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit/src/platform_impl/macos/view.rs"
    ))
    .expect("read vendor/winit macOS view.rs");

    let key_down_body = view_rs
        .split("fn key_down")
        .nth(1)
        .and_then(|s| s.split("fn key_up").next())
        .expect("key_down body");
    let before_interpret = key_down_body
        .split("MacosIme::begin_key_down")
        .next()
        .expect("key_down before begin_key_down");

    assert!(
        before_interpret.contains("self.hasMarkedText()")
            && before_interpret.contains("ime.on_input_source_changed(has_marked_text)"),
        "key_down must guard input-source-change IME disabling with hasMarkedText(): {before_interpret}",
    );
    assert!(
        !before_interpret.contains("MacosIme::disable"),
        "key_down must not unconditionally disable IME before interpretKeyEvents: {before_interpret}",
    );

    let patch = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit.patch"
    ))
    .expect("read vendor/winit.patch");
    assert!(
        patch.contains("ime.on_input_source_changed(has_marked_text)")
            && patch.contains("pub(crate) fn on_input_source_changed(&mut self, has_marked_text: bool) -> bool"),
        "vendor/winit.patch must record the macOS input-source-change marked-text guard",
    );
}

#[test]
fn macos_emoji_picker_insert_reaches_focused_text_field_and_honors_replacement_range() {
    #[derive(Default)]
    struct Form {
        edit: TextEdit,
        secure: bool,
        ups: Vec<Key>,
    }
    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        let mut field = text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .key("f")
            .label("Field")
            .size(240.0, 40.0)
            .on_edit(|s: &mut Form| &mut s.edit)
            .on_key_up(|s: &mut Form, ev, _| { s.ups.push(ev.key.clone()); true });
        if s.secure {
            field = field.secure();
        }
        field
    }
    let mut edit = TextEdit::new("");
    edit.focused = true;
    let mut rt = Runtime::new(
        Form { edit, secure: false, ups: Vec::new() },
        view,
        (240.0, 40.0),
        Env::default(),
    );
    rt.frame(0.0);

    let mut dc = DirectCommit::new();

    // Emoji & Symbols picker calls insertText: outside keyDown: with no marked text:
    // DirectCommit ignores it (no leak into a later keypress) and winit delivers Ime::Commit.
    for emoji in ["👍", "👍🏽", "❤️", "👨‍👩‍👧"] {
        dc.record_insert(1, false, emoji);
        assert_eq!(dc.take(1), None);
        ime_core(rt.core_mut(), None, Ime::Commit(emoji.into()));
        rt.frame(0.0);
    }
    assert_eq!(rt.state.edit.text, "👍👍🏽❤️👨‍👩‍👧");

    // Plain typing right after picking emojis types once and delivers key_up normally.
    dc.begin(key(Some("a")));
    dc.record_insert(1, false, "a");
    assert_eq!(dc.take(1), None);
    for pressed in [true, false] {
        let (core, mut app) = rt.split_mut();
        keyboard_core(core, &mut app, KeyInput {
            physical: Some(PhysicalKeyCode::KeyA),
            logical: Some(KeyEvent { key: Key::Text("a".into()), mods: Mods::default() }),
            base: Some('a'),
            mods: Mods::default(),
            pressed,
            repeat: false,
            unhandled: None,
            text: pressed.then(|| "a".into()),
            consumed_mods: Default::default(),
        });
        if pressed { dc.end(); }
        rt.frame(0.0);
    }
    assert_eq!(rt.state.edit.text, "👍👍🏽❤️👨‍👩‍👧a");
    assert_eq!(rt.state.ups, [Key::Text("a".into())]);

    // An insertText: with a replacementRange replaces the target range instead of landing beside it.
    let replace_start = rt.state.edit.text.len() - 1;
    let replace_end = rt.state.edit.text.len();
    ime_core(rt.core_mut(), Some(replace_start..replace_end), Ime::Commit("🎉".into()));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "👍👍🏽❤️👨‍👩‍👧🎉");

    // Secure password fields still ignore IME commits even if an external insertText: arrives.
    rt.update(|s, _| { s.secure = true; });
    rt.frame(0.0);
    ime_core(rt.core_mut(), None, Ime::Commit("🔑".into()));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "👍👍🏽❤️👨‍👩‍👧🎉");
}

/// Structural seam guard for #3401: vendored winit's macOS `WinitView::insert_text` must
/// commit direct inserts outside `keyDown:` (`InsertTextAction::CommitDirect`), honor
/// `replacement_range` via `super::ime_text::REPLACEMENT`, and record both in
/// `vendor/winit.patch`.
#[test]
fn vendored_winit_macos_insert_text_commits_direct_and_honors_replacement_range() {
    let view_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit/src/platform_impl/macos/view.rs"
    ))
    .expect("read vendor/winit macOS view.rs");

    let insert_body = view_rs
        .split("fn insert_text")
        .nth(1)
        .and_then(|s| s.split("fn do_command_by_selector").next())
        .expect("insert_text body");
    assert!(
        insert_body.contains("InsertTextAction::CommitDirect")
            && insert_body.contains("replacement_range.location != NSNotFound as NSUInteger")
            && insert_body.contains("super::ime_text::REPLACEMENT.with_borrow_mut(|r| *r = Some(a..b))"),
        "insert_text must handle CommitDirect and replacement_range: {insert_body}",
    );

    let patch = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit.patch"
    ))
    .expect("read vendor/winit.patch");
    assert!(
        patch.contains("CommitDirect")
            && patch.contains("fn insert_text(&self, string: &AnyObject, replacement_range: NSRange)"),
        "vendor/winit.patch must record macOS external insertText: and replacement_range handling",
    );
}
