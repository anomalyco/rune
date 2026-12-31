//! Non-generic native window host, wrapping a type-erased [`WindowApp`].

use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Weak};

use winit::keyboard::ModifiersState;

use super::file_drop::FileDrop;
use super::handle::WindowHandle;
use super::state::{Life, ReopenState, Rest};
use super::surface::Win;
use super::{WakeGate, sync_screen_origin_core};
use crate::frame::clock::FrameClock;
use crate::frame::surface_stats::SurfaceMeter;
use crate::render::{Gpu, Renderer};
use crate::runtime::Waker;
use crate::time::Instant;
use crate::app::{Args, Chrome};
use crate::windows::WindowOptions;

#[doc(hidden)] pub mod after_presented;
#[doc(hidden)] pub mod any_host;
#[doc(hidden)] pub mod app;
#[doc(hidden)] pub mod create;
#[doc(hidden)] pub mod draw;
#[doc(hidden)] pub mod events;
#[doc(hidden)] pub mod frame_apply;
#[doc(hidden)] pub mod gpu_loss;
#[doc(hidden)] pub mod hidden_surface;
#[doc(hidden)] pub mod init;
#[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
#[doc(hidden)] pub mod inspect;
#[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
#[doc(hidden)] pub mod inspect_state;
#[doc(hidden)] pub mod lifecycle;
#[doc(hidden)] pub mod minimized_gpu;
#[doc(hidden)] pub mod opacity;
#[doc(hidden)] pub mod render;
#[doc(hidden)] pub mod shared;
#[doc(hidden)] pub mod shell_requests;
pub(crate) mod stall_present;
#[doc(hidden)] pub mod stepping;
#[doc(hidden)] pub mod tooling_hooks;
#[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
#[doc(hidden)] pub mod window_script;


#[doc(hidden)] pub use app::{CompositorFrame, WindowApp};
use init::{HostInit, HostWaker};

/// The only parts of `AppSpec<S>` the window host reads after construction.
#[derive(Clone, Debug)]
#[doc(hidden)] pub struct SpecGeometry {
    pub title: Cow<'static, str>,
    pub size: (f32, f32),
    pub min_size: Option<(f32, f32)>,
}

