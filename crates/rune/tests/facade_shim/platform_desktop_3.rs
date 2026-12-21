// Split `platform` facade chunk 3 included by `platform_desktop.rs`.

#[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[doc(hidden)]
#[path = "."]
pub mod wayland {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::wayland::*;
    #[path = "wayland/axis_value120_tests.rs"]
    mod axis_value120_tests;
    #[cfg(all(test, unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[allow(unsafe_code)]
    #[path = "wayland/wire_test_support.rs"]
    pub(crate) mod wire_test_support;
    #[doc(hidden)]
    #[path = "."]
    pub mod activation {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::activation::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use crate::machine::{Attempt, Effects, Seq};
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[path = "wayland/activation_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod appmenu {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::appmenu::*;
        #[cfg(all(test, unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        #[path = "wayland/appmenu_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod backdrop {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::backdrop::*;
        #[path = "wayland/backdrop/tests.rs"]
        mod tests;
        #[path = "wayland/backdrop/material_tests.rs"]
        mod material_tests;
        #[cfg(all(test, unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        #[path = "wayland/backdrop/wire_tests.rs"]
        mod wire_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod drag_source {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::drag_source::*;
        #[path = "wayland/drag_source/machine_tests.rs"]
        mod machine_tests;
        #[path = "wayland/drag_source/icon_tests.rs"]
        mod icon_tests;
        #[path = "wayland/drag_source/file_transfer_tests.rs"]
        mod file_transfer_tests;
        #[cfg(all(test, target_os = "linux"))]
        #[allow(unsafe_code)]
        #[path = "wayland/drag_source/sway_e2e_tests.rs"]
        mod sway_e2e_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod drop {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::drop::*;
        #[path = "wayland/drop/tests.rs"]
        mod tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod app_drag {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::platform::wayland::drop::app_drag::*;
            #[allow(unused_imports)]
            use std::collections::hash_map::{Entry, RandomState};
            #[allow(unused_imports)]
            use std::hash::BuildHasher;
            #[allow(unused_imports)]
            use std::sync::atomic::{AtomicU64, Ordering};
            #[allow(unused_imports)]
            use rune_core::fx::FxHashMap;
            #[allow(unused_imports)]
            use super::machine::{
                DND_ACTION_COPY, DND_ACTION_MOVE, DND_ACTION_NONE, OfferId, SelectedAction, SurfaceId,
                WindowToken,
            };
            #[allow(unused_imports)]
            use rune_el::app_drag::AppDragId;
            #[allow(unused_imports)]
            use crate::machine::Effects;
            #[path = "wayland/drop/app_drag_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod binding {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::platform::wayland::drop::binding::*;
            #[allow(unused_imports)]
            use std::time::Duration;
            #[allow(unused_imports)]
            use crate::machine::{Attempt, Effects, Seq};
            #[allow(unused_imports)]
            use crate::time::Instant;
            #[path = "wayland/drop/binding_tests.rs"]
            mod tests;
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        #[doc(hidden)]
        #[path = "."]
        pub mod wire {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::platform::wayland::drop::wire::*;
            #[allow(unused_imports)]
            use std::cell::RefCell;
            #[allow(unused_imports)]
            use std::os::fd::AsFd;
            #[allow(unused_imports)]
            use std::sync::{Arc, mpsc};
            #[allow(unused_imports)]
            use rune_core::fx::FxHashMap;
            #[allow(unused_imports)]
            use rune_wayland::backend::Backend;
            #[allow(unused_imports)]
            use rune_wayland::globals::{GlobalList, GlobalListContents, registry_queue_init};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_buffer::{self, WlBuffer};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_compositor::{self, WlCompositor};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_data_device::{self, WlDataDevice};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_data_offer::{self, WlDataOffer};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_data_source::{self, WlDataSource};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_registry::{self, WlRegistry};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_seat::{self, WlSeat};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_shm::{self, WlShm};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_shm_pool::{self, WlShmPool};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_surface::{self, WlSurface};
            #[allow(unused_imports)]
            use rune_wayland::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
            #[allow(unused_imports)]
            use rune_wayland::wp::viewporter::client::wp_viewport::WpViewport;
            #[allow(unused_imports)]
            use rune_wayland::wp::viewporter::client::wp_viewporter::WpViewporter;
            #[allow(unused_imports)]
            use std::borrow::Cow;
            #[allow(unused_imports)]
            use super::machine::{
                self, Effect, Event, OfferId, OfferSet, ReadOutcome, ReadPhase,
                SelectedAction, State, SurfaceId, WindowMap, WindowToken,
            };
            #[allow(unused_imports)]
            use crate::platform::wayland::drain_queue;
            #[allow(unused_imports)]
            use crate::platform::wayland::pipe::unix::{ActiveReader, CancelToken, make_pipe};
            #[allow(unused_imports)]
            use super::watch::{
                WakePool, destroy_globals, has_viewporter_global, seat_globals, wayland_ids,
                wayland_surface_id,
            };
            #[allow(unused_imports)]
            use rune_transfer::drag_out::DragOutcome;
            #[allow(unused_imports)]
            use crate::machine::{Attempt, Seq};
            #[allow(unused_imports)]
            use crate::platform::wayland::drag_source::icon::PreparedIcon;
            #[allow(unused_imports)]
            use crate::platform::wayland::drag_source::machine::DragId;
            #[allow(unused_imports)]
            use crate::platform::wayland::drag_source::mime::OfferedMime;
            #[allow(unused_imports)]
            use crate::platform::wayland::drag_source::report_done;
            #[allow(unused_imports)]
            use crate::platform::wayland::serial;
            #[allow(unused_imports)]
            use crate::platform::wayland::drag_source::wire::{Done, DragSourceWire};
            #[allow(unused_imports)]
            use crate::runtime::Waker;
            #[allow(unused_imports)]
            use crate::window::FileStep;
            #[allow(unused_imports)]
            use app_drag::AppDragWire;
            #[allow(unused_imports)]
            use clipboard::{ClipboardWorker, OwnedClipboard};
            #[path = "wayland/drop/wire/wake_tests.rs"]
            mod wake_tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod app_drag {
                #[allow(unused_imports, ambiguous_glob_reexports)]
                pub use rune_host::platform::wayland::drop::wire::app_drag::*;
                #[allow(unused_imports)]
                use rune_core::fx::FxHashMap;
                #[allow(unused_imports)]
                use rune_wayland::backend::ObjectId;
                #[allow(unused_imports)]
                use rune_wayland::protocol::wl_data_device_manager::DndAction;
                #[allow(unused_imports)]
                use rune_wayland::protocol::wl_data_source::{self, WlDataSource};
                #[allow(unused_imports)]
                use rune_wayland::protocol::wl_surface::WlSurface;
                #[allow(unused_imports)]
                use rune_wayland::{Connection, Dispatch, Proxy, QueueHandle};
                #[allow(unused_imports)]
                use super::super::app_drag::{
                    self, AppDragStep, AppDragStepMap, Effect as AdEffect, Event as AdEvent, State as AdState,
                    next_private_mime,
                };
                #[allow(unused_imports)]
                use super::super::machine::{Event, OfferId, OfferInfo, SelectedAction, SurfaceId, WindowToken};
                #[allow(unused_imports)]
                use super::super::watch::{wayland_ids, wayland_surface_id};
                #[allow(unused_imports)]
                use super::{CONTROLLERS, Controller, QueueState};
                #[allow(unused_imports)]
                use rune_el::app_drag::AppDragId;
                #[allow(unused_imports)]
                use crate::platform::wayland::serial;
                #[allow(unsafe_code)]
                #[path = "wayland/drop/wire/app_drag_tests.rs"]
                mod tests;
            }
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod flash {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::flash::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use super::activation::StartFlush;
        #[path = "wayland/flash_tests.rs"]
        mod tests;
    }
    #[cfg(any(test, all(feature = "native-file-dialog", target_os = "linux")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod foreign {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::foreign::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[path = "wayland/foreign_tests.rs"]
        mod tests;
        #[cfg(all(any(test, feature = "native-file-dialog"), target_os = "linux"))]
        #[doc(hidden)]
        #[path = "."]
        pub mod wire {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::platform::wayland::foreign::wire::*;
            #[allow(unused_imports)]
            use std::cell::{Cell, RefCell};
            #[allow(unused_imports)]
            use std::collections::hash_map::Entry;
            #[allow(unused_imports)]
            use std::rc::Rc;
            #[allow(unused_imports)]
            use raw_window_handle::{
                RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle,
            };
            #[allow(unused_imports)]
            use rune_core::fx::FxHashMap;
            #[allow(unused_imports)]
            use rune_wayland::backend::{Backend, ObjectId};
            #[allow(unused_imports)]
            use rune_wayland::globals::{GlobalListContents, registry_queue_init};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_registry::WlRegistry;
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_surface::WlSurface;
            #[allow(unused_imports)]
            use rune_wayland::{Connection, Dispatch, Proxy, QueueHandle};
            #[allow(unused_imports)]
            use rune_wayland::xdg::foreign::zv2::client::zxdg_exported_v2::{self, ZxdgExportedV2};
            #[allow(unused_imports)]
            use rune_wayland::xdg::foreign::zv2::client::zxdg_exporter_v2::ZxdgExporterV2;
            #[allow(unused_imports)]
            use winit::window::Window;
            #[allow(unused_imports)]
            use super::{Effect, Event, State, step};
            #[allow(unused_imports)]
            use crate::platform::wayland::drain_queue;
            #[allow(unused_imports)]
            use crate::platform::wayland::drop::watch::destroy_globals;
            #[allow(unused_imports)]
            use crate::platform::wayland::transient::wire::{
                ForeignQueue, ForeignSlot, noop_wayland_dispatch,
            };
            #[path = "wayland/foreign/wire_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod output {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::output::*;
        #[allow(unused_imports)]
        use rune_core::fx::FxHashMap;
        #[path = "wayland/output_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod pointer {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::pointer::*;
        #[allow(unused_imports)]
        use std::sync::{Mutex, OnceLock};
        #[allow(unused_imports)]
        use rune_core::fx::FxHashMap;
        #[path = "wayland/pointer_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod presentation {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::presentation::*;
        #[path = "wayland/presentation/tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod primary_selection {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::primary_selection::*;
        #[cfg(all(test, target_os = "linux"))]
        #[allow(unsafe_code)]
        #[path = "wayland/primary_selection/sway_e2e_tests.rs"]
        mod sway_e2e_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod machine {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::platform::wayland::primary_selection::machine::*;
            #[allow(unused_imports)]
            use std::collections::VecDeque;
            #[allow(unused_imports)]
            use std::sync::Arc;
            #[allow(unused_imports)]
            use std::time::Duration;
            #[allow(unused_imports)]
            use rune_core::fx::FxHashMap;
            #[allow(unused_imports)]
            use rune_transfer::clipboard::mime;
            #[allow(unused_imports)]
            use crate::machine::{Attempt, Seq};
            #[allow(unused_imports)]
            use crate::platform::wayland::pipe::ReadOutcome;
            #[path = "wayland/primary_selection/machine_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod serial {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::serial::*;
        #[allow(unused_imports)]
        use rune_core::fx::FxHashMap;
        #[allow(unused_imports)]
        use crate::platform::wayland::drop::machine::SurfaceId;
        #[path = "wayland/serial_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod teardown {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::teardown::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unsafe_code)]
        #[path = "wayland/teardown_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod transient {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::transient::*;
        #[allow(unused_imports)]
        use crate::window::spec::{TransientOutcome, is_valid_wayland_handle};
        #[path = "wayland/transient_tests.rs"]
        mod tests;
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        #[doc(hidden)]
        #[path = "."]
        pub mod wire {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::platform::wayland::transient::wire::*;
            #[allow(unused_imports)]
            use std::cell::{Cell, RefCell};
            #[allow(unused_imports)]
            use std::ffi::c_void;
            #[allow(unused_imports)]
            use std::io::ErrorKind;
            #[allow(unused_imports)]
            use std::os::fd::AsRawFd;
            #[allow(unused_imports)]
            use std::ptr::NonNull;
            #[allow(unused_imports)]
            use std::rc::Rc;
            #[allow(unused_imports)]
            use std::sync::Arc;
            #[allow(unused_imports)]
            use std::sync::atomic::{AtomicBool, Ordering};
            #[allow(unused_imports)]
            use std::thread::LocalKey;
            #[allow(unused_imports)]
            use std::time::Duration;
            #[allow(unused_imports)]
            use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
            #[allow(unused_imports)]
            use rune_core::fx::{FxHashMap, FxHashSet};
            #[allow(unused_imports)]
            use rune_wayland::backend::{Backend, ObjectId, WaylandError};
            #[allow(unused_imports)]
            use rune_wayland::globals::{GlobalList, GlobalListContents, registry_queue_init};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_callback::{self, WlCallback};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_registry::WlRegistry;
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_surface::WlSurface;
            #[allow(unused_imports)]
            use rune_wayland::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
            #[allow(unused_imports)]
            use rune_wayland::xdg::dialog::v1::client::xdg_dialog_v1::XdgDialogV1;
            #[allow(unused_imports)]
            use rune_wayland::xdg::dialog::v1::client::xdg_wm_dialog_v1::XdgWmDialogV1;
            #[allow(unused_imports)]
            use rune_wayland::xdg::foreign::zv2::client::zxdg_imported_v2::{self, ZxdgImportedV2};
            #[allow(unused_imports)]
            use rune_wayland::xdg::foreign::zv2::client::zxdg_importer_v2::ZxdgImporterV2;
            #[allow(unused_imports)]
            use rune_wayland::xdg::shell::client::xdg_toplevel::XdgToplevel;
            #[allow(unused_imports)]
            use winit::platform::wayland::WindowExtWayland;
            #[allow(unused_imports)]
            use winit::window::Window;
            #[allow(unused_imports)]
            use super::{SyncResult, classify_foreign_import, validate_foreign_handle};
            #[allow(unused_imports)]
            use crate::platform::wayland::drain_queue;
            #[allow(unused_imports)]
            use crate::platform::wayland::drop::watch::destroy_globals;
            #[allow(unused_imports)]
            use crate::window::spec::{TransientOutcome, TransientParent};
            #[path = "wayland/transient/wire_tests.rs"]
            mod tests;
        }
    }
}
