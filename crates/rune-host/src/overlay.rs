//! Overlays: surfaces beside the app's window (a recording HUD, meeting capsules). Each has
//! its own state type and `Runtime`, is fed from any thread through an `OverlayHandle`, and is
//! drawn transparent above other apps. Bare specs preserve edge placement on the primary
//! display and never request keyboard focus. `OverlaySpec::options` adds display targeting,
//! full-display/rect placement, regional input and explicit nonactivating keyboard policy.
//!
//! - Wayland: layer-shell (`layer_shell.rs`) with output-local input regions and a private
//!   seat queue. Hidden means destroyed. No global pointer observation or capture exclusion.
//!   Without layer-shell (GNOME), an overlay that takes no input shows on XWayland instead
//!   (`x11/xwayland.rs`): an override-redirect ARGB window with an empty input shape. One that
//!   takes the pointer does too when its host opts in (`OverlayOptions::xwayland_input`).
//!   Failing both, it falls back to an undecorated transparent toplevel (`toplevel.rs`) that
//!   reports degraded placement, stacking and click-through in its capabilities.
//! - X11: an override-redirect notification window, with an empty input shape unless
//!   interactive. A `KeyPolicy::OnDemand` one sets the input focus itself on `request_keys` and
//!   on a click.
//! - macOS: winit's view moved into a non-activating `NSPanel` at status level on every space,
//!   observing pointer movement even through transparent regions, ordered front without key
//!   focus unless explicitly requested. Its window number is available for capture filters.
//! - Windows: a topmost tool window with `WS_EX_NOACTIVATE` (plus `WS_EX_TRANSPARENT` and
//!   `WS_EX_LAYERED` unless interactive), shown with `SW_SHOWNOACTIVATE`. A `KeyPolicy::OnDemand`
//!   one is made without `WS_EX_NOACTIVATE`, so a click or `request_keys` activates it.
//! - With `release_gpu_when_hidden`, hidden means destroyed on Windows and macOS too.

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use std::cell::RefCell;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use std::rc::Rc;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use std::sync::Weak;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use winit::dpi::LogicalSize;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use winit::event::{StartCause, WindowEvent};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use winit::event_loop::ActiveEventLoop;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use winit::window::{Window, WindowId, WindowLevel};

#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
use crate::el::El;
use crate::el::{Align, Tx};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::frame::clock::FrameClock;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::render::{Gpu, Renderer};
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
use crate::runtime::Cx;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::runtime::RuntimeCore;
use crate::runtime::Waker;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::time::Instant;
#[cfg(target_os = "windows")]
use crate::window::slot::{Slot, SlotWake, Take};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::window::{AnyHost, WakeEvent};
use crate::{DisplayTarget, OverlayInput, OverlayPlacement, OverlaySupport};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::{KeyPolicy, OverlayOptions};

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/after_hidden.rs"]
#[doc(hidden)] pub mod after_hidden;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/after_presented.rs"]
#[doc(hidden)] pub mod after_presented;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/any_host.rs"]
mod any_host;
#[cfg(all(any(test, feature = "test-hooks"), not(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))))]
#[doc(hidden)] pub use any_host::a11y::OverlayA11yEvent;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/app.rs"]
#[doc(hidden)] pub mod app;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/backdrop.rs"]
#[doc(hidden)] pub mod backdrop;
#[path = "overlay/committed.rs"]
#[doc(hidden)] pub mod committed;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/cpu.rs"]
#[doc(hidden)] pub mod cpu;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/draw/mod.rs"]
#[doc(hidden)] pub mod draw;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/file_dialog.rs"]
#[doc(hidden)] pub mod file_dialog;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/frame.rs"]
#[doc(hidden)] pub mod frame;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/geometry.rs"]
#[doc(hidden)] pub mod geometry;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/gpu_loss.rs"]
#[doc(hidden)] pub mod gpu_loss;
#[doc(hidden)] pub mod handle;
#[cfg(all(
    not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")),
    any(
        feature = "tooling",
        feature = "devtools",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    )
))]
#[cfg_attr(
    not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")),
    allow(dead_code, unused_imports)
)]
#[path = "overlay/headless.rs"]
#[doc(hidden)] pub mod headless;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/init.rs"]
#[doc(hidden)] pub mod init;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/input/mod.rs"]
#[doc(hidden)] pub mod input;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod keys;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/layer_configure.rs"]
#[doc(hidden)] pub mod layer_configure;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/lifetime.rs"]
#[doc(hidden)] pub mod lifetime;
#[doc(hidden)] pub mod options;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/placement.rs"]
#[doc(hidden)] pub mod placement;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/pointer_inject.rs"]
#[doc(hidden)] pub mod pointer_inject;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod presence;
#[doc(hidden)] pub mod requests;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod runtime_hooks;
#[doc(hidden)] pub mod sizing;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/surface.rs"]
#[doc(hidden)] pub mod surface;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/toplevel.rs"]
#[doc(hidden)] pub mod toplevel;
#[doc(hidden)] pub mod wayland_layer;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/xwayland.rs"]
#[doc(hidden)] pub mod xwayland;

