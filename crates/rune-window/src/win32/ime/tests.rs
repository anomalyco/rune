//! Deterministic live-HWND regression tests for Win32 IME disable teardown and subsequent bare
//! `WM_CHAR` / split UTF-16 surrogate delivery.

use std::cell::{Cell, RefCell};
use std::ptr;
use std::rc::Rc;
use std::sync::Arc;

use rune_win32::Win32::Foundation::HWND;
use rune_win32::Win32::System::Threading::GetCurrentThreadId;
use rune_win32::Win32::UI::Input::Ime::{
    ATTR_INPUT, ATTR_TARGET_CONVERTED, CS_NOMOVECARET, GCS_COMPATTR, GCS_COMPSTR, GCS_CURSORPOS,
    IMN_OPENCANDIDATE,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, SendMessageW,
    TranslateMessage, WM_CHAR, WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION,
};

use crate::backend::WindowBackend;
use crate::event::{ElementState, Ime, WindowEvent};
use crate::keyboard::{Key, SmolStr};
use crate::window::WindowAttributes;

use super::super::event_loop::{
    EventLoopRunner, InternalEvent, Win32ActiveLoop, close_exec_queue, create_event_target_window,
    insert_event_target_window_data, new_exec_queue,
};
use super::super::hooks::with_live_window;
use super::super::ignore;
use super::super::state::ImeState;
use super::super::window::Win32Window;
use super::{
    CANDIDATE_STATES, ImeContext, is_korean_hkl, normalize_composition_cursor,
    resolve_composition_cursor, should_query_composition_cursor,
};

struct ImeTestLoop {
    active: Win32ActiveLoop,
    hwnds: Vec<HWND>,
}

impl ImeTestLoop {
    fn new() -> Self {
        // SAFETY: `GetCurrentThreadId` takes no arguments.
        let thread_id = unsafe { GetCurrentThreadId() };
        let thread_msg_target = create_event_target_window();
        let runner_shared = Rc::new(EventLoopRunner::new());
        let exec_tasks = new_exec_queue();
        insert_event_target_window_data(
            thread_msg_target,
            Rc::clone(&runner_shared),
            Arc::clone(&exec_tasks),
        );
        let active = Win32ActiveLoop { thread_id, thread_msg_target, runner_shared, exec_tasks };
        Self { active, hwnds: Vec::new() }
    }

    fn create_window(&mut self) -> Win32Window {
        let win = Win32Window::new(
            &self.active,
            WindowAttributes::default().with_visible(false).with_active(false),
        )
        .expect("live Win32 test window creation failed");
        self.hwnds.push(win.hwnd());
        win
    }

    fn pump_messages(&self) {
        let mut msg = MSG::default();
        // SAFETY: drains all currently queued messages on this test thread without blocking.
        unsafe {
            while PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                ignore(TranslateMessage(&msg));
                DispatchMessageW(&msg);
            }
        }
    }
}

impl Drop for ImeTestLoop {
    fn drop(&mut self) {
        self.pump_messages();
        close_exec_queue(&self.active.exec_tasks);
        for hwnd in self.hwnds.drain(..) {
            // SAFETY: destroys any live test HWND owned by this thread.
            ignore(unsafe { DestroyWindow(hwnd) });
        }
        // SAFETY: destroys the isolated helper target HWND owned by this thread.
        ignore(unsafe { DestroyWindow(self.active.thread_msg_target) });
        self.pump_messages();
    }
}

struct HandlerGuard<'a>(&'a EventLoopRunner);
impl Drop for HandlerGuard<'_> {
    fn drop(&mut self) {
        self.0.clear_event_handler();
    }
}

