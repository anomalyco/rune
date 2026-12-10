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
const UNKNOWN: u8 = 0;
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
fn encode_scheme(scheme: u32) -> u8 {
    if scheme == 1 { DARK } else { LIGHT }
}

/// Whether the Settings portal has answered `org.freedesktop.appearance` `color-scheme`.
fn has_portal_scheme(stored: u8) -> bool {
    stored & PORTAL_SCHEME_BIT != 0
}

/// Decodes the stored state into `Some(true)` dark, `Some(false)` light, or `None` when neither
/// the portal nor a fallback has answered.
fn stored_dark(stored: u8) -> Option<bool> {
    match stored & SCHEME_VALUE_MASK {
        DARK => Some(true),
        LIGHT => Some(false),
        _ => None,
    }
}

/// Records a portal `color-scheme` answer in `slot` and returns whether the resolved dark/light
/// state changed (including the first answer leaving `UNKNOWN`).
fn record_scheme(slot: &AtomicU8, scheme: u32) -> bool {
    let value = encode_scheme(scheme);
    let next = value | PORTAL_SCHEME_BIT;
    let prev = slot.swap(next, Ordering::Relaxed);
    (prev & SCHEME_VALUE_MASK) != value
}

/// Records a one-shot fallback `color-scheme` answer (read off the UI thread when the portal did
/// not answer). Never overwrites an authoritative portal answer. Returns whether the resolved
/// dark/light state changed.
fn record_fallback_scheme(slot: &AtomicU8, dark: bool) -> bool {
    let value = if dark { DARK } else { LIGHT };
    let mut prev = slot.load(Ordering::Relaxed);
    loop {
        if has_portal_scheme(prev) { return false; }
        match slot.compare_exchange_weak(prev, value, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return (prev & SCHEME_VALUE_MASK) != value,
            Err(actual) => prev = actual,
        }
    }
}

/// A run's first frame takes the scheme the last run saw (`last`), unless the portal has answered
/// already: its answer is newer than any run's. Returns whether the seed was stored.
fn seed_scheme(slot: &AtomicU8, dark: bool) -> bool {
    slot.compare_exchange(UNKNOWN, if dark { DARK } else { LIGHT }, Ordering::Relaxed, Ordering::Relaxed).is_ok()
}

/// The last run's reduced motion, where the fallback's answer goes: a portal's motion key, when
/// one answers, decides instead, and the fallback read replaces it when none does.
fn seed_reduced_motion(slot: &AtomicU8, reduced: bool) {
    update_motion(slot, |bits| if has_portal_motion(bits) || !reduced { bits } else { bits | FALLBACK_REDUCED_ON });
}

/// Whether at least one Settings portal reduced-motion key has answered.
fn has_portal_motion(bits: u8) -> bool {
    bits & (PORTAL_REDUCED_KNOWN | PORTAL_ANIM_KNOWN) != 0
}

/// Resolves the stored motion bits to the effective reduced-motion preference.
/// Once either portal key answers, the portal is authoritative (either `reduced-motion == 1`
/// or `enable-animations == false` requests reduced motion); otherwise the one-shot fallback
/// value applies.
fn resolved_reduced_motion(bits: u8) -> bool {
    if has_portal_motion(bits) {
        bits & (PORTAL_REDUCED_ON | PORTAL_ANIM_DISABLED) != 0
    } else {
        bits & FALLBACK_REDUCED_ON != 0
    }
}

fn update_motion(slot: &AtomicU8, update: impl Fn(u8) -> u8) -> bool {
    let mut prev = slot.load(Ordering::Relaxed);
    loop {
        let next = update(prev);
        match slot.compare_exchange_weak(prev, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return resolved_reduced_motion(prev) != resolved_reduced_motion(next),
            Err(actual) => prev = actual,
        }
    }
}

/// Records `org.freedesktop.appearance` `reduced-motion` (`1` = reduced motion, `0` and unknown
/// values = no preference per the XDG Settings portal spec). Returns whether the effective
/// reduced-motion state changed.
fn record_reduced_motion(slot: &AtomicU8, value: u32) -> bool {
    update_motion(slot, |bits| {
        let bits = (bits | PORTAL_REDUCED_KNOWN) & !PORTAL_REDUCED_ON;
        if value == 1 { bits | PORTAL_REDUCED_ON } else { bits }
    })
}

