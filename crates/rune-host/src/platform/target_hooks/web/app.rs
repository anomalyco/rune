//! Non-generic web application and island erasure boundary decoupling `app/run.rs` and
//! `window/spec/erased.rs` (and the future `rune-host` crate) from `platform::web`.

use std::borrow::Cow;
use std::sync::Arc;

use crate::app::shell_hooks::{MenuGuard, ShortcutsGuard};
use crate::app::{IslandControl, IslandHandle, OnWindow, Shared, SharedCore, WebIsland};
use crate::compose::Compositor;
use crate::runtime::{AppDriver, RuntimeCore, shared_state::SplitRuntime};
use crate::{App, Env, Waker};

mod core;
mod shared_window;

#[doc(hidden)] pub use self::shared_window::QueuedWebPopup;
use self::core::ErasedWebAppLauncherTrait;
use super::islands::{
    SharedIslandRuntime, app_uses_shared_islands, check_pending_web_app,
    drain_split_runtime_island_updates_checked, fail_pending_web_islands, reject_queued_web_islands,
    unsupported_islands_reason,
};
use super::overlay::{PendingWebOverlay, WebOverlayDefaults};
use super::runtime_start::drain_split_runtime_updates_checked;
#[cfg(not(debug_assertions))]
use super::runtime_start::start_web_runtime;
#[cfg(debug_assertions)]
use super::runtime_start::start_web_runtime_with_dev_state;

/// Non-generic arguments passed to [`WebApp::render_compositor`].
#[doc(hidden)] pub type CompositorFrame<'a> = crate::frame::compositor::CompositorArgs<'a>;

/// What a started web app or island produces once fonts (and any initial GPU) are ready.
#[doc(hidden)] pub struct StartedWebApp {
    #[doc(hidden)] pub app: Box<dyn WebApp>,
    #[doc(hidden)] pub menus: MenuGuard,
    #[doc(hidden)] pub shortcuts: ShortcutsGuard,
    #[doc(hidden)] pub fonts: &'static [&'static [u8]],
    #[doc(hidden)] pub observability: crate::frame::stage::HostObservability,
    #[doc(hidden)] pub prewarm_shaders: Vec<crate::ShaderSpec>,
}

/// Raw startup closure returning [`StartedWebApp`] before `platform::web` runs its panic-scoped
/// pre-frame-0 startup update drain.
#[doc(hidden)] pub type RawStartFn =
    Box<dyn FnOnce(Vec<Vec<u8>>, (f32, f32), Env, Waker, Waker) -> StartedWebApp>;

/// Type-erased shared-state sibling `WebIsland` queued for `platform::web::islands`.
#[doc(hidden)] pub struct QueuedWebIsland {
    #[doc(hidden)] pub id: u64,
    #[doc(hidden)] pub canvas_id: String,
    #[doc(hidden)] pub size: (f32, f32),
    #[doc(hidden)] pub fit_height: bool,
    #[doc(hidden)] pub transparent: bool,
    #[doc(hidden)] pub srgb_blend: bool,
    #[doc(hidden)] pub prewarm_effects: crate::PrewarmEffects,
    #[doc(hidden)] pub click_through_empty: bool,
    #[doc(hidden)] pub preserve_host_focus: bool,
    #[doc(hidden)] pub keep_awake: bool,
    #[doc(hidden)] pub inhibit_shortcuts: bool,
    #[doc(hidden)] pub web_idle_surface_reconfigure: Option<std::time::Duration>,
    #[doc(hidden)] pub whole_frames: bool,
    #[doc(hidden)] pub cpu_first: crate::CpuFirst,
    #[doc(hidden)] pub on_ready: Option<OnWindow>,
    #[doc(hidden)] pub on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
    #[doc(hidden)] pub shared: Arc<SharedCore>,
    #[doc(hidden)] pub control: Arc<IslandControl>,
    #[doc(hidden)] pub popup: Option<QueuedWebPopup>,
    #[doc(hidden)] pub start: RawStartFn,
}

