//! The desktop's light/dark, contrast, reduced-motion and double-click preferences on Linux, from
//! the XDG desktop portal (`org.freedesktop.portal.Settings`: `org.freedesktop.appearance`
//! `color-scheme`, `contrast` and `reduced-motion`, `org.gnome.desktop.interface`
//! `enable-animations` / `overlay-scrolling` (for portals such as `xdg-desktop-portal-gtk`
//! and GNOME), and `org.gnome.desktop.peripherals.mouse` `double-click` in milliseconds).
//! winit reports no theme on Wayland unless the app set one, so hosts ask here before falling back
//! to dark. One worker thread, started when the event loop is made (`begin`), so that a portal
//! that is up has answered before the first window asks, reads the settings once and follows
//! `SettingChanged`, falling back once on that worker to `kdeglobals` or GSettings when the
//! portal does not answer motion, contrast or double-click keys; any change asks every window to
//! redraw, which rereads the cached atomics without touching disk or D-Bus on the UI thread. The
//! same worker reads and follows the keys an app asked for (`desktop_settings`).

use std::sync::{OnceLock, atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering}};

use crate::platform::preferences::{DEFAULT_DOUBLE_CLICK_MS, clamp_double_click_ms};
use crate::platform::text_scale::{DEFAULT as DEFAULT_TEXT_SCALE, from_f64 as text_scale_from_f64};

/// Stored state: `UNKNOWN` before the portal or fallback answers (or when none is reachable);
/// once answered, `DARK` or `LIGHT` sits in the lower two bits, and `PORTAL_SCHEME_BIT` marks
/// an authoritative XDG Settings portal answer so the one-shot fallback cannot overwrite it.
#[doc(hidden)] pub const UNKNOWN: u8 = 0;
const DARK: u8 = 1;
const LIGHT: u8 = 2;
const SCHEME_VALUE_MASK: u8 = 0b11;
const PORTAL_SCHEME_BIT: u8 = 1 << 2;

/// Reduced-motion bitfield in an `AtomicU8`:
/// - `PORTAL_REDUCED_KNOWN` / `PORTAL_REDUCED_ON`: `org.freedesktop.appearance` `reduced-motion` (`1` = reduced)
/// - `PORTAL_ANIM_KNOWN` / `PORTAL_ANIM_DISABLED`: `org.gnome.desktop.interface` `enable-animations` (`false` = reduced)
/// - `FALLBACK_REDUCED_ON`: one-shot fallback read on the worker thread when neither portal key answered
const PORTAL_REDUCED_KNOWN: u8 = 1 << 0;
const PORTAL_REDUCED_ON: u8 = 1 << 1;
const PORTAL_ANIM_KNOWN: u8 = 1 << 2;
const PORTAL_ANIM_DISABLED: u8 = 1 << 3;
const FALLBACK_REDUCED_ON: u8 = 1 << 4;

/// Encodes a portal `color-scheme` value into the stored state. Once the portal answers, only `1`
/// resolves to dark; `0`, `2` and unknown values resolve to light (matching Chromium, Firefox and
/// libadwaita, and GNOME's Default style which reports `0`).
#[doc(hidden)] pub fn encode_scheme(scheme: u32) -> u8 {
    if scheme == 1 { DARK } else { LIGHT }
}

/// Whether the Settings portal has answered `org.freedesktop.appearance` `color-scheme`.
#[doc(hidden)] pub fn has_portal_scheme(stored: u8) -> bool {
    stored & PORTAL_SCHEME_BIT != 0
}

/// Decodes the stored state into `Some(true)` dark, `Some(false)` light, or `None` when neither
/// the portal nor a fallback has answered.
#[doc(hidden)] pub fn stored_dark(stored: u8) -> Option<bool> {
    match stored & SCHEME_VALUE_MASK {
        DARK => Some(true),
        LIGHT => Some(false),
        _ => None,
    }
}

/// Records a portal `color-scheme` answer in `slot` and returns whether the resolved dark/light
/// state changed (including the first answer leaving `UNKNOWN`).
#[doc(hidden)] pub fn record_scheme(slot: &AtomicU8, scheme: u32) -> bool {
    let value = encode_scheme(scheme);
    let next = value | PORTAL_SCHEME_BIT;
    let prev = slot.swap(next, Ordering::Relaxed);
    (prev & SCHEME_VALUE_MASK) != value
}

/// Records a one-shot fallback `color-scheme` answer (read off the UI thread when the portal did
/// not answer). Never overwrites an authoritative portal answer. Returns whether the resolved
/// dark/light state changed.
#[doc(hidden)] pub fn record_fallback_scheme(slot: &AtomicU8, dark: bool) -> bool {
    let value = if dark { DARK } else { LIGHT };
    slot.try_update(Ordering::Relaxed, Ordering::Relaxed, |prev| (!has_portal_scheme(prev)).then_some(value))
        .is_ok_and(|prev| (prev & SCHEME_VALUE_MASK) != value)
}

/// A run's first frame takes the scheme the last run saw (`last`), unless the portal has answered
/// already: its answer is newer than any run's. Returns whether the seed was stored.
#[doc(hidden)] pub fn seed_scheme(slot: &AtomicU8, dark: bool) -> bool {
    slot.compare_exchange(UNKNOWN, if dark { DARK } else { LIGHT }, Ordering::Relaxed, Ordering::Relaxed).is_ok()
}

/// The last run's reduced motion, where the fallback's answer goes: a portal's motion key, when
/// one answers, decides instead, and the fallback read replaces it when none does.
#[doc(hidden)] pub fn seed_reduced_motion(slot: &AtomicU8, reduced: bool) {
    update_motion(slot, |bits| if has_portal_motion(bits) || !reduced { bits } else { bits | FALLBACK_REDUCED_ON });
}

/// Whether at least one Settings portal reduced-motion key has answered.
#[doc(hidden)] pub fn has_portal_motion(bits: u8) -> bool {
    bits & (PORTAL_REDUCED_KNOWN | PORTAL_ANIM_KNOWN) != 0
}

