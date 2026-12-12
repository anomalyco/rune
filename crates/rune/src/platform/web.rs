//! Single-threaded browser shell. GPU initialization yields to the browser; winit owns
//! demand-driven rAF and its device-pixel-content-box ResizeObserver (with DPR fallback).
use std::{cell::RefCell, rc::Rc, sync::{Arc, atomic::Ordering}, time::Duration};
use wasm_bindgen::JsCast;
use winit::{event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    platform::web::{EventLoopExtWebSys, WindowExtWebSys}, window::{Window, WindowId}};
use crate::{App, Env, app::SharedCore, time::Instant};
use super::web_math;
use app::{PendingApp, TypedWebApp, WebApp};
use gpu::Draw;

mod app;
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
#[cfg(all(target_os = "unknown", feature = "web-video"))]
mod native_surfaces;
mod network;
mod page;
mod page_fonts;
mod panic_hook;
mod pipelines;
pub(crate) mod platform;
mod pointer_telemetry;
mod present;
mod readback;
mod recovery;
mod rest;
mod static_snapshot;
mod surface;
pub mod wasm_worker;
mod web_images;
mod windows;
pub(crate) use rune_text::segmenter;
pub(crate) use windows::notify_opened;
pub use crate::IslandHandle;
pub use crate::prefs::{StorageEstimate, storage_estimate, storage_persist, storage_persisted};
pub use islands::mount_island;
#[cfg(all(target_os = "unknown", feature = "web-video"))]
pub use native_surfaces::{WebSurfaceHandle, register_surface};
pub use static_snapshot::{clear_static_html, load_static_html, store_static_html};
pub use wasm_worker::{WasmWorker, WasmWorkerConfig, WasmWorkerError, WasmWorkerExports, WasmWorkerStatus, WireError, WireFrame, WireKind};
pub(crate) use islands::{PendingIsland, pending_from_app as pending_island_from_app};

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
    /// Re-evaluates `about_to_wait` / `ControlFlow` after a raw DOM hide without mutating app state.
    SyncTimer,
}

/// How a page's frames start (`crate::window::WebStart`): on the CPU until WebGPU/WebGL2 takes
/// over (a full-window app under `CpuFirst::Auto`, the default, or `CpuFirst::Gpu`, which also
/// accepts software/fallback adapters), on the CPU only (`CpuFirst::Only`), or on the GPU from
/// the first frame (`CpuFirst::Off`, or a document or inline canvas). `globalThis.RUNE_CPU_FIRST`
/// (`"0"`/`"off"`, `"only"`, `"auto"`, `"gpu"`/`"prefer-gpu"`) overrides `App::cpu_first` without
/// a rebuild.
type Start = crate::window::WebStart;

fn cpu_first_asked() -> Option<String> {
    js_sys::Reflect::get(&js_sys::global(), &"RUNE_CPU_FIRST".into()).ok().and_then(|v| v.as_string())
}

pub(crate) fn run<S: 'static>(app: App<S>) -> Result<(), String> {
    panic_hook::install();
    if app.web_inline() && !app.web_document && page::can_attach_inline(app.canvas_id.as_deref(), true, false)? {
        let canvas_id = app.canvas_id.clone().expect("inline canvas_id");
        let control = crate::app::IslandControl::new(canvas_id.clone());
        let pending = islands::pending_from_app(canvas_id.clone(), canvas_id, app, control, true)?;
        if let Ok(res) = page::try_attach_island(pending) {
            return res;
        }
        return Err("failed to attach inline island to active web event loop".into());
    }
    run_pending(TypedWebApp::pending(app)?)
}

