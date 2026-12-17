//! Retained UI tree, commit/layout/paint/scroll/input/selection runtime, and platform-free
//! accessibility tree builder for Rune, decoupled from OS windowing, GPU setup, and desktop-shell
//! host adapters.

#![deny(unsafe_code)]
#![allow(private_interfaces, private_bounds)]

#[cfg(any(feature = "a11y-tree", test))]
pub mod a11y;
#[cfg(not(any(feature = "a11y-tree", test)))]
#[path = "a11y_stub.rs"]
pub mod a11y;
pub mod runtime;

#[doc(hidden)]
#[allow(unused_imports)]
pub use rune_el::*;

#[doc(hidden)]
#[allow(unused_imports)]
pub use rune_core::cold;
#[doc(hidden)]
#[allow(unused_imports)]
pub use rune_el::input::cursor;
#[doc(hidden)]
#[allow(unused_imports)]
pub use rune_image::pixels;
#[doc(hidden)]
#[allow(unused_imports)]
pub use rune_transfer::drag_out;

#[cfg(feature = "text-edit")]
#[doc(hidden)]
pub use rune_edit as edit;
#[cfg(not(feature = "text-edit"))]
#[doc(hidden)]
pub use rune_el::edit_stub as edit;
#[cfg(not(feature = "spellcheck"))]
#[doc(hidden)]
pub use rune_el::spell_stub as spell;
#[cfg(feature = "spellcheck")]
#[doc(hidden)]
pub use rune_spell as spell;

#[cfg(feature = "media")]
#[doc(hidden)]
pub use rune_media::{NativeSurface, native_surface, recorder, video};
#[cfg(feature = "hot")]
#[doc(hidden)]
pub use runtime::hot;
#[cfg(any(feature = "json", target_arch = "wasm32", test))]
#[doc(hidden)]
pub use runtime::web::hooks::AsRuneJson;

#[doc(hidden)]
#[allow(unused_imports)]
pub mod app_drag {
    pub use rune_el::app_drag::*;

    #[cfg(any(test, feature = "test-helpers"))]
    pub use crate::runtime::hooks::app_drag_global::reset_global_for_test;
    pub use crate::runtime::hooks::app_drag_global::{
        active_info_at, alloc_drag_id, alloc_window_id, global_id, has_pending_ends, is_global_id,
        is_globally_active, peek_global, push_pending_end, take_global, take_global_if_id,
    };
}

#[doc(hidden)]
#[allow(unused_imports)]
pub mod app {
    pub use rune_core::rest_hooks::window_request_order;
    pub use rune_core::runtime_pods::app::DEFAULT_TEST_ID_ATTRIBUTE;
    pub use rune_el::chrome::Chrome;
    pub use rune_el::runtime_pods::app::RuntimeMemory;

    pub use crate::runtime::api::{OnFrameLanded, TurnScope};

    pub mod args {
        pub use rune_el::runtime_pods::app::PreferPrefs;
    }
}

#[doc(hidden)]
#[allow(unused_imports)]
pub mod clipboard {
    pub use rune_el::clipboard::*;
    pub use rune_transfer::clipboard::{Forms, MemoryClipboard, is_plain_text_mime, is_valid_mime};
}

#[doc(hidden)]
#[allow(unused_imports)]
pub mod clock {
    pub use rune_core::clock_conv::{
        NS_PER_SEC, system_time_to_unix_ns, unix_ms_to_unix_ns, unix_ns_to_system_time,
        unix_ns_to_unix_ms,
    };

    pub use crate::runtime::api::OnClockChange;
}

#[doc(hidden)]
#[allow(unused_imports)]
pub mod compose {
    pub use rune_core::offscreen_latch::*;
}

