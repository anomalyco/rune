//! Single-threaded browser shell. GPU initialization yields to the browser; winit owns
//! demand-driven rAF and its device-pixel-content-box ResizeObserver (with DPR fallback).
use crate::platform::web::app::WebAppExt as _;
use std::{cell::RefCell, rc::Rc, sync::{Arc, atomic::Ordering}, time::Duration};
use rune_window::{event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    platform::web::{EventLoopExtWebSys, WindowExtWebSys}, window::{Window, WindowId}};
use crate::{app::SharedCore, time::Instant};
use super::web_math;
use app::{PendingApp, WebApp};
use gpu::Draw;

mod app;
mod canvas;
mod cpu_canvas;
#[cfg(debug_assertions)]
mod dev_state;
mod draw;
mod drop;
mod file_dialog;
mod frame;
mod full_faces;
mod fullscreen;
mod gpu;
mod handler;
mod handover;
pub(crate) mod health;
mod input;
mod islands;
mod lifecycle;
mod location;
mod memory;
#[cfg(all(target_os = "unknown", feature = "web-video"))]
mod native_surfaces;
mod network;
mod page;
mod page_fonts;
mod panic_hook;
mod pipelines;
pub(crate) mod platform;
mod pointer_telemetry;
mod readback;
mod ready;
mod recovery;
pub(crate) mod service_worker;
mod setup;
mod static_snapshot;
mod surface;
pub mod wasm_worker;
mod web_images;
mod windows;
pub(crate) use rune_text::segmenter;
pub(crate) use memory::{sample_island_memory, sample_primary_memory};
pub(crate) use windows::notify_opened;
pub use crate::IslandHandle;
pub use crate::prefs::{StorageEstimate, storage_estimate, storage_persist, storage_persisted};
pub use islands::{IslandHost, JsIslandHandle, JsMountedIsland, mount_canvas, mount_island, mount_rune_island, register_island, register_json_island, register_value_island, unregister_island};
#[cfg(all(target_os = "unknown", feature = "web-video"))]
pub use native_surfaces::{WebSurfaceHandle, register_surface};
pub use static_snapshot::{clear_static_html, load_static_html, store_static_html};
pub use wasm_worker::{WasmWorker, WasmWorkerConfig, WasmWorkerError, WasmWorkerExports, WasmWorkerStatus, WireError, WireFrame, WireKind};
#[allow(unused_imports)]
pub(crate) use islands::{PendingIsland, pending_from_app as pending_island_from_app};
use setup::{error, error_with_options, text_probe, warn_native_window};

thread_local! {
    static INSETS: std::cell::Cell<[f32; 4]> = const { std::cell::Cell::new([0.0; 4]) };
    /// The largest viewport's height in CSS points (`100lvh`): a page's band is sized from it so
    /// a phone's toolbar coming and going never changes the band.
    static LARGE_VIEWPORT: std::cell::Cell<f32> = const { std::cell::Cell::new(0.0) };
    /// The page's primary pointer can't hover (CSS `(hover: none)`): a phone's or tablet's touch screen.
    static PRIMARY_POINTER: std::cell::Cell<PrimaryPointer> = const { std::cell::Cell::new(PrimaryPointer::Hover) };
}

pub(crate) fn safe_area() -> [f32; 4] { INSETS.get() }

/// The largest viewport's height in CSS points, or 0 before the browser has reported one.
pub(crate) fn large_viewport() -> f32 { LARGE_VIEWPORT.get() }

use web_math::platform_events::PrimaryPointer;

pub(crate) fn hover_none() -> bool { PRIMARY_POINTER.get() != PrimaryPointer::Hover }
pub(crate) fn touch_controls() -> bool { PRIMARY_POINTER.get() == PrimaryPointer::Touch }

/// Fetches the font at `url` now, for something about to draw in it (a terminal's face, say),
/// as `App::font_url_later` fetches its fonts after the first frame: every window takes it up
/// on its next frame once it arrives; until then text in its family sets in the slot's fallback.
/// Asked before the first frame, it waits for it. Each URL loads once.
pub fn font_url_now(url: &str) {
    full_faces::now(url);
}

pub use full_faces::{register_lazy_font, register_lazy_font_for, register_lazy_font_with};

/// Open an HTTP(S) or mail link in a new browser tab. Call from a user input handler;
/// browser popup policy applies. The new page receives no opener or referrer. An error when
/// no click or key press is active, as browsers block the tab then; a tab blocked otherwise
/// can't be seen, since the browser never hands back a tab opened without an opener.
pub fn open_url(url: &str) -> Result<(), String> {
    let url = crate::open_url::check(url).map_err(|e| e.to_string())?;
    match platform::open_link(&url) {
        Ok(true) => Ok(()),
        Ok(false) => Err("the browser blocks new tabs outside a click or key press".into()),
        Err(e) => Err(format!("{e:?}")),
    }
}

