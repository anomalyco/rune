// Split `platform::x11` facade module mounted by `tests` harness.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::platform::x11::*;
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod activation {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::x11::activation::*;
    #[path = "x11/activation_tests.rs"]
    mod tests;
}
#[cfg(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod appmenu {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::x11::appmenu::*;
    #[path = "x11/appmenu_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod aspect_ratio {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::x11::aspect_ratio::*;
    #[path = "x11/aspect_ratio_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod drag_source {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::x11::drag_source::*;
    #[path = "x11/drag_source/protocol_tests.rs"]
    mod protocol_tests;
    #[path = "x11/drag_source/setup_tests.rs"]
    mod setup_tests;
    #[path = "x11/drag_source/tests.rs"]
    mod tests;
    #[cfg(all(test, unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    #[path = "x11/drag_source/wire_tests.rs"]
    mod wire_tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod machine {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::x11::drag_source::machine::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use super::protocol::{XdndAction, XdndAtoms, point_in_rect};
        #[allow(unused_imports)]
        use rune_transfer::drag_out::{DragOperation, DragOperations, DragOutcome};
        #[path = "x11/drag_source/machine/helper_tests.rs"]
        mod helper_tests;
    }
}
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod overlay {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::x11::overlay::*;
    #[allow(unused_imports)]
    use crate::input::pointer_observer::FollowMode;
    #[allow(unused_imports)]
    use winit::platform::x11::{self as rw_x11, WindowExtX11, X11ConnectionHandle};
    #[allow(unused_imports)]
    use rune_x11::xproto::Rectangle;
    #[path = "x11/overlay_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod query {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::x11::query::*;
    #[allow(unused_imports)]
    use std::sync::Mutex;
    #[path = "x11/query_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod resize_sync {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::x11::resize_sync::*;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[path = "x11/resize_sync_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod skip_taskbar {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::x11::skip_taskbar::*;
    #[path = "x11/skip_taskbar_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod transient {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::x11::transient::*;
    #[allow(unused_imports)]
    use crate::window::spec::TransientOutcome;
    #[path = "x11/transient_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod window_menu {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::x11::window_menu::*;
    #[path = "x11/window_menu_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod wm_state {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::x11::wm_state::*;
    #[allow(unused_imports)]
    use crate::window::wm_state::{DecorationMode, TiledEdges, WindowActions, WindowManagerState};
    #[path = "x11/wm_state_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod xwayland {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::x11::xwayland::*;
    #[allow(unused_imports)]
    use crate::NativeDisplayId;
    #[path = "x11/xwayland_tests.rs"]
    mod tests;
}
