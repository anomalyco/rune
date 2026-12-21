// Split `frame` facade module mounted by `host_app_input.rs`.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::frame::*;
#[doc(hidden)]
#[path = "../../src/frame"]
pub mod after_presented {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::frame::after_presented::*;
    #[allow(unused_imports)]
    use std::collections::VecDeque;
    #[path = "after_presented_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/frame"]
pub mod capture {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::frame::capture::*;
    #[allow(unused_imports)]
    use std::sync::{Arc, mpsc};
    #[allow(unused_imports)]
    use crate::Tx;
    #[allow(unused_imports)]
    use crate::runtime::Waker;
    #[allow(unused_imports)]
    use decode::{decode_region_to_straight_linear, decode_region_to_straight_rgba};
    #[path = "capture_tests.rs"]
    mod tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod decode {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::frame::capture::decode::*;
        #[allow(unused_imports)]
        use super::CaptureError;
        #[path = "capture/decode_tests.rs"]
        mod tests;
    }
}
#[doc(hidden)]
#[path = "../../src/frame"]
pub mod clock {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::frame::clock::*;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[allow(unused_imports)]
    use crate::runtime::Runtime;
    #[allow(unused_imports)]
    use crate::runtime::{AppDriver, RuntimeCore};
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[allow(unused_imports)]
    use rune_motion::TrackId;
    #[path = "clock_walk_tests.rs"]
    mod walk_tests;
    #[path = "clock_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/frame"]
pub mod encoded {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::frame::encoded::*;
    #[path = "encoded_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/frame"]
pub mod host_step {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::frame::host_step::*;
    #[allow(unused_imports)]
    use crate::frame::clock::FrameClock;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[allow(unused_imports)]
    use crate::render::{Gpu, Renderer};
    #[allow(unused_imports)]
    use crate::runtime::RuntimeCore;
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[allow(unused_imports)]
    use crate::window::Missed;
    #[path = "host_step_tests.rs"]
    mod tests;
}
#[cfg(feature = "frame-profile")]
#[doc(hidden)]
#[path = "../../src/frame"]
pub mod live_log {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::frame::live_log::*;
    #[allow(unused_imports)]
    use std::cell::{Cell, RefCell};
    #[allow(unused_imports)]
    use std::io::Write;
    #[allow(unused_imports)]
    use super::host_clock::now_ns;
    #[allow(unused_imports)]
    use super::profile::{PHASES, ThreadCpuMark, thread_cpu_mark};
    #[path = "live_log_tests.rs"]
    mod tests;
}
#[cfg(all(test, not(target_arch = "wasm32")))]
static METAL_HOOK_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
#[doc(hidden)]
#[path = "../../src/frame"]
pub mod present_time {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::frame::present_time::*;
    #[cfg(any(feature = "json", target_arch = "wasm32", test))]
    #[allow(unused_imports)]
    use std::collections::VecDeque;
    #[cfg(any(feature = "json", target_arch = "wasm32", test))]
    #[allow(unused_imports)]
    use std::fmt::Write as _;
    #[cfg(any(feature = "json", target_arch = "wasm32", test))]
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[allow(unused_imports)]
    use std::time::Duration;
    #[cfg(any(feature = "json", target_arch = "wasm32", test))]
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[allow(unsafe_code)]
    #[path = "present_time_tests.rs"]
    mod tests;
    #[path = "present_time_walk_tests.rs"]
    mod walk_tests;
}
#[doc(hidden)]
#[path = "../../src/frame"]
pub mod presented {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::frame::presented::*;
    #[allow(unsafe_code)]
    #[path = "presented_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/frame"]
pub mod profile {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::frame::profile::*;
    #[cfg(all(test, feature = "frame-profile"))]
    #[path = "profile_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/frame"]
pub mod stage {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::frame::stage::*;
    #[path = "fast_paths_tests.rs"]
    mod fast_paths_tests;
    #[path = "observability_tests.rs"]
    mod observability_tests;
    #[path = "stage_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/frame"]
pub mod surface_stats {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::frame::surface_stats::*;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "surface_stats_inline_tests.rs"]
    mod tests;
}
