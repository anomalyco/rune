//! Split facade integration test harness: desktop shell and OS-integration facades.

include!("facade_shim/root.rs");

#[cfg(target_os = "macos")]
#[allow(dead_code, unused_macros, unused_imports)]
#[path = "../src/testing.rs"]
pub(crate) mod testing;

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/tooling"]
pub mod tooling {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::*;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(dead_code)]
    #[path = "test_png.rs"]
    pub(crate) mod test_png;
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/platform"]
pub mod platform {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::*;
    #[doc(hidden)]
    #[path = "."]
    pub mod wayland {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::*;
        #[allow(dead_code, unsafe_code)]
        #[path = "wayland/wire_test_support.rs"]
        pub(crate) mod wire_test_support;
    }
}

#[path = "../src/labels_tests.rs"]
mod labels_tests;

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "facade_shim/popup.rs"]
pub mod popup;

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "facade_shim/tray.rs"]
pub mod tray;

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "facade_shim/file_dialog.rs"]
pub mod file_dialog;

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "facade_shim/open_url.rs"]
pub mod open_url;

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "facade_shim/native_view.rs"]
pub mod native_view;

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "facade_shim/native_menu.rs"]
pub mod native_menu;

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "facade_shim/popup_menu.rs"]
pub mod popup_menu;

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "facade_shim/shortcuts.rs"]
pub mod shortcuts;

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/system_material"]
pub mod system_material {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::system_material::*;
    #[allow(unused_imports)]
    use rune_motion::NodeId;
    #[cfg(all(test, any(feature = "desktop-shell", not(target_os = "macos"))))]
    #[allow(unsafe_code)]
    #[path = "cpu_tests.rs"]
    mod cpu_tests;
    #[cfg(all(test, any(feature = "desktop-shell", not(target_os = "macos"))))]
    #[allow(unsafe_code)]
    #[path = "params_tests.rs"]
    mod params_tests;
    #[cfg(all(test, any(feature = "desktop-shell", not(target_os = "macos"))))]
    #[path = "tests.rs"]
    mod tests;
    #[cfg(all(feature = "desktop-shell", any(test, all(target_os = "windows", feature = "windows-system-material"))))]
    #[doc(hidden)]
    #[path = "."]
    pub mod windows {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::system_material::windows::*;
        #[allow(unused_imports)]
        use super::{MAX_NATIVE_MATERIALS_CAP, MaterialDraw, MaterialParams, Mode, SystemMaterial};
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[path = "windows/acrylic_tests.rs"]
        mod acrylic_tests;
        #[path = "windows/probe_tests.rs"]
        mod probe_tests;
        #[path = "windows/tests.rs"]
        mod tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod policy {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_shell::system_material::windows::policy::*;
            #[path = "windows/policy_tests.rs"]
            mod tests;
        }
    }
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/credentials"]
pub mod credentials {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::credentials::*;
    #[allow(unused_imports)]
    use std::collections::BTreeMap;
    #[allow(unused_imports)]
    use std::fmt;
    #[allow(unused_imports)]
    use std::sync::{Arc, Mutex, OnceLock};
    #[allow(unused_imports)]
    use rune_core::zeroize::Zeroizing;
    #[cfg(target_os = "android")]
    #[allow(unused_imports)]
    use android as system;
    #[cfg(target_vendor = "apple")]
    #[allow(unused_imports)]
    use apple as system;
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    #[allow(unused_imports)]
    use secret_service as system;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use windows as system;
    #[path = "account_tests.rs"]
    mod account_tests;
    #[path = "android_tests.rs"]
    mod android_tests;
    #[path = "delete_tests.rs"]
    mod delete_tests;
    #[path = "legacy_keyring_tests.rs"]
    mod legacy_keyring_tests;
    #[allow(unsafe_code)]
    #[path = "tests.rs"]
    mod tests;
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/taskbar"]
pub mod taskbar {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::taskbar::*;
    #[cfg(any(test, target_os = "linux"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod linux {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::taskbar::linux::*;
        #[cfg(any(test, all(target_os = "linux", feature = "dbus")))]
        #[allow(unused_imports)]
        use std::collections::{BTreeSet, HashMap};
        #[allow(unused_imports)]
        use crate::taskbar::Taskbar;
        #[cfg(any(test, all(target_os = "linux", feature = "dbus")))]
        #[allow(unused_imports)]
        use crate::taskbar::TaskbarProgress;
        #[path = "linux_tests.rs"]
        mod tests;
    }
    #[cfg(any(test, target_os = "macos"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod macos {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::taskbar::macos::*;
        #[allow(unused_imports)]
        use std::collections::HashMap;
        #[allow(unused_imports)]
        use crate::taskbar::AppBadge;
        #[path = "macos_tests.rs"]
        mod tests;
    }
    #[cfg(any(test, target_arch = "wasm32"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod web {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::taskbar::web::*;
        #[allow(unused_imports)]
        use crate::taskbar::{AppBadge, AppBadgeError};
        #[path = "web_tests.rs"]
        mod tests;
    }
    #[cfg(any(test, target_os = "windows"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod windows {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::taskbar::windows::*;
        #[path = "windows_tests.rs"]
        mod tests;
    }
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src"]
pub mod open_path {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::open_path::*;
    #[allow(unused_imports)]
    use std::ffi::OsStr;
    #[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))), test))]
    #[allow(unused_imports)]
    use std::ffi::OsString;
    #[allow(unused_imports)]
    use std::path::{Path, PathBuf};
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    #[allow(unused_imports)]
    use freedesktop::{dispatch_native, dispatch_open_with_native};
    #[cfg(target_os = "macos")]
    #[allow(unused_imports)]
    use macos::{dispatch_native, dispatch_open_with_native};
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use windows_shell::{dispatch_native, dispatch_open_with_native};
    #[cfg(all(test, target_os = "macos"))]
    #[allow(unused_imports)]
    use macos::build_macos_file_url;
    #[cfg(all(test, target_os = "windows"))]
    #[allow(unused_imports)]
    use windows_shell::build_shell_execute_info;
    #[allow(unused_imports)]
    use rune_el::open_path::check_for_platform;
    #[allow(unused_imports)]
    use rune_el::open_path::{
        OpenWithCall, QUICK_LOOK_SUPPORTED_PLATFORM, SUPPORTED_PLATFORM, check_quick_look_path,
        make_open_with_request, make_request, make_trash_paths, open_with_callback,
        validate_open_with_request,
    };
    #[path = "open_path_tests.rs"]
    mod tests;
    #[path = "open_path_wayland_tests.rs"]
    mod wayland_tests;
    #[path = "quick_look_tests.rs"]
    mod quick_look_tests;
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/desktop_pointer"]
pub mod desktop_pointer {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::desktop_pointer::*;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[cfg(any(target_os = "macos", target_os = "windows", all(target_os = "linux", feature = "x11")))]
    #[allow(unused_imports)]
    use std::sync::OnceLock;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, Ordering};
    #[allow(unused_imports)]
    use crate::PointerButton;
    #[cfg(any(test, target_os = "macos", target_os = "windows", all(target_os = "linux", feature = "x11")))]
    #[allow(unused_imports)]
    use hub::{DispatchMode, Hub, PointerBackend, SampleSink};
    #[allow(unused_imports)]
    use hub::{SampleRing, StampedEvent};
    #[path = "tests.rs"]
    mod tests;
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/spotlight"]
pub mod spotlight {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::spotlight::*;
    #[allow(unused_imports)]
    use std::time::{SystemTime, UNIX_EPOCH};
    #[allow(unsafe_code)]
    #[path = "tests.rs"]
    mod tests;
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/login_item"]
pub mod login_item {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::login_item::*;
    #[allow(unused_imports)]
    use std::collections::BTreeMap;
    #[allow(unused_imports)]
    use std::fmt;
    #[allow(unused_imports)]
    use std::sync::{Mutex, OnceLock};
    #[cfg(target_os = "macos")]
    #[allow(unused_imports)]
    use macos::live as system;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use windows::live as system;
    #[cfg(target_os = "linux")]
    #[allow(unused_imports)]
    use linux::live as system;
    #[path = "tests.rs"]
    mod tests;
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/clipboard"]
pub mod clipboard {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::clipboard::*;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, Ordering};
    #[allow(unused_imports)]
    use std::sync::{Arc, Once, mpsc};
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use std::time::Duration;
    #[cfg(any(test, target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use crate::Runtime;
    #[allow(unused_imports)]
    use crate::Waker;
    #[cfg(target_os = "linux")]
    #[allow(unused_imports)]
    use rune_core::time::Instant;
    #[cfg(target_os = "linux")]
    #[allow(unused_imports)]
    use rune_core::zeroize::Zeroizing;
    #[path = "offer_tests.rs"]
    mod offer_tests;
    #[path = "tests.rs"]
    mod tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod watch {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::clipboard::watch::*;
        #[path = "watch_tests.rs"]
        mod tests;
    }
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/power"]
pub mod power {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::power::*;
    #[allow(unused_imports)]
    use std::time::Duration;
    #[allow(unsafe_code)]
    #[path = "tests.rs"]
    mod tests;
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/print"]
pub mod print {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::print::*;
    #[allow(unused_imports)]
    use std::fmt;
    #[allow(unused_imports)]
    use crate::Pixels;
    #[cfg(target_os = "macos")]
    #[allow(unused_imports)]
    use macos::live as system;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use windows::live as system;
    #[cfg(target_os = "linux")]
    #[allow(unused_imports)]
    use linux::live as system;
    #[cfg(target_arch = "wasm32")]
    #[allow(unused_imports)]
    use web::live as system;
    #[path = "tests.rs"]
    mod tests;
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/message_dialog"]
pub mod message_dialog {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::message_dialog::*;
    #[cfg(target_os = "macos")]
    #[allow(unused_imports)]
    use macos::live as system;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use windows::live as system;
    #[cfg(target_os = "linux")]
    #[allow(unused_imports)]
    use linux::live as system;
    #[allow(unsafe_code)]
    #[path = "tests.rs"]
    mod tests;
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/handoff"]
pub mod handoff {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::handoff::*;
    #[allow(unused_imports)]
    use std::path::Path;
    #[allow(unsafe_code)]
    #[path = "tests.rs"]
    mod tests;
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/drag_out"]
pub mod drag_out {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::drag_out::*;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[path = "tests.rs"]
    mod tests;
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src"]
pub mod look_up {
    #[allow(unused_imports)]
    pub use rune_el::look_up::{LookUpAnchor, LookUpRequest};
    #[allow(unused_imports)]
    pub(crate) use rune_el::look_up::MAX_LOOK_UP_BYTES;
    #[allow(unused_imports)]
    pub(crate) use rune_el::look_up::{PendingLookUp, macos_placement, sanitize_term};
    #[path = "look_up_tests.rs"]
    mod tests;
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src"]
pub mod session_lock {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::session_lock::*;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use std::collections::VecDeque;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, Ordering};
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use std::sync::{Mutex, OnceLock};
    #[path = "session_lock_tests.rs"]
    mod tests;
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src"]
pub mod haptics {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::haptics::*;
    #[path = "haptics_tests.rs"]
    mod tests;
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src"]
pub mod web_image {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::web_image::*;
    #[cfg(any(test, target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use rune_json::{Value, json};
    #[path = "web_image_tests.rs"]
    mod tests;
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/share"]
pub mod share {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::share::*;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use crate::runtime::Waker;
    #[doc(hidden)]
    #[path = "."]
    pub mod incoming {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::share::incoming::*;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use crate::app::App;
        #[allow(unused_imports)]
        use crate::open_url::incoming::{Glue, Inbox, Listening};
        #[path = "incoming_tests.rs"]
        mod tests;
    }
}
