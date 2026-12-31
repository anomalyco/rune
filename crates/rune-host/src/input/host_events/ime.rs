//! Host-side IME sync state, winit `Ime` event translation, and pending dead-key reset shared
//! across desktop windows (`window::host`), window-backed overlays (`overlay`), and Wayland
//! layer-shell overlays.

#![cfg_attr(not(feature = "text-edit"), allow(dead_code))]

use winit::dpi::{LogicalPosition, LogicalSize};
use winit::window::Window;

use crate::edit::Ime;
use crate::input::dead_key;
use crate::runtime::RuntimeCore;

mod events;
#[allow(unused_imports)]
#[doc(hidden)] pub use events::*;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub enum ImeAllowed {
    #[default]
    Disabled,
    /// Windows-only: OS `HIMC` (`IACE_DEFAULT`) stays associated across non-secure internal
    /// focus hops while no editable field is focused and the active keyboard layout does not use
    /// an IME, avoiding a synchronous `msctf.dll` detach/reattach ALPC stall on the next
    /// keystroke. No text or cursor area is published; `secure_focus`, window blur, or an active
    /// IME/CJK layout immediately transitions to `Disabled`.
    Parked,
    Enabled {
        sent: Option<([f32; 4], f32)>,
    },
}

/// Last input-method availability state reported by the host platform (`Ime::Enabled` /
/// `Ime::Disabled`), used to suppress steady repeated notifications while idle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub enum PlatformIme {
    #[default]
    Disabled,
    Enabled,
}

/// Host action needed after translating one platform `Ime` event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub struct ImeOutcome {
    /// Whether the event changed active composition state or queued work that needs a redraw.
    #[doc(hidden)] pub redraw: bool,
    /// Whether a platform `Ime::Enabled` transition invalidated the cached cursor area while IME
    /// is enabled on the window, so the host can resend `set_ime_cursor_area` immediately without
    /// requesting a redraw (for example after a late Wayland `zwp_text_input_v3::enter`).
    #[doc(hidden)] pub sync_area: bool,
}

/// Host-side IME sync state (avoiding redundant Wayland `zwp_text_input_v3` commits) and
/// pending dead-key tracking for one window or overlay.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub struct ImeSync {
    #[doc(hidden)] pub allowed: ImeAllowed,
    #[doc(hidden)] pub platform: PlatformIme,
    /// Last IME purpose published to the host window, or `None` when unknown after `clear()`.
    #[doc(hidden)] pub purpose: Option<crate::ImePurpose>,
    #[doc(hidden)] pub dead_key: dead_key::State,
    #[doc(hidden)] pub focus_gen: u64,
    /// Packed `FLAG_COMPOSING | FLAG_HAS_FOCUS_GEN` flags so `focus_gen` avoids 8 B `Option<u64>` padding.
    #[doc(hidden)] pub flags: u8,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<ImeSync>() == 40);

impl Default for ImeSync {
    fn default() -> Self {
        Self {
            allowed: ImeAllowed::Disabled,
            platform: PlatformIme::Disabled,
            purpose: Some(crate::ImePurpose::Normal),
            dead_key: Default::default(),
            focus_gen: 0,
            flags: 0,
        }
    }
}

/// Inputs driving one [`ImeSync::step_input`] transition.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub struct ImeStepInput {
    #[doc(hidden)] pub reset: bool,
    #[doc(hidden)] pub area: Option<[f32; 4]>,
    #[doc(hidden)] pub purpose: crate::ImePurpose,
    #[doc(hidden)] pub secure_focus: bool,
    #[doc(hidden)] pub focused: bool,
    #[doc(hidden)] pub scale: f32,
    #[doc(hidden)] pub keep_warm: bool,
}

