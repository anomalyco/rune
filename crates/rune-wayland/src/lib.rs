//! Minimal first-party Wayland client runtime and offline-generated protocol bindings backed
//! directly by `dlopen("libwayland-client.so.0")`.
//!
//! Enabling `wayland-core` compiles the client runtime and the 8 core desktop protocols (38
//! interfaces); enabling `wayland` (which implies `wayland-core`) adds the remaining 24 extended
//! protocols (72 interfaces, for 32 protocols / 110 interfaces total).
//!
//! Replaces `wayland-client`, `wayland-backend`, `wayland-scanner`, `wayland-protocols*`,
//! `wayland-sys`, `quick-xml`, `scoped-tls`, and `downcast-rs` while preserving genuine
//! `libwayland-client` `wl_display*` and `wl_surface*` C pointers for Vulkan WSI.
//!
//! Downstream crates can generate bindings for additional Wayland protocol XML files that share
//! this crate's [`Connection`], [`EventQueue`], and built-in interfaces (such as `wl_surface`,
//! `wl_output`, and `wl_seat`) without adding them to Rune:
//!
//! ```text
//! node tools/gen-wayland-protocols.mjs --external --out src/my_proto.rs path/to/protocol.xml
//! ```
//!
//! Pass `--crate-path <path>` when `rune-wayland` is renamed or re-exported, and repeatable
//! `--import <mod-path>` flags to reference interfaces generated in another module. Generated
//! code targets the hidden `__bindings` module, which carries no stability promise beyond matching
//! the generator from the same `rune-wayland` revision.
//!
//! On non-desktop-Unix targets (Windows, Apple platforms, Android, Redox, and WebAssembly) — or
//! when neither `wayland-core` nor `wayland` is enabled — this crate compiles to an empty
//! `#![no_std]` crate.

#![cfg_attr(
    not(all(
        unix,
        not(any(
            target_vendor = "apple",
            target_os = "android",
            target_os = "redox",
            target_family = "wasm"
        )),
        any(feature = "wayland", feature = "wayland-core")
    )),
    no_std
)]
#![allow(dead_code)]

#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm")), any(feature = "wayland", feature = "wayland-core")))]
pub mod backend;
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm")), any(feature = "wayland", feature = "wayland-core")))]
pub(crate) mod dispatch;
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm")), any(feature = "wayland", feature = "wayland-core")))]
pub(crate) mod ffi;
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm")), any(feature = "wayland", feature = "wayland-core")))]
pub mod globals;
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm")), any(feature = "wayland", feature = "wayland-core")))]
#[macro_use]
mod macros;
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm")), any(feature = "wayland", feature = "wayland-core")))]
pub(crate) mod marshal;
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm")), any(feature = "wayland", feature = "wayland-core")))]
pub(crate) mod proto;
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm")), any(feature = "wayland", feature = "wayland-core")))]
pub mod queue;
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm")), any(feature = "wayland", feature = "wayland-core")))]
pub(crate) mod types;

// `delegate_noop` and `event_created_child` are exported directly at the crate root via
// `#[macro_export]` in `macros.rs`.
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm")), any(feature = "wayland", feature = "wayland-core")))]
pub use queue::{Connection, EventQueue, QueueHandle};
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm")), any(feature = "wayland", feature = "wayland-core")))]
pub use types::{
    ConnectError, Dispatch, DispatchError, InvalidId, ObjectId, ObjectInfo, ProtocolError, Proxy,
    WEnum, WaylandError,
};

/// Loads `libwayland-client.so.0` and resolves its required symbols ahead of the first
/// [`Connection`], returning `true` if the library is available.
///
/// Safe to call from any thread, including concurrently with other `preload` calls or
/// [`Connection`] creation. The result is cached for the lifetime of the process, so later calls
/// and connections reuse the loaded handle without repeating `dlopen` or `dlsym`.
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm")), any(feature = "wayland", feature = "wayland-core")))]
pub fn preload() -> bool {
    ffi::WaylandLib::preload()
}

/// Support items consumed by protocol bindings generated with `tools/gen-wayland-protocols.mjs`.
///
/// Not a stable public API: items here are only guaranteed to match the generator from the same
/// `rune-wayland` revision. Only populate [`ffi::SyncSlice`], [`ffi::WlInterface`],
/// [`ffi::WlMessage`], [`Interface`], and [`MessageDesc`] with valid, immutable `'static`
/// Wayland protocol descriptors as emitted by the generator.
#[doc(hidden)]
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm")), any(feature = "wayland", feature = "wayland-core")))]
pub mod __bindings {
    pub use crate::queue::{Connection, QueueHandle};
    pub use crate::types::{
        Arg, ArgType, Dispatch, DispatchError, Interface, MessageDesc, ObjectData, ObjectId, Proxy,
        ProxyInner, RawArgs, RawArgsIntoIter, RawMessage, SendArg, WEnum, bad_message,
        same_interface, sender_proxy, take_opt_proxy, take_proxy, to_cstring,
    };
    pub use crate::{
        __wl_bits as wl_bits, __wl_enum as wl_enum, __wl_proxy_struct as wl_proxy_struct,
    };

