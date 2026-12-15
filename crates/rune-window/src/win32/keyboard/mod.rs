//! Win32 keyboard message assembler (`WM_KEYDOWN`/`WM_CHAR`/`WM_KEYUP`/`WM_SETFOCUS`/`WM_KILLFOCUS`).

pub(crate) mod layout;
pub(crate) mod surrogate;

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard};
use rune_core::time::now;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, GetKeyboardState, HKL, MAPVK_VK_TO_VSC_EX, MAPVK_VSC_TO_VK_EX,
    MapVirtualKeyExW, VIRTUAL_KEY, VK_ABNT_C2, VK_ADD, VK_CAPITAL, VK_CLEAR, VK_CONTROL,
    VK_DECIMAL, VK_DELETE, VK_DIVIDE, VK_DOWN, VK_END, VK_HOME, VK_INSERT, VK_LCONTROL, VK_LEFT,
    VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_MULTIPLY, VK_NEXT, VK_NUMLOCK, VK_NUMPAD0,
    VK_NUMPAD1, VK_NUMPAD2, VK_NUMPAD3, VK_NUMPAD4, VK_NUMPAD5, VK_NUMPAD6, VK_NUMPAD7, VK_NUMPAD8,
    VK_NUMPAD9, VK_PACKET, VK_PRIOR, VK_RCONTROL, VK_RETURN, VK_RIGHT, VK_RMENU, VK_RSHIFT,
    VK_RWIN, VK_SCROLL, VK_SHIFT, VK_SUBTRACT, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    MSG, PM_NOREMOVE, PeekMessageW, WM_CHAR, WM_DEADCHAR, WM_KEYDOWN, WM_KEYFIRST, WM_KEYLAST,
    WM_KEYUP, WM_KILLFOCUS, WM_SETFOCUS, WM_SYSCHAR, WM_SYSDEADCHAR, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::event::{ElementState, KeyEvent};
use crate::keyboard::scancode::from_win32_scancode;
use crate::keyboard::{Key, KeyCode, KeyLocation, NamedKey, NativeKey, NativeKeyCode, PhysicalKey, SmolStr};

use self::layout::{Layout, LayoutCache, WindowsModifiers, hkl_from_u64, layout_cache};
use self::surrogate::{
    SurrogateAssembler, TranslatedRing, append_wparam_utf16, keyed_char_is_text,
    standalone_char_event,
};
use super::wndproc::ProcResult;

pub(crate) use self::layout::warm_layout as warm_keyboard_layout;

/// Assembled keyboard event paired with its synthetic focus-sync flag.
pub(crate) struct MessageAsKeyEvent {
    pub(crate) event: KeyEvent,
    pub(crate) is_synthetic: bool,
}

/// Stateful per-window assembler turning Win32 key/char message sequences into [`KeyEvent`]s.
#[derive(Default)]
pub(crate) struct KeyEventBuilder {
    event_info: Mutex<Option<PartialKeyEventInfo>>,
    surrogates: Mutex<SurrogateAssembler>,
    translated: Mutex<TranslatedRing>,
    building: Mutex<Option<isize>>,
    pending: PendingEventQueue<MessageAsKeyEvent>,
}

