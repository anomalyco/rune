//! Compatibility shim re-exporting [`rune_host::input`] and mounting retained
//! host-integrated unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::input::*;
#[cfg(test)]
#[doc(hidden)]
#[path = "input"]
pub mod chord {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::input::chord::*;
    #[cfg(test)]
    #[allow(unused_imports)]
    use crate::*;
    #[cfg(test)]
    #[path = "chord_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "input"]
pub mod cursor {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::input::cursor::*;
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod image {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::input::cursor::image::*;
        #[cfg(any(target_arch = "wasm32", test))]
        #[allow(unused_imports)]
        use std::borrow::Cow;
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(unused_imports)]
        use std::collections::VecDeque;
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(unused_imports)]
        use std::num::NonZeroU64;
        #[allow(unused_imports)]
        use crate::cursor::{CursorImage, CursorSource};
        #[cfg(any(target_arch = "wasm32", feature = "png", test))]
        #[allow(unused_imports)]
        use crate::cursor::MAX_SIDE;
        #[cfg(test)]
        #[path = "cursor/image_tests.rs"]
        #[allow(unsafe_code)]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod os {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::input::cursor::os::*;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(unused_imports)]
        use std::time::Duration;
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use winit::window::{CursorIcon, Window};
        #[allow(unused_imports)]
        use crate::el::Cursor;
        #[cfg(target_arch = "wasm32")]
        #[allow(unused_imports)]
        use crate::cursor::web as images;
        #[cfg(test)]
        #[path = "cursor/os_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "input"]
pub mod dead_key {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::input::dead_key::*;
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use winit::keyboard::{Key as WKey, NamedKey};
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[cfg(test)]
    #[path = "dead_key_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "input"]
pub mod host_events {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::input::host_events::*;
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use winit::event::{ElementState, MouseScrollDelta, TouchPhase};
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use winit::keyboard::{ModifiersState, PhysicalKey};
    #[allow(unused_imports)]
    use crate::runtime::RuntimeCore;
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use crate::runtime::{AppDriver, Unhandled};
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use crate::window::{
        consumed_mods_for_key, key_base_from, key_without_modifiers_ref, map_key_event_with_mods,
        map_mods, platform_text,
    };
    #[cfg(test)]
    #[path = "host_events_tests.rs"]
    mod tests;
    #[cfg(test)]
    #[path = "host_events_wheel_tests.rs"]
    mod wheel_tests;
    #[cfg(test)]
    #[path = "host_events_ime_tests.rs"]
    mod ime_tests;
    #[cfg(test)]
    #[path = "gesture_cancel_tests.rs"]
    mod gesture_cancel_tests;
    #[cfg(test)]
    #[path = "key_commands_tests.rs"]
    mod key_commands_tests;
    #[cfg(test)]
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod ime {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::input::host_events::ime::*;
        #[allow(unused_imports)]
        use winit::dpi::{LogicalPosition, LogicalSize};
        #[allow(unused_imports)]
        use winit::window::Window;
        #[allow(unused_imports)]
        use crate::edit::Ime;
        #[allow(unused_imports)]
        use crate::input::dead_key;
        #[allow(unused_imports)]
        use crate::runtime::RuntimeCore;
        #[cfg(test)]
        #[path = "host_events/ime_win32_tests.rs"]
        mod win32_tests;
        #[cfg(test)]
        #[path = "host_events/ime_linux_tests.rs"]
        mod linux_tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod wheel {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::input::host_events::wheel::*;
        #[allow(unused_imports)]
        use super::*;
        #[cfg(test)]
        #[allow(unused_imports)]
        use notch::BROWSER_ZOOMS;
        #[cfg(test)]
        #[path = "host_events/wheel_web_tests.rs"]
        mod web_tests;
        #[cfg(test)]
        #[path = "host_events/wheel_web_claim_tests.rs"]
        mod web_claim_tests;
        #[cfg(all(test, not(any(target_os = "ios", target_os = "android"))))]
        #[path = "host_events/wheel_source_tests.rs"]
        mod source_tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "input"]
pub mod key_diagnostics {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::input::key_diagnostics::*;
    #[cfg(test)]
    #[allow(unused_imports)]
    use crate::*;
    #[cfg(test)]
    #[path = "key_diagnostics_tests.rs"]
    mod runtime_tests;
    #[cfg(test)]
    #[path = "key_diagnostics_unit_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "input"]
pub mod key_table {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::input::key_table::*;
    #[cfg(test)]
    #[allow(unused_imports)]
    use crate::*;
    #[cfg(test)]
    #[path = "key_table_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(feature = "keys-overlay")]
#[doc(hidden)]
#[path = "input"]
pub mod keycaps {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::input::keycaps::*;
    #[cfg(test)]
    #[path = "keycaps_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "input"]
pub mod keymap {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::input::keymap::*;
    #[cfg(test)]
    #[allow(unused_imports)]
    use crate::{Chord, Key, KeyEvent, KeyModifierState, KeyPlatform, Keybind, Mods, PhysicalKeyCode};
    #[cfg(test)]
    #[path = "keymap_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "input"]
pub mod media_keys {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::input::media_keys::*;
    #[allow(unused_imports)]
    use crate::edit::{MediaKey, Mods};
    #[cfg(test)]
    #[path = "media_keys_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "input"]
pub mod press_activation {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::input::press_activation::*;
    #[cfg(test)]
    #[allow(unused_imports)]
    use crate::PressActivation;
    #[cfg(test)]
    #[path = "press_activation_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
#[path = "input"]
pub mod secure_input {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::input::secure_input::*;
    #[cfg(test)]
    #[path = "secure_input_inline_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "input"]
pub mod time {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::input::time::*;
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[cfg(test)]
    #[path = "time_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "input"]
pub mod window_event {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::input::window_event::*;
    #[allow(unused_imports)]
    use rune_core::wipe::wipe;
    #[allow(unused_imports)]
    use crate::{GesturePhase, Ime, Mods, PointerButton, TouchPhase, Tx, WheelDelta};
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "window_event_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[doc(hidden)]
#[path = "input"]
pub mod xkb_mods {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::input::xkb_mods::*;
    #[cfg(test)]
    #[path = "xkb_mods_tests.rs"]
    mod tests;
}