#[cfg(any(test, feature = "test-hooks"))]
use crate::app::AppSpec;
#[cfg(any(test, feature = "test-hooks"))]
use crate::compose::{Compositor, Frame};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::window::retire::Retire;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use app::OverlayApp;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use app::{
    AppOverlayDefaults, OverlayBuilder, OverlayDefaults, OverlayHost, make_pending_overlay,
};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use frame::{OverlayRenderArgs, idle_after, render_frame};
pub use committed::CommittedOutcome;
pub use handle::OverlayHandle;
#[allow(unused_imports)]
#[doc(hidden)] pub use handle::{Shared, SharedCore};
pub use options::OverlaySpec;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use placement::{monitor, position};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use placement::monitor_at;
#[cfg(not(any(target_os = "macos", target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use placement::pointer_in_work_area;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use presence::{Presence, Release};
#[cfg_attr(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android", test, feature = "test-hooks")), allow(unused_imports))]
#[doc(hidden)] pub use requests::{AfterPresented, KeyRequest, Requests, Visibility};

/// The screen edge an overlay sits on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScreenEdge {
    #[default]
    Top,
    Bottom,
    Left,
    Right,
}

/// Whether the platform could show the overlay, known after its first `show`.
///
/// Use [`OverlaySpec::on_availability`](crate::OverlaySpec::on_availability) to react
/// to transitions without polling [`OverlayHandle::availability`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Availability {
    Unknown,
    Available,
    /// Wayland without layer-shell, a Wayland compositor close or display connection failure, or a
    /// window, surface or show failure (`OverlayHandle::failure`).
    Unavailable,
}

/// Where an overlay sits and how big it is, in points.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct Placement {
    pub size: (f32, f32),
    pub edge: ScreenEdge,
    pub margin: f32,
    pub align: Align,
    pub inset: f32,
}

