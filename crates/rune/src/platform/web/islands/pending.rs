//! Pending web island specs (`PendingIsland`), builders from `App<S>` / `WebIsland<S>`,
//! and the public `rune::web::mount_island` / `rune::web::mount_canvas` entry points.

use std::sync::Arc;

use crate::app::{IslandControl, IslandHandle, OnWindow, SharedCore, WebIsland};
use crate::{App, Env};

use super::super::app::{SharedWebApp, StartFn, StartedWebApp, TypedWebApp};
use super::super::canvas::{self, CanvasTarget};
use super::super::page;
use super::super::web_math::islands::{SharedIslandRuntime, window_key_for_island};

/// Deferred island waiting to bind its `<canvas>` onto the running browser event loop.
pub(crate) struct PendingIsland {
    pub(super) id: u64,
    pub(super) target: CanvasTarget,
    pub(in crate::platform::web) canvas: Option<web_sys::HtmlCanvasElement>,
    pub(in crate::platform::web) registry_canvas_id: Option<String>,
    pub(super) window_key: String,
    pub(super) title: &'static str,
    pub(super) size: (f32, f32),
    pub(super) fit_height: bool,
    pub(super) transparent: bool,
    pub(super) srgb_blend: bool,
    pub(super) click_through_empty: bool,
    pub(super) preserve_host_focus: bool,
    pub(super) keep_awake: bool,
    pub(super) confirm_leave: bool,
    pub(super) gpu_loss_policy: crate::GpuLossPolicy,
    pub(super) font_urls: Vec<String>,
    pub(super) late_font_urls: Vec<String>,
    pub(super) on_demand_fonts: Vec<crate::text::LazyFont>,
    pub(super) on_ready: Option<OnWindow>,
    /// `App::on_frame_encoded` of an island made from its own `App`.
    pub(super) on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
    pub(super) on_gpu_fallback: Option<crate::app::OnGpuFallback>,
    pub(super) shared: Arc<SharedCore>,
    pub(super) independent_shared: bool,
    pub(super) independent_quit_unmounts: bool,
    pub(super) control: Arc<IslandControl>,
    pub(super) compositor_features: wgpu::Features,
    pub(in crate::platform::web) extra_windows: Vec<PendingIsland>,
    pub(in crate::platform::web) initial_shared_targets: Vec<canvas::SharedTarget>,
    #[cfg(debug_assertions)]
    pub(super) dev_state_key: Option<String>,
    start: StartFn,
}

impl PendingIsland {
    pub(super) fn start(
        self,
        fonts: Vec<Vec<u8>>,
        viewport: (f32, f32),
        env: Env,
        wake: crate::Waker,
        live_wake: crate::Waker,
    ) -> StartedWebApp {
        (self.start)(fonts, viewport, env, wake, live_wake)
    }
}

/// Converts an independent `App<S>` into a `PendingIsland`, synchronously resolving its `target`
/// `<canvas>` (and any initial `app.windows` targeting canvases).
pub(crate) fn pending_from_app<S: 'static>(
    target: CanvasTarget,
    window_key: String,
    app: App<S>,
    control: Arc<IslandControl>,
    independent_quit_unmounts: bool,
) -> Result<PendingIsland, String> {
    let canvas = target.resolve()?;
    pending_from_app_resolved(target, canvas, window_key, app, control, independent_quit_unmounts)
}