/// Everything the non-generic web host needs of its typed app state `S`.
#[doc(hidden)] pub trait WebApp {
    fn rt(&self) -> &RuntimeCore;
    fn rt_mut(&mut self) -> &mut RuntimeCore;
    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver));

    fn drain_updates(&mut self) -> bool {
        self.drain_updates_checked().0
    }
    fn drain_updates_checked(&mut self) -> (bool, bool);
    fn drain_island_updates_checked(
        &mut self,
        island_id: u64,
        is_alive: &dyn Fn() -> bool,
    ) -> (bool, bool) {
        let _ = (island_id, is_alive);
        (false, false)
    }
    fn try_invoke_on_panic(&mut self, report: &crate::PanicReport) -> bool;
    fn has_compositor(&self) -> bool;
    fn compositor_supports_cpu(&self) -> bool {
        false
    }
    fn compositor_features(&self) -> rune_gpu::Features;
    fn compositor_animating(&self) -> bool;
    fn compositor_draws_own(&self) -> bool;
    fn render_compositor(&mut self, args: CompositorFrame<'_>) -> bool;
    fn render_cpu_compositor(
        &mut self,
        _args: crate::frame::compositor::CpuCompositorArgs<'_>,
    ) -> crate::frame::compositor::CpuCompositorOutcome {
        crate::frame::compositor::CpuCompositorOutcome {
            painted: Err(crate::render::cpu_boot::NeedsGpu::Effect),
            animating: false,
        }
    }
    fn release_compositor_gpu(&mut self);
    fn trim_compositor_caches(&mut self, _trim: crate::compose::CacheTrim) -> bool {
        false
    }
    fn inspect_frame(&mut self);
    fn state_group(&self) -> Option<u64> {
        None
    }
    fn sync_shared_state(&mut self) -> bool {
        false
    }
    fn install_state_notify(&mut self, _notify: Box<dyn Fn(u64)>) {}
    fn take_queued_erased_web_islands(&mut self) -> Vec<QueuedWebIsland> {
        Vec::new()
    }
    fn has_quit_request(&self) -> bool {
        false
    }
    fn run_on_quit_request(&mut self, _reason: crate::QuitReason) -> Option<crate::QuitResponse> {
        None
    }
    fn run_on_quit_with_reason(&mut self, reason: crate::QuitReason);
    fn run_on_close(&mut self) -> bool {
        false
    }
    fn run_on_rest(&mut self) -> bool {
        false
    }
    fn run_on_active_trim(&mut self) -> bool {
        false
    }
    #[cfg(debug_assertions)]
    fn save_dev_state(&mut self) -> Option<Vec<u8>>;
}

struct TypedWebAppLauncher<S: 'static>(App<S>);

impl<S: 'static> ErasedWebAppLauncherTrait for TypedWebAppLauncher<S> {
    fn check(&mut self) -> Result<(), String> { check_pending_web_app(&mut self.0) }
    fn pending_shared_island_targets(&self) -> Vec<String> {
        let mut out: Vec<String> = self.0.web_islands.iter().map(|(i, _)| i.canvas_id.clone()).collect();
        out.extend(self.0.shared.web_island_canvas_ids());
        out
    }
    fn fail_pending_islands(&mut self, err: &str) {
        fail_pending_web_islands(&mut self.0, err);
    }

    fn into_start(
        self: Box<Self>,
        window_key: Option<String>,
        automation: bool,
        keep_awake: bool,
        inhibit_shortcuts: bool,
        #[cfg(debug_assertions)] restore_key: Option<String>,
    ) -> RawStartFn {
        build_start(
            self.0,
            window_key,
            automation,
            keep_awake,
            inhibit_shortcuts,
            #[cfg(debug_assertions)]
            restore_key,
        )
    }
}

/// Type-erased startup handle for a web `App<S>`.
#[doc(hidden)] pub struct WebAppLauncher(Box<dyn ErasedWebAppLauncherTrait>);

impl WebAppLauncher {
    #[doc(hidden)] pub fn fail_pending_islands(&mut self, err: &str) { self.0.fail_pending_islands(err); }
    #[doc(hidden)] pub fn into_start(
        self,
        window_key: Option<String>,
        automation: bool,
        keep_awake: bool,
        inhibit_shortcuts: bool,
        #[cfg(debug_assertions)] restore_key: Option<String>,
    ) -> RawStartFn {
        self.0.into_start(
            window_key,
            automation,
            keep_awake,
            inhibit_shortcuts,
            #[cfg(debug_assertions)]
            restore_key,
        )
    }
}

