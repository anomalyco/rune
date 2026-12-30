//! Shared event translation used by desktop windows (`window::host`), window-backed overlays
//! (`overlay`) and the web host (`platform::web`), so input units, modifiers, gestures, IME and
//! keyboard routing stay identical across hosts. Host-neutral `*_core` functions operate on plain
//! Rune values so both winit and DOM-bridge callers share one translation and unit tests run
//! natively.

#[cfg(not(any(target_os = "ios", target_os = "android")))]
use winit::event::{ElementState, MouseScrollDelta, MouseScrollSource, TouchPhase};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
use winit::keyboard::{ModifiersState, PhysicalKey};

use crate::runtime::RuntimeCore;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
use crate::runtime::{AppDriver, Unhandled};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
use crate::window::{
    consumed_mods_for_key, key_base_from, key_without_modifiers_ref, map_key_event_with_mods,
    map_mods, platform_text,
};

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod ime;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
#[doc(hidden)] pub use ime::*;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod ime_hooks;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
#[doc(hidden)] pub use ime_hooks::{ime_blur_cleanup, ime_take_dead_key_preedit, ime_take_direct_commit, ime_take_key_commands};
#[cfg(target_os = "windows")]
#[allow(unused_imports)]
#[doc(hidden)] pub use ime_hooks::{ime_install, ime_take_layout_changed};
#[doc(hidden)] pub mod pointer;
#[allow(unused_imports)]
#[doc(hidden)] pub use pointer::*;
#[doc(hidden)] pub mod wheel;
#[allow(unused_imports)]
#[doc(hidden)] pub use wheel::*;

/// Host-neutral key input over plain Rune types.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub struct KeyInput {
    pub physical: Option<rune_el::shortcuts::PhysicalKeyCode>,
    pub logical: Option<crate::KeyEvent>,
    pub base: Option<char>,
    pub mods: crate::Mods,
    pub pressed: bool,
    pub repeat: bool,
    pub unhandled: Option<Unhandled>,
    /// The platform text for the key (`PhysicalInput::Key::text`).
    pub text: Option<String>,
    /// The modifiers the platform spent producing `text`.
    pub consumed_mods: crate::Mods,
}

/// Compact 4-byte `Option<f32>` storing `None` as `f32::NAN` so [`WheelInput`] stays `<= 36 B`
/// (keeping popup backend/wire event enums `<= 56 B`). Wheel ticks are always finite when present.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct CompactOptF32(#[doc(hidden)] pub f32);

impl CompactOptF32 {
    #[doc(hidden)] pub const NONE: Self = Self(f32::NAN);

    #[inline]
    #[doc(hidden)] pub const fn some(v: f32) -> Self {
        Self(v)
    }

    #[inline]
    #[doc(hidden)] pub const fn from_option(v: Option<f32>) -> Self {
        match v {
            Some(x) => Self(x),
            None => Self::NONE,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn get(self) -> Option<f32> {
        if self.0.is_nan() { None } else { Some(self.0) }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)] pub fn is_none(self) -> bool {
        self.0.is_nan()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)] pub fn is_none_or(self, f: impl FnOnce(f32) -> bool) -> bool {
        self.get().is_none_or(f)
    }
}

impl PartialEq for CompactOptF32 {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.get() == other.get()
    }
}

impl PartialEq<Option<f32>> for CompactOptF32 {
    #[inline]
    fn eq(&self, other: &Option<f32>) -> bool {
        self.get() == *other
    }
}

impl std::fmt::Debug for CompactOptF32 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.get().fmt(f)
    }
}

