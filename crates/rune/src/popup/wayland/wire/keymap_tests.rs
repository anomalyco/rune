//! Deterministic unit tests for Wayland `xdg_popup` `SeatKeymap`: post-transition dual-modifier
//! tracking, `wl_keyboard.enter.keys` seeding, authoritative `wl_keyboard.modifiers`
//! reconciliation, XKB dead-key compose, and immediate dead-key `Escape` cancellation.

use super::*;

const KEY_ESC: u32 = 1;
const KEY_BKSP: u32 = 14;
const KEY_Q: u32 = 16;
const KEY_LEFTBRACE: u32 = 26;
const KEY_LEFTCTRL: u32 = 29;
const KEY_A: u32 = 30;
const KEY_LEFTSHIFT: u32 = 42;
const KEY_C: u32 = 46;
const KEY_RIGHTSHIFT: u32 = 54;
const KEY_LEFTALT: u32 = 56;
const KEY_CAPSLOCK: u32 = 58;
const KEY_RIGHTALT: u32 = 100;
const KEY_LEFTMETA: u32 = 125;
const KEY_HYPER: u32 = 199;

const TEST_KEYMAP: &str = r#"xkb_keymap {
    xkb_keycodes "popup_test" {
        minimum = 8;
        maximum = 255;
        <ESC>  = 9;
        <BKSP> = 22;
        <AD01> = 24;
        <AD11> = 34;
        <LCTL> = 37;
        <AC01> = 38;
        <LFSH> = 50;
        <AB03> = 54;
        <RTSH> = 62;
        <LALT> = 64;
        <CAPS> = 66;
        <RALT> = 108;
        <LWIN> = 133;
        <HYPR> = 207;
    };
    xkb_types "popup_test" {
        virtual_modifiers Alt, Super, Hyper, LevelThree;
        type "ONE_LEVEL" {
            modifiers = none;
            level_name[Level1] = "Any";
        };
        type "TWO_LEVEL" {
            modifiers = Shift;
            map[Shift] = Level2;
            level_name[Level1] = "Base";
            level_name[Level2] = "Shift";
        };
    };
    xkb_compat "popup_test" {
        virtual_modifiers Alt, Super, Hyper, LevelThree;
        interpret Alt_L+AnyOf(all) { virtualModifier = Alt; action = SetMods(modifiers=modMapMods); };
        interpret Super_L+AnyOf(all) { virtualModifier = Super; action = SetMods(modifiers=modMapMods); };
        interpret Hyper_L+AnyOf(all) { virtualModifier = Hyper; action = SetMods(modifiers=modMapMods); };
        interpret ISO_Level3_Shift+AnyOf(all) { virtualModifier = LevelThree; action = SetMods(modifiers=modMapMods); };
    };
    xkb_symbols "popup_test" {
        key <ESC>  { [ Escape ] };
        key <BKSP> { [ BackSpace ] };
        key <AD01> { type = "TWO_LEVEL", [ q, Q ] };
        key <AD11> { type = "TWO_LEVEL", [ dead_acute, dead_grave ] };
        key <LCTL> { [ Control_L ] };
        key <AC01> { type = "TWO_LEVEL", [ a, A ] };
        key <LFSH> { [ Shift_L ] };
        key <AB03> { type = "TWO_LEVEL", [ c, C ] };
        key <RTSH> { [ Shift_R ] };
        key <LALT> { type = "TWO_LEVEL", [ Alt_L, Meta_L ] };
        key <CAPS> { [ Control_R ] };
        key <RALT> { [ ISO_Level3_Shift ] };
        key <LWIN> { [ Super_L ] };
        key <HYPR> { [ Hyper_L ] };
        modifier_map Shift { <LFSH>, <RTSH> };
        modifier_map Control { <LCTL>, <CAPS> };
        modifier_map Mod1 { <LALT> };
        modifier_map Mod3 { <HYPR> };
        modifier_map Mod4 { <LWIN> };
        modifier_map Mod5 { <RALT> };
    };
};"#;

const TEST_COMPOSE: &str = concat!(
    "<dead_acute> <a> : \"á\" aacute\n",
    "<dead_acute> <A> : \"Á\" Aacute\n",
    "<dead_acute> <dead_acute> : \"´\" acute\n",
);