/// Records `org.gnome.desktop.interface` `enable-animations` (`false` = reduced motion).
/// Returns whether the effective reduced-motion state changed.
fn record_enable_animations(slot: &AtomicU8, enabled: bool) -> bool {
    update_motion(slot, |bits| {
        let bits = (bits | PORTAL_ANIM_KNOWN) & !PORTAL_ANIM_DISABLED;
        if !enabled { bits | PORTAL_ANIM_DISABLED } else { bits }
    })
}

/// Records the one-shot fallback result (read off the UI thread when the portal answered neither
/// motion key). Returns whether the effective reduced-motion state changed.
fn record_fallback_reduced_motion(slot: &AtomicU8, reduced: bool) -> bool {
    update_motion(slot, |bits| {
        let bits = bits & !FALLBACK_REDUCED_ON;
        if reduced { bits | FALLBACK_REDUCED_ON } else { bits }
    })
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
    let mut prev = slot.load(Ordering::Relaxed);
    loop {
        let next = update(prev);
        match slot.compare_exchange_weak(prev, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return resolved_flag(prev) != resolved_flag(next),
            Err(actual) => prev = actual,
        }
    }
}
fn record_flag(slot: &AtomicU8, value: u32) -> bool {
    update_flag(slot, |b| {
        let b = (b | PORTAL_FLAG_KNOWN) & !PORTAL_FLAG_ON;
        if value == 1 { b | PORTAL_FLAG_ON } else { b }
    })
}
fn record_fallback_flag(slot: &AtomicU8, on: bool) -> bool {
    update_flag(slot, |b| {
        let b = b & !FALLBACK_FLAG_ON;
        if on { b | FALLBACK_FLAG_ON } else { b }
    })
}

fn has_portal_contrast(bits: u8) -> bool { has_portal_flag(bits) }
fn resolved_contrast(bits: u8) -> bool { resolved_flag(bits) }
fn record_contrast(slot: &AtomicU8, value: u32) -> bool { record_flag(slot, value) }
fn record_fallback_contrast(slot: &AtomicU8, more: bool) -> bool { record_fallback_flag(slot, more) }
fn has_portal_reduced_transparency(bits: u8) -> bool { has_portal_flag(bits) }
fn resolved_reduced_transparency(bits: u8) -> bool { resolved_flag(bits) }
fn record_reduced_transparency(slot: &AtomicU8, value: u32) -> bool { record_flag(slot, value) }
fn record_fallback_reduced_transparency(slot: &AtomicU8, reduced: bool) -> bool { record_fallback_flag(slot, reduced) }

/// Stored double-click interval in an `AtomicU32`:
/// - `0` (`DOUBLE_CLICK_UNKNOWN`) when neither the portal nor fallback has answered
/// - lower 31 bits: clamped interval in milliseconds (`50..=5000`)
/// - top bit (`PORTAL_DOUBLE_CLICK_BIT`): set once the Settings portal has answered, so the
///   one-shot fallback cannot overwrite an authoritative portal value
const DOUBLE_CLICK_UNKNOWN: u32 = 0;
const PORTAL_DOUBLE_CLICK_BIT: u32 = 1 << 31;
const DOUBLE_CLICK_MS_MASK: u32 = !PORTAL_DOUBLE_CLICK_BIT;

/// Whether the Settings portal has answered `org.gnome.desktop.peripherals.mouse` `double-click`.
fn has_portal_double_click(stored: u32) -> bool {
    stored & PORTAL_DOUBLE_CLICK_BIT != 0
}

/// Decodes the stored double-click interval into seconds, or `None` when unanswered.
fn stored_double_click_secs(stored: u32) -> Option<f64> {
    let ms = stored & DOUBLE_CLICK_MS_MASK;
    (ms > 0).then(|| f64::from(ms) / 1000.0)
}

/// Effective double-click interval in milliseconds (treating unanswered as the 500 ms default).
fn effective_double_click_ms(stored: u32) -> u32 {
    let ms = stored & DOUBLE_CLICK_MS_MASK;
    if ms > 0 { ms } else { DEFAULT_DOUBLE_CLICK_MS }
}

/// Records a portal `double-click` interval (milliseconds, clamped to `50..=5000`). Returns
/// whether the effective interval changed.
fn record_double_click(slot: &AtomicU32, ms: u32) -> bool {
    let Some(clamped) = clamp_double_click_ms(ms) else { return false };
    let next = clamped | PORTAL_DOUBLE_CLICK_BIT;
    let prev = slot.swap(next, Ordering::Relaxed);
    effective_double_click_ms(prev) != clamped
}

