use std::char;
use std::ffi::OsString;
use std::mem::MaybeUninit;
use std::os::windows::ffi::OsStringExt;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::Ordering::Relaxed;
use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows_sys::Win32::System::SystemServices::LANG_KOREAN;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, GetKeyboardLayout, GetKeyboardState, MapVirtualKeyExW, HKL,
    MAPVK_VK_TO_VSC_EX, MAPVK_VSC_TO_VK_EX, VIRTUAL_KEY, VK_ABNT_C2, VK_ADD, VK_CAPITAL, VK_CLEAR,
    VK_CONTROL, VK_DECIMAL, VK_DELETE, VK_DIVIDE, VK_DOWN, VK_END, VK_HOME, VK_INSERT,
    VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_MULTIPLY, VK_NEXT, VK_NUMLOCK,
    VK_NUMPAD0, VK_NUMPAD1, VK_NUMPAD2, VK_NUMPAD3, VK_NUMPAD4, VK_NUMPAD5, VK_NUMPAD6, VK_NUMPAD7,
    VK_NUMPAD8, VK_NUMPAD9, VK_PACKET, VK_PRIOR, VK_RCONTROL, VK_RETURN, VK_RIGHT, VK_RMENU,
    VK_RSHIFT, VK_RWIN, VK_SCROLL, VK_SHIFT, VK_SUBTRACT, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    PeekMessageW, MSG, PM_NOREMOVE, WM_CHAR, WM_DEADCHAR, WM_KEYDOWN, WM_KEYFIRST, WM_KEYLAST,
    WM_KEYUP, WM_KILLFOCUS, WM_SETFOCUS, WM_SYSCHAR, WM_SYSDEADCHAR, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use smol_str::SmolStr;
use crate::tracing::{trace, warn};

use crate::event::{ElementState, KeyEvent};
use crate::keyboard::{Key, KeyCode, KeyLocation, NamedKey, NativeKey, NativeKeyCode, PhysicalKey};
use crate::platform_impl::platform::event_loop::ProcResult;
use crate::platform_impl::platform::keyboard_layout::{
    Layout, LayoutCache, WindowsModifiers, LAYOUT_CACHE,
};
use crate::platform_impl::platform::{loword, primarylangid, KeyEventExtra};

pub type ExScancode = u16;

pub struct MessageAsKeyEvent {
    pub event: KeyEvent,
    pub is_synthetic: bool,
}

/// Stores information required to make `KeyEvent`s.
///
/// A single Winit `KeyEvent` contains information which the Windows API passes to the application
/// in multiple window messages. In other words: a Winit `KeyEvent` cannot be built from a single
/// window message. Therefore, this type keeps track of certain information from previous events so
/// that a `KeyEvent` can be constructed when the last event related to a keypress is received.
///
/// `PeekMessage` is sometimes used to determine whether the next window message still belongs to
/// the current keypress. If it doesn't and the current state represents a key event waiting to be
/// dispatched, then said event is considered complete and is dispatched.
///
/// The sequence of window messages for a key press event is the following:
/// - Exactly one WM_KEYDOWN / WM_SYSKEYDOWN
/// - Zero or one WM_DEADCHAR / WM_SYSDEADCHAR
/// - Zero or more WM_CHAR / WM_SYSCHAR. These messages each come with a UTF-16 code unit which when
///   put together in the sequence they arrived in, forms the text which is the result of pressing
///   the key.
///
/// Key release messages are a bit different due to the fact that they don't contribute to
/// text input. The "sequence" only consists of one WM_KEYUP / WM_SYSKEYUP event.
pub struct KeyEventBuilder {
    event_info: Mutex<Option<PartialKeyEventInfo>>,
    // Rune: high surrogate waiting for its matching low surrogate across consecutive VK_PACKET or
    // bare WM_CHAR messages (Win+. emoji panel, Win+H voice typing, SendInput KEYEVENTF_UNICODE).
    pending_high_surrogate: Mutex<Option<u16>>,
    // Rune: recent key-downs whose `TranslateMessage` character may still arrive after their
    // key-up (a program that posts keys), to tell that copy from other text.
    translated: Mutex<VecDeque<Translated>>,
    // Rune: the `lParam` of the key-down whose event takes the `WM_CHAR`s that follow it.
    building: Mutex<Option<LPARAM>>,
    pending: PendingEventQueue<MessageAsKeyEvent>,
}
impl Default for KeyEventBuilder {
    fn default() -> Self {
        KeyEventBuilder {
            event_info: Mutex::new(None),
            pending_high_surrogate: Mutex::new(None),
            translated: Mutex::new(VecDeque::new()),
            building: Mutex::new(None),
            pending: Default::default(),
        }
    }
}
impl KeyEventBuilder {
    /// Call this function for every window message.
    /// Returns Some() if this window message completes a KeyEvent.
    /// Returns None otherwise.
    /// `ime_composing`: an input method's composition is open in the window (Rune).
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

