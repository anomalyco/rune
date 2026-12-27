//! Deterministic regression tests for `KeyEventBuilder` focus-blur and re-keydown clearing,
//! synthetic focus modifier ordering, AltGr effective-Control handling, and `ToUnicodeEx` dead-key
//! decoding with `wFlags = 0x4`.

use std::ffi::c_void;
use std::ptr;
use std::sync::Arc;

use rune_core::{FxBuildHasher, FxHashMap};
use rune_win32::Win32::Foundation::HWND;
use rune_win32::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayoutList, HKL, KLF_NOTELLSHELL, LoadKeyboardLayoutW, MAPVK_VK_TO_VSC_EX,
    MapVirtualKeyExW, ToUnicodeEx, UnloadKeyboardLayout, VK_A, VK_B, VK_BACK, VK_CAPITAL,
    VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_OEM_7, VK_RCONTROL,
    VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_SPACE,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    MSG, PM_REMOVE, PeekMessageW, PostMessageW, WM_CHAR, WM_KEYDOWN, WM_KEYFIRST, WM_KEYLAST,
    WM_KEYUP, WM_KILLFOCUS, WM_SYSCHAR,
};

use crate::event::ElementState;
use crate::keyboard::scancode::from_win32_scancode;
use crate::keyboard::{
    Key, KeyCode, KeyLocation, NamedKey, NativeKey, NativeKeyCode, PhysicalKey, SmolStr,
};

use super::layout::{
    Layout, LayoutCache, ToUnicodeResult, WindowsModifiers, cached_alt_graph, decode_dead_key,
    hkl_from_u64, layout_cache_held_by_current_thread, lock_layout_cache,
    preserves_dead_key_state, preserves_dead_key_state_for, vkey_to_non_char_key,
};
use super::super::encode_wide;
use super::super::hooks::{create_standalone_hwnd, destroy_standalone_hwnd};
use super::super::ignore;
use super::super::wndproc::ProcResult;
use super::{KeyEventBuilder, effective_ctrl};

fn layout_key_down(locale_id: u64, vkey: u16, fallback_sc: u8) -> (isize, PhysicalKey) {
    // SAFETY: queries extended scancode for `vkey` on the given layout.
    let mapped =
        unsafe { MapVirtualKeyExW(u32::from(vkey), MAPVK_VK_TO_VSC_EX, hkl_from_u64(locale_id)) };
    let sc = if mapped != 0 { mapped } else { u32::from(fallback_sc) };
    let extended = (sc & 0xE000) == 0xE000;
    (make_key_lparam((sc & 0xFF) as u8, extended, false), from_win32_scancode(sc))
}

fn synthetic_layout(hkl: u64, has_alt_graph: bool) -> Arc<Layout> {
    let key_a = match layout_key_down(hkl, VK_A, 0x1E).1 {
        PhysicalKey::Code(code) => code,
        PhysicalKey::Unidentified(_) => KeyCode::KeyA,
    };
    let mut plain = FxHashMap::default();
    plain.insert(key_a, Key::Character(SmolStr::new("a")));
    let mut ctrl_alt = FxHashMap::default();
    ctrl_alt.insert(key_a, Key::Character(SmolStr::new("x")));
    let mut keys = [const { FxHashMap::with_hasher(FxBuildHasher) }; 16];
    keys[usize::from(WindowsModifiers::empty().bits())] = plain;
    keys[usize::from((WindowsModifiers::CONTROL | WindowsModifiers::ALT).bits())] = ctrl_alt;
    Arc::new(Layout {
        hkl,
        numlock_on_keys: FxHashMap::default(),
        numlock_off_keys: FxHashMap::default(),
        keys,
        has_alt_graph,
    })
}

struct StandaloneHwnd(isize);

impl StandaloneHwnd {
    fn new() -> Self {
        let raw = create_standalone_hwnd(0, 0, [0, 0, 0, 0], true)
            .expect("standalone message-only test HWND creation failed");
        Self(raw)
    }

    fn raw(&self) -> HWND {
        ptr::with_exposed_provenance_mut::<c_void>(self.0 as usize)
    }

    fn drain_key_messages(&self) {
        let mut msg = MSG::default();
        // SAFETY: drains queued keyboard messages targeting this thread's test HWND.
        while unsafe { PeekMessageW(&mut msg, self.raw(), WM_KEYFIRST, WM_KEYLAST, PM_REMOVE) } != 0 {}
    }
}