impl KeyEventBuilder {
    /// Processes a single window message and returns any completed [`MessageAsKeyEvent`]s in order.
    pub(crate) fn process_message(
        &self,
        hwnd: HWND,
        msg_kind: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        ime_composing: bool,
        result: &mut ProcResult,
    ) -> Vec<MessageAsKeyEvent> {
        enum MatchResult {
            Nothing,
            TokenToRemove(PendingMessageToken),
            MessagesToDispatch(Vec<MessageAsKeyEvent>),
        }

        let match_res = match msg_kind {
            WM_SETFOCUS => {
                let kbd_state = get_async_kbd_state();
                let events = Self::synthesize_kbd_state(ElementState::Pressed, &kbd_state);
                MatchResult::MessagesToDispatch(self.pending.complete_multi(events))
            }
            WM_KILLFOCUS => {
                self.surrogates.lock().unwrap_or_else(|e| e.into_inner()).clear();
                self.translated.lock().unwrap_or_else(|e| e.into_inner()).clear();
                let kbd_state = get_kbd_state();
                let events = Self::synthesize_kbd_state(ElementState::Released, &kbd_state);
                MatchResult::MessagesToDispatch(self.pending.complete_multi(events))
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vkey = VIRTUAL_KEY(wparam.0 as u16);
                if vkey != VK_PACKET {
                    self.surrogates.lock().unwrap_or_else(|e| e.into_inner()).clear();
                }
                let noted = msg_kind == WM_KEYDOWN && vkey != VK_PACKET;
                if noted {
                    self.translated
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .note_key_down(lparam.0, now());
                }
                *self.building.lock().unwrap_or_else(|e| e.into_inner()) = noted.then_some(lparam.0);
                let token = self.pending.add_pending();
                *result = ProcResult::Value(0);

                let (event_info, is_fake) = {
                    let mut layouts = layout_cache().lock().unwrap_or_else(|e| e.into_inner());
                    let event_info = PartialKeyEventInfo::from_message(
                        wparam,
                        lparam,
                        ElementState::Pressed,
                        &mut layouts,
                    );
                    let next_msg = next_kbd_msg(hwnd);
                    let (_, layout) = layouts.get_current_layout();
                    let is_fake = next_msg
                        .map(|m| is_current_fake(&event_info, m, layout))
                        .unwrap_or(false);
                    (event_info, is_fake)
                };

                if is_fake {
                    MatchResult::TokenToRemove(token)
                } else {
                    let next_msg = next_kbd_msg(hwnd);
                    let has_following_char = matches!(
                        next_msg.map(|m| m.message),
                        Some(WM_CHAR | WM_SYSCHAR | WM_DEADCHAR | WM_SYSDEADCHAR)
                    );
                    if has_following_char {
                        *self.event_info.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(event_info);
                        MatchResult::TokenToRemove(token)
                    } else {
                        let ev = event_info.finalize();
                        MatchResult::MessagesToDispatch(self.pending.complete_pending(
                            token,
                            MessageAsKeyEvent { event: ev, is_synthetic: false },
                        ))
                    }
                }
            }
            WM_CHAR | WM_SYSCHAR => {
                let mut event_info = self.event_info.lock().unwrap_or_else(|e| e.into_inner());
                if event_info.is_none() {
                    drop(event_info);
                    if msg_kind == WM_SYSCHAR {
                        return Vec::new();
                    }
                    let token = self.pending.add_pending();
                    *result = ProcResult::Value(0);
                    if self
                        .translated
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .bare_char_is_copy(wparam.0, lparam.0, now())
                    {
                        return self.pending.remove_pending(token);
                    }
                    let Some(text) = self
                        .surrogates
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .bare_char_text(wparam.0, ime_composing)
                    else {
                        return self.pending.remove_pending(token);
                    };
                    let ev = standalone_char_event(text, (lparam.0 & 0xffff) > 1);
                    return self.pending.complete_pending(
                        token,
                        MessageAsKeyEvent { event: ev, is_synthetic: false },
                    );
                }

                let stray = msg_kind == WM_CHAR
                    && self
                        .building
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .is_some_and(|down| down != lparam.0)
                    && self
                        .translated
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .claim_untyped_copy(lparam.0, now());
                if stray {
                    drop(event_info);
                    let token = self.pending.add_pending();
                    *result = ProcResult::Value(0);
                    let Some(text) = self
                        .surrogates
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .bare_char_text(wparam.0, ime_composing)
                    else {
                        return self.pending.remove_pending(token);
                    };
                    let ev = standalone_char_event(text, false);
                    return self.pending.complete_pending(
                        token,
                        MessageAsKeyEvent { event: ev, is_synthetic: false },
                    );
                }

                let token = self.pending.add_pending();
                *result = ProcResult::Value(0);
                if let Some(ev_info) = event_info.as_mut() {
                    if keyed_char_is_text(wparam.0, ev_info.vkey) {
                        append_wparam_utf16(wparam.0, &mut ev_info.utf16parts);
                        if let Some(down) = *self.building.lock().unwrap_or_else(|e| e.into_inner())
                        {
                            self.translated
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .note_keyed_text(down, wparam.0);
                        }
                    }
                }
                drop(event_info);

                let next_is_char =
                    matches!(next_kbd_msg(hwnd).map(|m| m.message), Some(WM_CHAR | WM_SYSCHAR));
                if next_is_char {
                    MatchResult::TokenToRemove(token)
                } else {
                    let Some(mut ev_info) =
                        self.event_info.lock().unwrap_or_else(|e| e.into_inner()).take()
                    else {
                        return self.pending.remove_pending(token);
                    };
                    let paired = self
                        .surrogates
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .resolve(&mut ev_info.utf16parts);
                    if !paired && ev_info.vkey == VK_PACKET {
                        return self.pending.remove_pending(token);
                    }
                    let mut layouts = layout_cache().lock().unwrap_or_else(|e| e.into_inner());
                    let (_, layout) = layouts.get_current_layout();
                    let kbd_state = get_kbd_state();
                    let mod_state = WindowsModifiers::active_modifiers(&kbd_state);
                    let ctrl_on = if layout.has_alt_graph {
                        let alt_on = mod_state.contains(WindowsModifiers::ALT);
                        !alt_on && mod_state.contains(WindowsModifiers::CONTROL)
                    } else {
                        mod_state.contains(WindowsModifiers::CONTROL)
                    };
                    if !ctrl_on || ev_info.vkey == VK_PACKET {
                        ev_info.text = PartialText::System(ev_info.utf16parts.clone());
                    } else {
                        let mod_no_ctrl = mod_state.remove_only_ctrl();
                        let num_lock_on = (kbd_state[usize::from(VK_NUMLOCK.0)] & 1) != 0;
                        let key = layout.get_key(
                            mod_no_ctrl,
                            num_lock_on,
                            ev_info.vkey,
                            &ev_info.physical_key,
                        );
                        ev_info.text = PartialText::Text(key.to_text().map(str::to_owned));
                    }
                    drop(layouts);
                    let ev = ev_info.finalize();
                    MatchResult::MessagesToDispatch(self.pending.complete_pending(
                        token,
                        MessageAsKeyEvent { event: ev, is_synthetic: false },
                    ))
                }
            }
            WM_DEADCHAR | WM_SYSDEADCHAR => {
                let token = self.pending.add_pending();
                *result = ProcResult::Value(0);
                let Some(ev_info) = self.event_info.lock().unwrap_or_else(|e| e.into_inner()).take()
                else {
                    return self.pending.remove_pending(token);
                };
                let ev = ev_info.finalize();
                MatchResult::MessagesToDispatch(self.pending.complete_pending(
                    token,
                    MessageAsKeyEvent { event: ev, is_synthetic: false },
                ))
            }
            WM_KEYUP | WM_SYSKEYUP => {
                let token = self.pending.add_pending();
                *result = ProcResult::Value(0);
                let (ev_info, is_fake) = {
                    let mut layouts = layout_cache().lock().unwrap_or_else(|e| e.into_inner());
                    let ev_info = PartialKeyEventInfo::from_message(
                        wparam,
                        lparam,
                        ElementState::Released,
                        &mut layouts,
                    );
                    let next_msg = next_kbd_msg(hwnd);
                    let (_, layout) = layouts.get_current_layout();
                    let is_fake = next_msg
                        .map(|m| is_current_fake(&ev_info, m, layout))
                        .unwrap_or(false);
                    (ev_info, is_fake)
                };
                if is_fake {
                    MatchResult::TokenToRemove(token)
                } else {
                    let ev = ev_info.finalize();
                    MatchResult::MessagesToDispatch(self.pending.complete_pending(
                        token,
                        MessageAsKeyEvent { event: ev, is_synthetic: false },
                    ))
                }
            }
            _ => MatchResult::Nothing,
        };

        match match_res {
            MatchResult::Nothing => Vec::new(),
            MatchResult::TokenToRemove(token) => self.pending.remove_pending(token),
            MatchResult::MessagesToDispatch(events) => events,
        }
    }