/// Converts an independent `App<S>` into a `PendingIsland` using an already-resolved `<canvas>`.
pub(in crate::platform::web) fn pending_from_app_resolved<S: 'static>(
    target: CanvasTarget,
    canvas: web_sys::HtmlCanvasElement,
    window_key: String,
    mut app: App<S>,
    control: Arc<IslandControl>,
    independent_quit_unmounts: bool,
) -> Result<PendingIsland, String> {
    let shared_islands_unsupported = !app.web_islands.is_empty()
        && (app.compositor.is_some() || app.on_frame_drawn.is_some() || app.playground.is_some());
    if !app.web_overlays.is_empty() {
        return Err("web inline islands do not support overlays yet; attach overlays to the main App".into());
    }
    super::super::app::PendingApp::check(
        !app.open || app.on_window.is_some() || app.on_window_released.is_some(),
        shared_islands_unsupported,
    )?;
    let raw_windows = std::mem::take(&mut app.windows);
    let mut extra_windows = Vec::with_capacity(raw_windows.len());
    for window in raw_windows {
        extra_windows.push(window.into_web_island()?);
    }
    let initial_shared_targets = canvas::resolve_initial_shared_islands(&mut app.web_islands)?;
    let registry_canvas_id = target.registry_canvas_id().map(str::to_owned);
    canvas::check_batch_duplicates(
        registry_canvas_id.as_deref(),
        Some(&canvas),
        &initial_shared_targets,
        &extra_windows,
    )?;
    let automation = super::super::app::resolve_web_automation(app.web_automation);
    let title = app.spec.title;
    let size = app.spec.size;
    let fit_height = app.fit_content_height;
    let transparent = app.window_options.transparent;
    let srgb_blend = app.runtime.srgb_blend;
    let click_through_empty = app.click_through_empty;
    let preserve_host_focus = app.preserve_host_focus;
    let keep_awake = app.keep_awake;
    let confirm_leave = app.confirm_leave;
    let gpu_loss_policy = app.gpu_loss_policy;
    let font_urls = std::mem::take(&mut app.font_urls);
    let late_font_urls = std::mem::take(&mut app.late_font_urls);
    let on_demand_fonts = std::mem::take(&mut app.on_demand_fonts);
    let on_ready = app.on_ready.take();
    let on_frame_encoded = app.on_frame_encoded.take();
    let on_gpu_fallback = app.on_gpu_fallback.take();
    let shared = app.shared.core.clone();
    let compositor_features = app.compositor.as_ref().map_or(wgpu::Features::empty(), |c| c.features());
    #[cfg(debug_assertions)]
    let dev_state_key = app.dev_state.is_some().then(|| {
        let id = target.display_canvas_id();
        let key = if id.trim().is_empty() { window_key.as_str() } else { id.as_str() };
        super::super::dev_state::storage_key(title, Some(key))
    });
    #[cfg(debug_assertions)]
    let restore_key = dev_state_key.clone();
    let start = TypedWebApp::build_start(
        app,
        Some(window_key.clone()),
        automation,
        keep_awake,
        #[cfg(debug_assertions)]
        restore_key,
    );
    Ok(PendingIsland {
        id: control.id(),
        target,
        canvas: Some(canvas),
        registry_canvas_id,
        window_key,
        title,
        size,
        fit_height,
        transparent,
        srgb_blend,
        click_through_empty,
        preserve_host_focus,
        keep_awake,
        confirm_leave,
        gpu_loss_policy,
        font_urls,
        late_font_urls,
        on_demand_fonts,
        on_ready,
        on_frame_encoded,
        on_gpu_fallback,
        shared,
        independent_shared: true,
        independent_quit_unmounts,
        control,
        compositor_features,
        extra_windows,
        initial_shared_targets,
        #[cfg(debug_assertions)]
        dev_state_key,
        start,
    })
}