impl Drop for StandaloneHwnd {
    fn drop(&mut self) {
        self.drain_key_messages();
        destroy_standalone_hwnd(self.0);
    }
}

#[test]
fn killfocus_and_subsequent_keydown_clear_stale_event_info() {
    let win = StandaloneHwnd::new();
    let hwnd = win.raw();
    let builder = KeyEventBuilder::default();
    let hkl = LayoutCache::current_layout().hkl;
    let (down_a, _) = layout_key_down(hkl, VK_A, 0x1E);
    let (down_b, phys_b) = layout_key_down(hkl, VK_B, 0x30);
    let mut result = ProcResult::DefWindowProc(0);

    let stash_pending_a = || {
        let mut res = ProcResult::DefWindowProc(0);
        // SAFETY: queues a scalar `WM_CHAR` on this thread's test HWND so `WM_KEYDOWN` peeks it.
        let posted = unsafe { PostMessageW(hwnd, WM_CHAR, 'a' as usize, down_a) };
        assert_ne!(posted, 0);
        let events =
            builder.process_message(hwnd, WM_KEYDOWN, usize::from(VK_A), down_a, false, &mut res);
        assert!(events.is_empty(), "WM_KEYDOWN followed by WM_CHAR should wait for WM_CHAR");
        win.drain_key_messages();
        assert!(builder.event_info.lock().unwrap_or_else(|e| e.into_inner()).is_some());
        assert_eq!(*builder.building.lock().unwrap_or_else(|e| e.into_inner()), Some(down_a));
    };

    // `WM_KEYDOWN` -> `WM_KILLFOCUS` -> bare `WM_CHAR` must never resurrect pre-blur `KeyA`.
    stash_pending_a();
    ignore(builder.process_message(hwnd, WM_KILLFOCUS, 0, 0, false, &mut result));
    assert!(builder.event_info.lock().unwrap_or_else(|e| e.into_inner()).is_none());
    assert!(builder.building.lock().unwrap_or_else(|e| e.into_inner()).is_none());

    let char_events =
        builder.process_message(hwnd, WM_CHAR, 'z' as usize, down_a, false, &mut result);
    assert_eq!(char_events.len(), 1);
    assert_eq!(
        char_events[0].event.physical_key,
        PhysicalKey::Unidentified(NativeKeyCode::Unidentified)
    );
    assert_eq!(char_events[0].event.logical_key, Key::Character(SmolStr::new("z")));
    assert_eq!(char_events[0].event.text.as_deref(), Some("z"));

    // `WM_KEYDOWN` -> `WM_KILLFOCUS` -> bare `WM_SYSCHAR` must be ignored.
    stash_pending_a();
    ignore(builder.process_message(hwnd, WM_KILLFOCUS, 0, 0, false, &mut result));
    let sys_events =
        builder.process_message(hwnd, WM_SYSCHAR, 'z' as usize, 1, false, &mut result);
    assert!(sys_events.is_empty());

    // A new `WM_KEYDOWN` clears any stale `event_info` before completing.
    stash_pending_a();
    let next_events =
        builder.process_message(hwnd, WM_KEYDOWN, usize::from(VK_B), down_b, false, &mut result);
    assert_eq!(next_events.len(), 1);
    assert_eq!(next_events[0].event.physical_key, phys_b);
    assert!(builder.event_info.lock().unwrap_or_else(|e| e.into_inner()).is_none());

    // Stale `event_info` is also cleared before `is_fake` can return early on `Ctrl` + `AltGr`.
    // Use synthetic `Layout`s so both `has_alt_graph = true` and `false` run unconditionally.
    let empty_kbd = [0u8; 256];
    let down_ralt: isize = 0x0138_0001;
    let down_lctrl: isize = 0x001D_0001;

    let altgr_layout = synthetic_layout(hkl, true);
    stash_pending_a();
    // SAFETY: queues a scalar extended `VK_RMENU` `WM_KEYDOWN` on this thread's test HWND.
    let posted = unsafe { PostMessageW(hwnd, WM_KEYDOWN, usize::from(VK_RMENU), down_ralt) };
    assert_ne!(posted, 0);
    let fake_events = builder.process_message_with(
        hwnd,
        WM_KEYDOWN,
        usize::from(VK_LCONTROL),
        down_lctrl,
        false,
        &mut result,
        || Arc::clone(&altgr_layout),
        || empty_kbd,
    );
    win.drain_key_messages();
    assert!(fake_events.is_empty(), "synthetic Ctrl before AltGr must be suppressed");
    assert!(builder.event_info.lock().unwrap_or_else(|e| e.into_inner()).is_none());

    let plain_layout = synthetic_layout(hkl, false);
    stash_pending_a();
    // SAFETY: queues a scalar extended `VK_RMENU` `WM_KEYDOWN` on this thread's test HWND.
    let posted = unsafe { PostMessageW(hwnd, WM_KEYDOWN, usize::from(VK_RMENU), down_ralt) };
    assert_ne!(posted, 0);
    let ctrl_events = builder.process_message_with(
        hwnd,
        WM_KEYDOWN,
        usize::from(VK_LCONTROL),
        down_lctrl,
        false,
        &mut result,
        || Arc::clone(&plain_layout),
        || empty_kbd,
    );
    win.drain_key_messages();
    assert_eq!(ctrl_events.len(), 1, "Ctrl before Right Alt must pass through without AltGr");
    assert_eq!(ctrl_events[0].event.physical_key, PhysicalKey::Code(KeyCode::ControlLeft));
    assert_eq!(ctrl_events[0].event.logical_key, Key::Named(NamedKey::Control));
    assert!(builder.event_info.lock().unwrap_or_else(|e| e.into_inner()).is_none());
}

