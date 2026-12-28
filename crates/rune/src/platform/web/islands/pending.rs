//! Pending web island specs (`PendingIsland`), builders from `App<S>` / `WebIsland<S>`,
//! and the public `rune::web::mount_island` entry point.

use std::borrow::Cow;
use std::sync::Arc;

use crate::app::{IslandControl, IslandHandle, OnWindow, SharedCore};
use crate::{App, Env};

use crate::platform::target_hooks::web::app::{ErasedWebApp, QueuedWebIsland, QueuedWebPopup};

use super::super::app::{StartFn, StartedWebApp, wrap_start_with_startup_drain};
use super::super::web_math::islands::IslandRegistry;
use super::super::page;

/// Deferred island waiting to bind its `<canvas id="…">` onto the running browser event loop.
pub(crate) struct PendingIsland {
    pub(super) id: u64,
    pub(in crate::platform::web) canvas_id: String,
    pub(in crate::platform::web) registry_key: String,
    pub(in crate::platform::web) canvas: Option<web_sys::HtmlCanvasElement>,
    pub(super) window_key: String,
    pub(super) title: Cow<'static, str>,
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
    pub(super) whole_frames: bool,
    pub(super) cpu_first: crate::CpuFirst,
    pub(super) gpu_loss_policy: crate::GpuLossPolicy,
    pub(super) gpu: Option<crate::render::Gpu>,
    pub(super) font_urls: Vec<String>,
    pub(super) late_font_urls: Vec<String>,
    pub(super) on_demand_fonts: Vec<crate::text::LazyFont>,
    pub(super) css_font_urls: Vec<(String, String, String, String)>,
    pub(super) on_ready: Option<OnWindow>,
    /// `App::on_frame_encoded` (independent `App` island) or `WebIsland::on_frame_encoded`
    /// (shared-state sibling island).
    pub(super) on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
    pub(super) on_gpu_fallback: Option<crate::app::OnGpuFallback>,
    pub(super) shared: Arc<SharedCore>,
    pub(super) independent_shared: bool,
    pub(super) independent_quit_unmounts: bool,
    pub(in crate::platform::web) control: Arc<IslandControl>,
    pub(super) compositor_features: rune_gpu::Features,
    pub(in crate::platform::web) shared_targets: Vec<String>,
    pub(in crate::platform::web) extra_windows: Vec<PendingIsland>,
    pub(in crate::platform::web) popup: Option<QueuedWebPopup>,
    #[cfg(debug_assertions)]
    pub(super) dev_state_key: Option<String>,
    start: StartFn,
}


impl PendingIsland {
    pub(in crate::platform::web) fn from_queued(q: QueuedWebIsland) -> Self {
        let (canvas, canvas_id, registry_key, window_key, title, ambient_period, unfocused_period, rest_after) =
            if let Some(popup) = q.popup.as_ref() {
                (
                    None,
                    popup.key.clone(),
                    super::super::web_math::popup::popup_registry_key(&popup.key),
                    popup.key.clone(),
                    Cow::Owned(popup.title.clone()),
                    popup.ambient_period,
                    popup.unfocused_period,
                    popup.rest_after.unwrap_or(crate::window::rest::REST_AFTER),
                )
            } else {
                let canvas = crate::app::web_island::take_direct_canvas(&q.canvas_id);
                let canvas_id = crate::app::web_island::display_canvas_id(&q.canvas_id).to_owned();
                let registry_key = super::super::canvas::next_registry_key(&canvas_id, canvas.is_some());
                let window_key =
                    if canvas_id.trim().is_empty() { registry_key.clone() } else { canvas_id.clone() };
                (canvas, canvas_id, registry_key, window_key, Cow::Borrowed(""), None, None, crate::window::rest::REST_AFTER)
            };
        Self {
            id: q.id,
            window_key,
            canvas_id,
            registry_key,
            canvas,
            title,
            size: q.size,
            fit_height: q.fit_height,
            transparent: q.transparent,
            srgb_blend: q.srgb_blend,
            prewarm_effects: q.prewarm_effects,
            click_through_empty: q.click_through_empty,
            preserve_host_focus: q.preserve_host_focus,
            keep_awake: q.keep_awake,
            inhibit_shortcuts: q.inhibit_shortcuts,
            confirm_leave: false,
            ambient_period,
            unfocused_period,
            rest_after,
            web_idle_surface_reconfigure: q.web_idle_surface_reconfigure,
            whole_frames: q.whole_frames,
            cpu_first: q.cpu_first,
            gpu_loss_policy: crate::GpuLossPolicy::Recover,
            gpu: None,
            font_urls: Vec::new(),
            late_font_urls: Vec::new(),
            on_demand_fonts: Vec::new(),
            css_font_urls: Vec::new(),
            on_ready: q.on_ready,
            on_frame_encoded: q.on_frame_encoded,
            on_gpu_fallback: None,
            shared: q.shared,
            independent_shared: false,
            independent_quit_unmounts: false,
            control: q.control,
            compositor_features: rune_gpu::Features::empty(),
            shared_targets: Vec::new(),
            extra_windows: Vec::new(),
            popup: q.popup,
            #[cfg(debug_assertions)]
            dev_state_key: None,
            start: q.start,
        }
    }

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
    app: App<S>,
    control: Arc<IslandControl>,
    independent_quit_unmounts: bool,
) -> Result<PendingIsland, String> {
    let is_direct = app
        .canvas_id
        .as_deref()
        .is_some_and(crate::app::web_island::is_direct_canvas);
    let registry_key = super::super::canvas::next_registry_key(&canvas_id, is_direct);
    pending_from_erased(
        canvas_id,
        registry_key,
        window_key,
        ErasedWebApp::from_app(app),
        control,
        independent_quit_unmounts,
    )
}