#[doc(hidden)] pub struct Host {
    /// The app's waker ran and its event isn't handled yet (`WakeEvent::App`): work it brought (a
    /// streamed token, a tool's result) may already be readable, so no frame is loop-only until
    /// the event's `drain` has polled it.
    #[doc(hidden)] pub app_woken: WakeGate,
    /// `App::chrome`, as the app set it (`chrome::frame_chrome` lays a titlebar over it).
    #[doc(hidden)] pub chrome: Chrome,
    /// `App::titlebar`, unless the window is borderless.
    #[doc(hidden)] pub titlebar: Option<crate::Titlebar>,
    #[doc(hidden)] pub options: WindowOptions,
    /// Explicit logical outer position (`App::logical_position`, `WindowHandle::set_logical_position`).
    #[doc(hidden)] pub logical_position: Option<(f64, f64)>,
    /// Centre the window on its screen at initial creation (`App::centered`).
    #[doc(hidden)] pub centered: bool,
    #[doc(hidden)] pub placement: Option<crate::windows::PlaceRequest>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[doc(hidden)] pub macos_window: crate::MacWindowOptions,
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    #[doc(hidden)] pub windows_window: crate::WindowsWindowOptions,
    #[cfg_attr(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")), allow(dead_code))]
    #[doc(hidden)] pub linux_window: crate::LinuxWindowOptions,
    #[cfg_attr(not(any(target_os = "windows", target_os = "macos")), allow(dead_code))]
    #[doc(hidden)] pub exclude_from_capture: Option<bool>,
    /// Per-window native color scheme (`App::color_scheme`, `Tx::set_color_scheme`,
    /// `WindowHandle::set_color_scheme`), retained across native window recreation.
    #[doc(hidden)] pub color_scheme: crate::ColorScheme,
    /// Requested whole-window system backdrop (`App::window_backdrop`, `Tx::set_window_backdrop`,
    /// `WindowHandle::set_window_backdrop`), retained across native window recreation.
    #[doc(hidden)] pub window_backdrop: crate::WindowBackdrop,
    /// Pending automatic opaque -> transparent switch triggered by `set_window_backdrop` while a
    /// `CpuFirst` window was still waiting for background GPU handover.
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux")), allow(dead_code))]
    #[doc(hidden)] pub backdrop_wants_transparent: bool,
    /// `true` only while `Host::recreate_for_transparency` calls `try_create`, so Windows holds
    /// its cloak with DWM transitions suppressed and X11 keeps the replacement window unmapped
    /// until its first frame lands.
    #[cfg_attr(not(any(target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
    #[doc(hidden)] pub recreating_for_transparency: bool,
    /// Windows transparent-window fallback onto `CpuPainter` after GPU startup or surface recovery
    /// fails (recreates the `HWND` without `WS_EX_NOREDIRECTIONBITMAP`).
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub transparent_cpu_fallback: crate::window::host::create::recovery::TransparentCpuFallback,
    /// Fixed edge or corner for programmatic/content resizes (`App::resize_anchor`,
    /// `Tx::set_resize_anchor`, `WindowHandle::set_resize_anchor`), retained across recreation.
    #[doc(hidden)] pub resize_anchor: crate::ResizeAnchor,
    /// Content aspect ratio (`App::aspect_ratio`, `Tx::set_window_aspect_ratio`,
    /// `WindowHandle::set_aspect_ratio`), retained across native window recreation.
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub aspect_ratio: Option<(f32, f32)>,
    /// Optional swap-chain frame latency (`App::frame_latency`, honoured on macOS, Windows, and desktop Unix/Linux).
    #[doc(hidden)] pub frame_latency: Option<u32>,
    /// Opt-in wide-color extended-range sRGB surface (`App::wide_color`).
    #[doc(hidden)] pub wide_color: bool,
    /// Blending transfer space for wide-color surfaces (`App::wide_color_blend`).
    #[doc(hidden)] pub wide_color_blend: crate::WideColorBlend,
    /// Drawable storage format for wide-color surfaces (`App::wide_color_depth`).
    #[doc(hidden)] pub wide_color_depth: crate::WideColorDepth,
    /// Swap-chain vsync on desktop platforms (`App::vsync`, default `true`).
    #[doc(hidden)] pub vsync: bool,
    /// Explicit swap-chain presentation mode override (`App::present_mode`, default `None`).
    #[doc(hidden)] pub present_mode: Option<rune_gpu::PresentMode>,
    /// Per-window opt-in lifting Apple Silicon's default `8 MiB` retained-damage cap.
    #[doc(hidden)] pub retain_large_damage: bool,
    /// Optional per-window `El::cache` offscreen layer budget override in bytes.
    #[doc(hidden)] pub layer_cache_budget: Option<u64>,
    /// Last winit theme applied to the live `self.win`, avoiding redundant `set_theme` calls.
    #[doc(hidden)] pub applied_theme: Option<winit::window::Theme>,
    #[doc(hidden)] pub native_handle: WindowHandle,
    #[doc(hidden)] pub hooks: super::geometry::WindowHooks,
    #[doc(hidden)] pub frame_reports: crate::frame::encoded::FrameReports,
    #[doc(hidden)] pub observability: crate::frame::stage::HostObservability,
    #[doc(hidden)] pub gpu_telemetry: Option<Box<draw::gpu_telemetry::WindowGpuTelemetry>>,
    #[doc(hidden)] pub frame_presented: crate::frame::presented::FramePresentReports,
    #[doc(hidden)] pub after_presented: crate::frame::after_presented::AfterPresentedTracker,
    #[doc(hidden)] pub wake: Waker,
    #[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
    #[doc(hidden)] pub pacing_config: PacingConfig,
    /// Shown, hidden or closed for good; `win` holds the window while it has one.
    #[doc(hidden)] pub life: Life,
    /// Index of this host in `Windows::hosts`.
    #[doc(hidden)] pub slot: usize,
    /// False for windows `App::window` added: they live as long as the loop, never keep it.
    #[doc(hidden)] pub keeps_loop: bool,
    #[doc(hidden)] pub geometry: SpecGeometry,
    /// The last sample `App::on_window_geometry` heard.
    #[doc(hidden)] pub geometry_watch: super::geometry::GeometryWatch,
    /// Coalesced dirty watcher for `App::on_placement`.
    #[doc(hidden)] pub placement_watch: super::placement::PlacementWatch,
    /// Frame-paced coalesced watcher for display EDR headroom (`Cx::edr_headroom`, `App::on_edr_headroom`).
    #[doc(hidden)] pub edr_watch: super::displays::edr::EdrWatch,
    #[doc(hidden)] pub args: Args,
    #[doc(hidden)] pub keep_running: bool,
    /// True for windows opened dynamically (`open_window` / `open_shared_window`): a failed first
    /// create always finishes the host and frees its key, even when `keep_running` is set.
    #[doc(hidden)] pub dynamic: bool,
    /// What the window still owes after its first frame (`post_frame`).
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub chores: super::win32::post_frame::Chores,
    /// What a macOS window still owes after its first launch frame flushes (`mac_post_frame`).
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub mac_chores: create::MacPostFrameChores,
    /// Its close ends the app (`Windows::window_event`): the last window of a fast-exiting app.
    #[doc(hidden)] pub ends_app: bool,
    /// `on_close` already ran for a non-`keep_running` close (including a last-main-window close
    /// kept visible for `on_quit_cleanup`), so `terminate` must not invoke `on_close` again.
    #[doc(hidden)] pub closed_for_quit_cleanup: bool,
    /// True after this primary window retired while keep-alive shared peer windows continue.
    #[doc(hidden)] pub retired_app_owner: bool,
    /// Keeps the owner app's live shared peer count raised while this keep-alive peer lives.
    #[doc(hidden)] pub peer_guard: Option<crate::app::shared_runtime::SharedPeerGuard>,
    /// Whether a turn is inside `App::turn_scope` now.
    #[doc(hidden)] pub turn: any_host::Turn,
    /// Per-turn accessibility gating and `FrameStage::A11y` attribution state.
    #[doc(hidden)] pub a11y_turn: events::A11yTurnState,
    /// Its place among the windows receiving links (`App::on_open_url`) and files (`App::on_open_files`).
    #[doc(hidden)] pub _incoming: super::shell_hooks::IncomingListeners,
    #[doc(hidden)] pub release_gpu: bool,
    /// On macOS, `release_gpu_when_closed` waits for a pending native full-screen exit to finish
    /// ordering the window out before dropping `self.win`.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub pending_fullscreen_release: bool,
    #[doc(hidden)] pub release_gpu_minimized: Option<std::time::Duration>,
    #[doc(hidden)] pub minimized_gpu: minimized_gpu::MinimizedGpu,
    #[doc(hidden)] pub minimized_gpu_seq: crate::machine::Seq,
    #[doc(hidden)] pub release_surface_hidden: Option<std::time::Duration>,
    #[doc(hidden)] pub hidden_surface: hidden_surface::HiddenSurface,
    #[doc(hidden)] pub hidden_surface_seq: crate::machine::Seq,
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    #[doc(hidden)] pub cpu_first: crate::CpuFirst,
    #[doc(hidden)] pub keyboard_dispatch: crate::KeyboardDispatch,
    #[doc(hidden)] pub pointer_dispatch: crate::PointerDispatch,
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    #[doc(hidden)] pub resize_sync: crate::ResizeSync,
    /// Per-window terminal GPU-loss state (`App::gpu_loss_policy`).
    #[doc(hidden)] pub terminal_loss: crate::render::loss_latch::TerminalLoss,
    /// Per-window one-shot device-loss wake guard under `GpuLossPolicy::Recover` (drops before `gpu`).
    #[doc(hidden)] pub recover_wake: gpu_loss::RecoverLossWake,
    #[doc(hidden)] pub prewarm_effects: crate::PrewarmEffects,
    #[doc(hidden)] pub prewarm_shaders: Vec<crate::ShaderSpec>,
    #[doc(hidden)] pub open_at_start: bool,
    /// `App::float_on_open`: each window maps at a fixed size, then takes its own limits.
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    #[doc(hidden)] pub float_on_open: bool,
    /// `App::app_id`: per-window Wayland `app_id` / X11 `WM_CLASS` override; falls back to `rune::set_app_id`.
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    #[doc(hidden)] pub app_id: Option<String>,
    /// `App::flash_wait`: bounded Wayland wait for `flash(true)` before programmatic close/quit.
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    #[doc(hidden)] pub flash_wait: Option<std::time::Duration>,
    /// Deferred programmatic close waiting for an in-flight Wayland `flash(true)` confirmation.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub deferred_flash_close: crate::platform::wayland::flash::CloseDefer,
    #[doc(hidden)] pub transient: crate::window::spec::TransientSpec,
    /// `App::open_inactive`: the first open leaves focus where it is.
    #[doc(hidden)] pub open_inactive: bool,
    /// Opening mode (`App::maximized`, `App::full_screen`) and restored frame across recreation.
    #[doc(hidden)] pub reopen: ReopenState,
    #[doc(hidden)] pub shared: Arc<crate::app::SharedCore>,
    #[doc(hidden)] pub overlay_defaults: crate::overlay::OverlayDefaults,
    #[doc(hidden)] pub shortcuts: super::shell_hooks::ShortcutsGuard,
    #[doc(hidden)] pub menus: crate::overlay::runtime_hooks::shell_presenters::MenuGuard,
    #[doc(hidden)] pub popup: crate::overlay::runtime_hooks::shell_presenters::PopupMenuSlot,
    #[doc(hidden)] pub file_dialog: crate::overlay::runtime_hooks::shell_presenters::FileDialogSlot,
    #[doc(hidden)] pub app: Box<dyn WindowApp>,
    /// Before `win` and `gpu`: fields drop in order, and the trace waits for the window's last
    /// present times.
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    #[doc(hidden)] pub trace: Option<tooling_hooks::TraceHandle>,
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    #[doc(hidden)] pub trace_start: Option<Instant>,
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    #[doc(hidden)] pub trace_frames: usize,
    /// `--window-script`: the script this window replays (`window_script`).
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    #[doc(hidden)] pub window_script: Option<window_script::WindowScript>,
    /// `--inspect-socket`: per-window synthetic pointer anchor and optional virtual clock.
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    #[doc(hidden)] pub inspect: inspect_state::HostInspectState,
    #[doc(hidden)] pub meter: SurfaceMeter,
    /// Before `win`: drops and releases the platform hold (including Wayland `zwp_idle_inhibitor_v1`) before `Win` drops.
    #[doc(hidden)] pub idle_inhibit: crate::platform::idle_inhibit::IdleInhibit,
    /// Before `win`: drops and releases any active shortcut grab, hook, tap, or Wayland inhibitor before `Win` drops.
    #[doc(hidden)] pub shortcuts_inhibit: crate::platform::shortcuts_inhibit::ShortcutsInhibit,
    /// Last `keyboard_layout_generation()` observed by this window once keycaps are read.
    #[doc(hidden)] pub keyboard_layout_gen: Option<u64>,
    /// Before `win` and `gpu`: joins the off-thread spatial-node redraw worker and drops its
    /// `MetalSurfaceLease` before the surface or GPU device drops.
    #[cfg_attr(not(all(target_os = "macos", feature = "metal-backend", not(feature = "test-gpu-noop"))), allow(dead_code))]
    pub(crate) stall_present: stall_present::StallPresent,
    #[doc(hidden)] pub win: Option<Win>,
    #[doc(hidden)] pub gpu: Option<(Arc<Gpu>, Renderer)>,
    /// Parked `(Arc<Gpu>, Renderer)` kept across `release_gpu_when_closed` while a live sibling
    /// still owns the shared `Gpu`, avoiding D3D12 PSO recompilation and handle churn on reopen.
    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    #[doc(hidden)] pub parked_gpu: Option<(Arc<Gpu>, Renderer)>,
    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    #[doc(hidden)] pub parked_gpu_policy_epoch: u64,
    #[doc(hidden)] pub initial_gpu: Option<Arc<Gpu>>,
    #[doc(hidden)] pub gpu_pool: Rc<RefCell<Weak<Gpu>>>,
    /// A window has shown before: the next one opens settled.
    #[doc(hidden)] pub shown: bool,
    /// Why the first window couldn't be created when this host won't stay alive without one.
    #[doc(hidden)] pub startup_error: Option<String>,
    #[doc(hidden)] pub started: bool,
    #[doc(hidden)] pub clock: FrameClock,
    #[doc(hidden)] pub idle: bool,
    /// Re-entrancy guard held across `Host::draw_with`.
    #[doc(hidden)] pub in_draw: bool,
    /// Re-entrancy guard held across macOS synchronous non-live-resize transaction draws.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub in_sync_resize_draw: bool,
    /// Non-blocking redraw hold armed by `Tx::hold_frame` while waiting for an off-thread reply.
    #[doc(hidden)] pub frame_hold: super::state::FrameHoldState,
    /// One-shot initial presentation hold (`WindowOptions::defer_first_present`).
    #[doc(hidden)] pub first_present: super::state::FirstPresentHold,
    /// Whether the renderer holds what it gives back at rest (`rest`).
    #[doc(hidden)] pub rest: Rest,
    /// Per-window idle-rest delay (`App::rest_after`, defaulting to `rest::REST_AFTER`).
    #[doc(hidden)] pub rest_after: std::time::Duration,
    /// What the GPU still has in flight after a give-back at rest (`give_back`), retired on later
    /// turns without waiting on the UI thread.
    #[doc(hidden)] pub retire: super::retire::Retire,
    /// True once `Host::release_gpu_for_drop` has drained this host's GPU slots and detached its
    /// terminal loss latch, keeping the immediately following `Drop for Host` idempotent.
    #[doc(hidden)] pub gpu_dropped: bool,
    #[doc(hidden)] pub mods: ModifiersState,
    #[doc(hidden)] pub control_click: bool,
    #[doc(hidden)] pub files: FileDrop,
    #[doc(hidden)] pub clipboard: crate::overlay::runtime_hooks::shell_presenters::ClipboardSlot,
    #[doc(hidden)] pub frame_capture: crate::frame::capture::CaptureClient,
    #[doc(hidden)] pub subtree_readbacks: crate::render::subtree_readback::SubtreeReadbackQueue,
    #[doc(hidden)] pub secure_input: crate::input::secure_input::SecureInput,
    #[doc(hidden)] pub ime: crate::input::host_events::ImeSync,
    /// While a new window's first frame is drawn: its text input starts once that frame is with
    /// the window server, not inside it. On macOS, allowing the IME for a window of the app in
    /// front (one started from the Dock) loads AppKit's text input services: about 15,000 µs.
    #[doc(hidden)] pub ime_waits: bool,
    /// macOS, while a new window's first frame is drawn: its display link is made once that
    /// frame is with the window server. The frame is drawn at once, unpaced, and making the
    /// link asks the window server three times (about 2,000 µs).
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub pacing_waits: bool,
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    #[doc(hidden)] pub wayland: bool,
    /// The frame moving or jumping to where a handler asked (`stepping::FrameMove`).
    #[doc(hidden)] pub frame_move: Option<stepping::FrameMove>,
    /// Whole-window opacity state machine (`Tx::set_window_opacity`, `WindowHandle::set_opacity`, `bind_opacity`).
    #[doc(hidden)] pub opacity: super::opacity::WindowOpacity,
    /// Whether the native window's cursor hit-test is currently suppressed by `opacity == 0.0`.
    #[doc(hidden)] pub opacity_zero_hittest: bool,
    /// Present times of every window this host opens while tracing.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub present_log: Option<Arc<crate::frame::present_time::metal::Log>>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[doc(hidden)] pub frame_wake: Waker,
}