/// Converts a shared-state `WebIsland<S>` into a `PendingIsland` sharing `parent`'s state `S`.
pub(in crate::platform::web) fn pending_from_shared<S: 'static>(
    parent: &SharedIslandRuntime<S>,
    mut island: WebIsland<S>,
    handle: IslandHandle,
    shared: Arc<SharedCore>,
) -> PendingIsland {
    let (state, defaults) = parent.sibling_blueprint();
    let (target, canvas, registry_canvas_id) = if island.by_element {
        match island.canvas.take().and_then(crate::app::WebCanvas::into_inner) {
            Some(el) => (CanvasTarget::Element(el.clone()), Some(el), None),
            None => (CanvasTarget::ById(island.canvas_id.clone()), None, None),
        }
    } else {
        let pre_resolved = island.canvas.take().and_then(crate::app::WebCanvas::into_inner);
        (
            CanvasTarget::ById(island.canvas_id.clone()),
            pre_resolved,
            Some(island.canvas_id.clone()),
        )
    };
    let display_id = target.display_canvas_id();
    let window_key = window_key_for_island(&display_id, handle.inner.id());
    let start_window_key = window_key.clone();
    let size = island.size;
    let fit_height = island.fit_content_height;
    let transparent = island.transparent;
    let srgb_blend = defaults.srgb_blend;
    let click_through_empty = island.click_through_empty;
    let preserve_host_focus = island.preserve_host_focus;
    let keep_awake = defaults.keep_awake;
    let on_ready: Option<OnWindow> = island.on_ready.take().map(|f| f as OnWindow);
    let shared_for_app = shared.clone();
    let spec_fonts = defaults.fonts;
    let start: StartFn = Box::new(move |_fonts, viewport, env, wake, live_wake| {
        let sibling = SharedIslandRuntime::new_sibling(
            state,
            defaults,
            &island,
            &start_window_key,
            viewport,
            env,
            live_wake,
        );
        let dummy_shared = Arc::new(crate::app::Shared::<()>::default());
        let menus = crate::native_menu::MenuGuard::attach(&dummy_shared, false);
        let shortcuts = crate::shortcuts::Guard::attach(&dummy_shared, wake, false, false);
        StartedWebApp {
            app: Box::new(SharedWebApp {
                rt: sibling,
                shared_core: shared_for_app,
                initial_shared: Vec::new(),
            }),
            menus,
            shortcuts,
            fonts: spec_fonts,
            observability: crate::frame::stage::new_host_observability(Default::default(), None),
            prewarm_shaders: Vec::new(),
        }
    });
    PendingIsland {
        id: handle.inner.id(),
        target,
        canvas,
        registry_canvas_id,
        window_key,
        title: "",
        size,
        fit_height,
        transparent,
        srgb_blend,
        click_through_empty,
        preserve_host_focus,
        keep_awake,
        confirm_leave: false,
        gpu_loss_policy: crate::GpuLossPolicy::Recover,
        font_urls: Vec::new(),
        late_font_urls: Vec::new(),
        on_demand_fonts: Vec::new(),
        on_ready,
        on_frame_encoded: None,
        on_gpu_fallback: None,
        shared,
        independent_shared: false,
        independent_quit_unmounts: false,
        control: handle.inner,
        compositor_features: wgpu::Features::empty(),
        extra_windows: Vec::new(),
        initial_shared_targets: Vec::new(),
        #[cfg(debug_assertions)]
        dev_state_key: None,
        start,
    }
}

fn mount_target<S: 'static>(
    target: CanvasTarget,
    mut app: App<S>,
) -> Result<(crate::AppHandle<S>, IslandHandle), String> {
    super::super::panic_hook::install();
    super::super::segmenter::install();
    let display_id = target.display_canvas_id();
    let app_handle = app.handle();
    let island_handle = IslandHandle::new(display_id.clone());
    let window_key = window_key_for_island(&display_id, island_handle.inner.id());
    app.canvas_id = None;
    app.canvas = None;
    app.full_viewport = false;
    app.web_document = false;
    let pending = pending_from_app(
        target,
        window_key,
        app,
        island_handle.inner.clone(),
        true,
    )?;
    match page::try_attach_island(pending) {
        Ok(res) => {
            res?;
            Ok((app_handle, island_handle))
        }
        Err(pending) => {
            super::super::spawn_island_host(pending)?;
            Ok((app_handle, island_handle))
        }
    }
}

/// Mounts an independent Rune island into `<canvas id="canvas_id">` on the current web page (or a
/// uniquely matching `<canvas id="canvas_id">` inside an open `ShadowRoot`).
///
/// Resolves and validates the target `<canvas>` synchronously, returning `Err` immediately when
/// the element is missing, not a `<canvas>`, disconnected, ambiguous across open shadow roots, or
/// already mounted. Shares the page's single winit event loop (and WebGPU device when active) with
/// any already running Rune app or sibling islands.
pub fn mount_island<S: 'static>(
    canvas_id: impl Into<String>,
    app: App<S>,
) -> Result<(crate::AppHandle<S>, IslandHandle), String> {
    mount_target(CanvasTarget::ById(canvas_id.into()), app)
}

/// Mounts an independent Rune island directly onto a live `<canvas>` DOM element.
///
/// Works inside open or closed `ShadowRoot`s, with canvases that have no HTML `id`, and when
/// multiple Web Components share the same local `id`. Validates synchronously that `canvas` is
/// connected and not already mounted before attaching onto the shared browser event loop.
pub fn mount_canvas<S: 'static>(
    canvas: web_sys::HtmlCanvasElement,
    app: App<S>,
) -> Result<(crate::AppHandle<S>, IslandHandle), String> {
    mount_target(CanvasTarget::Element(canvas), app)
}