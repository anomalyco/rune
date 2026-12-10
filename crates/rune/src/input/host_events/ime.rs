//! Host-side IME sync state, winit `Ime` event translation, and pending dead-key reset shared
//! across desktop windows (`window::host`), window-backed overlays (`overlay`), and Wayland
//! layer-shell overlays.

use std::ops::Range;

use winit::dpi::{LogicalPosition, LogicalSize};
use winit::event::Ime as WIme;
use winit::window::Window;

use crate::edit::Ime;
use crate::input::dead_key;
use crate::runtime::RuntimeCore;

/// Translates a host-neutral IME event (with any reconversion selection range) into the runtime.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn ime_core(rt: &mut RuntimeCore, select: Option<Range<usize>>, ime: Ime) {
    // A reconversion the input method confirmed comes first: the composition it starts replaces
    // that range.
    if let Some(range) = select {
        rt.ime(Ime::Select(range));
    }
    rt.ime(ime);
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
enum ImeAllowed {
    #[default]
    Disabled,
    Enabled {
        sent: Option<([f32; 4], f32)>,
    },
}

/// Last input-method availability state reported by the host platform (`Ime::Enabled` /
/// `Ime::Disabled`), used to suppress steady repeated notifications while idle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
enum PlatformIme {
    #[default]
    Disabled,
    Enabled,
}

/// Host action needed after translating one platform `Ime` event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) struct ImeOutcome {
    /// Whether the event changed active composition state or queued work that needs a redraw.
    pub(crate) redraw: bool,
    /// Whether a platform `Ime::Enabled` transition invalidated the cached cursor area while IME
    /// is enabled on the window, so the host can resend `set_ime_cursor_area` immediately without
    /// requesting a redraw (for example after a late Wayland `zwp_text_input_v3::enter`).
    pub(crate) sync_area: bool,
}

/// Host-side IME sync state (avoiding redundant Wayland `zwp_text_input_v3` commits) and
/// pending dead-key tracking for one window or overlay.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) struct ImeSync {
    allowed: ImeAllowed,
    platform: PlatformIme,
    /// Last IME purpose published to the host window, or `None` when unknown after `clear()`.
    purpose: Option<crate::ImePurpose>,
    dead_key: dead_key::State,
    focus_gen: u64,
    /// Packed `FLAG_COMPOSING | FLAG_HAS_FOCUS_GEN` flags so `focus_gen` avoids 8 B `Option<u64>` padding.
    flags: u8,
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

