//! Hardware media keys on macOS (`NSEventTypeSystemDefined`, subtype 8).
//!
//! AppKit delivers hardware media keys (Play/Pause, Next, Previous, Fast Forward, Rewind) as
//! `NSEventTypeSystemDefined` events rather than `keyDown`, so winit never surfaces them.
//! The `IOKit/hidsystem/ev_keymap.h` `NX_KEYTYPE_*` decoder and runtime delivery helper live in
//! portable Rust so every platform tests them; on macOS a thin local `NSEvent` monitor is
//! installed only when the app opts in via `App::media_keys`, `WindowSpec::media_keys`, or
//! `OverlaySpec::media_keys`.

use crate::edit::{MediaKey, Mods};

/// `NX_SUBTYPE_AUX_CONTROL_BUTTONS` (media, volume, brightness, eject).
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const SUBTYPE_AUX_CONTROL_BUTTONS: i16 = 8;

/// `IOKit/hidsystem/ev_keymap.h` hardware media key codes.
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const NX_KEYTYPE_PLAY: u32 = 16;
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const NX_KEYTYPE_NEXT: u32 = 17;
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const NX_KEYTYPE_PREVIOUS: u32 = 18;
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const NX_KEYTYPE_FAST: u32 = 19;
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const NX_KEYTYPE_REWIND: u32 = 20;

/// Key state inside `data1`'s low 16 bits (`(data1 & 0xFF00) >> 8`).
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const NX_KEYDOWN: u32 = 0x0A;
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const NX_KEYUP: u32 = 0x0B;

/// A decoded macOS `NSEventTypeSystemDefined` media key transition.
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct DecodedMediaKey {
    #[doc(hidden)] pub key: MediaKey,
    #[doc(hidden)] pub pressed: bool,
    #[doc(hidden)] pub repeat: bool,
}

/// Decodes one `NSEventTypeSystemDefined` `(subtype, data1)` pair into a media key transition.
///
/// Returns `None` for other subtypes, non-media aux keys (volume, brightness, backlight, eject),
/// or key states other than `NX_KEYDOWN` (`0x0A`) and `NX_KEYUP` (`0x0B`).
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const fn decode_system_defined(subtype: i16, data1: isize) -> Option<DecodedMediaKey> {
    if subtype != SUBTYPE_AUX_CONTROL_BUTTONS {
        return None;
    }
    let raw = data1 as u64;
    let key_code = ((raw >> 16) & 0xFFFF) as u32;
    let key_flags = (raw & 0xFFFF) as u32;
    let key_state = (key_flags & 0xFF00) >> 8;
    let pressed = match key_state {
        NX_KEYDOWN => true,
        NX_KEYUP => false,
        _ => return None,
    };
    let repeat = pressed && (key_flags & 0x01) != 0;
    let key = match key_code {
        NX_KEYTYPE_PLAY => MediaKey::PlayPause,
        NX_KEYTYPE_NEXT => MediaKey::Next,
        NX_KEYTYPE_PREVIOUS => MediaKey::Previous,
        NX_KEYTYPE_FAST => MediaKey::FastForward,
        NX_KEYTYPE_REWIND => MediaKey::Rewind,
        _ => return None,
    };
    Some(DecodedMediaKey { key, pressed, repeat })
}

/// Decodes macOS `NSEventModifierFlags` into Rune `Mods` (where Command sets both `cmd` and `logo`).
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const fn mods_from_macos_flags(flags: usize) -> Mods {
    const SHIFT: usize = 1 << 17;
    const CONTROL: usize = 1 << 18;
    const OPTION: usize = 1 << 19;
    const COMMAND: usize = 1 << 20;
    let logo = flags & COMMAND != 0;
    Mods {
        shift: flags & SHIFT != 0,
        cmd: logo,
        alt: flags & OPTION != 0,
        ctrl: flags & CONTROL != 0,
        logo,
    }
}

/// Delivers one decoded media key transition into `RuntimeCore`. Returns whether a redraw is
/// needed. Does nothing when `rt.media_keys()` is false.
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn deliver_decoded(
    rt: &mut crate::runtime::RuntimeCore,
    app: &mut dyn crate::runtime::AppDriver,
    decoded: DecodedMediaKey,
    mods: Mods,
) -> bool {
    if !rt.media_keys() {
        return false;
    }
    let ev = crate::KeyEvent { key: crate::Key::Media(decoded.key), mods };
    if decoded.pressed {
        if decoded.repeat {
            rt.repeat_key(ev);
        } else {
            rt.key(ev);
        }
        true
    } else {
        rt.key_up(app, ev)
    }
}

#[cfg(target_os = "macos")]
#[doc(hidden)] pub mod macos {
    #![forbid(unsafe_code)]

    use std::sync::{Arc, Mutex};

    use winit::platform::macos::WindowExtMacOS;

    use super::{DecodedMediaKey, decode_system_defined, mods_from_macos_flags};
    use crate::edit::Mods;

    #[doc(hidden)] pub struct MediaKeys {
        window_id: winit::window::WindowId,
        /// Decoded media key transitions, oldest first, since the last `take`.
        events: Arc<Mutex<Vec<(DecodedMediaKey, Mods)>>>,
    }

    impl MediaKeys {
        /// Arms hardware media-key interception directly on `window`'s `RuneView` via
        /// `NSApplication::sendEvent:`, swallowing only recognized media keys while key.
        #[doc(hidden)] pub fn new(window: &winit::window::Window, wake: crate::Waker) -> Option<Self> {
            let events = Arc::new(Mutex::new(Vec::new()));
            let seen = Arc::clone(&events);
            window.set_media_key_tracking(Some(Arc::new(move |subtype, data1, flags| {
                let Some(decoded) = decode_system_defined(subtype, data1) else {
                    return false;
                };
                seen.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((decoded, mods_from_macos_flags(flags)));
                wake();
                true
            })));
            Some(Self { window_id: window.id(), events })
        }

        #[doc(hidden)] pub fn take(&self) -> Vec<(DecodedMediaKey, Mods)> {
            std::mem::take(&mut *self.events.lock().unwrap_or_else(|e| e.into_inner()))
        }
    }

    impl Drop for MediaKeys {
        fn drop(&mut self) {
            winit::platform::macos::clear_media_key_tracking(self.window_id);
        }
    }
}

#[cfg(target_os = "macos")]
#[doc(hidden)] pub use macos::MediaKeys;