        let mut matcher = || -> MatchResult {
            match msg_kind {
                WM_SETFOCUS => {
                    // synthesize keydown events
                    let kbd_state = get_async_kbd_state();
                    let key_events = Self::synthesize_kbd_state(ElementState::Pressed, &kbd_state);
                    MatchResult::MessagesToDispatch(self.pending.complete_multi(key_events))
                },
                WM_KILLFOCUS => {
                    *self.pending_high_surrogate.lock().unwrap() = None;
                    self.translated.lock().unwrap().clear();
                    // synthesize keyup events
                    let kbd_state = get_kbd_state();
                    let key_events = Self::synthesize_kbd_state(ElementState::Released, &kbd_state);
                    MatchResult::MessagesToDispatch(self.pending.complete_multi(key_events))
                },
                WM_KEYDOWN | WM_SYSKEYDOWN => {
                    // Rune: dispatch Alt+F4 (`WM_SYSKEYDOWN` + `VK_F4`) as `KeyboardInput` so
                    // the application can offer it to focused elements (`KeyFallback::Close`) and
                    // close only if unhandled; `event_loop.rs` skips `DefWindowProcW` for it.
                    // Rune: preserve an unpaired high surrogate across the two VK_PACKET presses
                    // that deliver a supplementary-plane Unicode character; drop it on any real key.
                    if wparam as VIRTUAL_KEY != VK_PACKET {
                        *self.pending_high_surrogate.lock().unwrap() = None;
                    }
                    // Rune: `TranslateMessage` has already posted this key's character, with this
                    // `lParam`; a program that posted the key-up too gets it after the key-up.
                    let noted = msg_kind == WM_KEYDOWN && wparam as VIRTUAL_KEY != VK_PACKET;
                    if noted {
                        note_key_down(&mut self.translated.lock().unwrap(), lparam, Instant::now());
                    }
                    *self.building.lock().unwrap() = noted.then_some(lparam);
                    let pending_token = self.pending.add_pending();
                    *result = ProcResult::Value(0);

                    let next_msg = next_kbd_msg(hwnd);

                    let mut layouts = LAYOUT_CACHE.lock().unwrap();
                    let mut finished_event_info = Some(PartialKeyEventInfo::from_message(
                        wparam,
                        lparam,
                        ElementState::Pressed,
                        &mut layouts,
                    ));
                    let mut event_info = self.event_info.lock().unwrap();
                    *event_info = None;
                    if let Some(next_msg) = next_msg {
                        let next_msg_kind = next_msg.message;
                        let next_belongs_to_this = !matches!(
                            next_msg_kind,
                            WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP
                        );
                        if next_belongs_to_this {
                            // The next OS event belongs to this Winit event, so let's just
                            // store the partial information, and add to it in the upcoming events
                            *event_info = finished_event_info.take();
                        } else {
                            let (_, layout) = layouts.get_current_layout();
                            let is_fake = {
                                let curr_event = finished_event_info.as_ref().unwrap();
                                is_current_fake(curr_event, next_msg, layout)
                            };
                            if is_fake {
                                finished_event_info = None;
                            }
                        }
                    }
                    if let Some(event_info) = finished_event_info {
                        let ev = event_info.finalize();
                        return MatchResult::MessagesToDispatch(self.pending.complete_pending(
                            pending_token,
                            MessageAsKeyEvent { event: ev, is_synthetic: false },
                        ));
                    }
                    MatchResult::TokenToRemove(pending_token)
                },
                WM_DEADCHAR | WM_SYSDEADCHAR => {
                    let pending_token = self.pending.add_pending();
                    *result = ProcResult::Value(0);
                    // At this point, we know that there isn't going to be any more events related
                    // to this key press
                    let event_info = self.event_info.lock().unwrap().take().unwrap();
                    let ev = event_info.finalize();
                    MatchResult::MessagesToDispatch(self.pending.complete_pending(
                        pending_token,
                        MessageAsKeyEvent { event: ev, is_synthetic: false },
                    ))
                },
                WM_CHAR | WM_SYSCHAR => {
                    let mut event_info = self.event_info.lock().unwrap();
                    if event_info.is_none() {
                        // Rune: a WM_CHAR with no preceding WM_KEYDOWN (text expanders, password
                        // managers, assistive tools, remote input) still carries text, as Chromium
                        // takes it. WM_SYSCHAR stays ignored so Alt+key mnemonics never type text.
                        drop(event_info);
                        if msg_kind == WM_SYSCHAR {
                            trace!("Received a SYSCHAR message with no `event_info`; ignoring.");
                            return MatchResult::Nothing;
                        }
                        let pending_token = self.pending.add_pending();
                        *result = ProcResult::Value(0);
                        // Rune: a posted key's own character, after a key-up that came first,
                        // when that key already typed it: not text a second time.
                        if bare_char_is_copy(&mut self.translated.lock().unwrap(), wparam, lparam, Instant::now()) {
                            return MatchResult::TokenToRemove(pending_token);
                        }
                        let mut pending_high = self.pending_high_surrogate.lock().unwrap();
                        let Some(text) = bare_char_text(&mut pending_high, wparam, ime_composing)
                        else {
                            return MatchResult::TokenToRemove(pending_token);
                        };
                        let ev = standalone_char_event(text, (lparam & 0xffff) > 1);
                        return MatchResult::MessagesToDispatch(self.pending.complete_pending(
                            pending_token,
                            MessageAsKeyEvent { event: ev, is_synthetic: false },
                        ));
                    }
                    // Rune: an earlier posted key's own character, arriving while a later key waits
                    // for its own: the earlier key-down's event went out with no text (its key-up
                    // came first), so this is that key's text. It types now, on its own, before the
                    // waiting key's; appended to the waiting key it would be lost (that event types
                    // by its own key). A real keyboard's character always follows its own key-down.
                    let stray = msg_kind == WM_CHAR
                        && self.building.lock().unwrap().is_some_and(|down| down != lparam)
                        && claim_untyped_copy(&mut self.translated.lock().unwrap(), lparam, Instant::now());
                    if stray {
                        drop(event_info);
                        let pending_token = self.pending.add_pending();
                        *result = ProcResult::Value(0);
                        let mut pending_high = self.pending_high_surrogate.lock().unwrap();
                        let Some(text) = bare_char_text(&mut pending_high, wparam, ime_composing)
                        else {
                            return MatchResult::TokenToRemove(pending_token);
                        };
                        let ev = standalone_char_event(text, false);
                        return MatchResult::MessagesToDispatch(self.pending.complete_pending(
                            pending_token,
                            MessageAsKeyEvent { event: ev, is_synthetic: false },
                        ));
                    }
                    let pending_token = self.pending.add_pending();
                    *result = ProcResult::Value(0);
                    if let Some(ev_info) = event_info.as_mut() {
                        if keyed_char_is_text(wparam, ev_info.vkey) {
                            append_wparam_utf16(wparam, &mut ev_info.utf16parts);
                            if let Some(down) = *self.building.lock().unwrap() {
                                note_keyed_text(&mut self.translated.lock().unwrap(), down, wparam);
                            }
                        }
                    }
                    // It's important that we unlock the mutex, and create the pending event token
                    // before calling `next_msg`
                    std::mem::drop(event_info);
                    let next_msg = next_kbd_msg(hwnd);
                    let more_char_coming = next_msg
                        .map(|m| matches!(m.message, WM_CHAR | WM_SYSCHAR))
                        .unwrap_or(false);
                    if more_char_coming {
                        // No need to produce an event just yet, because there are still more
                        // characters that need to be appended to this keyboard event
                        MatchResult::TokenToRemove(pending_token)
                    } else {
                        let mut event_info = self.event_info.lock().unwrap();
                        let mut event_info = match event_info.take() {
                            Some(ev_info) => ev_info,
                            None => {
                                warn!("The event_info was None when it was expected to be some");
                                return MatchResult::TokenToRemove(pending_token);
                            },
                        };
                        let paired = resolve_surrogates(
                            &mut self.pending_high_surrogate.lock().unwrap(),
                            &mut event_info.utf16parts,
                        );
                        if !paired && event_info.vkey == VK_PACKET {
                            // Rune: high half of a VK_PACKET surrogate pair; wait for the low half.
                            return MatchResult::TokenToRemove(pending_token);
                        }
                        let mut layouts = LAYOUT_CACHE.lock().unwrap();
                        // It's okay to call `ToUnicode` here, because at this point the dead key
                        // is already consumed by the character.
                        let kbd_state = get_kbd_state();
                        let mod_state = WindowsModifiers::active_modifiers(&kbd_state);

                        let (_, layout) = layouts.get_current_layout();
                        let ctrl_on = if layout.has_alt_graph {
                            let alt_on = mod_state.contains(WindowsModifiers::ALT);
                            !alt_on && mod_state.contains(WindowsModifiers::CONTROL)
                        } else {
                            mod_state.contains(WindowsModifiers::CONTROL)
                        };

                        // If Ctrl is not pressed (or this is VK_PACKET Unicode injection), just
                        // use the text with all modifiers because that already consumed the dead
                        // key. Otherwise, we would interpret the character incorrectly, missing
                        // the dead key.
                        if !ctrl_on || event_info.vkey == VK_PACKET {
                            event_info.text = PartialText::System(event_info.utf16parts.clone());
                        } else {
                            let mod_no_ctrl = mod_state.remove_only_ctrl();
                            let num_lock_on = kbd_state[VK_NUMLOCK as usize] & 1 != 0;
                            let vkey = event_info.vkey;
                            let physical_key = &event_info.physical_key;
                            let key = layout.get_key(mod_no_ctrl, num_lock_on, vkey, physical_key);
                            event_info.text = PartialText::Text(key.to_text().map(SmolStr::new));
                        }
                        let ev = event_info.finalize();
                        MatchResult::MessagesToDispatch(self.pending.complete_pending(
                            pending_token,
                            MessageAsKeyEvent { event: ev, is_synthetic: false },
                        ))
                    }
                },
                WM_KEYUP | WM_SYSKEYUP => {
                    let pending_token = self.pending.add_pending();
                    *result = ProcResult::Value(0);

                    let mut layouts = LAYOUT_CACHE.lock().unwrap();
                    let event_info = PartialKeyEventInfo::from_message(
                        wparam,
                        lparam,
                        ElementState::Released,
                        &mut layouts,
                    );
                    // We MUST release the layout lock before calling `next_kbd_msg`, otherwise it
                    // may deadlock
                    drop(layouts);
                    // It's important that we create the pending token before reading the next
                    // message.
                    let next_msg = next_kbd_msg(hwnd);
                    let mut valid_event_info = Some(event_info);
                    if let Some(next_msg) = next_msg {
                        let mut layouts = LAYOUT_CACHE.lock().unwrap();
                        let (_, layout) = layouts.get_current_layout();
                        let is_fake = {
                            let event_info = valid_event_info.as_ref().unwrap();
                            is_current_fake(event_info, next_msg, layout)
                        };
                        if is_fake {
                            valid_event_info = None;
                        }
                    }
                    if let Some(event_info) = valid_event_info {
                        let event = event_info.finalize();
                        return MatchResult::MessagesToDispatch(self.pending.complete_pending(
                            pending_token,
                            MessageAsKeyEvent { event, is_synthetic: false },
                        ));
                    }
                    MatchResult::TokenToRemove(pending_token)
                },
                _ => MatchResult::Nothing,
            }
        };
        let matcher_result = matcher();
        match matcher_result {
            MatchResult::TokenToRemove(t) => self.pending.remove_pending(t),
            MatchResult::MessagesToDispatch(m) => m,
            MatchResult::Nothing => Vec::new(),
        }
    }

    // Allowing nominimal_bool lint because the `is_key_pressed` macro triggers this warning
    // and I don't know of another way to resolve it and also keeping the macro
    #[allow(clippy::nonminimal_bool)]
    fn synthesize_kbd_state(
        key_state: ElementState,
        kbd_state: &[u8; 256],
    ) -> Vec<MessageAsKeyEvent> {
        let mut key_events = Vec::new();

        let mut layouts = LAYOUT_CACHE.lock().unwrap();
        let (locale_id, _) = layouts.get_current_layout();

        macro_rules! is_key_pressed {
            ($vk:expr) => {
                kbd_state[$vk as usize] & 0x80 != 0
            };
        }

        // Is caps-lock active? Note that this is different from caps-lock
        // being held down.
        let caps_lock_on = kbd_state[VK_CAPITAL as usize] & 1 != 0;
        let num_lock_on = kbd_state[VK_NUMLOCK as usize] & 1 != 0;

        // We are synthesizing the press event for caps-lock first for the following reasons:
        // 1. If caps-lock is *not* held down but *is* active, then we have to synthesize all
        //    printable keys, respecting the caps-lock state.
        // 2. If caps-lock is held down, we could choose to synthesize its keypress after every
        //    other key, in which case all other keys *must* be synthesized as if the caps-lock
        //    state was be the opposite of what it currently is.
        // --
        // For the sake of simplicity we are choosing to always synthesize
        // caps-lock first, and always use the current caps-lock state
        // to determine the produced text
        if is_key_pressed!(VK_CAPITAL) {
            let event = Self::create_synthetic(
                VK_CAPITAL,
                key_state,
                caps_lock_on,
                num_lock_on,
                locale_id as usize as HKL,
                &mut layouts,
            );
            if let Some(event) = event {
                key_events.push(event);
            }
        }
        let do_non_modifier = |key_events: &mut Vec<_>, layouts: &mut _| {
            for vk in 0..256 {
                match vk {
                    VK_CONTROL | VK_LCONTROL | VK_RCONTROL | VK_SHIFT | VK_LSHIFT | VK_RSHIFT
                    | VK_MENU | VK_LMENU | VK_RMENU | VK_CAPITAL => continue,
                    _ => (),
                }
                if !is_key_pressed!(vk) {
                    continue;
                }
                let event = Self::create_synthetic(
                    vk,
                    key_state,
                    caps_lock_on,
                    num_lock_on,
                    locale_id as usize as HKL,
                    layouts,
                );
                if let Some(event) = event {
                    key_events.push(event);
                }
            }
        };
        let do_modifier = |key_events: &mut Vec<_>, layouts: &mut _| {
            const CLEAR_MODIFIER_VKS: [VIRTUAL_KEY; 6] =
                [VK_LCONTROL, VK_LSHIFT, VK_LMENU, VK_RCONTROL, VK_RSHIFT, VK_RMENU];
            for vk in CLEAR_MODIFIER_VKS.iter() {
                if is_key_pressed!(*vk) {
                    let event = Self::create_synthetic(
                        *vk,
                        key_state,
                        caps_lock_on,
                        num_lock_on,
                        locale_id as usize as HKL,
                        layouts,
                    );
                    if let Some(event) = event {
                        key_events.push(event);
                    }
                }
            }
        };

        // Be cheeky and sequence modifier and non-modifier
        // key events such that non-modifier keys are not affected
        // by modifiers (except for caps-lock)
        match key_state {
            ElementState::Pressed => {
                do_non_modifier(&mut key_events, &mut layouts);
                do_modifier(&mut key_events, &mut layouts);
            },
            ElementState::Released => {
                do_modifier(&mut key_events, &mut layouts);
                do_non_modifier(&mut key_events, &mut layouts);
            },
        }

        key_events
    }

    fn create_synthetic(
        vk: VIRTUAL_KEY,
        key_state: ElementState,
        caps_lock_on: bool,
        num_lock_on: bool,
        locale_id: HKL,
        layouts: &mut MutexGuard<'_, LayoutCache>,
    ) -> Option<MessageAsKeyEvent> {
        let scancode = unsafe { MapVirtualKeyExW(vk as u32, MAPVK_VK_TO_VSC_EX, locale_id) };
        if scancode == 0 {
            return None;
        }
        let scancode = scancode as ExScancode;
        let physical_key = scancode_to_physicalkey(scancode as u32);
        let mods =
            if caps_lock_on { WindowsModifiers::CAPS_LOCK } else { WindowsModifiers::empty() };
        let layout = layouts.layouts.get(&(locale_id as usize as u64)).unwrap();
        let logical_key = layout.get_key(mods, num_lock_on, vk, &physical_key);
        let key_without_modifiers =
            layout.get_key(WindowsModifiers::empty(), false, vk, &physical_key);
        let text = if key_state == ElementState::Pressed {
            logical_key.to_text().map(SmolStr::new)
        } else {
            None
        };
        let event_info = PartialKeyEventInfo {
            vkey: vk,
            logical_key: PartialLogicalKey::This(logical_key.clone()),
            key_without_modifiers,
            key_state,
            is_repeat: false,
            physical_key,
            location: get_location(scancode, locale_id),
            utf16parts: Vec::with_capacity(8),
            text: PartialText::Text(text.clone()),
        };

        let mut event = event_info.finalize();
        event.logical_key = logical_key;
        event.platform_specific.text_with_all_modifiers = text;
        Some(MessageAsKeyEvent { event, is_synthetic: true })
    }
}