/// Starts a shared browser event loop in island-only mode (no primary full-page app) when
/// `web::mount_island` is called before any `App::run`.
pub(super) fn spawn_island_host(first: islands::PendingIsland) -> Result<(), String> {
    panic_hook::install();
    #[cfg(feature = "web-video")]
    crate::video::enable_playback();
    let event_loop = EventLoop::<Wake>::with_user_event().build().map_err(|e| e.to_string())?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();
    let shared = Arc::new(SharedCore::default());
    let app_woken = crate::window::WakeGate::new();
    let islands = islands::IslandManager::new(None, false, true);
    islands.enqueue(first)?;
    islands.install_page_host(&proxy);
    page::set_url_wake(proxy.clone());
    page::occupy(quitting(&shared), None);
    let resize_redraw = frame::ResizeRedraw::new(proxy.clone());
    proxy.send_event(Wake::Islands).ok();
    event_loop.spawn_app(Browser { app: None, shared, app_woken, proxy, resize_redraw, window: None, embedded: true, document: false, transparent: false, click_through_empty: false, preserve_host_focus: false, whole_frames: false, owns_canvas: false,
        borrowed: page::Borrowed::default(), start: Start::GpuFirst, fonts: Rc::default(), pending: Rc::default(), running: Rc::default(),
        islands, shared_webgpu: None,
        gpu_loss_policy: crate::GpuLossPolicy::Recover, terminal: web_math::gpu_recovery::WebTerminal::Live,
        on_gpu_fallback: None, webgpu_recovery: (crate::machine::Seq::default(), web_math::gpu_recovery::WebGpuRecovery::default()),
        pending_webgpu_recovery: Rc::default(), lost: Rc::default(), webgl_watch: None, webgl_restored: Rc::default(), webgl_restoring: false, occluded: false, waiting: None,
        gpu_startup: (crate::machine::Seq::default(), web_math::GpuStartup::default()), webgpu_err: Rc::default(), panic_target: None });
    Ok(())
}

fn run_pending(app: PendingApp) -> Result<(), String> {
    panic_hook::install();
    segmenter::install();
    text_probe();
    page::start(quitting(&app.shared), Box::new(move || spawn(app)))
}

/// For a measuring harness that sets `globalThis.__runeTextProbe` before the module runs:
/// `globalThis.__runeLines(text, size, weight, width)` gives the UTF-16 offsets where Rune starts
/// each line of `text` in the sans family (points), to compare with the browser's own lines.
fn text_probe() {
    let global = js_sys::global();
    if !js_sys::Reflect::get(&global, &"__runeTextProbe".into()).is_ok_and(|v| v.is_truthy()) { return; }
    let lines = wasm_bindgen::closure::Closure::<dyn Fn(String, f32, f32, f32) -> Vec<u32>>::new(|text: String, size: f32, weight: f32, width: f32| {
        crate::text::line_starts(&text, size, weight, width).into_iter().map(|b| text[..b].encode_utf16().count() as u32).collect::<Vec<u32>>()
    });
    js_sys::Reflect::set(&global, &"__runeLines".into(), lines.as_ref()).ok();
    lines.forget();
}

fn quitting(shared: &Arc<SharedCore>) -> Box<dyn Fn() -> bool> {
    let shared = shared.clone();
    Box::new(move || shared.quitting.load(Ordering::Acquire))
}