/// Host-neutral wheel input in window points (before dividing by `rt.zoom()`).
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct WheelInput {
    pub dx: f32,
    pub dy: f32,
    /// Raw vertical wheel ticks (notches for line-delta wheels, page counts for browser
    /// `DOM_DELTA_PAGE`), independent of OS scroll-lines scaling and preserved under Shift
    /// re-routing and page-scroll modes; `None` for pixel-precise deltas.
    pub ticks: CompactOptF32,
    /// Raw horizontal wheel ticks (notches for line-delta wheels, page counts for browser
    /// `DOM_DELTA_PAGE`), independent of OS scroll-chars scaling; `None` for pixel-precise deltas.
    pub ticks_x: CompactOptF32,
    /// Pre-shift vertical delta in window points (before dividing by `rt.zoom()`) when Shift
    /// re-routed a vertical wheel delta into `dx`; `None` when no Shift re-routing occurred.
    pub unrouted_dy: Option<f32>,
    /// Whether this input came from a page-granularity wheel event (Windows
    /// `SPI_GETWHEELSCROLLLINES == WHEEL_PAGESCROLL` or browser `DOM_DELTA_PAGE`).
    pub page: bool,
    pub mods: crate::Mods,
    pub phase: crate::GesturePhase,
    /// True when the system cancelled the gesture (`TouchPhase::Cancelled`), paired with
    /// `GesturePhase::Ended`.
    pub cancelled: bool,
    pub precise: bool,
    pub notch: bool,
    /// Whether Ctrl+wheel (without Alt/Option) tries `pinch_wheel` before scrolling.
    pub pinch: bool,
    /// Physical scroll-device classification behind this input (1 byte; keeps `WheelInput <= 36 B`).
    pub source: WheelSourceKind,
}

/// How a backend classified the physical scroll device behind a [`WheelInput`].
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum WheelSourceKind {
    /// Device kind not identified; `WheelLock` keeps its 500 ms `DeltaKind` latch.
    #[default]
    Unknown = 0,
    /// Identified non-sub-detent source (macOS AppKit, touchpad, discrete buttons, or Wayland
    /// `axis_discrete`): updates `WheelLock` immediately without sub-detent snap accumulation.
    Known = 1,
    /// Identified high-resolution sub-detent wheel (X11 XI2 `Wheel` or Wayland `axis_value120`):
    /// updates `WheelLock` immediately and accumulates `|ticks| < 1.0` on `Mandatory` snap axes.
    HiResWheel = 2,
}

impl WheelSourceKind {
    #[inline]
    #[doc(hidden)] pub const fn is_known(self) -> bool { !matches!(self, Self::Unknown) }
    #[inline]
    #[doc(hidden)] pub const fn is_sub_detent(self) -> bool { matches!(self, Self::HiResWheel) }
}

const _: () = assert!(std::mem::size_of::<WheelInput>() <= 36);

/// How [`wheel_core`] handled a wheel input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WheelOutcome {
    /// Delivered to an `on_magnify` handler via Ctrl+wheel pinch.
    Pinched,
    /// Delivered as a `WheelEvent` (or pointer-less phase boundary notification).
    Scrolled,
    /// No pointer and no pointer-less phase boundary to report.
    Ignored,
}

/// Maps a winit touch/gesture phase to Rune's `(GesturePhase, cancelled)`.
///
/// `TouchPhase::Cancelled` keeps `GesturePhase::Ended` so exhaustive matches on
/// `GesturePhase` remain unchanged while setting `cancelled = true`.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn gesture_step(phase: TouchPhase) -> (crate::GesturePhase, bool) {
    match phase {
        TouchPhase::Started => (crate::GesturePhase::Began, false),
        TouchPhase::Moved => (crate::GesturePhase::Moved, false),
        TouchPhase::Ended => (crate::GesturePhase::Ended, false),
        TouchPhase::Cancelled => (crate::GesturePhase::Ended, true),
    }
}

/// Maps a winit touch/gesture phase to Rune's `GesturePhase`.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn gesture_phase(phase: TouchPhase) -> crate::GesturePhase {
    gesture_step(phase).0
}

/// Builds a `ModifiersState` from individual shift/ctrl/alt/meta flags.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn modifiers_from_flags(shift: bool, ctrl: bool, alt: bool, meta: bool) -> ModifiersState {
    let mut state = ModifiersState::empty();
    if shift { state |= ModifiersState::SHIFT; }
    if ctrl { state |= ModifiersState::CONTROL; }
    if alt { state |= ModifiersState::ALT; }
    if meta { state |= ModifiersState::SUPER; }
    state
}

/// Builds a `ModifiersState` from browser DOM modifier and lock flags (`getModifierState`).
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn modifiers_from_web_flags(
    shift: bool,
    ctrl: bool,
    alt: bool,
    meta: bool,
    caps_lock: bool,
    num_lock: bool,
    scroll_lock: bool,
    alt_graph: bool,
    hyper: bool,
) -> ModifiersState {
    let mut state = modifiers_from_flags(shift, ctrl, alt, meta);
    if caps_lock { state |= ModifiersState::CAPS_LOCK; }
    if num_lock { state |= ModifiersState::NUM_LOCK; }
    if scroll_lock { state |= ModifiersState::SCROLL_LOCK; }
    if alt_graph { state |= ModifiersState::ALT_GRAPH; }
    if hyper { state |= ModifiersState::HYPER; }
    state
}