fn encode_keys(keys: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(keys.len() * 4);
    for &k in keys {
        out.extend_from_slice(&k.to_ne_bytes());
    }
    out
}

#[test]
fn fallback_modifier_keys_apply_post_transition_and_track_dual_sides() {
    let mut km = SeatKeymap::default();
    assert!(!km.has_mod_state());

    // Pressing ShiftLeft updates `mods.shift` immediately before `wl_keyboard.modifiers`.
    let down_l = km.translate_key(KEY_LEFTSHIFT, true, false);
    assert!(km.has_mod_state());
    assert!(down_l.mods.shift);
    assert!(km.current_mods().0.shift);

    // Authoritative `modifiers` supersedes pending prediction while retaining held side bits.
    km.apply_modifiers(1 << 0, 0, 0, 0);
    assert!(km.current_mods().0.shift);

    // Pressing ShiftRight then releasing ShiftLeft keeps `shift` active until ShiftRight releases.
    let down_r = km.translate_key(KEY_RIGHTSHIFT, true, false);
    assert!(down_r.mods.shift);
    km.apply_modifiers(1 << 0, 0, 0, 0);

    let up_l = km.translate_key(KEY_LEFTSHIFT, false, false);
    assert!(up_l.mods.shift, "ShiftRight is still held");
    let up_r = km.translate_key(KEY_RIGHTSHIFT, false, false);
    assert!(!up_r.mods.shift, "last Shift release clears immediately");

    // Reconciling against an authoritative zero clears missed releases for both sides.
    let _ = km.translate_key(KEY_LEFTSHIFT, true, false);
    let _ = km.translate_key(KEY_RIGHTSHIFT, true, false);
    km.apply_modifiers(0, 0, 0, 0);
    let _ = km.translate_key(KEY_LEFTSHIFT, true, false);
    let after_reconcile = km.translate_key(KEY_LEFTSHIFT, false, false);
    assert!(!after_reconcile.mods.shift);

    // Auto-repeat on a modifier key does not synthesize a transition after an authoritative clear.
    km.apply_modifiers(0, 0, 0, 0);
    let repeat_shift = km.translate_key(KEY_LEFTSHIFT, true, true);
    assert!(!repeat_shift.mods.shift);

    // Control updates both `ctrl` and `cmd` on Linux while preserving CapsLock and NumLock bits.
    let locks = (1 << 1) | (1 << 4);
    km.apply_modifiers(0, 0, locks, 0);
    let ctrl_down = km.translate_key(KEY_LEFTCTRL, true, false);
    assert!(ctrl_down.mods.ctrl && ctrl_down.mods.cmd);
    assert!(ctrl_down.modifier_state.caps_lock() && ctrl_down.modifier_state.num_lock());
    let ctrl_up = km.translate_key(KEY_LEFTCTRL, false, false);
    assert!(!ctrl_up.mods.ctrl && !ctrl_up.mods.cmd);
    assert!(ctrl_up.modifier_state.caps_lock() && ctrl_up.modifier_state.num_lock());

    // Alt and Super follow the same post-transition behavior.
    assert!(km.translate_key(KEY_LEFTALT, true, false).mods.alt);
    assert!(!km.translate_key(KEY_LEFTALT, false, false).mods.alt);
    assert!(km.translate_key(KEY_LEFTMETA, true, false).mods.logo);
    assert!(!km.translate_key(KEY_LEFTMETA, false, false).mods.logo);
}