/// An overlay before the event loop runs: the shell gives it a wake-up and the GPU pool.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub trait PendingOverlay: AnyHost {
    fn set_app_wake_gate(&mut self, gate: crate::window::WakeGate);
    fn set_virtual_file_dialogs(&mut self, enabled: bool);
    #[cfg(target_os = "windows")]
    fn set_slot_wake_ticketed(&mut self, wake: SlotWake);
    fn connect(
        &mut self,
        wake: Waker,
        frame_wake: Waker,
        slot_wake: Waker,
        gpu: Rc<RefCell<Weak<Gpu>>>,
    );
    fn inherit_font_smoothing(&mut self, mode: crate::FontSmoothing);
    fn inherit_wheel_glide(&mut self, on: bool);
    fn inherit_wheel_curve(&mut self, curve: crate::WheelCurve);
    fn inherit_wheel_line(&mut self, points: Option<f32>);
    fn inherit_trackpad_scroll_multiplier(&mut self, multiplier: f32);
    fn inherit_trackpad_momentum(&mut self, on: bool);
    fn inherit_in_window_popup_menus(&mut self, enabled: bool);
    fn set_prewarm_effects(&mut self, effects: crate::PrewarmEffects);
    fn inherit_prewarm_shaders(&mut self, specs: &[crate::ShaderSpec]);
    fn set_gpu_loss_latch(&mut self, latch: Option<Arc<crate::render::loss_latch::GpuLossLatch>>);
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    fn opens_at_launch(&self) -> bool;
    #[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")), allow(dead_code))]
    fn into_overlay_host(self: Box<Self>) -> OverlayHost;
    #[cfg(any(test, feature = "test-hooks"))]
    fn font_smoothing(&self) -> crate::FontSmoothing;
    #[cfg(any(test, feature = "test-hooks"))]
    fn wheel_glide(&self) -> bool;
    #[cfg(any(test, feature = "test-hooks"))]
    fn wheel_curve(&self) -> crate::WheelCurve;
    #[cfg(any(test, feature = "test-hooks"))]
    fn wheel_line(&self) -> Option<f32>;
    #[cfg(any(test, feature = "test-hooks"))]
    fn trackpad_scroll_multiplier(&self) -> f32;
    #[cfg(any(test, feature = "test-hooks"))]
    fn trackpad_momentum(&self) -> bool;
    #[cfg(any(test, feature = "test-hooks"))]
    fn in_window_popup_menus(&self) -> bool;
    #[cfg(any(test, feature = "test-hooks"))]
    fn prewarm_shaders(&self) -> &[crate::ShaderSpec];
    #[cfg(any(test, feature = "test-hooks"))]
    fn gpu_loss_latch(&self) -> Option<Arc<crate::render::loss_latch::GpuLossLatch>>;
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl OverlayHost {
    /// This overlay's key (`OverlaySpec::name`).
    #[inline]
    #[cfg_attr(
        not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn name(&self) -> &'static str {
        self.core.name
    }

    /// Permanently rejects an unstarted headless overlay (for example on a duplicate key).
    #[cfg_attr(
        not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn reject_headless(mut self, reason: String) {
        *crate::sync::lock_unpoisoned(&self.core.shared.failure) = Some(reason);
        self.core.set_availability(Availability::Unavailable);
        self.core.closed = true;
        self.core.close_tokens();
        self.core.drop_injected_pointers();
        self.app.close_updates();
        self.app.close_after_hidden();
        let _closed = self.app.close_after_presented();
        self.core.close_after_committed(&mut *self.app);
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub enum Backing {
    Window(Arc<Window>),
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    Layer(Box<crate::platform::layer_shell::LayerSurface>),
    /// Wayland without layer-shell: an X11 window on XWayland, for overlays that take no input
    /// or whose host opted in to pointer input there. Without that either, a Wayland toplevel
    /// (`Window`, `toplevel.rs`).
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    Xwayland(Box<crate::platform::x11::xwayland::XwaylandSurface>),
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl Backing {
    #[doc(hidden)] pub fn window(&self) -> Option<&Arc<Window>> {
        match self {
            Backing::Window(w) => Some(w),
            #[cfg(all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            ))]
            Backing::Layer(_) => None,
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            Backing::Xwayland(_) => None,
        }
    }
}

/// A shown overlay. The wgpu surface drops before what it draws into.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub struct Live {
    /// The OS accessibility adapter for this surface.
    #[doc(hidden)] pub a11y: Option<crate::a11y_host::Adapter>,
    /// Per-surface Wayland behind-window blur controller; drops strictly before `backing`.
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    #[doc(hidden)] pub wayland_backdrop: Option<crate::platform::wayland::backdrop::SurfaceBlur>,
    /// Per-surface Wayland `wp_presentation` feedback handle, probed lazily only when
    /// `after_presented` is used; drops strictly before `backing`.
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    #[doc(hidden)] pub wayland_present: Option<crate::platform::wayland::presentation::SurfacePresentation>,
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    #[doc(hidden)] pub wayland_present_probed: bool,
    /// Hosted `El::native_view` Wayland subsurfaces above the overlay's surface; drops strictly
    /// before `backing`.
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    #[doc(hidden)] pub native_views: crate::window::shell_hooks::LinuxNativeViews,
    /// Presents plain frames off the event loop's thread; joined before the surface drops.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub present: Option<crate::frame::present_worker::PresentWorker>,
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub pacing: Option<crate::platform::display_link::DisplayLink>,
    /// `El::system_material` views behind the Metal layer.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub materials: crate::window::shell_hooks::MacosMaterials,
    /// Hosted `El::native_view` containers above the Metal layer.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub native_views: crate::window::shell_hooks::MacosNativeViews,
    /// Fn presses, which winit doesn't send, while the overlay wants modifier keys.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn_key: Option<crate::input::fn_key::FnKey>,
    /// Hardware media keys (`NSEventTypeSystemDefined`), while the overlay opts into `media_keys`.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub media_keys: Option<crate::input::media_keys::MediaKeys>,
    /// Whether the layer's `drawableSize` was shrunk to `1×1` while hidden.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub hidden_drawable: crate::window::HiddenDrawable,
    #[cfg(target_os = "macos")]
    pub(crate) hidden_drawable_drain: crate::window::surface::hidden_drawable::HiddenDrawableDrain,
    /// Opt-in Windows 11 `El::system_material` visuals behind the swap chain.
    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    #[doc(hidden)] pub materials: crate::window::shell_hooks::WindowsMaterials,
    /// Hosted `El::native_view` child `HWND` containers above the overlay's surface.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub native_views: crate::window::shell_hooks::WindowsNativeViews,
    /// Opt-in Win11 `DCompositionWaitForCompositorClock` pacer; drops before `surface`.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub compositor_pace: crate::window::CompositorPace,
    /// Whether the swap chain can take the next frame, and the wait when it can't
    /// (`window::slot`). Before the surface so an outstanding wait goes first.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub slot: Slot,
    /// Paces sub-frame `poll` wakes onto the display's refresh grid (`window::poll_pace`).
    #[cfg(any(
        target_os = "windows",
        all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        )
    ))]
    #[doc(hidden)] pub poll_pace: crate::window::poll_pace::PollPace,
    #[doc(hidden)] pub alpha: Option<crate::render::surface_alpha::AlphaSurface>,
    #[doc(hidden)] pub surface: rune_gpu::Surface<'static>,
    #[doc(hidden)] pub config: rune_gpu::SurfaceConfiguration,
    /// Rune-owned DirectComposition visual hosting the overlay's DX12 swap chain when
    /// `windows-system-material` is enabled. Declared after `surface` and before `backing` so the
    /// swap chain drops before the visual detaches and the HWND destroys.
    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    #[doc(hidden)] pub handover: Option<crate::platform::win32::dcomp_handover::Handover>,
    #[doc(hidden)] pub damage: crate::window::damage::Damage,
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    #[doc(hidden)] pub present_damage: Option<crate::window::damage::PresentDamage>,
    #[doc(hidden)] pub presented_once: bool,
    #[doc(hidden)] pub backing: Backing,
    #[doc(hidden)] pub scale: f32,
}