/// Native window IME calls needed for one frame or focus sync.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub struct ImeStep {
    #[doc(hidden)] pub cancel: bool,
    #[doc(hidden)] pub set_allowed: Option<bool>,
    #[doc(hidden)] pub set_purpose: Option<crate::ImePurpose>,
    #[doc(hidden)] pub cursor_area: Option<[f32; 4]>,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl ImeSync {
    const FLAG_COMPOSING: u8 = 1 << 0;
    const FLAG_HAS_FOCUS_GEN: u8 = 1 << 1;
    const FLAG_PRIVATE: u8 = 1 << 2;
    const FLAG_PRIVATE_UNKNOWN: u8 = 1 << 3;

    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub const fn composing(self) -> bool {
        (self.flags & Self::FLAG_COMPOSING) != 0
    }

    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn set_composing(&mut self, on: bool) {
        if on {
            self.flags |= Self::FLAG_COMPOSING;
        } else {
            self.flags &= !Self::FLAG_COMPOSING;
        }
    }

    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn replace_focus_gen(&mut self, next: u64) -> Option<u64> {
        let had = (self.flags & Self::FLAG_HAS_FOCUS_GEN) != 0;
        let prev = self.focus_gen;
        self.focus_gen = next;
        self.flags |= Self::FLAG_HAS_FOCUS_GEN;
        had.then_some(prev)
    }

    /// Returns `Some(want)` when the host window's cached IME private-input hint differs from
    /// `want` (or is unknown after [`Self::clear`]), updating the cached bit.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn take_private_change(&mut self, want: bool) -> Option<bool> {
        let unknown = (self.flags & Self::FLAG_PRIVATE_UNKNOWN) != 0;
        let cur = (self.flags & Self::FLAG_PRIVATE) != 0;
        if !unknown && cur == want {
            return None;
        }
        self.flags &= !(Self::FLAG_PRIVATE | Self::FLAG_PRIVATE_UNKNOWN);
        if want {
            self.flags |= Self::FLAG_PRIVATE;
        }
        Some(want)
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn is_enabled(self) -> bool {
        matches!(self.allowed, ImeAllowed::Enabled { .. })
    }

    /// Whether the host OS window currently has IME context association enabled (`Enabled` or
    /// Windows-only `Parked`).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn is_os_associated(self) -> bool {
        matches!(
            self.allowed,
            ImeAllowed::Parked | ImeAllowed::Enabled { .. }
        )
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn is_parked(self) -> bool {
        matches!(self.allowed, ImeAllowed::Parked)
    }

    /// Transitions `Disabled -> Parked` when Windows pre-associates the default `HIMC` in an
    /// idle post-frame turn before any editable field has focused.
    #[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn park_from_disabled(&mut self) {
        if matches!(self.allowed, ImeAllowed::Disabled) {
            self.allowed = ImeAllowed::Parked;
        }
    }

    /// Transitions `Parked -> Disabled` when `WM_INPUTLANGCHANGE` natively detached `HIMC`
    /// (`IACE_CHILDREN`) for a CJK/IME layout while unfocused, so a text field focused before the
    /// wake paint still emits `SetAllowed(true)` and re-attaches native IME cleanly.
    #[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn note_os_detached(&mut self) {
        if matches!(self.allowed, ImeAllowed::Parked) {
            self.allowed = ImeAllowed::Disabled;
        }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn clear(&mut self) {
        let purpose =
            (self.purpose == Some(crate::ImePurpose::Normal)).then_some(crate::ImePurpose::Normal);
        let private_unknown = if (self.flags & (Self::FLAG_PRIVATE | Self::FLAG_PRIVATE_UNKNOWN)) != 0 {
            Self::FLAG_PRIVATE_UNKNOWN
        } else {
            0
        };
        *self = Self {
            allowed: ImeAllowed::Disabled,
            platform: PlatformIme::Disabled,
            purpose,
            dead_key: Default::default(),
            focus_gen: self.focus_gen,
            flags: (self.flags & Self::FLAG_HAS_FOCUS_GEN) | private_unknown,
        };
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn step_dead_key(&mut self, event: &winit::event::KeyEvent) -> bool {
        self.dead_key.step_winit(event)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn step_dead_key_parts(
        &mut self,
        logical: &winit::keyboard::Key,
        text: Option<&str>,
        pressed: bool,
        repeat: bool,
    ) -> bool {
        let has_printable = text.is_some_and(|t| !t.is_empty() && !t.chars().any(char::is_control));
        let ev = dead_key::classify(logical, has_printable, pressed, repeat);
        dead_key::step(&mut self.dead_key, ev)
            .into_iter()
            .any(|e| e == dead_key::Effect::SwallowEscape)
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn reset_dead_key(&mut self) {
        self.dead_key.reset();
    }

    /// Drops the last-sent cursor area while keeping the current enabled state.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn invalidate_area(&mut self) {
        if let ImeAllowed::Enabled { sent } = &mut self.allowed {
            *sent = None;
        }
    }

    /// Records a delivered IME event so same-turn focus moves or field unmounts preserve
    /// host composition reset semantics across both winit and layer-shell overlays.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn note_ime(&mut self, ime: &Ime) {
        match ime {
            Ime::Preedit(s, ..) => self.set_composing(!s.is_empty()),
            Ime::Commit(_) | Ime::Disabled => self.set_composing(false),
            Ime::Enabled | Ime::Select(_) => {}
        }
    }

    /// Advances host IME state for one sync and returns the window calls to issue.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn step(
        &mut self,
        reset: bool,
        area: Option<[f32; 4]>,
        purpose: crate::ImePurpose,
        secure_focus: bool,
        focused: bool,
        scale: f32,
    ) -> ImeStep {
        self.step_input(ImeStepInput {
            reset,
            area,
            purpose,
            secure_focus,
            focused,
            scale,
            keep_warm: false,
        })
    }

    /// Advances host IME state with an optional `keep_warm` policy (used on Windows for
    /// non-IME keyboard layouts): keeps an already-associated OS `HIMC` in `ImeAllowed::Parked`
    /// across non-secure internal focus hops while `focused && !secure_focus`, and immediately
    /// detaches to `ImeAllowed::Disabled` on `secure_focus`, blur, or `!keep_warm`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn step_input(&mut self, input: ImeStepInput) -> ImeStep {
        let was_enabled = self.is_enabled();
        let was_associated = self.is_os_associated();
        let want_enabled = input.area.is_some() && !input.secure_focus && input.focused;
        let want_parked = !want_enabled
            && input.keep_warm
            && !input.secure_focus
            && input.focused
            && was_associated;
        let want_associated = want_enabled || want_parked;
        let active_reset = input.reset && (was_enabled || (want_enabled && !was_associated));
        let os_changed = (active_reset && want_enabled) || want_associated != was_associated;
        let mode_changed = want_enabled != was_enabled || os_changed;
        let reset_dk = input.reset || mode_changed || !input.focused;
        let cancel_dk = reset_dk && matches!(self.dead_key, dead_key::State::Pending);
        if reset_dk {
            self.dead_key.reset();
        }
        if active_reset || !want_enabled {
            self.set_composing(false);
        }
        let set_allowed = if os_changed {
            self.allowed = if want_enabled {
                ImeAllowed::Enabled { sent: None }
            } else {
                ImeAllowed::Disabled
            };
            Some(want_associated)
        } else {
            if want_parked {
                self.allowed = ImeAllowed::Parked;
            } else if want_enabled && !was_enabled {
                self.allowed = ImeAllowed::Enabled { sent: None };
            }
            None
        };
        let set_purpose = (want_enabled && self.purpose != Some(input.purpose)).then(|| {
            self.purpose = Some(input.purpose);
            input.purpose
        });
        let cursor_area = match (&mut self.allowed, input.area) {
            (ImeAllowed::Enabled { sent }, Some(a)) if *sent != Some((a, input.scale)) => {
                *sent = Some((a, input.scale));
                Some(a)
            }
            _ => None,
        };
        ImeStep {
            cancel: active_reset || cancel_dk,
            set_allowed,
            set_purpose,
            cursor_area,
        }
    }
}