/// Open a link in this tab, as `Tx::open_url_same_tab` does: a link on the page's origin goes
/// to the app's `App::same_tab_router` first, and the browser loads it with `location.assign`
/// unless the router handled it. A link without a scheme (`/notes/42`) is relative to the page.
pub fn open_url_same_tab(url: &str) -> Result<(), String> {
    let url = crate::open_url::check_same_tab(url).map_err(|e| e.to_string())?;
    let resolved = platform::resolve_link(&url).map_err(|e| format!("{e:?}"))?;
    let href = resolved.get(0).as_string().unwrap_or_default();
    if resolved.get(1).is_truthy() && page::route(&href) {
        let synced = platform::sync_location();
        if !synced.is_empty() {
            page::sync_url(&synced);
        }
        return Ok(());
    }
    platform::assign_link(&href).map_err(|e| format!("{e:?}"))
}

/// The browser page's current URL (`window.location.href`), or `None` when unavailable.
///
/// Safe to call at startup (for example inside `App::init` for deep links) or outside a view.
/// Inside a view, prefer [`Cx::current_url`](crate::Cx::current_url), which stays synchronized
/// across `popstate`, `hashchange`, `Tx::push_url`, and `Tx::replace_url` and rebuilds views and
/// memos automatically.
pub fn current_url() -> Option<String> {
    let href = platform::current_url();
    (!href.is_empty()).then_some(href)
}

pub(crate) fn push_url_resolved(url: &str) -> Result<String, String> {
    let url = crate::open_url::check_history_url(url).map_err(|e| e.to_string())?;
    let href = platform::push_url(&url).map_err(|e| format!("{e:?}"))?;
    page::sync_url(&href);
    Ok(href)
}

pub(crate) fn replace_url_resolved(url: &str) -> Result<String, String> {
    let url = crate::open_url::check_history_url(url).map_err(|e| e.to_string())?;
    let href = platform::replace_url(&url).map_err(|e| format!("{e:?}"))?;
    page::sync_url(&href);
    Ok(href)
}

/// Pushes a same-origin URL onto browser history via `history.pushState` and synchronizes
/// [`Cx::current_url`](crate::Cx::current_url) without re-firing `App::on_url_change`.
/// Rejects malformed, non-HTTP(S), and cross-origin URLs cleanly (catching `SecurityError`).
pub fn push_url(url: &str) -> Result<(), String> {
    push_url_resolved(url).map(|_| ())
}

/// Replaces the current browser history entry with a same-origin URL via `history.replaceState`
/// and synchronizes [`Cx::current_url`](crate::Cx::current_url) without re-firing
/// `App::on_url_change`. Rejects malformed, non-HTTP(S), and cross-origin URLs cleanly (catching
/// `SecurityError`).
pub fn replace_url(url: &str) -> Result<(), String> {
    replace_url_resolved(url).map(|_| ())
}

/// Steps back one entry in browser history via `history.back()` (no-op when unavailable).
pub fn history_back() {
    platform::history_back();
}

/// Tears down all active Rune web apps, sibling islands, DOM/viewport/font/lifecycle/network
/// listeners, winit `ResizeObserver` / `IntersectionObserver` / input listeners, pending timers,
/// WebGPU watches, and surfaces on this page.
///
/// Safe to call multiple times (idempotent). Rune's `wasm32` panic hook also runs this teardown
/// automatically on fatal panics so restarting a fresh WebAssembly instance in place never leaves
/// observers or callbacks from the old instance firing.
pub fn shutdown() {
    panic_hook::run_shutdown();
}

/// Shared WebGPU device paired with a panic-time cleanup guard so fatal panics release the
/// browser's `GPUDevice` even while `Browser` or `Running` is borrowed on the active stack.
pub(super) struct SharedWebGpu {
    pub(super) gpu: crate::render::Gpu,
    _panic_cleanup: panic_hook::CleanupGuard,
}

impl SharedWebGpu {
    pub(super) fn new(gpu: crate::render::Gpu) -> Self {
        let _panic_cleanup = panic_hook::register_gpu_device(gpu.device.clone());
        Self { gpu, _panic_cleanup }
    }
}

impl std::ops::Deref for SharedWebGpu {
    type Target = crate::render::Gpu;
    fn deref(&self) -> &Self::Target {
        &self.gpu
    }
}