/// Records the one-shot fallback `double-click` interval (read off the UI thread when the portal
/// did not answer the key). Does not overwrite a portal answer. Returns whether the effective
/// interval changed.
fn record_fallback_double_click(slot: &AtomicU32, ms: u32) -> bool {
    let Some(clamped) = clamp_double_click_ms(ms) else { return false };
    let mut prev = slot.load(Ordering::Relaxed);
    loop {
        if has_portal_double_click(prev) { return false; }
        match slot.compare_exchange_weak(prev, clamped, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return effective_double_click_ms(prev) != clamped,
            Err(actual) => prev = actual,
        }
    }
}

/// Stored `org.gnome.desktop.interface` `text-scaling-factor` in an `AtomicU64`:
/// - `0` (`TEXT_SCALE_UNKNOWN`) when neither the portal nor fallback has answered
/// - lower 32 bits: sanitized `f32::to_bits()` (always non-zero since positive)
/// - bit 32 (`PORTAL_TEXT_SCALE_BIT`): set once the Settings portal has answered, so the
///   one-shot fallback cannot overwrite an authoritative portal value
const TEXT_SCALE_UNKNOWN: u64 = 0;
const PORTAL_TEXT_SCALE_BIT: u64 = 1 << 32;
const TEXT_SCALE_BITS_MASK: u64 = 0xFFFF_FFFF;

fn has_portal_text_scale(stored: u64) -> bool {
    stored & PORTAL_TEXT_SCALE_BIT != 0
}

fn stored_text_scale(stored: u64) -> Option<f32> {
    let bits = (stored & TEXT_SCALE_BITS_MASK) as u32;
    (bits != 0).then(|| f32::from_bits(bits))
}

fn effective_text_scale(stored: u64) -> f32 {
    stored_text_scale(stored).unwrap_or(DEFAULT_TEXT_SCALE)
}

/// Records a portal `text-scaling-factor` answer. Returns whether the effective scale changed.
fn record_text_scale(slot: &AtomicU64, scale: f64) -> bool {
    let Some(clamped) = text_scale_from_f64(scale) else { return false };
    let next = u64::from(clamped.to_bits()) | PORTAL_TEXT_SCALE_BIT;
    let prev = slot.swap(next, Ordering::Relaxed);
    effective_text_scale(prev).to_bits() != clamped.to_bits()
}

/// Records the one-shot fallback `text-scaling-factor` answer (off the UI thread). Does not
/// overwrite a portal answer. Returns whether the effective scale changed.
fn record_fallback_text_scale(slot: &AtomicU64, scale: f32) -> bool {
    let Some(clamped) = crate::platform::text_scale::sanitize(scale) else { return false };
    let next = u64::from(clamped.to_bits());
    let mut prev = slot.load(Ordering::Relaxed);
    loop {
        if has_portal_text_scale(prev) { return false; }
        match slot.compare_exchange_weak(prev, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return effective_text_scale(prev).to_bits() != clamped.to_bits(),
            Err(actual) => prev = actual,
        }
    }
}

const APPEARANCE_NAMESPACE: &str = "org.freedesktop.appearance";
const COLOR_SCHEME_KEY: &str = "color-scheme";
const ACCENT_COLOR_KEY: &str = "accent-color";
const CONTRAST_KEY: &str = "contrast";
const REDUCED_MOTION_KEY: &str = "reduced-motion";
const REDUCED_TRANSPARENCY_KEY: &str = "reduced-transparency";
const BUTTON_PLACEMENT_KEY: &str = "button-placement";
const GNOME_INTERFACE_NAMESPACE: &str = "org.gnome.desktop.interface";
const ENABLE_ANIMATIONS_KEY: &str = "enable-animations";
const TEXT_SCALING_FACTOR_KEY: &str = "text-scaling-factor";
const CURSOR_BLINK_KEY: &str = "cursor-blink";
const CURSOR_BLINK_TIME_KEY: &str = "cursor-blink-time";
const OVERLAY_SCROLLING_KEY: &str = "overlay-scrolling";
const MOUSE_NAMESPACE: &str = "org.gnome.desktop.peripherals.mouse";
const DOUBLE_CLICK_KEY: &str = "double-click";
const WM_NAMESPACE: &str = "org.gnome.desktop.wm.preferences";
const BUTTON_LAYOUT_KEY: &str = "button-layout";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PortalKey { ColorScheme, AccentColor, Contrast, ReducedMotion, ReducedTransparency, ButtonPlacement, EnableAnimations, TextScalingFactor, CursorBlink, CursorBlinkTime, OverlayScrolling, DoubleClick, ButtonLayout }