/// Clears host dead-key tracking on a mouse button press and resets Linux XKB compose state
/// when the window holds keyboard focus, so pending accents (including multi-key Compose
/// sequences) never leak across a same-field caret click (`focus_moved == false`).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn reset_dead_keys_on_pointer_press(
    window: &Window,
    ime_state: &mut ImeSync,
    focused: bool,
) {
    ime_state.reset_dead_key();
    #[cfg(all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ))]
    if focused {
        window.reset_dead_keys();
    }
    #[cfg(not(all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )))]
    let (_window, _focused) = (window, focused);
}

/// Returns the current IME cursor area converted to window points (`None` when the focused field
/// or any ancestor is secure).
#[doc(hidden)] pub fn ime_area_window(rt: &RuntimeCore) -> Option<[f32; 4]> {
    rt.window_ime_area()
}

/// Takes any pending IME reset flag and returns the current IME cursor area in window points.
#[doc(hidden)] pub fn ime_sync_state(rt: &mut RuntimeCore) -> (bool, Option<[f32; 4]>) {
    let reset = std::mem::take(&mut rt.edit.ime_reset);
    let area = ime_area_window(rt);
    (reset, area)
}

/// Computes the IME sync step for `rt` and advances `ime_state`.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn ime_sync_step(
    rt: &mut RuntimeCore,
    ime_state: &mut ImeSync,
    focused: bool,
) -> ImeStep {
    ime_sync_step_inner(rt, ime_state, focused, false, false)
}