/// Type-erased unstarted web `App<S>` carrying all non-generic metadata needed by `platform::web`.
#[doc(hidden)] pub struct ErasedWebApp {
    #[doc(hidden)] pub title: Cow<'static, str>,
    #[doc(hidden)] pub size: (f32, f32),
    #[doc(hidden)] pub primary_window_key: String,
    #[doc(hidden)] pub explicit_window_key: Option<String>,
    #[doc(hidden)] pub canvas_id: Option<String>,
    #[doc(hidden)] pub web_inline: bool,
    #[doc(hidden)] pub document: bool,
    #[doc(hidden)] pub web_automation: bool,
    #[doc(hidden)] pub fit_height: bool,
    #[doc(hidden)] pub transparent: bool,
    #[doc(hidden)] pub click_through_empty: bool,
    #[doc(hidden)] pub preserve_host_focus: bool,
    #[doc(hidden)] pub srgb_blend: bool,
    #[doc(hidden)] pub prewarm_effects: crate::PrewarmEffects,
    #[doc(hidden)] pub keep_awake: bool,
    #[doc(hidden)] pub inhibit_shortcuts: bool,
    #[doc(hidden)] pub confirm_leave: bool,
    #[doc(hidden)] pub ambient_period: Option<std::time::Duration>,
    #[doc(hidden)] pub unfocused_period: Option<std::time::Duration>,
    #[doc(hidden)] pub rest_after: std::time::Duration,
    #[doc(hidden)] pub web_idle_surface_reconfigure: Option<std::time::Duration>,
    #[doc(hidden)] pub whole_frames: bool,
    #[doc(hidden)] pub cpu_first: crate::CpuFirst,
    #[doc(hidden)] pub gpu_loss_policy: crate::GpuLossPolicy,
    #[doc(hidden)] pub font_urls: Vec<String>,
    #[doc(hidden)] pub late_font_urls: Vec<String>,
    #[doc(hidden)] pub on_demand_fonts: Vec<crate::text::LazyFont>,
    #[doc(hidden)] pub css_font_urls: Vec<(String, String, String, String)>,
    #[doc(hidden)] pub on_ready: Option<OnWindow>,
    #[doc(hidden)] pub on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
    #[doc(hidden)] pub same_tab_router: Option<Box<dyn Fn(&str) -> bool>>,
    #[doc(hidden)] pub on_gpu_fallback: Option<crate::app::OnGpuFallback>,
    #[doc(hidden)] pub gpu: Option<crate::render::Gpu>,
    #[doc(hidden)] pub compositor_features: rune_gpu::Features,
    #[doc(hidden)] pub shared: Arc<SharedCore>,
    #[doc(hidden)] pub windows: Vec<crate::AnyWindowSpec>,
    #[doc(hidden)] pub web_overlays: Vec<PendingWebOverlay>,
    #[doc(hidden)] pub overlay_defaults: WebOverlayDefaults,
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub has_dev_state: bool,
    #[doc(hidden)] pub launcher: WebAppLauncher,
}

/// Type-erased web island payload returned by `AnyWindowSpec::into_web_island`.
#[doc(hidden)] pub type ErasedWebIsland = (String, String, ErasedWebApp, Arc<IslandControl>);