/// Converts a type-erased independent `ErasedWebApp` into a `PendingIsland` bound to `canvas_id`.
pub(crate) fn pending_from_erased(
    canvas_id: String,
    registry_key: String,
    window_key: String,
    mut app: ErasedWebApp,
    control: Arc<IslandControl>,
    independent_quit_unmounts: bool,
) -> Result<PendingIsland, String> {
    if let Err(err) = IslandRegistry::validate_canvas_id(&registry_key) {
        control.fail(err.clone());
        return Err(err);
    }
    if !app.web_overlays.is_empty() {
        let err = "web inline islands do not support overlays yet; attach overlays to the main App";
        control.fail(err);
        app.fail_pending_islands(err);
        return Err(err.into());
    }
    if let Err(err) = app.check() {
        control.fail(err.clone());
        return Err(err);
    }
    let shared_targets = app.pending_shared_island_targets();
    let canvas = app
        .canvas_id
        .as_deref()
        .and_then(crate::app::web_island::take_direct_canvas);
    let ErasedWebApp {
        title,
        size,
        web_automation,
        fit_height,
        transparent,
        click_through_empty,
        preserve_host_focus,
        srgb_blend,
        prewarm_effects,
        keep_awake,
        inhibit_shortcuts,
        confirm_leave,
        ambient_period,
        unfocused_period,
        rest_after,
        web_idle_surface_reconfigure,
        whole_frames,
        cpu_first,
        gpu_loss_policy,
        font_urls,
        late_font_urls,
        on_demand_fonts,
        css_font_urls,
        on_ready,
        on_frame_encoded,
        on_gpu_fallback,
        gpu,
        compositor_features,
        shared,
        windows: raw_windows,
        #[cfg(debug_assertions)]
        has_dev_state,
        launcher,
        ..
    } = app;
    let mut extra_windows = Vec::with_capacity(raw_windows.len());
    for window in raw_windows {
        let (cid, wkey, child_app, child_ctrl) = window.into_web_island()?;
        let is_direct = child_app
            .canvas_id
            .as_deref()
            .is_some_and(crate::app::web_island::is_direct_canvas);
        let child_key = super::super::canvas::next_registry_key(&cid, is_direct);
        extra_windows.push(pending_from_erased(cid, child_key, wkey, child_app, child_ctrl, false)?);
    }
    let automation = super::super::app::resolve_web_automation(web_automation);
    #[cfg(debug_assertions)]
    let dev_state_key =
        has_dev_state.then(|| super::super::dev_state::storage_key(&title, Some(&registry_key)));
    #[cfg(debug_assertions)]
    let restore_key = dev_state_key.clone();
    let start = wrap_start_with_startup_drain(launcher.into_start(
        Some(window_key.clone()),
        automation,
        keep_awake,
        inhibit_shortcuts,
        #[cfg(debug_assertions)]
        restore_key,
    ));
    Ok(PendingIsland {
        id: control.id(),
        canvas_id,
        registry_key,
        canvas,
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
        whole_frames,
        cpu_first,
        gpu_loss_policy,
        gpu,
        font_urls,
        late_font_urls,
        on_demand_fonts,
        css_font_urls,
        on_ready,
        on_frame_encoded,
        on_gpu_fallback,
        shared,
        independent_shared: true,
        independent_quit_unmounts,
        control,
        compositor_features,
        shared_targets,
        extra_windows,
        popup: None,
        #[cfg(debug_assertions)]
        dev_state_key,
        start,
    })
}