#[test]
fn synthesize_kbd_state_orders_modifiers_and_deduplicates() {
    let layout = LayoutCache::current_layout();
    let hkl = hkl_from_u64(layout.hkl);
    // SAFETY: queries extended scancode for `VK_A` on the active layout.
    let a_sc = unsafe { MapVirtualKeyExW(u32::from(VK_A), MAPVK_VK_TO_VSC_EX, hkl) };
    assert_ne!(a_sc, 0);
    let key_a = from_win32_scancode(a_sc);

    let mut kbd = [0u8; 256];
    for vk in [
        VK_CAPITAL,
        VK_BACK,
        VK_A,
        VK_SHIFT,
        VK_CONTROL,
        VK_MENU,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_LMENU,
        VK_RMENU,
        VK_LWIN,
        VK_RWIN,
    ] {
        kbd[usize::from(vk)] = 0x80;
    }

    let released = KeyEventBuilder::synthesize_kbd_state(ElementState::Released, &kbd);
    assert!(released.iter().all(|e| e.is_synthetic && e.event.state == ElementState::Released));
    let released_keys: Vec<PhysicalKey> = released.iter().map(|e| e.event.physical_key).collect();
    assert_eq!(
        released_keys,
        [
            PhysicalKey::Code(KeyCode::CapsLock),
            PhysicalKey::Code(KeyCode::ControlLeft),
            PhysicalKey::Code(KeyCode::ShiftLeft),
            PhysicalKey::Code(KeyCode::AltLeft),
            PhysicalKey::Code(KeyCode::SuperLeft),
            PhysicalKey::Code(KeyCode::ControlRight),
            PhysicalKey::Code(KeyCode::ShiftRight),
            PhysicalKey::Code(KeyCode::AltRight),
            PhysicalKey::Code(KeyCode::SuperRight),
            PhysicalKey::Code(KeyCode::Backspace),
            key_a,
        ]
    );

    let mut result = ProcResult::DefWindowProc(0);
    let killfocus = KeyEventBuilder::default().process_message_with(
        ptr::null_mut(),
        WM_KILLFOCUS,
        0,
        0,
        false,
        &mut result,
        LayoutCache::current_layout,
        || kbd,
    );
    let killfocus_keys: Vec<PhysicalKey> = killfocus.iter().map(|e| e.event.physical_key).collect();
    assert_eq!(killfocus_keys, released_keys);

    let pressed = KeyEventBuilder::synthesize_kbd_state(ElementState::Pressed, &kbd);
    assert!(pressed.iter().all(|e| e.is_synthetic && e.event.state == ElementState::Pressed));
    let pressed_keys: Vec<PhysicalKey> = pressed.iter().map(|e| e.event.physical_key).collect();
    assert_eq!(
        pressed_keys,
        [
            PhysicalKey::Code(KeyCode::CapsLock),
            PhysicalKey::Code(KeyCode::Backspace),
            key_a,
            PhysicalKey::Code(KeyCode::ControlLeft),
            PhysicalKey::Code(KeyCode::ShiftLeft),
            PhysicalKey::Code(KeyCode::AltLeft),
            PhysicalKey::Code(KeyCode::SuperLeft),
            PhysicalKey::Code(KeyCode::ControlRight),
            PhysicalKey::Code(KeyCode::ShiftRight),
            PhysicalKey::Code(KeyCode::AltRight),
            PhysicalKey::Code(KeyCode::SuperRight),
        ]
    );

    // Toggled-only Caps Lock (bit 0 set, bit 7 clear) must not emit a synthetic key event.
    let mut toggled_only = [0u8; 256];
    toggled_only[usize::from(VK_CAPITAL)] = 0x01;
    assert!(KeyEventBuilder::synthesize_kbd_state(ElementState::Released, &toggled_only).is_empty());
}