/// Resolves the stored motion bits to the effective reduced-motion preference.
/// Once either portal key answers, the portal is authoritative (either `reduced-motion == 1`
/// or `enable-animations == false` requests reduced motion); otherwise the one-shot fallback
/// value applies.
#[doc(hidden)] pub fn resolved_reduced_motion(bits: u8) -> bool {
    if has_portal_motion(bits) {
        bits & (PORTAL_REDUCED_ON | PORTAL_ANIM_DISABLED) != 0
    } else {
        bits & FALLBACK_REDUCED_ON != 0
    }
}

fn set_bit(bits: u8, mask: u8, on: bool) -> u8 {
    if on { bits | mask } else { bits & !mask }
}

fn update_resolved_u8(slot: &AtomicU8, update: impl Fn(u8) -> u8, resolve: fn(u8) -> bool) -> bool {
    let mut next = 0;
    let prev = slot
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |prev| {
            next = update(prev);
            Some(next)
        })
        .unwrap_or_else(|x| x);
    resolve(prev) != resolve(next)
}

fn update_motion(slot: &AtomicU8, update: impl Fn(u8) -> u8) -> bool {
    update_resolved_u8(slot, update, resolved_reduced_motion)
}

/// Records `org.freedesktop.appearance` `reduced-motion` (`1` = reduced motion, `0` and unknown
/// values = no preference per the XDG Settings portal spec). Returns whether the effective
/// reduced-motion state changed.
#[doc(hidden)] pub fn record_reduced_motion(slot: &AtomicU8, value: u32) -> bool {
    update_motion(slot, |b| set_bit(b | PORTAL_REDUCED_KNOWN, PORTAL_REDUCED_ON, value == 1))
}

/// Records `org.gnome.desktop.interface` `enable-animations` (`false` = reduced motion).
/// Returns whether the effective reduced-motion state changed.
#[doc(hidden)] pub fn record_enable_animations(slot: &AtomicU8, enabled: bool) -> bool {
    update_motion(slot, |b| set_bit(b | PORTAL_ANIM_KNOWN, PORTAL_ANIM_DISABLED, !enabled))
}

/// Records the one-shot fallback result (read off the UI thread when the portal answered neither
/// motion key). Returns whether the effective reduced-motion state changed.
#[doc(hidden)] pub fn record_fallback_reduced_motion(slot: &AtomicU8, reduced: bool) -> bool {
    update_motion(slot, |b| set_bit(b, FALLBACK_REDUCED_ON, reduced))
}

/// Bitfield for portal boolean `u32` flags (`contrast`, `reduced-transparency`): `1` = enabled,
/// `0` / unknown = no preference. Once the portal answers (`PORTAL_FLAG_KNOWN`), it overrides the
/// one-shot fallback (`FALLBACK_FLAG_ON`).
const PORTAL_FLAG_KNOWN: u8 = 1 << 0;
const PORTAL_FLAG_ON: u8 = 1 << 1;
const FALLBACK_FLAG_ON: u8 = 1 << 2;

fn has_portal_flag(bits: u8) -> bool { bits & PORTAL_FLAG_KNOWN != 0 }
fn resolved_flag(bits: u8) -> bool {
    if has_portal_flag(bits) { bits & PORTAL_FLAG_ON != 0 } else { bits & FALLBACK_FLAG_ON != 0 }
}
fn update_flag(slot: &AtomicU8, update: impl Fn(u8) -> u8) -> bool {
    update_resolved_u8(slot, update, resolved_flag)
}
fn record_flag(slot: &AtomicU8, value: u32) -> bool {
    update_flag(slot, |b| set_bit(b | PORTAL_FLAG_KNOWN, PORTAL_FLAG_ON, value == 1))
}
fn record_fallback_flag(slot: &AtomicU8, on: bool) -> bool {
    update_flag(slot, |b| set_bit(b, FALLBACK_FLAG_ON, on))
}

#[doc(hidden)] pub fn has_portal_contrast(bits: u8) -> bool { has_portal_flag(bits) }
#[doc(hidden)] pub fn resolved_contrast(bits: u8) -> bool { resolved_flag(bits) }
#[doc(hidden)] pub fn record_contrast(slot: &AtomicU8, value: u32) -> bool { record_flag(slot, value) }
#[doc(hidden)] pub fn record_fallback_contrast(slot: &AtomicU8, more: bool) -> bool { record_fallback_flag(slot, more) }
#[doc(hidden)] pub fn resolved_reduced_transparency(bits: u8) -> bool { resolved_flag(bits) }
#[doc(hidden)] pub fn record_reduced_transparency(slot: &AtomicU8, value: u32) -> bool { record_flag(slot, value) }

/// Stored double-click interval in an `AtomicU32`:
/// - `0` (`DOUBLE_CLICK_UNKNOWN`) when neither the portal nor fallback has answered
/// - lower 31 bits: clamped interval in milliseconds (`50..=5000`)
/// - top bit (`PORTAL_DOUBLE_CLICK_BIT`): set once the Settings portal has answered, so the
///   one-shot fallback cannot overwrite an authoritative portal value
#[doc(hidden)] pub const DOUBLE_CLICK_UNKNOWN: u32 = 0;
const PORTAL_DOUBLE_CLICK_BIT: u32 = 1 << 31;
const DOUBLE_CLICK_MS_MASK: u32 = !PORTAL_DOUBLE_CLICK_BIT;

/// Whether the Settings portal has answered `org.gnome.desktop.peripherals.mouse` `double-click`.
#[doc(hidden)] pub fn has_portal_double_click(stored: u32) -> bool {
    stored & PORTAL_DOUBLE_CLICK_BIT != 0
}

/// Decodes the stored double-click interval into seconds, or `None` when unanswered.
#[doc(hidden)] pub fn stored_double_click_secs(stored: u32) -> Option<f64> {
    let ms = stored & DOUBLE_CLICK_MS_MASK;
    (ms > 0).then(|| f64::from(ms) / 1000.0)
}

/// Effective double-click interval in milliseconds (treating unanswered as the 500 ms default).
#[doc(hidden)] pub fn effective_double_click_ms(stored: u32) -> u32 {
    let ms = stored & DOUBLE_CLICK_MS_MASK;
    if ms > 0 { ms } else { DEFAULT_DOUBLE_CLICK_MS }
}

