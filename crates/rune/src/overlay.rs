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

#[cfg(not(target_arch = "wasm32"))]
use std::cell::RefCell;
#[cfg(not(target_arch = "wasm32"))]
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Weak;
use std::sync::{Arc, Mutex};
use std::time::Duration;
#[cfg(not(target_arch = "wasm32"))]
use crate::time::Instant;

#[cfg(not(target_arch = "wasm32"))]
use winit::dpi::LogicalSize;
#[cfg(not(target_arch = "wasm32"))]
use winit::event::{StartCause, WindowEvent};
#[cfg(not(target_arch = "wasm32"))]
use winit::event_loop::ActiveEventLoop;
#[cfg(not(target_arch = "wasm32"))]
use winit::window::{Window, WindowId, WindowLevel};

#[cfg(all(test, not(target_arch = "wasm32")))]
use crate::el::El;
use crate::el::{Align, Tx};
#[cfg(not(target_arch = "wasm32"))]
use crate::frame::clock::FrameClock;
#[cfg(not(target_arch = "wasm32"))]
use crate::render::{Gpu, Renderer};
#[cfg(not(target_arch = "wasm32"))]
use crate::runtime::RuntimeCore;
#[cfg(all(test, not(target_arch = "wasm32")))]
use crate::runtime::Cx;
use crate::runtime::Waker;
#[cfg(not(target_arch = "wasm32"))]
use crate::window::{AnyHost, WakeEvent};
#[cfg(target_os = "windows")]
use crate::window::slot::{Slot, Take};
#[cfg(not(target_arch = "wasm32"))]
use crate::{KeyPolicy, OverlayOptions};
use crate::{DisplayTarget, OverlayInput, OverlayPlacement, OverlaySupport};

#[cfg(not(target_arch = "wasm32"))]
#[path = "overlay/after_hidden.rs"]
mod after_hidden;
#[cfg(not(target_arch = "wasm32"))]
#[path = "overlay/after_presented.rs"]
mod after_presented;
#[cfg(not(target_arch = "wasm32"))]
#[path = "overlay/any_host.rs"]
mod any_host;
#[cfg(not(target_arch = "wasm32"))]
#[path = "overlay/app.rs"]
mod app;
#[cfg(not(target_arch = "wasm32"))]
#[path = "overlay/cpu.rs"]
mod cpu;
#[cfg(not(target_arch = "wasm32"))]
#[path = "overlay/draw/mod.rs"]
mod draw;
#[cfg(not(target_arch = "wasm32"))]
#[path = "overlay/frame.rs"]
mod frame;
#[cfg(not(target_arch = "wasm32"))]
#[path = "overlay/gpu_loss.rs"]
mod gpu_loss;
mod handle;
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code, unused_imports))]
#[path = "overlay/headless.rs"]
pub(crate) mod headless;
#[cfg(not(target_arch = "wasm32"))]
use frame::{OverlayRenderArgs, idle_after, render_frame};
#[cfg(not(target_arch = "wasm32"))]
#[path = "overlay/input/mod.rs"]
mod input;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod keys;
#[cfg(not(target_arch = "wasm32"))]
#[path = "overlay/layer_configure.rs"]
mod layer_configure;
#[cfg(not(target_arch = "wasm32"))]
#[path = "overlay/lifetime.rs"]
mod lifetime;
pub(crate) mod options;
pub(crate) mod sizing;
pub(crate) mod wayland_layer;
#[cfg(not(target_arch = "wasm32"))]
#[path = "overlay/placement.rs"]
mod placement;
#[cfg(not(target_arch = "wasm32"))]
#[path = "overlay/pointer_inject.rs"]
mod pointer_inject;
#[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
pub(crate) use placement::{monitor_at, pointer_in_work_area};
#[cfg(not(target_arch = "wasm32"))]
use placement::{monitor, position};
#[cfg(not(target_arch = "wasm32"))]
mod presence;
#[cfg(not(target_arch = "wasm32"))]
use presence::{Presence, Release};
mod requests;
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(unused_imports))]
pub(crate) use requests::{AfterPresented, KeyRequest, Requests, Visibility};
#[cfg(all(test, not(target_arch = "wasm32")))]
mod retire_tests;
#[cfg(not(target_arch = "wasm32"))]
use crate::window::retire::Retire;
#[cfg(not(target_arch = "wasm32"))]
#[path = "overlay/surface.rs"]
pub(crate) mod surface;
#[cfg(not(target_arch = "wasm32"))]
#[path = "overlay/toplevel.rs"]
mod toplevel;
#[cfg(not(target_arch = "wasm32"))]
#[path = "overlay/xwayland.rs"]
pub(crate) mod xwayland;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use app::{AppOverlayDefaults, OverlayBuilder, OverlayDefaults, OverlayHost, make_pending_overlay};
#[cfg(not(target_arch = "wasm32"))]
use app::OverlayApp;
pub use handle::OverlayHandle;
pub use options::OverlaySpec;
#[allow(unused_imports)]
pub(crate) use handle::{Shared, SharedCore};
#[cfg(test)]
use crate::compose::{Compositor, Frame};
#[cfg(test)]
use crate::tooling::AppSpec;
#[cfg(test)]
use app::Overlay;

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
#[cfg(not(target_arch = "wasm32"))]
pub(crate) trait PendingOverlay: AnyHost {
    fn set_app_wake_gate(&mut self, gate: crate::window::WakeGate);
    fn connect(&mut self, wake: Waker, frame_wake: Waker, slot_wake: Waker, gpu: Rc<RefCell<Weak<Gpu>>>);
    fn inherit_font_smoothing(&mut self, mode: crate::FontSmoothing);
    fn inherit_wheel_glide(&mut self, on: bool);
    fn inherit_wheel_curve(&mut self, curve: crate::WheelCurve);
    fn inherit_wheel_line(&mut self, points: Option<f32>);
    fn inherit_trackpad_momentum(&mut self, on: bool);
    fn inherit_in_window_popup_menus(&mut self, enabled: bool);
    fn set_prewarm_effects(&mut self, effects: crate::PrewarmEffects);
    fn set_gpu_loss_latch(&mut self, latch: Option<Arc<crate::render::loss_latch::GpuLossLatch>>);
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    fn opens_at_launch(&self) -> bool;
    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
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
    fn gpu_loss_latch(&self) -> Option<Arc<crate::render::loss_latch::GpuLossLatch>>;
}