impl ErasedWebApp {
    #[doc(hidden)] pub fn from_app<S: 'static>(mut app: App<S>) -> Self {
        let overlay_defaults = app.web_overlay_defaults();
        let web_inline = app.web_inline();
        let primary_window_key = app.primary_window_key().to_owned();
        let explicit_window_key = app.window_key.clone();
        let canvas_id = app.canvas_id.take();
        let prewarm_effects = rune_render::effect_warm::resolve_web_prewarm_effects(
            app.prewarm_effects,
            app.prewarm_effects_explicit,
        );
        let rest_after = app.window_options.rest_after_override().unwrap_or(app.rest_after);
        let compositor_features =
            app.compositor.as_ref().map_or(rune_gpu::Features::empty(), |c| c.features());
        let shared = app.shared.core.clone();
        #[cfg(debug_assertions)]
        let has_dev_state = app.dev_state.is_some();
        let title = app.spec.title.clone();
        let size = app.spec.size;
        let document = app.web_document;
        let web_automation = app.web_automation;
        let fit_height = app.fit_content_height;
        let transparent = app.window_options.transparent;
        let click_through_empty = app.click_through_empty;
        let preserve_host_focus = app.preserve_host_focus;
        let srgb_blend = app.runtime.srgb_blend;
        let keep_awake = app.keep_awake;
        let inhibit_shortcuts = app.inhibit_shortcuts;
        let confirm_leave = app.confirm_leave;
        let ambient_period = app.ambient_period;
        let unfocused_period = app.unfocused_period;
        let web_idle_surface_reconfigure = app.web_idle_surface_reconfigure;
        let whole_frames = app.window_options.is_whole_frames();
        let cpu_first = app.cpu_first;
        let gpu_loss_policy = app.gpu_loss_policy;
        let font_urls = std::mem::take(&mut app.font_urls);
        let late_font_urls = std::mem::take(&mut app.late_font_urls);
        let on_demand_fonts = std::mem::take(&mut app.on_demand_fonts);
        let css_font_urls = std::mem::take(&mut app.css_font_urls);
        let on_ready = app.on_ready.take();
        let on_frame_encoded = app.on_frame_encoded.take();
        let same_tab_router = app.same_tab_router.take();
        let on_gpu_fallback = app.on_gpu_fallback.take();
        let gpu = app.gpu.take();
        let mut windows = Vec::new();
        for win in std::mem::take(&mut app.windows) {
            match win.into_shared_spec::<S>() {
                Ok((spec, handle)) => {
                    if !app.shared.push_shared_window(spec, handle.clone()) {
                        handle.mark_closed(Some("parent window is closed".into()));
                    }
                }
                Err(other) => windows.push(other),
            }
        }
        let web_overlays = std::mem::take(&mut app.web_overlays);
        Self {
            title,
            size,
            primary_window_key,
            explicit_window_key,
            canvas_id,
            web_inline,
            document,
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
            same_tab_router,
            on_gpu_fallback,
            gpu,
            compositor_features,
            shared,
            windows,
            web_overlays,
            overlay_defaults,
            #[cfg(debug_assertions)]
            has_dev_state,
            launcher: WebAppLauncher(Box::new(TypedWebAppLauncher(app))),
        }
    }

    #[doc(hidden)] pub fn check(&mut self) -> Result<(), String> {
        self.launcher.0.check()
    }

    #[doc(hidden)] pub fn pending_shared_island_targets(&self) -> Vec<String> { self.launcher.0.pending_shared_island_targets() }
    #[doc(hidden)] pub fn fail_pending_islands(&mut self, err: &str) { self.launcher.0.fail_pending_islands(err); }
}

/// The only per-state-type structure owned by a standalone running web host.
#[doc(hidden)] pub struct TypedWebApp<S: 'static> {
    rt: SplitRuntime<S>,
    shared: Arc<Shared<S>>,
    compositor: Option<Box<dyn Compositor<S>>>,
    on_frame_drawn: Option<crate::frame::encoded::OnFrameDrawn<S>>,
    on_quit_request: Option<crate::app::QuitRequestHook<S>>,
    on_quit: Option<fn(&mut S, &mut crate::Tx)>,
    on_rest: Option<fn(&mut S, &mut crate::Tx) -> bool>,
    on_active_trim: Option<fn(&mut S, &mut crate::Tx) -> bool>,
    unsupported_islands_reason: &'static str,
    #[cfg(debug_assertions)]
    dev_state: Option<crate::app::DevState<S>>,
}

/// Web host adapter for apps and sibling islands that share one state `S` via
/// [`SharedIslandRuntime`].
#[doc(hidden)] pub struct SharedWebApp<S: 'static> {
    rt: SharedIslandRuntime<S>,
    shared_core: Arc<SharedCore>,
    initial_shared: Vec<(WebIsland<S>, IslandHandle)>,
    on_frame_drawn: Option<crate::frame::encoded::OnFrameDrawn<S>>,
}