#[test]
fn effective_ctrl_ignores_alt_graph_ctrl_alt_pair() {
    let none = WindowsModifiers::empty();
    let ctrl = WindowsModifiers::CONTROL;
    let alt = WindowsModifiers::ALT;
    let ctrl_alt = WindowsModifiers::CONTROL | WindowsModifiers::ALT;

    assert!(!effective_ctrl(none, false));
    assert!(!effective_ctrl(none, true));
    assert!(!effective_ctrl(alt, false));
    assert!(!effective_ctrl(alt, true));
    assert!(effective_ctrl(ctrl, false));
    assert!(effective_ctrl(ctrl, true));
    assert!(effective_ctrl(ctrl_alt, false));
    assert!(!effective_ctrl(ctrl_alt, true));

    // Exercise `ctrl_on` across `PartialKeyEventInfo` and `WM_CHAR` with synthetic `Layout`s.
    let win = StandaloneHwnd::new();
    let hwnd = win.raw();
    let hkl = LayoutCache::current_layout().hkl;
    let (down_a, _) = layout_key_down(hkl, VK_A, 0x1E);
    let mut ctrl_alt_kbd = [0u8; 256];
    ctrl_alt_kbd[usize::from(VK_LCONTROL)] = 0x80;
    ctrl_alt_kbd[usize::from(VK_RMENU)] = 0x80;

    for (has_alt_graph, expected) in [(true, "\u{20AC}"), (false, "x")] {
        let layout = synthetic_layout(hkl, has_alt_graph);
        let builder = KeyEventBuilder::default();
        let mut result = ProcResult::DefWindowProc(0);
        // SAFETY: queues a scalar `WM_CHAR` on this thread's test HWND so `WM_KEYDOWN` peeks it.
        let posted = unsafe { PostMessageW(hwnd, WM_CHAR, '\u{20AC}' as usize, down_a) };
        assert_ne!(posted, 0);
        let down_events = builder.process_message_with(
            hwnd,
            WM_KEYDOWN,
            usize::from(VK_A),
            down_a,
            false,
            &mut result,
            || Arc::clone(&layout),
            || ctrl_alt_kbd,
        );
        assert!(down_events.is_empty());
        win.drain_key_messages();
        let char_events = builder.process_message_with(
            hwnd,
            WM_CHAR,
            '\u{20AC}' as usize,
            down_a,
            false,
            &mut result,
            || Arc::clone(&layout),
            || ctrl_alt_kbd,
        );
        assert_eq!(char_events.len(), 1);
        assert_eq!(char_events[0].event.text.as_deref(), Some(expected));
        assert_eq!(char_events[0].event.logical_key, Key::Character(SmolStr::new(expected)));
    }
}