/// Extracts extended lock and modifier flags (`CapsLock`, `NumLock`, `ScrollLock`, `AltGraph`,
/// `Hyper`, and XKB `Meta`) from a winit `ModifiersState`.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn map_key_modifier_state(m: ModifiersState) -> crate::KeyModifierState {
    crate::KeyModifierState::default()
        .with_caps_lock(m.caps_lock())
        .with_num_lock(m.num_lock())
        .with_scroll_lock(m.scroll_lock())
        .with_alt_graph(m.alt_graph())
        .with_hyper(m.hyper_key())
        .with_xkb_meta(m.xkb_meta_key())
}

/// Layout-level logical modifier override for a winit `KeyEvent`, checked ahead of the physical
/// key code in `ModifierKeys` so AltGr, Hyper, and dedicated XKB Meta keys report their logical
/// modifier instead of the underlying physical key (such as `AltRight`, `CapsLock`, or
/// `SuperLeft`). When `Meta` only appears as a shifted level on an `Alt` key (e.g. XKB's
/// default `[ Alt_L, Meta_L ]`), `key_without_modifiers` is `NamedKey::Alt` and this returns
/// `None` so `Shift+Alt` still pairs cleanly as `AltLeft`/`AltRight`.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn logical_modifier_from_winit(
    key: &winit::keyboard::Key,
    location: winit::keyboard::KeyLocation,
    key_without_modifiers: Option<&winit::keyboard::Key>,
) -> Option<crate::Modifier> {
    use winit::keyboard::{Key as WKey, KeyLocation, NamedKey};
    match key {
        WKey::Named(NamedKey::AltGraph) => Some(crate::Modifier::AltGraph),
        WKey::Named(NamedKey::Hyper) => Some(match location {
            KeyLocation::Right => crate::Modifier::HyperRight,
            _ => crate::Modifier::HyperLeft,
        }),
        WKey::Named(NamedKey::Meta) => {
            if matches!(key_without_modifiers, Some(WKey::Named(NamedKey::Alt))) {
                return None;
            }
            Some(match location {
                KeyLocation::Right => crate::Modifier::MetaRight,
                _ => crate::Modifier::MetaLeft,
            })
        }
        _ => None,
    }
}

/// Notifies the runtime of the current modifier state; returns whether a redraw is needed.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn modifiers_core(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    mods: crate::Mods,
) -> bool {
    rt.physical_observation(app, crate::PhysicalInput::Modifiers(mods))
}

/// Updates tracked modifiers and notifies the runtime; returns whether a redraw is needed.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn modifiers(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    mods: &mut ModifiersState,
    next: ModifiersState,
) -> bool {
    *mods = next;
    rt.set_key_modifier_state(map_key_modifier_state(next));
    modifiers_core(rt, app, map_mods(*mods))
}

/// Updates tracked modifiers and notifies the runtime only when `next` differs from `*mods`.
/// Used where both DOM capture refresh and winit's `ModifiersChanged` report the same transition.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn sync_modifiers(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    mods: &mut ModifiersState,
    next: ModifiersState,
) -> bool {
    if *mods == next { return false; }
    modifiers(rt, app, mods, next)
}

/// Translates a host-neutral key input into runtime physical/logical key calls. Returns whether a
/// redraw is needed.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn keyboard_core(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    input: KeyInput,
) -> bool {
    keyboard_core_with_modifier(rt, app, input, None)
}

/// [`keyboard_core`] with a layout-level logical modifier override (such as
/// [`Modifier::AltGraph`](crate::Modifier::AltGraph)).
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn keyboard_core_with_modifier(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    input: KeyInput,
    logical_modifier: Option<crate::Modifier>,
) -> bool {
    keyboard_core_with_commands(rt, app, input, logical_modifier, crate::edit::KeyCommands::default())
}