#[cfg(not(target_arch = "wasm32"))]
enum Backing {
    Window(Arc<Window>),
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    Layer(Box<crate::platform::layer_shell::LayerSurface>),
    /// Wayland without layer-shell: an X11 window on XWayland, for overlays that take no input
    /// or whose host opted in to pointer input there. Without that either, a Wayland toplevel
    /// (`Window`, `toplevel.rs`).
    #[cfg(x11)]
    Xwayland(Box<crate::platform::x11::xwayland::XwaylandSurface>),
}

#[cfg(not(target_arch = "wasm32"))]
impl Backing {
    fn window(&self) -> Option<&Arc<Window>> {
        match self {
            Backing::Window(w) => Some(w),
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            Backing::Layer(_) => None,
            #[cfg(x11)]
            Backing::Xwayland(_) => None,
        }
    }
}

/// A shown overlay. The wgpu surface drops before what it draws into.
#[cfg(not(target_arch = "wasm32"))]
struct Live {
    /// The OS accessibility adapter for this surface.
    a11y: Option<crate::a11y::Adapter>,
    /// Per-surface Wayland behind-window blur controller; drops strictly before `backing`.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    wayland_backdrop: Option<crate::platform::wayland::backdrop::SurfaceBlur>,
    /// Per-surface Wayland `wp_presentation` feedback handle, probed lazily only when
    /// `after_presented` is used; drops strictly before `backing`.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    wayland_present: Option<crate::platform::wayland::presentation::SurfacePresentation>,
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    wayland_present_probed: bool,
    /// Presents plain frames off the event loop's thread; joined before the surface drops.
    #[cfg(target_os = "macos")]
    present: Option<crate::frame::present_worker::PresentWorker>,
    #[cfg(target_os = "macos")]
    pacing: Option<crate::platform::display_link::DisplayLink>,
    /// `El::system_material` views behind the Metal layer.
    #[cfg(target_os = "macos")]
    materials: crate::system_material::macos::Materials,
    /// Hosted `El::native_view` containers above the Metal layer.
    #[cfg(target_os = "macos")]
    native_views: crate::native_view::macos::NativeViews,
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
    materials: crate::system_material::windows::Materials,
    /// Hosted `El::native_view` child `HWND` containers above the overlay's surface.
    #[cfg(target_os = "windows")]
    native_views: crate::native_view::windows::NativeViews,
    /// Whether the swap chain can take the next frame, and the wait when it can't
    /// (`window::slot`). Before the surface so an outstanding wait goes first.
    #[cfg(target_os = "windows")]
    slot: Slot,
    /// Paces sub-frame `poll` wakes onto the display's refresh grid (`window::poll_pace`).
    #[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    poll_pace: crate::window::poll_pace::PollPace,
    alpha: Option<crate::render::surface_alpha::AlphaSurface>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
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
#[cfg(not(target_arch = "wasm32"))]
pub(in crate::overlay) struct OverlayCore {
    on_created: Option<Box<dyn FnMut(crate::OverlayCreated)>>,
    pending_input: Option<OverlayInput>,
    presence: Presence,
    animate_reveal: bool, // `OverlaySpec::animate_reveal`
    options: OverlayOptions,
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
    clipboard: crate::clipboard::Client,
    frame_capture: crate::frame::capture::CaptureClient,
    pub(in crate::overlay) subtree_readbacks: crate::render::subtree_readback::SubtreeReadbackQueue,
    popup: crate::popup_menu::Presenter,
    /// The non-activating panel holding winit's view (macOS), kept with the window. Declared
    /// before the window so the view goes back to it first.
    #[cfg(target_os = "macos")]
    panel: Option<crate::platform::macos::Panel>,
    #[cfg(target_os = "windows")]
    native: Option<crate::platform::win32::OverlayWindow>,
    #[cfg(x11)]
    x11: Option<crate::platform::x11::overlay::InputWindow>,
    /// Registers an X11 overlay window for `DragItem::within_app` muting and origin-close drag
    /// cancellation (`platform::x11::drag_source::WindowGuard`). Held for its `Drop` impl.
    #[cfg(x11)]
    #[allow(dead_code)]
    x11_drag_window: Option<crate::platform::x11::drag_source::WindowGuard>,
    /// File drags gathered from winit `HoveredFile` / `DroppedFile` events or native drop steps.
    files: crate::window::FileDrop,
    /// Keeps this display's shared Wayland layer-shell globals alive across overlay hide/show
    /// cycles so hiding the last visible overlay does not re-create a `wl_registry` or re-bind
    /// `wl_compositor` on the next show.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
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
    #[cfg(target_os = "macos")]
    frame_wake: Option<Waker>,
    /// Windows: asks the loop for the frame whose swap chain has room (`WakeEvent::FrameSlot`).
    #[cfg(target_os = "windows")]
    slot_wake: Option<Waker>,
    meter: crate::frame::surface_stats::SurfaceMeter,
    /// The display `refollow_pointer` last found the pointer on, away from the overlay's.
    refollow_away: Option<winit::monitor::MonitorHandle>,
    /// Whether placement requests or a user window drag owns this overlay's position.
    position_owner: input::PositionOwner,
    /// Interleaving ownership between native OS pointer events and `OverlayHandle::send_pointer`.
    pointer_owner: pointer_inject::PointerOwnership,
    /// The effect pipelines this overlay's renderer compiles ahead of their first use.
    prewarm_effects: crate::PrewarmEffects,
    /// The terminal GPU-loss latch shared with the owning `App` under `GpuLossPolicy::Terminal`,
    /// this overlay's wake hook on it, and whether a frame's `SurfaceTexture` is alive.
    terminal_loss: crate::render::loss_latch::TerminalLoss,
    /// `OverlaySpec::frame_latency`, read when the surface is made.
    pub(in crate::overlay) frame_latency: Option<u32>,
    /// `OverlaySpec::wide_color`, read when the surface is made.
    pub(in crate::overlay) wide_color: bool,
    /// `OverlaySpec::wide_color_blend`, read when the surface is made.
    pub(in crate::overlay) wide_color_blend: crate::WideColorBlend,
    /// `OverlaySpec::vsync`, read when the surface is made.
    pub(in crate::overlay) vsync: bool,
    /// `OverlaySpec::keyboard_dispatch`.
    pub(in crate::overlay) keyboard_dispatch: crate::KeyboardDispatch,
    /// `OverlaySpec::pointer_dispatch`.
    pub(in crate::overlay) pointer_dispatch: crate::PointerDispatch,
    pub(in crate::overlay) frame_hold: crate::window::FrameHoldState,
    /// `OverlaySpec::on_materials`, called before each present.
    on_materials: Option<crate::system_material::OnMaterials>,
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
    #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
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
    /// In-flight non-blocking `OverlayHandle::activation_token` requests.
    pub(in crate::overlay) activation_tokens: requests::ActivationTokens,
    /// Wayland layer-shell outside-press catcher namespace from `OverlaySpec::outside`.
    pub(in crate::overlay) outside_namespace: Option<String>,
    /// Cover every connected `wl_output` with a catcher (`OverlaySpec::outside_all_outputs`).
    #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub(in crate::overlay) outside_all_outputs: bool,
    /// Optional fixed `WaylandLayer` for catchers (`OverlaySpec::outside_layer`).
    #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub(in crate::overlay) outside_layer: Option<crate::WaylandLayer>,
    /// Coordinate frame for `OutsideArea::holes` (`OverlaySpec::outside_hole_frame`).
    #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub(in crate::overlay) outside_hole_frame: crate::OutsideHoleFrame,
    /// Wayland surface role from `OverlaySpec::wayland`.
    pub(in crate::overlay) wayland_surface: crate::WaylandSurface,
    /// Latest requested outside-press catcher area from `OverlayHandle::set_outside`.
    #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub(in crate::overlay) outside_area: Option<crate::OutsideArea>,
    /// Closed through `OverlayHandle::close`: `AnyHost::finished` reports true so the loop drops it.
    pub(in crate::overlay) closed: bool,
    /// Test hooks for Wayland frame callbacks, activation tokens, and headless window-backed drag assertions.
    #[cfg(test)]
    layer_frame_pending: bool,
    #[cfg(test)]
    test_window_backing: bool,
    #[cfg(test)]
    test_window_drags: u32,
    #[cfg(test)]
    pub(in crate::overlay) test_activation_source: Option<Box<dyn FnMut() -> Option<requests::TokenSource>>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl OverlayCore {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        rt: &mut RuntimeCore,
        shared: Arc<SharedCore>,
        name: &'static str,
        at: Placement,
        interactive: bool,
        options: OverlayOptions,
        on_created: Option<Box<dyn FnMut(crate::OverlayCreated)>>,
        macos_level: Option<isize>,
        macos_color_space: crate::MacColorSpace,
        window_backdrop: crate::WindowBackdrop,
        animate_reveal: bool,
        release_after: Option<Duration>,
    ) -> Self {
        {
            let q = crate::sync::lock_unpoisoned(&shared.requests);
            if q.inhibit_idle.is_none() {
                shared.inhibit_idle.store(options.inhibit_idle, Ordering::Release);
            }
            if q.inhibit_shortcuts.is_none() {
                shared.inhibit_shortcuts.store(options.inhibit_shortcuts, Ordering::Release);
            }
        }
        let meter = crate::frame::surface_stats::SurfaceMeter::new(name, shared.stats.clone());
        crate::input::host_events::refresh_accessibility_preferences(rt);
        crate::platform::accent::watch();
        rt.set_system_accent(crate::system_accent());
        crate::platform::scroll_bars::watch();
        rt.set_system_scroll_bars_state(crate::platform::scroll_bars::current());
        rt.wall_start = Some(crate::time::now());
        rt.host.native_overlay = true;
        rt.set_subtree_capture_hosted(true);
        rt.host.nonactivating_overlay = !options.keys.takes_keys();
        rt.set_os_drag(crate::drag_out::supported_overlay());
        rt.set_pointer_lock_supported(false);
        rt.host.surface_stats = Some(meter.shared());
        OverlayCore {
            on_created,
            pending_input: None,
            presence: Presence::default(),
            animate_reveal,
            options,
            canvas_size: at.size,
            name,
            at,
            origin: None,
            interactive,
            macos_level,
            macos_color_space,
            window_backdrop,
            #[cfg(target_os = "windows")]
            backdrop_tracker: Default::default(),
            shared,
            clipboard: Default::default(),
            frame_capture: Default::default(),
            subtree_readbacks: Default::default(),
            popup: Default::default(),
            surface: Default::default(),
            release: Release::new(release_after),
            cursor: None,
            #[cfg(target_os = "macos")]
            panel: None,
            #[cfg(target_os = "windows")]
            native: None,
            #[cfg(x11)]
            x11: None,
            #[cfg(x11)]
            x11_drag_window: None,
            files: Default::default(),
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            wayland_globals: None,
            mods: Default::default(),
            control_click: false,
            ime: Default::default(),
            renderer: None,
            gpu: None,
            gpu_pool: Rc::default(),
            rest: Default::default(),
            retire: Default::default(),
            dark: true,
            dirty: true,
            idle: true,
            runtime_idle: false,
            quiet: Default::default(),
            turn_frame: Default::default(),
            clock: FrameClock::new(crate::time::now()),
            #[cfg(target_os = "macos")]
            occlusion_read: false,
            #[cfg(target_os = "macos")]
            prime: crate::window::Prime::Steady,
            backoff: Default::default(),
            hidden_pace: Default::default(),
            app_woken: None,
            #[cfg(target_os = "macos")]
            frame_wake: None,
            #[cfg(target_os = "windows")]
            slot_wake: None,
            meter,
            refollow_away: None,
            position_owner: input::PositionOwner::Managed,
            pointer_owner: pointer_inject::PointerOwnership::Idle,
            prewarm_effects: crate::PrewarmEffects::NONE,
            terminal_loss: crate::render::loss_latch::TerminalLoss::new(crate::GpuLossPolicy::Recover, None)
                .lost_reason("its GPU device was lost"),
            frame_latency: None,
            wide_color: false,
            wide_color_blend: crate::WideColorBlend::Linear,
            vsync: true,
            keyboard_dispatch: crate::KeyboardDispatch::Batched,
            pointer_dispatch: crate::PointerDispatch::Batched,
            frame_hold: Default::default(),
            on_materials: None,
            requested_renderer: crate::RendererKind::Gpu,
            #[cfg(target_os = "windows")]
            cpu_layered_failed: false,
            compositor_override_logged: false,
            #[cfg(target_os = "windows")]
            cpu: None,
            last_work_area: None,
            pending_layer: layer_configure::PendingLayer::default(),
            wayland_resize: sizing::WaylandResize::Ready,
            sizing: sizing::SizingConfig::default(),
            wayland_layer: wayland_layer::WaylandLayerConfig::default(),
            key_hold: keys::KeyHold::default(),
            after_hidden: after_hidden::AfterHiddenState::default(),
            after_presented: crate::frame::after_presented::AfterPresentedTracker::default(),
            activation_tokens: requests::ActivationTokens::default(),
            outside_namespace: None,
            outside_all_outputs: false,
            outside_layer: None,
            outside_hole_frame: crate::OutsideHoleFrame::Catcher,
            wayland_surface: crate::WaylandSurface::Layer,
            outside_area: None,
            closed: false,
            #[cfg(test)]
            layer_frame_pending: false,
            #[cfg(test)]
            test_window_backing: false,
            #[cfg(test)]
            test_window_drags: 0,
            #[cfg(test)]
            test_activation_source: None,
        }
    }