    fn synthesize_kbd_state(state: ElementState, key_state: &[u8; 256]) -> Vec<MessageAsKeyEvent> {
        let mut events = Vec::new();
        let mut layouts = layout_cache().lock().unwrap_or_else(|e| e.into_inner());
        let (locale_id, _) = layouts.get_current_layout();
        let hkl = hkl_from_u64(locale_id);
        let caps_lock_on = (key_state[usize::from(VK_CAPITAL.0)] & 1) != 0;
        let num_lock_on = (key_state[usize::from(VK_NUMLOCK.0)] & 1) != 0;

        let mut is_down = [false; 256];
        for (vk, slot) in is_down.iter_mut().enumerate() {
            *slot = (key_state[vk] & 0x80) != 0;
        }
        // Generic modifier VKs duplicate sided left/right VKs.
        for generic in [VK_SHIFT, VK_CONTROL, VK_MENU] {
            is_down[usize::from(generic.0)] = false;
        }

        for (vk, &down) in is_down.iter().enumerate() {
            if !down {
                continue;
            }
            let vkey = VIRTUAL_KEY(vk as u16);
            // SAFETY: queries Win32 extended scancode for the active layout.
            let scancode = unsafe { MapVirtualKeyExW(vk as u32, MAPVK_VK_TO_VSC_EX, Some(hkl)) };
            if scancode == 0 {
                continue;
            }
            let physical_key = from_win32_scancode(scancode);
            let mods = if caps_lock_on { WindowsModifiers::CAPS_LOCK } else { WindowsModifiers::empty() };
            let layout = layouts.layouts.get(&locale_id).expect("current layout inserted");
            let logical_key = layout.get_key(mods, num_lock_on, vkey, &physical_key);
            let key_without_modifiers =
                layout.get_key(WindowsModifiers::empty(), false, vkey, &physical_key);
            let location = get_location(scancode as u16, hkl);
            events.push(MessageAsKeyEvent {
                event: KeyEvent {
                    physical_key,
                    logical_key,
                    text: None,
                    location,
                    state,
                    repeat: false,
                    text_with_all_modifiers: None,
                    key_without_modifiers,
                },
                is_synthetic: true,
            });
        }
        events
    }
}