enum PartialText {
    // Unicode
    System(Vec<u16>),
    Text(Option<SmolStr>),
}

enum PartialLogicalKey {
    /// Use the text provided by the WM_CHAR messages and report that as a `Character` variant. If
    /// the text consists of multiple grapheme clusters (user-perceived characters) that means that
    /// dead key could not be combined with the second input, and in that case we should fall back
    /// to using what would have without a dead-key input.
    TextOr(Key),

    /// Use the value directly provided by this variant
    This(Key),
}

struct PartialKeyEventInfo {
    vkey: VIRTUAL_KEY,
    key_state: ElementState,
    is_repeat: bool,
    physical_key: PhysicalKey,
    location: KeyLocation,
    logical_key: PartialLogicalKey,

    key_without_modifiers: Key,

    /// The UTF-16 code units of the text that was produced by the keypress event.
    /// This take all modifiers into account. Including CTRL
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
        const NO_MODS: WindowsModifiers = WindowsModifiers::empty();

        let (_, layout) = layouts.get_current_layout();
        let lparam_struct = destructure_key_lparam(lparam);
        let vkey = wparam as VIRTUAL_KEY;
        let scancode = if lparam_struct.scancode == 0 {
            // In some cases (often with media keys) the device reports a scancode of 0 but a
            // valid virtual key. In these cases we obtain the scancode from the virtual key.
            unsafe {
                MapVirtualKeyExW(vkey as u32, MAPVK_VK_TO_VSC_EX, layout.hkl as usize as HKL) as u16
            }
        } else {
            new_ex_scancode(lparam_struct.scancode, lparam_struct.extended)
        };
        // Rune: a VK_PACKET carries text, not a key: it is named as a bare WM_CHAR is
        // (`standalone_char_event`), `Unidentified(NativeKeyCode::Unidentified)`, which Windows
        // never reports for a real key (an unknown scan code is `NativeKeyCode::Windows(_)`).
        let physical_key = if vkey == VK_PACKET {
            PhysicalKey::Unidentified(NativeKeyCode::Unidentified)
        } else {
            scancode_to_physicalkey(scancode as u32)
        };
        let location = get_location(scancode, layout.hkl as usize as HKL);

        let kbd_state = get_kbd_state();
        let mods = WindowsModifiers::active_modifiers(&kbd_state);
        let mods_without_ctrl = mods.remove_only_ctrl();
        let num_lock_on = kbd_state[VK_NUMLOCK as usize] & 1 != 0;

        // On Windows Ctrl+NumLock = Pause (and apparently Ctrl+Pause -> NumLock). In these cases
        // the KeyCode still stores the real key, so in the name of consistency across platforms, we
        // circumvent this mapping and force the key values to match the keycode.
        // For more on this, read the article by Raymond Chen, titled:
        // "Why does Ctrl+ScrollLock cancel dialogs?"
        // https://devblogs.microsoft.com/oldnewthing/20080211-00/?p=23503
        let code_as_key = if mods.contains(WindowsModifiers::CONTROL) {
            match physical_key {
                PhysicalKey::Code(KeyCode::NumLock) => Some(Key::Named(NamedKey::NumLock)),
                PhysicalKey::Code(KeyCode::Pause) => Some(Key::Named(NamedKey::Pause)),
                _ => None,
            }
        } else {
            None
        };

        let preliminary_logical_key =
            layout.get_key(mods_without_ctrl, num_lock_on, vkey, &physical_key);
        let key_is_char = matches!(preliminary_logical_key, Key::Character(_));
        let is_pressed = state == ElementState::Pressed;

        let logical_key = if let Some(key) = code_as_key.clone() {
            PartialLogicalKey::This(key)
        } else if is_pressed
            && (vkey == VK_PACKET || (key_is_char && !mods.contains(WindowsModifiers::CONTROL)))
        {
            // In some cases we want to use the UNICHAR text for logical_key in order to allow
            // dead keys (and Rune's VK_PACKET Unicode injection) to supply `logical_key`.
            PartialLogicalKey::TextOr(preliminary_logical_key)
        } else {
            PartialLogicalKey::This(preliminary_logical_key)
        };
        let key_without_modifiers = if let Some(key) = code_as_key {
            key
        } else {
            match layout.get_key(NO_MODS, false, vkey, &physical_key) {
                // We convert dead keys into their character.
                // The reason for this is that `key_without_modifiers` is designed for key-bindings,
                // but the US International layout treats `'` (apostrophe) as a dead key and the
                // regular US layout treats it a character. In order for a single binding
                // configuration to work with both layouts, we forward each dead key as a character.
                Key::Dead(k) => {
                    if let Some(ch) = k {
                        // I'm avoiding the heap allocation. I don't want to talk about it :(
                        let mut utf8 = [0; 4];
                        let s = ch.encode_utf8(&mut utf8);
                        Key::Character(SmolStr::new(s))
                    } else {
                        Key::Unidentified(NativeKey::Unidentified)
                    }
                },
                key => key,
            }
        };

        PartialKeyEventInfo {
            vkey,
            key_state: state,
            logical_key,
            key_without_modifiers,
            is_repeat: lparam_struct.is_repeat,
            physical_key,
            location,
            utf16parts: Vec::with_capacity(8),
            text: PartialText::System(Vec::new()),
        }
    }

    fn finalize(self) -> KeyEvent {
        let mut char_with_all_modifiers = None;
        if !self.utf16parts.is_empty() {
            let os_string = OsString::from_wide(&self.utf16parts);
            if let Ok(string) = os_string.into_string() {
                char_with_all_modifiers = Some(SmolStr::new(string));
            }
        }

        // The text without Ctrl
        let mut text = None;
        match self.text {
            PartialText::System(wide) => {
                if !wide.is_empty() {
                    let os_string = OsString::from_wide(&wide);
                    if let Ok(string) = os_string.into_string() {
                        text = Some(SmolStr::new(string));
                    }
                }
            },
            PartialText::Text(s) => {
                text = s.map(SmolStr::new);
            },
        }

        let logical_key = match self.logical_key {
            PartialLogicalKey::TextOr(fallback) => match text.as_ref() {
                Some(s) => {
                    // Rune: a VK_PACKET names its text as the key, unless the text is a control
                    // character: that keeps the `Unidentified` key it had before.
                    let packet = self.vkey == VK_PACKET;
                    if (packet && s.chars().any(char::is_control))
                        || (!packet && has_multiple_graphemes(s))
                    {
                        fallback
                    } else {
                        Key::Character(s.clone())
                    }
                },
                None => Key::Unidentified(NativeKey::Windows(self.vkey)),
            },
            PartialLogicalKey::This(v) => v,
        };

        KeyEvent {
            physical_key: self.physical_key,
            logical_key,
            text,
            location: self.location,
            state: self.key_state,
            repeat: self.is_repeat,
            platform_specific: KeyEventExtra {
                text_with_all_modifiers: char_with_all_modifiers,
                key_without_modifiers: self.key_without_modifiers,
            },
        }
    }
}

/// Returns `true` when `s` contains more than one extended grapheme cluster.
///
/// Used on Windows `WM_CHAR` text to detect an uncombined dead-key sequence (such as `"^q"`)
/// without pulling in the `unicode-segmentation` crate. Single scalar values (including decoded
/// surrogate pairs), `\r\n`, regional-indicator pairs, ZWJ joins, and trailing combining marks /
/// variation selectors / emoji modifiers stay in one cluster.
fn has_multiple_graphemes(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let Some(second) = chars.next() else {
        return false;
    };
    if first == '\r' && second == '\n' {
        return chars.next().is_some();
    }
    if matches!(first, '\u{1F1E6}'..='\u{1F1FF}') && matches!(second, '\u{1F1E6}'..='\u{1F1FF}') {
        return chars.next().is_some();
    }

    let mut zwj_join = first == '\u{200D}';
    for ch in core::iter::once(second).chain(chars) {
        if ch == '\u{200D}' {
            zwj_join = true;
            continue;
        }
        if zwj_join {
            zwj_join = false;
            continue;
        }
        if is_grapheme_extend(ch) {
            continue;
        }
        return true;
    }
    false
}

fn is_grapheme_extend(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0300..=0x036F
            | 0x0483..=0x0489
            | 0x0591..=0x05BD
            | 0x05BF
            | 0x05C1..=0x05C2
            | 0x05C4..=0x05C5
            | 0x05C7
            | 0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06DC
            | 0x06DF..=0x06E4
            | 0x06E7..=0x06E8
            | 0x06EA..=0x06ED
            | 0x0900..=0x0903
            | 0x093A..=0x094F
            | 0x0951..=0x0957
            | 0x0962..=0x0963
            | 0x0E31
            | 0x0E34..=0x0E3A
            | 0x0E47..=0x0E4E
            | 0x1160..=0x11FF
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x200C
            | 0x20D0..=0x20FF
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
            | 0x1F3FB..=0x1F3FF
            | 0xE0100..=0xE01EF
    )
}

/// Rune: whether a `WM_CHAR` that follows a key-down is part of that key's text. `TranslateMessage`
/// adds `WM_CHAR(0)` after a VK_PACKET key-down that carries no packet (one a program posted): it
/// is not the packet's text. A real key's NUL (Ctrl+2, Ctrl+@) is that key's text, as before.
fn keyed_char_is_text(wparam: WPARAM, vkey: VIRTUAL_KEY) -> bool {
    !(wparam == 0 && vkey == VK_PACKET)
}

/// Rune: a recent `WM_KEYDOWN` whose character `TranslateMessage` posted with the same `lParam`.
/// A program that posts a key-down and its key-up together gets that character AFTER the key-up,
/// with no key in progress. `typed` is the character the key's own event already took (from a
/// `WM_CHAR` that program posted between the two), if any.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Translated {
    lparam: LPARAM,
    typed: Option<WPARAM>,
    at: Instant,
}

/// How many key-downs are remembered, and for how long: a copy comes within a few messages. The
/// count is far above any burst inside the second, so no typed key's entry is lost to it.
const TRANSLATED_KEEP: usize = 256;
const TRANSLATED_FOR: Duration = Duration::from_secs(1);

/// Rune: a `WM_KEYDOWN` with `lparam` happened at `now`.
fn note_key_down(list: &mut VecDeque<Translated>, lparam: LPARAM, now: Instant) {
    list.retain(|t| now.saturating_duration_since(t.at) < TRANSLATED_FOR);
    list.push_back(Translated { lparam, typed: None, at: now });
    while list.len() > TRANSLATED_KEEP {
        list.pop_front();
    }
}