/// Records a portal `double-click` interval (milliseconds, clamped to `50..=5000`). Returns
/// whether the effective interval changed.
#[doc(hidden)] pub fn record_double_click(slot: &AtomicU32, ms: u32) -> bool {
    let Some(clamped) = clamp_double_click_ms(ms) else { return false };
    let next = clamped | PORTAL_DOUBLE_CLICK_BIT;
    let prev = slot.swap(next, Ordering::Relaxed);
    effective_double_click_ms(prev) != clamped
}

/// Records the one-shot fallback `double-click` interval (read off the UI thread when the portal
/// did not answer the key). Does not overwrite a portal answer. Returns whether the effective
/// interval changed.
#[doc(hidden)] pub fn record_fallback_double_click(slot: &AtomicU32, ms: u32) -> bool {
    let Some(clamped) = clamp_double_click_ms(ms) else { return false };
    slot.try_update(Ordering::Relaxed, Ordering::Relaxed, |prev| (!has_portal_double_click(prev)).then_some(clamped))
        .is_ok_and(|prev| effective_double_click_ms(prev) != clamped)
}

/// Stored `org.gnome.desktop.interface` `text-scaling-factor` in an `AtomicU64`:
/// - `0` (`TEXT_SCALE_UNKNOWN`) when neither the portal nor fallback has answered
/// - lower 32 bits: sanitized `f32::to_bits()` (always non-zero since positive)
/// - bit 32 (`PORTAL_TEXT_SCALE_BIT`): set once the Settings portal has answered, so the
///   one-shot fallback cannot overwrite an authoritative portal value
#[doc(hidden)] pub const TEXT_SCALE_UNKNOWN: u64 = 0;
const PORTAL_TEXT_SCALE_BIT: u64 = 1 << 32;
const TEXT_SCALE_BITS_MASK: u64 = 0xFFFF_FFFF;

#[doc(hidden)] pub fn has_portal_text_scale(stored: u64) -> bool {
    stored & PORTAL_TEXT_SCALE_BIT != 0
}

#[doc(hidden)] pub fn stored_text_scale(stored: u64) -> Option<f32> {
    let bits = (stored & TEXT_SCALE_BITS_MASK) as u32;
    (bits != 0).then(|| f32::from_bits(bits))
}

#[doc(hidden)] pub fn effective_text_scale(stored: u64) -> f32 {
    stored_text_scale(stored).unwrap_or(DEFAULT_TEXT_SCALE)
}

/// Records a portal `text-scaling-factor` answer. Returns whether the effective scale changed.
#[doc(hidden)] pub fn record_text_scale(slot: &AtomicU64, scale: f64) -> bool {
    let Some(clamped) = text_scale_from_f64(scale) else { return false };
    let next = u64::from(clamped.to_bits()) | PORTAL_TEXT_SCALE_BIT;
    let prev = slot.swap(next, Ordering::Relaxed);
    effective_text_scale(prev).to_bits() != clamped.to_bits()
}

/// Records the one-shot fallback `text-scaling-factor` answer (off the UI thread). Does not
/// overwrite a portal answer. Returns whether the effective scale changed.
#[doc(hidden)] pub fn record_fallback_text_scale(slot: &AtomicU64, scale: f32) -> bool {
    let Some(clamped) = crate::platform::text_scale::sanitize(scale) else { return false };
    let next = u64::from(clamped.to_bits());
    slot.try_update(Ordering::Relaxed, Ordering::Relaxed, |prev| (!has_portal_text_scale(prev)).then_some(next))
        .is_ok_and(|prev| effective_text_scale(prev).to_bits() != clamped.to_bits())
}

#[doc(hidden)] pub const APPEARANCE_NAMESPACE: &str = "org.freedesktop.appearance";
#[doc(hidden)] pub const COLOR_SCHEME_KEY: &str = "color-scheme";
#[doc(hidden)] pub const ACCENT_COLOR_KEY: &str = "accent-color";
#[doc(hidden)] pub const CONTRAST_KEY: &str = "contrast";
#[doc(hidden)] pub const REDUCED_MOTION_KEY: &str = "reduced-motion";
#[doc(hidden)] pub const REDUCED_TRANSPARENCY_KEY: &str = "reduced-transparency";
#[doc(hidden)] pub const BUTTON_PLACEMENT_KEY: &str = "button-placement";
#[doc(hidden)] pub const CLOCK_UNKNOWN: u8 = 0;
const CLOCK_H12: u8 = 1;
const CLOCK_H24: u8 = 2;
const CLOCK_VALUE_MASK: u8 = 0b11;
const PORTAL_CLOCK_BIT: u8 = 1 << 2;

fn encode_hour_cycle(cycle: crate::HourCycle) -> u8 {
    match cycle { crate::HourCycle::H12 => CLOCK_H12, crate::HourCycle::H24 => CLOCK_H24 }
}

#[doc(hidden)] pub fn has_portal_clock_format(stored: u8) -> bool { stored & PORTAL_CLOCK_BIT != 0 }

#[doc(hidden)] pub fn stored_clock_format(stored: u8) -> Option<crate::HourCycle> {
    match stored & CLOCK_VALUE_MASK {
        CLOCK_H12 => Some(crate::HourCycle::H12),
        CLOCK_H24 => Some(crate::HourCycle::H24),
        _ => None,
    }
}

#[doc(hidden)] pub fn record_clock_format(slot: &AtomicU8, raw: &str) -> bool {
    let Some(cycle) = rune_core::hour_cycle::from_gnome_clock_format(raw) else { return false };
    let value = encode_hour_cycle(cycle);
    let prev = slot.swap(value | PORTAL_CLOCK_BIT, Ordering::Relaxed);
    (prev & CLOCK_VALUE_MASK) != value
}

#[doc(hidden)] pub fn record_fallback_clock_format(slot: &AtomicU8, cycle: crate::HourCycle) -> bool {
    let value = encode_hour_cycle(cycle);
    slot.try_update(Ordering::Relaxed, Ordering::Relaxed, |prev| (!has_portal_clock_format(prev)).then_some(value))
        .is_ok_and(|prev| (prev & CLOCK_VALUE_MASK) != value)
}

