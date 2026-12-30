// Split `platform::layer_shell` facade module mounted by `tests` harness.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::platform::layer_shell::*;
#[allow(unused_imports)]
use std::ptr::NonNull;
#[allow(unused_imports)]
use std::sync::atomic::{AtomicBool, Ordering};
#[allow(unused_imports)]
use std::sync::Arc;
#[allow(unused_imports)]
use std::time::Duration;
#[allow(unused_imports)]
use winit::raw_window_handle::{RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle};
#[allow(unused_imports)]
use rune_wayland::protocol::wl_callback::{self, WlCallback};
#[allow(unused_imports)]
use rune_wayland::protocol::wl_region::WlRegion;
#[allow(unused_imports)]
use rune_wayland::protocol::wl_surface::{self, WlSurface};
#[allow(unused_imports)]
use rune_wayland::protocol::{wl_seat::{self, WlSeat}, wl_pointer::{self, WlPointer}, wl_keyboard::{self, WlKeyboard}, wl_touch::{self, WlTouch}};
#[allow(unused_imports)]
use rune_wayland::{Connection, Dispatch, DispatchError, EventQueue, Proxy, QueueHandle};
#[allow(unused_imports)]
use rune_wayland::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1};
#[allow(unused_imports)]
use rune_wayland::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
#[allow(unused_imports)]
use rune_wayland::wp::fractional_scale::v1::client::wp_fractional_scale_v1::{self, WpFractionalScaleV1};
#[allow(unused_imports)]
use rune_wayland::wp::idle_inhibit::zv1::client::zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1;
#[allow(unused_imports)]
use rune_wayland::wp::pointer_gestures::zv1::client::zwp_pointer_gesture_pinch_v1::{self, ZwpPointerGesturePinchV1};
#[allow(unused_imports)]
use rune_wayland::wp::pointer_gestures::zv1::client::zwp_pointer_gestures_v1::ZwpPointerGesturesV1;
#[allow(unused_imports)]
use rune_wayland::wp::text_input::zv3::client::zwp_text_input_v3::ZwpTextInputV3;
#[allow(unused_imports)]
use rune_wayland::wp::viewporter::client::wp_viewport::WpViewport;
#[allow(unused_imports)]
use rune_wayland::wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
#[allow(unused_imports)]
use rune_wayland::wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{self, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1};
#[allow(unused_imports)]
use super::layer_shell_machine::{activation as activation_machine, connection, frame_callback, idle_inhibit as idle_inhibit_machine, key_watchdog, keyboard, output as output_machine, outside as outside_machine, pinch, placement as placement_machine, pointer, readiness::{self, CloseKind}, repeat, scale as scale_machine, text_input as text_input_machine, touch};
#[allow(unused_imports)]
use crate::overlay::Placement;
#[allow(unused_imports)]
use crate::runtime::Waker;
#[allow(unused_imports)]
use crate::{OverlayInput, OverlayOptions, OverlayPlacement};
#[allow(unused_imports)]
use keymap::{key_event, key_modifier_state, key_mods, read_keymap_fd, unmodified_text};
#[allow(unused_imports)]
use keymap::feed_compose;
#[path = "../../src/platform/layer_shell/xkb_tests.rs"]
mod xkb_tests;
#[path = "../../src/platform/layer_shell/bar_dock_tests.rs"]
mod bar_dock_tests;
#[path = "../../src/platform/layer_shell/configure_tests.rs"]
mod configure_tests;
#[allow(unsafe_code)]
#[path = "../../src/platform/layer_shell/dnd_tests.rs"]
mod dnd_tests;
#[path = "../../src/platform/layer_shell/dnd_routing_tests.rs"]
mod dnd_routing_tests;
#[path = "../../src/platform/layer_shell_tests.rs"]
mod tests;
#[path = "../../src/platform/layer_shell/idle_inhibit_tests.rs"]
mod idle_inhibit_tests;
#[allow(unsafe_code)]
#[path = "../../src/platform/layer_shell/keys_tests.rs"]
mod keys_tests;
#[path = "../../src/platform/layer_shell/output_tests.rs"]
mod output_tests;
#[path = "../../src/platform/layer_shell/outside_tests.rs"]
mod outside_tests;
#[path = "../../src/platform/layer_shell/scale_tests.rs"]
mod scale_tests;
#[allow(unsafe_code)]
#[path = "../../src/platform/layer_shell/seat_tests.rs"]
mod seat_tests;
#[path = "../../src/platform/layer_shell/seat_multi_tests.rs"]
mod seat_multi_tests;
#[path = "../../src/platform/layer_shell/shortcuts_inhibit_tests.rs"]
mod shortcuts_inhibit_tests;
#[path = "../../src/platform/layer_shell/pinch_tests.rs"]
mod pinch_tests;
#[path = "../../src/platform/layer_shell/pointer_tests.rs"]
mod pointer_tests;
#[path = "../../src/platform/layer_shell/tablet_tests.rs"]
mod tablet_tests;
#[path = "../../src/platform/layer_shell/touch_tests.rs"]
mod touch_tests;
#[path = "../../src/platform/layer_shell/watch_tests.rs"]
mod watch_tests;
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod activation {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::layer_shell::activation::*;
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[allow(unused_imports)]
    use rune_wayland::protocol::wl_seat::WlSeat;
    #[allow(unused_imports)]
    use rune_wayland::protocol::wl_surface::WlSurface;
    #[allow(unused_imports)]
    use rune_wayland::{Connection, Dispatch, EventQueue, QueueHandle};
    #[allow(unused_imports)]
    use rune_wayland::Proxy;
    #[allow(unused_imports)]
    use rune_wayland::xdg::activation::v1::client::xdg_activation_token_v1::{self, XdgActivationTokenV1};
    #[allow(unused_imports)]
    use rune_wayland::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
    #[allow(unused_imports)]
    use super::super::layer_shell_machine::activation::{StartFlush, TokenPoll, Wire, begin_request};
    #[allow(unused_imports)]
    use super::super::layer_shell_machine::connection;
    #[allow(unused_imports)]
    use super::dead::classify_turn_error;
    #[allow(unused_imports)]
    use super::globals::SharedGlobals;
    #[path = "layer_shell/activation_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod globals {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::layer_shell::globals::*;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, Ordering};
    #[allow(unused_imports)]
    use std::sync::{Arc, Mutex, OnceLock};
    #[allow(unused_imports)]
    use rune_wayland::backend::{Backend, WaylandError};
    #[allow(unused_imports)]
    use rune_wayland::globals::registry_queue_init;
    #[allow(unused_imports)]
    use rune_wayland::protocol::wl_compositor::WlCompositor;
    #[allow(unused_imports)]
    use rune_wayland::protocol::wl_region::WlRegion;
    #[allow(unused_imports)]
    use rune_wayland::protocol::wl_surface::WlSurface;
    #[allow(unused_imports)]
    use rune_wayland::{Connection, Dispatch, Proxy};
    #[allow(unused_imports)]
    use rune_wayland::ext::background_effect::v1::client::ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1;
    #[allow(unused_imports)]
    use rune_wayland::ext::background_effect::v1::client::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1;
    #[allow(unused_imports)]
    use rune_wayland::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1;
    #[cfg(feature = "kde-blur")]
    #[allow(unused_imports)]
    use rune_wayland::plasma::blur::client::org_kde_kwin_blur::OrgKdeKwinBlur;
    #[cfg(feature = "kde-blur")]
    #[allow(unused_imports)]
    use rune_wayland::plasma::blur::client::org_kde_kwin_blur_manager::OrgKdeKwinBlurManager;
    #[allow(unused_imports)]
    use rune_wayland::wlr::layer_shell::v1::client::zwlr_layer_shell_v1::ZwlrLayerShellV1;
    #[allow(unused_imports)]
    use winit::raw_window_handle::WaylandDisplayHandle;
    #[allow(unused_imports)]
    use super::super::layer_shell_machine::connection;
    #[allow(unused_imports)]
    use super::super::layer_shell_machine::globals_pool::{DisplayPool, DrainTracker};
    #[allow(unused_imports)]
    use super::dead::{classify_turn_error, format_wayland_error};
    #[allow(unused_imports)]
    use crate::platform::wayland::backdrop::policy::{CompositorProtocol, choose_protocol};
    #[allow(unused_imports)]
    use crate::platform::wayland::drop::watch::destroy_globals;
    #[allow(unused_imports)]
    use state::{
        GlobalsInner, GlobalsState, destroy_shell, drain_queue, release_kde_appmenu_manager,
        release_output, release_pointer_gestures, release_shm,
    };
    #[path = "layer_shell/globals_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod surface {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::layer_shell::surface::*;
    #[allow(unused_imports)]
    use super::*;
    #[path = "layer_shell/surface_tests.rs"]
    mod tests;
}