/// Maps a Settings portal `(namespace, key)` to the internal Rune preference it drives, returning
/// `None` when `left_to_app` is enabled or for keys Rune does not track internally.
fn rune_key(namespace: &str, key: &str, left_to_app: bool) -> Option<PortalKey> {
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
        (GNOME_INTERFACE_NAMESPACE, CURSOR_BLINK_KEY) => Some(PortalKey::CursorBlink),
        (GNOME_INTERFACE_NAMESPACE, CURSOR_BLINK_TIME_KEY) => Some(PortalKey::CursorBlinkTime),
        (GNOME_INTERFACE_NAMESPACE, OVERLAY_SCROLLING_KEY) => Some(PortalKey::OverlayScrolling),
        (MOUSE_NAMESPACE, DOUBLE_CLICK_KEY) => Some(PortalKey::DoubleClick),
        (WM_NAMESPACE, BUTTON_LAYOUT_KEY) => Some(PortalKey::ButtonLayout),
        _ => None,
    }
}

/// Starts the one-shot portal worker unless preferences are left to the app and the caller is not
/// `rune::desktop_setting`. Returns whether `start` ran on this call.
fn start_worker_once(watch: &OnceLock<()>, for_desktop_setting: bool, start: impl FnOnce()) -> bool {
    if !for_desktop_setting && crate::platform::preferences::left_to_app() { return false; }
    let mut started = false;
    watch.get_or_init(|| { started = true; start(); });
    started
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
mod dbus {
    use futures_lite::{FutureExt, StreamExt};
    use std::{sync::{Arc, Mutex, OnceLock, Weak, atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering}, mpsc}, time::{Duration, Instant}};
    use winit::window::Window;
    use zbus::{Connection, Proxy, zvariant::{OwnedValue, Value}};

    use super::{
        ACCENT_COLOR_KEY, APPEARANCE_NAMESPACE, BUTTON_LAYOUT_KEY, BUTTON_PLACEMENT_KEY,
        COLOR_SCHEME_KEY, CONTRAST_KEY, CURSOR_BLINK_KEY, CURSOR_BLINK_TIME_KEY,
        DEFAULT_TEXT_SCALE, DOUBLE_CLICK_KEY, DOUBLE_CLICK_UNKNOWN, ENABLE_ANIMATIONS_KEY,
        GNOME_INTERFACE_NAMESPACE, MOUSE_NAMESPACE, OVERLAY_SCROLLING_KEY, PortalKey, REDUCED_MOTION_KEY,
        REDUCED_TRANSPARENCY_KEY, TEXT_SCALE_UNKNOWN, TEXT_SCALING_FACTOR_KEY, UNKNOWN,
        WM_NAMESPACE, effective_text_scale, has_portal_contrast, has_portal_double_click,
        has_portal_motion, has_portal_reduced_transparency, has_portal_scheme,
        has_portal_text_scale, record_contrast, record_double_click, record_enable_animations,
        record_fallback_contrast, record_fallback_double_click, record_fallback_reduced_motion,
        record_fallback_reduced_transparency, record_fallback_scheme, record_fallback_text_scale,
        record_reduced_motion, record_reduced_transparency, record_scheme, record_text_scale,
        resolved_contrast, resolved_reduced_motion, resolved_reduced_transparency, rune_key,
        seed_reduced_motion, seed_scheme, start_worker_once, stored_dark, stored_double_click_secs,
    };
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
    pub(crate) fn last(last: Option<Appearance>, keep: Box<dyn FnMut(Appearance) + Send>) {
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
    pub(crate) fn begin() {
        start_worker_once(&WATCH, false, start);
    }

    /// Starts the portal worker for an explicit `rune::desktop_setting` watch even when
    /// `leave_preferences_to_app()` is set.
    pub(crate) fn begin_for_desktop_setting() {
        start_worker_once(&WATCH, true, start);
    }

    /// The first ask: waits for the worker's first answer, until `FIRST_ANSWER` after it started.
    /// With the last run's appearance to draw with (`last`) it doesn't wait: the answer, when it
    /// differs, redraws the windows. Skipped when the app called `leave_preferences_to_app()`.
    fn first_answer() {
        if left_to_app() { return; }
        start_worker_once(&WATCH, false, start);
        let mut first = FIRST.lock().unwrap_or_else(|e| e.into_inner());
        let Some((answer, started)) = first.take() else { return };
        if SEEDED.load(Ordering::Relaxed) { return; }
        answer.recv_timeout(FIRST_ANSWER.saturating_sub(started.elapsed())).ok();
    }
    static WINDOWS: Mutex<Vec<Weak<Window>>> = Mutex::new(Vec::new());

    /// Some(true) when the desktop prefers dark, Some(false) light (including portal `0` "no
    /// preference", which GNOME's Default style reports), or None when no portal has answered.
    pub(crate) fn dark() -> Option<bool> {
        if left_to_app() { return None; }
        first_answer();
        stored_dark(SCHEME.load(Ordering::Relaxed))
    }

    /// Whether the desktop asks for reduced motion, cached from the Settings portal (or a
    /// one-shot off-UI-thread fallback when the portal answers neither motion key).
    pub(crate) fn reduced_motion() -> bool {
        if left_to_app() { return false; }
        first_answer();
        resolved_reduced_motion(MOTION.load(Ordering::Relaxed))
    }

    /// Cached `org.freedesktop.appearance` `accent-color`, or `None` if unanswered/left to app.
    pub(crate) fn accent() -> Option<crate::SystemAccent> {
        if left_to_app() { return None; }
        first_answer();
        ACCENT.get()
    }

    /// Whether the desktop asks for higher contrast (`org.freedesktop.appearance` `contrast`).
    pub(crate) fn increased_contrast() -> bool {
        if left_to_app() { return false; }
        first_answer();
        resolved_contrast(CONTRAST.load(Ordering::Relaxed))
    }

    /// Whether the desktop asks to reduce transparency (`org.freedesktop.appearance`
    /// `reduced-transparency` or off-portal KDE `kwinrc` fallback).
    pub(crate) fn reduced_transparency() -> bool {
        if left_to_app() { return false; }
        first_answer();
        resolved_reduced_transparency(REDUCED_TRANSPARENCY.load(Ordering::Relaxed))
    }

    /// The desktop's configured double-click interval in seconds, cached from the Settings portal
    /// (`org.gnome.desktop.peripherals.mouse` `double-click`) or a one-shot off-UI-thread
    /// fallback when the portal does not answer that key, or `None` when neither answered.
    pub(crate) fn double_click_interval() -> Option<f64> {
        if left_to_app() { return None; }
        first_answer();
        stored_double_click_secs(DOUBLE_CLICK.load(Ordering::Relaxed))
    }

    /// The desktop's configured text-scaling factor (`org.gnome.desktop.interface`
    /// `text-scaling-factor`), cached from the Settings portal or a one-shot off-UI-thread
    /// GSettings fallback, defaulting to `1.0` when neither answered.
    pub(crate) fn text_scale() -> f32 {
        if left_to_app() { return DEFAULT_TEXT_SCALE; }
        first_answer();
        effective_text_scale(TEXT_SCALE.load(Ordering::Relaxed))
    }

    /// The desktop's configured caret blink timing (`org.gnome.desktop.interface` `cursor-blink`
    /// and `cursor-blink-time`), or `None` when neither the portal nor fallback has answered.
    pub(crate) fn caret_blink() -> Option<Option<CaretBlinkTiming>> {
        if left_to_app() { return None; }
        first_answer();
        CURSOR_BLINK.resolved()
    }

    /// GNOME's `org.gnome.desktop.interface` `overlay-scrolling` setting mapped to [`ScrollBars`].
    pub(crate) fn scroll_bars() -> ScrollBars {
        if left_to_app() { return ScrollBars::WhenScrolling; }
        first_answer();
        OVERLAY_SCROLLING.bars()
    }

    /// Redraws `window` whenever a watched portal preference changes; its redraw rereads
    /// [`dark`], [`increased_contrast`], [`reduced_motion`] and [`double_click_interval`].
    pub(crate) fn follow(window: &Arc<Window>) {
        if left_to_app() { return; }
        let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
        windows.retain(|w| w.strong_count() > 0);
        windows.push(Arc::downgrade(window));
    }

    /// Unwraps a `u32` portal value (`color-scheme`, `contrast`, `reduced-motion`). Portals
    /// answer `v`, and `Read` (before `ReadOne`) wraps it twice.
    pub(super) fn scheme(value: &Value<'_>) -> Option<u32> {
        match value {
            Value::U32(x) => Some(*x),
            Value::Value(inner) => scheme(inner),
            _ => None,
        }
    }

    /// Unwraps a `bool` portal value (`org.gnome.desktop.interface` `enable-animations`).
    pub(super) fn bool_value(value: &Value<'_>) -> Option<bool> {
        match value {
            Value::Bool(b) => Some(*b),
            Value::Value(inner) => bool_value(inner),
            _ => None,
        }
    }

    /// Unwraps a positive millisecond portal value (`org.gnome.desktop.peripherals.mouse`
    /// `double-click`, exposed as `i32` by GSettings portals or `u32`). Returns `None` for
    /// non-positive or non-integer values.
    pub(super) fn millis_value(value: &Value<'_>) -> Option<u32> {
        match value {
            Value::I32(ms) => u32::try_from(*ms).ok().filter(|&ms| ms > 0),
            Value::U32(ms) => (*ms > 0).then_some(*ms),
            Value::Value(inner) => millis_value(inner),
            _ => None,
        }
    }

    fn redraw_windows() {
        let live: Vec<_> = {
            let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
            windows.retain(|w| w.strong_count() > 0);
            windows.iter().filter_map(Weak::upgrade).collect()
        };
        for window in live {
            window.request_redraw();
        }
    }

    fn store_scheme(value: &Value<'_>) { if let Some(v) = scheme(value) && record_scheme(&SCHEME, v) { redraw_windows(); } }
    fn store_accent(value: &Value<'_>) { if let Some(c) = parse_portal_accent(value) && ACCENT.record(c) { redraw_windows(); } }
    fn store_contrast(value: &Value<'_>) { if let Some(v) = scheme(value) && record_contrast(&CONTRAST, v) { redraw_windows(); } }
    fn store_reduced_motion(value: &Value<'_>) { if let Some(v) = scheme(value) && record_reduced_motion(&MOTION, v) { redraw_windows(); } }
    fn store_reduced_transparency(value: &Value<'_>) { if let Some(v) = scheme(value) && record_reduced_transparency(&REDUCED_TRANSPARENCY, v) { redraw_windows(); } }
    fn store_enable_animations(value: &Value<'_>) { if let Some(v) = bool_value(value) && record_enable_animations(&MOTION, v) { redraw_windows(); } }
    fn store_overlay_scrolling(value: &Value<'_>) { if let Some(v) = bool_value(value) && OVERLAY_SCROLLING.record_portal(v) { redraw_windows(); } }
    fn store_double_click(value: &Value<'_>) { if let Some(v) = millis_value(value) && record_double_click(&DOUBLE_CLICK, v) { redraw_windows(); } }

    /// Unwraps a floating-point portal value (`org.gnome.desktop.interface`
    /// `text-scaling-factor`).
    pub(super) fn f64_value(value: &Value<'_>) -> Option<f64> {
        match value {
            Value::F64(x) => Some(*x),
            Value::I32(x) => Some(f64::from(*x)),
            Value::U32(x) => Some(f64::from(*x)),
            Value::Value(inner) => f64_value(inner),
            _ => None,
        }
    }

    fn store_text_scale(value: &Value<'_>) { if let Some(s) = f64_value(value) && record_text_scale(&TEXT_SCALE, s) { redraw_windows(); } }

    fn blink_time_value(value: &Value<'_>) -> Option<u32> {
        match value {
            Value::I32(ms) => Some(if *ms <= 0 { 0 } else { *ms as u32 }),
            Value::U32(ms) => Some(*ms),
            Value::Value(inner) => blink_time_value(inner),
            _ => None,
        }
    }

    fn store_cursor_blink(value: &Value<'_>) {
        let Some(enabled) = bool_value(value) else { return };
        if CURSOR_BLINK.record_portal_on(enabled) { redraw_windows(); }
    }

    fn store_cursor_blink_time(value: &Value<'_>) {
        let Some(ms) = blink_time_value(value) else { return };
        if CURSOR_BLINK.record_portal_time(ms) { redraw_windows(); }
    }

    /// Unwraps a string portal value (`org.gnome.desktop.wm.preferences` `button-layout`).
    pub(super) fn string_value<'a>(value: &'a Value<'_>) -> Option<&'a str> {
        match value {
            Value::Str(s) => Some(s.as_str()),
            Value::Value(inner) => string_value(inner),
            _ => None,
        }
    }

    /// The caption buttons a window with Rune's own frame draws (`titlebar::linux`).
    fn store_button_placement(value: &Value<'_>) -> bool {
        let Some(layout) = crate::titlebar::linux::parse_portal_button_placement(value) else { return false };
        if crate::titlebar::linux::set_desktop_layout_placement(layout) { redraw_windows(); }
        true
    }

    fn store_button_layout(value: &Value<'_>) {
        let Some(layout) = string_value(value) else { return };
        if crate::titlebar::linux::set_desktop_layout(layout) { redraw_windows(); }
    }

    fn start() {
        let (ready, first) = mpsc::sync_channel(1);
        let worker = std::thread::Builder::new().name("rune-appearance-portal".into()).spawn(move || {
            async_io::block_on(watch(ready));
        });
        if worker.is_ok() { *FIRST.lock().unwrap_or_else(|e| e.into_inner()) = Some((first, crate::time::now())); }
    }

    async fn read_setting(portal: &Proxy<'_>, namespace: &str, key: &str) -> Result<OwnedValue, bool> {
        match portal.call::<_, _, OwnedValue>("ReadOne", &(namespace, key)).await {
            Ok(v) => Ok(v),
            Err(first) => match portal.call::<_, _, OwnedValue>("Read", &(namespace, key)).await {
                Ok(v) => Ok(v),
                Err(second) => Err(portal::is_unavailable(&first) && portal::is_unavailable(&second)),
            },
        }
    }

    async fn watch(ready: mpsc::SyncSender<()>) {
        let app_owns_prefs = left_to_app();
        let setup = portal::timeout(RPC_TIMEOUT, async {
            let conn = Connection::session().await.ok()?;
            let portal = Proxy::new(&conn, DEST, PATH, INTERFACE).await.ok()?;
            // Subscribe first, so a change between the read and the subscription isn't lost.
            let changes = portal.receive_signal("SettingChanged").await.ok()?;
            if app_owns_prefs {
                return Some((conn, portal, changes));
            }
            let scheme_res = read_setting(&portal, APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY).await;
            if let Ok(v) = &scheme_res { store_scheme(v); }
            let (read_ok, unavailable) = if matches!(scheme_res, Err(true)) {
                (false, true)
            } else {
                let accent_res = read_setting(&portal, APPEARANCE_NAMESPACE, ACCENT_COLOR_KEY).await;
                if let Ok(v) = &accent_res { store_accent(v); }
                let contrast_res = read_setting(&portal, APPEARANCE_NAMESPACE, CONTRAST_KEY).await;
                if let Ok(v) = &contrast_res { store_contrast(v); }
                let reduced_res = read_setting(&portal, APPEARANCE_NAMESPACE, REDUCED_MOTION_KEY).await;
                if let Ok(v) = &reduced_res { store_reduced_motion(v); }
                let transparency_res = read_setting(&portal, APPEARANCE_NAMESPACE, REDUCED_TRANSPARENCY_KEY).await;
                if let Ok(v) = &transparency_res { store_reduced_transparency(v); }
                let anim_res = read_setting(&portal, GNOME_INTERFACE_NAMESPACE, ENABLE_ANIMATIONS_KEY).await;
                if let Ok(v) = &anim_res { store_enable_animations(v); }
                let dbl_res = read_setting(&portal, MOUSE_NAMESPACE, DOUBLE_CLICK_KEY).await;
                if let Ok(v) = &dbl_res { store_double_click(v); }
                let text_scale_res = read_setting(&portal, GNOME_INTERFACE_NAMESPACE, TEXT_SCALING_FACTOR_KEY).await;
                if let Ok(v) = &text_scale_res { store_text_scale(v); }
                let blink_res = read_setting(&portal, GNOME_INTERFACE_NAMESPACE, CURSOR_BLINK_KEY).await;
                if let Ok(v) = &blink_res { store_cursor_blink(v); }
                let blink_time_res = read_setting(&portal, GNOME_INTERFACE_NAMESPACE, CURSOR_BLINK_TIME_KEY).await;
                if let Ok(v) = &blink_time_res { store_cursor_blink_time(v); }
                let overlay_scroll_res = read_setting(&portal, GNOME_INTERFACE_NAMESPACE, OVERLAY_SCROLLING_KEY).await;
                if let Ok(v) = &overlay_scroll_res { store_overlay_scrolling(v); }
                // Prefer standard XDG `button-placement` (`(asas)`); fall back to GNOME `button-layout`.
                let placement_res = read_setting(&portal, APPEARANCE_NAMESPACE, BUTTON_PLACEMENT_KEY).await;
                let layout_res = if placement_res.as_ref().is_ok_and(|v| store_button_placement(v)) {
                    Err(false)
                } else {
                    let res = read_setting(&portal, WM_NAMESPACE, BUTTON_LAYOUT_KEY).await;
                    if let Ok(v) = &res { store_button_layout(v); }
                    res
                };
                let results = [&scheme_res, &accent_res, &contrast_res, &reduced_res, &transparency_res, &anim_res, &dbl_res, &text_scale_res, &blink_res, &blink_time_res, &overlay_scroll_res, &placement_res, &layout_res];
                (results.iter().any(|r| r.is_ok()), results.iter().all(|r| matches!(r, Err(true))))
            };
            if !portal::should_watch_settings(read_ok, unavailable) {
                conn.close().await.ok();
                return None;
            }
            Some((conn, portal, changes))
        }).await.flatten();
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
            if !has_portal_reduced_transparency(REDUCED_TRANSPARENCY.load(Ordering::Relaxed))
                && record_fallback_reduced_transparency(&REDUCED_TRANSPARENCY, crate::platform::preferences::read_reduced_transparency_fallback())
            { redraw_windows(); }
            if !has_portal_double_click(DOUBLE_CLICK.load(Ordering::Relaxed))
                && let Some(ms) = crate::platform::preferences::read_double_click_fallback()
                && record_fallback_double_click(&DOUBLE_CLICK, ms)
            { redraw_windows(); }
            if !has_portal_text_scale(TEXT_SCALE.load(Ordering::Relaxed))
                && let Some(scale) = crate::platform::text_scale::read_linux_fallback()
                && record_fallback_text_scale(&TEXT_SCALE, scale)
            { redraw_windows(); }
            if !CURSOR_BLINK.has_portal_on() || !CURSOR_BLINK.has_portal_time() {
                let fb = crate::platform::caret_blink::read_linux_fallback();
                let mut changed = false;
                if let Some(enabled) = fb.enabled { changed |= CURSOR_BLINK.record_fallback_on(enabled); }
                if let Some(ms) = fb.cycle_ms { changed |= CURSOR_BLINK.record_fallback_time(ms); }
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
        let Some((_conn, portal, mut changes)) = setup else { return };
        // Keys an app follows (`rune::desktop_setting`) are read here, between signals, so a read
        // never lands after a newer `SettingChanged`.
        let reads = crate::platform::desktop_settings::reads();
        loop {
            let next = async { Next::Signal(changes.next().await) }
                .or(async {
                    match reads.recv().await {
                        Ok(key) => Next::Read(key),
                        Err(_) => std::future::pending().await,
                    }
                })
                .await;
            let message = match next {
                Next::Signal(Some(message)) => message,
                Next::Signal(None) => return,
                Next::Read((namespace, key)) => {
                    if let Some(Ok(value)) = portal::timeout(RPC_TIMEOUT, read_setting(&portal, &namespace, &key)).await {
                        crate::platform::desktop_settings::changed(&namespace, &key, &value);
                    }
                    continue;
                }
            };
            let Ok((namespace, key, value)) = message.body().deserialize::<(String, String, OwnedValue)>() else {
                continue;
            };
            if let Some(key_kind) = rune_key(&namespace, &key, left_to_app()) {
                match key_kind {
                    PortalKey::ColorScheme => { store_scheme(&value); keep_now(); }
                    PortalKey::AccentColor => store_accent(&value),
                    PortalKey::Contrast => store_contrast(&value),
                    PortalKey::ReducedMotion => { store_reduced_motion(&value); keep_now(); }
                    PortalKey::ReducedTransparency => store_reduced_transparency(&value),
                    PortalKey::ButtonPlacement => { store_button_placement(&value); }
                    PortalKey::EnableAnimations => { store_enable_animations(&value); keep_now(); }
                    PortalKey::TextScalingFactor => store_text_scale(&value),
                    PortalKey::CursorBlink => store_cursor_blink(&value),
                    PortalKey::CursorBlinkTime => store_cursor_blink_time(&value),
                    PortalKey::OverlayScrolling => store_overlay_scrolling(&value),
                    PortalKey::DoubleClick => store_double_click(&value),
                    PortalKey::ButtonLayout => store_button_layout(&value),
                }
            }
            // Rune's own keys first; the app's callbacks run on their own thread.
            crate::platform::desktop_settings::changed(&namespace, &key, &value);
        }
    }

    /// What the worker's loop woke for: a portal signal, or a key an app began to follow.
    enum Next {
        Signal(Option<zbus::Message>),
        Read((String, String)),
    }
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
pub(crate) use dbus::{accent, begin, begin_for_desktop_setting, caret_blink, dark, double_click_interval, follow, increased_contrast, last, reduced_motion, reduced_transparency, scroll_bars, text_scale};

#[cfg(test)]
#[path = "portal_appearance_tests.rs"]
mod tests;