#[doc(hidden)]
#[allow(unused_imports)]
pub mod frame {
    pub mod after_presented {
        pub use rune_el::frame::after_presented::*;
        pub use rune_el::runtime_pods::frame::{AfterPresentedQueue, InlineU64s};
    }
    pub mod capture {
        pub use rune_el::frame::capture::*;
        pub use rune_el::runtime_pods::frame::{CaptureQueue, PendingCapture};
    }
    pub mod clock {
        pub use rune_core::runtime_pods::frame_clock::{MAX_GAP, RESUME_STEP, Step, split};
    }
    pub mod profile {
        pub use rune_core::runtime_pods::frame_profile::{PHASES, Phase, ThreadCpuMark};
    }
    pub mod stage {
        pub use rune_present::timing::encoded::FrameExecPath;
        pub use rune_present::timing::fast_paths::{
            PaintKeepFastPathSnapshot, PaintKeepMissReason, PoseFastPathSnapshot,
        };
        pub use rune_present::timing::stage::{FrameStage, StageGuard, obs_active};
    }
}

#[doc(hidden)]
#[allow(unused_imports)]
pub mod input {
    pub use rune_el::input::*;

    pub mod press_activation {
        pub use rune_core::input_scope::press_activation::*;
        pub use rune_el::runtime_pods::input::WindowFocusActivation;
    }
    pub mod time {
        pub use rune_core::input_scope::time::*;
    }
}

#[doc(hidden)]
#[allow(unused_imports)]
pub mod native_view {
    pub use rune_el::runtime_pods::native_view::{
        FocusDir, FocusInbox, KeyboardOwner, NativeViewFocus, NativeViewId, NativeViewPlacement,
        OccluderScale, PlatformFocusEvent, ResponderCommand,
    };

    pub type NativeViewDraw =
        rune_el::runtime_pods::native_view::NativeViewDraw<crate::runtime::Occluder>;

    pub mod focus {
        pub use rune_el::runtime_pods::native_view::{
            FocusDir, FocusInbox, KeyboardOwner, NativeViewFocus, PlatformFocusEvent,
            ResponderCommand,
        };
    }
}

impl rune_el::runtime_pods::native_view::OccluderScale for crate::runtime::Occluder {
    #[inline]
    fn div_scale(self, scale: f32) -> Self {
        Self {
            rect: self.rect.map(|v| v / scale),
            radii: self.radii.map(|v| v / scale),
            alpha: self.alpha,
            color: self.color,
        }
    }
}

#[doc(hidden)]
#[allow(unused_imports)]
pub mod overlay {
    pub mod options {
        pub use rune_el::runtime_pods::overlay::contains;
    }
    pub mod sizing {
        pub use rune_el::runtime_pods::overlay::{ContentSizing, SizeLimits};
    }
}

#[doc(hidden)]
#[allow(unused_imports)]
pub mod platform {
    pub mod caret_blink {
        pub use rune_core::runtime_pods::caret_blink::*;
    }
    pub mod foreground {
        pub use rune_el::runtime_pods::foreground::*;
    }
    pub mod languages {
        pub use rune_core::languages::normalize;
    }
    pub mod preferences {
        pub use rune_core::system_prefs::{SystemContrast, sanitize_double_click_interval};
    }
    pub mod scroll_bars {
        pub use rune_core::system_prefs::{ScrollBars, SystemScrollBars};
    }
    pub mod text_scale {
        pub use rune_core::runtime_pods::text_scale::*;
    }
}

#[doc(hidden)]
#[allow(unused_imports)]
pub mod present {
    pub use rune_el::present::*;
    pub use rune_present::bridge::{
        CapturedLayer, FallbackPose, OpenRetainedCapture, PresentBridge,
    };
    pub use rune_present::composite::intersect_instance_clip;
    pub use rune_present::content::{MAX_OVERLAY_OCCLUDERS, instances_bytes_eq};
    #[cfg(any(feature = "retained-paint", test, feature = "test-helpers"))]
    pub use rune_present::content::{glyph_pages_mask, hash_retained_content};
}

#[doc(hidden)]
#[allow(unused_imports)]
pub mod render {
    pub use rune_core::{Blend, BlendMode};
    pub use rune_render::*;

    pub type SubtreeCapture = rune_render::SubtreeCapture<crate::text::FontSmoothing>;

    #[cfg(feature = "media")]
    pub type PaintSurfaceDraw = crate::native_surface::SurfaceDraw;

    #[cfg(feature = "media")]
    #[inline]
    pub fn end_layer(
        instances: &mut Vec<rune_render::Instance>,
        surfaces: &mut [PaintSurfaceDraw],
        marks: &mut Vec<u32>,
        start: usize,
        surface_start: usize,
    ) {
        rune_render::instance::end_layer_generic(instances, surfaces, marks, start, surface_start);
    }

