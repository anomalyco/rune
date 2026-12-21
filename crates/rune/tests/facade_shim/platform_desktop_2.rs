// Split `platform` facade chunk 2 included by `platform_desktop.rs`.

#[cfg(any(test, target_os = "linux"))]
#[doc(hidden)]
#[path = "."]
pub mod linux_color_scheme {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::linux_color_scheme::*;
    #[cfg(target_os = "linux")]
    #[allow(unused_imports)]
    use std::ffi::CStr;
    #[path = "linux_color_scheme_tests.rs"]
    mod tests;
}
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
#[path = "."]
pub mod memory_pressure {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::memory_pressure::*;
    #[allow(unused_imports)]
    use std::time::Duration;
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[path = "memory_pressure/tests.rs"]
    mod tests;
}
#[cfg(target_os = "macos")]
#[doc(hidden)]
#[path = "."]
pub mod macos {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::macos::*;
    #[doc(hidden)]
    #[path = "."]
    pub mod appearance {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::appearance::*;
        #[allow(unused_imports)]
        use crate::window::{MacSystemDarkCache, resolve_macos_system_dark};
        #[allow(unused_imports)]
        use rune_objc::app_kit::{NSAppearance, NSApplication, NSWindow};
        #[allow(unused_imports)]
        use rune_objc::foundation::{
            NSArray, NSNotification, NSNotificationCenter, NSOperationQueue, NSThread, NSUserDefaults,
        };
        #[allow(unused_imports)]
        use rune_objc::{
            AnyObject, BOOL, Class, Imp, NSString, RcBlock, Retained, Sel, autoreleasepool, class,
            from_objc_bool, lookup_class, msg_send, register_once, sel,
        };
        #[allow(unused_imports)]
        use std::{
            cell::Cell,
            ffi::c_void,
            ptr::NonNull,
            sync::{Arc, Mutex, OnceLock, Weak},
        };
        #[allow(unsafe_code)]
        #[path = "macos/appearance_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod attention {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::attention::*;
        #[allow(unused_imports)]
        use std::cell::Cell;
        #[path = "macos/attention_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod background {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::background::*;
        #[allow(unsafe_code)]
        #[path = "macos/background_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod display_link_recovery {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::display_link_recovery::*;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, Ordering};
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unsafe_code)]
        #[path = "macos/display_link_recovery_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod document {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::document::*;
        #[allow(unused_imports)]
        use std::path::Path;
        #[allow(unused_imports)]
        use rune_objc::app_kit::NSWindow;
        #[allow(unused_imports)]
        use rune_objc::foundation::NSURL;
        #[allow(unused_imports)]
        use rune_objc::{NSString, Retained};
        #[allow(unused_imports)]
        use crate::window::spec::{represented_file_title, represented_path_is_dir};
        #[path = "macos/document_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod dot_cycle {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::dot_cycle::*;
        #[allow(unused_imports)]
        use std::cell::Cell;
        #[allow(unused_imports)]
        use std::ptr;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use rune_motion::NodeId;
        #[allow(unused_imports)]
        use rune_objc::core_graphics::CGColor;
        #[allow(unused_imports)]
        use rune_objc::foundation::{NSArray, NSDictionary, NSNumber, NSThread};
        #[allow(unused_imports)]
        use rune_objc::quartz_core::{
            CACurrentMediaTime, kCAAnimationLinear, kCACornerCurveCircular, kCACornerCurveContinuous,
            kCAFillModeBoth, kCAMediaTimingFunctionLinear,
        };
        #[allow(unused_imports)]
        use rune_objc::{
            AnyObject, BOOL, CGFloat, CGPoint, CGRect, CGSize, Class, NO, NSString, Retained, YES,
            from_objc_bool, lookup_class, msg_send, objc_bool,
        };
        #[allow(unused_imports)]
        use super::background::{self, BackgroundColorSpace};
        #[allow(unused_imports)]
        use crate::MacColorSpace;
        #[allow(unused_imports)]
        use crate::runtime::HostDotCycleDraw;
        #[allow(unused_imports)]
        use crate::window::shell_hooks::PresentFlag;
        #[path = "macos/dot_cycle_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod drop {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::drop::*;
        #[allow(unused_imports)]
        use std::cell::{Cell, RefCell};
        #[allow(unused_imports)]
        use std::collections::hash_map::Entry;
        #[allow(unused_imports)]
        use std::path::Path;
        #[allow(unused_imports)]
        use std::path::PathBuf;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::sync::{Arc, Mutex};
        #[allow(unused_imports)]
        use rune_objc::app_kit::NSPasteboardItem;
        #[allow(unused_imports)]
        use rune_objc::app_kit::{NSPasteboard, NSView};
        #[allow(unused_imports)]
        use rune_objc::foundation::{NSArray, NSDictionary, NSError, NSOperationQueue, NSThread, NSURL};
        #[allow(unused_imports)]
        use rune_objc::{Class, Imp, Sel, class, msg_send_super, register_once, sel};
        #[allow(unused_imports)]
        use rune_objc::{
            AnyObject, NSPoint, NSString, RcBlock, Retained, autoreleasepool, lookup_class, msg_send,
        };
        #[allow(unused_imports)]
        use rune_core::fx::FxHashMap;
        #[allow(unused_imports)]
        use winit::platform::macos::{MacosDragDestination, WindowExtMacOS};
        #[allow(unused_imports)]
        use crate::window::FileStep;
        #[allow(unused_imports)]
        use staging::{
            FILE_URL, PLAIN_TEXT, PROMISED_NAME, PROMISED_TYPE, StagedImage, UTF8_TEXT, extension,
            free_name, is_ephemeral_drop_path, url_stem, write_staged_image_with,
        };
        #[allow(unused_imports)]
        use staging::{
            Item, PendingDrop, StagedEntry, drop_dir, drop_step, expected_promise_files, has_text_item,
            items, materialize_entries, plain_file_paths, registered_types, spawn_image_drop_with,
            stage_file_item, stage_image, stage_promise_fallback, text_from_pasteboard,
        };
        #[path = "macos/drop_tests.rs"]
        mod tests;
        #[path = "macos/drop_inline_tests.rs"]
        mod promise_receiver_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod edr {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::edr::*;
        #[allow(unused_imports)]
        use std::ptr::NonNull;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, Ordering};
        #[allow(unused_imports)]
        use rune_objc::app_kit::{
            NSApplicationDidChangeScreenParametersNotification, NSScreen,
            NSWindowDidChangeScreenNotification,
        };
        #[allow(unused_imports)]
        use rune_objc::foundation::{NSNotification, NSNotificationCenter, NSThread};
        #[allow(unused_imports)]
        use rune_objc::{AnyObject, NSString, RcBlock, Retained, autoreleasepool};
        #[allow(unused_imports)]
        use crate::EdrHeadroom;
        #[allow(unused_imports)]
        use crate::runtime::Waker;
        #[path = "macos/edr_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod geometry {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::geometry::*;
        #[allow(unused_imports)]
        use crate::{DisplayTarget, OverlayOptions};
        #[allow(unused_imports)]
        use rune_objc::app_kit::{NSDisplayGamut, NSEvent, NSScreen, NSView, NSWindow};
        #[allow(unused_imports)]
        use rune_objc::foundation::NSThread;
        #[allow(unused_imports)]
        use rune_objc::{AnyObject, NSPoint, NSRect, NSSize, NSString, Retained, autoreleasepool, msg_send};
        #[path = "macos/geometry_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod haptics {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::haptics::*;
        #[allow(unused_imports)]
        use rune_objc::app_kit::{
            NSHapticFeedbackManager, NSHapticFeedbackPattern, NSHapticFeedbackPerformanceTime,
        };
        #[allow(unused_imports)]
        use crate::{Haptic, HapticOutcome, ImpactStrength};
        #[path = "macos/haptics_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod hold {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::hold::*;
        #[allow(unused_imports)]
        use std::{collections::VecDeque, time::{Duration, Instant}};
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[path = "macos/hold_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod launch {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::launch::*;
        #[allow(unused_imports)]
        use std::ffi::c_void;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
        #[allow(unused_imports)]
        use std::sync::{Mutex, OnceLock, mpsc};
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use super::launch_policy::{
            LaunchActivity, LaunchRoleEffect, LaunchRoleEvent, LaunchRoleState, perf_probe_enabled,
            step_launch_role,
        };
        #[path = "macos/launch_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod launch_policy {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::launch_policy::*;
        #[allow(unused_imports)]
        use std::path::{Path, PathBuf};
        #[path = "macos/launch_policy_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod lookup {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::lookup::*;
        #[allow(unused_imports)]
        use std::cell::Cell;
        #[allow(unused_imports)]
        use rune_objc::app_kit::{NSFont, NSFontAttributeName, NSView};
        #[allow(unused_imports)]
        use rune_objc::foundation::{NSAttributedString, NSDictionary, NSThread};
        #[allow(unused_imports)]
        use rune_objc::{NSPoint, NSString, Retained, autoreleasepool, msg_send};
        #[path = "macos/lookup_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod pointer {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::pointer::*;
        #[allow(unused_imports)]
        use std::{cell::{Cell, RefCell}, ptr::NonNull, time::{Duration, Instant}};
        #[allow(unused_imports)]
        use rune_objc::app_kit::{NSEvent, NSEventMask, NSEventType, NSPanel, NSWindow};
        #[allow(unused_imports)]
        use rune_objc::foundation::NSThread;
        #[allow(unused_imports)]
        use rune_objc::{AnyObject, BOOL, NSPoint, RcBlock, Retained, autoreleasepool, from_objc_bool, msg_send};
        #[allow(unused_imports)]
        use crate::input::pointer_observer::FollowMode;
        #[allow(unused_imports)]
        use crate::{OverlayInput, OverlaySupport};
        #[allow(unused_imports)]
        use super::{Panel, cursor::set_ns_cursor, geometry::{contains_pointer, follow_rect_in_appkit_screen, overlay_rect_on_sized_with, resolve_follow_screen_id, rune_screen_id, rune_screens}, hold::{self, Effect, Event, Hold, Point}};
        #[path = "macos/pointer_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod presence {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::presence::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use crate::machine::{Attempt, Effects, Seq};
        #[path = "macos/presence_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod restorable_state {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::restorable_state::*;
        #[allow(unused_imports)]
        use std::sync::OnceLock;
        #[allow(unused_imports)]
        use rune_objc::app_kit::{NSWindow, NSWindowCollectionBehavior, NSWindowLevel};
        #[allow(unused_imports)]
        use rune_objc::foundation::{
            NSCoder, NSData, NSKeyedArchiver, NSKeyedUnarchiver, NSThread,
        };
        #[allow(unused_imports)]
        use rune_objc::runtime::{objc_getProtocol, object_getClass};
        #[allow(unused_imports)]
        use rune_objc::{
            AnyObject, BOOL, CGFloat, Class, Imp, NSRect, NSSize, NSString, Retained, Sel,
            autoreleasepool, class, from_objc_bool, msg_send, register_once, sel,
        };
        #[allow(unsafe_code)]
        #[path = "macos/restorable_state_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod services {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::services::*;
        #[allow(unused_imports)]
        use std::ffi::CString;
        #[allow(unused_imports)]
        use std::path::PathBuf;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, Ordering};
        #[allow(unused_imports)]
        use std::sync::{Arc, Mutex, OnceLock};
        #[allow(unused_imports)]
        use rune_objc::app_kit::{
            NSApplication, NSPasteboard, NSPasteboardItem, NSPasteboardTypeFileURL, NSPasteboardTypePNG,
            NSPasteboardTypeString, NSPasteboardTypeTIFF, NSPasteboardTypeURL,
        };
        #[allow(unused_imports)]
        use rune_objc::foundation::NSThread;
        #[allow(unused_imports)]
        use rune_objc::runtime::class_addMethod;
        #[allow(unused_imports)]
        use rune_objc::{
            AnyObject, BOOL, Imp, NSString, Sel, autoreleasepool, class, from_objc_bool, msg_send,
            register_sel,
        };
        #[allow(unused_imports)]
        use rune_core::fx::FxHashSet;
        #[allow(unused_imports)]
        use crate::app::service::{ServiceInput, ServiceRequest, is_valid_service_message};
        #[allow(unused_imports)]
        use crate::sync::lock_unpoisoned;
        #[allow(unused_imports)]
        use provider_class::ServicesProvider;
        #[allow(unsafe_code)]
        #[path = "macos/services_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod surface {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::surface::*;
        #[allow(unused_imports)]
        use std::mem;
        #[allow(unused_imports)]
        use std::ptr;
        #[allow(unused_imports)]
        use std::sync::OnceLock;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, Ordering};
        #[allow(unused_imports)]
        use rune_objc::app_kit::{NSColorSpace, NSWindow};
        #[allow(unused_imports)]
        use rune_objc::core_graphics::{CGColorSpace, CGColorSpaceRef};
        #[allow(unused_imports)]
        use rune_objc::foundation::NSDictionary;
        #[allow(unused_imports)]
        use rune_objc::metal::{copy_all_devices, create_system_default_device};
        #[allow(unused_imports)]
        use rune_objc::quartz_core::{
            kCAGravityBottom, kCAGravityBottomLeft, kCAGravityBottomRight, kCAGravityCenter,
            kCAGravityLeft, kCAGravityRight, kCAGravityTop, kCAGravityTopLeft, kCAGravityTopRight,
        };
        #[allow(unused_imports)]
        use rune_objc::{
            AnyObject, BOOL, CGSize, Class, Imp, NSString, Retained, Sel, YES, from_objc_bool,
            lookup_class, msg_send, objc_bool, register_once, sel,
        };
        #[path = "macos/surface_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod tabbing {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::tabbing::*;
        #[allow(unused_imports)]
        use rune_objc::app_kit::{
            NSWindow, NSWindowOrderingMode, NSWindowStyleMask, NSWindowTabbingMode,
        };
        #[allow(unused_imports)]
        use rune_objc::foundation::NSThread;
        #[allow(unused_imports)]
        use rune_objc::{
            AnyObject, BOOL, NSString, Retained, autoreleasepool, class, from_objc_bool, msg_send,
        };
        #[allow(unused_imports)]
        use crate::MacTabbingMode;
        #[allow(unused_imports)]
        use crate::window::spec::{TabbingEligibility, can_add_tabbed_window};
        #[path = "macos/tabbing_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod text_scale {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::text_scale::*;
        #[allow(unused_imports)]
        use std::cell::Cell;
        #[allow(unused_imports)]
        use std::sync::{
            Arc, Mutex, Weak,
            atomic::{AtomicU32, Ordering},
        };
        #[allow(unused_imports)]
        use std::ptr::NonNull;
        #[allow(unused_imports)]
        use rune_objc::app_kit::{NSFont, NSFontTextStyleBody, NSWorkspace};
        #[allow(unused_imports)]
        use rune_objc::foundation::{
            NSDictionary, NSNotification, NSNotificationCenter, NSOperationQueue, NSThread,
        };
        #[allow(unused_imports)]
        use rune_objc::{AnyObject, NSString, RcBlock, Retained, autoreleasepool, lookup_class};
        #[allow(unused_imports)]
        use winit::window::Window;
        #[allow(unused_imports)]
        use crate::platform::text_scale::{DEFAULT, resolve_macos_scale};
        #[allow(unsafe_code)]
        #[path = "macos/text_scale_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod traffic_lights {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::traffic_lights::*;
        #[allow(unused_imports)]
        use std::cell::{Cell, RefCell};
        #[allow(unused_imports)]
        use std::ffi::{c_char, c_void};
        #[allow(unused_imports)]
        use std::sync::{Arc, Mutex};
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicUsize, Ordering};
        #[allow(unused_imports)]
        use rune_objc::app_kit::{NSView, NSWindow, NSWindowButton, NSWindowStyleMask};
        #[allow(unused_imports)]
        use rune_objc::runtime::{class_addMethod, class_getName, class_getSuperclass, object_getClass};
        #[allow(unused_imports)]
        use rune_objc::{AnyObject, BOOL, Class, Imp, NSPoint, RcBlock, Retained, Sel, from_objc_bool, msg_send_super, sel};
        #[allow(unused_imports)]
        use rune_core::fx::{FxHashMap, FxHashSet};
        #[allow(unused_imports)]
        use winit::window::Window;
        #[allow(unused_imports)]
        use super::geometry::rune_ns_window;
        #[path = "macos/traffic_lights_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod window_shape {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::window_shape::*;
        #[allow(unused_imports)]
        use crate::frame::present_time::metal::{wake_main, Log};
        #[allow(unused_imports)]
        use rune_objc::app_kit::NSWindow;
        #[allow(unused_imports)]
        use rune_objc::quartz_core::{kCACornerCurveCircular, kCACornerCurveContinuous};
        #[allow(unused_imports)]
        use rune_objc::{BOOL, Retained, from_objc_bool, msg_send};
        #[allow(unused_imports)]
        use std::cell::Cell;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[path = "macos/window_shape_tests.rs"]
        mod tests;
    }
}
#[cfg(all(test, not(target_os = "macos")))]
#[doc(hidden)]
#[path = "."]
pub mod macos_attention {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::macos_attention::*;
    #[allow(unused_imports)]
    use std::cell::Cell;
    #[path = "macos/attention_tests.rs"]
    mod tests;
}
#[cfg(all(test, not(target_os = "macos")))]
#[doc(hidden)]
#[path = "."]
pub mod macos_background {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::macos_background::*;
    #[allow(unsafe_code)]
    #[path = "macos/background_tests.rs"]
    mod tests;
}
#[cfg(all(test, not(target_os = "macos")))]
#[doc(hidden)]
#[path = "."]
pub mod macos_display_link_recovery {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::macos_display_link_recovery::*;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, Ordering};
    #[allow(unused_imports)]
    use std::time::Duration;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[allow(unsafe_code)]
    #[path = "macos/display_link_recovery_tests.rs"]
    mod tests;
}
#[cfg(all(test, not(target_os = "macos")))]
#[doc(hidden)]
#[path = "."]
pub mod macos_launch_policy {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::macos_launch_policy::*;
    #[allow(unused_imports)]
    use std::path::{Path, PathBuf};
    #[path = "macos/launch_policy_tests.rs"]
    mod tests;
}
#[cfg(any(test, all(target_os = "linux", feature = "dbus")))]
#[doc(hidden)]
#[path = "."]
pub mod portal {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::portal::*;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicU64, Ordering};
    #[path = "portal_tests.rs"]
    mod tests;
}
#[cfg(any(test, all(target_os = "linux", feature = "dbus")))]
#[doc(hidden)]
#[path = "."]
pub mod portal_appearance {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::portal_appearance::*;
    #[allow(unused_imports)]
    use std::sync::{OnceLock, atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering}};
    #[allow(unused_imports)]
    use crate::platform::preferences::{DEFAULT_DOUBLE_CLICK_MS, clamp_double_click_ms};
    #[allow(unused_imports)]
    use crate::platform::text_scale::{DEFAULT as DEFAULT_TEXT_SCALE, from_f64 as text_scale_from_f64};
    #[path = "portal_appearance_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "."]
