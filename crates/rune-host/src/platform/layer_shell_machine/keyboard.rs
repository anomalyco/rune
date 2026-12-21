//! Layer-shell keyboard focus transitions, persisted modifier masks, command-chord translation,
//! and `KeyPolicy` capability checks, kept cross-platform so they compile and run tests on every
//! host.

use crate::machine::Effects;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum FocusState {
    #[default]
    Unfocused,
    Focused,
    /// `release_keys` blurred the overlay, but the compositor has sent no `wl_keyboard.leave`
    /// yet and may never send one: it may still count our surface as focused, so a later
    /// `request_keys` may get no new `enter`. Keys are dropped here.
    Released,
}

impl FocusState {
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    #[doc(hidden)] pub fn focused(self) -> bool { matches!(self, FocusState::Focused) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum FocusEvent {
    EnterOurs,
    EnterOther,
    LeaveOurs,
    KeyboardGone,
    /// `release_keys` set keyboard interactivity to none.
    Released,
    /// `request_keys` asked for keyboard interactivity again.
    Requested,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum FocusEffect {
    Focus(bool),
}

/// Transitions keyboard focus and emits `Focus(true)` / `Focus(false)` only on real edges.
#[doc(hidden)] pub fn step(state: &mut FocusState, event: FocusEvent) -> Effects<FocusEffect> {
    match (*state, event) {
        (FocusState::Unfocused, FocusEvent::EnterOurs) => {
            *state = FocusState::Focused;
            Effects::one(FocusEffect::Focus(true))
        }
        (FocusState::Focused, FocusEvent::EnterOther | FocusEvent::LeaveOurs | FocusEvent::KeyboardGone) => {
            *state = FocusState::Unfocused;
            Effects::one(FocusEffect::Focus(false))
        }
        (FocusState::Focused, FocusEvent::Released) => {
            *state = FocusState::Released;
            Effects::one(FocusEffect::Focus(false))
        }
        // The compositor never took the keys away, so it may not hand them back with an
        // `enter`: the request refocuses. A compositor that does send `enter` lands here too.
        (FocusState::Released, FocusEvent::Requested | FocusEvent::EnterOurs) => {
            *state = FocusState::Focused;
            Effects::one(FocusEffect::Focus(true))
        }
        // The late leave (or another surface's enter) settles it; the blur was already sent.
        (FocusState::Released, FocusEvent::EnterOther | FocusEvent::LeaveOurs | FocusEvent::KeyboardGone) => {
            *state = FocusState::Unfocused;
            Effects::none()
        }
        _ => Effects::none(),
    }
}

/// Last modifier mask sent by `wl_keyboard.modifiers`, reapplied whenever a new `keymap`
/// replaces the XKB state (e.g. layout switch or `Modifiers` arriving before `Keymap`).
#[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct ModState {
    #[doc(hidden)] pub depressed: u32,
    #[doc(hidden)] pub latched: u32,
    #[doc(hidden)] pub locked: u32,
    #[doc(hidden)] pub group: u32,
}

/// Translates an XKB key press into Rune's logical `KeyEvent`, matching `window/keys.rs`:
/// ignores NUL/control characters under `Ctrl` (such as pressing Shift while holding Ctrl),
/// keeps `Ctrl+Space` as `Key::Text(" ")`, and maps non-ASCII layout chords (such as Russian
/// `Ctrl+М`) through `us_char` to their US physical command key (`Command('v')`).
#[doc(hidden)] pub fn key_event_from(
    named: Option<crate::Key>,
    utf32: u32,
    text: String,
    mods: crate::Mods,
    physical: Option<rune_el::shortcuts::PhysicalKeyCode>,
) -> Option<crate::KeyEvent> {
    let key = match named {
        Some(key) => key,
        None if mods.cmd => {
            let ch = char::from_u32(utf32).filter(|c| !c.is_control())?;
            if ch == ' ' {
                crate::Key::Text(" ".to_owned())
            } else if !ch.is_ascii()
                && let Some(us) = physical.and_then(rune_el::shortcuts::us_char)
            {
                crate::Key::Command(us)
            } else {
                crate::Key::Command(ch.to_ascii_lowercase())
            }
        }
        None => {
            if !text.is_empty() && !text.chars().any(char::is_control) {
                crate::Key::Text(text)
            } else {
                return None;
            }
        }
    };
    Some(crate::KeyEvent { key, mods })
}

/// Result of feeding a key press into `xkb::compose::State`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ComposeOutcome {
    /// Compose did not consume this key (not fed, ignored by xkb compose, or `Status::Nothing`).
    Nothing,
    /// The key started or advanced a compose sequence; suppress logical output.
    Composing,
    /// The compose sequence finished with `utf8`, if any.
    Composed(Option<String>),
    /// The compose sequence was cancelled by an invalid follow-up key; suppress `Escape`
    /// (which only cancels the pending dead key) while falling back to the follow-up key's
    /// own translation (matching GTK, Qt, and the desktop XKB backend).
    Cancelled,
}