#[test]
fn decode_dead_key_and_live_to_unicode_preserve_state() {
    assert_eq!(decode_dead_key(&[u16::from(b'^'), 0], -1), ToUnicodeResult::Dead(Some('^')));
    assert_eq!(decode_dead_key(&[0xD83D, 0xDE00, 0], -2), ToUnicodeResult::Dead(Some('😀')));
    assert_eq!(decode_dead_key(&[0xD83D, 0xDE00], -1), ToUnicodeResult::Dead(None));
    assert_eq!(decode_dead_key(&[], -1), ToUnicodeResult::Dead(None));
    assert_eq!(decode_dead_key(&[0x00B4, 0], i32::MIN), ToUnicodeResult::Dead(Some('\u{00B4}')));
    assert!(preserves_dead_key_state_for(Some(14393), false));
    assert!(preserves_dead_key_state_for(Some(22621), false));
    assert!(!preserves_dead_key_state_for(Some(14393), true));
    assert!(!preserves_dead_key_state_for(Some(14392), false));
    assert!(!preserves_dead_key_state_for(None, false));

    if !preserves_dead_key_state() {
        return;
    }

    // Probe US-International (`00020409`) without activating it; skip cleanly if unavailable.
    // SAFETY: queries count of currently loaded keyboard layouts.
    let count = unsafe { GetKeyboardLayoutList(0, ptr::null_mut()) };
    let existing: Vec<HKL> = if count > 0 {
        let mut list = vec![ptr::null_mut(); count as usize];
        // SAFETY: `list` has `count` writable `HKL` slots.
        let filled = unsafe { GetKeyboardLayoutList(count, list.as_mut_ptr()) };
        list.truncate(filled.max(0) as usize);
        list
    } else {
        Vec::new()
    };
    let klid = encode_wide("00020409");
    // SAFETY: loads US-International without activating it or notifying the shell.
    let hkl = unsafe { LoadKeyboardLayoutW(klid.as_ptr(), KLF_NOTELLSHELL) };
    if hkl.is_null() {
        return;
    }
    let was_loaded = existing.contains(&hkl);

    struct LayoutGuard {
        hkl: HKL,
        unload: bool,
        sc_space: u32,
    }
    impl Drop for LayoutGuard {
        fn drop(&mut self) {
            let kbd = [0u8; 256];
            let mut buf = [0u16; 8];
            // SAFETY: clears any pending dead key on the test thread before returning.
            ignore(unsafe {
                ToUnicodeEx(
                    u32::from(VK_SPACE),
                    self.sc_space,
                    kbd.as_ptr(),
                    buf.as_mut_ptr(),
                    buf.len() as i32,
                    0,
                    self.hkl,
                )
            });
            if self.unload {
                // SAFETY: unloads the layout this test loaded and never activated.
                ignore(unsafe { UnloadKeyboardLayout(self.hkl) });
            }
        }
    }

    // SAFETY: queries extended scancodes on `hkl`.
    let (sc_quote, sc_a, sc_b, sc_space) = unsafe {
        (
            MapVirtualKeyExW(u32::from(VK_OEM_7), MAPVK_VK_TO_VSC_EX, hkl),
            MapVirtualKeyExW(u32::from(VK_A), MAPVK_VK_TO_VSC_EX, hkl),
            MapVirtualKeyExW(u32::from(VK_B), MAPVK_VK_TO_VSC_EX, hkl),
            MapVirtualKeyExW(u32::from(VK_SPACE), MAPVK_VK_TO_VSC_EX, hkl),
        )
    };
    let _guard = LayoutGuard { hkl, unload: !was_loaded, sc_space };
    if sc_quote == 0 || sc_a == 0 || sc_b == 0 || sc_space == 0 {
        return;
    }

    let kbd = [0u8; 256];
    let mut buf = [0u16; 8];
    // SAFETY: clears any pre-existing dead-key state on the calling thread.
    ignore(unsafe {
        ToUnicodeEx(u32::from(VK_SPACE), sc_space, kbd.as_ptr(), buf.as_mut_ptr(), 8, 0, hkl)
    });

    let probed = LayoutCache::to_unicode_string(&kbd, u32::from(VK_OEM_7), sc_quote, hkl);
    if !matches!(probed, ToUnicodeResult::Dead(Some(_))) {
        return;
    }

    // Probing with `wFlags = 0x4` must not arm a pending dead key on the calling thread.
    // SAFETY: translates `VK_A` into `buf` with clean keyboard state.
    let plain_len = unsafe {
        ToUnicodeEx(u32::from(VK_A), sc_a, kbd.as_ptr(), buf.as_mut_ptr(), 8, 0, hkl)
    };
    assert_eq!(plain_len, 1);
    assert_eq!(buf[0], u16::from(b'a'));

    // Probing another key with `wFlags = 0x4` must also preserve an already-pending dead key.
    // SAFETY: establishes baseline dead-key + `'a'` composition on `hkl`.
    let planted_base = unsafe {
        ToUnicodeEx(u32::from(VK_OEM_7), sc_quote, kbd.as_ptr(), buf.as_mut_ptr(), 8, 0, hkl)
    };
    if planted_base >= 0 {
        return;
    }
    // SAFETY: consumes the baseline dead key with `'a'`.
    let base_len = unsafe {
        ToUnicodeEx(u32::from(VK_A), sc_a, kbd.as_ptr(), buf.as_mut_ptr(), 8, 0, hkl)
    };
    if base_len <= 0 {
        return;
    }
    let expected = buf[..(base_len as usize).min(buf.len())].to_vec();
    if expected == [u16::from(b'a')] {
        return;
    }

    // SAFETY: plants a dead key on the calling thread.
    let planted = unsafe {
        ToUnicodeEx(u32::from(VK_OEM_7), sc_quote, kbd.as_ptr(), buf.as_mut_ptr(), 8, 0, hkl)
    };
    assert!(planted < 0);
    ignore(LayoutCache::to_unicode_string(&kbd, u32::from(VK_B), sc_b, hkl));
    // SAFETY: consumes the still-pending dead key with `'a'`.
    let after_len = unsafe {
        ToUnicodeEx(u32::from(VK_A), sc_a, kbd.as_ptr(), buf.as_mut_ptr(), 8, 0, hkl)
    };
    assert!(after_len > 0);
    assert_eq!(&buf[..(after_len as usize).min(buf.len())], expected.as_slice());
}