/// Computes the IME sync step for `rt` with explicit `keep_warm` policy and advances `ime_state`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn ime_sync_step_with(
    rt: &mut RuntimeCore,
    ime_state: &mut ImeSync,
    focused: bool,
    keep_warm: bool,
) -> ImeStep {
    ime_sync_step_inner(rt, ime_state, focused, keep_warm, false)
}

/// Computes the IME sync step for `rt` and advances `ime_state`, also accounting for native
/// host-side XKB compose state (such as Wayland layer-shell's `xkb::compose::State`) that tracks
/// dead keys outside `winit::event::KeyEvent`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn ime_sync_step_with_compose(
    rt: &mut RuntimeCore,
    ime_state: &mut ImeSync,
    focused: bool,
    native_compose_active: bool,
) -> ImeStep {
    ime_sync_step_inner(rt, ime_state, focused, false, native_compose_active)
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn ime_sync_step_inner(
    rt: &mut RuntimeCore,
    ime_state: &mut ImeSync,
    focused: bool,
    keep_warm: bool,
    native_compose_active: bool,
) -> ImeStep {
    let (mut reset, area) = ime_sync_state(rt);
    let pointer_pressed = std::mem::take(&mut rt.edit.dead_key_reset);
    let focus_gen = rt.focus_gen();
    let focus_moved = ime_state
        .replace_focus_gen(focus_gen)
        .is_some_and(|prev| prev != focus_gen);
    let had_pending_dead_key = ((focus_moved || pointer_pressed)
        && matches!(ime_state.dead_key, dead_key::State::Pending))
        || ((focus_moved || pointer_pressed || !focused) && native_compose_active);
    if focus_moved {
        reset |= ime_state.composing() || rt.edit.ime_empty_preedit;
        rt.edit.ime_empty_preedit = false;
        ime_state.reset_dead_key();
    } else if pointer_pressed {
        ime_state.reset_dead_key();
    }
    let mut step = ime_state.step_input(ImeStepInput {
        reset,
        area,
        purpose: rt.edit.ime_purpose,
        secure_focus: rt.focused_ime_is_secure(),
        focused,
        scale: rt.window_scale(),
        keep_warm,
    });
    if had_pending_dead_key {
        step.cancel = true;
    }
    if step.cancel || step.set_allowed.is_some() {
        rt.edit.ime_empty_preedit = false;
    }
    ime_state.set_composing(
        ime_state.is_enabled()
            && (rt.focused_preedit().is_some()
                || rt.edit.app_preedit().is_some()
                || rt.edit.ime_empty_preedit),
    );
    step
}

/// Maps Rune's [`ImePurpose`](crate::ImePurpose) to winit's `ImePurpose`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn winit_ime_purpose(purpose: crate::ImePurpose) -> winit::window::ImePurpose {
    match purpose {
        crate::ImePurpose::Normal => winit::window::ImePurpose::Normal,
        crate::ImePurpose::Password => winit::window::ImePurpose::Password,
        crate::ImePurpose::Terminal => winit::window::ImePurpose::Terminal,
        _ => winit::window::ImePurpose::Normal,
    }
}

/// Maps Rune's active `OptionAsAlt` mode and IME allowance to winit's macOS `OptionAsAlt`.
#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn winit_option_as_alt(
    ime_allowed: bool,
    mode: crate::OptionAsAlt,
) -> winit::platform::macos::OptionAsAlt {
    use winit::platform::macos::OptionAsAlt as WinitOptionAsAlt;
    if !ime_allowed {
        return WinitOptionAsAlt::None;
    }
    match mode {
        crate::OptionAsAlt::None => WinitOptionAsAlt::None,
        crate::OptionAsAlt::Left => WinitOptionAsAlt::OnlyLeft,
        crate::OptionAsAlt::Right => WinitOptionAsAlt::OnlyRight,
        crate::OptionAsAlt::Both => WinitOptionAsAlt::Both,
    }
}

