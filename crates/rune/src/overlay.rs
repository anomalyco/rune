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

#[cfg(all(test, not(target_arch = "wasm32")))]
use crate::el::El;
use crate::el::{Align, Tx};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::frame::clock::FrameClock;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::render::{Gpu, Renderer};
#[cfg(all(test, not(target_arch = "wasm32")))]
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
mod after_hidden;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/after_presented.rs"]
mod after_presented;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/any_host.rs"]
mod any_host;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/app.rs"]
mod app;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/backdrop.rs"]
mod backdrop;
#[path = "overlay/committed.rs"]
mod committed;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/cpu.rs"]
mod cpu;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/draw/mod.rs"]
mod draw;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/file_dialog.rs"]
mod file_dialog;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/frame.rs"]
mod frame;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/geometry.rs"]
mod geometry;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/gpu_loss.rs"]
mod gpu_loss;
mod handle;
#[cfg(all(
    not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")),
    any(
        feature = "tooling",
        feature = "devtools",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test
    )
))]
#[cfg_attr(
    not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test)),
    allow(dead_code, unused_imports)
)]
#[path = "overlay/headless.rs"]
pub(crate) mod headless;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/init.rs"]
mod init;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/input/mod.rs"]
mod input;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) mod keys;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/layer_configure.rs"]
mod layer_configure;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/lifetime.rs"]
mod lifetime;
pub(crate) mod options;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/placement.rs"]
mod placement;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/pointer_inject.rs"]
mod pointer_inject;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
mod presence;
mod requests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod retire_tests;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) mod runtime_hooks;
pub(crate) mod sizing;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/surface.rs"]
pub(crate) mod surface;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/toplevel.rs"]
mod toplevel;
pub(crate) mod wayland_layer;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "overlay/xwayland.rs"]
pub(crate) mod xwayland;

#[cfg(test)]
use crate::app::AppSpec;
#[cfg(test)]
use crate::compose::{Compositor, Frame};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::window::retire::Retire;
#[cfg(test)]
use app::Overlay;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use app::OverlayApp;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) use app::{
    AppOverlayDefaults, OverlayBuilder, OverlayDefaults, OverlayHost, make_pending_overlay,
};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use frame::{OverlayRenderArgs, idle_after, render_frame};
pub use committed::CommittedOutcome;
pub use handle::OverlayHandle;
#[allow(unused_imports)]
pub(crate) use handle::{Shared, SharedCore};
pub use options::OverlaySpec;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use placement::{monitor, position};
#[cfg(not(any(target_os = "macos", target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) use placement::{monitor_at, pointer_in_work_area};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use presence::{Presence, Release};
#[cfg_attr(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android", test)), allow(unused_imports))]
pub(crate) use requests::{AfterPresented, KeyRequest, Requests, Visibility};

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
pub(crate) struct Placement {
    pub size: (f32, f32),
    pub edge: ScreenEdge,
    pub margin: f32,
    pub align: Align,
    pub inset: f32,
}