#[test]
fn prepare_layout_matches_full_vk_scan_and_avoids_overallocating() {
    let locale_id = LayoutCache::current_layout().hkl;
    let hkl = hkl_from_u64(locale_id);
    let mods_end = WindowsModifiers::FLAGS_END.bits();
    let layout = LayoutCache::prepare_layout(locale_id);

    let mut key_state = [0u8; 256];
    let mut expected_keys: [FxHashMap<KeyCode, Key>; 16] =
        [const { FxHashMap::with_hasher(FxBuildHasher) }; 16];
    let mut expected_has_alt_graph = false;

    for mod_bits in 0..mods_end {
        let mut keys_for_mod = FxHashMap::default();
        let mod_state = WindowsModifiers::from_bits_retain(mod_bits);
        mod_state.apply_to_kbd_state(&mut key_state);

        for vk in 0..256u32 {
            // SAFETY: queries extended scancode for `vk` on the active layout.
            let scancode = unsafe { MapVirtualKeyExW(vk, MAPVK_VK_TO_VSC_EX, hkl) };
            if scancode == 0 {
                continue;
            }
            let PhysicalKey::Code(key_code) = from_win32_scancode(scancode) else { continue };
            let vkey = vk as u16;
            let preliminary =
                vkey_to_non_char_key(vkey, NativeKey::Windows(vkey), locale_id, false);
            if !matches!(preliminary, Key::Unidentified(_)) {
                keys_for_mod.insert(key_code, preliminary);
                continue;
            }
            let key = match LayoutCache::to_unicode_string(&key_state, vk, scancode, hkl) {
                ToUnicodeResult::Str(s) => Key::Character(SmolStr::new(s)),
                ToUnicodeResult::Dead(ch) => Key::Dead(ch),
                ToUnicodeResult::None => {
                    if !mod_state.intersects(WindowsModifiers::ALT | WindowsModifiers::CONTROL)
                        && key_code == KeyCode::NumpadDivide
                    {
                        Key::Character(SmolStr::new("/"))
                    } else {
                        preliminary
                    }
                }
            };
            if !expected_has_alt_graph
                && mod_state == (WindowsModifiers::CONTROL | WindowsModifiers::ALT)
            {
                let simple = &expected_keys[usize::from(WindowsModifiers::empty().bits())];
                if let (Some(Key::Character(plain)), Key::Character(altgr)) =
                    (simple.get(&key_code), &key)
                {
                    expected_has_alt_graph = altgr != plain;
                }
            }
            keys_for_mod.insert(key_code, key);
        }
        expected_keys[usize::from(mod_bits)] = keys_for_mod;
    }

    if expected_has_alt_graph {
        for keys in &mut expected_keys {
            if let Some(key) = keys.get_mut(&KeyCode::AltRight) {
                *key = Key::Named(NamedKey::AltGraph);
            }
        }
    }

    assert_eq!(layout.has_alt_graph, expected_has_alt_graph);
    assert_eq!(layout.keys.len(), usize::from(mods_end));

    let mut total_capacity = 0usize;
    for mod_bits in 0..mods_end {
        let idx = usize::from(mod_bits);
        let actual = &layout.keys[idx];
        let expected = &expected_keys[idx];
        assert!(actual.len() <= actual.capacity());
        assert_eq!(actual, expected, "modifier map mismatch for bits 0x{mod_bits:02x}");
        total_capacity += actual.capacity();
    }

    let distinct = expected_keys[usize::from(WindowsModifiers::empty().bits())].len();
    if distinct <= 224 {
        assert!(
            total_capacity < usize::from(mods_end) * 448,
            "expected total capacity < {} for {distinct} distinct keys, got {total_capacity}",
            usize::from(mods_end) * 448,
        );
    }
}

