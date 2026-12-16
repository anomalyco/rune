//! Pending web island specs (`PendingIsland`), builders from `App<S>` / `WebIsland<S>`,
//! and the public `rune::web::mount_island` entry point.

use std::sync::Arc;

use crate::app::{IslandControl, IslandHandle, OnWindow, SharedCore, WebIsland};
use crate::{App, Env};

use super::super::app::{SharedWebApp, StartFn, StartedWebApp, TypedWebApp};
use super::super::web_math::islands::{IslandRegistry, SharedIslandRuntime};
use super::super::page;

/// Deferred island waiting to bind its `<canvas id="…">` onto the running browser event loop.
pub(crate) struct PendingIsland {
    pub(super) id: u64,
    pub(super) canvas_id: String,
    pub(super) window_key: String,
    pub(super) title: &'static str,
    pub(super) size: (f32, f32),
    pub(super) fit_height: bool,
    pub(super) transparent: bool,
    pub(super) srgb_blend: bool,
    pub(super) prewarm_effects: crate::PrewarmEffects,
    pub(super) click_through_empty: bool,
    pub(super) preserve_host_focus: bool,
    pub(super) keep_awake: bool,
    pub(super) inhibit_shortcuts: bool,
    pub(super) confirm_leave: bool,
    pub(super) ambient_period: Option<std::time::Duration>,
    pub(super) unfocused_period: Option<std::time::Duration>,
    pub(super) rest_after: std::time::Duration,
    pub(super) web_idle_surface_reconfigure: Option<std::time::Duration>,
    pub(super) cpu_first: crate::CpuFirst,
    pub(super) gpu_loss_policy: crate::GpuLossPolicy,
    pub(super) gpu: Option<crate::render::Gpu>,
    pub(super) font_urls: Vec<String>,
    pub(super) late_font_urls: Vec<String>,
    pub(super) on_demand_fonts: Vec<crate::text::LazyFont>,
    pub(super) on_ready: Option<OnWindow>,
    /// `App::on_frame_encoded` (independent `App` island) or `WebIsland::on_frame_encoded`
    /// (shared-state sibling island).
    pub(super) on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
    pub(super) on_gpu_fallback: Option<crate::app::OnGpuFallback>,
    pub(super) shared: Arc<SharedCore>,
    pub(super) independent_shared: bool,
    pub(super) independent_quit_unmounts: bool,
    pub(super) control: Arc<IslandControl>,
    pub(super) compositor_features: rune_gpu::Features,
    pub(super) extra_windows: Vec<PendingIsland>,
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

/// Converts an independent `App<S>` into a `PendingIsland` bound to `canvas_id`.
pub(crate) fn pending_from_app<S: 'static>(
    canvas_id: String,
    window_key: String,
    mut app: App<S>,
    control: Arc<IslandControl>,
    independent_quit_unmounts: bool,
) -> Result<PendingIsland, String> {
    if let Err(err) = IslandRegistry::validate_canvas_id(&canvas_id) {
        control.fail(err.clone());
        return Err(err);
    }
    if !app.web_overlays.is_empty() {
        let err = "web inline islands do not support overlays yet; attach overlays to the main App";
        control.fail(err);
        super::super::web_math::islands::fail_pending_web_islands(&mut app, err);
        return Err(err.into());
    }
    if let Err(err) = super::super::app::PendingApp::check(&mut app) {
        control.fail(err.clone());
        return Err(err);
    }
    let raw_windows = std::mem::take(&mut app.windows);
    let mut extra_windows = Vec::with_capacity(raw_windows.len());
    for window in raw_windows {
        extra_windows.push(window.into_web_island()?);
    }
    let automation = super::super::app::resolve_web_automation(app.web_automation);
    let title = app.spec.title;
    let size = app.spec.size;
    let fit_height = app.fit_content_height;
    let transparent = app.window_options.transparent;
    let srgb_blend = app.runtime.srgb_blend;
    let prewarm_effects = rune_render::effect_warm::resolve_web_prewarm_effects(
        app.prewarm_effects,
        app.prewarm_effects_explicit,
    );
    let click_through_empty = app.click_through_empty;
    let preserve_host_focus = app.preserve_host_focus;
    let keep_awake = app.keep_awake;
    let inhibit_shortcuts = app.inhibit_shortcuts;
    let confirm_leave = app.confirm_leave;
    let ambient_period = app.ambient_period;
    let unfocused_period = app.unfocused_period;
    let rest_after = app.window_options.rest_after_override().unwrap_or(app.rest_after);
    let web_idle_surface_reconfigure = app.web_idle_surface_reconfigure;
    let cpu_first = app.cpu_first;
    let gpu_loss_policy = app.gpu_loss_policy;
    let gpu = app.gpu.take();
    let font_urls = std::mem::take(&mut app.font_urls);
    let late_font_urls = std::mem::take(&mut app.late_font_urls);
    let on_demand_fonts = std::mem::take(&mut app.on_demand_fonts);
    let on_ready = app.on_ready.take();
    let on_frame_encoded = app.on_frame_encoded.take();
    let on_gpu_fallback = app.on_gpu_fallback.take();
    let shared = app.shared.core.clone();
    let compositor_features = app.compositor.as_ref().map_or(rune_gpu::Features::empty(), |c| c.features());
    #[cfg(debug_assertions)]
    let dev_state_key = app
        .dev_state
        .is_some()
        .then(|| super::super::dev_state::storage_key(title, Some(&canvas_id)));
    #[cfg(debug_assertions)]
    let restore_key = dev_state_key.clone();
    let start = TypedWebApp::build_start(
        app,
        Some(window_key.clone()),
        automation,
        keep_awake,
        inhibit_shortcuts,
        #[cfg(debug_assertions)]
        restore_key,
    );
    Ok(PendingIsland {
        id: control.id(),
        canvas_id,
        window_key,
        title,
        size,
        fit_height,
        transparent,
        srgb_blend,
        prewarm_effects,
        click_through_empty,
        preserve_host_focus,
        keep_awake,
        inhibit_shortcuts,
        confirm_leave,
        ambient_period,
        unfocused_period,
        rest_after,
        web_idle_surface_reconfigure,
        cpu_first,
        gpu_loss_policy,
        gpu,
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
    let shared_typed = parent.shared_handle();
    let canvas_id = island.canvas_id.clone();
    let size = island.size;
    let fit_height = island.fit_content_height;
    let transparent = island.transparent;
    let srgb_blend = defaults.srgb_blend;
    let prewarm_effects = defaults.prewarm_effects;
    let click_through_empty = island.click_through_empty;
    let preserve_host_focus = island.preserve_host_focus;
    let keep_awake = defaults.keep_awake;
    let inhibit_shortcuts = defaults.inhibit_shortcuts;
    let web_idle_surface_reconfigure = island.web_idle_surface_reconfigure.unwrap_or(defaults.web_idle_surface_reconfigure);
    let cpu_first = super::super::web_math::cpu_canvas::resolve_island_cpu_first(island.cpu_first, defaults.cpu_first);
    let on_ready: Option<OnWindow> = island.on_ready.take().map(|f| f as OnWindow);
    let on_frame_drawn: Option<crate::frame::encoded::OnFrameDrawn<S>> =
        island.on_frame_drawn.take().map(|f| f as crate::frame::encoded::OnFrameDrawn<S>);
    let on_frame_encoded = island.take_frame_encoded();
    let redraw_key = island.redraw_key.take();
    let shared_for_app = shared.clone();
    let spec_fonts = defaults.fonts;
    let start: StartFn = Box::new(move |_fonts, viewport, env, wake, live_wake| {
        let (sibling, observability) = SharedIslandRuntime::start_sibling(
            state,
            defaults,
            &mut island,
            viewport,
            env,
            live_wake,
            redraw_key,
        );
        let sibling = sibling.with_shared(shared_typed);
        let dummy_shared = Arc::new(crate::app::Shared::<()>::default());
        let menus = crate::native_menu::MenuGuard::attach(&dummy_shared, false);
        let shortcuts = crate::shortcuts::Guard::attach(&dummy_shared, wake, false, false);
        StartedWebApp {
            app: Box::new(SharedWebApp {
                rt: sibling,
                shared_core: shared_for_app,
                initial_shared: Vec::new(),
                on_frame_drawn,
            }),
            menus,
            shortcuts,
            fonts: spec_fonts,
            observability,
            prewarm_shaders: Vec::new(),
        }
    });
    PendingIsland {
        id: handle.inner.id(),
        canvas_id: canvas_id.clone(),
        window_key: canvas_id,
        title: "",
        size,
        fit_height,
        transparent,
        srgb_blend,
        prewarm_effects,
        click_through_empty,
        preserve_host_focus,
        keep_awake,
        inhibit_shortcuts,
        confirm_leave: false,
        ambient_period: None,
        unfocused_period: None,
        rest_after: crate::window::rest::REST_AFTER,
        web_idle_surface_reconfigure,
        cpu_first,
        gpu_loss_policy: crate::GpuLossPolicy::Recover,
        gpu: None,
        font_urls: Vec::new(),
        late_font_urls: Vec::new(),
        on_demand_fonts: Vec::new(),
        on_ready,
        on_frame_encoded,
        on_gpu_fallback: None,
        shared,
        independent_shared: false,
        independent_quit_unmounts: false,
        control: handle.inner,
        compositor_features: rune_gpu::Features::empty(),
        extra_windows: Vec::new(),
        #[cfg(debug_assertions)]
        dev_state_key: None,
        start,
    }
}

/// Mounts an independent Rune island into `<canvas id="canvas_id">` on the current web page.
///
/// Shares the page's single winit event loop (and WebGPU device when active) with any already
/// running Rune app or sibling islands. Returns an [`crate::AppHandle<S>`] for driving updates
/// and an [`IslandHandle`] whose [`IslandHandle::unmount`] tears down only this island without
/// affecting sibling islands.
pub fn mount_island<S: 'static>(
    canvas_id: impl Into<String>,
    mut app: App<S>,
) -> Result<(crate::AppHandle<S>, IslandHandle), String> {
    super::super::panic_hook::install();
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    crate::time::install_browser_clock();
    super::super::segmenter::install();
    let canvas_id = canvas_id.into();
    IslandRegistry::validate_canvas_id(&canvas_id)?;
    let app_handle = app.handle();
    let island_handle = IslandHandle::new(canvas_id.clone());
    app_handle.shared.bind_web_island(&island_handle);
    app.canvas_id = Some(canvas_id.clone());
    app.full_viewport = false;
    app.web_document = false;
    let window_key = app.window_key.clone().unwrap_or_else(|| canvas_id.clone());
    let pending = pending_from_app(
        canvas_id,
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