#[test]
fn entered_keys_seed_modifiers_and_clear_pending_preserves_authoritative_mask() {
    let mut km = SeatKeymap::default();
    km.note_entered_keys(&encode_keys(&[KEY_LEFTSHIFT, KEY_RIGHTSHIFT]));
    assert!(km.has_mod_state());
    assert!(km.current_mods().0.shift);

    // Both sides were seeded, so releasing ShiftLeft alone keeps Shift held.
    assert!(km.translate_key(KEY_LEFTSHIFT, false, false).mods.shift);
    assert!(!km.translate_key(KEY_RIGHTSHIFT, false, false).mods.shift);

    // Clearing pending modifiers drops unconfirmed transitions when leaving to `Outside`.
    let mut unconfirmed = SeatKeymap::default();
    let _ = unconfirmed.translate_key(KEY_LEFTSHIFT, true, false);
    assert!(unconfirmed.has_mod_state());
    unconfirmed.clear_pending_modifiers();
    assert!(!unconfirmed.has_mod_state());
    assert_eq!(unconfirmed.current_mods().0, Mods::default());

    // Authoritative `mod_state` survives `clear_pending_modifiers`.
    km.apply_modifiers(1 << 0, 0, 0, 0);
    let _ = km.translate_key(KEY_LEFTCTRL, true, false);
    assert!(km.current_mods().0.shift && km.current_mods().0.ctrl);
    km.clear_pending_modifiers();
    assert!(km.has_mod_state());
    assert!(km.current_mods().0.shift && !km.current_mods().0.ctrl);
}

#[test]
fn entered_keys_empty_clears_stale_depressed_modifiers_and_preserves_locks() {
    let mut fresh = SeatKeymap::default();
    fresh.note_entered_keys(&[]);
    assert!(!fresh.has_mod_state());

    // Fallback path: empty enter clears stale depressed Shift/Ctrl/Alt/Super while preserving
    // latched Ctrl and locked CapsLock/NumLock.
    let mut km = SeatKeymap::default();
    let all_depressed = (1 << 0) | (1 << 2) | (1 << 3) | (1 << 6);
    let locks = (1 << 1) | (1 << 4);
    km.apply_modifiers(all_depressed, 1 << 2, locks, 0);
    km.note_entered_keys(&[]);
    let (mods, ext) = km.current_mods();
    assert!(!mods.shift && mods.ctrl && mods.cmd && !mods.alt && !mods.logo);
    assert!(ext.caps_lock() && ext.num_lock());

    // Empty enter clears stale depressed Shift alone while keeping CapsLock and NumLock.
    km.apply_modifiers(1 << 0, 0, locks, 0);
    km.note_entered_keys(&[]);
    let (mods, ext) = km.current_mods();
    assert!(!mods.shift && !mods.ctrl && ext.caps_lock() && ext.num_lock());

    // Empty enter also clears unconfirmed pending Shift before any `wl_keyboard.modifiers`.
    let mut pending = SeatKeymap::default();
    let _ = pending.translate_key(KEY_LEFTSHIFT, true, false);
    assert!(pending.current_mods().0.shift);
    pending.note_entered_keys(&[]);
    assert!(!pending.current_mods().0.shift);

    // Replacing a dual-Shift enter with only Ctrl clears both Shift sides and `held_mod_sides`.
    km.note_entered_keys(&encode_keys(&[KEY_LEFTSHIFT, KEY_RIGHTSHIFT]));
    km.note_entered_keys(&encode_keys(&[KEY_LEFTCTRL]));
    assert!(!km.current_mods().0.shift && km.current_mods().0.ctrl);
    let _ = km.translate_key(KEY_LEFTSHIFT, true, false);
    assert!(!km.translate_key(KEY_LEFTSHIFT, false, false).mods.shift);

    // XKB path: clears depressed modifiers, preserves latched and locked bits, and seeds remapped keys.
    let Some(mut xkb_km) = SeatKeymap::from_in_memory_for_test(TEST_KEYMAP, None) else {
        return;
    };
    xkb_km.apply_modifiers((1 << 0) | (1 << 2), 0, locks, 0);
    xkb_km.note_entered_keys(&[]);
    let (mods, ext) = xkb_km.current_mods();
    assert!(!mods.shift && !mods.ctrl && ext.caps_lock() && ext.num_lock());

    xkb_km.apply_modifiers(1 << 0, 1 << 0, 1 << 1, 0);
    xkb_km.note_entered_keys(&[]);
    let (mods, ext) = xkb_km.current_mods();
    assert!(mods.shift && ext.caps_lock());

    xkb_km.apply_modifiers(1 << 0, 0, 1 << 1, 0);
    xkb_km.note_entered_keys(&encode_keys(&[KEY_CAPSLOCK]));
    let (mods, ext) = xkb_km.current_mods();
    assert!(!mods.shift && mods.ctrl && mods.cmd && ext.caps_lock());
}