/// [`keyboard_core_with_modifier`] carrying platform text-editing selector commands (such as
/// macOS AppKit `doCommandBySelector:` commands from `DefaultKeyBinding.dict`).
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn keyboard_core_with_commands(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    input: KeyInput,
    logical_modifier: Option<crate::Modifier>,
    commands: crate::edit::KeyCommands,
) -> bool {
    let logical = input.logical.filter(|ev| rt.media_keys() || !matches!(ev.key, crate::Key::Media(_)));
    if let Some(key) = input.physical {
        rt.physical_then_with_commands(
            app,
            crate::PhysicalInput::Key {
                key,
                mods: input.mods,
                pressed: input.pressed,
                repeat: input.repeat,
                text: input.text,
                consumed_mods: input.consumed_mods,
            },
            logical,
            input.base,
            input.unhandled,
            logical_modifier,
            commands,
        )
    } else if let Some(ev) = logical {
        if !input.pressed {
            rt.key_up(app, ev)
        } else {
            if input.repeat {
                rt.repeat_key(ev);
            } else {
                rt.key(ev);
            }
            true
        }
    } else {
        // Unmapped/unidentified key presses (such as Windows' unassigned `0xE8` mask key sent by
        // hotkey and push-to-talk tools before releasing `Alt`) still break a lone-Alt tap and the
        // `Ctrl+Shift` direction chord without requesting a redraw.
        if input.pressed
            && !matches!(
                logical_modifier,
                Some(crate::Modifier::AltLeft | crate::Modifier::AltRight)
            )
        {
            rt.disarm_modifier_chords_in_order();
        }
        false
    }
}

/// Translates a non-synthetic winit `KeyboardInput` into runtime physical/logical key calls.
/// Returns whether a redraw is needed.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[doc(hidden)] pub fn keyboard(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    event: &winit::event::KeyEvent,
    mods: ModifiersState,
    unhandled: Option<Unhandled>,
    suppress_logical: bool,
) -> bool {
    keyboard_with_commands(rt, app, event, mods, unhandled, suppress_logical, crate::edit::KeyCommands::default())
}

/// [`keyboard`] carrying platform text-editing selector commands (such as macOS AppKit
/// `doCommandBySelector:` commands from `DefaultKeyBinding.dict`).
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn keyboard_with_commands(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    event: &winit::event::KeyEvent,
    mods: ModifiersState,
    unhandled: Option<Unhandled>,
    suppress_logical: bool,
    commands: crate::edit::KeyCommands,
) -> bool {
    keyboard_with_pre_mapped(rt, app, event, mods, map_mods(mods), None, unhandled, suppress_logical, commands)
}

/// Single-pass keyboard dispatch reusing pre-mapped `mapped_mods` and optional pre-translated
/// `pre_mapped_logical` (`Some(logical)` when the caller already mapped this key press),
/// borrowing `event.key_without_modifiers` directly with zero clones.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn keyboard_with_pre_mapped(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    event: &winit::event::KeyEvent,
    mods: ModifiersState,
    mapped_mods: crate::Mods,
    pre_mapped_logical: Option<Option<crate::KeyEvent>>,
    unhandled: Option<Unhandled>,
    suppress_logical: bool,
    commands: crate::edit::KeyCommands,
) -> bool {
    rt.set_key_modifier_state(map_key_modifier_state(mods));
    let pressed = event.state == ElementState::Pressed;
    let logical = if suppress_logical || !(pressed || rt.wants_key_up()) {
        None
    } else {
        match pre_mapped_logical {
            Some(pre) => pre,
            None => map_key_event_with_mods(event, mods, mapped_mods),
        }
    }
    .filter(|ev| rt.media_keys() || !matches!(ev.key, crate::Key::Media(_)));
    let key_without_mods = key_without_modifiers_ref(event);
    let logical_modifier = logical_modifier_from_winit(&event.logical_key, event.location, key_without_mods);
    let physical = match event.physical_key {
        PhysicalKey::Code(key) => Some(key),
        PhysicalKey::Unidentified(_) => None,
    };
    let text = (!suppress_logical).then(|| platform_text(event)).flatten();
    let consumed_mods = consumed_mods_for_key(mapped_mods, text.as_deref(), key_without_mods);
    let commands = if pressed && !suppress_logical { commands } else { crate::edit::KeyCommands::default() };
    keyboard_core_with_commands(
        rt,
        app,
        KeyInput {
            physical,
            logical,
            base: key_base_from(event, key_without_mods, mapped_mods),
            mods: mapped_mods,
            pressed,
            repeat: event.repeat,
            unhandled: (!suppress_logical).then_some(unhandled).flatten(),
            text,
            consumed_mods,
        },
        logical_modifier,
        commands,
    )
}