/// Rune: the event of the key-down with `down` took `wparam` as its text. A hardware key's own
/// copy is that `WM_CHAR` (posted messages come before input), so nothing more follows it.
fn note_keyed_text(list: &mut VecDeque<Translated>, down: LPARAM, wparam: WPARAM) {
    if let Some(t) = list.iter_mut().rev().find(|t| t.lparam == down && t.typed.is_none()) {
        t.typed = Some(wparam);
    }
}

/// Rune: whether a bare `WM_CHAR` is a remembered key-down's own copy of the character that key
/// already typed (dropped), rather than text. A key-down that typed nothing yet claims a copy
/// with its `lParam` first (oldest first): that copy is its character, and types once. Only then
/// does a key-down that typed this same character claim it, and the copy is dropped. Any other
/// `lParam` (programs that post text alone post 0 or 1), or an entry older than a second, matches
/// nothing. Each entry is claimed once.
fn bare_char_is_copy(list: &mut VecDeque<Translated>, wparam: WPARAM, lparam: LPARAM, now: Instant) -> bool {
    list.retain(|t| now.saturating_duration_since(t.at) < TRANSLATED_FOR);
    if let Some(i) = list.iter().position(|t| t.lparam == lparam && t.typed.is_none()) {
        list.remove(i);
        return false;
    }
    if let Some(i) = list.iter().position(|t| t.lparam == lparam && t.typed == Some(wparam)) {
        list.remove(i);
        return true;
    }
    false
}

/// Rune: whether a `WM_CHAR` that arrives while another key-down waits for its own character is
/// the copy of an earlier remembered key-down that typed nothing (oldest first): that entry is
/// claimed, and the character is that key's text. Any other `lParam`, or an entry older than a
/// second, matches nothing.
fn claim_untyped_copy(list: &mut VecDeque<Translated>, lparam: LPARAM, now: Instant) -> bool {
    list.retain(|t| now.saturating_duration_since(t.at) < TRANSLATED_FOR);
    let Some(i) = list.iter().position(|t| t.lparam == lparam && t.typed.is_none()) else { return false };
    list.remove(i);
    true
}

/// Rune: appends a `WM_CHAR` `wparam` (UTF-16 surrogate unit or Unicode scalar) onto
/// `utf16parts`.
fn append_wparam_utf16(wparam: WPARAM, utf16parts: &mut Vec<u16>) {
    let is_high_surrogate = (0xd800..=0xdbff).contains(&wparam);
    let is_low_surrogate = (0xdc00..=0xdfff).contains(&wparam);
    if is_high_surrogate || is_low_surrogate {
        utf16parts.push(wparam as u16);
    } else if let Some(ch) = char::from_u32(wparam as u32) {
        let mut buf = [0u16; 2];
        utf16parts.extend_from_slice(ch.encode_utf16(&mut buf));
    }
}

/// Rune: pairs a pending high surrogate with an incoming leading low surrogate, and stashes a
/// trailing lone high surrogate for the next `WM_CHAR`. Returns `false` when `units` held only
/// that lone high surrogate so the caller waits for the low half instead of dropping it, and when
/// `units` is empty (a VK_PACKET key-down whose only `WM_CHAR` was the NUL): nothing to type, and
/// a waiting high half keeps waiting.
fn resolve_surrogates(pending: &mut Option<u16>, units: &mut Vec<u16>) -> bool {
    if units.is_empty() {
        return false;
    }
    if units.first().copied().is_some_and(|u| (0xdc00..=0xdfff).contains(&u)) {
        if let Some(hi) = pending.take() {
            units.insert(0, hi);
        }
    } else {
        *pending = None;
    }
    if units.last().copied().is_some_and(|u| (0xd800..=0xdbff).contains(&u)) {
        *pending = units.pop();
        if units.is_empty() {
            return false;
        }
    }
    true
}

/// Rune: the text a `WM_CHAR` with no preceding `WM_KEYDOWN` types, if any. A high surrogate
/// waits in `pending` for its low half; a lone half is dropped, never inserted. Control
/// characters (Backspace, Enter, Escape, DEL, …) are not text: they act only as keys. While an
/// input method's composition is open its result arrives as `Ime::Commit`, so a stray `WM_CHAR`
/// then would type the text twice: it is dropped. A NUL (the `WM_CHAR(0)` that `TranslateMessage`
/// adds after a posted VK_PACKET key-down) changes nothing, not even a waiting high surrogate.
fn bare_char_text(pending: &mut Option<u16>, wparam: WPARAM, ime_composing: bool) -> Option<String> {
    if wparam == 0 {
        return None;
    }
    if ime_composing {
        *pending = None;
        return None;
    }
    let mut units = Vec::with_capacity(2);
    append_wparam_utf16(wparam, &mut units);
    if !resolve_surrogates(pending, &mut units) {
        return None;
    }
    let text = String::from_utf16(&units).ok()?;
    (!text.is_empty() && !text.chars().any(char::is_control)).then_some(text)
}

/// Rune: a pressed `KeyEvent` that types `text` and names no physical key.
fn standalone_char_event(text: String, is_repeat: bool) -> KeyEvent {
    let text = SmolStr::new(text);
    KeyEvent {
        physical_key: PhysicalKey::Unidentified(NativeKeyCode::Unidentified),
        logical_key: Key::Character(text.clone()),
        text: Some(text.clone()),
        location: KeyLocation::Standard,
        state: ElementState::Pressed,
        repeat: is_repeat,
        platform_specific: KeyEventExtra {
            text_with_all_modifiers: Some(text),
            key_without_modifiers: Key::Unidentified(NativeKey::Unidentified),
        },
    }
}

#[cfg(test)]
mod rune_bare_char_tests {
    use super::{bare_char_text, keyed_char_is_text, resolve_surrogates};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_2, VK_A, VK_PACKET};

    const NONE: Option<String> = None;

    fn s(text: &str) -> Option<String> {
        Some(text.to_owned())
    }

    /// Feeds `units` as consecutive bare `WM_CHAR`s and returns the text each one typed.
    fn feed(units: &[usize], ime_composing: bool) -> Vec<Option<String>> {
        let mut pending = None;
        units.iter().map(|&u| bare_char_text(&mut pending, u, ime_composing)).collect()
    }

    #[test]
    fn bmp_characters_type_themselves() {
        assert_eq!(feed(&[0x61, 0xe9, 0x65e5], false), [s("a"), s("é"), s("日")]);
    }

    #[test]
    fn a_surrogate_pair_split_over_two_messages_types_one_character() {
        assert_eq!(feed(&[0xd83d, 0xde00], false), [NONE, s("😀")]);
    }

    #[test]
    fn a_lone_surrogate_half_is_dropped() {
        // High half then a BMP character: the high half is dropped, the character types.
        assert_eq!(feed(&[0xd83d, 0x61], false), [NONE, s("a")]);
        // Low half with no high half before it.
        assert_eq!(feed(&[0xde00], false), [NONE]);
        // Two high halves: the first is dropped, the second pairs with the low half.
        assert_eq!(feed(&[0xd83d, 0xd83d, 0xde00], false), [NONE, NONE, s("😀")]);
    }

    #[test]
    fn an_empty_packet_key_down_keeps_the_waiting_high_half() {
        let mut pending = None;
        // The high half's VK_PACKET key-down: it waits.
        let mut high = vec![0xd83d];
        assert!(!resolve_surrogates(&mut pending, &mut high));
        assert_eq!(pending, Some(0xd83d));
        // The low half's VK_PACKET key-down completes with empty text (its only WM_CHAR was the
        // NUL): nothing to type, and the high half keeps waiting.
        let mut empty = Vec::new();
        assert!(!resolve_surrogates(&mut pending, &mut empty));
        assert_eq!(pending, Some(0xd83d));
        // The low half's character then arrives: one emoji.
        assert_eq!(bare_char_text(&mut pending, 0xde00, false), s("😀"));
        assert_eq!(pending, None);
    }

    #[test]
    fn only_a_packet_key_downs_nul_is_left_out_of_its_text() {
        // The NUL `TranslateMessage` adds after a posted VK_PACKET key-down is not text.
        assert!(!keyed_char_is_text(0, VK_PACKET));
        // The packet's real characters are.
        assert!(keyed_char_is_text('a' as usize, VK_PACKET));
        assert!(keyed_char_is_text(0xd83d, VK_PACKET));
        // A real key's NUL (Ctrl+2) stays that key's text, as before.
        assert!(keyed_char_is_text(0, VK_2));
        assert!(keyed_char_is_text(0, VK_A));
    }

    #[test]
    fn a_nul_between_the_halves_neither_types_nor_breaks_the_pair() {
        // `TranslateMessage` adds `WM_CHAR(0)` after a posted VK_PACKET key-down.
        assert_eq!(feed(&[0xd83d, 0x00, 0xde00], false), [NONE, NONE, s("😀")]);
        assert_eq!(feed(&[0x00, 0x61, 0x00], false), [NONE, s("a"), NONE]);
    }

    #[test]
    fn a_combining_mark_types_after_its_base() {
        assert_eq!(feed(&[0x65, 0x301], false), [s("e"), s("\u{301}")]);
    }

    #[test]
    fn control_characters_are_not_text() {
        for c in [0x08, 0x09, 0x0a, 0x0d, 0x1b, 0x7f, 0x00, 0x85] {
            assert_eq!(feed(&[c], false), [NONE], "U+{c:04X}");
        }
    }

    #[test]
    fn nothing_types_while_an_ime_composition_is_open() {
        assert_eq!(feed(&[0x61, 0xd83d, 0xde00], true), [NONE, NONE, NONE]);
        // A high half that arrived before the composition opened does not pair after it.
        let mut pending = None;
        assert_eq!(bare_char_text(&mut pending, 0xd83d, false), None);
        assert_eq!(bare_char_text(&mut pending, 0xde00, true), None);
        assert_eq!(bare_char_text(&mut pending, 0xde00, false), None);
    }
}

#[cfg(test)]
mod rune_posted_key_tests {
    //! What a posted key's `TranslateMessage` copy does, for each order of key messages. Each test
    //! replays the order through the same calls the key-down, keyed `WM_CHAR` and bare `WM_CHAR`
    //! handlers make, and counts the characters that type.
    use std::collections::VecDeque;
    use std::time::{Duration, Instant};

    use super::{bare_char_is_copy, note_key_down, note_keyed_text, Translated};

    const H: usize = 'h' as usize;
    const E: usize = 'e' as usize;
    const L: usize = 'l' as usize;
    // lParam: repeat count 1, scan code in bits 16-23 (as `TranslateMessage` copies it).
    fn lp(scan: isize) -> isize { 1 | (scan << 16) }