#[test]
fn entered_keys_syncs_xkb_depressed_mask_for_translation() {
    let Some(mut km) = SeatKeymap::from_in_memory_for_test(TEST_KEYMAP, None) else {
        return;
    };
    // With Caps Lock off, empty enter clears XKB's depressed Shift immediately so `a` stays `a`
    // while Num Lock remains preserved.
    km.apply_modifiers(1 << 0, 0, 1 << 4, 0);
    assert_eq!(km.translate_key(KEY_A, true, false).text.as_deref(), Some("A"));
    km.note_entered_keys(&[]);
    let plain = km.translate_key(KEY_A, true, false);
    assert_eq!(plain.text.as_deref(), Some("a"));
    assert_eq!(plain.logical, Some(KeyEvent::from(Key::Text("a".into()))));
    assert!(
        !plain.mods.shift && !plain.modifier_state.caps_lock() && plain.modifier_state.num_lock()
    );

    // Locked Caps Lock (and Num Lock) stay preserved while depressed Shift clears; unconsumed
    // Caps Lock still capitalizes `a` on XKB `TWO_LEVEL`.
    km.apply_modifiers(1 << 0, 0, (1 << 1) | (1 << 4), 0);
    km.note_entered_keys(&[]);
    let locked = km.translate_key(KEY_A, true, false);
    assert_eq!(locked.text.as_deref(), Some("A"));
    assert!(
        !locked.mods.shift && locked.modifier_state.caps_lock() && locked.modifier_state.num_lock()
    );

    // Latched Shift alone (no Caps Lock) remains active for translation across an empty enter.
    km.apply_modifiers(1 << 0, 1 << 0, 0, 0);
    km.note_entered_keys(&[]);
    assert_eq!(km.translate_key(KEY_A, true, false).text.as_deref(), Some("A"));

    // Entered Shift updates XKB's depressed mask before `wl_keyboard.modifiers`; clearing pending
    // restores the authoritative mask (and clears unconfirmed Shift when none was ever received).
    km.apply_modifiers(0, 0, 0, 0);
    km.note_entered_keys(&encode_keys(&[KEY_LEFTSHIFT]));
    assert_eq!(km.translate_key(KEY_A, true, false).text.as_deref(), Some("A"));
    km.clear_pending_modifiers();
    assert_eq!(km.translate_key(KEY_A, true, false).text.as_deref(), Some("a"));

    let Some(mut fresh) = SeatKeymap::from_in_memory_for_test(TEST_KEYMAP, None) else {
        return;
    };
    fresh.note_entered_keys(&encode_keys(&[KEY_LEFTSHIFT]));
    fresh.clear_pending_modifiers();
    assert!(!fresh.has_mod_state() && !fresh.current_mods().0.shift);
    assert_eq!(fresh.translate_key(KEY_A, true, false).text.as_deref(), Some("a"));
}