#[doc(hidden)] pub const GNOME_INTERFACE_NAMESPACE: &str = "org.gnome.desktop.interface";
#[doc(hidden)] pub const ENABLE_ANIMATIONS_KEY: &str = "enable-animations";
#[doc(hidden)] pub const TEXT_SCALING_FACTOR_KEY: &str = "text-scaling-factor";
#[doc(hidden)] pub const CLOCK_FORMAT_KEY: &str = "clock-format";
#[doc(hidden)] pub const CURSOR_BLINK_KEY: &str = "cursor-blink";
#[doc(hidden)] pub const CURSOR_BLINK_TIME_KEY: &str = "cursor-blink-time";
#[doc(hidden)] pub const CURSOR_BLINK_TIMEOUT_KEY: &str = "cursor-blink-timeout";
#[doc(hidden)] pub const OVERLAY_SCROLLING_KEY: &str = "overlay-scrolling";
#[doc(hidden)] pub const MOUSE_NAMESPACE: &str = "org.gnome.desktop.peripherals.mouse";
#[doc(hidden)] pub const DOUBLE_CLICK_KEY: &str = "double-click";
#[doc(hidden)] pub const WM_NAMESPACE: &str = "org.gnome.desktop.wm.preferences";
#[doc(hidden)] pub const BUTTON_LAYOUT_KEY: &str = "button-layout";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PortalKey { ColorScheme, AccentColor, Contrast, ReducedMotion, ReducedTransparency, ButtonPlacement, EnableAnimations, TextScalingFactor, ClockFormat, CursorBlink, CursorBlinkTime, CursorBlinkTimeout, OverlayScrolling, DoubleClick, ButtonLayout }

/// Maps a Settings portal `(namespace, key)` to the internal Rune preference it drives, returning
/// `None` when `left_to_app` is enabled or for keys Rune does not track internally.
#[doc(hidden)] pub fn rune_key(namespace: &str, key: &str, left_to_app: bool) -> Option<PortalKey> {
    if left_to_app { return None; }
    match (namespace, key) {
        (APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY) => Some(PortalKey::ColorScheme),
        (APPEARANCE_NAMESPACE, ACCENT_COLOR_KEY) => Some(PortalKey::AccentColor),
        (APPEARANCE_NAMESPACE, CONTRAST_KEY) => Some(PortalKey::Contrast),
        (APPEARANCE_NAMESPACE, REDUCED_MOTION_KEY) => Some(PortalKey::ReducedMotion),
        (APPEARANCE_NAMESPACE, REDUCED_TRANSPARENCY_KEY) => Some(PortalKey::ReducedTransparency),
        (APPEARANCE_NAMESPACE, BUTTON_PLACEMENT_KEY) => Some(PortalKey::ButtonPlacement),
        (GNOME_INTERFACE_NAMESPACE, ENABLE_ANIMATIONS_KEY) => Some(PortalKey::EnableAnimations),
        (GNOME_INTERFACE_NAMESPACE, TEXT_SCALING_FACTOR_KEY) => Some(PortalKey::TextScalingFactor),
        (GNOME_INTERFACE_NAMESPACE, CLOCK_FORMAT_KEY) => Some(PortalKey::ClockFormat),
        (GNOME_INTERFACE_NAMESPACE, CURSOR_BLINK_KEY) => Some(PortalKey::CursorBlink),
        (GNOME_INTERFACE_NAMESPACE, CURSOR_BLINK_TIME_KEY) => Some(PortalKey::CursorBlinkTime),
        (GNOME_INTERFACE_NAMESPACE, CURSOR_BLINK_TIMEOUT_KEY) => Some(PortalKey::CursorBlinkTimeout),
        (GNOME_INTERFACE_NAMESPACE, OVERLAY_SCROLLING_KEY) => Some(PortalKey::OverlayScrolling),
        (MOUSE_NAMESPACE, DOUBLE_CLICK_KEY) => Some(PortalKey::DoubleClick),
        (WM_NAMESPACE, BUTTON_LAYOUT_KEY) => Some(PortalKey::ButtonLayout),
        _ => None,
    }
}