#[test]
fn set_ime_allowed_false_from_enabled_and_preedit_resets_state_and_allows_bare_char() {
    let mut lp = ImeTestLoop::new();
    let win = lp.create_window();
    let hwnd = win.hwnd();
    lp.pump_messages();
    lp.active.runner_shared.reset_runner();

    let ime_events = RefCell::new(Vec::<Ime>::new());
    let key_events = RefCell::new(Vec::<(ElementState, Key, Option<String>)>::new());
    let all_unlocked = Cell::new(true);
    let _guard = HandlerGuard(&lp.active.runner_shared);
    // SAFETY: `_guard` clears the handler before any borrowed local drops.
    unsafe {
        lp.active.runner_shared.set_event_handler(|event| {
            if let InternalEvent::WindowEvent { event, .. } = event {
                match event {
                    WindowEvent::Ime(ime) => {
                        let unlocked = with_live_window(hwnd as isize, |wd| {
                            wd.window_state.try_lock().is_ok()
                        })
                        .unwrap_or(false);
                        if !unlocked {
                            all_unlocked.set(false);
                        }
                        ime_events.borrow_mut().push(ime);
                    }
                    WindowEvent::KeyboardInput { event, .. } => {
                        key_events.borrow_mut().push((
                            event.state,
                            event.logical_key,
                            event.text.map(|s| s.as_str().to_owned()),
                        ));
                    }
                    _ => {}
                }
            }
        });
    }

    // Disabling from `ImeState::Enabled` emits `Ime::Disabled` once and resets `ime_state`.
    win.set_ime_allowed(true);
    // SAFETY: dispatches `WM_IME_STARTCOMPOSITION` with scalar `(0, 0)` on this thread's live HWND.
    ignore(unsafe { SendMessageW(hwnd, WM_IME_STARTCOMPOSITION, 0, 0) });
    assert_eq!(win.window_state_lock().ime_state, ImeState::Enabled);
    ime_events.borrow_mut().clear();

    win.set_ime_allowed(false);
    assert!(!win.window_state_lock().ime_allowed);
    assert_eq!(win.window_state_lock().ime_state, ImeState::Disabled);
    assert_eq!(ime_events.borrow().as_slice(), [Ime::Disabled]);

    // Repeat disable and late `WM_IME_ENDCOMPOSITION` emit no duplicate `Ime::Disabled`.
    ime_events.borrow_mut().clear();
    win.set_ime_allowed(false);
    // SAFETY: dispatches `WM_IME_ENDCOMPOSITION` with scalar `(0, 0)` on this thread's live HWND.
    ignore(unsafe { SendMessageW(hwnd, WM_IME_ENDCOMPOSITION, 0, 0) });
    assert!(ime_events.borrow().is_empty());

    // Disabling from `ImeState::Preedit` emits `[Preedit("", None), Disabled]` and unblocks bare
    // `WM_CHAR` delivery (including split UTF-16 emoji surrogate pairs).
    win.set_ime_allowed(true);
    win.window_state_lock().ime_state = ImeState::Preedit;
    key_events.borrow_mut().clear();
    // SAFETY: dispatches bare `WM_CHAR` with scalar `(code_unit, repeat=1)` on this thread's HWND.
    ignore(unsafe { SendMessageW(hwnd, WM_CHAR, 'x' as usize, 1) });
    assert!(
        key_events.borrow().is_empty(),
        "bare WM_CHAR must stay suppressed while IME is in Preedit"
    );

    ime_events.borrow_mut().clear();
    win.set_ime_allowed(false);
    assert!(!win.window_state_lock().ime_allowed);
    assert_eq!(win.window_state_lock().ime_state, ImeState::Disabled);
    assert_eq!(ime_events.borrow().as_slice(), [Ime::Preedit(String::new(), None), Ime::Disabled]);

    // SAFETY: dispatches split UTF-16 surrogate pair for U+1F600 (`😀`) followed by ASCII `'z'`.
    unsafe {
        ignore(SendMessageW(hwnd, WM_CHAR, 0xD83D, 1));
        ignore(SendMessageW(hwnd, WM_CHAR, 0xDE00, 1));
        ignore(SendMessageW(hwnd, WM_CHAR, 'z' as usize, 1));
    }
    assert_eq!(
        key_events.borrow().as_slice(),
        [
            (
                ElementState::Pressed,
                Key::Character(SmolStr::new("😀")),
                Some("😀".to_owned()),
            ),
            (
                ElementState::Pressed,
                Key::Character(SmolStr::new("z")),
                Some("z".to_owned()),
            ),
        ]
    );
    assert!(all_unlocked.get(), "WindowState lock must not be held during Ime event emission");
    assert!(lp.active.runner_shared.take_panic_error().is_ok());
}

