// Split `platform::layer_shell_machine` facade module mounted by `tests` harness.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::platform::layer_shell_machine::*;
#[path = "../../src/platform/layer_shell_machine_tests.rs"]
mod tests;
#[path = "../../src/platform/layer_shell_machine/connection_tests.rs"]
mod connection_tests;
#[path = "../../src/platform/layer_shell_machine/keyboard_tests.rs"]
mod keyboard_tests;
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod activation {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::layer_shell_machine::activation::*;
    #[allow(unused_imports)]
    use std::time::Duration;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[path = "layer_shell_machine/activation_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod compose_cache {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::layer_shell_machine::compose_cache::*;
    #[allow(unused_imports)]
    use std::collections::VecDeque;
    #[allow(unused_imports)]
    use std::sync::{Arc, Condvar, Mutex};
    #[path = "layer_shell_machine/compose_cache_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod dnd {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::layer_shell_machine::dnd::*;
    #[path = "layer_shell_machine/dnd_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod frame_callback {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::layer_shell_machine::frame_callback::*;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[path = "layer_shell_machine/frame_callback_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod globals_pool {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::layer_shell_machine::globals_pool::*;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicU64, Ordering};
    #[allow(unused_imports)]
    use std::sync::{Arc, Mutex, Weak};
    #[allow(unused_imports)]
    use rune_core::fx::FxHashMap;
    #[path = "layer_shell_machine/globals_pool_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod idle_inhibit {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::layer_shell_machine::idle_inhibit::*;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[path = "layer_shell_machine/idle_inhibit_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod key_watchdog {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::layer_shell_machine::key_watchdog::*;
    #[allow(unused_imports)]
    use std::time::Duration;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[allow(unused_imports)]
    use std::sync::atomic::AtomicUsize;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use std::sync::{Arc, Condvar, Mutex, MutexGuard, WaitTimeoutResult};
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use std::thread::JoinHandle;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use crate::runtime::Waker;
    #[path = "layer_shell_machine/key_watchdog_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod keymap_cache {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::layer_shell_machine::keymap_cache::*;
    #[path = "layer_shell_machine/keymap_cache_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod output {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::layer_shell_machine::output::*;
    #[path = "layer_shell_machine/output_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod outside {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::layer_shell_machine::outside::*;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[allow(unused_imports)]
    use crate::PointerButton;
    #[path = "layer_shell_machine/outside_tests.rs"]
    mod tests;
    #[path = "layer_shell_machine/outside_frame_tests.rs"]
    mod frame_tests;
}
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod pinch {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::layer_shell_machine::pinch::*;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[path = "layer_shell_machine/pinch_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod placement {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::layer_shell_machine::placement::*;
    #[allow(unused_imports)]
    use crate::el::Align;
    #[allow(unused_imports)]
    use crate::overlay::wayland_layer::WaylandLayerConfig;
    #[allow(unused_imports)]
    use crate::overlay::{Placement, ScreenEdge};
    #[allow(unused_imports)]
    use crate::OverlayPlacement;
    #[path = "layer_shell_machine/placement_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod pointer {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::layer_shell_machine::pointer::*;
    #[allow(unused_imports)]
    use crate::input::host_events::{CompactOptF32, WheelInput};
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[path = "layer_shell_machine/pointer_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod scale {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::layer_shell_machine::scale::*;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[path = "layer_shell_machine/scale_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod shortcuts_inhibit {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::layer_shell_machine::shortcuts_inhibit::*;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[path = "layer_shell_machine/shortcuts_inhibit_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod text_input {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::layer_shell_machine::text_input::*;
    #[allow(unused_imports)]
    use crate::input::host_events::ImeStep;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[path = "layer_shell_machine/text_input_tests.rs"]
    mod tests;
}