/// Queues a macOS Option dead-key press paired with its deferred IME preedit so key handlers get
/// first refusal before composition begins.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn dead_key_with_preedit(
    rt: &mut RuntimeCore,
    event: &winit::event::KeyEvent,
    mods: ModifiersState,
    preedit: crate::edit::Ime,
) {
    rt.set_key_modifier_state(map_key_modifier_state(mods));
    let mapped_mods = map_mods(mods);
    let logical = map_key_event_with_mods(event, mods, mapped_mods);
    let physical = match event.physical_key {
        PhysicalKey::Code(key) => Some(key),
        PhysicalKey::Unidentified(_) => None,
    };
    let base = key_base_from(event, key_without_modifiers_ref(event), mapped_mods);
    if let Some(ev) = logical {
        rt.dead_key(ev, physical, base, preedit);
    } else {
        rt.ime(preedit);
    }
}

/// Releases held keys, cancels active pointer/drag capture, finishes open IME composition,
/// and clears host modifier/control-click tracking when a host hides without a blur.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn hide_reset(
    rt: &mut RuntimeCore,
    mods: &mut ModifiersState,
    control_click: &mut bool,
) {
    *mods = ModifiersState::empty();
    *control_click = false;
    rt.set_key_modifier_state(crate::KeyModifierState::default());
    rt.cancel_pointer();
    rt.finish_composition();
    rt.keys_lost_without_app();
}

/// Samples OS accessibility preferences (reduced motion, contrast theme, increased contrast,
/// full keyboard access, and double-click interval) onto `rt`.
///
/// Called on window and overlay construction and before reveal so non-activating hosts—which never
/// receive `WindowEvent::Focused` and have no native handle to hear `WM_SETTINGCHANGE` before
/// creation or while parked—reflect current preferences on their first draw.
#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
#[doc(hidden)] pub fn refresh_accessibility_preferences(rt: &mut RuntimeCore) {
    rt.set_system_reduced_motion(crate::platform::preferences::reduced_motion());
    rt.set_natural_scrolling(crate::platform::preferences::natural_scrolling());
    let screen_reader = crate::a11y_host::system_screen_reader_active();
    rt.set_system_screen_reader(screen_reader);
    #[cfg(all(feature = "accessibility", target_os = "windows"))]
    rt.set_a11y_expand_static_text_runs(screen_reader);
    rt.set_system_caret_blink(crate::platform::caret_blink::current());
    rt.set_system_double_click_interval(crate::platform::preferences::double_click_interval());
    let contrast = crate::platform::preferences::contrast();
    rt.set_system_contrast(contrast);
    rt.set_system_increased_contrast(crate::platform::preferences::increased_contrast_with(contrast.is_some()));
    rt.set_system_text_scale(crate::platform::text_scale::current());
    rt.set_system_reduced_transparency(crate::platform::preferences::reduced_transparency());
    rt.set_bold_text(crate::platform::preferences::bold_text());
    rt.set_button_shapes(crate::platform::preferences::button_shapes());
    rt.set_differentiate_without_color(crate::platform::preferences::differentiate_without_color());
    rt.set_invert_colors(crate::platform::preferences::invert_colors());
    rt.set_full_keyboard_access(crate::platform::preferences::full_keyboard_access());
    #[cfg(target_os = "windows")]
    {
        rt.sync_windows_tablet_mode();
        rt.sync_windows_hour_cycle();
    }
    #[cfg(not(target_os = "windows"))]
    rt.sync_os_hour_cycle(crate::platform::hour_cycle::current());
}

/// Refreshes OS accessibility and appearance preferences sampled on window/overlay focus changes.
#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
#[doc(hidden)] pub fn refresh_focus_preferences(
    rt: &mut RuntimeCore,
    scroll_bars_override: Option<crate::platform::scroll_bars::ScrollBars>,
) {
    refresh_accessibility_preferences(rt);
    rt.set_system_scroll_bars_state(crate::platform::scroll_bars::reread().with_override(scroll_bars_override));
}