/// Ordered native window IME calls produced by [`sync_ime`] for one [`ImeStep`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub enum ImeOp {
    Cancel,
    SetAllowed(bool),
    SetPurpose(crate::ImePurpose),
    SetCursorArea([f32; 4]),
}

/// Expands `step` into the host window IME calls to issue, given whether IME was already enabled
/// before `step`. Staying disabled emits no `SetAllowed(false)` (only `Cancel` when a pending
/// dead key was cleared), enabling skips a redundant disable, and resetting toggles `false -> true`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn ime_ops(was_enabled: bool, step: ImeStep) -> crate::machine::Effects<ImeOp> {
    let mut ops = crate::machine::Effects::none();
    if step.cancel {
        ops.push(ImeOp::Cancel);
    }
    if !was_enabled && step.set_allowed != Some(true) {
        return ops;
    }
    if let Some(allowed) = step.set_allowed {
        if !allowed || was_enabled {
            ops.push(ImeOp::SetAllowed(false));
        }
        if allowed {
            if let Some(purpose) = step.set_purpose {
                ops.push(ImeOp::SetPurpose(purpose));
            }
            ops.push(ImeOp::SetAllowed(true));
        }
    } else if let Some(purpose) = step.set_purpose {
        ops.push(ImeOp::SetPurpose(purpose));
    }
    if let Some(a) = step.cursor_area {
        ops.push(ImeOp::SetCursorArea(a));
    }
    ops
}

/// Whether a Win32 `HKL` belongs to a CJK primary language (`LANG_CHINESE = 0x04`,
/// `LANG_JAPANESE = 0x11`, `LANG_KOREAN = 0x12`), where Windows 10/11 TSF IMEs run without
/// setting the legacy `ImmIsIME` flag.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const fn windows_hkl_is_cjk(hkl: usize) -> bool {
    const LANG_CHINESE: u16 = 0x04;
    const LANG_JAPANESE: u16 = 0x11;
    const LANG_KOREAN: u16 = 0x12;
    let primary = (hkl as u16) & 0x03ff;
    matches!(primary, LANG_CHINESE | LANG_JAPANESE | LANG_KOREAN)
}

/// Whether the calling thread's active Win32 keyboard layout uses an IMM32 or CJK TSF IME that
/// intercepts non-text keys via `TranslateMessage` (`VK_PROCESSKEY`) whenever an `HIMC` is
/// associated.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn windows_active_layout_uses_ime() -> bool {
    use rune_win32::Win32::UI::Input::Ime::ImmIsIME;
    use rune_win32::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayout;
    // SAFETY: `GetKeyboardLayout(0)` queries the calling thread's active `HKL`.
    let hkl = unsafe { GetKeyboardLayout(0) };
    // SAFETY: `ImmIsIME` accepts any `HKL` returned by `GetKeyboardLayout`.
    if unsafe { ImmIsIME(hkl) } != 0 {
        return true;
    }
    windows_hkl_is_cjk(hkl.addr())
}

/// Pre-installs the Windows `RUNI` IME subclass and, when the window is focused, non-secure, and
/// using a non-IME keyboard layout, pre-associates the Win32 `HIMC` (`ImeAllowed::Parked`)
/// during an idle post-frame turn so the first keystroke avoids the `msctf.dll` activation stall.
#[cfg(target_os = "windows")]
#[inline]
#[doc(hidden)] pub fn prewarm_win32_ime(window: &Window, rt: &RuntimeCore, ime_state: &mut ImeSync) {
    super::ime_hooks::prewarm_win32_ime(window, rt, ime_state);
}