enum PartialLogicalKey {
    This(Key),
    TextOr(Key),
}

enum PartialText {
    System(Vec<u16>),
    Text(Option<String>),
}

struct PartialKeyEventInfo {
    vkey: VIRTUAL_KEY,
    key_state: ElementState,
    is_repeat: bool,
    physical_key: PhysicalKey,
    location: KeyLocation,
    logical_key: PartialLogicalKey,
    key_without_modifiers: Key,
    utf16parts: Vec<u16>,
    text: PartialText,
}

impl PartialKeyEventInfo {
    fn from_message(
        wparam: WPARAM,
        lparam: LPARAM,
        state: ElementState,
        layouts: &mut MutexGuard<'_, LayoutCache>,
    ) -> Self {
        let (_, layout) = layouts.get_current_layout();
        let hkl = hkl_from_u64(layout.hkl);
        let lp = destructure_key_lparam(lparam.0);
        let vkey = VIRTUAL_KEY(wparam.0 as u16);
        let scancode = if lp.scancode == 0 {
            // SAFETY: valid VK, map type, and HKL handle.
            unsafe { MapVirtualKeyExW(u32::from(vkey.0), MAPVK_VK_TO_VSC_EX, Some(hkl)) as u16 }
        } else {
            new_ex_scancode(lp.scancode, lp.extended)
        };
        let physical_key = if vkey == VK_PACKET {
            PhysicalKey::Unidentified(NativeKeyCode::Unidentified)
        } else {
            from_win32_scancode(u32::from(scancode))
        };
        let location = get_location(scancode, hkl);

        let kbd_state = get_kbd_state();
        let mods = WindowsModifiers::active_modifiers(&kbd_state);
        let mods_without_ctrl = mods.remove_only_ctrl();
        let num_lock_on = (kbd_state[usize::from(VK_NUMLOCK.0)] & 1) != 0;

        let code_as_key = if mods.contains(WindowsModifiers::CONTROL) {
            match physical_key {
                PhysicalKey::Code(KeyCode::NumLock) => Some(Key::Named(NamedKey::NumLock)),
                PhysicalKey::Code(KeyCode::Pause) => Some(Key::Named(NamedKey::Pause)),
                _ => None,
            }
        } else {
            None
        };

        let prelim = layout.get_key(mods_without_ctrl, num_lock_on, vkey, &physical_key);
        let key_is_char = matches!(prelim, Key::Character(_));
        let is_pressed = state == ElementState::Pressed;

        let logical_key = if let Some(key) = code_as_key.clone() {
            PartialLogicalKey::This(key)
        } else if is_pressed
            && (vkey == VK_PACKET || (key_is_char && !mods.contains(WindowsModifiers::CONTROL)))
        {
            PartialLogicalKey::TextOr(prelim)
        } else {
            PartialLogicalKey::This(prelim)
        };

        let key_without_modifiers = if let Some(key) = code_as_key {
            key
        } else {
            match layout.get_key(WindowsModifiers::empty(), false, vkey, &physical_key) {
                Key::Dead(Some(ch)) => {
                    let mut utf8 = [0u8; 4];
                    Key::Character(SmolStr::new(ch.encode_utf8(&mut utf8)))
                }
                Key::Dead(None) => Key::Unidentified(NativeKey::Unidentified),
                key => key,
            }
        };

        Self {
            vkey,
            key_state: state,
            is_repeat: lp.is_repeat,
            physical_key,
            location,
            logical_key,
            key_without_modifiers,
            utf16parts: Vec::with_capacity(8),
            text: PartialText::System(Vec::new()),
        }
    }

