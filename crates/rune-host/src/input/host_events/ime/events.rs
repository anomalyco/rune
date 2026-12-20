//! Host-neutral and winit `Ime` event translation into `RuntimeCore`.

#![cfg_attr(not(feature = "text-edit"), allow(dead_code))]

use std::ops::Range;

use winit::event::Ime as WIme;
use winit::window::Window;

use crate::edit::Ime;
use crate::runtime::RuntimeCore;

use super::{ImeOutcome, ImeSync, PlatformIme};

/// Translates a host-neutral IME event (with any reconversion selection range) into the runtime.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn ime_core(rt: &mut RuntimeCore, select: Option<Range<usize>>, ime: Ime) {
    // A reconversion the input method confirmed comes first: the composition it starts replaces
    // that range.
    if let Some(range) = select {
        rt.ime(Ime::Select(range));
    }
    rt.ime(ime);
}

/// Whether a winit `Ime` event should consume a pending platform replacement/reconversion range.
/// Empty preedits (such as the clearing `Preedit("", None)` queued before `Commit` on macOS) and
/// `Enabled`/`Disabled` leave the pending range for the non-empty `Preedit` or `Commit` that
/// replaces text.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn should_take_select(ime: &WIme) -> bool {
    matches!(ime, WIme::Preedit(s, _) | WIme::Commit(s) if !s.is_empty())
}

/// Whether `window` is backed by X11 (`Xlib` or `Xcb`), where winit translates `ImeEvent::Start`
/// into `Preedit("", Some((0, 0)))`. Wayland, macOS, and Windows never use `Some((0, 0))` as a
/// composition-start marker (Wayland may emit repeated `Preedit("", Some((0, 0)))` clears).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn is_x11_window(window: &Window) -> bool {
    #[cfg(all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ))]
    {
        use winit::platform::x11::WindowExtX11;
        window.x11_window_id().is_some()
    }
    #[cfg(not(all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )))]
    {
        let _ = window;
        false
    }
}

/// Routes a host-neutral IME event into `rt` for a non-X11 host (Wayland, macOS, Windows, etc.).
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn ime_event_core(
    rt: &mut RuntimeCore,
    has_on_ime: bool,
    ime_state: &mut ImeSync,
    select: Option<Range<usize>>,
    event: Ime,
) -> ImeOutcome {
    ime_event_core_for(rt, has_on_ime, ime_state, select, event, false)
}