/// An overlay before the event loop runs: the shell gives it a wake-up and the GPU pool.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) trait PendingOverlay: AnyHost {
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
    fn inherit_trackpad_momentum(&mut self, on: bool);
    fn inherit_in_window_popup_menus(&mut self, enabled: bool);
    fn set_prewarm_effects(&mut self, effects: crate::PrewarmEffects);
    fn inherit_prewarm_shaders(&mut self, specs: &[crate::ShaderSpec]);
    fn set_gpu_loss_latch(&mut self, latch: Option<Arc<crate::render::loss_latch::GpuLossLatch>>);
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    fn opens_at_launch(&self) -> bool;
    #[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test)), allow(dead_code))]
    fn into_overlay_host(self: Box<Self>) -> OverlayHost;
    #[cfg(test)]
    fn font_smoothing(&self) -> crate::FontSmoothing;
    #[cfg(test)]
    fn wheel_glide(&self) -> bool;
    #[cfg(test)]
    fn wheel_curve(&self) -> crate::WheelCurve;
    #[cfg(test)]
    fn wheel_line(&self) -> Option<f32>;
    #[cfg(test)]
    fn trackpad_momentum(&self) -> bool;
    #[cfg(test)]
    fn in_window_popup_menus(&self) -> bool;
    #[cfg(test)]
    fn prewarm_shaders(&self) -> &[crate::ShaderSpec];
    #[cfg(test)]
    fn gpu_loss_latch(&self) -> Option<Arc<crate::render::loss_latch::GpuLossLatch>>;
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl OverlayHost {
    /// This overlay's key (`OverlaySpec::name`).
    #[inline]
    #[cfg_attr(
        not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test)),
        allow(dead_code)
    )]
    pub(crate) fn name(&self) -> &'static str {
        self.core.name
    }

    /// Permanently rejects an unstarted headless overlay (for example on a duplicate key).
    #[cfg_attr(
        not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test)),
        allow(dead_code)
    )]
    pub(crate) fn reject_headless(mut self, reason: String) {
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
enum Backing {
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
    fn window(&self) -> Option<&Arc<Window>> {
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
struct Live {
    /// The OS accessibility adapter for this surface.
    a11y: Option<crate::a11y_host::Adapter>,
    /// Per-surface Wayland behind-window blur controller; drops strictly before `backing`.
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    wayland_backdrop: Option<crate::platform::wayland::backdrop::SurfaceBlur>,
    /// Per-surface Wayland `wp_presentation` feedback handle, probed lazily only when
    /// `after_presented` is used; drops strictly before `backing`.
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    wayland_present: Option<crate::platform::wayland::presentation::SurfacePresentation>,
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    wayland_present_probed: bool,
    /// Presents plain frames off the event loop's thread; joined before the surface drops.
    #[cfg(target_os = "macos")]
    present: Option<crate::frame::present_worker::PresentWorker>,
    #[cfg(target_os = "macos")]
    pacing: Option<crate::platform::display_link::DisplayLink>,
    /// `El::system_material` views behind the Metal layer.
    #[cfg(target_os = "macos")]
    materials: crate::window::shell_hooks::MacosMaterials,
    /// Hosted `El::native_view` containers above the Metal layer.
    #[cfg(target_os = "macos")]
    native_views: crate::window::shell_hooks::MacosNativeViews,
    /// Fn presses, which winit doesn't send, while the overlay wants modifier keys.
    #[cfg(target_os = "macos")]
    fn_key: Option<crate::input::fn_key::FnKey>,
    /// Hardware media keys (`NSEventTypeSystemDefined`), while the overlay opts into `media_keys`.
    #[cfg(target_os = "macos")]
    media_keys: Option<crate::input::media_keys::MediaKeys>,
    /// Whether the layer's `drawableSize` was shrunk to `1×1` while hidden.
    #[cfg(target_os = "macos")]
    hidden_drawable: crate::window::HiddenDrawable,
    /// Opt-in Windows 11 `El::system_material` visuals behind the swap chain.
    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    materials: crate::window::shell_hooks::WindowsMaterials,
    /// Hosted `El::native_view` child `HWND` containers above the overlay's surface.
    #[cfg(target_os = "windows")]
    native_views: crate::window::shell_hooks::WindowsNativeViews,
    /// Opt-in Win11 `DCompositionWaitForCompositorClock` pacer; drops before `surface`.
    #[cfg(target_os = "windows")]
    compositor_pace: crate::window::CompositorPace,
    /// Whether the swap chain can take the next frame, and the wait when it can't
    /// (`window::slot`). Before the surface so an outstanding wait goes first.
    #[cfg(target_os = "windows")]
    slot: Slot,
    /// Paces sub-frame `poll` wakes onto the display's refresh grid (`window::poll_pace`).
    #[cfg(any(
        target_os = "windows",
        all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        )
    ))]
    poll_pace: crate::window::poll_pace::PollPace,
    alpha: Option<crate::render::surface_alpha::AlphaSurface>,
    surface: rune_gpu::Surface<'static>,
    config: rune_gpu::SurfaceConfiguration,
    /// Rune-owned DirectComposition visual hosting the overlay's DX12 swap chain when
    /// `windows-system-material` is enabled. Declared after `surface` and before `backing` so the
    /// swap chain drops before the visual detaches and the HWND destroys.
    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    handover: Option<crate::platform::win32::dcomp_handover::Handover>,
    damage: crate::window::damage::Damage,
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    present_damage: Option<crate::window::damage::PresentDamage>,
    presented_once: bool,
    backing: Backing,
    scale: f32,
}