fn build_start<S: 'static>(
    mut app: App<S>,
    window_key: Option<String>,
    automation: bool,
    keep_awake: bool,
    inhibit_shortcuts: bool,
    #[cfg(debug_assertions)] restore_key: Option<String>,
) -> RawStartFn {
    let use_shared = app_uses_shared_islands(&app);
    let unsupported_islands_reason = unsupported_islands_reason(&app);
    let initial_shared = std::mem::take(&mut app.web_islands);
    let (on_quit_request, on_quit, on_rest, on_active_trim, redraw_key) =
        (app.on_quit_request, app.on_quit, app.on_rest, app.on_active_trim, app.redraw_key.take());
    let mut meta = self::core::StartMeta {
        window_key, automation, keep_awake, inhibit_shortcuts,
        prewarm_shaders: std::mem::take(&mut app.prewarm_shaders),
        families: app.spec.families, srgb_blend: app.runtime.srgb_blend,
        prewarm_effects: app.prewarm_effects, prewarm_effects_explicit: app.prewarm_effects_explicit,
        cpu_first: app.cpu_first, web_idle_surface_reconfigure: app.web_idle_surface_reconfigure,
        whole_frames: app.window_options.is_whole_frames(),
        test_id_attribute: app.runtime.test_id_attribute.clone(),
        #[cfg(debug_assertions)] restore_key,
    };
    Box::new(move |fonts, viewport, env, wake, live_wake| {
        let prep = self::core::begin_start(
            &mut app.spec.fonts, fonts, app.observability.take(), meta.window_key.as_deref(),
            #[cfg(debug_assertions)] meta.restore_key.as_deref(),
        );
        #[cfg(debug_assertions)]
        let ((mut rt, shared, compositor, on_frame_drawn, spec_fonts), dev_state) = {
            let _startup = prep.observability.scope_stages(None);
            start_web_runtime_with_dev_state(app, viewport, env, wake.clone(), live_wake, prep.restored)
        };
        #[cfg(not(debug_assertions))]
        let (mut rt, shared, compositor, on_frame_drawn, spec_fonts) = {
            let _startup = prep.observability.scope_stages(None);
            start_web_runtime(app, viewport, env, wake.clone(), live_wake)
        };
        self::core::configure_started_core(rt.core_mut(), &meta);
        let mut menus = MenuGuard::attach(&shared, false);
        menus.sync_app_menu_title(rt.core_mut());
        let shortcuts = ShortcutsGuard::attach(&shared, wake, false, false);
        let prewarm_shaders = std::mem::take(&mut meta.prewarm_shaders);
        let boxed: Box<dyn WebApp> = if use_shared {
            let shared_core = shared.core.clone();
            let defaults = meta.into_island_defaults(spec_fonts);
            let shared_rt = SharedIslandRuntime::from_primary(
                rt, shared, defaults, #[cfg(debug_assertions)] dev_state,
            )
            .with_on_quit_request(on_quit_request).with_on_quit(on_quit)
            .with_on_rest(on_rest).with_on_active_trim(on_active_trim).with_redraw_key(redraw_key);
            Box::new(SharedWebApp { rt: shared_rt, shared_core, initial_shared, on_frame_drawn })
        } else {
            Box::new(TypedWebApp {
                rt: SplitRuntime::from_runtime(rt), shared, compositor, on_frame_drawn,
                on_quit_request, on_quit, on_rest, on_active_trim, unsupported_islands_reason,
                #[cfg(debug_assertions)] dev_state,
            })
        };
        self::core::finish_started_app(boxed, menus, shortcuts, spec_fonts, prep.observability, prewarm_shaders)
    })
}

fn queued_from_shared<S: 'static>(
    parent: &SharedIslandRuntime<S>,
    mut island: WebIsland<S>,
    handle: IslandHandle,
    shared: Arc<SharedCore>,
) -> QueuedWebIsland {
    let (state, defaults) = parent.sibling_blueprint();
    let shared_typed = parent.shared_handle();
    let display_id = island.canvas_id().to_owned();
    let canvas_id = std::mem::replace(&mut island.canvas_id, display_id);
    let on_frame_drawn: Option<crate::frame::encoded::OnFrameDrawn<S>> =
        island.on_frame_drawn.take().map(|f| f as crate::frame::encoded::OnFrameDrawn<S>);
    let (redraw_key, spec_fonts) = (island.redraw_key.take(), defaults.fonts);
    let meta = self::core::IslandMeta {
        canvas_id, size: island.size, fit_height: island.fit_content_height,
        transparent: island.transparent, click_through_empty: island.click_through_empty,
        preserve_host_focus: island.preserve_host_focus,
        web_idle_surface_reconfigure: island.web_idle_surface_reconfigure, cpu_first: island.cpu_first,
        on_ready: island.on_ready.take().map(|f| f as OnWindow),
        on_frame_encoded: island.take_frame_encoded(),
    };
    let prepared = self::core::prepare_queued_island(meta, &defaults, handle, shared);
    let shared_for_app = prepared.shared.clone();
    let start: RawStartFn = Box::new(move |_fonts, viewport, env, wake, live_wake| {
        let (sibling, observability) = SharedIslandRuntime::start_sibling(
            state, defaults, &mut island, viewport, env, live_wake, redraw_key,
        );
        let app = Box::new(SharedWebApp {
            rt: sibling.with_shared(shared_typed), shared_core: shared_for_app,
            initial_shared: Vec::new(), on_frame_drawn,
        });
        self::core::finish_sibling_start(app, spec_fonts, observability, wake)
    });
    prepared.finish(start)
}