    /// C ABI descriptor types and shared empty type table for generated `wl_interface` statics.
    pub mod ffi {
        pub use crate::ffi::{SyncSlice, TYPES_NULL, WlInterface, WlMessage};
    }

    /// Flat re-export of every protocol interface module enabled in this `rune-wayland` build.
    pub mod all {
        pub use crate::proto::all::*;
    }

    /// Returns `inner` unchanged when its interface matches `interface`, or an inert
    /// [`ProxyInner`] for `interface` on the same backend otherwise.
    #[inline]
    pub fn check_proxy_inner(inner: ProxyInner, interface: &'static Interface) -> ProxyInner {
        if same_interface(inner.id.interface(), interface) {
            inner
        } else {
            ProxyInner::inert(inner.backend, interface)
        }
    }

    /// Borrows the [`ObjectId`] backing `proxy` without cloning its liveness handle.
    #[inline]
    pub fn object_id<P: Proxy>(proxy: &P) -> &ObjectId {
        &proxy.inner().id
    }
}

/// Re-exports matching `wayland_client::backend` / `wayland_backend::client`.
/// Core Wayland protocol (`wayland.xml`, excluding legacy `wl_shell*`).
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm")), any(feature = "wayland", feature = "wayland-core")))]
pub mod protocol {
    pub use super::proto::all::{
        wl_buffer, wl_callback, wl_compositor, wl_data_device, wl_data_device_manager,
        wl_data_offer, wl_data_source, wl_display, wl_fixes, wl_keyboard, wl_output, wl_pointer,
        wl_region, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_subcompositor, wl_subsurface,
        wl_surface, wl_touch,
    };
}

/// XDG protocol family (`xdg-shell`, `xdg-activation`, `xdg-decoration`, and `xdg-output` in
/// `wayland-core`; `xdg-dialog`, `xdg-toplevel-icon`, and `xdg-foreign` behind `wayland`).
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm")), any(feature = "wayland", feature = "wayland-core")))]
pub mod xdg {
    pub mod shell {
        pub mod client {
            pub use crate::proto::all::{
                xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base,
            };
        }
    }
    pub mod activation {
        pub mod v1 {
            pub mod client {
                pub use crate::proto::all::{
                    xdg_activation_token_v1, xdg_activation_v1,
                };
            }
        }
    }
    #[cfg(feature = "wayland")]
    pub mod dialog {
        pub mod v1 {
            pub mod client {
                pub use crate::proto::all::{xdg_dialog_v1, xdg_wm_dialog_v1};
            }
        }
    }
    #[cfg(feature = "wayland")]
    pub mod toplevel_icon {
        pub mod v1 {
            pub mod client {
                pub use crate::proto::all::{
                    xdg_toplevel_icon_manager_v1, xdg_toplevel_icon_v1,
                };
            }
        }
    }
    pub mod decoration {
        pub mod zv1 {
            pub mod client {
                pub use crate::proto::all::{
                    zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1,
                };
            }
        }
    }
    #[cfg(feature = "wayland")]
    pub mod foreign {
        pub mod zv2 {
            pub mod client {
                pub use crate::proto::all::{
                    zxdg_exported_v2, zxdg_exporter_v2, zxdg_imported_v2, zxdg_importer_v2,
                };
            }
        }
    }
    pub mod xdg_output {
        pub mod zv1 {
            pub mod client {
                pub use crate::proto::all::{zxdg_output_manager_v1, zxdg_output_v1};
            }
        }
    }
}