#[test]
fn xkb_remapped_and_extended_modifiers_resolve_before_modifiers_event() {
    let Some(mut km) = SeatKeymap::from_in_memory_for_test(TEST_KEYMAP, Some(TEST_COMPOSE)) else {
        return;
    };

    // Remapped CapsLock -> Control_R updates `ctrl`+`cmd` and pairs with Control_L.
    let caps_ctrl = km.translate_key(KEY_CAPSLOCK, true, false);
    assert_eq!(caps_ctrl.physical, Some(PhysicalKeyCode::CapsLock));
    assert!(caps_ctrl.mods.ctrl && caps_ctrl.mods.cmd);
    assert!(!caps_ctrl.modifier_state.caps_lock());

    let lctrl = km.translate_key(KEY_LEFTCTRL, true, false);
    assert!(lctrl.mods.ctrl && lctrl.mods.cmd);
    km.apply_modifiers(1 << 2, 0, 0, 0);
    assert!(km.translate_key(KEY_LEFTCTRL, false, false).mods.ctrl);
    assert!(!km.translate_key(KEY_CAPSLOCK, false, false).mods.ctrl);
    km.apply_modifiers(0, 0, 0, 0);

    // `AltRight` mapped to `ISO_Level3_Shift` sets `alt_graph` without setting `alt`.
    let altgr = km.translate_key(KEY_RIGHTALT, true, false);
    assert_eq!(altgr.logical_modifier, Some(Modifier::AltGraph));
    assert!(altgr.modifier_state.alt_graph() && !altgr.mods.alt);
    let altgr_up = km.translate_key(KEY_RIGHTALT, false, false);
    assert!(!altgr_up.modifier_state.alt_graph());

    // `Shift + Alt_L` resolves `Meta_L` with level-0 `Alt_L` and toggles `alt`, not `xkb_meta`.
    km.apply_modifiers(1 << 0, 0, 0, 0);
    let shift_alt = km.translate_key(KEY_LEFTALT, true, false);
    assert!(shift_alt.mods.alt && !shift_alt.modifier_state.xkb_meta());
    let shift_alt_up = km.translate_key(KEY_LEFTALT, false, false);
    assert!(!shift_alt_up.mods.alt && !shift_alt_up.modifier_state.xkb_meta());
    km.apply_modifiers(0, 0, 0, 0);

    // Distinct virtual `Hyper` on `Mod3` toggles `hyper` without setting `logo`.
    let hyper = km.translate_key(KEY_HYPER, true, false);
    assert_eq!(hyper.logical_modifier, Some(Modifier::HyperLeft));
    assert!(hyper.modifier_state.hyper() && !hyper.mods.logo);
    assert!(
        !km.translate_key(KEY_HYPER, false, false)
            .modifier_state
            .hyper()
    );
}

#[test]
fn xkb_dead_key_escape_cancels_compose_and_dismisses_immediately() {
    let Some(mut km) = SeatKeymap::from_in_memory_for_test(TEST_KEYMAP, Some(TEST_COMPOSE)) else {
        return;
    };

    // Standalone Escape delivers `Key::Escape` immediately.
    let plain_esc = km.translate_key(KEY_ESC, true, false);
    assert_eq!(plain_esc.logical, Some(KeyEvent::from(Key::Escape)));
    assert_eq!(plain_esc.text.as_deref(), Some("\x1b"));
    let _ = km.translate_key(KEY_ESC, false, false);

    // Dead key starts compose with no logical output or text.
    let dead = km.translate_key(KEY_LEFTBRACE, true, false);
    assert_eq!(dead.logical, None);
    assert_eq!(dead.text, None);
    let _ = km.translate_key(KEY_LEFTBRACE, false, false);

    // First Escape cancels compose AND emits `Key::Escape` (matching normal Escape) so the popup
    // dismisses on the first press; compose state is cleared immediately for subsequent keys.
    let cancel_esc = km.translate_key(KEY_ESC, true, false);
    assert_eq!(cancel_esc.physical, Some(PhysicalKeyCode::Escape));
    assert_eq!(cancel_esc.logical, Some(KeyEvent::from(Key::Escape)));
    assert_eq!(cancel_esc.text.as_deref(), Some("\x1b"));

    let plain_a = km.translate_key(KEY_A, true, false);
    assert_eq!(plain_a.logical, Some(KeyEvent::from(Key::Text("a".into()))));
    assert_eq!(plain_a.text.as_deref(), Some("a"));

    // Repeat and release after a cancelling Escape also pass through normally.
    assert_eq!(km.translate_key(KEY_LEFTBRACE, true, false).logical, None);
    let esc_down = km.translate_key(KEY_ESC, true, false);
    assert_eq!(esc_down.logical, Some(KeyEvent::from(Key::Escape)));
    assert_eq!(esc_down.text.as_deref(), Some("\x1b"));
    let esc_repeat = km.translate_key(KEY_ESC, true, true);
    assert_eq!(esc_repeat.logical, Some(KeyEvent::from(Key::Escape)));
    assert_eq!(esc_repeat.text.as_deref(), Some("\x1b"));
    let esc_up = km.translate_key(KEY_ESC, false, false);
    assert_eq!(esc_up.logical, Some(KeyEvent::from(Key::Escape)));
    assert_eq!(esc_up.text, None);
    assert_eq!(
        km.translate_key(KEY_A, true, false).text.as_deref(),
        Some("a")
    );
}