#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn prewarm_win32_ime_impl(window: &Window, rt: &RuntimeCore, ime_state: &mut ImeSync) {
    // Only park `HIMC` when the `RUNI` subclass is active so unfocused IME suppression and
    // `WM_INPUTLANGCHANGE` layout-switch detachment are guaranteed.
    if !crate::platform::ime::install(window) {
        return;
    }
    if crate::platform::ime::take_os_detached(window) {
        ime_state.note_os_detached();
        window.set_ime_allowed(false);
    }
    if ime_state.is_os_associated()
        || !window.has_focus()
        || rt.focused_ime_is_secure()
        || windows_active_layout_uses_ime()
    {
        return;
    }
    ime_state.park_from_disabled();
    window.set_ime_allowed(true);
}

/// Synchronizes a window's OS IME allowance, cursor area, and published text with the runtime.
#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn sync_ime(
    window: &Window,
    rt: &mut RuntimeCore,
    ime_state: &mut ImeSync,
    focused: bool,
) {
    super::ime_hooks::sync_ime(window, rt, ime_state, focused);
}

#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
#[doc(hidden)] pub fn sync_ime_impl(
    window: &Window,
    rt: &mut RuntimeCore,
    ime_state: &mut ImeSync,
    focused: bool,
) {
    #[cfg(target_os = "windows")]
    if crate::platform::ime::take_os_detached(window) {
        ime_state.note_os_detached();
        window.set_ime_allowed(false);
    }
    let was_associated = ime_state.is_os_associated();
    // Only query the Win32 keyboard layout when keeping an already-associated `HIMC` parked is
    // eligible (`was_associated && focused && rt.ime_area.is_none() && !secure`).
    #[cfg(target_os = "windows")]
    let keep_warm = was_associated
        && focused
        && rt.window_ime_area().is_none()
        && !rt.focused_ime_is_secure()
        && crate::platform::ime::install(window)
        && !windows_active_layout_uses_ime();
    #[cfg(not(target_os = "windows"))]
    let keep_warm = false;
    let step = ime_sync_step_with(rt, ime_state, focused, keep_warm);
    let ime_allowed = ime_state.is_enabled();
    // On Windows, `window.set_ime_allowed(true)` synchronously invokes
    // `ImmAssociateContextEx(hwnd, 0, IACE_DEFAULT)`, which can immediately dispatch
    // `WM_IME_SETCONTEXT`, `WM_IME_NOTIFY`, and `WM_IME_REQUEST` (`IMR_QUERYCHARPOSITION`,
    // `IMR_DOCUMENTFEED`) to the `RUNI` subclass before returning. Publish `cursor_area` (which
    // marks `text_focused(hwnd) == true`) and `ime_text` BEFORE `set_ime_allowed(true)` so those
    // synchronous messages see the focused text field and valid caret geometry, while still
    // calling `window.set_ime_cursor_area(...)` AFTER `set_ime_allowed(true)` once `HIMC` is live.
    if ime_allowed && let Some(a) = step.cursor_area {
        crate::platform::ime::sync_cursor_area(window, Some((a, window.scale_factor())));
    }
    #[cfg(target_os = "windows")]
    if ime_allowed {
        crate::platform::ime::sync(window, rt.ime_text());
    }
    if ime_allowed && let Some(private) = ime_state.take_private_change(rt.ime_private()) {
        window.set_ime_private(private);
    }
    let mut cursor_area = None;
    for op in ime_ops(was_associated, step) {
        match op {
            ImeOp::Cancel => crate::platform::ime::cancel(window),
            ImeOp::SetAllowed(allowed) => window.set_ime_allowed(allowed),
            ImeOp::SetPurpose(purpose) => window.set_ime_purpose(winit_ime_purpose(purpose)),
            ImeOp::SetCursorArea(a) => cursor_area = Some(a),
        }
    }
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::WindowExtMacOS;
        let want = winit_option_as_alt(ime_allowed, rt.edit.ime_option_as_alt);
        if window.option_as_alt() != want {
            window.set_option_as_alt(want);
        }
    }
    #[cfg(not(target_os = "windows"))]
    crate::platform::ime::sync(window, if ime_allowed { rt.ime_text() } else { None });
    if !ime_allowed {
        #[cfg(target_os = "windows")]
        crate::platform::ime::sync(window, None);
        crate::platform::ime::sync_cursor_area(window, None);
    } else if let Some(a) = cursor_area {
        window.set_ime_cursor_area(
            LogicalPosition::new(a[0] as f64, a[1] as f64),
            LogicalSize::new(a[2] as f64, a[3] as f64),
        );
    }
}