impl<S: 'static> WebApp for TypedWebApp<S> {
    fn rt(&self) -> &RuntimeCore {
        self.rt.core()
    }

    fn rt_mut(&mut self) -> &mut RuntimeCore {
        self.rt.core_mut()
    }

    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        self.rt.with_scoped_driver(|core, driver| f(core, driver));
    }

    fn drain_updates_checked(&mut self) -> (bool, bool) {
        drain_split_runtime_updates_checked(&mut self.rt, &self.shared)
    }

    fn drain_island_updates_checked(
        &mut self,
        island_id: u64,
        is_alive: &dyn Fn() -> bool,
    ) -> (bool, bool) {
        drain_split_runtime_island_updates_checked(&mut self.rt, &self.shared, island_id, is_alive)
    }

    fn try_invoke_on_panic(&mut self, report: &crate::PanicReport) -> bool {
        self.rt.with_scoped_driver(|rt_core, driver| self::core::try_invoke_on_panic(rt_core, driver, report))
    }

    fn has_compositor(&self) -> bool {
        self.compositor.is_some()
    }

    fn compositor_supports_cpu(&self) -> bool {
        self.compositor.as_ref().is_some_and(|c| c.supports_cpu())
    }

    fn compositor_features(&self) -> rune_gpu::Features {
        self.compositor.as_ref().map_or(rune_gpu::Features::empty(), |c| c.features())
    }

    fn compositor_animating(&self) -> bool {
        self.compositor.as_ref().is_some_and(|c| c.animating())
            || self.rt.core().frame.compositor_redraw_requested()
    }

    fn compositor_draws_own(&self) -> bool {
        self.compositor.as_ref().is_some_and(|c| c.draws_own())
    }

    fn render_compositor(&mut self, args: CompositorFrame<'_>) -> bool {
        let Some(c) = self.compositor.as_deref_mut() else { return false };
        self.rt.with_runtime_temporarily(|rt| crate::frame::compositor::render(Some(c), rt, args))
    }

    fn render_cpu_compositor(
        &mut self,
        args: crate::frame::compositor::CpuCompositorArgs<'_>,
    ) -> crate::frame::compositor::CpuCompositorOutcome {
        let Some(c) = self.compositor.as_deref_mut() else {
            return crate::frame::compositor::CpuCompositorOutcome { painted: Err(crate::render::cpu_boot::NeedsGpu::Effect), animating: false };
        };
        self.rt.with_runtime_temporarily(|rt| crate::frame::compositor::render_cpu(Some(c), rt, args))
    }

    fn release_compositor_gpu(&mut self) {
        if let Some(c) = self.compositor.as_mut() {
            c.release_gpu();
        }
    }

    fn trim_compositor_caches(&mut self, trim: crate::compose::CacheTrim) -> bool {
        self.compositor.as_mut().is_some_and(|c| c.trim_caches(trim))
    }

    fn inspect_frame(&mut self) {
        if let Some(hook) = self.on_frame_drawn.as_mut() {
            self.rt.with_runtime_temporarily(|rt| hook(rt));
        }
    }

    fn take_queued_erased_web_islands(&mut self) -> Vec<QueuedWebIsland> {
        reject_queued_web_islands(
            &self.shared,
            self.unsupported_islands_reason,
            super::super::web_report_island_error,
        );
        self::shared_window::reject_queued_shared_windows(
            &mut self.rt,
            &self.shared,
            self.unsupported_islands_reason,
        );
        Vec::new()
    }

    fn has_quit_request(&self) -> bool {
        self.on_quit_request.is_some()
    }

    fn run_on_quit_request(&mut self, reason: crate::QuitReason) -> Option<crate::QuitResponse> {
        let hook = self.on_quit_request?;
        let mut resp = crate::QuitResponse::Quit;
        self::core::run_in_quit_scope(crate::quit::ScopedQuit::Request(reason), &mut || {
            self.rt.update(|s, tx| resp = hook.call(s, reason, tx));
        });
        Some(resp)
    }

    fn run_on_quit_with_reason(&mut self, reason: crate::QuitReason) {
        let Some(f) = self.on_quit else { return };
        self::core::run_in_quit_scope(crate::quit::ScopedQuit::Quitting(reason), &mut || {
            self.rt.update(f);
        });
    }

    fn run_on_rest(&mut self) -> bool {
        let Some(f) = self.on_rest else {
            return false;
        };
        self.rt.update_if(f)
    }

    fn run_on_active_trim(&mut self) -> bool {
        let Some(f) = self.on_active_trim else {
            return false;
        };
        self.rt.update_if(f)
    }

    #[cfg(debug_assertions)]
    fn save_dev_state(&mut self) -> Option<Vec<u8>> {
        let ds = self.dev_state.as_ref()?;
        self.rt.in_turn_scope_state(|state| Some(ds.save(state)))
    }
}