#[test]
fn candidate_states_fxhashmap_isolates_windows_and_cleans_up_on_remove() {
    let mut lp = ImeTestLoop::new();
    let w1 = lp.create_window();
    let w2 = lp.create_window();
    let h1 = w1.hwnd();
    let h2 = w2.hwnd();
    assert_ne!(h1, h2);

    ImeContext::remove_window_state(h1);
    ImeContext::remove_window_state(h2);
    CANDIDATE_STATES.with(|states| {
        let mut map = states.borrow_mut();
        assert_eq!(
            map.entry(h1 as isize).or_default().on_ime_notify(IMN_OPENCANDIDATE, 0b0011),
            None
        );
        assert_eq!(
            map.entry(h2 as isize).or_default().on_ime_notify(IMN_OPENCANDIDATE, 0b1000),
            None
        );
        assert_eq!(map.get(&(h1 as isize)).map(|s| s.open_mask()), Some(0b0011));
        assert_eq!(map.get(&(h2 as isize)).map(|s| s.open_mask()), Some(0b1000));
    });

    ImeContext::on_end_composition(h1);
    CANDIDATE_STATES.with(|states| {
        let map = states.borrow();
        assert_eq!(map.get(&(h1 as isize)).map(|s| s.open_mask()), Some(0));
        assert_eq!(map.get(&(h2 as isize)).map(|s| s.open_mask()), Some(0b1000));
    });

    ImeContext::on_end_composition(ptr::null_mut());
    ImeContext::remove_window_state(ptr::null_mut());
    ImeContext::remove_window_state(h1);
    CANDIDATE_STATES.with(|states| {
        let map = states.borrow();
        assert!(!map.contains_key(&(h1 as isize)));
        assert_eq!(map.get(&(h2 as isize)).map(|s| s.open_mask()), Some(0b1000));
    });

    ImeContext::remove_window_state(h2);
    CANDIDATE_STATES.with(|states| {
        assert!(!states.borrow().contains_key(&(h2 as isize)));
    });
}