fn make_key_lparam(scancode: u8, extended: bool, up: bool) -> isize {
    let mut bits: u32 = 1 | (u32::from(scancode) << 16);
    if extended {
        bits |= 1 << 24;
    }
    if up {
        bits |= (1 << 30) | (1 << 31);
    }
    bits as i32 as isize
}

fn with_probe_layout(klid: &str, f: impl FnOnce(u64, HKL)) {
    // SAFETY: queries count of currently loaded keyboard layouts.
    let count = unsafe { GetKeyboardLayoutList(0, ptr::null_mut()) };
    let existing: Vec<HKL> = if count > 0 {
        let mut list = vec![ptr::null_mut(); count as usize];
        // SAFETY: `list` has `count` writable `HKL` slots.
        let filled = unsafe { GetKeyboardLayoutList(count, list.as_mut_ptr()) };
        list.truncate(filled.max(0) as usize);
        list
    } else {
        Vec::new()
    };
    let wide = encode_wide(klid);
    // SAFETY: loads `klid` without activating it or notifying the shell.
    let hkl = unsafe { LoadKeyboardLayoutW(wide.as_ptr(), KLF_NOTELLSHELL) };
    if hkl.is_null() {
        return;
    }
    struct Guard(HKL, bool);
    impl Drop for Guard {
        fn drop(&mut self) {
            if self.1 {
                // SAFETY: unloads the layout this test loaded and never activated.
                ignore(unsafe { UnloadKeyboardLayout(self.0) });
            }
        }
    }
    let _guard = Guard(hkl, !existing.contains(&hkl));
    f(hkl as usize as u64, hkl);
}

#[test]
fn mismatched_alnum_scancode_falls_back_to_vk_and_preserves_valid_and_modifiers() {
    const VK_C: u16 = 0x43;
    const VK_V: u16 = 0x56;

    let win = StandaloneHwnd::new();
    let hwnd = win.raw();
    let mut ctrl_kbd = [0u8; 256];
    ctrl_kbd[usize::from(VK_CONTROL)] = 0x80;
    ctrl_kbd[usize::from(VK_LCONTROL)] = 0x80;

    let send = |layout: &Arc<Layout>, vkey: u16, sc: u8, ext: bool, up: bool, kbd: [u8; 256]| {
        win.drain_key_messages();
        let builder = KeyEventBuilder::default();
        let mut result = ProcResult::DefWindowProc(0);
        let msg = if up { WM_KEYUP } else { WM_KEYDOWN };
        let events = builder.process_message_with(
            hwnd,
            msg,
            usize::from(vkey),
            make_key_lparam(sc, ext, up),
            false,
            &mut result,
            || Arc::clone(layout),
            || kbd,
        );
        assert_eq!(events.len(), 1);
        events.into_iter().next().unwrap().event
    };

    // `VK_CONTROL` with extended Right Ctrl scancode `0xE01D` must stay `ControlRight` / `Right`.
    let current = LayoutCache::current_layout();
    for (up, state) in [(false, ElementState::Pressed), (true, ElementState::Released)] {
        let ev = send(&current, VK_CONTROL, 0x1D, true, up, [0u8; 256]);
        assert_eq!(ev.state, state);
        assert_eq!(ev.physical_key, PhysicalKey::Code(KeyCode::ControlRight));
        assert_eq!(ev.location, KeyLocation::Right);
        assert_eq!(ev.logical_key, Key::Named(NamedKey::Control));
    }

    let check_layout = |klid: &str, lang_id: u64, ch_c: &str, ch_v: &str| {
        with_probe_layout(klid, |locale_id, hkl| {
            // SAFETY: queries `VK_C` scancode on `hkl` to confirm the expected layout loaded.
            let sc_c = unsafe { MapVirtualKeyExW(u32::from(VK_C), MAPVK_VK_TO_VSC_EX, hkl) };
            if (locale_id & 0xFFFF) != lang_id || sc_c != 0x2E {
                return;
            }
            let layout = Arc::new(LayoutCache::prepare_layout(locale_id));
            // Mismatched Ctrl scancode (`0x1D` and extended `0xE01D`) on both keydown and keyup.
            for (vk, code, ch) in [(VK_C, KeyCode::KeyC, ch_c), (VK_V, KeyCode::KeyV, ch_v)] {
                for (sc, ext) in [(0x1D, false), (0x1D, true)] {
                    for (up, state) in
                        [(false, ElementState::Pressed), (true, ElementState::Released)]
                    {
                        let ev = send(&layout, vk, sc, ext, up, ctrl_kbd);
                        assert_eq!(ev.state, state);
                        assert_eq!(ev.physical_key, PhysicalKey::Code(code));
                        assert_eq!(ev.location, KeyLocation::Standard);
                        assert_eq!(ev.logical_key, Key::Character(SmolStr::new(ch)));
                    }
                }
            }
            // Valid `VK_C` scancode (`0x2E`) and zero scancode (`0x00`) continue to match `KeyC`.
            for sc in [0x2Eu8, 0x00u8] {
                let ev = send(&layout, VK_C, sc, false, false, ctrl_kbd);
                assert_eq!(ev.physical_key, PhysicalKey::Code(KeyCode::KeyC));
                assert_eq!(ev.location, KeyLocation::Standard);
                assert_eq!(ev.logical_key, Key::Character(SmolStr::new(ch_c)));
            }
        });
    };

    check_layout("00000409", 0x0409, "c", "v");
    check_layout("00000419", 0x0419, "\u{0441}", "\u{043C}");
}