/// Mounts an independent Rune island into `<canvas id="canvas_id">` on the current web page
/// (checking open shadow roots when absent from the light DOM).
///
/// Validates the target `<canvas>` synchronously before queueing or starting the event loop,
/// returning an `Err` when `canvas_id` is empty, missing, not a `<canvas>`, disconnected, or
/// already mounted/queued. Shares the page's single event loop (and WebGPU device when active)
/// with any already running Rune app or sibling islands.
pub fn mount_island<S: 'static>(
    canvas_id: impl Into<String>,
    mut app: App<S>,
) -> Result<(crate::AppHandle<S>, IslandHandle), String> {
    let canvas_id = canvas_id.into();
    IslandRegistry::validate_canvas_id(&canvas_id)?;
    let canvas = super::super::canvas::resolve_by_id(&canvas_id)?;
    let registry_key = canvas_id.clone();
    if let Some(prev) = app.canvas_id.take() {
        crate::app::web_island::release_direct_canvas(&prev);
    }
    app.canvas_id = Some(canvas_id.clone());
    mount_resolved(canvas_id, registry_key, canvas, app)
}

/// Mounts an independent Rune island directly into `canvas` on the current web page.
///
/// Use this for anonymous canvases or canvases inside closed shadow roots where ID lookup cannot
/// reach them. Validates `canvas` synchronously before queueing or starting the event loop,
/// returning an `Err` when `canvas` is disconnected or already mounted/queued.
pub fn mount_canvas<S: 'static>(
    canvas: web_sys::HtmlCanvasElement,
    mut app: App<S>,
) -> Result<(crate::AppHandle<S>, IslandHandle), String> {
    super::super::canvas::validate_direct(&canvas)?;
    let canvas_id = canvas.id();
    let registry_key = super::super::canvas::next_registry_key(&canvas_id, true);
    if let Some(prev) = app.canvas_id.take() {
        crate::app::web_island::release_direct_canvas(&prev);
    }
    mount_resolved(canvas_id, registry_key, canvas, app)
}

fn mount_resolved<S: 'static>(
    canvas_id: String,
    registry_key: String,
    canvas: web_sys::HtmlCanvasElement,
    mut app: App<S>,
) -> Result<(crate::AppHandle<S>, IslandHandle), String> {
    install_island_runtime_hooks();
    let app_handle = app.handle();
    app.full_viewport = false;
    app.web_document = false;
    let island_handle = mount_resolved_erased(
        canvas_id,
        registry_key,
        canvas,
        ErasedWebApp::from_app(app),
        &|handle: &IslandHandle| app_handle.shared.bind_web_island(handle),
    )?;
    Ok((app_handle, island_handle))
}

#[inline(never)]
fn install_island_runtime_hooks() {
    super::super::panic_hook::install();
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    crate::time::install_browser_clock();
    super::super::segmenter::install();
}

#[inline(never)]
fn mount_resolved_erased(
    canvas_id: String,
    registry_key: String,
    canvas: web_sys::HtmlCanvasElement,
    mut erased: ErasedWebApp,
    bind_island: &dyn Fn(&IslandHandle),
) -> Result<IslandHandle, String> {
    let island_handle = IslandHandle::new(canvas_id.clone());
    let window_key = erased.explicit_window_key.take().unwrap_or_else(|| {
        if canvas_id.trim().is_empty() { registry_key.clone() } else { canvas_id.clone() }
    });
    let shared_targets = erased.pending_shared_island_targets();
    let mut sk = vec![registry_key.clone()];
    let mut sc = vec![canvas.clone()];
    if let Err(err) =
        super::super::canvas::validate_shared_targets(&shared_targets, &mut sk, &mut sc, true)
    {
        erased.fail_pending_islands(&err);
        island_handle.inner.fail(err.clone());
        return Err(err);
    }
    let mut pending = pending_from_erased(
        canvas_id,
        registry_key,
        window_key,
        erased,
        island_handle.inner.clone(),
        true,
    )?;
    pending.canvas = Some(canvas);
    super::super::canvas::validate_pending_tree(&mut pending, &mut Vec::new(), &mut Vec::new(), true)?;
    bind_island(&island_handle);
    match page::try_attach_island(pending) {
        Ok(res) => res?,
        Err(pending) => super::super::spawn_island_host(pending)?,
    }
    Ok(island_handle)
}