/// Native window IME calls needed for one frame or focus sync.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) struct ImeStep {
    pub(crate) cancel: bool,
    pub(crate) set_allowed: Option<bool>,
    pub(crate) set_purpose: Option<crate::ImePurpose>,
    pub(crate) cursor_area: Option<[f32; 4]>,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl ImeSync {
    const FLAG_COMPOSING: u8 = 1 << 0;
    const FLAG_HAS_FOCUS_GEN: u8 = 1 << 1;

    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    const fn composing(self) -> bool {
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

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn is_enabled(self) -> bool {
        matches!(self.allowed, ImeAllowed::Enabled { .. })
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn clear(&mut self) {
        let purpose =
            (self.purpose == Some(crate::ImePurpose::Normal)).then_some(crate::ImePurpose::Normal);
        *self = Self {
            allowed: ImeAllowed::Disabled,
            platform: PlatformIme::Disabled,
            purpose,
            dead_key: Default::default(),
            focus_gen: self.focus_gen,
            flags: self.flags & Self::FLAG_HAS_FOCUS_GEN,
        };
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn step_dead_key(&mut self, event: &winit::event::KeyEvent) -> bool {
        self.dead_key.step_winit(event)
    }

    #[cfg(test)]
    pub(crate) fn step_dead_key_parts(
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
    pub(crate) fn reset_dead_key(&mut self) {
        self.dead_key.reset();
    }

    /// Drops the last-sent cursor area while keeping the current enabled state.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn invalidate_area(&mut self) {
        if let ImeAllowed::Enabled { sent } = &mut self.allowed {
            *sent = None;
        }
    }

    /// Records a delivered IME event so same-turn focus moves or field unmounts preserve
    /// host composition reset semantics across both winit and layer-shell overlays.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn note_ime(&mut self, ime: &Ime) {
        match ime {
            Ime::Preedit(s, ..) => self.set_composing(!s.is_empty()),
            Ime::Commit(_) | Ime::Disabled => self.set_composing(false),
            Ime::Enabled | Ime::Select(_) => {}
        }
    }

    /// Advances host IME state for one sync and returns the window calls to issue.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn step(
        &mut self,
        reset: bool,
        area: Option<[f32; 4]>,
        purpose: crate::ImePurpose,
        secure_focus: bool,
        focused: bool,
        scale: f32,
    ) -> ImeStep {
        let was_enabled = self.is_enabled();
        let allowed = area.is_some() && !secure_focus && focused;
        let active_reset = reset && (was_enabled || allowed);
        let changed = active_reset || allowed != was_enabled;
        let reset_dk = reset || changed || !focused;
        let cancel_dk = reset_dk && matches!(self.dead_key, dead_key::State::Pending);
        if reset_dk {
            self.dead_key.reset();
        }
        if active_reset || !allowed {
            self.set_composing(false);
        }
        let set_allowed = changed.then(|| {
            self.allowed = if allowed {
                ImeAllowed::Enabled { sent: None }
            } else {
                ImeAllowed::Disabled
            };
            allowed
        });
        let set_purpose = (allowed && self.purpose != Some(purpose)).then(|| {
            self.purpose = Some(purpose);
            purpose
        });
        let cursor_area = match (&mut self.allowed, area) {
            (ImeAllowed::Enabled { sent }, Some(a)) if *sent != Some((a, scale)) => {
                *sent = Some((a, scale));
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
pub(crate) fn reset_dead_keys_on_pointer_press(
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

/// Whether a winit `Ime` event should consume a pending platform replacement/reconversion range.
/// Empty preedits (such as the clearing `Preedit("", None)` queued before `Commit` on macOS) and
/// `Enabled`/`Disabled` leave the pending range for the non-empty `Preedit` or `Commit` that
/// replaces text.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn should_take_select(ime: &WIme) -> bool {
    matches!(ime, WIme::Preedit(s, _) | WIme::Commit(s) if !s.is_empty())
}

/// Routes a host-neutral IME event into `rt`, returning whether the host must wake/redraw or
/// resend its cursor area.
///
/// Drops idle no-op repeats without queueing `Action::Ime` or requesting a redraw:
/// - empty `Ime::Preedit("", _)` and empty `Ime::Commit("")` while no composition is active or
///   queued (such as Wayland `zwp_text_input_v3::done` acknowledgements while idle), and
/// - steady repeated `Ime::Enabled` / `Ime::Disabled` notifications that neither flip the tracked
///   platform IME state nor close an open composition.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn ime_event_core(
    rt: &mut RuntimeCore,
    has_on_ime: bool,
    ime_state: &mut ImeSync,
    select: Option<Range<usize>>,
    event: Ime,
) -> ImeOutcome {
    let composing = ime_state.composing() || rt.has_active_or_queued_ime_composition();
    match &event {
        Ime::Preedit(s, ..) | Ime::Commit(s) if s.is_empty() && select.is_none() => {
            if !composing {
                ime_state.set_composing(false);
                return ImeOutcome::default();
            }
            ime_state.reset_dead_key();
            ime_state.note_ime(&event);
            ime_core(rt, None, event);
            ImeOutcome {
                redraw: true,
                sync_area: false,
            }
        }
        Ime::Preedit(..) | Ime::Commit(_) | Ime::Select(_) => {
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
            if changed {
                ime_state.reset_dead_key();
                ime_state.invalidate_area();
            }
            if composing || (changed && has_on_ime) {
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
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn ime(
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
            let clauses = crate::platform::ime::take_clauses(window, &s);
            Ime::Preedit(s, cur, clauses)
        }
        WIme::Commit(s) => Ime::Commit(s),
        WIme::Enabled => Ime::Enabled,
        WIme::Disabled => Ime::Disabled,
    };
    let outcome = ime_event_core(rt, has_on_ime, ime_state, select, event);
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

/// Returns the current IME cursor area converted to window points.
pub(crate) fn ime_area_window(rt: &RuntimeCore) -> Option<[f32; 4]> {
    rt.ime_area.map(|a| rt.to_window(a))
}

/// Takes any pending IME reset flag and returns the current IME cursor area in window points.
pub(crate) fn ime_sync_state(rt: &mut RuntimeCore) -> (bool, Option<[f32; 4]>) {
    let reset = std::mem::take(&mut rt.edit.ime_reset);
    let area = ime_area_window(rt);
    (reset, area)
}

/// Computes the IME sync step for `rt` and advances `ime_state`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn ime_sync_step(
    rt: &mut RuntimeCore,
    ime_state: &mut ImeSync,
    focused: bool,
) -> ImeStep {
    let (mut reset, area) = ime_sync_state(rt);
    let pointer_pressed = std::mem::take(&mut rt.edit.dead_key_reset);
    let focus_gen = rt.focus_gen();
    let focus_moved = ime_state
        .replace_focus_gen(focus_gen)
        .is_some_and(|prev| prev != focus_gen);
    let had_pending_dead_key =
        (focus_moved || pointer_pressed) && matches!(ime_state.dead_key, dead_key::State::Pending);
    if focus_moved {
        reset |= ime_state.composing() || had_pending_dead_key;
        ime_state.reset_dead_key();
    } else if pointer_pressed {
        ime_state.reset_dead_key();
    }
    let mut step = ime_state.step(
        reset,
        area,
        rt.edit.ime_purpose,
        rt.has_secure_focus(),
        focused,
        rt.window_scale(),
    );
    if had_pending_dead_key {
        step.cancel = true;
    }
    ime_state.set_composing(
        ime_state.is_enabled()
            && (rt.focused_preedit().is_some() || rt.edit.app_preedit().is_some()),
    );
    step
}

/// Maps Rune's [`ImePurpose`](crate::ImePurpose) to winit's `ImePurpose`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn winit_ime_purpose(purpose: crate::ImePurpose) -> winit::window::ImePurpose {
    match purpose {
        crate::ImePurpose::Normal => winit::window::ImePurpose::Normal,
        crate::ImePurpose::Password => winit::window::ImePurpose::Password,
        crate::ImePurpose::Terminal => winit::window::ImePurpose::Terminal,
    }
}

/// Maps Rune's active `OptionAsAlt` mode and IME allowance to winit's macOS `OptionAsAlt`.
#[cfg(target_os = "macos")]
pub(crate) fn winit_option_as_alt(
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
pub(crate) enum ImeOp {
    Cancel,
    SetAllowed(bool),
    SetPurpose(crate::ImePurpose),
    SetCursorArea([f32; 4]),
}

/// Expands `step` into the host window IME calls to issue, given whether IME was already enabled
/// before `step`. Staying disabled emits no `SetAllowed(false)` (only `Cancel` when a pending
/// dead key was cleared), enabling skips a redundant disable, and resetting toggles `false -> true`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn ime_ops(was_enabled: bool, step: ImeStep) -> crate::machine::Effects<ImeOp> {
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

/// Synchronizes a window's OS IME allowance, cursor area, and published text with the runtime.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn sync_ime(
    window: &Window,
    rt: &mut RuntimeCore,
    ime_state: &mut ImeSync,
    focused: bool,
) {
    let was_enabled = ime_state.is_enabled();
    let step = ime_sync_step(rt, ime_state, focused);
    let ime_allowed = ime_state.is_enabled();
    let mut cursor_area = None;
    for op in ime_ops(was_enabled, step) {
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
    crate::platform::ime::sync(window, if ime_allowed { rt.ime_text() } else { None });
    if !ime_allowed {
        crate::platform::ime::sync_cursor_area(window, None);
    } else if let Some(a) = cursor_area {
        crate::platform::ime::sync_cursor_area(window, Some((a, window.scale_factor())));
        window.set_ime_cursor_area(
            LogicalPosition::new(a[0] as f64, a[1] as f64),
            LogicalSize::new(a[2] as f64, a[3] as f64),
        );
    }
}