fn spawn(mut app: PendingApp) -> Result<(), String> {
    if app.shared.quitting.load(Ordering::Acquire) { return Ok(()); }
    #[cfg(feature = "web-video")]
    crate::video::enable_playback();
    let event_loop = EventLoop::<Wake>::with_user_event().build().map_err(|e| e.to_string())?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();
    let shared = app.shared.clone();
    let app_woken = crate::window::WakeGate::new();
    let wake = proxy.clone();
    shared.connect(app_woken.waker(move || wake.send_event(Wake::App).is_ok()));
    let islands = islands::IslandManager::new(app.canvas_id.clone(), true, app.embedded);
    for extra in std::mem::take(&mut app.initial_windows) {
        islands.enqueue(extra)?;
    }
    windows::install_wake(&proxy);
    islands.install_page_host(&proxy);
    page::set_url_wake(proxy.clone());
    page::occupy(quitting(&shared), app.same_tab_router.take());
    let resize_redraw = frame::ResizeRedraw::new(proxy.clone());
    let running: Rc<RefCell<Option<Running>>> = Rc::default();
    let panic_target = Some(panic_hook::register_target(true, None, shared.clone(), Rc::downgrade(&running)));
    event_loop.spawn_app(Browser { app: Some(app), shared, app_woken, proxy, resize_redraw, window: None, embedded: false, document: false, transparent: false, click_through_empty: false, preserve_host_focus: false, whole_frames: false, owns_canvas: true,
        borrowed: page::Borrowed::default(), start: Start::GpuFirst, fonts: Rc::default(), pending: Rc::default(), running,
        islands, shared_webgpu: None,
        gpu_loss_policy: crate::GpuLossPolicy::Recover, terminal: web_math::gpu_recovery::WebTerminal::Live,
        on_gpu_fallback: None, webgpu_recovery: (crate::machine::Seq::default(), web_math::gpu_recovery::WebGpuRecovery::default()),
        pending_webgpu_recovery: Rc::default(), lost: Rc::default(), webgl_watch: None, webgl_restored: Rc::default(), webgl_restoring: false, occluded: false, waiting: None,
        gpu_startup: (crate::machine::Seq::default(), web_math::GpuStartup::default()), webgpu_err: Rc::default(), panic_target });
    Ok(())
}

fn warn_native_window(requests: &crate::app::WindowRequests) {
    if requests.window.as_ref().is_some_and(|r| !matches!(r, crate::app::WindowRequest::Open(_) | crate::app::WindowRequest::Show))
        || requests.position.is_some() || requests.place.is_some() || requests.activation == Some(crate::app::Activation::Minimize) {
        web_sys::console::warn_1(&"Native window management is ignored on web.".into());
    }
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
    /// `App::whole_frames`: always draw whole frames instead of maintaining a retained `"last frame"` texture.
    whole_frames: bool,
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
    shared_webgpu: Option<crate::render::Gpu>,
    /// Configured `App::gpu_loss_policy`.
    gpu_loss_policy: crate::GpuLossPolicy,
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
}

struct Running {
    draw: Draw,
    app: Box<dyn WebApp>,
    shared: Arc<SharedCore>,
    proxy: EventLoopProxy<Wake>,
    clock: crate::frame::clock::FrameClock,
    suspended: bool,
    /// External host activity since the previous frame (`Untouched`, `ScrollOnly`, or `Full`).
    frame_touch: web_math::present::WebFrameTouch,
    /// Explicit rAF wake & occlusion pacing state (`Idle`, `Armed`, or `Occluded`).
    raf_wake: web_math::raf_wake::WebRafState,
    /// Visible-idle rest (`10 s`) and sustained active-trim (`30 s`) state machine for this canvas.
    rest: crate::window::Rest,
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
    /// True when this `Running` owns destroying its GPU device on close (false for shared WebGPU).
    owns_gpu_device: bool,
    /// `App::on_ready`, which runs once that first frame is presented, as a window's does.
    on_ready: Option<crate::app::OnWindow>,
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
    _menus: crate::native_menu::MenuGuard,
    shortcuts: crate::shortcuts::Guard,
    input: input::Bridge,
    web_images: web_images::WebImagesSync,
    native_views: crate::native_view::web::NativeViews,
    clipboard: crate::clipboard::Client,
    frame_capture: crate::frame::capture::CaptureClient,
    in_canvas: windows::WebWindows,
    prewarm_shaders: Vec<crate::ShaderSpec>,
}

impl Running {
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
        self.app.run_on_quit();
        if let Some(&confirm) = self.app.rt_mut().host.confirm_leave.take_change() {
            self.lifecycle.set_confirm_leave(confirm);
        }
    }

    /// Ends the app: runs `App::on_quit` if not yet flushed, removes listeners off the page,
    /// then destroys the GPU device, which the WebGPU backend doesn't destroy on drop.
    fn close(mut self) {
        self.flush_on_quit();
        self.native_views.detach_all();
        self.shutdown_retained_present();
        self.in_canvas.shutdown();
        self.shared.set_visible(false);
        let device = self.owns_gpu_device.then(|| self.draw.gpu().map(|side| side.gpu.device.clone())).flatten();
        drop(self);
        if let Some(device) = device { device.destroy(); }
    }
}