    pub mod cpu_boot {
        pub use rune_paint::needs_gpu::NeedsGpu;
    }
}

#[doc(hidden)]
#[allow(unused_imports)]
pub mod share {
    pub use rune_el::runtime_pods::share::{
        Effect, Event, Pending, Reply, Sharing, Shown, State, step,
    };
    pub use rune_el::share::{DoneFn, Request, Share, ShareError, ShareResult};
}

#[doc(hidden)]
#[allow(unused_imports)]
pub mod system_material {
    pub use rune_el::runtime_pods::system_material::{
        MaterialDraw, WAYLAND_BLUR_MIN_OPACITY, WaylandMaterialBlur, clamp_max_native_materials,
        clamp_radius, fallback_fill, fallback_notice,
    };
    pub use rune_el::system_material::*;
}

#[doc(hidden)]
#[allow(unused_imports)]
pub mod text {
    pub use rune_text::*;
}

#[doc(hidden)]
#[allow(unused_imports)]
pub mod titlebar {
    pub use rune_el::runtime_pods::titlebar::caption::{
        BUTTONS_KEY, EDGES_KEY, FRAME_KEY, HEADERBAR_KEY, frame, resize_edges_frame,
        system_bar_height,
    };
    pub use rune_el::runtime_pods::titlebar::{
        Buttons, Caption, CaptionButton, CaptionState, linux,
    };
    pub use rune_el::window::titlebar::{ChromeInsets, Titlebar, TitlebarSet};
}

#[doc(hidden)]
#[allow(unused_imports)]
pub mod window {
    pub use rune_core::runtime_pods::pacing::TIMER_FRAME;
    pub use rune_el::runtime_pods::minimize::{Minimize, MinimizeEffect, MinimizeEvent};
    pub use rune_el::runtime_pods::window::{ResizeEdges, consumed_from, web_key_base_str};
    pub use rune_el::window::*;
}

#[doc(hidden)]
#[allow(unused_imports)]
pub use a11y::{A11yAuditOptions, A11yAuditRule, A11yIssue, AccessibilityLink};
#[doc(hidden)]
#[allow(unused_imports)]
pub use rune_core::growth::StreamEdge;
#[doc(hidden)]
#[allow(unused_imports)]
pub use rune_core::runtime_pods::clock::ClockChangeKind;
#[doc(hidden)]
#[allow(unused_imports)]
pub use rune_el::input::pointer_input::PointerGrab;
#[doc(hidden)]
#[allow(unused_imports)]
pub use rune_el::runtime_pods::app::FocusExit;
#[doc(hidden)]
#[allow(unused_imports)]
pub use rune_el::runtime_pods::foreground::ForegroundRequest;
#[doc(hidden)]
#[allow(unused_imports)]
pub use rune_el::runtime_pods::native_view::NativeViewId;
#[doc(hidden)]
#[allow(unused_imports)]
pub use rune_el::runtime_pods::overlay::ContentSizing;
#[doc(hidden)]
#[allow(unused_imports)]
pub use rune_el::runtime_pods::window::ResizeEdges;
#[doc(hidden)]
#[allow(unused_imports)]
pub use rune_el::window::frame::FrameLanded;
#[doc(hidden)]
#[allow(unused_imports)]
pub use rune_image::ColorGamut;
#[doc(hidden)]
#[allow(unused_imports)]
pub use rune_present::timing::encoded::{FrameCacheCounts, FrameEncoded};
#[doc(hidden)]
#[allow(unused_imports)]
pub use rune_present::timing::fast_paths::{RemountBlockerCounts, RemountFastPathSnapshot};
#[doc(hidden)]
#[allow(unused_imports)]
pub use rune_present::timing::presented::FramePresented;
#[doc(hidden)]
#[allow(unused_imports)]
pub use rune_present::timing::surface_stats::SurfaceStats;
pub use runtime::Runtime;
#[doc(hidden)]
#[allow(unused_imports)]
pub use runtime::{
    LayoutSeed, PanicPhase, PanicReport, SceneSetup, SnapshotFrame, TitlebarAction, runtime_slot,
    with_scene_setup,
};