/// Starts the one-shot portal worker unless preferences are left to the app and the caller is not
/// `rune::desktop_setting`. Returns whether `start` ran on this call.
#[doc(hidden)] pub fn start_worker_once(watch: &OnceLock<()>, for_desktop_setting: bool, start: impl FnOnce()) -> bool {
    if !for_desktop_setting && crate::platform::preferences::left_to_app() { return false; }
    let mut started = false;
    watch.get_or_init(|| { started = true; start(); });
    started
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[doc(hidden)] pub mod dbus {
    use std::{sync::{Arc, Mutex, Weak, atomic::AtomicBool, mpsc}, time::{Duration, Instant}};
    use rune_dbus::{Connection, MatchRule, PollSource, TryRecv, Value, poll_until};
    use winit::window::Window;

    use super::*;
    use crate::platform::accent::{PortalAccent, parse_portal_accent};
    use crate::platform::caret_blink::{CaretBlinkTiming, PortalCaretBlink};
    use crate::platform::preferences::{Appearance, left_to_app};
    use crate::platform::scroll_bars::{PortalOverlayScrolling, ScrollBars};
    use crate::platform::portal::{self, DEST, PATH};

    const INTERFACE: &str = "org.freedesktop.portal.Settings";
    /// How long the portal has for its first answer, from when the worker starts, before the
    /// first window stops waiting for it (as sctk-adwaita waits for its frame's); a slower answer
    /// redraws the windows when it arrives.
    const FIRST_ANSWER: Duration = Duration::from_millis(100);
    /// Connecting, D-Bus activation of the portal and the first read.
    const RPC_TIMEOUT: Duration = Duration::from_secs(10);

    static SCHEME: AtomicU8 = AtomicU8::new(UNKNOWN);
    static ACCENT: PortalAccent = PortalAccent::new();
    static CONTRAST: AtomicU8 = AtomicU8::new(0);
    static MOTION: AtomicU8 = AtomicU8::new(0);
    static REDUCED_TRANSPARENCY: AtomicU8 = AtomicU8::new(0);
    static DOUBLE_CLICK: AtomicU32 = AtomicU32::new(DOUBLE_CLICK_UNKNOWN);
    static TEXT_SCALE: AtomicU64 = AtomicU64::new(TEXT_SCALE_UNKNOWN);
    static CLOCK_FORMAT: AtomicU8 = AtomicU8::new(CLOCK_UNKNOWN);
    static CURSOR_BLINK: PortalCaretBlink = PortalCaretBlink::new();
    static OVERLAY_SCROLLING: PortalOverlayScrolling = PortalOverlayScrolling::new();
    static WATCH: OnceLock<()> = OnceLock::new();
    /// The worker's first answer on its way, and when the worker started: the first ask takes
    /// it and waits for what is left of `FIRST_ANSWER`; an ask meanwhile waits behind it.
    static FIRST: Mutex<Option<(mpsc::Receiver<()>, Instant)>> = Mutex::new(None);

    /// The app gave what its last run saw (`last`): no ask waits for the portal.
    static SEEDED: AtomicBool = AtomicBool::new(false);
    /// `last`'s keeper, and the appearance it was last given (or the last run's own).
    #[allow(clippy::type_complexity)]
    static KEEP: Mutex<Option<(Box<dyn FnMut(Appearance) + Send>, Option<Appearance>)>> = Mutex::new(None);

    /// `rune::last_appearance`: `last` is what the first frame draws with until the portal
    /// answers, and `keep` gets every answer that differs from what it last had, on the worker.
    #[doc(hidden)] pub fn last(last: Option<Appearance>, keep: Box<dyn FnMut(Appearance) + Send>) {
        if left_to_app() { return; }
        let prev = KEEP.lock().unwrap_or_else(|e| e.into_inner()).replace((keep, last));
        drop(prev);
        let Some(last) = last else { return };
        if let Some(dark) = last.dark { seed_scheme(&SCHEME, dark); }
        seed_reduced_motion(&MOTION, last.reduced_motion);
        SEEDED.store(true, Ordering::Relaxed);
    }

    /// Gives the keeper the appearance as it stands, when it isn't what the keeper last had.
    fn keep_now() {
        let now = Appearance { dark: stored_dark(SCHEME.load(Ordering::Relaxed)), reduced_motion: resolved_reduced_motion(MOTION.load(Ordering::Relaxed)) };
        let mut keeper = KEEP.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((keep, had)) = keeper.as_mut() && *had != Some(now) {
            keep(now);
            *had = Some(now);
        }
    }

    /// Starts the worker, if it isn't started, without waiting for it. An event loop calls this
    /// before it is built: the worker's connection, its reads and its fallback (which loads
    /// GSettings) then run beside the app's setup, not in the first window's creation.
    /// Skipped when the app called `leave_preferences_to_app()`.
    #[doc(hidden)] pub fn begin() {
        start_worker_once(&WATCH, false, start);
    }

    /// Starts the portal worker for an explicit `rune::desktop_setting` watch even when
    /// `leave_preferences_to_app()` is set.
    #[doc(hidden)] pub fn begin_for_desktop_setting() {
        start_worker_once(&WATCH, true, start);
    }

    /// The first ask: waits for the worker's first answer, until `FIRST_ANSWER` after it started.
    /// With the last run's appearance to draw with (`last`) it doesn't wait: the answer, when it
    /// differs, redraws the windows. Skipped when the app called `leave_preferences_to_app()`.
    #[doc(hidden)] pub fn first_answer() {
        if left_to_app() { return; }
        start_worker_once(&WATCH, false, start);
        let mut first = FIRST.lock().unwrap_or_else(|e| e.into_inner());
        let Some((answer, started)) = first.take() else { return };
        if SEEDED.load(Ordering::Relaxed) { return; }
        answer.recv_timeout(FIRST_ANSWER.saturating_sub(started.elapsed())).ok();
    }
    static WINDOWS: Mutex<Vec<Weak<Window>>> = Mutex::new(Vec::new());

    fn read_pref<T>(fallback: T, get: impl FnOnce() -> T) -> T {
        if left_to_app() { return fallback; }
        first_answer();
        get()
    }

    /// Some(true) when the desktop prefers dark, Some(false) light (including portal `0` "no
    /// preference", which GNOME's Default style reports), or None when no portal has answered.
    #[doc(hidden)] pub fn dark() -> Option<bool> { read_pref(None, || stored_dark(SCHEME.load(Ordering::Relaxed))) }

    /// Whether the desktop asks for reduced motion, cached from the Settings portal (or a
    /// one-shot off-UI-thread fallback when the portal answers neither motion key).
    #[doc(hidden)] pub fn reduced_motion() -> bool { read_pref(false, || resolved_reduced_motion(MOTION.load(Ordering::Relaxed))) }

    /// Cached `org.freedesktop.appearance` `accent-color`, or `None` if unanswered/left to app.
    #[doc(hidden)] pub fn accent() -> Option<crate::SystemAccent> { read_pref(None, || ACCENT.get()) }

    /// Whether the desktop asks for higher contrast (`org.freedesktop.appearance` `contrast`).
    #[doc(hidden)] pub fn increased_contrast() -> bool { read_pref(false, || resolved_contrast(CONTRAST.load(Ordering::Relaxed))) }

    /// Whether the desktop asks to reduce transparency (`org.freedesktop.appearance`
    /// `reduced-transparency`), defaulting to `false` when the portal does not answer.
    #[doc(hidden)] pub fn reduced_transparency() -> bool { read_pref(false, || resolved_reduced_transparency(REDUCED_TRANSPARENCY.load(Ordering::Relaxed))) }

    /// The desktop's configured double-click interval in seconds, cached from the Settings portal
    /// (`org.gnome.desktop.peripherals.mouse` `double-click`) or a one-shot off-UI-thread
    /// fallback when the portal does not answer that key, or `None` when neither answered.
    #[doc(hidden)] pub fn double_click_interval() -> Option<f64> { read_pref(None, || stored_double_click_secs(DOUBLE_CLICK.load(Ordering::Relaxed))) }

    /// The desktop's configured text-scaling factor (`org.gnome.desktop.interface`
    /// `text-scaling-factor`), cached from the Settings portal or a one-shot off-UI-thread
    /// GSettings fallback, defaulting to `1.0` when neither answered.
    #[doc(hidden)] pub fn text_scale() -> f32 { read_pref(DEFAULT_TEXT_SCALE, || effective_text_scale(TEXT_SCALE.load(Ordering::Relaxed))) }

    /// The desktop's configured clock format (`org.gnome.desktop.interface` `clock-format`),
    /// cached from the Settings portal or a one-shot off-UI-thread fallback, or `None` when
    /// unanswered. Never blocks the UI thread: starts the background portal/GSettings worker if
    /// needed and returns the cached value immediately; when the worker resolves a clock format,
    /// `redraw_windows` wakes tracked windows so views re-sync reactively.
    #[doc(hidden)] pub fn hour_cycle() -> Option<crate::HourCycle> {
        if left_to_app() { return None; }
        start_worker_once(&WATCH, false, start);
        stored_clock_format(CLOCK_FORMAT.load(Ordering::Relaxed))
    }

    /// The desktop's configured caret blink timing (`org.gnome.desktop.interface` `cursor-blink`
    /// and `cursor-blink-time`), or `None` when neither the portal nor fallback has answered.
    #[doc(hidden)] pub fn caret_blink() -> Option<Option<CaretBlinkTiming>> { read_pref(None, || CURSOR_BLINK.resolved()) }

    /// GNOME's `org.gnome.desktop.interface` `overlay-scrolling` setting mapped to [`ScrollBars`].
    #[doc(hidden)] pub fn scroll_bars() -> ScrollBars { read_pref(ScrollBars::WhenScrolling, || OVERLAY_SCROLLING.bars()) }

    /// Redraws `window` whenever a watched portal preference changes; its redraw rereads
    /// [`dark`], [`increased_contrast`], [`reduced_motion`] and [`double_click_interval`].
    #[doc(hidden)] pub fn follow(window: &Arc<Window>) {
        if left_to_app() { return; }
        let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
        windows.retain(|w| w.strong_count() > 0);
        windows.push(Arc::downgrade(window));
    }

    /// Unwraps a `u32` portal value (`color-scheme`, `contrast`, `reduced-motion`). Portals
    /// answer `v`, and `Read` (before `ReadOne`) wraps it twice.
    #[doc(hidden)] pub fn scheme(value: &Value) -> Option<u32> {
        value.as_u32()
    }

    /// Unwraps a `bool` portal value (`org.gnome.desktop.interface` `enable-animations`).
    #[doc(hidden)] pub fn bool_value(value: &Value) -> Option<bool> {
        value.as_bool()
    }

    /// Unwraps a positive millisecond portal value (`org.gnome.desktop.peripherals.mouse`
    /// `double-click`, exposed as `i32` by GSettings portals or `u32`). Returns `None` for
    /// non-positive or non-integer values.
    #[doc(hidden)] pub fn millis_value(value: &Value) -> Option<u32> {
        match value.unwrap_variants() {
            Value::I32(ms) => u32::try_from(*ms).ok().filter(|&ms| ms > 0),
            Value::U32(ms) => (*ms > 0).then_some(*ms),
            _ => None,
        }
    }

    /// Unwraps a floating-point portal value (`org.gnome.desktop.interface` `text-scaling-factor`).
    #[doc(hidden)] pub fn f64_value(value: &Value) -> Option<f64> {
        match value.unwrap_variants() {
            Value::F64(x) => Some(*x),
            Value::I32(x) => Some(f64::from(*x)),
            Value::U32(x) => Some(f64::from(*x)),
            _ => None,
        }
    }

    fn blink_time_value(value: &Value) -> Option<u32> {
        match value.unwrap_variants() {
            Value::I32(ms) => Some(if *ms <= 0 { 0 } else { *ms as u32 }),
            Value::U32(ms) => Some(*ms),
            _ => None,
        }
    }

    /// Unwraps a string portal value (`org.gnome.desktop.wm.preferences` `button-layout`).
    #[doc(hidden)] pub fn string_value(value: &Value) -> Option<&str> {
        value.as_str()
    }

    fn redraw_windows() {
        let live: Vec<_> = {
            let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
            windows.retain(|w| w.strong_count() > 0);
            windows.iter().filter_map(Weak::upgrade).collect()
        };
        for window in live { window.request_redraw(); }
    }

    fn store_scheme(value: &Value) { if let Some(v) = scheme(value) && record_scheme(&SCHEME, v) { redraw_windows(); } }
    fn store_accent(value: &Value) { if let Some(c) = parse_portal_accent(value) && ACCENT.record(c) { redraw_windows(); } }
    fn store_contrast(value: &Value) { if let Some(v) = scheme(value) && record_contrast(&CONTRAST, v) { redraw_windows(); } }
    fn store_reduced_motion(value: &Value) { if let Some(v) = scheme(value) && record_reduced_motion(&MOTION, v) { redraw_windows(); } }
    fn store_reduced_transparency(value: &Value) { if let Some(v) = scheme(value) && record_reduced_transparency(&REDUCED_TRANSPARENCY, v) { redraw_windows(); } }
    fn store_enable_animations(value: &Value) { if let Some(v) = bool_value(value) && record_enable_animations(&MOTION, v) { redraw_windows(); } }
    fn store_overlay_scrolling(value: &Value) { if let Some(v) = bool_value(value) && OVERLAY_SCROLLING.record_portal(v) { redraw_windows(); } }
    fn store_double_click(value: &Value) { if let Some(v) = millis_value(value) && record_double_click(&DOUBLE_CLICK, v) { redraw_windows(); } }
    fn store_text_scale(value: &Value) { if let Some(s) = f64_value(value) && record_text_scale(&TEXT_SCALE, s) { redraw_windows(); } }
    fn store_clock_format(value: &Value) { if let Some(s) = string_value(value) && record_clock_format(&CLOCK_FORMAT, s) { redraw_windows(); } }
    fn store_cursor_blink(value: &Value) { if let Some(on) = bool_value(value) && CURSOR_BLINK.record_portal_on(on) { redraw_windows(); } }
    fn store_cursor_blink_time(value: &Value) { if let Some(ms) = blink_time_value(value) && CURSOR_BLINK.record_portal_time(ms) { redraw_windows(); } }
    fn sync_cursor_blink_timeout() { rune_core::runtime_pods::caret_blink::set_system_idle_timeout_secs(CURSOR_BLINK.resolved_timeout_secs().map(f64::from)); }
    fn store_cursor_blink_timeout(value: &Value) { if let Some(secs) = millis_value(value) && CURSOR_BLINK.record_portal_timeout(secs) { sync_cursor_blink_timeout(); redraw_windows(); } }
    fn store_button_layout(value: &Value) { if let Some(l) = string_value(value) && crate::titlebar::linux::set_desktop_layout(l) { redraw_windows(); } }

    /// The caption buttons a window with Rune's own frame draws (`titlebar::linux`).
    fn store_button_placement(value: &Value) -> bool {
        let Some(layout) = crate::titlebar::linux::parse_portal_button_placement(value) else { return false };
        if crate::titlebar::linux::set_desktop_layout_placement(layout) { redraw_windows(); }
        true
    }

    #[doc(hidden)] pub fn start() {
        let (ready, first) = mpsc::sync_channel(1);
        let worker = std::thread::Builder::new().name("rune-appearance-portal".into()).spawn(move || {
            watch(ready);
        });
        if worker.is_ok() { *FIRST.lock().unwrap_or_else(|e| e.into_inner()) = Some((first, crate::time::now())); }
    }

    fn read_setting(conn: &Connection, namespace: &str, key: &str, timeout: Duration) -> Result<Value, bool> {
        if timeout.is_zero() {
            return Err(false);
        }
        match conn.call::<_, Value>(Some(DEST), PATH, Some(INTERFACE), "ReadOne", &(namespace, key), timeout) {
            Ok(v) => Ok(v),
            Err(first) => match conn.call::<_, Value>(Some(DEST), PATH, Some(INTERFACE), "Read", &(namespace, key), timeout) {
                Ok(v) => Ok(v),
                Err(second) => Err(portal::is_unavailable(&first) && portal::is_unavailable(&second)),
            },
        }
    }

    const INITIAL_KEYS: &[(&str, &str, fn(&Value))] = &[
        (APPEARANCE_NAMESPACE, ACCENT_COLOR_KEY, store_accent),
        (APPEARANCE_NAMESPACE, CONTRAST_KEY, store_contrast),
        (APPEARANCE_NAMESPACE, REDUCED_MOTION_KEY, store_reduced_motion),
        (APPEARANCE_NAMESPACE, REDUCED_TRANSPARENCY_KEY, store_reduced_transparency),
        (GNOME_INTERFACE_NAMESPACE, ENABLE_ANIMATIONS_KEY, store_enable_animations),
        (MOUSE_NAMESPACE, DOUBLE_CLICK_KEY, store_double_click),
        (GNOME_INTERFACE_NAMESPACE, TEXT_SCALING_FACTOR_KEY, store_text_scale),
        (GNOME_INTERFACE_NAMESPACE, CLOCK_FORMAT_KEY, store_clock_format),
        (GNOME_INTERFACE_NAMESPACE, CURSOR_BLINK_KEY, store_cursor_blink),
        (GNOME_INTERFACE_NAMESPACE, CURSOR_BLINK_TIME_KEY, store_cursor_blink_time),
        (GNOME_INTERFACE_NAMESPACE, CURSOR_BLINK_TIMEOUT_KEY, store_cursor_blink_timeout),
        (GNOME_INTERFACE_NAMESPACE, OVERLAY_SCROLLING_KEY, store_overlay_scrolling),
    ];

    fn setup_portal(app_owns_prefs: bool) -> Option<(Connection, rune_dbus::SubscriptionId)> {
        let deadline = crate::time::now() + RPC_TIMEOUT;
        let rem = || deadline.saturating_duration_since(crate::time::now());
        let conn = Connection::session_timeout(rem()).ok()?;
        // Subscribe first, so a change between the read and the subscription isn't lost.
        let rule = MatchRule::signal()
            .sender(DEST)
            .path(PATH)
            .interface(INTERFACE)
            .member("SettingChanged");
        let changes = match conn.subscribe(rule, rem()) {
            Ok(sub) => sub,
            Err(_) => {
                conn.close();
                return None;
            }
        };
        if app_owns_prefs {
            return Some((conn, changes));
        }
        let scheme_res = read_setting(&conn, APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY, rem());
        if let Ok(v) = &scheme_res { store_scheme(v); }
        let (read_ok, unavailable) = if matches!(scheme_res, Err(true)) {
            (false, true)
        } else {
            let mut read_ok = scheme_res.is_ok();
            for &(ns, key, store) in INITIAL_KEYS {
                let res = read_setting(&conn, ns, key, rem());
                if let Ok(v) = &res { store(v); }
                read_ok |= res.is_ok();
            }
            // Prefer standard XDG `button-placement` (`(asas)`); fall back to GNOME `button-layout`.
            let placement_res = read_setting(&conn, APPEARANCE_NAMESPACE, BUTTON_PLACEMENT_KEY, rem());
            read_ok |= placement_res.is_ok();
            if !placement_res.as_ref().is_ok_and(store_button_placement) {
                let res = read_setting(&conn, WM_NAMESPACE, BUTTON_LAYOUT_KEY, rem());
                if let Ok(v) = &res { store_button_layout(v); }
                read_ok |= res.is_ok();
            }
            (read_ok, false)
        };
        if !portal::should_watch_settings(read_ok, unavailable) {
            conn.close();
            return None;
        }
        Some((conn, changes))
    }

    fn apply_setting_changed(namespace: &str, key: &str, value: &Value) {
        if let Some(key_kind) = rune_key(namespace, key, left_to_app()) {
            match key_kind {
                PortalKey::ColorScheme => { store_scheme(value); keep_now(); }
                PortalKey::AccentColor => store_accent(value),
                PortalKey::Contrast => store_contrast(value),
                PortalKey::ReducedMotion => { store_reduced_motion(value); keep_now(); }
                PortalKey::ReducedTransparency => store_reduced_transparency(value),
                PortalKey::ButtonPlacement => { store_button_placement(value); }
                PortalKey::EnableAnimations => { store_enable_animations(value); keep_now(); }
                PortalKey::TextScalingFactor => store_text_scale(value),
                PortalKey::ClockFormat => store_clock_format(value),
                PortalKey::CursorBlink => store_cursor_blink(value),
                PortalKey::CursorBlinkTime => store_cursor_blink_time(value),
                PortalKey::CursorBlinkTimeout => store_cursor_blink_timeout(value),
                PortalKey::OverlayScrolling => store_overlay_scrolling(value),
                PortalKey::DoubleClick => store_double_click(value),
                PortalKey::ButtonLayout => store_button_layout(value),
            }
        }
        // Rune's own keys first; the app's callbacks run on their own thread.
        crate::platform::desktop_settings::changed(namespace, key, value);
    }

    #[doc(hidden)] pub fn watch(ready: mpsc::SyncSender<()>) {
        let app_owns_prefs = left_to_app();
        let setup = setup_portal(app_owns_prefs);
        if !app_owns_prefs && !left_to_app() {
            if !has_portal_scheme(SCHEME.load(Ordering::Relaxed))
                && let Some(dark) = crate::platform::linux_color_scheme::read_color_scheme_fallback()
                && record_fallback_scheme(&SCHEME, dark)
            { redraw_windows(); }
            if !has_portal_contrast(CONTRAST.load(Ordering::Relaxed))
                && record_fallback_contrast(&CONTRAST, crate::platform::preferences::read_increased_contrast_fallback())
            { redraw_windows(); }
            if !has_portal_motion(MOTION.load(Ordering::Relaxed))
                && record_fallback_reduced_motion(&MOTION, crate::platform::preferences::read_reduced_motion_fallback())
            { redraw_windows(); }
            if !has_portal_double_click(DOUBLE_CLICK.load(Ordering::Relaxed))
                && let Some(ms) = crate::platform::preferences::read_double_click_fallback()
                && record_fallback_double_click(&DOUBLE_CLICK, ms)
            { redraw_windows(); }
            if !has_portal_text_scale(TEXT_SCALE.load(Ordering::Relaxed))
                && let Some(scale) = crate::platform::text_scale::read_linux_fallback()
                && record_fallback_text_scale(&TEXT_SCALE, scale)
            { redraw_windows(); }
            if !has_portal_clock_format(CLOCK_FORMAT.load(Ordering::Relaxed))
                && let Some(cycle) = crate::platform::hour_cycle::read_linux_fallback()
                && record_fallback_clock_format(&CLOCK_FORMAT, cycle)
            { redraw_windows(); }
            if !CURSOR_BLINK.has_portal_on() || !CURSOR_BLINK.has_portal_time() || !CURSOR_BLINK.has_portal_timeout() {
                let fb = crate::platform::caret_blink::read_linux_fallback();
                let mut changed = false;
                if let Some(enabled) = fb.enabled { changed |= CURSOR_BLINK.record_fallback_on(enabled); }
                if let Some(ms) = fb.cycle_ms { changed |= CURSOR_BLINK.record_fallback_time(ms); }
                if let Some(secs) = fb.timeout_secs && CURSOR_BLINK.record_fallback_timeout(secs) { sync_cursor_blink_timeout(); changed = true; }
                if changed { redraw_windows(); }
            }
            if !OVERLAY_SCROLLING.has_portal()
                && let Some(overlay) = crate::platform::scroll_bars::read_linux_fallback()
                && OVERLAY_SCROLLING.record_fallback(overlay)
            { redraw_windows(); }
            if !crate::titlebar::linux::has_portal_desktop_layout()
                && let Some(layout) = crate::titlebar::linux::read_button_layout_fallback()
                && crate::titlebar::linux::set_desktop_layout_fallback(layout)
            { redraw_windows(); }
            keep_now();
        }
        ready.send(()).ok();
        let Some((conn, changes)) = setup else { return };
        // Keys an app follows (`rune::desktop_setting`) are read here, between signals, so a read
        // never lands after a newer `SettingChanged`.
        let mut reads = crate::platform::desktop_settings::take_reads();
        loop {
            while let Some(message) = conn.try_next_signal(changes) {
                if let Ok((namespace, key, value)) = message.decode_body::<(String, String, Value)>() {
                    apply_setting_changed(&namespace, &key, &value);
                }
            }
            let mut did_read = false;
            if let Some(rx) = reads.as_ref() {
                rx.clear_wakeup();
                loop {
                    match rx.try_recv() {
                        TryRecv::Item((namespace, key)) => {
                            did_read = true;
                            if let Ok(value) = read_setting(&conn, &namespace, &key, RPC_TIMEOUT) {
                                crate::platform::desktop_settings::changed(&namespace, &key, &value);
                            }
                        }
                        TryRecv::Empty => break,
                        TryRecv::Closed => {
                            reads = None;
                            break;
                        }
                    }
                }
            }
            // Synchronous `ReadOne`/`Read` RPCs drain the socket and buffer incoming
            // `SettingChanged` signals inside `conn`; re-drain them before sleeping on `poll(2)`.
            if did_read {
                continue;
            }
            let mut sources = [
                PollSource::read(conn.as_fd()),
                PollSource::optional_read(reads.as_ref().map(|r| r.as_fd())),
            ];
            let active_len = if reads.is_some() { 2 } else { 1 };
            if poll_until(&mut sources[..active_len], None).is_err() {
                break;
            }
            if sources[0].is_readable() && conn.pump_incoming().is_err() {
                break;
            }
        }
        conn.close();
    }
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[doc(hidden)] pub use dbus::{accent, begin, begin_for_desktop_setting, caret_blink, dark, double_click_interval, follow, hour_cycle, increased_contrast, last, reduced_motion, reduced_transparency, scroll_bars, text_scale};