#[test]
fn current_mods_uses_and_invalidates_thread_local_alt_graph_cache() {
    let layout = LayoutCache::current_layout();
    assert_eq!(cached_alt_graph(), Some((layout.hkl, layout.has_alt_graph)));

    ignore(LayoutCache::prepare_layout(layout.hkl));
    assert_eq!(cached_alt_graph(), None);

    ignore(LayoutCache::current_mods());
    assert_eq!(cached_alt_graph(), Some((layout.hkl, layout.has_alt_graph)));

    let key_a = match layout_key_down(layout.hkl, VK_A, 0x1E).1 {
        PhysicalKey::Code(code) => code,
        PhysicalKey::Unidentified(_) => KeyCode::KeyA,
    };
    let synth = synthetic_layout(layout.hkl, false);
    assert_eq!(
        synth.get_key(WindowsModifiers::empty(), false, VK_A, &PhysicalKey::Code(key_a)),
        Key::Character(SmolStr::new("a")),
    );
    assert_eq!(
        synth.get_key(WindowsModifiers::FLAGS_END, false, VK_A, &PhysicalKey::Code(key_a)),
        Key::Unidentified(NativeKey::Windows(VK_A)),
    );
}

#[test]
fn layout_cache_lock_tracking_is_per_thread_and_clears_on_drop_and_unwind() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::mpsc;
    use std::thread;

    assert!(!layout_cache_held_by_current_thread());

    // 1. Holding the lock on this thread sets the thread-local flag and catches re-entry /
    //    holding across Win32 layout calls, then clears cleanly on drop.
    {
        let _guard = lock_layout_cache();
        assert!(layout_cache_held_by_current_thread());
        assert!(catch_unwind(AssertUnwindSafe(|| {
            ignore(lock_layout_cache());
        }))
        .is_err());
        assert!(layout_cache_held_by_current_thread());
        assert!(catch_unwind(AssertUnwindSafe(|| {
            ignore(LayoutCache::prepare_layout(0));
        }))
        .is_err());
        assert!(layout_cache_held_by_current_thread());
    }
    assert!(!layout_cache_held_by_current_thread());

    // 2. Unwinding while holding the lock clears the thread-local flag and leaves the mutex
    //    recoverable for subsequent callers.
    assert!(catch_unwind(|| {
        let _guard = lock_layout_cache();
        assert!(layout_cache_held_by_current_thread());
        panic!("simulated panic while holding layout_cache");
    })
    .is_err());
    assert!(!layout_cache_held_by_current_thread());
    {
        let _guard = lock_layout_cache();
        assert!(layout_cache_held_by_current_thread());
    }
    assert!(!layout_cache_held_by_current_thread());

    // 3. Another thread holding `layout_cache` must never report held on the calling thread.
    let (locked_tx, locked_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let holder = thread::spawn(move || {
        let _guard = lock_layout_cache();
        assert!(layout_cache_held_by_current_thread());
        ignore(locked_tx.send(()));
        ignore(release_rx.recv());
    });
    locked_rx.recv().expect("holder thread acquired layout_cache");
    assert!(
        !layout_cache_held_by_current_thread(),
        "sibling thread holding layout_cache must not report held on this thread"
    );
    ignore(release_tx.send(()));
    holder.join().expect("holder thread panicked");
    assert!(!layout_cache_held_by_current_thread());
}
