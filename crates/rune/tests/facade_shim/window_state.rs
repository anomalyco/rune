// Split `window::state` facade module mounted by `tests` harness.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::window::state::*;
#[path = "../../src/window/state/covered_tests.rs"]
mod covered_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "../../src/window/state/heap_trim_tests.rs"]
mod heap_trim_tests;
#[path = "../../src/window/state/wake_tests.rs"]
mod wake_tests;
#[doc(hidden)]
#[path = "../../src/window"]
pub mod frame {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::state::frame::*;
    #[allow(unused_imports)]
    use rune_motion::Spring;
    #[path = "state/frame_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/window"]
pub mod hold {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::state::hold::*;
    #[allow(unused_imports)]
    use crate::*;
    #[path = "state/hold_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/window"]
pub mod life {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::state::life::*;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use super::sight::Cover;
    #[allow(unused_imports)]
    use super::sight::Sight;
    #[path = "state/life_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/window"]
pub mod opacity {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::state::opacity::*;
    #[allow(unused_imports)]
    use crate::*;
    #[path = "state/opacity_tests.rs"]
    mod tests;
}
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "../../src/window"]
pub mod reopen {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::state::reopen::*;
    #[allow(unused_imports)]
    use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize, Position};
    #[allow(unused_imports)]
    use winit::window::{Fullscreen, WindowAttributes};
    #[allow(unused_imports)]
    use crate::windows::OpenAs;
    #[path = "state/reopen_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/window"]
pub mod rest {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::state::rest::*;
    #[allow(unused_imports)]
    use std::time::Duration;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[path = "state/rest_tests.rs"]
    mod tests;
}
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "../../src/window"]
pub mod reveal {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::state::reveal::*;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use super::{Cover, Life};
    #[path = "state/reveal_tests.rs"]
    mod tests;
}