impl<S: 'static> WebApp for SharedWebApp<S> {
    fn rt(&self) -> &RuntimeCore {
        self.rt.rt()
    }
    fn rt_mut(&mut self) -> &mut RuntimeCore {
        self.rt.rt_mut()
    }
    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        self.rt.with_driver(f);
    }
    fn drain_updates_checked(&mut self) -> (bool, bool) {
        self.rt.drain_updates_checked()
    }
    fn drain_island_updates_checked(
        &mut self,
        island_id: u64,
        is_alive: &dyn Fn() -> bool,
    ) -> (bool, bool) {
        self.rt.drain_island_updates_checked(island_id, is_alive)
    }
    fn try_invoke_on_panic(&mut self, report: &crate::PanicReport) -> bool {
        self.rt.try_invoke_on_panic(report)
    }
    fn has_compositor(&self) -> bool {
        false
    }
    fn compositor_features(&self) -> rune_gpu::Features {
        rune_gpu::Features::empty()
    }
    fn compositor_animating(&self) -> bool {
        false
    }
    fn compositor_draws_own(&self) -> bool {
        false
    }
    fn render_compositor(&mut self, _args: CompositorFrame<'_>) -> bool {
        false
    }
    fn release_compositor_gpu(&mut self) {}
    fn inspect_frame(&mut self) {
        if let Some(hook) = self.on_frame_drawn.as_mut() {
            self.rt.with_runtime_temporarily(|rt| hook(rt));
        }
    }
    fn has_quit_request(&self) -> bool {
        self.rt.has_quit_request()
    }
    fn run_on_quit_request(&mut self, reason: crate::QuitReason) -> Option<crate::QuitResponse> {
        self.rt.run_on_quit_request(reason)
    }
    fn run_on_quit_with_reason(&mut self, reason: crate::QuitReason) {
        self.rt.run_on_quit_with_reason(reason);
    }
    fn run_on_close(&mut self) -> bool {
        self.rt.run_on_close()
    }
    fn run_on_rest(&mut self) -> bool {
        self.rt.run_on_rest()
    }
    fn run_on_active_trim(&mut self) -> bool {
        self.rt.run_on_active_trim()
    }
    fn state_group(&self) -> Option<u64> {
        Some(self.rt.state_group())
    }
    fn sync_shared_state(&mut self) -> bool {
        self.rt.sync_from_shared()
    }
    fn install_state_notify(&mut self, notify: Box<dyn Fn(u64)>) {
        self.rt.set_on_mutate(notify);
    }
    fn take_queued_erased_web_islands(&mut self) -> Vec<QueuedWebIsland> {
        let mut queued = std::mem::take(&mut self.initial_shared);
        queued.extend(self.rt.take_queued_islands());
        let shared_windows = self.rt.take_queued_shared_windows();
        let mut out = Vec::with_capacity(queued.len() + shared_windows.len());
        for (island, handle) in queued {
            out.push(queued_from_shared(&self.rt, island, handle, self.shared_core.clone()));
        }
        for (spec, handle) in shared_windows {
            out.push(self::shared_window::queued_from_shared_window(
                &self.rt,
                spec,
                handle,
                self.shared_core.clone(),
            ));
        }
        out
    }
    #[cfg(debug_assertions)]
    fn save_dev_state(&mut self) -> Option<Vec<u8>> {
        self.rt.save_dev_state()
    }
}