/// Reports `message` to the console, and on screen in a `<pre data-rune-error>` unless the app is
/// a `web_document` with `--html` static HTML (`[data-rune-static]`). Fatal GPU fallback paths use
/// [`error_with_options`] to also suppress the overlay when the host handles `runegpufallback` or
/// `App::on_gpu_fallback`.
fn error(message: &str, target: Option<&web_sys::HtmlCanvasElement>, embedded: bool, document: bool) {
    error_with_options(message, target, embedded, document, false, false, false, false);
}

#[allow(clippy::too_many_arguments)]
fn error_with_options(
    message: &str,
    target: Option<&web_sys::HtmlCanvasElement>,
    embedded: bool,
    document: bool,
    fallback_prevented: bool,
    canvas_hidden_before: bool,
    canvas_hidden_after: bool,
    quitting: bool,
) {
    web_sys::console::error_1(&message.into());
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else { return };
    let has_static_html = document && doc.query_selector("[data-rune-static]").ok().flatten().is_some();
    if !web_math::gpu_recovery::should_show_error_overlay(web_math::gpu_recovery::ErrorOverlayContext {
        document,
        has_static_html,
        fallback_prevented,
        canvas_hidden_before,
        canvas_hidden_after,
        quitting,
    }) {
        return;
    }
    if let Ok(label) = doc.create_element("pre") {
        label.set_attribute("data-rune-error", "").ok();
        label.set_text_content(Some(message));
        if embedded && let Some(canvas) = target && let Some(parent) = canvas.parent_element() {
            label.set_attribute("style", "margin:0;padding:16px;white-space:pre-wrap;background:Canvas;color:CanvasText;border:1px solid #444;border-radius:8px").ok();
            parent.insert_before(&label, Some(canvas)).ok();
            return;
        }
        if let Some(body) = doc.body() {
            label.set_attribute("style", "position:fixed;inset:0;z-index:1;padding:24px;white-space:pre-wrap;background:Canvas;color:CanvasText").ok();
            body.append_child(&label).ok();
        }
    }
}

impl Browser {
    fn end(&self, event_loop: &ActiveEventLoop) {
        if let Some(r) = &mut *self.running.borrow_mut() {
            r.app.cancel_frame_captures(crate::CaptureError::WindowClosed);
            r.app.cancel_after_presented();
        }
        self.shared.quitting.store(true, Ordering::Release);
        event_loop.exit();
    }

    /// Retires only the primary inline canvas when independent sibling islands are still alive,
    /// or exits the entire loop when no siblings remain.
    fn retire_primary_or_end(&mut self, event_loop: &ActiveEventLoop) {
        let primary_group = self.running.borrow().as_ref().and_then(|r| r.app.state_group());
        if let Some(group) = primary_group {
            self.islands.unmount_group(group);
        }
        if self.islands.is_empty() || !self.embedded {
            self.end(event_loop);
            return;
        }
        if let Some(mut r) = self.running.borrow_mut().take() {
            r.app.cancel_frame_captures(crate::CaptureError::WindowClosed);
            r.app.cancel_after_presented();
            r.close();
        }
        self.panic_target = None;
        self.occluded = false;
        if let Some(window) = self.window.take() && self.owns_canvas && let Some(canvas) = window.canvas() {
            canvas.remove();
        }
        std::mem::take(&mut self.borrowed).give_back();
        self.islands.registry.borrow_mut().retire_primary();
        if self.islands.should_exit_loop() {
            self.end(event_loop);
        }
    }