impl Host {
    /// Notes live user input reaching this window so an opt-in `App::ambient_fps` or
    /// `App::unfocused_fps` cap lifts immediately on the next display refresh and active
    /// `FrameEncoded::input_to_frame` consumers track per-window dispatch latency.
    #[doc(hidden)] pub fn note_input(&mut self, at: Instant) {
        #[cfg(target_os = "macos")]
        if let Some(w) = &mut self.win
            && let Some(pacing) = &mut w.native.pacing
        {
            pacing.note_input(at);
        }
        #[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        if let Some(w) = &mut self.win {
            w.note_frame_cap_input(at);
        }
        self.frame_reports.note_input_dispatch(at);
    }

    /// Calls [`Self::note_input`] with `crate::time::now()` only when desktop display pacing or an
    /// active frame-report consumer needs the timestamp (avoiding extra clock reads when off).
    #[doc(hidden)] pub fn note_input_now(&mut self) {
        #[cfg(target_os = "windows")]
        if let Some(w) = &self.win {
            let mut pace = w.native.settle_pace.get();
            if pace.unchanged_cooldown_until.is_some() {
                pace.clear_unchanged_cooldown();
                w.native.settle_pace.set(pace);
            }
        }
        #[cfg(target_os = "macos")]
        let needs_pacing = self.win.as_ref().is_some_and(|w| w.native.pacing.is_some());
        #[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        let needs_pacing = self.win.as_ref().is_some_and(Win::frame_cap_enabled);
        #[cfg(not(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))))]
        let needs_pacing = false;
        if needs_pacing || self.frame_reports.wants_input_clock() {
            self.note_input(crate::time::now());
        } else {
            self.frame_reports.clear_input();
        }
    }

    /// Next wake deadline for a Windows/Linux redraw deferred by `ambient_fps` or `unfocused_fps`,
    /// or `None` while hidden, covered, minimized, or uncapped.
    #[doc(hidden)] pub fn frame_cap_deadline(&self, now: Instant) -> Option<Instant> {
        #[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        return self
            .shown_win()
            .filter(|w| self.life.uncovered() && !w.minimized())
            .and_then(|w| w.frame_cap_deadline(now));
        #[cfg(not(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
        { let _ = now; None }
    }

    /// Submits any Windows/Linux redraw whose `ambient_fps` / `unfocused_fps` deadline elapsed.
    #[doc(hidden)] pub fn flush_due_frame_cap(&mut self, now: Instant) {
        #[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        if self.life.shown() && self.life.uncovered() && let Some(w) = self.win.as_mut() && !w.minimized() {
            w.flush_due_frame_cap(now);
        }
        #[cfg(not(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
        let _ = now;
    }

    /// Records a presented visible frame for Windows/Linux `FrameCap` pacing.
    #[doc(hidden)] pub fn note_desktop_frame_presented(&self, frame_start: Instant, submitted: Instant) {
        #[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        if let Some(w) = &self.win { w.note_desktop_frame_presented(frame_start, submitted); }
        #[cfg(not(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
        let _ = (frame_start, submitted);
    }

    /// Updates focus state on Windows/Linux `FrameCap`, waking any deferred redraw on focus gain.
    #[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    #[doc(hidden)] pub fn set_desktop_frame_cap_focused(&mut self, focused: bool) {
        self.pacing_config.focused = focused;
        if let Some(w) = &mut self.win {
            w.set_frame_cap_focused(focused);
        }
    }

    /// Arms one-shot bypass of Windows/Linux `FrameCap` on queued user input.
    #[doc(hidden)] pub fn request_queued_input_redraw(&self) {
        if let Some(w) = self.shown_win() {
            #[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
            w.arm_frame_cap_urgent();
            w.request_redraw();
        }
    }

    /// Tells the runtime where the window's content is on screen, drawing a frame when that
    /// moves an `El::on_screen_layout` element.
    #[doc(hidden)] pub fn sync_origin(&mut self) {
        let Some(w) = &self.win else { return };
        if sync_screen_origin_core(self.app.rt_mut(), &w.window) {
            w.request_redraw();
        }
    }

    /// Captures the live native window's state and restored bounds into `self.reopen` so a
    /// window recreated after hide/release or Wayland unmapping opens the same way. Skips
    /// hidden/unopened windows and unconfigured Wayland windows before their first frame.
    #[doc(hidden)] pub fn record_live_window_state(&mut self) {
        let Some(w) = self.shown_win() else { return };
        if self.wayland && !w.first_frame.notified() { return; }
        let allow_position = self.placement.is_none() && !self.wayland;
        let track_size = !self.app.rt().host.fit_height();
        self.reopen.record_live(
            w.live_state(self.wayland),
            super::state::reopen::use_physical_size(self.wayland),
            allow_position,
            track_size,
        );
    }

    /// Effective CPU-first policy for this window, with `RUNE_CPU_FIRST` taking precedence over
    /// `App::cpu_first` / `WindowSpec::cpu_first`.
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    #[doc(hidden)] pub fn effective_cpu_first(&self) -> crate::CpuFirst {
        self.cpu_first.effective()
    }

    /// Effective Windows drag-resize sync policy for this window, with `RUNE_RESIZE_SYNC` taking
    /// precedence over `App::resize_sync` / `WindowSpec::resize_sync`.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn resize_sync_enabled(&self) -> bool {
        self.resize_sync.effective().is_enabled()
    }

    /// Publishes what `AppHandle::is_visible` and `is_minimized` report.
    #[doc(hidden)] pub fn publish(&self) {
        let visible = self.life.shown() && self.win.is_some();
        self.shared.set_visible(visible);
        self.native_handle.set_shown(visible);
    }

    /// Whether this host currently holds a parked `(Arc<Gpu>, Renderer)` ready for reopen.
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    #[doc(hidden)] pub fn has_parked_gpu(&self) -> bool {
        self.parked_gpu.is_some()
    }

    /// Whether `self.gpu_pool` currently upgrades to the same live `Gpu` instance.
    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    #[doc(hidden)] pub fn gpu_pool_matches(&self, gpu: &Arc<Gpu>) -> bool {
        self.gpu_pool
            .borrow()
            .upgrade()
            .is_some_and(|pooled| !pooled.is_lost() && Arc::ptr_eq(&pooled, gpu))
    }

    /// Drops `self.parked_gpu` if the device is lost, the host is terminal-latched, `gpu_pool`
    /// rotated or cleared, or no live sibling still holds the shared `Gpu`.
    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    #[doc(hidden)] pub fn evict_stale_parked_gpu(&mut self) {
        let current_epoch = crate::gpu::selector::policy_epoch();
        let stale = self.parked_gpu.as_ref().is_some_and(|(gpu, _)| {
            gpu.is_lost()
                || self.gpu_loss_failed()
                || crate::gpu::selector::is_policy_epoch_stale(self.parked_gpu_policy_epoch, gpu.policy_epoch(), current_epoch)
                || Arc::strong_count(gpu) <= 1
                || !self.gpu_pool_matches(gpu)
        });
        if stale {
            self.parked_gpu = None;
            self.parked_gpu_policy_epoch = 0;
        }
    }

    /// Takes a valid parked `(Arc<Gpu>, Renderer)` for instant reuse on reopen, dropping it if stale.
    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    #[doc(hidden)] pub fn take_valid_parked_gpu(&mut self) -> Option<(Arc<Gpu>, Renderer)> {
        self.evict_stale_parked_gpu();
        self.parked_gpu_policy_epoch = 0;
        self.parked_gpu.take()
    }

    #[inline]
    #[doc(hidden)] pub fn is_tracing(&self) -> bool {
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        { self.trace.is_some() || self.args.trace.is_some() }
        #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
        { false }
    }

    #[inline]
    #[doc(hidden)] pub fn has_trace_frames(&self) -> bool {
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        { self.trace.is_some() && self.args.frames.is_some() }
        #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
        { false }
    }

    #[inline]
    #[doc(hidden)] pub fn settle_trace_presents(&mut self) {
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        if let Some(trace) = &mut self.trace {
            trace.settle_presents(crate::frame::present_time::SETTLE);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn clear_trace(&mut self) {
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        { self.trace = None; }
    }

    #[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(unused_variables))]
    #[doc(hidden)] pub fn open_trace_if_needed(&mut self, now: Instant) {
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        {
            let Some(path) = &self.args.trace else { return };
            if self.trace.is_some() { return; }
            let Some(l) = self.win.as_ref() else { return };
            let hz = draw::display_hz(l).unwrap_or(60.0);
            #[cfg(target_os = "macos")]
            let present = if l.native.present.is_some() {
                self.present_log
                    .clone()
                    .map(|log| (log as Arc<dyn crate::frame::present_time::Source>, now))
            } else {
                None
            };
            let rt = self.app.rt_mut();
            let Some(trace) = tooling_hooks::open_trace(tooling_hooks::TraceOpen {
                path,
                size: rt.viewport,
                fps: hz,
                scale: rt.env.scale,
                all: self.args.trace_all,
                #[cfg(target_os = "macos")]
                present,
                surface: self.meter.shared(),
                app_stats: rt.host.app_stats,
            }) else {
                return;
            };
            self.trace = Some(trace);
            self.trace_start = Some(now);
            rt.scene.store_mut().audit_retargets(true);
        }
    }

    /// Records one traced frame; returns `true` when `--frames` finished the run.
    #[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(unused_variables))]
    #[doc(hidden)] pub fn record_trace_frame(
        &mut self,
        now: Instant,
        submitted: Instant,
        target: Option<Instant>,
        drawable: Option<u64>,
    ) -> bool {
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        {
            let Some(trace) = self.trace.as_mut() else { return false };
            let hz = self.win.as_ref().and_then(draw::display_hz);
            let target_ms = target.zip(self.trace_start).map(|(target, start)| crate::frame::present_time::ms_since(start, target));
            // A frame count keeps the trace redrawing while idle, as below.
            let continuous = !self.idle || self.args.frames.is_some();
            let timing = tooling_hooks::TraceFrameTiming { target_ms, drawable, continuous, hz };
            trace.frame_timed(
                self.app.rt_mut(),
                submitted.saturating_duration_since(self.trace_start.unwrap_or(now)).as_secs_f64() * 1000.0,
                now.elapsed().as_secs_f64() * 1000.0,
                timing,
            );
            self.trace_frames += 1;
            if self.args.frames.is_some_and(|n| self.trace_frames >= n) {
                // While the window still shows its last frames.
                trace.settle_presents(crate::frame::present_time::SETTLE);
                self.idle_inhibit.release();
                self.release_shortcuts_inhibit();
                self.finish_host();
                return true;
            }
            false
        }
        #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
        { false }
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    #[inline]
    #[doc(hidden)] pub fn has_window_script(&self) -> bool {
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        { self.window_script.is_some() }
        #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
        { false }
    }

    #[inline]
    #[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(unused_variables))]
    #[doc(hidden)] pub fn start_window_script(&mut self, now: Instant) {
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        if let Some(script) = &mut self.window_script { script.start(now); }
    }

    #[inline]
    #[doc(hidden)] pub fn window_script_next_at(&self) -> Option<Instant> {
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        { self.window_script.as_ref().and_then(|s| s.next_at()) }
        #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
        { None }
    }

    #[inline]
    #[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(unused_variables))]
    #[doc(hidden)] pub fn maybe_replay_window_script(&mut self, now: Instant) {
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        if self.window_script.is_some() { self.replay_window_script(now); }
    }

    #[inline]
    #[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(unused_variables))]
    #[doc(hidden)] pub fn drops_window_script_event(&self, event: &winit::event::WindowEvent) -> bool {
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        { window_script::drops(self.window_script.is_some(), event) }
        #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
        { false }
    }

    #[inline]
    #[doc(hidden)] pub fn virtual_clock_enabled(&self) -> bool {
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        { self.inspect.virtual_clock_enabled() }
        #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
        { false }
    }

    #[inline]
    #[doc(hidden)] pub fn take_virtual_dt(&mut self) -> Option<f64> {
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        { self.inspect.take_virtual_dt() }
        #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
        { None }
    }

    #[inline]
    #[doc(hidden)] pub fn has_pending_virtual_dt(&self) -> bool {
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        { self.inspect.has_pending_virtual_dt() }
        #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
        { false }
    }
}