/// `wp` / `zwp` protocol family (3 protocols in `wayland-core`: `viewporter`, `cursor-shape`,
/// `fractional-scale`; 13 extended protocols behind `wayland`).
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm")), any(feature = "wayland", feature = "wayland-core")))]
pub mod wp {
    #[cfg(feature = "wayland")]
    pub mod color_management {
        pub mod v1 {
            pub mod client {
                pub use crate::proto::all::{
                    wp_color_management_output_v1, wp_color_management_surface_feedback_v1,
                    wp_color_management_surface_v1, wp_color_manager_v1,
                    wp_image_description_creator_icc_v1, wp_image_description_creator_params_v1,
                    wp_image_description_info_v1, wp_image_description_v1,
                };
            }
        }
    }
    pub mod viewporter {
        pub mod client {
            pub use crate::proto::all::{wp_viewport, wp_viewporter};
        }
    }
    #[cfg(feature = "wayland")]
    pub mod presentation_time {
        pub mod client {
            pub use crate::proto::all::{wp_presentation, wp_presentation_feedback};
        }
    }
    #[cfg(feature = "wayland")]
    pub mod linux_dmabuf {
        pub mod zv1 {
            pub mod client {
                pub use crate::proto::all::{
                    zwp_linux_buffer_params_v1, zwp_linux_dmabuf_feedback_v1, zwp_linux_dmabuf_v1,
                };
            }
        }
    }
    pub mod cursor_shape {
        pub mod v1 {
            pub mod client {
                pub use crate::proto::all::{
                    wp_cursor_shape_device_v1, wp_cursor_shape_manager_v1,
                };
            }
        }
    }
    pub mod fractional_scale {
        pub mod v1 {
            pub mod client {
                pub use crate::proto::all::{
                    wp_fractional_scale_manager_v1, wp_fractional_scale_v1,
                };
            }
        }
    }
    #[cfg(feature = "wayland")]
    pub mod pointer_warp {
        pub mod v1 {
            pub mod client {
                pub use crate::proto::all::wp_pointer_warp_v1;
            }
        }
    }
    #[cfg(feature = "wayland")]
    pub mod single_pixel_buffer {
        pub mod v1 {
            pub mod client {
                pub use crate::proto::all::wp_single_pixel_buffer_manager_v1;
            }
        }
    }
    #[cfg(feature = "wayland")]
    pub mod idle_inhibit {
        pub mod zv1 {
            pub mod client {
                pub use crate::proto::all::{
                    zwp_idle_inhibit_manager_v1, zwp_idle_inhibitor_v1,
                };
            }
        }
    }
    #[cfg(feature = "wayland")]
    pub mod keyboard_shortcuts_inhibit {
        pub mod zv1 {
            pub mod client {
                pub use crate::proto::all::{
                    zwp_keyboard_shortcuts_inhibit_manager_v1, zwp_keyboard_shortcuts_inhibitor_v1,
                };
            }
        }
    }
    #[cfg(feature = "wayland")]
    pub mod pointer_constraints {
        pub mod zv1 {
            pub mod client {
                pub use crate::proto::all::{
                    zwp_confined_pointer_v1, zwp_locked_pointer_v1, zwp_pointer_constraints_v1,
                };
            }
        }
    }
    #[cfg(feature = "wayland")]
    pub mod pointer_gestures {
        pub mod zv1 {
            pub mod client {
                pub use crate::proto::all::{
                    zwp_pointer_gesture_hold_v1, zwp_pointer_gesture_pinch_v1,
                    zwp_pointer_gesture_swipe_v1, zwp_pointer_gestures_v1,
                };
            }
        }
    }
    #[cfg(feature = "wayland")]
    pub mod primary_selection {
        pub mod zv1 {
            pub mod client {
                pub use crate::proto::all::{
                    zwp_primary_selection_device_manager_v1, zwp_primary_selection_device_v1,
                    zwp_primary_selection_offer_v1, zwp_primary_selection_source_v1,
                };
            }
        }
    }
    #[cfg(feature = "wayland")]
    pub mod relative_pointer {
        pub mod zv1 {
            pub mod client {
                pub use crate::proto::all::{
                    zwp_relative_pointer_manager_v1, zwp_relative_pointer_v1,
                };
            }
        }
    }
    #[cfg(feature = "wayland")]
    pub mod tablet {
        pub mod zv2 {
            pub mod client {
                pub use crate::proto::all::{
                    zwp_tablet_manager_v2, zwp_tablet_pad_dial_v2, zwp_tablet_pad_group_v2,
                    zwp_tablet_pad_ring_v2, zwp_tablet_pad_strip_v2, zwp_tablet_pad_v2,
                    zwp_tablet_seat_v2, zwp_tablet_tool_v2, zwp_tablet_v2,
                };
            }
        }
    }
    #[cfg(feature = "wayland")]
    pub mod text_input {
        pub mod zv3 {
            pub mod client {
                pub use crate::proto::all::{
                    zwp_text_input_manager_v3, zwp_text_input_v3,
                };
            }
        }
    }
}