#[test]
fn xkb_compose_outputs_cancels_fallback_chords_and_reset() {
    let Some(mut km) = SeatKeymap::from_in_memory_for_test(TEST_KEYMAP, Some(TEST_COMPOSE)) else {
        return;
    };

    // Valid composition: dead_acute + a -> "á", followed by plain "a".
    assert_eq!(km.translate_key(KEY_LEFTBRACE, true, false).logical, None);
    let a_acute = km.translate_key(KEY_A, true, false);
    assert_eq!(a_acute.text.as_deref(), Some("á"));
    assert_eq!(a_acute.logical, Some(KeyEvent::from(Key::Text("á".into()))));
    assert_eq!(
        km.translate_key(KEY_A, true, false).text.as_deref(),
        Some("a")
    );

    // Modifier between dead key and letter preserves compose: dead_acute + Shift + A -> "Á".
    assert_eq!(km.translate_key(KEY_LEFTBRACE, true, false).logical, None);
    assert!(km.translate_key(KEY_LEFTSHIFT, true, false).mods.shift);
    km.apply_modifiers(1 << 0, 0, 0, 0);
    let cap_a_acute = km.translate_key(KEY_A, true, false);
    assert_eq!(cap_a_acute.text.as_deref(), Some("Á"));
    assert!(cap_a_acute.mods.shift);
    let _ = km.translate_key(KEY_LEFTSHIFT, false, false);
    km.apply_modifiers(0, 0, 0, 0);

    // Non-Escape invalid follow-up cancels compose and falls back to its own key/text.
    assert_eq!(km.translate_key(KEY_LEFTBRACE, true, false).logical, None);
    assert_eq!(
        km.translate_key(KEY_Q, true, false).text.as_deref(),
        Some("q")
    );
    assert_eq!(
        km.translate_key(KEY_A, true, false).text.as_deref(),
        Some("a")
    );

    assert_eq!(km.translate_key(KEY_LEFTBRACE, true, false).logical, None);
    assert_eq!(
        km.translate_key(KEY_BKSP, true, false).logical,
        Some(KeyEvent::from(Key::Backspace))
    );

    // Tapping Control alone does not cancel an active dead key.
    assert_eq!(km.translate_key(KEY_LEFTBRACE, true, false).logical, None);
    assert!(km.translate_key(KEY_LEFTCTRL, true, false).mods.ctrl);
    assert!(!km.translate_key(KEY_LEFTCTRL, false, false).mods.ctrl);
    assert_eq!(
        km.translate_key(KEY_A, true, false).text.as_deref(),
        Some("á")
    );

    // Command chord (`Ctrl+c`) resets and bypasses compose even before `wl_keyboard.modifiers`.
    assert_eq!(km.translate_key(KEY_LEFTBRACE, true, false).logical, None);
    assert!(km.translate_key(KEY_LEFTCTRL, true, false).mods.ctrl);
    let ctrl_c = km.translate_key(KEY_C, true, false);
    assert_eq!(
        ctrl_c.logical.as_ref().map(|e| &e.key),
        Some(&Key::Command('c'))
    );
    let _ = km.translate_key(KEY_LEFTCTRL, false, false);
    assert_eq!(
        km.translate_key(KEY_ESC, true, false).logical,
        Some(KeyEvent::from(Key::Escape))
    );

    // Explicit `reset_compose` (focus change / pointer press) clears pending dead key.
    assert_eq!(km.translate_key(KEY_LEFTBRACE, true, false).logical, None);
    km.reset_compose();
    assert_eq!(
        km.translate_key(KEY_A, true, false).text.as_deref(),
        Some("a")
    );
    assert_eq!(
        km.translate_key(KEY_ESC, true, false).logical,
        Some(KeyEvent::from(Key::Escape))
    );

    // When no compose table is available, Escape passes through without getting swallowed.
    let Some(mut no_compose) = SeatKeymap::from_in_memory_for_test(TEST_KEYMAP, None) else {
        return;
    };
    let _ = no_compose.translate_key(KEY_LEFTBRACE, true, false);
    assert_eq!(
        no_compose.translate_key(KEY_ESC, true, false).logical,
        Some(KeyEvent::from(Key::Escape))
    );
}