/// All non-generic state of an overlay host, compiled once.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(in crate::overlay) struct OverlayCore {
    on_created: Option<Box<dyn FnMut(crate::OverlayCreated)>>,
    pending_input: Option<OverlayInput>,
    presence: Presence,
    animate_reveal: bool, // `OverlaySpec::animate_reveal`
    options: OverlayOptions,
    pub(in crate::overlay) pointer_edge: crate::PointerEdgePolicy,
    canvas_size: (f32, f32),
    name: &'static str,
    at: Placement,
    /// Where `place_window` last put the window, to carry the pointer across a move.
    origin: Option<winit::dpi::PhysicalPosition<i32>>,
    interactive: bool,
    /// `OverlaySpec::macos_level` or the last `set_macos_level`.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    macos_level: Option<isize>,
    /// `OverlaySpec::macos_color_space`.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub(in crate::overlay) macos_color_space: crate::MacColorSpace,
    /// `OverlaySpec::window_backdrop` or the last `set_window_backdrop`.
    pub(in crate::overlay) window_backdrop: crate::WindowBackdrop,
    /// Cached Windows DWM backdrop state for the overlay's live `HWND`.
    #[cfg(target_os = "windows")]
    backdrop_tracker: crate::platform::win32::backdrop::BackdropTracker,
    shared: Arc<SharedCore>,
    clipboard: runtime_hooks::shell_presenters::ClipboardSlot,
    frame_capture: crate::frame::capture::CaptureClient,
    pub(in crate::overlay) subtree_readbacks: crate::render::subtree_readback::SubtreeReadbackQueue,
    popup: runtime_hooks::shell_presenters::PopupMenuSlot,
    pub(in crate::overlay) file_dialog: runtime_hooks::shell_presenters::FileDialogSlot,
    /// `OverlaySpec::suspend_during_file_dialog` or the last `set_suspend_during_file_dialog`.
    pub(in crate::overlay) suspend_during_file_dialog: bool,
    /// Whether this overlay is currently temporarily hidden while a file dialog is open.
    pub(in crate::overlay) dialog_suspend: file_dialog::DialogSuspend,
    /// Last reconciled app-wide file-dialog activity state from the event loop.
    pub(in crate::overlay) dialogs_active: bool,
    /// The non-activating panel holding winit's view (macOS), kept with the window. Declared
    /// before the window so the view goes back to it first.
    #[cfg(target_os = "macos")]
    panel: Option<crate::platform::macos::Panel>,
    #[cfg(target_os = "windows")]
    native: Option<crate::platform::win32::OverlayWindow>,
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    x11: Option<crate::platform::x11::overlay::InputWindow>,
    /// Registers an X11 overlay window for `DragItem::within_app` muting and origin-close drag
    /// cancellation (`platform::x11::drag_source::WindowGuard`). Held for its `Drop` impl.
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    #[allow(dead_code)]
    x11_drag_window: Option<crate::platform::x11::drag_source::WindowGuard>,
    /// File drags gathered from winit `HoveredFile` / `DroppedFile` events or native drop steps.
    files: crate::window::FileDrop,
    /// Keeps this display's shared Wayland layer-shell globals alive across overlay hide/show
    /// cycles so hiding the last visible overlay does not re-create a `wl_registry` or re-bind
    /// `wl_compositor` on the next show.
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    wayland_globals: Option<crate::platform::layer_shell::SharedGlobalsHandle>,
    surface: surface::Surface,
    /// `OverlaySpec::release_gpu_when_hidden` or `release_gpu_after`.
    release: Release,
    cursor: Option<crate::cursor::os::OsCursor>,
    mods: winit::keyboard::ModifiersState,
    control_click: bool,
    ime: crate::input::host_events::ImeSync,
    renderer: Option<Renderer>,
    gpu: Option<Arc<Gpu>>,
    gpu_pool: Rc<RefCell<Weak<Gpu>>>,
    rest: crate::window::Rest,
    pub(in crate::overlay) rest_after: Duration,
    retire: Retire,
    dark: bool,
    dirty: bool,
    idle: bool,
    /// After the last frame the runtime asked for no other; only the compositor animates.
    runtime_idle: bool,
    quiet: frame::Quiet,
    /// Whether this event-loop turn already stepped or missed a frame (`frame::TurnFrame`).
    turn_frame: frame::TurnFrame,
    clock: FrameClock,
    /// This loop turn already read the panel's occlusion (`sync_occlusion`).
    #[cfg(target_os = "macos")]
    occlusion_read: bool,
    /// The frames right after a show, which may draw before AppKit reports the panel on screen.
    #[cfg(target_os = "macos")]
    prime: crate::window::Prime,
    /// When to try a frame again that had no drawable, or the next frame of motion with no
    /// display link to pace it, and the waits behind it (`window::Backoff`).
    backoff: crate::window::Backoff,
    /// When a hidden retained overlay commits the changes it hasn't yet.
    hidden_pace: crate::window::HiddenPace,
    /// Coalescing gate for this overlay's `WakeEvent::App` lane when connected to the event loop.
    app_woken: Option<crate::window::WakeGate>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    frame_wake: Option<Waker>,
    /// Windows: asks the loop for the frame whose swap chain has room (`WakeEvent::FrameSlot`).
    #[cfg(target_os = "windows")]
    slot_wake: Option<SlotWake>,
    meter: crate::frame::surface_stats::SurfaceMeter,
    /// The display `refollow_pointer` last found the pointer on, away from the overlay's.
    refollow_away: Option<winit::monitor::MonitorHandle>,
    /// Originally resolved monitor pinned while shown under `follow_pointer == false` so
    /// `AllowOverflow` extending >50% onto an adjacent monitor cannot cause
    /// `window.current_monitor()` to drift onto that monitor.
    #[cfg(not(target_os = "macos"))]
    pinned_monitor: Option<winit::monitor::MonitorHandle>,
    /// Most recent physical desktop pointer sample observed during continuous pointer tracking,
    /// reused by live `ContentSizing::Fit*` resizes to re-clamp without waiting for another move.
    #[cfg_attr(not(any(target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), test)), allow(dead_code))]
    last_pointer: Option<(i32, i32)>,
    /// Whether placement requests or a user window drag owns this overlay's position.
    position_owner: input::PositionOwner,
    /// Interleaving ownership between native OS pointer events and `OverlayHandle::send_pointer`.
    pointer_owner: pointer_inject::PointerOwnership,
    /// The effect pipelines this overlay's renderer compiles ahead of their first use.
    prewarm_effects: crate::PrewarmEffects,
    /// Custom element shaders this overlay's renderer compiles ahead of their first use.
    pub(in crate::overlay) prewarm_shaders: Vec<crate::ShaderSpec>,
    /// The terminal GPU-loss latch shared with the owning `App` under `GpuLossPolicy::Terminal`,
    /// this overlay's wake hook on it, and whether a frame's `SurfaceTexture` is alive.
    terminal_loss: crate::render::loss_latch::TerminalLoss,
    /// `OverlaySpec::frame_latency`, read when the surface is made.
    pub(in crate::overlay) frame_latency: Option<u32>,
    /// `OverlaySpec::wide_color`, read when the surface is made.
    pub(in crate::overlay) wide_color: bool,
    /// `OverlaySpec::wide_color_blend`, read when the surface is made.
    pub(in crate::overlay) wide_color_blend: crate::WideColorBlend,
    /// `OverlaySpec::wide_color_depth`, read when the surface is made.
    pub(in crate::overlay) wide_color_depth: crate::WideColorDepth,
    /// `OverlaySpec::vsync`, read when the surface is made.
    pub(in crate::overlay) vsync: bool,
    /// `OverlaySpec::present_mode`, read when the surface is made.
    pub(in crate::overlay) present_mode: Option<rune_gpu::PresentMode>,
    /// `OverlaySpec::keyboard_dispatch`.
    pub(in crate::overlay) keyboard_dispatch: crate::KeyboardDispatch,
    /// `OverlaySpec::pointer_dispatch`.
    pub(in crate::overlay) pointer_dispatch: crate::PointerDispatch,
    pub(in crate::overlay) frame_hold: crate::window::FrameHoldState,
    /// `OverlaySpec::on_materials`, called before each present.
    on_materials: Option<crate::window::shell_hooks::OnMaterials>,
    /// `OverlaySpec::renderer` (defaults to `RendererKind::Gpu`).
    pub(in crate::overlay) requested_renderer: crate::RendererKind,
    /// Windows: latched once if layered CPU setup fails so the overlay falls back to GPU once.
    #[cfg(target_os = "windows")]
    cpu_layered_failed: bool,
    /// Logged once when `RendererKind::Cpu` is paired with `.compositor(...)`.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    compositor_override_logged: bool,
    /// Windows: permanent CPU layered overlay host (`None` on GPU overlays).
    #[cfg(target_os = "windows")]
    cpu: Option<cpu::CpuOverlay>,
    /// Last resolved logical work area `(w, h)` of the overlay's target display.
    pub(in crate::overlay) last_work_area: Option<(f32, f32)>,
    /// Wayland layer-shell non-blocking initial-configure state machine and pending surface.
    pub(in crate::overlay) pending_layer: layer_configure::PendingLayer,
    /// Wayland layer-shell async resize configure state machine.
    #[cfg_attr(
        not(any(
            test,
            all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            )
        )),
        allow(dead_code)
    )]
    pub(in crate::overlay) wayland_resize: sizing::WaylandResize,
    /// Declarative content-sizing mode and optional `(min_size, max_size)` bounds.
    pub(in crate::overlay) sizing: sizing::SizingConfig,
    /// Wayland layer-shell layer choice, exclusive zone, and full-edge spanning.
    pub(in crate::overlay) wayland_layer: wayland_layer::WaylandLayerConfig,
    /// Whether this shown overlay currently holds the keyboard (for recreating a Wayland layer
    /// surface without dropping keyboard interactivity).
    pub(in crate::overlay) key_hold: keys::KeyHold,
    /// One-shot `OverlayHandle::after_hidden` coordination and Wayland hide sync.
    pub(in crate::overlay) after_hidden: after_hidden::AfterHiddenState,
    /// In-flight one-shot `Tx::after_presented` / `OverlayHandle::after_presented` batches.
    pub(in crate::overlay) after_presented: crate::frame::after_presented::AfterPresentedTracker,
    /// In-flight one-shot `OverlayHandle::after_committed` batches.
    pub(in crate::overlay) after_committed: committed::AfterCommittedState,
    /// In-flight non-blocking `OverlayHandle::activation_token` requests.
    pub(in crate::overlay) activation_tokens: requests::ActivationTokens,
    /// Wayland layer-shell outside-press catcher namespace from `OverlaySpec::outside`.
    pub(in crate::overlay) outside_namespace: Option<String>,
    /// Cover every connected `wl_output` with a catcher (`OverlaySpec::outside_all_outputs`).
    #[cfg_attr(
        not(any(
            test,
            all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            )
        )),
        allow(dead_code)
    )]
    pub(in crate::overlay) outside_all_outputs: bool,
    /// Optional fixed `WaylandLayer` for catchers (`OverlaySpec::outside_layer`).
    #[cfg_attr(
        not(any(
            test,
            all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            )
        )),
        allow(dead_code)
    )]
    pub(in crate::overlay) outside_layer: Option<crate::WaylandLayer>,
    /// Coordinate frame for `OutsideArea::holes` (`OverlaySpec::outside_hole_frame`).
    #[cfg_attr(
        not(any(
            test,
            all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            )
        )),
        allow(dead_code)
    )]
    pub(in crate::overlay) outside_hole_frame: crate::OutsideHoleFrame,
    /// Wayland surface role from `OverlaySpec::wayland`.
    pub(in crate::overlay) wayland_surface: crate::WaylandSurface,
    /// Latest requested outside-press catcher area from `OverlayHandle::set_outside`.
    #[cfg_attr(
        not(any(
            test,
            all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            )
        )),
        allow(dead_code)
    )]
    pub(in crate::overlay) outside_area: Option<crate::OutsideArea>,
    /// Closed through `OverlayHandle::close`: `AnyHost::finished` reports true so the loop drops it.
    pub(in crate::overlay) closed: bool,
    /// Test hooks for Wayland frame callbacks, activation tokens, and headless window-backed drag assertions.
    #[cfg(test)]
    layer_frame_pending: bool,
    #[cfg(test)]
    pub(in crate::overlay) test_presented_once: bool,
    #[cfg(test)]
    pub(in crate::overlay) test_present_mode: Option<rune_gpu::PresentMode>,
    #[cfg(test)]
    pub(in crate::overlay) test_layer_can_present: Option<bool>,
    #[cfg(test)]
    test_window_backing: bool,
    #[cfg(test)]
    test_window_drag_fail: bool,
    #[cfg(test)]
    test_window_drags: u32,
    #[cfg(test)]
    pub(in crate::overlay) test_activation_source:
        Option<Box<dyn FnMut() -> Option<requests::TokenSource>>>,
}