/// All non-generic state of an overlay host, compiled once.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub struct OverlayCore {
    #[doc(hidden)] pub on_created: Option<Box<dyn FnMut(crate::OverlayCreated)>>,
    #[doc(hidden)] pub pending_input: Option<OverlayInput>,
    #[doc(hidden)] pub presence: Presence,
    #[doc(hidden)] pub animate_reveal: bool, // `OverlaySpec::animate_reveal`
    #[doc(hidden)] pub options: OverlayOptions,
    #[doc(hidden)] pub pointer_edge: crate::PointerEdgePolicy,
    /// Last `(origin, size)` delivered to `OverlaySpec::on_placement`.
    #[doc(hidden)] pub last_reported_placement: Option<((f32, f32), (f32, f32))>,
    #[doc(hidden)] pub canvas_size: (f32, f32),
    #[doc(hidden)] pub name: &'static str,
    #[doc(hidden)] pub at: Placement,
    /// Where `place_window` last put the window, to carry the pointer across a move.
    #[doc(hidden)] pub origin: Option<winit::dpi::PhysicalPosition<i32>>,
    #[doc(hidden)] pub interactive: bool,
    /// `OverlaySpec::macos_level` or the last `set_macos_level`.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[doc(hidden)] pub macos_level: Option<isize>,
    /// `OverlaySpec::macos_color_space`.
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub macos_color_space: crate::MacColorSpace,
    /// `OverlaySpec::window_backdrop` or the last `set_window_backdrop`.
    #[doc(hidden)] pub window_backdrop: crate::WindowBackdrop,
    /// Cached Windows DWM backdrop state for the overlay's live `HWND`.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub backdrop_tracker: crate::platform::win32::backdrop::BackdropTracker,
    #[doc(hidden)] pub shared: Arc<SharedCore>,
    #[doc(hidden)] pub clipboard: runtime_hooks::shell_presenters::ClipboardSlot,
    #[doc(hidden)] pub frame_capture: crate::frame::capture::CaptureClient,
    #[doc(hidden)] pub subtree_readbacks: crate::render::subtree_readback::SubtreeReadbackQueue,
    #[doc(hidden)] pub popup: runtime_hooks::shell_presenters::PopupMenuSlot,
    #[doc(hidden)] pub file_dialog: runtime_hooks::shell_presenters::FileDialogSlot,
    /// `OverlaySpec::suspend_during_file_dialog` or the last `set_suspend_during_file_dialog`.
    #[doc(hidden)] pub suspend_during_file_dialog: bool,
    /// Whether this overlay is currently temporarily hidden while a file dialog is open.
    #[doc(hidden)] pub dialog_suspend: file_dialog::DialogSuspend,
    /// Last reconciled app-wide file-dialog activity state from the event loop.
    #[doc(hidden)] pub dialogs_active: bool,
    /// Native AppKit / OLE drop target for window-backed overlays, declared before `panel`,
    /// `native`, `surface`, and `cpu` so it unregisters before the native window goes.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[doc(hidden)] pub drop_target: input::drop_target::NativeDropTarget,
    /// The non-activating panel holding winit's view (macOS), kept with the window. Declared
    /// before the window so the view goes back to it first.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub panel: Option<crate::platform::macos::Panel>,
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub native: Option<crate::platform::win32::OverlayWindow>,
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    #[doc(hidden)] pub x11: Option<crate::platform::x11::overlay::InputWindow>,
    /// Registers an X11 overlay window for `DragItem::within_app` muting and origin-close drag
    /// cancellation (`platform::x11::drag_source::WindowGuard`). Held for its `Drop` impl.
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    #[allow(dead_code)]
    #[doc(hidden)] pub x11_drag_window: Option<crate::platform::x11::drag_source::WindowGuard>,
    /// File drags gathered from winit `HoveredFile` / `DroppedFile` events or native drop steps.
    #[doc(hidden)] pub files: crate::window::FileDrop,
    /// Keeps this display's shared Wayland layer-shell globals alive across overlay hide/show
    /// cycles so hiding the last visible overlay does not re-create a `wl_registry` or re-bind
    /// `wl_compositor` on the next show.
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    #[doc(hidden)] pub wayland_globals: Option<crate::platform::layer_shell::SharedGlobalsHandle>,
    /// Owned `winit` display handle cloned into [`Live::native_views`] so hosted Wayland
    /// subsurfaces keep `wl_display` alive until they drop. Declared after `wayland_globals` so
    /// globals drop first after [`OverlayCore::release`].
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    #[doc(hidden)] pub owned_display: Option<winit::event_loop::OwnedDisplayHandle>,
    /// Last `SyncKey` whose `DropInterest` was synced to this overlay's Wayland layer surface.
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    #[doc(hidden)] pub layer_drop_sync: Option<crate::platform::wayland::drop::binding::SyncKey>,
    #[doc(hidden)] pub surface: surface::Surface,
    /// `OverlaySpec::release_gpu_when_hidden` or `release_gpu_after`.
    #[doc(hidden)] pub release: Release,
    #[doc(hidden)] pub cursor: Option<crate::cursor::os::OsCursor>,
    #[doc(hidden)] pub mods: winit::keyboard::ModifiersState,
    #[doc(hidden)] pub control_click: bool,
    #[doc(hidden)] pub ime: crate::input::host_events::ImeSync,
    #[doc(hidden)] pub renderer: Option<Renderer>,
    #[doc(hidden)] pub gpu: Option<Arc<Gpu>>,
    #[doc(hidden)] pub gpu_pool: Rc<RefCell<Weak<Gpu>>>,
    #[doc(hidden)] pub rest: crate::window::Rest,
    #[doc(hidden)] pub rest_after: Duration,
    #[doc(hidden)] pub retire: Retire,
    #[doc(hidden)] pub dark: bool,
    #[doc(hidden)] pub dirty: bool,
    #[doc(hidden)] pub idle: bool,
    /// After the last frame the runtime asked for no other; only the compositor animates.
    #[doc(hidden)] pub runtime_idle: bool,
    #[doc(hidden)] pub quiet: frame::Quiet,
    /// Whether this event-loop turn already stepped or missed a frame (`frame::TurnFrame`).
    #[doc(hidden)] pub turn_frame: frame::TurnFrame,
    #[doc(hidden)] pub clock: FrameClock,
    /// This loop turn already read the panel's occlusion (`sync_occlusion`).
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub occlusion_read: bool,
    /// The frames right after a show, which may draw before AppKit reports the panel on screen.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub prime: crate::window::Prime,
    /// When to try a frame again that had no drawable, or the next frame of motion with no
    /// display link to pace it, and the waits behind it (`window::Backoff`).
    #[doc(hidden)] pub backoff: crate::window::Backoff,
    /// When a hidden retained overlay commits the changes it hasn't yet.
    #[doc(hidden)] pub hidden_pace: crate::window::HiddenPace,
    /// Coalescing gate for this overlay's `WakeEvent::App` lane when connected to the event loop.
    #[doc(hidden)] pub app_woken: Option<crate::window::WakeGate>,
    /// Set when the live accessibility adapter's waker fires so `a11y_turn` probes
    /// `system_screen_reader_active()` only after an actual accessibility wake or attach.
    #[doc(hidden)] pub a11y_woken: Option<Arc<AtomicBool>>,
    /// Last host keyboard-focus state forwarded to the live accessibility adapter (`None` until
    /// the current adapter has been notified, so a newly attached surface is seeded from
    /// `presence.shown() && rt.window_has_focus()`).
    #[doc(hidden)] pub a11y_focused: Option<bool>,
    /// Test-only recorder standing in for a live surface's accessibility adapter when no native
    /// window or GPU surface is attached.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub a11y_test_log: Option<Rc<RefCell<Vec<OverlayA11yEvent>>>>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[doc(hidden)] pub frame_wake: Option<Waker>,
    /// Windows: asks the loop for the frame whose swap chain has room (`WakeEvent::FrameSlot`).
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub slot_wake: Option<SlotWake>,
    #[doc(hidden)] pub meter: crate::frame::surface_stats::SurfaceMeter,
    #[doc(hidden)] pub frame_reports: crate::frame::encoded::FrameReports,
    /// The display `refollow_pointer` last found the pointer on, away from the overlay's.
    #[doc(hidden)] pub refollow_away: Option<winit::monitor::MonitorHandle>,
    /// Originally resolved monitor pinned while shown under `follow_pointer == false` so
    /// `AllowOverflow` extending >50% onto an adjacent monitor cannot cause
    /// `window.current_monitor()` to drift onto that monitor.
    #[cfg(not(target_os = "macos"))]
    #[doc(hidden)] pub pinned_monitor: Option<winit::monitor::MonitorHandle>,
    /// Most recent physical desktop pointer sample observed during continuous pointer tracking,
    /// reused by live `ContentSizing::Fit*` resizes to re-clamp without waiting for another move.
    #[cfg_attr(not(any(target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub last_pointer: Option<(i32, i32)>,
    /// Whether placement requests or a user window drag owns this overlay's position.
    #[doc(hidden)] pub position_owner: input::PositionOwner,
    /// Interleaving ownership between native OS pointer events and `OverlayHandle::send_pointer`.
    #[doc(hidden)] pub pointer_owner: pointer_inject::PointerOwnership,
    /// Scoped `tablet-v2` stylus telemetry active for the current layer-shell pointer batch.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub layer_pointer_telemetry: Option<crate::el::PointerTelemetry>,
    /// The effect pipelines this overlay's renderer compiles ahead of their first use.
    #[doc(hidden)] pub prewarm_effects: crate::PrewarmEffects,
    /// Custom element shaders this overlay's renderer compiles ahead of their first use.
    #[doc(hidden)] pub prewarm_shaders: Vec<crate::ShaderSpec>,
    /// The terminal GPU-loss latch shared with the owning `App` under `GpuLossPolicy::Terminal`,
    /// this overlay's wake hook on it, and whether a frame's `SurfaceTexture` is alive.
    #[doc(hidden)] pub terminal_loss: crate::render::loss_latch::TerminalLoss,
    /// `OverlaySpec::frame_latency`, read when the surface is made.
    #[doc(hidden)] pub frame_latency: Option<u32>,
    /// `OverlaySpec::wide_color`, read when the surface is made.
    #[doc(hidden)] pub wide_color: bool,
    /// `OverlaySpec::wide_color_blend`, read when the surface is made.
    #[doc(hidden)] pub wide_color_blend: crate::WideColorBlend,
    /// `OverlaySpec::wide_color_depth`, read when the surface is made.
    #[doc(hidden)] pub wide_color_depth: crate::WideColorDepth,
    /// `OverlaySpec::vsync`, read when the surface is made.
    #[doc(hidden)] pub vsync: bool,
    /// `OverlaySpec::present_mode`, read when the surface is made.
    #[doc(hidden)] pub present_mode: Option<rune_gpu::PresentMode>,
    /// `OverlaySpec::retain_large_damage`, read when the surface is made.
    #[doc(hidden)] pub retain_large_damage: bool,
    /// `OverlaySpec::layer_cache_budget`, read when the surface is made.
    #[doc(hidden)] pub layer_cache_budget: Option<u64>,
    /// `OverlaySpec::keyboard_dispatch`.
    #[doc(hidden)] pub keyboard_dispatch: crate::KeyboardDispatch,
    /// `OverlaySpec::pointer_dispatch`.
    #[doc(hidden)] pub pointer_dispatch: crate::PointerDispatch,
    #[doc(hidden)] pub frame_hold: crate::window::FrameHoldState,
    /// `OverlaySpec::on_materials`, called before each present.
    #[doc(hidden)] pub on_materials: Option<crate::window::shell_hooks::OnMaterials>,
    /// `OverlaySpec::renderer` (defaults to `RendererKind::Gpu`).
    #[doc(hidden)] pub requested_renderer: crate::RendererKind,
    /// Windows: latched once if layered CPU setup fails so the overlay falls back to GPU once.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub cpu_layered_failed: bool,
    /// Logged once when `RendererKind::Cpu` is paired with `.compositor(...)`.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    #[doc(hidden)] pub compositor_override_logged: bool,
    /// Windows: permanent CPU layered overlay host (`None` on GPU overlays).
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub cpu: Option<cpu::CpuOverlay>,
    /// Last resolved logical work area `(w, h)` of the overlay's target display.
    #[doc(hidden)] pub last_work_area: Option<(f32, f32)>,
    /// Backing scale delivered by `ScaleFactorChanged` while hidden, applied on the next show.
    #[doc(hidden)] pub pending_scale: Option<f32>,
    /// Wayland layer-shell non-blocking initial-configure state machine and pending surface.
    #[doc(hidden)] pub pending_layer: layer_configure::PendingLayer,
    /// Wayland layer-shell async resize configure state machine.
    #[cfg_attr(
        not(any(
            test, feature = "test-hooks",
            all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            )
        )),
        allow(dead_code)
    )]
    #[doc(hidden)] pub wayland_resize: sizing::WaylandResize,
    /// Deadline after which staged layer updates bypass an unreturned `wl_surface.frame` callback.
    #[doc(hidden)] pub staged_layer_deadline: Option<Instant>,
    /// Declarative content-sizing mode and optional `(min_size, max_size)` bounds.
    #[doc(hidden)] pub sizing: sizing::SizingConfig,
    /// Wayland layer-shell layer choice, exclusive zone, and full-edge spanning.
    #[doc(hidden)] pub wayland_layer: wayland_layer::WaylandLayerConfig,
    /// Whether this shown overlay currently holds the keyboard (for recreating a Wayland layer
    /// surface without dropping keyboard interactivity).
    #[doc(hidden)] pub key_hold: keys::KeyHold,
    /// One-shot `OverlayHandle::after_hidden` coordination and Wayland hide sync.
    #[doc(hidden)] pub after_hidden: after_hidden::AfterHiddenState,
    /// In-flight one-shot `Tx::after_presented` / `OverlayHandle::after_presented` batches.
    #[doc(hidden)] pub after_presented: crate::frame::after_presented::AfterPresentedTracker,
    /// In-flight one-shot `OverlayHandle::after_committed` batches.
    #[doc(hidden)] pub after_committed: committed::AfterCommittedState,
    /// In-flight non-blocking `OverlayHandle::activation_token` requests.
    #[doc(hidden)] pub activation_tokens: requests::ActivationTokens,
    /// Wayland layer-shell outside-press catcher namespace from `OverlaySpec::outside`.
    #[doc(hidden)] pub outside_namespace: Option<String>,
    /// Cover every connected `wl_output` with a catcher (`OverlaySpec::outside_all_outputs`).
    #[cfg_attr(
        not(any(
            test, feature = "test-hooks",
            all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            )
        )),
        allow(dead_code)
    )]
    #[doc(hidden)] pub outside_all_outputs: bool,
    /// Optional fixed `WaylandLayer` for catchers (`OverlaySpec::outside_layer`).
    #[cfg_attr(
        not(any(
            test, feature = "test-hooks",
            all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            )
        )),
        allow(dead_code)
    )]
    #[doc(hidden)] pub outside_layer: Option<crate::WaylandLayer>,
    /// Coordinate frame for `OutsideArea::holes` (`OverlaySpec::outside_hole_frame`).
    #[cfg_attr(
        not(any(
            test, feature = "test-hooks",
            all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            )
        )),
        allow(dead_code)
    )]
    #[doc(hidden)] pub outside_hole_frame: crate::OutsideHoleFrame,
    /// Wayland surface role from `OverlaySpec::wayland`.
    #[doc(hidden)] pub wayland_surface: crate::WaylandSurface,
    /// Latest requested outside-press catcher area from `OverlayHandle::set_outside`.
    #[cfg_attr(
        not(any(
            test, feature = "test-hooks",
            all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            )
        )),
        allow(dead_code)
    )]
    #[doc(hidden)] pub outside_area: Option<crate::OutsideArea>,
    /// Closed through `OverlayHandle::close`: `AnyHost::finished` reports true so the loop drops it.
    #[doc(hidden)] pub closed: bool,
    /// Test hooks for Wayland frame callbacks, activation tokens, and headless window-backed drag assertions.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub layer_frame_pending: bool,
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub test_presented_once: bool,
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub test_present_mode: Option<rune_gpu::PresentMode>,
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub test_layer_can_present: Option<bool>,
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub test_layer_staged: bool,
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub test_layer_staged_scale_only: bool,
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub test_window_backing: bool,
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub test_window_drag_fail: bool,
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub test_window_drags: u32,
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub test_activation_source:
        Option<Box<dyn FnMut() -> Option<requests::TokenSource>>>,
}













/// A Windows overlay's alpha (255 opaque) at `now`, fading out linearly over `length` until `end`.
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn fade_alpha(end: Instant, length: Duration, now: Instant) -> u8 {
    if length.is_zero() {
        return 0;
    }
    let left = end.saturating_duration_since(now).as_secs_f64() / length.as_secs_f64();
    (left.clamp(0.0, 1.0) * 255.0).round() as u8
}