/// What the Wayland keyboard handler should do with `xkb::compose::State` for a key event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ComposeAction {
    /// Feed the keysym into `xkb::compose::State`.
    Feed,
    /// Command chord (`Ctrl`/cmd or `Super`/logo): reset any pending dead-key sequence and
    /// bypass compose so shortcuts work immediately after a dead key.
    ResetAndBypass,
    /// Release or auto-repeat: leave the compose state untouched and bypass compose.
    Bypass,
}

/// Decides how a Wayland key event interacts with `xkb::compose::State`, matching winit
/// (only non-repeat presses feed compose) and keeping command chords working after a dead key.
#[doc(hidden)] pub fn compose_action(pressed: bool, repeat: bool, mods: crate::Mods) -> ComposeAction {
    if !pressed || repeat {
        ComposeAction::Bypass
    } else if mods.cmd || mods.ctrl || mods.logo {
        ComposeAction::ResetAndBypass
    } else {
        ComposeAction::Feed
    }
}

/// Resolves the compose locale using POSIX precedence (`LC_ALL` > `LC_CTYPE` > `LANG` > `"C"`),
/// skipping empty values and values with embedded NUL bytes.
#[doc(hidden)] pub fn compose_locale(mut env: impl FnMut(&str) -> Option<String>) -> String {
    for var in ["LC_ALL", "LC_CTYPE", "LANG"] {
        if let Some(value) = env(var)
            && !value.is_empty()
            && !value.as_bytes().contains(&0)
        {
            return value;
        }
    }
    "C".to_owned()
}

/// Applies an XKB compose outcome to key translation:
/// - `Composing`: suppresses logical key output while a dead-key or Compose sequence is open.
/// - `Composed(Some(s))`: emits `Key::Text(s)` when `s` is non-empty and free of control chars,
///   otherwise `None` (never falling back to the uncomposed key).
/// - `Cancelled`: suppresses `Key::Escape` (which only cancels the pending dead-key or Compose
///   sequence), while falling back to uncomposed `key_event_from` for all other keys.
/// - `Nothing`: falls back to uncomposed `key_event_from`.
#[doc(hidden)] pub fn key_event_with_compose(
    compose: ComposeOutcome,
    named: Option<crate::Key>,
    utf32: u32,
    text: String,
    mods: crate::Mods,
    physical: Option<rune_el::shortcuts::PhysicalKeyCode>,
) -> Option<crate::KeyEvent> {
    match compose {
        ComposeOutcome::Nothing => key_event_from(named, utf32, text, mods, physical),
        ComposeOutcome::Composing => None,
        ComposeOutcome::Composed(Some(composed))
            if !composed.is_empty() && !composed.chars().any(char::is_control) =>
        {
            Some(crate::KeyEvent { key: crate::Key::Text(composed), mods })
        }
        ComposeOutcome::Composed(_) => None,
        ComposeOutcome::Cancelled => {
            if named == Some(crate::Key::Escape) {
                None
            } else {
                key_event_from(named, utf32, text, mods, physical)
            }
        }
    }
}

/// Computes `PhysicalInput::Key::text` for an XKB key event, matching the window host
/// (`rune-window`'s Wayland/X11 XKB path and `window/keys.rs::platform_text`):
/// - Releases, open compose sequences, and `Escape` cancelling a compose sequence produce `None`.
/// - A completed compose sequence produces its non-empty composed string.
/// - Otherwise (including non-`Escape` keys cancelling compose) prefers `state_utf8`
///   (`xkb_state_key_get_utf8`) when non-empty and free of control characters, falling back to
///   `sym_utf8` (`xkb_keysym_to_utf8`) so `Ctrl+c` / `Ctrl+Shift+c` keep `"c"` / `"C"` and
///   `Enter` / `Escape` / `Tab` / `Backspace` / `Delete` keep their control text while
///   `Shift+Tab` (`ISO_Left_Tab`) stays `None`.
#[doc(hidden)] pub fn physical_text(
    pressed: bool,
    compose: &ComposeOutcome,
    state_utf8: &str,
    sym_utf8: &str,
) -> Option<String> {
    if !pressed {
        return None;
    }
    match compose {
        ComposeOutcome::Composing => None,
        ComposeOutcome::Composed(composed) => {
            composed.as_deref().filter(|t| !t.is_empty()).map(str::to_owned)
        }
        ComposeOutcome::Cancelled if sym_utf8 == "\u{1b}" || state_utf8 == "\u{1b}" => None,
        ComposeOutcome::Nothing | ComposeOutcome::Cancelled => {
            let with_all_mods = (!state_utf8.is_empty()).then_some(state_utf8);
            let sym = (!sym_utf8.is_empty()).then_some(sym_utf8);
            crate::window::pick_typed_text(with_all_mods, sym).map(str::to_owned)
        }
    }
}