    /// Runs `covered_wake` on a hidden tab or suspended canvas (where browsers pause rAF or
    /// drawing skips), flushes requests and clipboard, and exits if a handler asked to quit.
    fn covered_wake(&mut self, event_loop: &ActiveEventLoop) {
        let Some(window) = self.window.as_ref() else { return };
        let should_end = if let Some(r) = &mut *self.running.borrow_mut() {
            r.app.covered_wake();
            r.commit_requests(window);
            r.app.rt_mut().shell_request.take().is_some()
        } else {
            false
        };
        if should_end { self.end(event_loop); }
    }

    /// Makes the running app once its fonts are in, and for a page that starts on the GPU its
    /// GPU too: the runtime, the input bridge and what draws its first frame.
    fn start_app(&mut self, event_loop: &ActiveEventLoop) {
        if panic_hook::is_panicked() { event_loop.exit(); return; }
        if self.running.borrow().is_some() || self.app.is_none() { return; }
        let Some(window) = self.window.clone() else { return };
        if self.fonts.borrow().is_none() { return; }
        let gpu_first = self.start == Start::GpuFirst;
        if gpu_first && self.pending.borrow().is_none() { return; }
        let fonts = self.fonts.borrow_mut().take().unwrap_or_default();
        let mut terminal_init_error = None;
        let mut early_gpu_fallback: Option<String> = None;
        let gpu = if gpu_first {
            let taken = self.pending.borrow_mut().take();
            match taken {
                Some(Ok(gpu)) => Some(gpu),
                Some(Err(e)) => {
                    if self.gpu_loss_policy == crate::GpuLossPolicy::Terminal {
                        terminal_init_error = Some(e);
                        None
                    } else {
                        self.fail_gpu_fatal(event_loop, crate::GpuFallbackStage::Init, &e, &e);
                        return;
                    }
                }
                None => return,
            }
        } else if self.start.is_cpu_first() {
            // Only skip CpuCanvas when Pass-2 async pipeline warm produced a ready Renderer; if
            // async warming missed, leave `ready` queued so Frame 0 presents on CpuCanvas first
            // without blocking on synchronous `Renderer::try_new`.
            let taken = if self
                .pending
                .borrow()
                .as_ref()
                .is_some_and(|r| r.as_ref().is_ok_and(|ready| ready.renderer.is_some()))
            {
                self.pending.borrow_mut().take()
            } else {
                None
            };
            match taken {
                Some(Ok(gpu)) => {
                    let (seq, startup) = &mut self.gpu_startup;
                    let _ = startup.step(seq, web_math::GpuStartupEvent::WebGpuSucceeded);
                    Some(gpu)
                }
                _ => None,
            }
        } else {
            None
        };
        let mut pending = self.app.take().expect("one canvas initialization");
        #[cfg(debug_assertions)]
        let dev_state_key = pending.dev_state_key.take();
        let fit_height = pending.fit_height;
        let keep_awake = pending.keep_awake;
        let confirm_leave = pending.confirm_leave;
        let spec_size = pending.size;
        let on_ready = pending.on_ready.take();
        let on_frame_encoded = pending.on_frame_encoded.take();
        let late_fonts = std::mem::take(&mut pending.late_font_urls);
        for font in std::mem::take(&mut pending.on_demand_fonts) {
            crate::text::register_lazy_font_with(font);
        }
        let on_demand_proxy = self.proxy.clone();
        full_faces::install_on_demand(!self.document, move || {
            on_demand_proxy.send_event(Wake::App).ok();
            on_demand_proxy.send_event(Wake::Islands).ok();
        });
        let initial_in_canvas = std::mem::take(&mut pending.initial_in_canvas);
        let initial_overlays = std::mem::take(&mut pending.initial_overlays);
        let overlay_defaults = pending.overlay_defaults.clone();
        let scale = window.scale_factor() as f32;
        let document = self.document;
        let max_dim = gpu.as_ref().map_or(frame::CPU_MAX_DIM, |ready| ready.gpu.device.limits().max_texture_dimension_2d.max(1));
        // A page's canvas is its band: the visible height plus a skirt of overscan, sized
        // before the box is measured so the first frame is that tall.
        let band = if document {
            let (view, band) = frame::band_css(&window, scale, max_dim);
            frame::set_band_height(&window, band);
            Some((view, band))
        } else {
            None
        };
        // Both sides from the canvas's own box: a browser that reports the box in CSS pixels
        // (Chromium's emulated device scale) would otherwise leave the height at the CSS
        // height, which its style stretches back over the screen: a 2× vertical stretch.
        let inner = window.inner_size();
        let css = window.canvas().map_or((0.0, 0.0), |c| (c.client_width().max(0) as f32, c.client_height().max(0) as f32));
        let fixed = web_math::fix_canvas_size(css, (inner.width, inner.height), spec_size, scale, fit_height);
        let mut size = winit::dpi::PhysicalSize::new(fixed.0, fixed.1);
        let dark = web_sys::window().and_then(|w| w.match_media("(prefers-color-scheme: dark)").ok().flatten()).is_some_and(|q| q.matches());
        let proxy = self.proxy.clone();
        let wake = self.app_woken.waker(move || proxy.send_event(Wake::App).is_ok());
        let live_proxy = self.proxy.clone();
        let live_wake: crate::Waker = Arc::new(move || { live_proxy.send_event(Wake::Live).ok(); });
        let app::StartedWebApp { mut app, menus, shortcuts, fonts: spec_fonts, observability, prewarm_shaders } = pending.start(
            fonts,
            (size.width as f32 / scale, size.height as f32 / scale),
            Env::new(dark, scale),
            wake.clone(),
            live_wake.clone(),
        );
        if let Some(href) = current_url() {
            crate::platform::web_history::set_live_page_url(Some(&href));
        }
        app.rt_mut().enable_live_page_url();
        let frame_reports = crate::frame::encoded::FrameReports::with_observability(
            on_frame_encoded,
            observability.wants_stages(),
            observability.observation_slot(),
            None,
        );
        // A page brings its own fonts for its mirror; an app's are the page's (`page_fonts`).
        let page_fonts = if document { &[][..] } else { spec_fonts };
        if let Some((view, band)) = band {
            let rt = app.rt_mut();
            rt.page_mode();
            rt.set_band(band, view);
            rt.set_viewport((size.width as f32 / scale, band), scale);
        } else if fit_height {
            let w = (size.width as f32 / scale).max(1.0);
            {
                let rt = app.rt_mut();
                rt.host.set_fit_height(true);
                rt.set_viewport((w, spec_size.1), scale);
            }
            let h = app.content_height();
            app.rt_mut().set_viewport((w, h), scale);
            size.height = (h * scale).round().max(1.0) as u32;
            if let Some(canvas) = window.canvas() {
                canvas.style().set_property("height", &format!("{h}px")).ok();
            }
        }
        let now = Instant::now();
        {
            let rt = app.rt_mut();
            rt.set_os_drag(false);
            rt.set_pointer_lock_policy(crate::runtime::LockPolicy::Async);
            rt.wall_start = Some(now);
            rt.host.open_urls_natively = true;
            rt.frame.set_record_events(false);
        }
        let mut clipboard = crate::clipboard::Client::default();
        clipboard.connect(wake.clone());
        let mut frame_capture = crate::frame::capture::CaptureClient::default();
        frame_capture.connect(wake.clone());
        let doc_visible = web_sys::window().and_then(|w| w.document()).is_none_or(|d| !d.hidden());
        self.shared.set_visible(doc_visible);
        let physical = (size.width.clamp(1, max_dim), size.height.clamp(1, max_dim));
        let sync_proxy = self.proxy.clone();
        app.install_state_notify(Box::new(move |group_id| {
            sync_proxy.send_event(Wake::SyncGroup(group_id)).ok();
        }));
        let queued_shared = app.take_queued_web_islands();
        let mut started_webgl = false;
        let mut owns_gpu_device = true;
        let draw = match gpu {
            Some(ready) => {
                match gpu::gpu_side(ready, physical, app.rt_mut(), self.transparent, self.whole_frames, self.gpu_loss_policy, self.lost.clone(), self.proxy.clone()) {
                    Ok(side) => {
                        if !gpu_first
                            && let Some(c) = window.canvas()
                        {
                            c.style().remove_property("opacity").ok();
                        }
                        started_webgl = side.backend == wgpu::Backend::Gl;
                        if let Some(shared) = islands::clone_shared_webgpu(&side.gpu) {
                            if self.shared_webgpu.is_none() {
                                self.shared_webgpu = Some(shared);
                            }
                            owns_gpu_device = false;
                        }
                        app.rt_mut().set_renderer_kind(crate::RendererKind::Gpu);
                        Draw::Gpu(side)
                    }
                    Err(e) if !gpu_first => {
                        web_sys::console::warn_1(&format!("rune: the page draws on the CPU ({e})").into());
                        crate::marks::mark("web.gpu.failed");
                        let Some(canvas) = window.canvas() else { return };
                        let Some(cpu) = cpu_canvas::CpuCanvas::under(&canvas, self.transparent) else {
                            error("This page couldn't make a canvas to draw in.", Some(&canvas), self.embedded, self.document);
                            self.end(event_loop);
                            return;
                        };
                        crate::render::cpu_boot::attach_text(&mut app.rt_mut().text.atlas);
                        app.rt_mut().set_renderer_kind(crate::RendererKind::Cpu);
                        early_gpu_fallback = Some(e);
                        Draw::Cpu { cpu, reason: web_math::draw_mode::CpuReason::InitFailed }
                    }
                    Err(e) => {
                        if self.gpu_loss_policy == crate::GpuLossPolicy::Terminal {
                            terminal_init_error = Some(e);
                            Draw::TerminalFailed
                        } else {
                            self.fail_gpu_fatal(event_loop, crate::GpuFallbackStage::Init, &e, &e);
                            return;
                        }
                    }
                }
            }
            None if terminal_init_error.is_some() => Draw::TerminalFailed,
            None => {
                let Some(canvas) = window.canvas() else { return };
                let Some(cpu) = cpu_canvas::CpuCanvas::under(&canvas, self.transparent) else {
                    error("This page couldn't make a canvas to draw in.", Some(&canvas), self.embedded, self.document);
                    self.end(event_loop);
                    return;
                };
                // The first frame's glyphs queue fills for the CPU painter.
                crate::render::cpu_boot::attach_text(&mut app.rt_mut().text.atlas);
                app.rt_mut().set_renderer_kind(crate::RendererKind::Cpu);
                let reason = web_math::draw_mode::CpuReason::for_start(self.start);
                let cpu = cpu.with_boot_cap(web_math::cpu_canvas::cpu_reason_caps_boot_dpr(reason));
                Draw::Cpu { cpu, reason }
            }
        };
        if started_webgl { self.ensure_webgl_watch(); }
        let cursor = crate::cursor::os::OsCursor::new();
        input::configure_runtime_policies(app.rt_mut());
        let input = input::Bridge::new(&window.canvas().unwrap(), Rc::downgrade(&self.running), window.clone(),
            input::Mode { embedded: self.embedded, fit_height, document, test_id_attr: app.rt().test_id_attribute(), automation: app.rt().host.web_automation, click_through_empty: self.click_through_empty, preserve_host_focus: self.preserve_host_focus });
        let native_views = crate::native_view::web::NativeViews::new(input.handle.clone());
        let nv_proxy = self.proxy.clone();
        native_views.set_wake(Rc::new(move || { nv_proxy.send_event(Wake::App).ok(); }));
        if keep_awake { input::sync_keep_awake(&input.handle, true); }
        _ = app.set_network_status(network::current_status());
        let lifecycle = lifecycle::Guard::install(confirm_leave, Rc::downgrade(&self.running));
        let net_window = window.clone();
        let _network = network::Guard::install(Rc::downgrade(&self.running), move || {
            net_window.request_redraw();
        });
        #[cfg(debug_assertions)]
        let _dev_state = dev_state_key.map(|key| dev_state::install(key, Rc::downgrade(&self.running)));
        let font_proxy = self.proxy.clone();
        let _font_watch = page_fonts::FontWatch::start(move || { font_proxy.send_event(Wake::App).ok(); });
        let _location_watch = location::LocationWatch::start(Rc::downgrade(&self.running), window.clone());
        let in_canvas = windows::WebWindows::new(
            "main",
            (physical.0 as f32 / scale, physical.1 as f32 / scale),
            scale,
            dark,
            wake,
            live_wake,
            overlay_defaults,
            true,
            initial_in_canvas,
            initial_overlays,
        );
        *self.running.borrow_mut() = Some(Running { draw, app, shared: self.shared.clone(), proxy: self.proxy.clone(), input, web_images: Default::default(), native_views, clipboard, frame_capture, in_canvas,
            clock: crate::frame::clock::FrameClock::new(now), suspended: false, frame_touch: web_math::present::WebFrameTouch::Full, raf_wake: web_math::raf_wake::initial_web_raf_state(self.occluded, !doc_visible), rest: crate::window::Rest::default(), embedded: self.embedded,
            document, presented: false, cpu_blocked_on_gpu: false, last_presented: None, window_key: "main".into(), owns_gpu_device, band: None, size: physical, on_ready, frame_reports, observability,
            late_fonts, fonts: page_fonts, cursor, lifecycle, _network, #[cfg(debug_assertions)] _dev_state, _font_watch, _location_watch, _menus: menus, shortcuts, prewarm_shaders });
        if !queued_shared.is_empty() {
            for island in queued_shared {
                if let Err(err) = self.islands.enqueue(island) {
                    error(&err, None, true, false);
                }
            }
            self.proxy.send_event(Wake::Islands).ok();
        }
        crate::marks::mark("web.started");
        if let Some(why) = early_gpu_fallback {
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Surface,
                rune_core::diagnostic::DiagnosticSeverity::Degraded,
                rune_core::diagnostic::DiagnosticCode::SurfaceCpuFallback,
                Some("main"),
                format!("the page draws on the CPU ({why})"),
            );
            let _ = self.notify_gpu_fallback(crate::GpuFallbackStage::Init, &why);
        }
        if let Some(reason) = terminal_init_error {
            self.enter_terminal_gpu_loss(reason.clone());
            let _ = self.notify_gpu_fallback(crate::GpuFallbackStage::Init, &reason);
        } else {
            self.request_primary_redraw();
        }
    }
}

/// Runs `f` once `delay` has passed, from the page's timer.
fn after(delay: Duration, f: impl FnOnce() + 'static) {
    let callback = wasm_bindgen::closure::Closure::once_into_js(f);
    if let Some(window) = web_sys::window() {
        window.set_timeout_with_callback_and_timeout_and_arguments_0(callback.unchecked_ref(), delay.as_millis().min(i32::MAX as u128) as i32).ok();
    }
}

/// Yields one browser macrotask (`setTimeout(0)`), letting the browser paint and handle input
/// before the next synchronous step runs.
async fn yield_turn() {
    sleep_turn(Duration::ZERO).await;
}

/// Waits `delay` on the browser's timer queue before resuming the async task.
async fn sleep_turn(delay: Duration) {
    let ms = delay.as_millis().min(i32::MAX as u128) as i32;
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        let Some(window) = web_sys::window() else {
            resolve.call0(&wasm_bindgen::JsValue::UNDEFINED).ok();
            return;
        };
        let done = resolve.clone();
        let callback = wasm_bindgen::closure::Closure::once_into_js(move || {
            done.call0(&wasm_bindgen::JsValue::UNDEFINED).ok();
        });
        if window.set_timeout_with_callback_and_timeout_and_arguments_0(callback.unchecked_ref(), ms).is_err() {
            resolve.call0(&wasm_bindgen::JsValue::UNDEFINED).ok();
        }
    });
    wasm_bindgen_futures::JsFuture::from(promise).await.ok();
}
