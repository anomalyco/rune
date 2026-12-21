//! Compatibility shim re-exporting [`rune_host::input`] and mounting retained
//! host-integrated unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::input::*;
#[cfg(target_arch = "wasm32")]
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
    }
}