    pub(super) fn availability_code(a: Availability) -> u8 {
        match a {
            Availability::Unknown => 0,
            Availability::Available => 1,
            Availability::Unavailable => 2,
        }
    }

    /// Synchronizes `self.outside_area` to the live or pending Wayland layer surface while shown.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    pub(super) fn sync_layer_outside(&mut self) {
        if self.outside_namespace.is_none() {
            return;
        }
        let area = self.presence.shown().then(|| self.outside_area.clone()).flatten();
        let layer = match self.surface.live_mut() {
            Some(Live { backing: Backing::Layer(layer), .. }) => Some(&mut **layer),
            _ => self.pending_layer.layer_mut(),
        };
        if let Some(layer) = layer {
            layer.set_outside(area);
            let supported = layer.supports_outside();
            crate::sync::lock_unpoisoned(&self.shared.native).1.outside = if supported {
                OverlaySupport::Supported
            } else {
                OverlaySupport::Unsupported
            };
        }
    }

    /// Delivers a caught outside press to `OverlaySpec::outside`'s callback.
    #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub(super) fn deliver_outside_press(&mut self, app: &mut dyn OverlayApp, button: crate::PointerButton) {
        if !app.notify_outside_press(button) {
            return;
        }
        let close = matches!(app.rt_mut().shell_request.take(), Some(crate::el::Shell::Close));
        self.clipboard.flush_core(app.rt_mut());
        self.open_popup(app);
        app.rt_mut().schedule_pending_wakes();
        self.take_window_requests(app.rt_mut());
        if close {
            self.hide(app);
            return;
        }
        self.dirty = true;
        self.release_frame_hold();
    }

    /// Silent availability store (used on `Drop` so dropping never invokes user callbacks).
    pub(super) fn set_availability(&self, a: Availability) {
        self.shared.availability.store(Self::availability_code(a), Ordering::Release);
    }

    pub(super) fn accent_changed(&mut self, rt: &mut RuntimeCore, accent: crate::SystemAccent) {
        if accent == rt.system_accent() { return; }
        rt.set_system_accent(accent);
        self.dirty = true;
    }

    pub(super) fn scroll_bars_changed(&mut self, rt: &mut RuntimeCore, bars: crate::platform::scroll_bars::SystemScrollBars) {
        if bars == rt.system_scroll_bars_state() { return; }
        rt.set_system_scroll_bars_state(bars);
        self.dirty = true;
    }

    pub(super) fn theme_changed(&mut self, rt: &mut RuntimeCore, dark: bool) {
        self.dark = dark;
        rt.set_system_dark(dark);
        self.sync_window_backdrop(rt, true);
        self.dirty = true;
    }

    /// Synchronizes the overlay's OS system backdrop and updates `Cx::window_backdrop()`.
    /// When `WindowBackdrop::None` has never been activated on this `HWND`, makes zero DWM calls.
    pub(super) fn sync_window_backdrop(&mut self, rt: &mut RuntimeCore, force_reapply: bool) {
        #[cfg(target_os = "windows")]
        {
            if self.cpu.is_some() {
                let inputs = cpu::cpu_backdrop_inputs(
                    self.window_backdrop,
                    crate::platform::win32::dark_mode::windows_build(),
                );
                let supported = crate::platform::win32::backdrop::windows_supported_mask(inputs);
                rt.set_window_backdrop(crate::WindowBackdrop::None);
                rt.set_window_backdrop_supported_mask(supported);
                if rt.stale() { self.dirty = true; }
                return;
            }
            let Some(live) = self.surface.live() else {
                rt.clear_window_backdrop();
                return;
            };
            let Some(window) = live.backing.window() else {
                rt.clear_window_backdrop();
                return;
            };
            let Some(hwnd) = crate::platform::win32::hwnd(window) else {
                rt.clear_window_backdrop();
                return;
            };
            let inputs = crate::platform::win32::backdrop::BackdropInputs {
                requested: self.window_backdrop,
                build: crate::platform::win32::dark_mode::windows_build(),
                transparent: true,
                swapchain: crate::render::Gpu::dx12_swapchain_kind(),
                alpha_mode: Some(live.config.alpha_mode),
                cpu_painter: false,
                device_type: self.gpu.as_ref().map(|gpu| gpu.adapter.get_info().device_type),
            };
            let supported = crate::platform::win32::backdrop::windows_supported_mask(inputs);
            let outcome = self.backdrop_tracker.sync(
                hwnd as isize,
                inputs,
                true,
                force_reapply,
                Some(self.dark),
                &mut crate::platform::win32::backdrop::RealBackdropSeam,
            );
            rt.set_window_backdrop(outcome.active);
            rt.set_window_backdrop_supported_mask(supported);
            if rt.stale() {
                self.dirty = true;
            }
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            let requested = self.window_backdrop;
            let Some(live) = self.surface.live_mut() else {
                rt.clear_wayland_backdrop();
                return;
            };
            let is_wayland_live = match &live.backing {
                Backing::Layer(layer) => layer.is_live(),
                Backing::Window(window) => toplevel::is_toplevel(window),
                #[cfg(x11)]
                Backing::Xwayland(_) => false,
            };
            if !is_wayland_live {
                if let Some(blur) = live.wayland_backdrop.as_mut() {
                    blur.mark_closed();
                }
                rt.clear_wayland_backdrop();
                return;
            }
            let alpha_mode = Some(live.config.alpha_mode);
            let translucent = live.config.alpha_mode != wgpu::CompositeAlphaMode::Opaque;
            // Bind the shared manager-only controller on translucent Wayland overlays before
            // Frame 1's view builds so `Cx::window_backdrop_supported(WindowBackdrop::Blur)`
            // and `El::system_material` blur mode are accurate on Frame 1. Never creates a
            // per-surface blur proxy until `WindowBackdrop::Blur` or an eligible material draw
            // is present.
            if live.wayland_backdrop.is_none() && translucent {
                live.wayland_backdrop = match &live.backing {
                    Backing::Layer(layer) => {
                        let (d, w) = layer.raw_handles();
                        crate::platform::wayland::backdrop::SurfaceBlur::from_raw_handles(d, w)
                    }
                    Backing::Window(window) => {
                        crate::platform::wayland::backdrop::SurfaceBlur::for_window(window)
                    }
                    #[cfg(x11)]
                    Backing::Xwayland(_) => None,
                };
            }
            if self.wayland_globals.is_none()
                && let Some(blur) = live.wayland_backdrop.as_ref()
            {
                self.wayland_globals = Some(blur.globals_handle());
            }
            let Some(blur) = live.wayland_backdrop.as_mut() else {
                rt.clear_wayland_backdrop();
                return;
            };
            let scale = if live.scale > 0.0 { live.scale } else { 1.0 };
            let region_spec = crate::platform::wayland::backdrop::region::RegionSpec::from_surface(
                (live.config.width, live.config.height),
                scale,
                0.0,
            );
            let outcome = blur.sync_backdrop(
                requested,
                true,
                alpha_mode,
                false,
                region_spec,
                rt.paint.wayland_material_blurs(),
                rt.paint.has_materials(),
                scale,
                true,
                force_reapply,
            );
            rt.set_window_backdrop(outcome.active);
            rt.set_window_backdrop_supported_mask(outcome.supported_mask);
            rt.set_wayland_blur_materials(outcome.material_blur_enabled);
            if rt.stale() || outcome.needs_commit {
                self.dirty = true;
            }
        }
        #[cfg(not(any(
            target_os = "windows",
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
        )))]
        {
            let _ = force_reapply;
            rt.set_window_backdrop(crate::WindowBackdrop::None);
        }
    }


    /// Wayland: dispatches queued runtime capability events on the shared display controller and
    /// re-syncs this overlay if `Capability::Blur` changed.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    pub(super) fn poll_wayland_backdrop(&mut self, rt: &mut RuntimeCore) {
        let changed = self
            .surface
            .live_mut()
            .and_then(|l| l.wayland_backdrop.as_mut())
            .is_some_and(|b| b.poll_capability_change());
        if changed {
            self.sync_window_backdrop(rt, false);
        }
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    pub(super) fn has_live_wayland_backdrop_watch(&self) -> bool {
        self.surface
            .live()
            .and_then(|l| l.wayland_backdrop.as_ref())
            .is_some_and(|b| b.needs_wake_on_read())
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    pub(super) fn has_pending_wayland_backdrop_events(&self) -> bool {
        self.surface
            .live()
            .and_then(|l| l.wayland_backdrop.as_ref())
            .is_some_and(|b| b.has_pending_events())
    }

    /// Moving the window under a still pointer (`place`, `set_placement`, a resize that keeps
    /// the far edge) keeps the runtime's pointer and a held drag in step, so a drag that moves
    /// its own overlay reports pointer travel. Hosts that place asynchronously catch up on the
    /// next pointer event.
    fn place_window(&mut self, rt: &mut RuntimeCore, event_loop: &ActiveEventLoop, window: &Window) {
        self.position_window(event_loop, window);
        // From the window itself: `window()` places it before it's live.
        self.sync_origin(rt, window);
        let Ok(origin) = window.outer_position() else { return };
        if let Some(before) = self.origin.replace(origin) && before != origin {
            let scale = window.scale_factor();
            let points = |a: i32, b: i32| (f64::from(a - b) / scale) as f32;
            rt.window_moved(points(origin.x, before.x), points(origin.y, before.y));
        }
    }

    /// Tells the runtime where the overlay's content is on screen (see `El::on_screen_layout`).
    fn sync_origin(&mut self, rt: &mut RuntimeCore, window: &Window) {
        rt.set_window_pixels(window.inner_position().ok().map(|p| (p.x, p.y)));
        if let Some(origin) = crate::window::screen_origin(window) { self.origin_moved(rt, origin); }
        self.publish_screen_transform(rt);
    }

    /// The overlay's live winit window, on either the GPU or Windows CPU layered path.
    pub(super) fn live_window(&self) -> Option<&Arc<Window>> {
        if let Some(window) = self.surface.live().and_then(|l| l.backing.window()) {
            return Some(window);
        }
        #[cfg(target_os = "windows")]
        if let Some(cpu) = &self.cpu {
            return Some(&cpu.window);
        }
        None
    }

    /// The overlay's live backing scale, on either the GPU or Windows CPU layered path.
    pub(super) fn live_scale(&self) -> Option<f32> {
        if let Some(live) = self.surface.live() {
            return Some(live.scale);
        }
        #[cfg(target_os = "windows")]
        if let Some(cpu) = &self.cpu {
            return Some(cpu.scale);
        }
        None
    }

    /// Whether this overlay currently has a live configured Wayland `zwlr_layer_surface_v1`.
    pub(super) fn has_live_wayland_layer_surface(&self) -> bool {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        return matches!(self.surface.live().map(|l| &l.backing), Some(Backing::Layer(_)));
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        false
    }

    /// Whether the overlay currently holds a live surface (GPU or Windows CPU layered).
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub(super) fn is_live(&self) -> bool {
        if self.surface.live().is_some() {
            return true;
        }
        #[cfg(target_os = "windows")]
        if self.cpu.is_some() {
            return true;
        }
        false
    }

    fn sync_live_origin(&mut self, rt: &mut RuntimeCore) {
        let Some(window) = self.live_window().cloned() else { return };
        self.sync_origin(rt, &window);
    }

    /// Hidden too, the moved rects wait in the queue and mark the overlay dirty, so a retained
    /// reveal steps once (`refresh_for_reveal_at`) and delivers them; only a drawing overlay
    /// turns the loop for them now.
    pub(super) fn origin_moved(&mut self, rt: &mut RuntimeCore, origin: (f32, f32)) {
        if !rt.set_window_origin(origin) { return; }
        self.dirty = true;
        if self.presence.drawing() { self.idle = false; }
    }

    fn position_window(&self, event_loop: &ActiveEventLoop, window: &Window) {
        #[cfg(target_os = "macos")]
        if let Some(panel) = &self.panel {
            panel.place_sized(self.at, &self.options, self.sizing.mode);
            return;
        }
        if let Some(p) = position(event_loop, self.at, &self.options) {
            window.set_outer_position(p);
        }
        #[cfg(x11)]
        if let Some(x11) = &self.x11 { x11.update_geometry(); }
    }

    /// Puts the window on screen without focusing it or activating the app.
    fn show_window(&mut self, app: &mut dyn OverlayApp, window: &Window, fade: Duration) {
        #[cfg(target_os = "macos")]
        if let Some(panel) = &self.panel {
            let _ = app;
            panel.show(fade);
            return;
        }
        let _ = fade;
        #[cfg(target_os = "windows")]
        {
            let _ = window;
            if let Some(native) = &mut self.native {
                match native.show() {
                    Ok(()) => {
                        let recovered = crate::sync::lock_unpoisoned(&self.shared.failure).take().is_some();
                        if recovered { self.set_availability_notify(app, Availability::Available); }
                    }
                    Err(error) => self.fail(app, error),
                }
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = app;
            window.set_visible(true);
        }
        #[cfg(x11)]
        if let Some(x11) = &self.x11 { x11.show(self.options.level); }
    }

    fn resized(&mut self, app: &mut dyn OverlayApp, event_loop: &ActiveEventLoop) {
        self.release_frame_hold();
        #[cfg(target_os = "windows")]
        if self.cpu.is_some() {
            self.resized_cpu(app, event_loop);
            return;
        }
        // A Wayland layer surface waiting for its initial configure updates placement and
        // commits without a GPU surface; its GPU surface is created once configured.
        if self.has_pending_layer() {
            self.resize_pending_layer();
            return;
        }
        // A parked window takes the size now; its surface is made at it.
        if let Some(Backing::Window(w)) = self.surface.parked() {
            let w = w.clone();
            let _size = w.request_inner_size(LogicalSize::new(self.at.size.0 as f64, self.at.size.1 as f64));
            if self.position_owner.is_managed() { self.place_window(app.rt_mut(), event_loop, &w); }
            else { self.sync_origin(app.rt_mut(), &w); }
            return;
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let mut commit_layer = false;
        let Some(live) = self.surface.live_mut() else { return };
        match &mut live.backing {
            Backing::Window(w) => {
                let _size = w.request_inner_size(LogicalSize::new(self.at.size.0 as f64, self.at.size.1 as f64));
            }
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            Backing::Layer(layer) => {
                self.wayland_resize.step(sizing::WaylandResizeEvent::Reset);
                layer.place(self.at);
                commit_layer = true;
            }
            #[cfg(x11)]
            Backing::Xwayland(_) => {
                self.place_xwayland(app, Some(event_loop));
                return;
            }
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if commit_layer {
            self.commit_live_layer();
        }
        if let Some(gpu) = self.gpu.clone()
            && let Some(live) = self.surface.live_mut()
        {
            let scale = live.scale;
            live.scale = 0.0;
            self.rescale(app, &gpu, scale);
        }
        if let Some(Backing::Window(w)) = self.surface.live().map(|l| &l.backing) {
            let w = w.clone();
            if self.position_owner.is_managed() { self.place_window(app.rt_mut(), event_loop, &w); }
            else {
                #[cfg(target_os = "macos")]
                if let Some(panel) = &self.panel { panel.resize(self.at.size); }
                self.sync_origin(app.rt_mut(), &w);
            }
            if let Some(gpu) = self.gpu.clone() { self.rescale(app, &gpu, crate::window::backing_scale(&w)); }
        }
    }

    fn resolve_size(&mut self, event_loop: &ActiveEventLoop) {
        let mode = self.effective_sizing_mode();
        let stretched = self.compositor_sized_axes();
        let at = Placement { size: self.canvas_size, ..self.at };
        #[cfg(target_os = "macos")]
        if mode.is_fixed() && !stretched.any() && let Some(rect) = self.panel.as_ref().map_or_else(|| crate::platform::macos::overlay_rect(at, &self.options), |panel| panel.rect(at, &self.options)) {
            self.at.size = (rect.size.width as f32, rect.size.height as f32);
            return;
        }
        if let Some(monitor) = monitor(event_loop, &self.options.display) {
            let area = if matches!(self.options.placement, Some(OverlayPlacement::FullScreen)) || stretched.any() {
                placement::monitor_logical_area(event_loop, &monitor)
            } else {
                let logical = monitor.size().to_logical::<f32>(monitor.scale_factor());
                (logical.width, logical.height)
            };
            let rect = sizing::local_rect_for(at, self.options.placement, area, mode);
            let mut next = (rect[2], rect[3]);
            if stretched.any() && !matches!(self.options.placement, Some(OverlayPlacement::FullScreen)) {
                let insets = wayland_layer::span_insets_for_placement(
                    self.at,
                    self.options.placement,
                    self.wayland_layer.span_insets,
                );
                let live_size = self.has_live_wayland_layer_surface().then_some(self.at.size);
                let base = wayland_layer::stretched_base_size(stretched, next, live_size, Some(area), insets);
                if stretched.width { next.0 = base.0; }
                if stretched.height { next.1 = base.1; }
            }
            self.at.size = next;
        }
    }

    #[cfg(any(target_os = "windows", x11))]
    fn follow_pointer(&mut self, app: &mut dyn OverlayApp, event_loop: &ActiveEventLoop, point: (i32, i32)) {
        if !self.position_owner.is_managed() || !self.options.follow_pointer { return; }
        self.move_to_pointer_display(app, event_loop, point);
    }

    /// The pointer in desktop pixels, read now, where an overlay may follow it.
    #[cfg(target_os = "windows")]
    fn sample_pointer(_: &ActiveEventLoop) -> Option<(i32, i32)> {
        crate::platform::win32::pointer_position()
    }

    #[cfg(x11)]
    fn sample_pointer(event_loop: &ActiveEventLoop) -> Option<(i32, i32)> {
        (!crate::window::is_wayland(event_loop)).then(crate::platform::x11::overlay::pointer_position).flatten()
    }

    #[cfg(not(any(target_os = "windows", x11)))]
    fn sample_pointer(_: &ActiveEventLoop) -> Option<(i32, i32)> {
        None
    }

    /// The display containing `point` when a window-backed `UnderPointer` overlay isn't on it.
    fn pointer_display_away(&self, event_loop: &ActiveEventLoop, point: (i32, i32)) -> Option<winit::monitor::MonitorHandle> {
        if self.options.display != DisplayTarget::UnderPointer { return None; }
        let window = self.live_window()?;
        event_loop.available_monitors().find(|m| {
            let (p, s) = (m.position(), m.size());
            point.0 >= p.x && point.1 >= p.y && i64::from(point.0) < i64::from(p.x) + i64::from(s.width)
                && i64::from(point.1) < i64::from(p.y) + i64::from(s.height)
        }).filter(|target| window.current_monitor().as_ref() != Some(target))
    }

    /// `refollow_pointer`'s check: the overlay moves once two checks in a row find the pointer
    /// on the same other display, so a pointer crossing back and forth over a display's edge
    /// doesn't flip it between them.
    fn refollow(&mut self, app: &mut dyn OverlayApp, event_loop: &ActiveEventLoop, point: (i32, i32)) {
        let away = self.pointer_display_away(event_loop, point);
        if away.is_some() && away == self.refollow_away {
            self.refollow_away = None;
            self.move_to_pointer_display(app, event_loop, point);
        } else {
            self.refollow_away = away;
        }
    }

    fn move_to_pointer_display(&mut self, app: &mut dyn OverlayApp, event_loop: &ActiveEventLoop, point: (i32, i32)) {
        if let Some(target) = self.pointer_display_away(event_loop, point) {
            // Pin the sampled target across size and position resolution, then resume following.
            self.options.display = DisplayTarget::Id(crate::DisplayId::from_monitor(target, crate::window::is_wayland(event_loop)));
            self.resolve_size(event_loop);
            self.resized(app, event_loop);
            self.options.display = DisplayTarget::UnderPointer;
        }
    }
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

/// A Windows overlay's alpha (255 opaque) at `now`, fading out linearly over `length` until `end`.
#[cfg(any(target_os = "windows", test))]
fn fade_alpha(end: Instant, length: Duration, now: Instant) -> u8 {
    if length.is_zero() { return 0; }
    let left = end.saturating_duration_since(now).as_secs_f64() / length.as_secs_f64();
    (left.clamp(0.0, 1.0) * 255.0).round() as u8
}