    /// The text a sequence types: keyed chars type with their key; a bare char types unless it is
    /// a copy of text its key already typed.
    struct Replay { list: VecDeque<Translated>, now: Instant, typed: String }
    impl Replay {
        fn new() -> Self { Self { list: VecDeque::new(), now: Instant::now(), typed: String::new() } }
        fn down(&mut self, lparam: isize) { note_key_down(&mut self.list, lparam, self.now); }
        fn keyed(&mut self, down: isize, ch: usize) { note_keyed_text(&mut self.list, down, ch); self.typed.push(char::from_u32(ch as u32).unwrap()); }
        fn bare(&mut self, ch: usize, lparam: isize) {
            if !bare_char_is_copy(&mut self.list, ch, lparam, self.now) { self.typed.push(char::from_u32(ch as u32).unwrap()); }
        }
        fn wait(&mut self, d: Duration) { self.now += d; }
    }

    #[test]
    fn hardware_order_types_each_char_once() {
        // down, its own char (posted before the key-up, which is input), up.
        let mut r = Replay::new();
        for (ch, scan) in [(H, 0x23), (E, 0x12), (L, 0x26), (L, 0x26)] { r.down(lp(scan)); r.keyed(lp(scan), ch); }
        assert_eq!(r.typed, "hell");
    }

    #[test]
    fn down_and_up_back_to_back_type_the_late_copy_once() {
        // The key's event takes no text (its key-up came first); its copy arrives bare.
        let mut r = Replay::new();
        r.down(lp(0x23));
        r.bare(H, lp(0x23));
        assert_eq!(r.typed, "h");
    }

    #[test]
    fn all_downs_then_all_ups_type_every_copy_once_in_order() {
        let mut r = Replay::new();
        for scan in [0x23, 0x12, 0x26, 0x26] { r.down(lp(scan)); }
        for (ch, scan) in [(H, 0x23), (E, 0x12), (L, 0x26), (L, 0x26)] { r.bare(ch, lp(scan)); }
        assert_eq!(r.typed, "hell");
    }

    #[test]
    fn down_char_up_does_not_type_the_copy_again() {
        // A program posts key-down, WM_CHAR and key-up together: the explicit char types with the
        // key; TranslateMessage's copy lands after the key-up (driver log, 02:58 run: `hhelloo`).
        let mut r = Replay::new();
        for (ch, scan) in [(H, 0x23), (E, 0x12), (L, 0x26), (L, 0x26)] { r.down(lp(scan)); r.keyed(lp(scan), ch); }
        for (ch, scan) in [(H, 0x23), (E, 0x12), (L, 0x26), (L, 0x26)] { r.bare(ch, lp(scan)); }
        assert_eq!(r.typed, "hell");
    }

    #[test]
    fn bare_text_from_a_program_types_as_before() {
        // Programs that post text alone post lParam 0 or 1: never a remembered key-down's.
        let mut r = Replay::new();
        r.down(lp(0x23));
        r.keyed(lp(0x23), H);
        for ch in [E, L, L] { r.bare(ch, 1); }
        r.bare(H, 0);
        assert_eq!(r.typed, "hellh");
    }

    #[test]
    fn with_nothing_remembered_every_bare_char_types() {
        // VK_PACKET and bare paths: no key-down was remembered (VK_PACKET is never noted).
        let mut r = Replay::new();
        r.bare(0xe9, 1);
        r.bare(H, lp(0x23));
        assert_eq!(r.typed, "éh");
    }

    #[test]
    fn a_held_key_s_repeats_type_one_char_each_and_nothing_is_dropped() {
        // Auto-repeat: the same scan code, bit 30 (previous state) set, each repeat with its own char.
        let rep = lp(0x26) | (1 << 30);
        let mut r = Replay::new();
        r.down(lp(0x26));
        r.keyed(lp(0x26), L);
        for _ in 0..5 { r.wait(Duration::from_millis(33)); r.down(rep); r.keyed(rep, L); }
        assert_eq!(r.typed, "llllll");
        // A program's bare text afterwards still types.
        r.bare(L, 1);
        assert_eq!(r.typed, "lllllll");
    }

    #[test]
    fn the_same_key_posted_twice_types_twice() {
        // down, up, down, up, then the two copies: each copy belongs to one press.
        let mut r = Replay::new();
        r.down(lp(0x26));
        r.down(lp(0x26));
        r.bare(L, lp(0x26));
        r.bare(L, lp(0x26));
        assert_eq!(r.typed, "ll");
        // And with explicit chars (down + char + up, twice): two l, no copies.
        let mut r = Replay::new();
        r.down(lp(0x26)); r.keyed(lp(0x26), L);
        r.down(lp(0x26)); r.keyed(lp(0x26), L);
        r.bare(L, lp(0x26));
        r.bare(L, lp(0x26));
        assert_eq!(r.typed, "ll");
    }

    #[test]
    fn a_stale_key_down_never_eats_later_text() {
        // An entry older than a second matches nothing: later bare text with the same lParam types.
        let mut r = Replay::new();
        r.down(lp(0x23));
        r.keyed(lp(0x23), H);
        r.wait(Duration::from_millis(1001));
        r.bare(H, lp(0x23));
        assert_eq!(r.typed, "hh");
        // A different character with that lParam is not the copy either.
        let mut r = Replay::new();
        r.down(lp(0x23));
        r.keyed(lp(0x23), H);
        r.bare(E, lp(0x23));
        assert_eq!(r.typed, "he");
    }

    #[test]
    fn a_real_key_s_entry_never_takes_a_later_posted_key_s_copy() {
        // A real H (its char keyed), then a program's H down + up with the same lParam inside the
        // second: the late copy belongs to the program's key, which typed nothing: it types.
        let mut r = Replay::new();
        r.down(lp(0x23));
        r.keyed(lp(0x23), H);
        r.wait(Duration::from_millis(200));
        r.down(lp(0x23));
        r.bare(H, lp(0x23));
        assert_eq!(r.typed, "hh");
    }

    #[test]
    fn a_burst_of_forty_posted_letters_types_each_once() {
        // down + char + up for forty letters, every copy after them: no typed entry is evicted.
        let letters: Vec<(usize, isize)> = (0..40).map(|i| ('a' as usize + i % 26, 0x10 + (i % 26) as isize)).collect();
        let mut r = Replay::new();
        for &(ch, scan) in &letters { r.down(lp(scan)); r.keyed(lp(scan), ch); }
        for &(ch, scan) in &letters { r.bare(ch, lp(scan)); }
        let want: String = letters.iter().map(|&(ch, _)| char::from_u32(ch as u32).unwrap()).collect();
        assert_eq!(r.typed, want);
    }

    #[test]
    fn at_most_two_hundred_fifty_six_key_downs_are_remembered() {
        let mut list = VecDeque::new();
        let now = Instant::now();
        for scan in 0..300 { note_key_down(&mut list, lp(scan), now); }
        assert_eq!(list.len(), 256);
        assert_eq!(list.front().map(|t| t.lparam), Some(lp(44)), "the oldest go first");
    }
}