/// Routes a host-neutral IME event into `rt`, returning whether the host must wake/redraw or
/// resend its cursor area.
///
/// Drops idle no-op repeats without queueing `Action::Ime` or requesting a redraw:
/// - empty `Ime::Preedit("", _)` and empty `Ime::Commit("")` while no composition is active or
///   queued (such as Wayland `zwp_text_input_v3::done` acknowledgements while idle), and
/// - steady repeated `Ime::Enabled` / `Ime::Disabled` notifications that neither flip the tracked
///   platform IME state nor close an open composition.
///
/// When `is_x11` is true, an idle `Ime::Preedit("", Some((0, 0)))` marks an open X11
/// `ImeEvent::Start` session before the first non-empty preedit arrives.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn ime_event_core_for(
    rt: &mut RuntimeCore,
    has_on_ime: bool,
    ime_state: &mut ImeSync,
    select: Option<Range<usize>>,
    event: Ime,
    is_x11: bool,
) -> ImeOutcome {
    let visible_composing = rt.has_visible_or_queued_ime_composition();
    let composing = ime_state.composing() || rt.has_active_or_queued_ime_composition();
    let was_composing = visible_composing || (ime_state.composing() && !rt.edit.ime_empty_preedit);
    match &event {
        Ime::Preedit(s, cur, ..) if s.is_empty() && select.is_none() => {
            if is_x11 && *cur == Some((0, 0)) && !was_composing {
                // X11 `ImeEvent::Start` signals composition start via `Preedit("", Some((0, 0)))`
                // before any non-empty preedit text arrives; restrict this marker strictly to X11
                // so repeated Wayland (or macOS/Windows) `Preedit("", Some((0, 0)))` clears while
                // idle never arm composition or trigger a redundant `ime_reset`.
                ime_state.set_composing(true);
                rt.edit.ime_empty_preedit = true;
                return ImeOutcome::default();
            }
            rt.edit.ime_empty_preedit = false;
            if !composing {
                ime_state.set_composing(false);
                return ImeOutcome::default();
            }
            ime_state.set_composing(false);
            if !visible_composing {
                return ImeOutcome::default();
            }
            ime_state.reset_dead_key();
            ime_core(rt, None, Ime::Preedit(String::new(), None, Vec::new()));
            ImeOutcome {
                redraw: true,
                sync_area: false,
            }
        }
        Ime::Commit(s) if s.is_empty() && select.is_none() => {
            rt.edit.ime_empty_preedit = false;
            if !composing {
                ime_state.set_composing(false);
                return ImeOutcome::default();
            }
            ime_state.set_composing(false);
            if !visible_composing {
                return ImeOutcome::default();
            }
            ime_state.reset_dead_key();
            ime_core(rt, None, event);
            ImeOutcome {
                redraw: true,
                sync_area: false,
            }
        }
        Ime::Preedit(..) | Ime::Commit(_) | Ime::Select(_) => {
            rt.edit.ime_empty_preedit = false;
            ime_state.reset_dead_key();
            ime_state.platform = PlatformIme::Enabled;
            ime_state.note_ime(&event);
            ime_core(rt, select, event);
            ImeOutcome {
                redraw: true,
                sync_area: false,
            }
        }
        Ime::Enabled => {
            let changed = ime_state.platform != PlatformIme::Enabled;
            ime_state.platform = PlatformIme::Enabled;
            if !changed {
                return ImeOutcome::default();
            }
            ime_state.reset_dead_key();
            ime_state.invalidate_area();
            if has_on_ime {
                ime_core(rt, None, event);
                ImeOutcome {
                    redraw: true,
                    sync_area: false,
                }
            } else {
                ImeOutcome {
                    redraw: false,
                    sync_area: ime_state.is_enabled(),
                }
            }
        }
        Ime::Disabled => {
            let changed = ime_state.platform != PlatformIme::Disabled;
            ime_state.platform = PlatformIme::Disabled;
            rt.edit.ime_empty_preedit = false;
            if changed {
                ime_state.reset_dead_key();
                ime_state.invalidate_area();
            }
            if visible_composing || (changed && has_on_ime) {
                ime_state.reset_dead_key();
                ime_state.note_ime(&event);
                ime_core(rt, None, event);
                ImeOutcome {
                    redraw: true,
                    sync_area: false,
                }
            } else {
                ime_state.set_composing(false);
                ImeOutcome::default()
            }
        }
    }
}

/// Translates a winit `Ime` event (plus any native reconversion range and clauses) into the
/// runtime, returning whether the host must wake/redraw or resend its cursor area.
#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn ime(
    rt: &mut RuntimeCore,
    has_on_ime: bool,
    window: &Window,
    ime_state: &mut ImeSync,
    ime: WIme,
) -> ImeOutcome {
    super::super::ime_hooks::host_ime(rt, has_on_ime, window, ime_state, ime)
}

#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
#[doc(hidden)] pub fn ime_impl(
    rt: &mut RuntimeCore,
    has_on_ime: bool,
    window: &Window,
    ime_state: &mut ImeSync,
    ime: WIme,
) -> ImeOutcome {
    #[cfg(all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ))]
    let is_text_event = matches!(ime, WIme::Preedit(..) | WIme::Commit(_));
    let select = should_take_select(&ime)
        .then(|| crate::platform::ime::take_select(window))
        .flatten();
    let event = match ime {
        WIme::Preedit(s, cur) => {
            let (clauses, cursor_byte) = crate::platform::ime::take_composition(window, &s);
            let cur = crate::platform::ime::windows_preedit_cursor(cur, &clauses, cursor_byte);
            Ime::Preedit(s, cur, clauses)
        }
        WIme::Commit(s) => Ime::Commit(s),
        WIme::Enabled => Ime::Enabled,
        WIme::Disabled => Ime::Disabled,
    };
    let outcome = ime_event_core_for(
        rt,
        has_on_ime,
        ime_state,
        select,
        event,
        is_x11_window(window),
    );
    #[cfg(all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ))]
    if outcome.redraw && is_text_event {
        window.reset_dead_keys();
    }
    outcome
}