#[cfg(test)]
#[path = "overlay/availability_tests.rs"]
mod availability_tests;

#[cfg(test)]
#[path = "overlay/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "overlay/rest_tests.rs"]
mod rest_tests;

#[cfg(test)]
#[path = "overlay/state_walk_tests.rs"]
mod state_walk_tests;

#[cfg(all(test, target_os = "macos"))]
#[path = "overlay/lost_release_tests.rs"]
mod lost_release_tests;

#[cfg(test)]
#[path = "overlay/drag_out_tests.rs"]
mod drag_out_tests;

#[cfg(test)]
#[path = "overlay/fade_tests.rs"]
mod fade_tests;

#[cfg(test)]
#[path = "overlay/handle_tests.rs"]
mod handle_tests;

#[cfg(test)]
#[path = "overlay/occlusion_tests.rs"]
mod occlusion_tests;

#[cfg(test)]
#[path = "overlay/reveal_tests.rs"]
mod reveal_tests;

#[cfg(test)]
#[path = "overlay/wake_tests.rs"]
mod wake_tests;

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "overlay/follow_pointer_tests.rs"]
mod follow_pointer_tests;

/// A Windows overlay's alpha (255 opaque) at `now`, fading out linearly over `length` until `end`.
#[cfg(any(target_os = "windows", test))]
fn fade_alpha(end: Instant, length: Duration, now: Instant) -> u8 {
    if length.is_zero() {
        return 0;
    }
    let left = end.saturating_duration_since(now).as_secs_f64() / length.as_secs_f64();
    (left.clamp(0.0, 1.0) * 255.0).round() as u8
}