#[test]
fn korean_ime_places_fallback_cursor_at_preedit_end() {
    for hkl in [0x0412_0412usize, 0xE020_0412, 0xE001_0412, 0x0409_0412] {
        assert!(is_korean_hkl(hkl), "expected Korean HKL for {hkl:#x}");
    }
    for hkl in [0x0usize, 0x0409_0409, 0x0411_0411, 0xE001_0411, 0x0804_0804, 0x0404_0404, 0x0412_0409] {
        assert!(!is_korean_hkl(hkl), "expected non-Korean HKL for {hkl:#x}");
    }

    let syllable = "네";
    let no_move_only = (GCS_COMPSTR | GCS_COMPATTR | CS_NOMOVECARET) as isize;
    let no_move_with_pos = (GCS_COMPSTR | GCS_COMPATTR | GCS_CURSORPOS | CS_NOMOVECARET) as isize;
    let with_pos = (GCS_COMPSTR | GCS_COMPATTR | GCS_CURSORPOS) as isize;
    let str_and_attr = (GCS_COMPSTR | GCS_COMPATTR) as isize;

    // Korean HKL skips GCS_CURSORPOS only when CS_NOMOVECARET arrives without GCS_CURSORPOS.
    assert!(!should_query_composition_cursor(syllable, no_move_only, true));
    assert!(should_query_composition_cursor(syllable, no_move_with_pos, true));
    assert!(should_query_composition_cursor(syllable, with_pos, true));
    assert!(should_query_composition_cursor(syllable, str_and_attr, true));
    assert!(should_query_composition_cursor("", no_move_only, true));

    // Non-Korean HKL always keeps querying GCS_CURSORPOS, even with CS_NOMOVECARET.
    assert!(should_query_composition_cursor(syllable, no_move_only, false));
    assert!(should_query_composition_cursor(syllable, no_move_with_pos, false));
    assert!(should_query_composition_cursor(syllable, with_pos, false));
    assert!(should_query_composition_cursor(syllable, str_and_attr, false));

    let resolve_fallback = |text: &str, lparam: isize, is_korean: bool, queried: Option<usize>| {
        let cursor = if should_query_composition_cursor(text, lparam, is_korean) {
            queried
        } else {
            None
        };
        normalize_composition_cursor(text, is_korean, cursor)
    };

    // Korean IME updates with CS_NOMOVECARET, omitted GCS_CURSORPOS, or cursor 0 trail the text.
    assert_eq!(resolve_fallback(syllable, no_move_only, true, None), Some(3));
    assert_eq!(resolve_fallback("가나", no_move_only, true, Some(3)), Some(6));
    assert_eq!(resolve_fallback(syllable, no_move_with_pos, true, Some(0)), Some(3));
    assert_eq!(resolve_fallback(syllable, with_pos, true, Some(0)), Some(3));
    assert_eq!(resolve_fallback(syllable, str_and_attr, true, Some(0)), Some(3));
    assert_eq!(resolve_fallback(syllable, str_and_attr, true, None), Some(3));
    assert_eq!(resolve_fallback(syllable, with_pos, true, Some(3)), Some(3));

    // Multi-scalar Korean preedit (combining Jamo) trails at 0; explicit mid-preedit offset stays.
    assert_eq!(normalize_composition_cursor("\u{1100}\u{1161}", true, Some(0)), Some(6));
    assert_eq!(normalize_composition_cursor("가나", true, Some(3)), Some(3));

    // Non-Korean HKLs preserve explicit 0, absent, and mid-preedit cursors across both
    // CS_NOMOVECARET flag combinations (with and without GCS_CURSORPOS).
    for flags in [no_move_only, no_move_with_pos] {
        assert_eq!(resolve_fallback(syllable, flags, false, Some(0)), Some(0));
        assert_eq!(resolve_fallback(syllable, flags, false, None), None);
        assert_eq!(resolve_fallback("가나", flags, false, Some(3)), Some(3));
    }

    // Empty preedit preserves its cursor unchanged.
    assert_eq!(normalize_composition_cursor("", true, Some(0)), Some(0));
    assert_eq!(normalize_composition_cursor("", true, None), None);

    // Non-targeted ATTR_INPUT uses the fallback; targeted Hanja clause still returns (0, len).
    let input_attrs = [ATTR_INPUT as u8];
    assert_eq!(
        resolve_composition_cursor(syllable, &input_attrs, || {
            normalize_composition_cursor(syllable, true, Some(0))
        }),
        (Some(3), Some(3))
    );
    let target_attrs = [ATTR_TARGET_CONVERTED as u8];
    assert_eq!(
        resolve_composition_cursor("한", &target_attrs, || panic!("target clause should bypass cursor")),
        (Some(0), Some(3))
    );
}

#[test]
fn non_korean_ime_preserves_explicit_zero_cursor_on_left_arrow() {
    let cursor_only = GCS_CURSORPOS as isize;
    let with_pos = (GCS_COMPSTR | GCS_CURSORPOS) as isize;
    let attr_only = GCS_COMPATTR as isize;
    let no_move_only = (GCS_COMPSTR | CS_NOMOVECARET) as isize;
    let no_move_with_pos = (GCS_COMPSTR | GCS_CURSORPOS | CS_NOMOVECARET) as isize;

    // Japanese and Chinese IMEs keep querying GCS_CURSORPOS and moving to index 0 stays at 0.
    for flags in [cursor_only, with_pos, attr_only, no_move_only, no_move_with_pos] {
        assert!(should_query_composition_cursor("にほん", flags, false));
        assert_eq!(normalize_composition_cursor("にほん", false, Some(0)), Some(0));
    }
    assert_eq!(normalize_composition_cursor("あ", false, Some(0)), Some(0));
    assert_eq!(normalize_composition_cursor("ni'hao", false, Some(0)), Some(0));

    // Mid-preedit, trailing, and unavailable (None) cursors remain unchanged.
    assert_eq!(normalize_composition_cursor("にほん", false, Some(3)), Some(3));
    assert_eq!(normalize_composition_cursor("にほん", false, Some(9)), Some(9));
    assert_eq!(normalize_composition_cursor("にほん", false, None), None);
}