#[derive(Clone, Copy)]
enum Wake {
    /// The app's `font_url` fonts are in: the app starts (on the CPU, or with the GPU).
    Start,
    /// The GPU came, or couldn't.
    Ready,
    /// Time to see whether the page is quiet enough to start the GPU (`Browser::gpu_startup_due`).
    StartGpu(crate::machine::Attempt),
    /// A CPU-first WebGPU probe failed; defer WebGL2 fallback until quiet or stay on CPU.
    WebGpuFailed,
    /// Scheduled WebGPU device-loss recovery backoff expired (`Browser::on_webgpu_recover_due`).
    WebGpuRecover(crate::machine::Attempt),
    /// Async WebGPU device-loss re-acquisition answered (`Browser::on_webgpu_recovered`).
    WebGpuRecovered(crate::machine::Attempt),
    /// An async browser WebGPU error-scope check (`uber_check` or feature breaker) answered.
    GpuCheck,
    /// The empty-queue barrier after `Renderer::try_new` resolved (`HandoverEvent::Built`).
    HandoverBuilt,
    /// The initial empty-queue WebGL2 barrier timed out after active polling (`HandoverEvent::BuildTimeout`),
    /// tagged with `Gpu::device_key().as_u64()`.
    HandoverBuiltTimeout(u64),
    /// The hand-over GPU frame's `onSubmittedWorkDone` resolved (`HandoverEvent::GpuDone`).
    HandoverDone(crate::machine::Attempt),
    /// The hand-over `FINISH_LIMIT` timeout fired (`HandoverEvent::Tick`).
    HandoverTimeout(crate::machine::Attempt),
    App,
    /// A live value published: asks for a frame only while one is still pending.
    Live,
    /// A resize reconfigured the canvas, which clears it: draw now, before the browser paints.
    ResizeRedraw,
    /// Multi-canvas island lifecycle wake (mount queued islands, GPU/font ready, unmount/redraw).
    Islands,
    /// Shared-state group mutated `S`: invalidate and redraw sibling islands in this group.
    SyncGroup(u64),
    /// Deferred programmatic URL sync for hosts whose `Running` cell was borrowed during
    /// `push_url` / `replace_url`.
    SyncUrl,
    /// Microtask redraw for a specific resized island canvas.
    IslandResizeRedraw(WindowId),
    /// Single shared rAF-stall watchdog wake that promotes overdue armed canvases and re-syncs timers.
    SyncTimer,
    /// Dev-only in-page Wasm module swap teardown request (`window.__runeDevTeardown`).
    #[cfg(debug_assertions)]
    DevTeardown,
    /// Dev-only view rebuild after an in-place split-chunk hot swap (`window.__runeDevRebuild`).
    #[cfg(debug_assertions)]
    DevRebuild,
}

/// How a page's or island's frames start (`crate::window::WebStart`): on the CPU until
/// WebGPU/WebGL2 takes over (a full-window app under `CpuFirst::Auto`, the default, or
/// `CpuFirst::Gpu`, which also accepts software/fallback adapters), on the CPU only
/// (`CpuFirst::Only` on a full-window app, inline canvas, or web island), or on the GPU from the
/// first frame (`CpuFirst::Off`, a document page, or an inline canvas/island under `Auto`/`Gpu`).
/// `globalThis.RUNE_CPU_FIRST` (`"0"`/`"off"`, `"only"`, `"auto"`, `"gpu"`/`"prefer-gpu"`)
/// overrides `App::cpu_first` / `WebIsland::cpu_first` without a rebuild.
type Start = crate::window::WebStart;

fn cpu_first_asked() -> Option<String> {
    js_sys::Reflect::get(&js_sys::global(), &"RUNE_CPU_FIRST".into()).ok().and_then(|v| v.as_string())
}

fn run_erased(app: crate::platform::target_hooks::ErasedWebApp) -> Result<(), String> {
    panic_hook::install();
    ensure_target_host_hooks();
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    crate::time::install_browser_clock();
    match canvas::prepare_or_attach_inline(app)? {
        None => Ok(()),
        Some((app, primary_key, primary_canvas)) => {
            run_pending(PendingApp::from_erased(app, primary_key, primary_canvas)?)
        }
    }
}

fn report_island_error(canvas_id: &str, msg: &str) {
    let target_canvas = canvas::find_canvas_best_effort(canvas_id);
    error(msg, target_canvas.as_ref(), true, false);
}