    fn finalize(self) -> KeyEvent {
        let text_with_all_modifiers = (!self.utf16parts.is_empty())
            .then(|| OsString::from_wide(&self.utf16parts).into_string().ok())
            .flatten()
            .map(SmolStr::new);

        let text = match self.text {
            PartialText::System(wide) => (!wide.is_empty())
                .then(|| OsString::from_wide(&wide).into_string().ok())
                .flatten()
                .map(SmolStr::new),
            PartialText::Text(s) => s.map(SmolStr::new),
        };

        let logical_key = match self.logical_key {
            PartialLogicalKey::TextOr(fallback) => match text.as_ref() {
                Some(s) => {
                    let packet = self.vkey == VK_PACKET;
                    if (packet && s.chars().any(char::is_control))
                        || (!packet && is_multi_grapheme(s))
                    {
                        fallback
                    } else {
                        Key::Character(s.clone())
                    }
                }
                None => Key::Unidentified(NativeKey::Windows(self.vkey.0)),
            },
            PartialLogicalKey::This(key) => key,
        };

        KeyEvent {
            physical_key: self.physical_key,
            logical_key,
            text,
            location: self.location,
            state: self.key_state,
            repeat: self.is_repeat,
            text_with_all_modifiers,
            key_without_modifiers: self.key_without_modifiers,
        }
    }
}

/// Returns `true` when `s` contains more than one base character (e.g. a non-combining dead-key
/// pair like `"^b"`), without pulling in an external grapheme-segmentation crate.
fn is_multi_grapheme(s: &str) -> bool {
    let mut chars = s.chars();
    if chars.next().is_none() {
        return false;
    }
    chars.any(|c| {
        let cp = c as u32;
        !matches!(
            cp,
            0x0300..=0x036F
                | 0x1AB0..=0x1AFF
                | 0x1DC0..=0x1DFF
                | 0x20D0..=0x20FF
                | 0xFE00..=0xFE0F
                | 0xFE20..=0xFE2F
                | 0x200D
                | 0x1F3FB..=0x1F3FF
                | 0xE0100..=0xE01EF
        )
    })
}

struct KeyLParam {
    scancode: u8,
    extended: bool,
    is_repeat: bool,
}

fn destructure_key_lparam(lparam: isize) -> KeyLParam {
    let previous = (lparam >> 30) & 0x01;
    let transition = (lparam >> 31) & 0x01;
    KeyLParam {
        scancode: ((lparam >> 16) & 0xff) as u8,
        extended: ((lparam >> 24) & 0x01) != 0,
        is_repeat: (previous ^ transition) != 0,
    }
}

#[inline]
fn new_ex_scancode(scancode: u8, extended: bool) -> u16 {
    u16::from(scancode) | if extended { 0xe000 } else { 0 }
}

fn get_kbd_state() -> [u8; 256] {
    let mut state = [0u8; 256];
    // SAFETY: `state` is a 256-byte writable array.
    crate::win32::ignore(unsafe { GetKeyboardState(&mut state) });
    state
}

fn get_async_kbd_state() -> [u8; 256] {
    let mut state = [0u8; 256];
    for (vk, slot) in state.iter_mut().enumerate() {
        // SAFETY: `GetAsyncKeyState` / `GetKeyState` accept any virtual key 0..256.
        let async_state = unsafe { GetAsyncKeyState(vk as i32) as u16 };
        *slot = if (async_state & 0x8000) != 0 { 0x80 } else { 0 };
        let vkey = VIRTUAL_KEY(vk as u16);
        if matches!(vkey, VK_CAPITAL | VK_NUMLOCK | VK_SCROLL) {
            // SAFETY: `GetKeyState` reads the toggle bit for lock virtual keys.
            let toggled = unsafe { (GetKeyState(vk as i32) & 1) != 0 };
            *slot |= u8::from(toggled);
        }
    }
    state
}

fn is_current_fake(curr: &PartialKeyEventInfo, next_msg: MSG, layout: &Layout) -> bool {
    let curr_is_ctrl =
        matches!(curr.logical_key, PartialLogicalKey::This(Key::Named(NamedKey::Control)));
    if layout.has_alt_graph && curr_is_ctrl {
        let lp = destructure_key_lparam(next_msg.lParam.0);
        return new_ex_scancode(lp.scancode, lp.extended) == 0xe038;
    }
    false
}