/// Per-window desktop pacing configuration carried across window/link creation and retry.
#[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct PacingConfig {
    #[doc(hidden)] pub ambient_period: Option<std::time::Duration>,
    #[doc(hidden)] pub unfocused_period: Option<std::time::Duration>,
    #[doc(hidden)] pub focused: bool,
}

#[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
impl PacingConfig {
    #[doc(hidden)] pub fn frame_cap(self) -> crate::window::frame_cap::FrameCap {
        crate::window::frame_cap::FrameCap::new(self.ambient_period, self.unfocused_period, self.focused)
    }
}

#[cfg(target_os = "macos")]
impl PacingConfig {
    #[doc(hidden)] pub fn apply(
        self,
        pacing: crate::platform::display_link::DisplayLink,
    ) -> crate::platform::display_link::DisplayLink {
        pacing
            .with_ambient_period(self.ambient_period)
            .with_unfocused_period(self.unfocused_period)
            .with_focused(self.focused)
    }
}

/// `setup`'s waker: `AppHandle::wake`, so a drain that also holds updates that changed nothing
/// still polls and redraws for it.
#[doc(hidden)] pub fn setup_waker(shared: &Arc<crate::app::SharedCore>) -> Waker {
    let shared = shared.clone();
    Arc::new(move || shared.wake_app())
}