pub mod preferences {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::preferences::*;
    #[allow(unused_imports)]
    use linux_fallback::{parse_kdeglobals_double_click_ms, parse_kdeglobals_reduced_motion, resolve_double_click_fallback};
    #[cfg(any(test, all(target_os = "linux", not(feature = "dbus"))))]
    #[allow(unused_imports)]
    use cached_pref::{CachedDoubleClick, CachedReducedMotion};
    #[path = "preferences_tests.rs"]
    mod tests;
}
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
#[path = "."]
pub mod ready_signal {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::ready_signal::*;
    #[allow(unused_imports)]
    use std::ffi::OsStr;
    #[allow(unused_imports)]
    use std::path::{Path, PathBuf};
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, Ordering};
    #[allow(unused_imports)]
    use std::sync::{Mutex, OnceLock};
    #[allow(unused_imports)]
    use std::time::Instant;
    #[allow(unused_imports)]
    use rune_core::handoff::ReadyReceipt;
    #[path = "ready_signal_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "."]
pub mod scroll_bars {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::scroll_bars::*;
    #[path = "scroll_bars_tests.rs"]
    mod tests;
    #[path = "scroll_bars/generation_tests.rs"]
    mod generation_tests;
}
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)]
#[path = "."]
pub mod session_lock {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::session_lock::*;
    #[allow(unused_imports)]
    use std::collections::VecDeque;
    #[allow(unused_imports)]
    use std::io::ErrorKind;
    #[allow(unused_imports)]
    use std::os::fd::AsRawFd;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, Ordering};
    #[allow(unused_imports)]
    use std::sync::{Arc, Mutex};
    #[allow(unused_imports)]
    use std::time::Duration;
    #[allow(unused_imports)]
    use rune_wayland::backend::WaylandError;
    #[allow(unused_imports)]
    use rune_wayland::protocol::wl_callback::{self, WlCallback};
    #[allow(unused_imports)]
    use rune_wayland::protocol::wl_surface::WlSurface;
    #[allow(unused_imports)]
    use rune_wayland::{Connection, Dispatch, DispatchError, EventQueue, Proxy, QueueHandle};
    #[allow(unused_imports)]
    use rune_wayland::ext::session_lock::v1::client::ext_session_lock_v1::{
        self, ExtSessionLockV1,
    };
    #[allow(unused_imports)]
    use rune_wayland::ext::session_lock::v1::client::ext_session_lock_surface_v1::ExtSessionLockSurfaceV1;
    #[allow(unused_imports)]
    use winit::raw_window_handle::WaylandDisplayHandle;
    #[allow(unused_imports)]
    use super::layer_shell::{self, SharedGlobals};
    #[allow(unused_imports)]
    use super::layer_shell_machine::connection;
    #[allow(unused_imports)]
    use super::session_lock_machine::{self, Effect, Event, State, SurfaceReject};
    #[allow(unused_imports)]
    use crate::app::shell_hooks::SessionLockEvent;
    #[path = "session_lock_tests.rs"]
    pub(crate) mod tests;
}
#[doc(hidden)]
#[path = "."]
pub mod session_lock_machine {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::session_lock_machine::*;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[path = "session_lock_machine_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "."]
pub mod text_scale {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::text_scale::*;
    #[path = "text_scale_tests.rs"]
    mod tests;
}
