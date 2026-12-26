// Split `tooling::inspect_socket` facade module mounted by `tests` harness.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_devtools::tooling::inspect_socket::*;
#[cfg(all(test, not(all(target_arch = "wasm32", not(feature = "tooling")))))]
#[path = "../../src/tooling/inspect_socket/background_tests.rs"]
mod background_tests;
#[path = "../../src/tooling/inspect_socket/hardening_tests.rs"]
mod hardening_tests;
#[path = "../../src/tooling/inspect_socket/tests.rs"]
mod tests;
#[path = "../../src/tooling/inspect_socket/transport_security_tests.rs"]
mod transport_security_tests;
#[path = "../../src/tooling/inspect_socket/v2_tests.rs"]
mod v2_tests;
#[cfg(all(
    not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")),
    any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test),
))]
#[doc(hidden)]
#[path = "../../src/tooling"]
pub mod desktop_host {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::inspect_socket::desktop_host::*;
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[allow(unused_imports)]
    use std::sync::atomic::AtomicUsize;
    #[allow(unused_imports)]
    use std::time::Duration;
    #[allow(unused_imports)]
    use rune_json::json;
    #[allow(unused_imports)]
    use winit::event_loop::ActiveEventLoop;
    #[allow(unused_imports)]
    use crate::rewind::capture::{
        CaptureOptions, ObservedSurfaceCounts, PrivacyPolicy, prepare_runecap_core,
    };
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[allow(unused_imports)]
    use crate::tooling::inspect_socket::MAX_PENDING_WAITS;
    #[allow(unused_imports)]
    use crate::tooling::inspect_socket::protocol::{
        ActionMethod, CaptureSaveMethod, ClockMethod, ClockMode, ERR_ACTION_REJECTED, ERR_CLOCK,
        ERR_INPUT, ERR_INPUT_DENIED, ERR_OVERLOADED, ERR_SHUTDOWN, ERR_STALE_REVISION, ERR_TIMEOUT,
        ERR_WINDOW, FindMethod, InputMethod, Method, RecordStartMethod, SnapMethod,
        WaitCondition, WaitMethod, WindowAppearanceMethod, WindowResizeMethod, hello_result_with_meta,
    };
    #[allow(unused_imports)]
    use crate::tooling::inspect_socket::semantic::{ActionDispatchError, SemanticTracker, dispatch_semantic_action};
    #[allow(unused_imports)]
    use crate::tooling::inspect_socket::transport::{
        CaptureWriteJob, IncomingRequest, InspectServer, ReplyHandle,
    };
    #[allow(unused_imports)]
    use crate::tooling::{Kind, dispatch_inspect_window_batch, tree_json_core};
    #[allow(unused_imports)]
    use crate::window::AnyHost;
    #[allow(unused_imports)]
    use crate::window::tooling_hooks::{DesktopInspectBridge, OffscreenFallbackCache};
    #[allow(unused_imports)]
    use hosts::{
        HostWindowSet, attach_live_inspect_clipboard, check_batch_input_denied,
        dispatch_overlay_inspect_batch, enqueue_inspect_snap, find_host_by_key_mut,
        find_overlay_by_key_mut, find_overlay_by_key_ref, find_overlay_with_file_dialog_mut,
        host_ref_at, is_file_dialog_only_batch, next_offscreen_fallback_at, pending_item_settled,
        request_inspect_host_redraw, request_inspect_redraws, resolve_host_index, resolve_host_mut,
        run_inspect_offscreen_fallback, send_window_not_found, summarize_windows, touched_host_keys,
    };
    #[doc(hidden)]
    #[path = "."]
    pub mod hosts {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_devtools::tooling::inspect_socket::desktop_host::hosts::*;
        #[allow(unused_imports)]
        use std::path::PathBuf;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicUsize, Ordering};
        #[allow(unused_imports)]
        use rune_json::{Value, json};
        #[allow(unused_imports)]
        use crate::frame::capture::{CaptureKind, CapturedData};
        #[allow(unused_imports)]
        use crate::tooling::inspect_socket::MAX_PENDING_SNAPS;
        #[allow(unused_imports)]
        use crate::tooling::inspect_socket::protocol::{ERR_CAPTURE, ERR_OVERLOADED, ERR_WINDOW};
        #[allow(unused_imports)]
        use crate::tooling::inspect_socket::query::MAX_RESIZE_DIMENSION;
        #[allow(unused_imports)]
        use crate::tooling::inspect_socket::transport::{
            ReplyHandle, SnapWriteJob, SnapWriter, try_increment_bounded,
        };
        #[allow(unused_imports)]
        use crate::tooling::{
            Ev, InspectDismiss, InspectWindowSet, Kind, SyntheticDragOut, dispatch_inspect_one_event,
            tree_json_core,
        };
        #[allow(unused_imports)]
        use crate::window::AnyHost;
        #[allow(unused_imports)]
        use crate::window::tooling_hooks::{InspectHost, OFFSCREEN_FALLBACK_DELAY, OffscreenFallbackCache};
        #[path = "inspect_socket/desktop_host/hosts_tests.rs"]
        mod tests;
    }
}