/// The `zwlr_layer_surface_v1` keyboard interactivity mode to request from the compositor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum Interactivity {
    #[default]
    None,
    Exclusive,
    OnDemand,
}

/// Whether a layer-shell overlay with `policy` may request keyboard interactivity on
/// `zwlr_layer_surface_v1` `layer_version`. On-demand needs version 4; exclusive is in
/// every version.
#[doc(hidden)] pub fn can_request_keys(policy: crate::KeyPolicy, layer_version: u32) -> bool {
    match policy {
        crate::KeyPolicy::None => false,
        crate::KeyPolicy::OnDemand => layer_version >= 4,
        crate::KeyPolicy::Exclusive => true,
    }
}

/// The `zwlr_layer_surface_v1` keyboard interactivity mode for `policy` on `layer_version`.
///
/// - `KeyPolicy::None` always uses `Interactivity::None`.
/// - `KeyPolicy::OnDemand` uses `Interactivity::OnDemand` on layer-shell v4+ even when
///   `hold_keys` is false, because `on_demand` does not steal focus on map — it lets the
///   compositor grant keyboard focus when the user clicks the surface. On v1–3, where
///   `on_demand` does not exist, it stays `Interactivity::None`.
/// - `KeyPolicy::Exclusive` uses `Interactivity::Exclusive` only while `hold_keys` is true
///   (across all layer-shell versions), and `Interactivity::None` otherwise so showing alone
///   never steals exclusive keyboard focus.
#[doc(hidden)] pub fn interactivity(policy: crate::KeyPolicy, layer_version: u32, hold_keys: bool) -> Interactivity {
    if !can_request_keys(policy, layer_version) {
        return Interactivity::None;
    }
    match policy {
        crate::KeyPolicy::None => Interactivity::None,
        crate::KeyPolicy::OnDemand => Interactivity::OnDemand,
        crate::KeyPolicy::Exclusive => {
            if hold_keys { Interactivity::Exclusive } else { Interactivity::None }
        }
    }
}

/// Whether a layer-shell overlay reports `nonactivating_keys` support.
#[doc(hidden)] pub fn supports_keys(policy: crate::KeyPolicy, layer_version: u32, has_seat: bool) -> bool {
    can_request_keys(policy, layer_version) && has_seat
}

/// The XKB keycode for a Wayland `wl_keyboard.key` wire code: the evdev code plus XKB's
/// offset of 8. `None` for a code that would overflow (the last eight `u32` values, a wire
/// key no keyboard sends), which the handler drops rather than panicking on in debug or
/// wrapping onto keycode 7 in release.
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[doc(hidden)] pub fn xkb_keycode(key: u32) -> Option<u32> {
    key.checked_add(8)
}

/// Maximum size accepted for a Wayland `wl_keyboard.keymap` payload (16 MiB).
#[doc(hidden)] pub const MAX_KEYMAP_BYTES: u32 = 16 * 1024 * 1024;

/// Reads a `wl_keyboard.keymap` payload of `size` bytes from offset `0` via `read_at`,
/// truncates at the first NUL byte, and validates UTF-8. Rejects empty or oversized payloads
/// before allocating.
#[doc(hidden)] pub fn decode_keymap(
    size: u32,
    read_at: impl FnOnce(&mut [u8], u64) -> std::io::Result<()>,
) -> Option<String> {
    if size == 0 || size > MAX_KEYMAP_BYTES {
        return None;
    }
    // Fallible, synchronous: a keymap fd handed over by the compositor is untrusted, and the
    // read must still run on the Wayland queue this event arrived on (a compositor shares one
    // open file description across clients, so the bytes are read at once).
    let mut buf = Vec::new();
    buf.try_reserve_exact(size as usize).ok()?;
    buf.resize(size as usize, 0);
    read_at(&mut buf, 0).ok()?;
    if let Some(nul) = buf.iter().position(|&b| b == 0) {
        buf.truncate(nul);
    }
    if buf.is_empty() {
        return None;
    }
    String::from_utf8(buf).ok()
}

/// Maximum number of evdev keycodes decoded from a single `wl_keyboard.enter` payload.
#[doc(hidden)] pub const MAX_ENTERED_KEYS: usize = 256;

/// Decodes the native-endian `u32` evdev scancode array carried by `wl_keyboard.enter`,
/// ignoring any trailing partial word and capping the result at [`MAX_ENTERED_KEYS`].
#[doc(hidden)] pub fn decode_entered_keys(bytes: &[u8]) -> Vec<u32> {
    bytes
        .chunks_exact(4)
        .take(MAX_ENTERED_KEYS)
        .map(|c| u32::from_ne_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}