/// `ext` staging protocol family (3 protocols; requires `wayland`).
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm")), feature = "wayland"))]
pub mod ext {
    pub mod background_effect {
        pub mod v1 {
            pub mod client {
                pub use crate::proto::all::{
                    ext_background_effect_manager_v1, ext_background_effect_surface_v1,
                };
            }
        }
    }
    pub mod data_control {
        pub mod v1 {
            pub mod client {
                pub use crate::proto::all::{
                    ext_data_control_device_v1, ext_data_control_manager_v1,
                    ext_data_control_offer_v1, ext_data_control_source_v1,
                };
            }
        }
    }
    pub mod session_lock {
        pub mod v1 {
            pub mod client {
                pub use crate::proto::all::{
                    ext_session_lock_manager_v1, ext_session_lock_surface_v1, ext_session_lock_v1,
                };
            }
        }
    }
}

/// `wlr` unstable protocol family (3 protocols; requires `wayland`).
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm")), feature = "wayland"))]
pub mod wlr {
    pub mod layer_shell {
        pub mod v1 {
            pub mod client {
                pub use crate::proto::all::{
                    zwlr_layer_shell_v1, zwlr_layer_surface_v1,
                };
            }
        }
    }
    pub mod data_control {
        pub mod v1 {
            pub mod client {
                pub use crate::proto::all::{
                    zwlr_data_control_device_v1, zwlr_data_control_manager_v1,
                    zwlr_data_control_offer_v1, zwlr_data_control_source_v1,
                };
            }
        }
    }
    pub mod virtual_pointer {
        pub mod v1 {
            pub mod client {
                pub use crate::proto::all::{
                    zwlr_virtual_pointer_manager_v1, zwlr_virtual_pointer_v1,
                };
            }
        }
    }
}

/// KDE Plasma protocol family (`appmenu` requires `wayland`; `blur` requires `kde-blur`).
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm")), feature = "wayland"))]
pub mod plasma {
    pub mod appmenu {
        pub mod client {
            pub use crate::proto::all::{
                org_kde_kwin_appmenu, org_kde_kwin_appmenu_manager,
            };
        }
    }
    #[cfg(feature = "kde-blur")]
    pub mod blur {
        pub mod client {
            pub use crate::proto::all::{
                org_kde_kwin_blur, org_kde_kwin_blur_manager,
            };
        }
    }
}

/// Compact `FxHasher` subset matching `rune_core::fx` so `linux_wayland` has zero `rune-core` deps.
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm")), any(feature = "wayland", feature = "wayland-core")))]
mod fx {
    use std::collections::{HashMap, HashSet};
    use std::hash::{BuildHasherDefault, Hasher};

    #[cfg(target_pointer_width = "64")]
    const MULTIPLIER: usize = 0xf135_7aea_2e62_a9c5;
    #[cfg(target_pointer_width = "32")]
    const MULTIPLIER: usize = 0x93d7_65dd;
    #[cfg(target_pointer_width = "64")]
    const ROTATE: u32 = 26;
    #[cfg(target_pointer_width = "32")]
    const ROTATE: u32 = 15;

    pub(super) type FxHashMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;
    pub(super) type FxHashSet<V> = HashSet<V, BuildHasherDefault<FxHasher>>;

    #[derive(Clone, Debug, Default)]
    pub(super) struct FxHasher {
        hash: usize,
    }

    impl FxHasher {
        #[inline]
        fn add_to_hash(&mut self, i: usize) {
            self.hash = self.hash.wrapping_add(i).wrapping_mul(MULTIPLIER);
        }
    }

    impl Hasher for FxHasher {
        #[inline]
        fn write(&mut self, bytes: &[u8]) {
            for &b in bytes {
                self.add_to_hash(usize::from(b));
            }
        }

        #[inline]
        fn write_u8(&mut self, i: u8) {
            self.add_to_hash(usize::from(i));
        }

        #[inline]
        fn write_u16(&mut self, i: u16) {
            self.add_to_hash(usize::from(i));
        }

        #[inline]
        fn write_u32(&mut self, i: u32) {
            self.add_to_hash(i as usize);
        }

        #[inline]
        fn write_u64(&mut self, i: u64) {
            self.add_to_hash(i as usize);
            #[cfg(target_pointer_width = "32")]
            self.add_to_hash((i >> 32) as usize);
        }

        #[inline]
        fn write_usize(&mut self, i: usize) {
            self.add_to_hash(i);
        }

        #[inline]
        fn finish(&self) -> u64 {
            self.hash.rotate_left(ROTATE) as u64
        }
    }
}

#[cfg(all(test, unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm")), any(feature = "wayland", feature = "wayland-core")))]
mod tests;