/// Starts a shared browser event loop in island-only mode (no primary full-page app) when
/// `web::mount_island` is called before any `App::run`.
pub(super) fn spawn_island_host(first: islands::PendingIsland) -> Result<(), String> {
    panic_hook::install();
    ensure_target_host_hooks();
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    crate::time::install_browser_clock();
    #[cfg(any(feature = "web-audio", feature = "web-video"))]
    crate::render::runtime_hooks::enable_video_playback();
    let event_loop = EventLoop::<Wake>::with_user_event().build().map_err(|e| e.to_string())?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();
    let shared = Arc::new(SharedCore::default());
    let app_woken = crate::window::WakeGate::new();
    let islands = islands::IslandManager::new(None, None, false, true);
    islands.enqueue(first)?;
    islands.install_page_host(&proxy);
    page::set_url_wake(proxy.clone());
    page::occupy(quitting(&shared), None);
    let resize_redraw = frame::ResizeRedraw::new(proxy.clone());
    proxy.send_event(Wake::Islands).ok();
    event_loop.spawn_app(Browser { app: None, shared, app_woken, proxy, resize_redraw, window: None, embedded: true, document: false, transparent: false, click_through_empty: false, preserve_host_focus: false, owns_canvas: false,
        borrowed: page::Borrowed::default(), start: Start::GpuFirst, fonts: Rc::default(), pending: Rc::default(), running: Rc::default(),
        islands, shared_webgpu: None,
        gpu_loss_policy: crate::GpuLossPolicy::Recover, terminal: web_math::gpu_recovery::WebTerminal::Live,
        on_gpu_fallback: None, webgpu_recovery: (crate::machine::Seq::default(), web_math::gpu_recovery::WebGpuRecovery::default()),
        pending_webgpu_recovery: Rc::default(), lost: Rc::default(), webgl_watch: None, webgl_restored: Rc::default(), webgl_restoring: false, occluded: false, waiting: None,
        gpu_startup: (crate::machine::Seq::default(), web_math::GpuStartup::default()), webgpu_err: Rc::default(), prewarm_effects: crate::PrewarmEffects::NONE, panic_target: None, #[cfg(debug_assertions)] dev_teardown: None });
    Ok(())
}

fn run_pending(app: PendingApp) -> Result<(), String> {
    panic_hook::install();
    segmenter::install();
    text_probe();
    page::start(quitting(&app.shared), Box::new(move || spawn(app)))
}

fn quitting(shared: &Arc<SharedCore>) -> Box<dyn Fn() -> bool> {
    let shared = shared.clone();
    Box::new(move || shared.quitting.load(Ordering::Acquire))
}

fn spawn(mut app: PendingApp) -> Result<(), String> {
    if app.shared.quitting.load(Ordering::Acquire) { return Ok(()); }
    #[cfg(any(feature = "web-audio", feature = "web-video"))]
    crate::render::runtime_hooks::enable_video_playback();
    let event_loop = EventLoop::<Wake>::with_user_event().build().map_err(|e| e.to_string())?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();
    let shared = app.shared.clone();
    let app_woken = crate::window::WakeGate::new();
    let wake = proxy.clone();
    shared.connect(app_woken.waker(move || wake.send_event(Wake::App).is_ok()));
    let islands = islands::IslandManager::new(app.primary_registry_key.clone(), app.canvas.clone(), true, app.embedded);
    for extra in std::mem::take(&mut app.initial_windows) {
        islands.enqueue(extra)?;
    }
    windows::install_wake(&proxy);
    islands.install_page_host(&proxy);
    page::set_url_wake(proxy.clone());
    page::occupy(quitting(&shared), app.same_tab_router.take());
    let resize_redraw = frame::ResizeRedraw::new(proxy.clone());
    let running: Rc<RefCell<Option<Running>>> = Rc::default();
    let prewarm_effects = app.prewarm_effects;
    let panic_target = Some(panic_hook::register_target(app.canvas_id.clone(), None, shared.clone(), Rc::downgrade(&running)));
    #[cfg(debug_assertions)] let dev_teardown = Some(dev_state::install_teardown(proxy.clone()));
    event_loop.spawn_app(Browser { app: Some(app), shared, app_woken, proxy, resize_redraw, window: None, embedded: false, document: false, transparent: false, click_through_empty: false, preserve_host_focus: false, owns_canvas: true,
        borrowed: page::Borrowed::default(), start: Start::GpuFirst, fonts: Rc::default(), pending: Rc::default(), running,
        islands, shared_webgpu: None,
        gpu_loss_policy: crate::GpuLossPolicy::Recover, terminal: web_math::gpu_recovery::WebTerminal::Live,
        on_gpu_fallback: None, webgpu_recovery: (crate::machine::Seq::default(), web_math::gpu_recovery::WebGpuRecovery::default()),
        pending_webgpu_recovery: Rc::default(), lost: Rc::default(), webgl_watch: None, webgl_restored: Rc::default(), webgl_restoring: false, occluded: false, waiting: None,
        gpu_startup: (crate::machine::Seq::default(), web_math::GpuStartup::default()), webgpu_err: Rc::default(), prewarm_effects, panic_target, #[cfg(debug_assertions)] dev_teardown });
    Ok(())
}

struct Browser {
    app: Option<PendingApp>,
    shared: Arc<SharedCore>,
    app_woken: crate::window::WakeGate,
    proxy: EventLoopProxy<Wake>,
    resize_redraw: frame::ResizeRedraw,
    window: Option<Arc<Window>>,
    /// Inline in the page at its parent's width, rather than covering the viewport.
    embedded: bool,
    /// The app is the page (`App::web_document`): the browser scrolls it.
    document: bool,
    /// `WindowOptions::transparent`: transparent canvas composited over the page.
    transparent: bool,
    /// `App::click_through_empty`: pass pointer events over empty canvas regions through to host DOM.
    click_through_empty: bool,
    /// `App::preserve_host_focus`: keep host DOM keyboard focus until explicit focus entry into Rune.
    preserve_host_focus: bool,
    /// Rune made the canvas (no `App::canvas_id`), so it removes it when the app ends.
    owns_canvas: bool,
    borrowed: page::Borrowed,
    start: Start,
    /// The bytes of `App::font_url`'s fonts that loaded, once all have answered.
    fonts: Rc<RefCell<Option<Vec<Vec<u8>>>>>,
    /// The GPU, once the browser answered for it.
    pending: Rc<RefCell<Option<Result<gpu::ReadyGpu, String>>>>,
    running: Rc<RefCell<Option<Running>>>,
    islands: islands::IslandManager,
    /// Shared WebGPU device reused across sibling canvas surfaces; destroyed in `exiting`.
    shared_webgpu: Option<SharedWebGpu>,
    /// Configured `App::gpu_loss_policy`.
    gpu_loss_policy: crate::GpuLossPolicy,
    /// Resolved optional effect pipelines warmed asynchronously after WebGPU core handover.
    prewarm_effects: crate::PrewarmEffects,
    /// Permanently latched once `GpuLossPolicy::Terminal` sees a GPU failure, and whether its
    /// one-shot `AppSpec::poll` wake is still owed.
    terminal: web_math::gpu_recovery::WebTerminal,
    /// Configured `App::on_gpu_fallback` hook, run on permanent GPU fallback or exhausted recovery.
    on_gpu_fallback: Option<crate::app::OnGpuFallback>,
    /// Bounded WebGPU device-loss recovery state machine (`GpuLossPolicy::Recover`).
    webgpu_recovery: (crate::machine::Seq, web_math::gpu_recovery::WebGpuRecovery),
    /// Replacement WebGPU device answered by an async recovery probe, tagged with its `Attempt`.
    pending_webgpu_recovery: Rc<RefCell<Option<(crate::machine::Attempt, Result<gpu::ReadyGpu, String>)>>>,
    /// Why the browser lost the GPU device or WebGL2 context, until `lost_device` handles it.
    lost: Rc<RefCell<Option<gpu::Loss>>>,
    /// Active `webglcontextlost` / `webglcontextrestored` listeners once WebGL2 has run on the canvas.
    webgl_watch: Option<health::WebglWatch>,
    /// Set by `webglcontextrestored` until `maybe_restore_webgl` spawns a WebGL2 rebuild.
    webgl_restored: Rc<std::cell::Cell<bool>>,
    /// True while a WebGL2 rebuild after `webglcontextrestored` is in flight.
    webgl_restoring: bool,
    /// Latest `WindowEvent::Occluded` reported for the primary canvas, retained before `Running`
    /// starts so hidden/offscreen startup initializes `Running::raf_wake` as `Occluded`.
    occluded: bool,
    /// Absolute deadline the event loop was last told to wait for (`None`: none). Keyed on
    /// absolute `Instant` so sibling islands with distinct `wall_start` clocks never collide.
    waiting: Option<Instant>,
    /// For a page that starts on the CPU: schedules the early WebGPU probe and gates
    /// synchronous GPU / WebGL2 setup on a quiet window after non-ambient draws.
    gpu_startup: (crate::machine::Seq, web_math::GpuStartup),
    /// Error from a failed CPU-first WebGPU probe, kept for the combined error if WebGL2 fails too.
    webgpu_err: Rc<RefCell<Option<String>>>,
    /// Primary app registration for Rune's web panic hook; cleared on retire/exit.
    panic_target: Option<panic_hook::TargetGuard>,
    #[cfg(debug_assertions)]
    dev_teardown: Option<dev_state::TeardownGuard>,
}

struct Running {
    draw: Draw,
    app: Box<dyn WebApp>,
    shared: Arc<SharedCore>,
    proxy: EventLoopProxy<Wake>,
    resize_redraw: frame::ResizeRedraw,
    clock: crate::frame::clock::FrameClock,
    frame_cap: rune_present::pacing::frame_cap::FrameCap,
    rest: crate::window::Rest,
    rest_after: std::time::Duration,
    idle_surface_after: Option<std::time::Duration>,
    whole_frames: bool,
    idle_surface_config: web_math::idle_surface::WebIdleSurfaceConfig,
    idle_surface: web_math::idle_surface::IdleSurfaceState,
    suspended: bool,
    /// External host activity since the previous frame (`Untouched`, `ScrollOnly`, or `Full`).
    frame_touch: web_math::present::WebFrameTouch,
    /// Explicit rAF wake & occlusion pacing state (`Idle`, `Armed`, or `Occluded`).
    raf_wake: web_math::raf_wake::WebRafState,
    embedded: bool,
    document: bool,
    /// The first frame is on screen.
    presented: bool,
    /// A non-degradable `NeedsGpu` frame blocked CPU painting, so GPU takeover must not wait for
    /// `presented`.
    cpu_blocked_on_gpu: bool,
    /// What the GPU canvas currently shows, while nothing has invalidated it. A requested frame
    /// that would draw these same pixels skips acquiring a canvas texture and presenting.
    last_presented: Option<crate::window::Presented>,
    window_key: String,
    /// Persistent window handle shared with `on_ready` so `WindowHandle::residency()` and
    /// `WindowHandle::gpu_resource_usage()` reflect live web publications.
    window_handle: crate::WindowHandle,
    /// True when this `Running` owns destroying its GPU device on close (false for shared WebGPU).
    owns_gpu_device: bool,
    /// True when this `Running` shares its WebGPU device with sibling islands on the same host.
    shares_gpu_device: bool,
    /// Set once a device/context loss arrives so lost renderers never republish stale GPU bytes.
    gpu_device_lost: bool,
    /// `App::on_ready`, which runs once on Frame 0 presentation, a covered skip, or 1 s fallback.
    on_ready: Option<crate::app::OnWindow>,
    /// One-shot readiness latch mirroring native `FirstFrame`'s `OnReady` machine.
    first_ready: web_math::ready::WebFirstReady,
    /// Shared liveness flag cleared on close/quit/unmount so a queued `on_ready` task never runs.
    ready_alive: Rc<std::cell::Cell<bool>>,
    /// Whether an initial covered `AppSpec::poll` already ran before Frame 0 presented.
    initial_covered_polled: bool,
    /// `App::on_frame_encoded`'s reports: each drawn frame, numbered.
    frame_reports: crate::frame::encoded::FrameReports,
    observability: crate::frame::stage::HostObservability,
    /// `App::font_url_later`'s fonts, fetched once that first frame is presented.
    late_fonts: Vec<String>,
    /// The app's fonts, which the page takes as its own once that first frame is presented
    /// (`page_fonts`).
    fonts: &'static [&'static [u8]],
    /// Where the canvas was last put in the document (a page's band top), in points.
    band: Option<f32>,
    /// The canvas's size in physical pixels: the CPU paints at it, the GPU's surface is it.
    size: (u32, u32),
    cursor: crate::cursor::os::OsCursor,
    lifecycle: lifecycle::Guard,
    _network: network::Guard,
    #[cfg(debug_assertions)]
    _dev_state: Option<dev_state::Guard>,
    _font_watch: page_fonts::FontWatch,
    _location_watch: location::LocationWatch,
    _service_worker_watch: Option<service_worker::ServiceWorkerWatch>,
    panic_target: panic_hook::TargetRef,
    _gpu_panic_cleanup: Option<panic_hook::CleanupGuard>,
    _menus: crate::native_menu::MenuGuard,
    shortcuts: crate::shortcuts::Guard,
    input: input::Bridge,
    web_images: web_images::WebImagesSync,
    native_views: crate::native_view::web::NativeViews,
    clipboard: crate::clipboard::Client,
    frame_capture: crate::frame::capture::CaptureClient,
    in_canvas: windows::WebWindows,
    prewarm_shaders: Vec<crate::ShaderSpec>,
    quit_consent: lifecycle::WebQuitConsent,
    doc_scope: islands::DocScope,
    _memory: memory::Registration,
}

impl Running {
    /// Keeps the panic registry's WebGPU canvas marker and owned-device cleanup guard in sync
    /// with `self.draw`.
    pub(super) fn sync_gpu_panic_state(&mut self) {
        let is_webgpu = self.draw.gpu().is_some_and(|s| s.backend == rune_gpu::Backend::BrowserWebGpu);
        panic_hook::set_target_webgpu(self.panic_target.id, is_webgpu);
        self._gpu_panic_cleanup = self
            .owns_gpu_device
            .then(|| self.draw.gpu().map(|s| panic_hook::register_gpu_device(s.gpu.device.clone())))
            .flatten();
        self.sync_idle_surface_config();
    }

    fn on_page_hide(&mut self) {
        if self.lifecycle.should_flush_page_hide() {
            self.run_quit_flush();
        }
    }

    fn on_page_show(&mut self, persisted: bool) {
        self.lifecycle.on_page_show(persisted);
    }

    fn flush_on_quit(&mut self) {
        if self.lifecycle.should_flush_programmatic_quit() {
            self.run_quit_flush();
        }
    }

    fn run_quit_flush(&mut self) {
        let reason = self.quit_consent.quit_reason();
        self.app.run_on_quit_with_reason(reason);
        if let Some(&confirm) = self.app.rt_mut().host.confirm_leave.take_change() {
            self.lifecycle.set_confirm_leave(confirm);
        }
    }

    pub(super) fn apply_handle_quit_consent(&mut self, consent: crate::app::HandleQuitConsent) -> bool {
        self.quit_consent.apply_handle(consent, &mut *self.app)
    }

    pub(super) fn take_programmatic_quit(&mut self, after: crate::quit::After) -> bool {
        self.quit_consent.step_programmatic(after, &mut *self.app)
    }

    pub(super) fn take_quit_or_consent(&mut self) -> bool {
        let shell = self.app.rt_mut().shell_request.take();
        let consent = self.app.rt_mut().take_quit_consent();
        if let Some(shell) = shell {
            return match shell.after() {
                Some(after) => self.quit_consent.step_programmatic(after, &mut *self.app),
                None => true,
            };
        }
        match consent {
            Some(crate::quit::QuitConsentTx::Request { after, reason }) => {
                self.quit_consent.request_quit(reason, after, &mut *self.app)
            }
            Some(crate::quit::QuitConsentTx::Cancel) => {
                self.quit_consent.cancel();
                false
            }
            None => false,
        }
    }

    /// Ends the app or island: runs `App::on_quit` if not yet flushed, removes listeners off the
    /// page, marks `SharedCore` invisible only when `mark_invisible` is true (never when other
    /// mounted sibling islands still share it), then destroys any owned GPU device.
    fn close(mut self, mark_invisible: bool) {
        self.disarm_first_ready();
        self.flush_on_quit();
        self.teardown_handles(mark_invisible);
    }

    /// Earliest pending wake deadline in seconds since `rt.wall_start`, merging runtime timers
    /// and in-canvas subwindows.
    pub(in crate::platform::web) fn merged_wake_deadline(&self) -> Option<f64> {
        [self.app.rt().wake_deadline(), self.in_canvas.earliest_deadline()]
            .into_iter()
            .flatten()
            .min_by(f64::total_cmp)
    }

    /// Fatal panic teardown: detaches native views, presenter, subwindows, and all DOM listener
    /// guards without invoking `App::on_quit`, then destroys any owned GPU device.
    fn panic_teardown(self) {
        self.teardown_handles(true);
    }

    fn teardown_handles(mut self, mark_invisible: bool) {
        self.disarm_first_ready();
        self.quit_consent.reset();
        self.clear_gpu_residency(None);
        self.native_views.detach_all();
        self.in_canvas.shutdown();
        if mark_invisible {
            self.shared.set_visible(false);
            self.shared.close_host();
        }
        if let Some(side) = self.draw.gpu_mut() {
            let _ = gpu::unconfigure_surface(side);
        }
        let device = self.owns_gpu_device.then(|| self.draw.gpu().map(|side| side.gpu.device.clone())).flatten();
        drop(self);
        if let Some(device) = device { device.destroy(); }
    }
}

impl Browser {
    fn end(&self, event_loop: &ActiveEventLoop) {
        if let Ok(mut running) = self.running.try_borrow_mut() && let Some(r) = &mut *running {
            r.app.cancel_frame_captures(crate::CaptureError::WindowClosed);
            r.app.cancel_after_presented();
        }
        self.shared.quitting.store(true, Ordering::Release);
        self.shared.close_host();
        event_loop.exit();
    }

    /// Retires only the primary inline canvas when independent sibling islands are still alive,
    /// or exits the entire loop when no siblings remain.
    fn retire_primary_or_end(&mut self, event_loop: &ActiveEventLoop) {
        self.retire_primary_or_end_inner(event_loop, false);
    }

    /// Retires only the primary canvas (even when non-embedded) while healthy sibling islands are
    /// mounted so `shared_webgpu` stays intact, exiting the event loop only if no siblings remain.
    fn retire_primary_preserving_islands(&mut self, event_loop: &ActiveEventLoop) {
        self.retire_primary_or_end_inner(event_loop, true);
    }

    fn retire_primary_or_end_inner(&mut self, event_loop: &ActiveEventLoop, preserve_non_embedded: bool) {
        let primary_group = self.running.borrow().as_ref().and_then(|r| r.app.state_group());
        if let Some(group) = primary_group { self.islands.unmount_group(group); }
        self.islands.unmount_pending_for_shared(&self.shared);
        if self.islands.is_empty() || (!preserve_non_embedded && !self.embedded) {
            self.end(event_loop);
            return;
        }
        if let Some(mut r) = self.running.borrow_mut().take() {
            r.app.cancel_frame_captures(crate::CaptureError::WindowClosed);
            r.app.cancel_after_presented();
            r.close(true);
        }
        self.panic_target = None;
        self.occluded = false;
        if let Some(window) = self.window.take() && self.owns_canvas && let Some(canvas) = window.html_canvas() {
            canvas.remove();
        }
        std::mem::take(&mut self.borrowed).give_back();
        self.islands.retire_primary();
        if self.islands.should_exit_loop() {
            self.end(event_loop);
        }
    }

    /// Runs `covered_wake` on a hidden tab or suspended canvas (where browsers pause rAF or
    /// drawing skips), flushes requests and clipboard, and exits if a handler asked to quit.
    fn covered_wake(&mut self, event_loop: &ActiveEventLoop) {
        let Some(window) = self.window.as_ref() else { return };
        let should_end = if let Ok(mut running) = self.running.try_borrow_mut() && let Some(r) = &mut *running {
            let _island = r.panic_target.enter();
            let _phase = panic_hook::enter_phase(crate::PanicPhase::Poll);
            r.app.covered_wake();
            r.commit_requests(window);
            r.take_quit_or_consent()
        } else {
            false
        };
        if should_end { self.end(event_loop); }
    }
}

/// Runs `f` once `delay` has passed, from the page's timer, cancelling automatically on fatal
/// panic or `rune::web::shutdown()`.
fn after(delay: Duration, f: impl FnOnce() + 'static) {
    if panic_hook::is_panicked() {
        return;
    }
    let Some(window) = web_sys::window() else {
        return;
    };
    let cleanup_slot: Rc<std::cell::Cell<Option<panic_hook::CleanupGuard>>> = Rc::default();
    let cb_slot = Rc::clone(&cleanup_slot);
    let ms = delay.as_millis().min(i32::MAX as u128) as i32;
    if let Some(timer) = rune_core::time::web_timers::OneShotTimer::timeout(window.as_ref(), ms, move || {
        let _ = cb_slot.take();
        if !panic_hook::is_panicked() {
            f();
        }
    }) && timer.is_pending()
        && !panic_hook::is_panicked()
    {
        cleanup_slot.set(Some(panic_hook::register_cleanup(move || drop(timer))));
    }
}

/// Yields one browser macrotask (`setTimeout(0)`), letting the browser paint and handle input
/// before the next synchronous step runs.
async fn yield_turn() {
    sleep_turn(Duration::ZERO).await;
}

/// Waits `delay` on the browser's timer queue before resuming the async task, cancelling its
/// timer automatically on fatal panic or `rune::web::shutdown()`.
async fn sleep_turn(delay: Duration) {
    if panic_hook::is_panicked() {
        return;
    }
    let ms = delay.as_millis().min(i32::MAX as u128) as i32;
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        let Some(window) = web_sys::window() else {
            resolve.call0(&wasm_bindgen::JsValue::UNDEFINED).ok();
            return;
        };
        let cleanup_slot: Rc<std::cell::Cell<Option<panic_hook::CleanupGuard>>> = Rc::default();
        let cb_slot = Rc::clone(&cleanup_slot);
        let done = resolve.clone();
        match rune_core::time::web_timers::OneShotTimer::timeout(window.as_ref(), ms, move || {
            let _ = cb_slot.take();
            if !panic_hook::is_panicked() {
                done.call0(&wasm_bindgen::JsValue::UNDEFINED).ok();
            }
        }) {
            Some(timer) if timer.is_pending() && !panic_hook::is_panicked() => {
                cleanup_slot.set(Some(panic_hook::register_cleanup(move || drop(timer))));
            }
            Some(_) => {}
            None => {
                resolve.call0(&wasm_bindgen::JsValue::UNDEFINED).ok();
            }
        }
    });
    rune_core::web_promise::JsFuture::from(promise).await.ok();
}

/// Publishes `rune_render`'s companion web host services, `rune_transfer`'s web file bridges, and
/// the `wasm32` callbacks in `platform::target_hooks`.
///
/// Companion hook tables are published strictly before `TargetHostHooks` so no reader observes
/// `TargetHostHooks` while `rune_render` or `rune_transfer` lacks its web hooks.
pub(crate) fn ensure_target_host_hooks() {
    crate::ensure_el_hooks();
    health::ensure_web_host_services();
    platform::register_web_file_ops();
    platform::register_file_handle_ops();
    crate::platform::target_hooks::register(crate::platform::target_hooks::TargetHostHooks {
        web_sample_primary_memory: sample_primary_memory,
        web_sample_island_memory: sample_island_memory,
        web_notify_opened: notify_opened,
        web_system_hour_cycle: platform::system_hour_cycle,
        web_preferred_languages: platform::preferred_languages,
        web_object_url: platform::object_url,
        web_revoke_url: platform::revoke_url,
        web_set_cursor: platform::set_cursor,
        web_push_owned_scopes: health::push_owned_scopes,
        web_device_summary: health::summary,
        web_restore_webgpu: health::restore_webgpu,
        web_current_url: current_url,
        web_push_url_resolved: push_url_resolved,
        web_replace_url_resolved: replace_url_resolved,
        web_safe_area: safe_area,
        web_hover_none: hover_none,
        web_touch_controls: touch_controls,
        web_run_app: run_erased,
        web_report_island_error: report_island_error,
        web_read_clipboard: platform::read_clipboard,
        web_write_clipboard: platform::write_clipboard,
        web_write_clipboard_image: platform::write_clipboard_image,
        web_claim_picked_file: platform::claim_picked_file,
        web_attach_native_view: platform::attach_native_view,
        web_sync_native_views: platform::sync_native_views,
        web_focus_native_view: platform::focus_native_view,
        web_has_native_view_focus: platform::has_native_view_focus,
        web_detach_native_views: platform::detach_native_views,
        web_open_url: open_url,
        web_open_url_same_tab: open_url_same_tab,
        web_print_pdf: platform::print_pdf,
        web_print_html: platform::print_html,
        web_print_rgba_pages: platform::print_rgba_pages,
        #[cfg(debug_assertions)]
        web_take_dev_state: dev_state::take_stored,
    });
}