#[cfg(test)]
mod rune_posted_key_handler_tests {
    //! The same orders as real messages through `KeyEventBuilder::process_message`: posted to this
    //! test thread's own queue, taken off it in order and handed to the handler with no window
    //! (`hwnd` 0, so `next_kbd_msg` peeks this thread's queue as it peeks the window's). The test
    //! posts `TranslateMessage`'s copy itself, where the driver log shows it: after the key-up,
    //! with the key-down's `lParam`.
    use std::mem::MaybeUninit;
    use std::ptr;

    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_PACKET;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        PeekMessageW, PostThreadMessageW, MSG, PM_NOREMOVE, PM_REMOVE, WM_CHAR, WM_KEYDOWN,
        WM_KEYUP, WM_KILLFOCUS,
    };

    use super::KeyEventBuilder;
    use crate::event::ElementState;
    use crate::platform_impl::platform::event_loop::ProcResult;

    const VK_H: usize = 0x48;
    const VK_E: usize = 0x45;
    const H: usize = 'h' as usize;
    const E: usize = 'e' as usize;
    fn lp(scan: isize) -> isize { 1 | (scan << 16) }
    fn up(scan: isize) -> isize { lp(scan) | (3 << 30) }

    /// Posts `messages` to this thread, then hands each to the handler in queue order; the text
    /// of every pressed key event, in order.
    fn feed(builder: &KeyEventBuilder, messages: &[(u32, usize, isize)]) -> String {
        let mut msg = MaybeUninit::<MSG>::zeroed();
        // SAFETY: plain Win32 calls on this thread's own queue; `msg` is written before it is read.
        unsafe {
            PeekMessageW(msg.as_mut_ptr(), ptr::null_mut(), 0, 0, PM_NOREMOVE);
            let thread = GetCurrentThreadId();
            for &(kind, wparam, lparam) in messages {
                assert_ne!(PostThreadMessageW(thread, kind, wparam, lparam), 0, "post {kind:#x}");
            }
            let mut typed = String::new();
            while PeekMessageW(msg.as_mut_ptr(), ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                let m = msg.assume_init_ref();
                let mut result = ProcResult::DefWindowProc(m.wParam);
                for ev in builder.process_message(ptr::null_mut(), m.message, m.wParam, m.lParam, false, &mut result) {
                    if ev.event.state == ElementState::Pressed {
                        typed.push_str(ev.event.text.as_deref().unwrap_or(""));
                    }
                }
            }
            typed
        }
    }

    #[test]
    fn down_char_up_then_the_copy_types_once() {
        let b = KeyEventBuilder::default();
        let typed = feed(&b, &[
            (WM_KEYDOWN, VK_H, lp(0x23)), (WM_CHAR, H, lp(0x23)), (WM_KEYUP, VK_H, up(0x23)),
            (WM_KEYDOWN, VK_E, lp(0x12)), (WM_CHAR, E, lp(0x12)), (WM_KEYUP, VK_E, up(0x12)),
            (WM_CHAR, H, lp(0x23)), (WM_CHAR, E, lp(0x12)),
        ]);
        assert_eq!(typed, "he", "the bare path consulted the list and dropped both copies");
    }

    #[test]
    fn down_up_then_the_copy_types_once() {
        let b = KeyEventBuilder::default();
        let typed = feed(&b, &[(WM_KEYDOWN, VK_H, lp(0x23)), (WM_KEYUP, VK_H, up(0x23)), (WM_CHAR, H, lp(0x23))]);
        assert_eq!(typed, "h");
    }

    #[test]
    fn a_real_key_then_a_posted_key_s_copy_types_twice() {
        // Hardware order (the char comes before the key-up), then a program's down + up + copy.
        let b = KeyEventBuilder::default();
        let typed = feed(&b, &[
            (WM_KEYDOWN, VK_H, lp(0x23)), (WM_CHAR, H, lp(0x23)), (WM_KEYUP, VK_H, up(0x23)),
            (WM_KEYDOWN, VK_H, lp(0x23)), (WM_KEYUP, VK_H, up(0x23)), (WM_CHAR, H, lp(0x23)),
        ]);
        assert_eq!(typed, "hh");
    }

    #[test]
    fn bare_text_from_a_program_types() {
        let b = KeyEventBuilder::default();
        assert_eq!(feed(&b, &[(WM_CHAR, H, 1), (WM_CHAR, E, 0)]), "he");
    }

    #[test]
    fn a_vk_packet_key_down_is_not_remembered() {
        let b = KeyEventBuilder::default();
        let typed = feed(&b, &[(WM_KEYDOWN, VK_PACKET as usize, 1), (WM_CHAR, 0xe9, 1), (WM_KEYUP, VK_PACKET as usize, up(0))]);
        assert_eq!(typed, "é");
        assert!(b.translated.lock().unwrap().is_empty());
    }

    #[test]
    fn focus_loss_forgets_every_key_down() {
        let b = KeyEventBuilder::default();
        feed(&b, &[(WM_KEYDOWN, VK_H, lp(0x23)), (WM_CHAR, H, lp(0x23)), (WM_KEYUP, VK_H, up(0x23))]);
        assert_eq!(b.translated.lock().unwrap().len(), 1);
        feed(&b, &[(WM_KILLFOCUS, 0, 0)]);
        assert!(b.translated.lock().unwrap().is_empty());
        // So a copy arriving after focus came back types as text.
        assert_eq!(feed(&b, &[(WM_CHAR, H, lp(0x23))]), "h");
    }

    const VK_L: usize = 0x4c;
    const VK_O: usize = 0x4f;
    const L: usize = 'l' as usize;
    const O: usize = 'o' as usize;

    #[test]
    fn an_earlier_key_s_copy_that_reaches_a_waiting_key_types_on_its_own() {
        // The order a driver's back-to-back down + up made (typing run 09:51, rep Aauto 1, was
        // `hllo`): E's event goes out with no text (its key-up came first); L's key-down waits for
        // a WM_CHAR, and E's copy arrives before L's own.
        let b = KeyEventBuilder::default();
        let typed = feed(&b, &[
            (WM_KEYDOWN, VK_H, lp(0x23)), (WM_CHAR, H, lp(0x23)), (WM_KEYUP, VK_H, up(0x23)),
            (WM_KEYDOWN, VK_E, lp(0x12)), (WM_KEYUP, VK_E, up(0x12)),
            (WM_KEYDOWN, VK_L, lp(0x26)), (WM_CHAR, E, lp(0x12)), (WM_CHAR, L, lp(0x26)), (WM_KEYUP, VK_L, up(0x26)),
        ]);
        assert_eq!(typed, "hel");
    }

    #[test]
    fn all_downs_then_all_ups_with_late_copies_type_every_letter_in_order() {
        // The order of rep A2 3 of the same run (was `heo`): both L key-downs go out with no text,
        // O's waits, and both L copies arrive before O's own character.
        let b = KeyEventBuilder::default();
        let typed = feed(&b, &[
            (WM_KEYDOWN, VK_H, lp(0x23)), (WM_CHAR, H, lp(0x23)),
            (WM_KEYDOWN, VK_E, lp(0x12)), (WM_CHAR, E, lp(0x12)),
            (WM_KEYDOWN, VK_L, lp(0x26)), (WM_KEYDOWN, VK_L, lp(0x26)), (WM_KEYDOWN, VK_O, lp(0x18)),
            (WM_CHAR, L, lp(0x26)), (WM_CHAR, L, lp(0x26)), (WM_CHAR, O, lp(0x18)),
            (WM_KEYUP, VK_H, up(0x23)), (WM_KEYUP, VK_E, up(0x12)), (WM_KEYUP, VK_L, up(0x26)),
            (WM_KEYUP, VK_L, up(0x26)), (WM_KEYUP, VK_O, up(0x18)),
        ]);
        assert_eq!(typed, "hello");
    }

    #[test]
    fn the_same_key_s_copy_reaching_its_own_next_press_still_types_twice() {
        // L down (no text, its up first), then L down again waiting: the first L's copy has the
        // waiting key's own lParam, so it joins that event; the second L's copy comes bare and types.
        let b = KeyEventBuilder::default();
        let typed = feed(&b, &[
            (WM_KEYDOWN, VK_L, lp(0x26)), (WM_KEYUP, VK_L, up(0x26)),
            (WM_KEYDOWN, VK_L, lp(0x26)), (WM_CHAR, L, lp(0x26)), (WM_KEYUP, VK_L, up(0x26)), (WM_CHAR, L, lp(0x26)),
        ]);
        assert_eq!(typed, "ll");
    }

    #[test]
    fn syskeydown_alt_f4_dispatches_press_repeat_and_release() {
        use crate::keyboard::{Key, KeyCode, NamedKey, PhysicalKey};
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_F4;
        use windows_sys::Win32::UI::WindowsAndMessaging::{WM_SYSKEYDOWN, WM_SYSKEYUP};

        const SC_F4: isize = 0x3E;
        const KF_ALTDOWN: isize = 1 << 29;
        const KF_REPEAT: isize = 1 << 30;
        const KF_UP: isize = 1 << 31;

        let b = KeyEventBuilder::default();
        let mut res = ProcResult::DefWindowProc(VK_F4 as usize);
        let press = b.process_message(ptr::null_mut(), WM_SYSKEYDOWN, VK_F4 as usize, (SC_F4 << 16) | KF_ALTDOWN | 1, false, &mut res);
        assert_eq!(press.len(), 1);
        assert_eq!(press[0].event.state, ElementState::Pressed);
        assert_eq!(press[0].event.physical_key, PhysicalKey::Code(KeyCode::F4));
        assert_eq!(press[0].event.logical_key, Key::Named(NamedKey::F4));
        assert!(!press[0].event.repeat);
        assert!(!press[0].is_synthetic);
        assert!(matches!(res, ProcResult::Value(0)));

        let repeat = b.process_message(ptr::null_mut(), WM_SYSKEYDOWN, VK_F4 as usize, (SC_F4 << 16) | KF_ALTDOWN | KF_REPEAT | 1, false, &mut res);
        assert_eq!(repeat.len(), 1);
        assert_eq!(repeat[0].event.state, ElementState::Pressed);
        assert!(repeat[0].event.repeat);

        let release = b.process_message(ptr::null_mut(), WM_SYSKEYUP, VK_F4 as usize, (SC_F4 << 16) | KF_ALTDOWN | KF_REPEAT | KF_UP | 1, false, &mut res);
        assert_eq!(release.len(), 1);
        assert_eq!(release[0].event.state, ElementState::Released);
        assert_eq!(release[0].event.physical_key, PhysicalKey::Code(KeyCode::F4));
    }
}

#[derive(Debug, Copy, Clone)]
struct KeyLParam {
    pub scancode: u8,
    pub extended: bool,

    /// This is `previous_state XOR transition_state`. See the lParam for WM_KEYDOWN and WM_KEYUP
    /// for further details.
    pub is_repeat: bool,
}

fn destructure_key_lparam(lparam: LPARAM) -> KeyLParam {
    let previous_state = (lparam >> 30) & 0x01;
    let transition_state = (lparam >> 31) & 0x01;
    KeyLParam {
        scancode: ((lparam >> 16) & 0xff) as u8,
        extended: ((lparam >> 24) & 0x01) != 0,
        is_repeat: (previous_state ^ transition_state) != 0,
    }
}

#[inline]
fn new_ex_scancode(scancode: u8, extended: bool) -> ExScancode {
    (scancode as u16) | (if extended { 0xe000 } else { 0 })
}

#[inline]
fn ex_scancode_from_lparam(lparam: LPARAM) -> ExScancode {
    let lparam = destructure_key_lparam(lparam);
    new_ex_scancode(lparam.scancode, lparam.extended)
}

/// Gets the keyboard state as reported by messages that have been removed from the event queue.
/// See also: get_async_kbd_state
fn get_kbd_state() -> [u8; 256] {
    unsafe {
        let mut kbd_state: MaybeUninit<[u8; 256]> = MaybeUninit::uninit();
        GetKeyboardState(kbd_state.as_mut_ptr() as *mut u8);
        kbd_state.assume_init()
    }
}

/// Gets the current keyboard state regardless of whether the corresponding keyboard events have
/// been removed from the event queue. See also: get_kbd_state
#[allow(clippy::uninit_assumed_init)]
fn get_async_kbd_state() -> [u8; 256] {
    unsafe {
        let mut kbd_state: [u8; 256] = [0; 256];
        for (vk, state) in kbd_state.iter_mut().enumerate() {
            let vk = vk as VIRTUAL_KEY;
            let async_state = GetAsyncKeyState(vk as i32);
            let is_down = (async_state & (1 << 15)) != 0;
            *state = if is_down { 0x80 } else { 0 };

            if matches!(vk, VK_CAPITAL | VK_NUMLOCK | VK_SCROLL) {
                // Toggle states aren't reported by `GetAsyncKeyState`
                let toggle_state = GetKeyState(vk as i32);
                let is_active = (toggle_state & 1) != 0;
                *state |= u8::from(is_active);
            }
        }
        kbd_state
    }
}

/// On windows, AltGr == Ctrl + Alt
///
/// Due to this equivalence, the system generates a fake Ctrl key-press (and key-release) preceding
/// every AltGr key-press (and key-release). We check if the current event is a Ctrl event and if
/// the next event is a right Alt (AltGr) event. If this is the case, the current event must be the
/// fake Ctrl event.
fn is_current_fake(curr_info: &PartialKeyEventInfo, next_msg: MSG, layout: &Layout) -> bool {
    let curr_is_ctrl =
        matches!(curr_info.logical_key, PartialLogicalKey::This(Key::Named(NamedKey::Control)));
    if layout.has_alt_graph {
        let next_code = ex_scancode_from_lparam(next_msg.lParam);
        let next_is_altgr = next_code == 0xe038; // 0xE038 is right alt
        if curr_is_ctrl && next_is_altgr {
            return true;
        }
    }
    false
}

enum PendingMessage<T> {
    Incomplete,
    Complete(T),
}
struct IdentifiedPendingMessage<T> {
    token: PendingMessageToken,
    msg: PendingMessage<T>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingMessageToken(u32);

/// While processing keyboard events, we sometimes need
/// to call `PeekMessageW` (`next_msg`). But `PeekMessageW`
/// can also call the event handler, which means that the new event
/// gets processed before finishing to process the one that came before.
///
/// This would mean that the application receives events in the wrong order.
/// To avoid this, we keep track whether we are in the middle of processing
/// an event. Such an event is an "incomplete pending event". A
/// "complete pending event" is one that has already finished processing, but
/// hasn't been dispatched to the application because there still are incomplete
/// pending events that came before it.
///
/// When we finish processing an event, we call `complete_pending`,
/// which returns an empty array if there are incomplete pending events, but
/// if all pending events are complete, then it returns all pending events in
/// the order they were encountered. These can then be dispatched to the application
pub struct PendingEventQueue<T> {
    pending: Mutex<Vec<IdentifiedPendingMessage<T>>>,
    next_id: AtomicU32,
}
impl<T> PendingEventQueue<T> {
    /// Add a new pending event to the "pending queue"
    pub fn add_pending(&self) -> PendingMessageToken {
        let token = self.next_token();
        let mut pending = self.pending.lock().unwrap();
        pending.push(IdentifiedPendingMessage { token, msg: PendingMessage::Incomplete });
        token
    }