fn next_kbd_msg(hwnd: HWND) -> Option<MSG> {
    let mut msg = MSG::default();
    let target = (!hwnd.0.is_null()).then_some(hwnd);
    // SAFETY: `PeekMessageW` writes `msg` if it returns `TRUE`.
    let ok = unsafe { PeekMessageW(&mut msg, target, WM_KEYFIRST, WM_KEYLAST, PM_NOREMOVE) };
    ok.as_bool().then_some(msg)
}

fn get_location(scancode: u16, hkl: HKL) -> KeyLocation {
    let extended = (scancode & 0xe000) == 0xe000;
    // SAFETY: valid scancode, map type, and HKL handle.
    let vkey = VIRTUAL_KEY(unsafe { MapVirtualKeyExW(u32::from(scancode), MAPVK_VSC_TO_VK_EX, Some(hkl)) } as u16);
    match vkey {
        VK_LSHIFT | VK_LCONTROL | VK_LMENU | VK_LWIN => KeyLocation::Left,
        VK_RSHIFT | VK_RCONTROL | VK_RMENU | VK_RWIN => KeyLocation::Right,
        VK_RETURN if extended => KeyLocation::Numpad,
        VK_INSERT | VK_DELETE | VK_END | VK_DOWN | VK_NEXT | VK_LEFT | VK_CLEAR | VK_RIGHT
        | VK_HOME | VK_UP | VK_PRIOR => {
            if extended {
                KeyLocation::Standard
            } else {
                KeyLocation::Numpad
            }
        }
        VK_NUMPAD0 | VK_NUMPAD1 | VK_NUMPAD2 | VK_NUMPAD3 | VK_NUMPAD4 | VK_NUMPAD5
        | VK_NUMPAD6 | VK_NUMPAD7 | VK_NUMPAD8 | VK_NUMPAD9 | VK_DECIMAL | VK_DIVIDE
        | VK_MULTIPLY | VK_SUBTRACT | VK_ADD | VK_ABNT_C2 => KeyLocation::Numpad,
        _ => KeyLocation::Standard,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingMessageToken(u32);

enum PendingMessage<T> {
    Incomplete,
    Complete(T),
}

struct IdentifiedPendingMessage<T> {
    token: PendingMessageToken,
    msg: PendingMessage<T>,
}

struct PendingEventQueue<T> {
    pending: Mutex<Vec<IdentifiedPendingMessage<T>>>,
    next_id: AtomicU32,
}

impl<T> Default for PendingEventQueue<T> {
    fn default() -> Self {
        Self { pending: Mutex::new(Vec::new()), next_id: AtomicU32::new(0) }
    }
}

impl<T> PendingEventQueue<T> {
    fn add_pending(&self) -> PendingMessageToken {
        let token = PendingMessageToken(self.next_id.fetch_add(1, Ordering::Relaxed));
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(IdentifiedPendingMessage { token, msg: PendingMessage::Incomplete });
        token
    }

    fn complete_pending(&self, token: PendingMessageToken, msg: T) -> Vec<T> {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let mut is_first = false;
        for (i, item) in pending.iter_mut().enumerate() {
            if item.token == token {
                item.msg = PendingMessage::Complete(msg);
                if i == 0 {
                    is_first = true;
                }
                break;
            }
        }
        if is_first { Self::drain_completed(&mut pending) } else { Vec::new() }
    }

    fn complete_multi(&self, msgs: Vec<T>) -> Vec<T> {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if pending.is_empty() {
            return msgs;
        }
        pending.reserve(msgs.len());
        for msg in msgs {
            let token = PendingMessageToken(self.next_id.fetch_add(1, Ordering::Relaxed));
            pending.push(IdentifiedPendingMessage { token, msg: PendingMessage::Complete(msg) });
        }
        Vec::new()
    }

    fn remove_pending(&self, token: PendingMessageToken) -> Vec<T> {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let was_first = pending.first().is_some_and(|m| m.token == token);
        pending.retain(|m| m.token != token);
        if was_first { Self::drain_completed(&mut pending) } else { Vec::new() }
    }

    fn drain_completed(pending: &mut Vec<IdentifiedPendingMessage<T>>) -> Vec<T> {
        let ready = pending
            .iter()
            .take_while(|m| matches!(m.msg, PendingMessage::Complete(_)))
            .count();
        pending
            .drain(..ready)
            .filter_map(|m| match m.msg {
                PendingMessage::Complete(msg) => Some(msg),
                PendingMessage::Incomplete => None,
            })
            .collect()
    }
}