    /// Returns all finished pending events
    ///
    /// If the return value is non empty, it's guaranteed to contain `msg`
    ///
    /// See also: `add_pending`
    pub fn complete_pending(&self, token: PendingMessageToken, msg: T) -> Vec<T> {
        let mut pending = self.pending.lock().unwrap();
        let mut target_is_first = false;
        for (i, pending_msg) in pending.iter_mut().enumerate() {
            if pending_msg.token == token {
                pending_msg.msg = PendingMessage::Complete(msg);
                if i == 0 {
                    target_is_first = true;
                }
                break;
            }
        }
        if target_is_first {
            // If the message that we just finished was the first one in the pending queue,
            // then we can empty the queue, and dispatch all of the messages.
            Self::drain_pending(&mut *pending)
        } else {
            Vec::new()
        }
    }

    pub fn complete_multi(&self, msgs: Vec<T>) -> Vec<T> {
        let mut pending = self.pending.lock().unwrap();
        if pending.is_empty() {
            return msgs;
        }
        pending.reserve(msgs.len());
        for msg in msgs {
            pending.push(IdentifiedPendingMessage {
                token: self.next_token(),
                msg: PendingMessage::Complete(msg),
            });
        }
        Vec::new()
    }

    /// Returns all finished pending events
    ///
    /// It's safe to call this even if the element isn't in the list anymore
    ///
    /// See also: `add_pending`
    pub fn remove_pending(&self, token: PendingMessageToken) -> Vec<T> {
        let mut pending = self.pending.lock().unwrap();
        let mut was_first = false;
        if let Some(m) = pending.first() {
            if m.token == token {
                was_first = true;
            }
        }
        pending.retain(|m| m.token != token);
        if was_first {
            Self::drain_pending(&mut *pending)
        } else {
            Vec::new()
        }
    }

    fn drain_pending(pending: &mut Vec<IdentifiedPendingMessage<T>>) -> Vec<T> {
        pending
            .drain(..)
            .map(|m| match m.msg {
                PendingMessage::Complete(msg) => msg,
                PendingMessage::Incomplete => {
                    panic!(
                        "Found an incomplete pending message when collecting messages. This \
                         indicates a bug in winit."
                    )
                },
            })
            .collect()
    }

    fn next_token(&self) -> PendingMessageToken {
        // It's okay for the u32 to overflow here. Yes, that could mean
        // that two different messages have the same token,
        // but that would only happen after having about 4 billion
        // messages sitting in the pending queue.
        //
        // In that case, having two identical tokens is the least of your concerns.
        let id = self.next_id.fetch_add(1, Relaxed);
        PendingMessageToken(id)
    }
}
impl<T> Default for PendingEventQueue<T> {
    fn default() -> Self {
        PendingEventQueue { pending: Mutex::new(Vec::new()), next_id: AtomicU32::new(0) }
    }
}

/// WARNING: Due to using PeekMessage, the event handler
/// function may get called during this function.
/// (Re-entrance to the event handler)
///
/// This can cause a deadlock if calling this function
/// while having a mutex locked.
///
/// It can also cause code to get executed in a surprising order.
pub fn next_kbd_msg(hwnd: HWND) -> Option<MSG> {
    unsafe {
        let mut next_msg = MaybeUninit::uninit();
        let peek_retval =
            PeekMessageW(next_msg.as_mut_ptr(), hwnd, WM_KEYFIRST, WM_KEYLAST, PM_NOREMOVE);
        (peek_retval != 0).then(|| next_msg.assume_init())
    }
}

fn get_location(scancode: ExScancode, hkl: HKL) -> KeyLocation {
    const ABNT_C2: VIRTUAL_KEY = VK_ABNT_C2 as VIRTUAL_KEY;

    let extension = 0xe000;
    let extended = (scancode & extension) == extension;
    let vkey = unsafe { MapVirtualKeyExW(scancode as u32, MAPVK_VSC_TO_VK_EX, hkl) as VIRTUAL_KEY };

    // Use the native VKEY and the extended flag to cover most cases
    // This is taken from the `druid` GUI library, specifically
    // druid-shell/src/platform/windows/keyboard.rs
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
        },
        VK_NUMPAD0 | VK_NUMPAD1 | VK_NUMPAD2 | VK_NUMPAD3 | VK_NUMPAD4 | VK_NUMPAD5
        | VK_NUMPAD6 | VK_NUMPAD7 | VK_NUMPAD8 | VK_NUMPAD9 | VK_DECIMAL | VK_DIVIDE
        | VK_MULTIPLY | VK_SUBTRACT | VK_ADD | ABNT_C2 => KeyLocation::Numpad,
        _ => KeyLocation::Standard,
    }
}

pub(crate) fn physicalkey_to_scancode(physical_key: PhysicalKey) -> Option<u32> {
    // See `scancode_to_physicalkey` for more info

    let hkl = unsafe { GetKeyboardLayout(0) };

    let primary_lang_id = primarylangid(loword(hkl as usize as u32));
    let is_korean = primary_lang_id as u32 == LANG_KOREAN;

    let code = match physical_key {
        PhysicalKey::Code(code) => code,
        PhysicalKey::Unidentified(code) => {
            return match code {
                NativeKeyCode::Windows(scancode) => Some(scancode as u32),
                _ => None,
            };
        },
    };

    match code {
        KeyCode::Backquote => Some(0x0029),
        KeyCode::Backslash => Some(0x002b),
        KeyCode::Backspace => Some(0x000e),
        KeyCode::BracketLeft => Some(0x001a),
        KeyCode::BracketRight => Some(0x001b),
        KeyCode::Comma => Some(0x0033),
        KeyCode::Digit0 => Some(0x000b),
        KeyCode::Digit1 => Some(0x0002),
        KeyCode::Digit2 => Some(0x0003),
        KeyCode::Digit3 => Some(0x0004),
        KeyCode::Digit4 => Some(0x0005),
        KeyCode::Digit5 => Some(0x0006),
        KeyCode::Digit6 => Some(0x0007),
        KeyCode::Digit7 => Some(0x0008),
        KeyCode::Digit8 => Some(0x0009),
        KeyCode::Digit9 => Some(0x000a),
        KeyCode::Equal => Some(0x000d),
        KeyCode::IntlBackslash => Some(0x0056),
        KeyCode::IntlRo => Some(0x0073),
        KeyCode::IntlYen => Some(0x007d),
        KeyCode::KeyA => Some(0x001e),
        KeyCode::KeyB => Some(0x0030),
        KeyCode::KeyC => Some(0x002e),
        KeyCode::KeyD => Some(0x0020),
        KeyCode::KeyE => Some(0x0012),
        KeyCode::KeyF => Some(0x0021),
        KeyCode::KeyG => Some(0x0022),
        KeyCode::KeyH => Some(0x0023),
        KeyCode::KeyI => Some(0x0017),
        KeyCode::KeyJ => Some(0x0024),
        KeyCode::KeyK => Some(0x0025),
        KeyCode::KeyL => Some(0x0026),
        KeyCode::KeyM => Some(0x0032),
        KeyCode::KeyN => Some(0x0031),
        KeyCode::KeyO => Some(0x0018),
        KeyCode::KeyP => Some(0x0019),
        KeyCode::KeyQ => Some(0x0010),
        KeyCode::KeyR => Some(0x0013),
        KeyCode::KeyS => Some(0x001f),
        KeyCode::KeyT => Some(0x0014),
        KeyCode::KeyU => Some(0x0016),
        KeyCode::KeyV => Some(0x002f),
        KeyCode::KeyW => Some(0x0011),
        KeyCode::KeyX => Some(0x002d),
        KeyCode::KeyY => Some(0x0015),
        KeyCode::KeyZ => Some(0x002c),
        KeyCode::Minus => Some(0x000c),
        KeyCode::Period => Some(0x0034),
        KeyCode::Quote => Some(0x0028),
        KeyCode::Semicolon => Some(0x0027),
        KeyCode::Slash => Some(0x0035),
        KeyCode::AltLeft => Some(0x0038),
        KeyCode::AltRight => Some(0xe038),
        KeyCode::CapsLock => Some(0x003a),
        KeyCode::ContextMenu => Some(0xe05d),
        KeyCode::ControlLeft => Some(0x001d),
        KeyCode::ControlRight => Some(0xe01d),
        KeyCode::Enter => Some(0x001c),
        KeyCode::SuperLeft => Some(0xe05b),
        KeyCode::SuperRight => Some(0xe05c),
        KeyCode::ShiftLeft => Some(0x002a),
        KeyCode::ShiftRight => Some(0x0036),
        KeyCode::Space => Some(0x0039),
        KeyCode::Tab => Some(0x000f),
        KeyCode::Convert => Some(0x0079),
        KeyCode::Lang1 => {
            if is_korean {
                Some(0xe0f2)
            } else {
                Some(0x0072)
            }
        },
        KeyCode::Lang2 => {
            if is_korean {
                Some(0xe0f1)
            } else {
                Some(0x0071)
            }
        },
        KeyCode::KanaMode => Some(0x0070),
        KeyCode::NonConvert => Some(0x007b),
        KeyCode::Delete => Some(0xe053),
        KeyCode::End => Some(0xe04f),
        KeyCode::Home => Some(0xe047),
        KeyCode::Insert => Some(0xe052),
        KeyCode::PageDown => Some(0xe051),
        KeyCode::PageUp => Some(0xe049),
        KeyCode::ArrowDown => Some(0xe050),
        KeyCode::ArrowLeft => Some(0xe04b),
        KeyCode::ArrowRight => Some(0xe04d),
        KeyCode::ArrowUp => Some(0xe048),
        KeyCode::NumLock => Some(0xe045),
        KeyCode::Numpad0 => Some(0x0052),
        KeyCode::Numpad1 => Some(0x004f),
        KeyCode::Numpad2 => Some(0x0050),
        KeyCode::Numpad3 => Some(0x0051),
        KeyCode::Numpad4 => Some(0x004b),
        KeyCode::Numpad5 => Some(0x004c),
        KeyCode::Numpad6 => Some(0x004d),
        KeyCode::Numpad7 => Some(0x0047),
        KeyCode::Numpad8 => Some(0x0048),
        KeyCode::Numpad9 => Some(0x0049),
        KeyCode::NumpadAdd => Some(0x004e),
        KeyCode::NumpadComma => Some(0x007e),
        KeyCode::NumpadDecimal => Some(0x0053),
        KeyCode::NumpadDivide => Some(0xe035),
        KeyCode::NumpadEnter => Some(0xe01c),
        KeyCode::NumpadEqual => Some(0x0059),
        KeyCode::NumpadMultiply => Some(0x0037),
        KeyCode::NumpadSubtract => Some(0x004a),
        KeyCode::Escape => Some(0x0001),
        KeyCode::F1 => Some(0x003b),
        KeyCode::F2 => Some(0x003c),
        KeyCode::F3 => Some(0x003d),
        KeyCode::F4 => Some(0x003e),
        KeyCode::F5 => Some(0x003f),
        KeyCode::F6 => Some(0x0040),
        KeyCode::F7 => Some(0x0041),
        KeyCode::F8 => Some(0x0042),
        KeyCode::F9 => Some(0x0043),
        KeyCode::F10 => Some(0x0044),
        KeyCode::F11 => Some(0x0057),
        KeyCode::F12 => Some(0x0058),
        KeyCode::F13 => Some(0x0064),
        KeyCode::F14 => Some(0x0065),
        KeyCode::F15 => Some(0x0066),
        KeyCode::F16 => Some(0x0067),
        KeyCode::F17 => Some(0x0068),
        KeyCode::F18 => Some(0x0069),
        KeyCode::F19 => Some(0x006a),
        KeyCode::F20 => Some(0x006b),
        KeyCode::F21 => Some(0x006c),
        KeyCode::F22 => Some(0x006d),
        KeyCode::F23 => Some(0x006e),
        KeyCode::F24 => Some(0x0076),
        KeyCode::PrintScreen => Some(0xe037),
        // KeyCode::PrintScreen => Some(0x0054), // Alt + PrintScreen
        KeyCode::ScrollLock => Some(0x0046),
        KeyCode::Pause => Some(0x0045),
        // KeyCode::Pause => Some(0xE046), // Ctrl + Pause
        KeyCode::BrowserBack => Some(0xe06a),
        KeyCode::BrowserFavorites => Some(0xe066),
        KeyCode::BrowserForward => Some(0xe069),
        KeyCode::BrowserHome => Some(0xe032),
        KeyCode::BrowserRefresh => Some(0xe067),
        KeyCode::BrowserSearch => Some(0xe065),
        KeyCode::BrowserStop => Some(0xe068),
        KeyCode::LaunchApp1 => Some(0xe06b),
        KeyCode::LaunchApp2 => Some(0xe021),
        KeyCode::LaunchMail => Some(0xe06c),
        KeyCode::MediaPlayPause => Some(0xe022),
        KeyCode::MediaSelect => Some(0xe06d),
        KeyCode::MediaStop => Some(0xe024),
        KeyCode::MediaTrackNext => Some(0xe019),
        KeyCode::MediaTrackPrevious => Some(0xe010),
        KeyCode::Power => Some(0xe05e),
        KeyCode::AudioVolumeDown => Some(0xe02e),
        KeyCode::AudioVolumeMute => Some(0xe020),
        KeyCode::AudioVolumeUp => Some(0xe030),
        _ => None,
    }
}

pub(crate) fn scancode_to_physicalkey(scancode: u32) -> PhysicalKey {
    // See: https://www.win.tue.nl/~aeb/linux/kbd/scancodes-1.html
    // and: https://www.w3.org/TR/uievents-code/
    // and: The widget/NativeKeyToDOMCodeName.h file in the firefox source

    PhysicalKey::Code(match scancode {
        0x0029 => KeyCode::Backquote,
        0x002b => KeyCode::Backslash,
        0x000e => KeyCode::Backspace,
        0x001a => KeyCode::BracketLeft,
        0x001b => KeyCode::BracketRight,
        0x0033 => KeyCode::Comma,
        0x000b => KeyCode::Digit0,
        0x0002 => KeyCode::Digit1,
        0x0003 => KeyCode::Digit2,
        0x0004 => KeyCode::Digit3,
        0x0005 => KeyCode::Digit4,
        0x0006 => KeyCode::Digit5,
        0x0007 => KeyCode::Digit6,
        0x0008 => KeyCode::Digit7,
        0x0009 => KeyCode::Digit8,
        0x000a => KeyCode::Digit9,
        0x000d => KeyCode::Equal,
        0x0056 => KeyCode::IntlBackslash,
        0x0073 => KeyCode::IntlRo,
        0x007d => KeyCode::IntlYen,
        0x001e => KeyCode::KeyA,
        0x0030 => KeyCode::KeyB,
        0x002e => KeyCode::KeyC,
        0x0020 => KeyCode::KeyD,
        0x0012 => KeyCode::KeyE,
        0x0021 => KeyCode::KeyF,
        0x0022 => KeyCode::KeyG,
        0x0023 => KeyCode::KeyH,
        0x0017 => KeyCode::KeyI,
        0x0024 => KeyCode::KeyJ,
        0x0025 => KeyCode::KeyK,
        0x0026 => KeyCode::KeyL,
        0x0032 => KeyCode::KeyM,
        0x0031 => KeyCode::KeyN,
        0x0018 => KeyCode::KeyO,
        0x0019 => KeyCode::KeyP,
        0x0010 => KeyCode::KeyQ,
        0x0013 => KeyCode::KeyR,
        0x001f => KeyCode::KeyS,
        0x0014 => KeyCode::KeyT,
        0x0016 => KeyCode::KeyU,
        0x002f => KeyCode::KeyV,
        0x0011 => KeyCode::KeyW,
        0x002d => KeyCode::KeyX,
        0x0015 => KeyCode::KeyY,
        0x002c => KeyCode::KeyZ,
        0x000c => KeyCode::Minus,
        0x0034 => KeyCode::Period,
        0x0028 => KeyCode::Quote,
        0x0027 => KeyCode::Semicolon,
        0x0035 => KeyCode::Slash,
        0x0038 => KeyCode::AltLeft,
        0xe038 => KeyCode::AltRight,
        0x003a => KeyCode::CapsLock,
        0xe05d => KeyCode::ContextMenu,
        0x001d => KeyCode::ControlLeft,
        0xe01d => KeyCode::ControlRight,
        0x001c => KeyCode::Enter,
        0xe05b => KeyCode::SuperLeft,
        0xe05c => KeyCode::SuperRight,
        0x002a => KeyCode::ShiftLeft,
        0x0036 => KeyCode::ShiftRight,
        0x0039 => KeyCode::Space,
        0x000f => KeyCode::Tab,
        0x0079 => KeyCode::Convert,
        0x0072 => KeyCode::Lang1, // for non-Korean layout
        0xe0f2 => KeyCode::Lang1, // for Korean layout
        0x0071 => KeyCode::Lang2, // for non-Korean layout
        0xe0f1 => KeyCode::Lang2, // for Korean layout
        0x0070 => KeyCode::KanaMode,
        0x007b => KeyCode::NonConvert,
        0xe053 => KeyCode::Delete,
        0xe04f => KeyCode::End,
        0xe047 => KeyCode::Home,
        0xe052 => KeyCode::Insert,
        0xe051 => KeyCode::PageDown,
        0xe049 => KeyCode::PageUp,
        0xe050 => KeyCode::ArrowDown,
        0xe04b => KeyCode::ArrowLeft,
        0xe04d => KeyCode::ArrowRight,
        0xe048 => KeyCode::ArrowUp,
        0xe045 => KeyCode::NumLock,
        0x0052 => KeyCode::Numpad0,
        0x004f => KeyCode::Numpad1,
        0x0050 => KeyCode::Numpad2,
        0x0051 => KeyCode::Numpad3,
        0x004b => KeyCode::Numpad4,
        0x004c => KeyCode::Numpad5,
        0x004d => KeyCode::Numpad6,
        0x0047 => KeyCode::Numpad7,
        0x0048 => KeyCode::Numpad8,
        0x0049 => KeyCode::Numpad9,
        0x004e => KeyCode::NumpadAdd,
        0x007e => KeyCode::NumpadComma,
        0x0053 => KeyCode::NumpadDecimal,
        0xe035 => KeyCode::NumpadDivide,
        0xe01c => KeyCode::NumpadEnter,
        0x0059 => KeyCode::NumpadEqual,
        0x0037 => KeyCode::NumpadMultiply,
        0x004a => KeyCode::NumpadSubtract,
        0x0001 => KeyCode::Escape,
        0x003b => KeyCode::F1,
        0x003c => KeyCode::F2,
        0x003d => KeyCode::F3,
        0x003e => KeyCode::F4,
        0x003f => KeyCode::F5,
        0x0040 => KeyCode::F6,
        0x0041 => KeyCode::F7,
        0x0042 => KeyCode::F8,
        0x0043 => KeyCode::F9,
        0x0044 => KeyCode::F10,
        0x0057 => KeyCode::F11,
        0x0058 => KeyCode::F12,
        0x0064 => KeyCode::F13,
        0x0065 => KeyCode::F14,
        0x0066 => KeyCode::F15,
        0x0067 => KeyCode::F16,
        0x0068 => KeyCode::F17,
        0x0069 => KeyCode::F18,
        0x006a => KeyCode::F19,
        0x006b => KeyCode::F20,
        0x006c => KeyCode::F21,
        0x006d => KeyCode::F22,
        0x006e => KeyCode::F23,
        0x0076 => KeyCode::F24,
        0xe037 => KeyCode::PrintScreen,
        0x0054 => KeyCode::PrintScreen, // Alt + PrintScreen
        0x0046 => KeyCode::ScrollLock,
        0x0045 => KeyCode::Pause,
        0xe046 => KeyCode::Pause, // Ctrl + Pause
        0xe06a => KeyCode::BrowserBack,
        0xe066 => KeyCode::BrowserFavorites,
        0xe069 => KeyCode::BrowserForward,
        0xe032 => KeyCode::BrowserHome,
        0xe067 => KeyCode::BrowserRefresh,
        0xe065 => KeyCode::BrowserSearch,
        0xe068 => KeyCode::BrowserStop,
        0xe06b => KeyCode::LaunchApp1,
        0xe021 => KeyCode::LaunchApp2,
        0xe06c => KeyCode::LaunchMail,
        0xe022 => KeyCode::MediaPlayPause,
        0xe06d => KeyCode::MediaSelect,
        0xe024 => KeyCode::MediaStop,
        0xe019 => KeyCode::MediaTrackNext,
        0xe010 => KeyCode::MediaTrackPrevious,
        0xe05e => KeyCode::Power,
        0xe02e => KeyCode::AudioVolumeDown,
        0xe020 => KeyCode::AudioVolumeMute,
        0xe030 => KeyCode::AudioVolumeUp,
        _ => return PhysicalKey::Unidentified(NativeKeyCode::Windows(scancode as u16)),
    })
}
