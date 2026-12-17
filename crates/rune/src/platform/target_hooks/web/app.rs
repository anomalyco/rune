//! Non-generic web application and island erasure boundary decoupling `app/run.rs` and
//! `window/spec/erased.rs` (and the future `rune-host` crate) from `platform::web`.

use std::sync::Arc;

use crate::app::shell_hooks::{MenuGuard, ShortcutsGuard};
use crate::app::{IslandControl, IslandHandle, OnWindow, Shared, SharedCore, WebIsland};
use crate::compose::Compositor;
use crate::runtime::{AppDriver, Runtime, RuntimeCore};
use crate::{App, Env, Waker};

use super::islands::{
    SharedIslandDefaults, SharedIslandRuntime, app_uses_shared_islands, check_pending_web_app,
    drain_runtime_island_updates_checked, fail_pending_web_islands, reject_queued_web_islands,
    unsupported_islands_reason,
};
use super::overlay::{PendingWebOverlay, WebOverlayDefaults};
#[cfg(not(debug_assertions))]
use super::runtime_start::start_web_runtime;
#[cfg(debug_assertions)]
use super::runtime_start::start_web_runtime_with_dev_state;
use super::runtime_start::drain_runtime_updates_checked;

/// Non-generic arguments passed to [`WebApp::render_compositor`].
pub(crate) type CompositorFrame<'a> = crate::frame::compositor::CompositorArgs<'a>;

/// What a started web app or island produces once fonts (and any initial GPU) are ready.
pub(crate) struct StartedWebApp {
    pub(crate) app: Box<dyn WebApp>,
    pub(crate) menus: MenuGuard,
    pub(crate) shortcuts: ShortcutsGuard,
    pub(crate) fonts: &'static [&'static [u8]],
    pub(crate) observability: crate::frame::stage::HostObservability,
    pub(crate) prewarm_shaders: Vec<crate::ShaderSpec>,
}

/// Raw startup closure returning [`StartedWebApp`] before `platform::web` runs its panic-scoped
/// pre-frame-0 startup update drain.
pub(crate) type RawStartFn =
    Box<dyn FnOnce(Vec<Vec<u8>>, (f32, f32), Env, Waker, Waker) -> StartedWebApp>;

/// Type-erased shared-state sibling `WebIsland` queued for `platform::web::islands`.
pub(crate) struct QueuedWebIsland {
    pub(crate) id: u64,
    pub(crate) canvas_id: String,
    pub(crate) size: (f32, f32),
    pub(crate) fit_height: bool,
    pub(crate) transparent: bool,
    pub(crate) srgb_blend: bool,
    pub(crate) prewarm_effects: crate::PrewarmEffects,
    pub(crate) click_through_empty: bool,
    pub(crate) preserve_host_focus: bool,
    pub(crate) keep_awake: bool,
    pub(crate) inhibit_shortcuts: bool,
    pub(crate) web_idle_surface_reconfigure: Option<std::time::Duration>,
    pub(crate) cpu_first: crate::CpuFirst,
    pub(crate) on_ready: Option<OnWindow>,
    pub(crate) on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
    pub(crate) shared: Arc<SharedCore>,
    pub(crate) control: Arc<IslandControl>,
    pub(crate) start: RawStartFn,
}

/// Everything the non-generic web host needs of its typed app state `S`.
pub(crate) trait WebApp {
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
    fn run_on_rest(&mut self) -> bool {
        false
    }
    fn run_on_active_trim(&mut self) -> bool {
        false
    }
    #[cfg(debug_assertions)]
    fn save_dev_state(&mut self) -> Option<Vec<u8>>;
}

trait ErasedWebAppLauncherTrait {
    fn check(&mut self) -> Result<(), String>;
    fn fail_pending_islands(&mut self, err: &str);
    fn into_start(
        self: Box<Self>,
        window_key: Option<String>,
        automation: bool,
        keep_awake: bool,
        inhibit_shortcuts: bool,
        #[cfg(debug_assertions)] restore_key: Option<String>,
    ) -> RawStartFn;
}

struct TypedWebAppLauncher<S: 'static>(App<S>);

impl<S: 'static> ErasedWebAppLauncherTrait for TypedWebAppLauncher<S> {
    fn check(&mut self) -> Result<(), String> {
        check_pending_web_app(&mut self.0)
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
pub(crate) struct WebAppLauncher(Box<dyn ErasedWebAppLauncherTrait>);

impl WebAppLauncher {
    pub(crate) fn into_start(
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
pub(crate) struct ErasedWebApp {
    pub(crate) title: &'static str,
    pub(crate) size: (f32, f32),
    pub(crate) primary_window_key: String,
    pub(crate) explicit_window_key: Option<String>,
    pub(crate) canvas_id: Option<String>,
    pub(crate) web_inline: bool,
    pub(crate) document: bool,
    pub(crate) web_automation: bool,
    pub(crate) fit_height: bool,
    pub(crate) transparent: bool,
    pub(crate) click_through_empty: bool,
    pub(crate) preserve_host_focus: bool,
    pub(crate) srgb_blend: bool,
    pub(crate) prewarm_effects: crate::PrewarmEffects,
    pub(crate) keep_awake: bool,
    pub(crate) inhibit_shortcuts: bool,
    pub(crate) confirm_leave: bool,
    pub(crate) ambient_period: Option<std::time::Duration>,
    pub(crate) unfocused_period: Option<std::time::Duration>,
    pub(crate) rest_after: std::time::Duration,
    pub(crate) web_idle_surface_reconfigure: Option<std::time::Duration>,
    pub(crate) cpu_first: crate::CpuFirst,
    pub(crate) gpu_loss_policy: crate::GpuLossPolicy,
    pub(crate) font_urls: Vec<String>,
    pub(crate) late_font_urls: Vec<String>,
    pub(crate) on_demand_fonts: Vec<crate::text::LazyFont>,
    pub(crate) on_ready: Option<OnWindow>,
    pub(crate) on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
    pub(crate) same_tab_router: Option<Box<dyn Fn(&str) -> bool>>,
    pub(crate) on_gpu_fallback: Option<crate::app::OnGpuFallback>,
    pub(crate) gpu: Option<crate::render::Gpu>,
    pub(crate) compositor_features: rune_gpu::Features,
    pub(crate) shared: Arc<SharedCore>,
    pub(crate) windows: Vec<crate::AnyWindowSpec>,
    pub(crate) web_overlays: Vec<PendingWebOverlay>,
    pub(crate) overlay_defaults: WebOverlayDefaults,
    #[cfg(debug_assertions)]
    pub(crate) has_dev_state: bool,
    pub(crate) launcher: WebAppLauncher,
}

/// Type-erased web island payload returned by `AnyWindowSpec::into_web_island`.
pub(crate) type ErasedWebIsland = (String, String, ErasedWebApp, Arc<IslandControl>);

impl ErasedWebApp {
    pub(crate) fn from_app<S: 'static>(mut app: App<S>) -> Self {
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
        let title = app.spec.title;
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
        let cpu_first = app.cpu_first;
        let gpu_loss_policy = app.gpu_loss_policy;
        let font_urls = std::mem::take(&mut app.font_urls);
        let late_font_urls = std::mem::take(&mut app.late_font_urls);
        let on_demand_fonts = std::mem::take(&mut app.on_demand_fonts);
        let on_ready = app.on_ready.take();
        let on_frame_encoded = app.on_frame_encoded.take();
        let same_tab_router = app.same_tab_router.take();
        let on_gpu_fallback = app.on_gpu_fallback.take();
        let gpu = app.gpu.take();
        let windows = std::mem::take(&mut app.windows);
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
            cpu_first,
            gpu_loss_policy,
            font_urls,
            late_font_urls,
            on_demand_fonts,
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

    pub(crate) fn check(&mut self) -> Result<(), String> {
        self.launcher.0.check()
    }

    pub(crate) fn fail_pending_islands(&mut self, err: &str) {
        self.launcher.0.fail_pending_islands(err);
    }
}

fn with_fonts(mut fonts: &'static [&'static [u8]], extra: Vec<Vec<u8>>) -> &'static [&'static [u8]] {
    for bytes in extra {
        fonts = crate::app::with_font(fonts, bytes);
    }
    fonts
}

/// The only per-state-type structure owned by a standalone running web host.
pub(crate) struct TypedWebApp<S: 'static> {
    rt: Runtime<S>,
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
pub(crate) struct SharedWebApp<S: 'static> {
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
    let prewarm_shaders = std::mem::take(&mut app.prewarm_shaders);
    let families = app.spec.families;
    let srgb_blend = app.runtime.srgb_blend;
    let prewarm_effects = rune_render::effect_warm::resolve_web_prewarm_effects(
        app.prewarm_effects,
        app.prewarm_effects_explicit,
    );
    let cpu_first = app.cpu_first;
    let web_idle_surface_reconfigure = app.web_idle_surface_reconfigure;
    let test_id_attribute = app.runtime.test_id_attribute.clone();
    let on_quit_request = app.on_quit_request;
    let on_quit = app.on_quit;
    let on_rest = app.on_rest;
    let on_active_trim = app.on_active_trim;
    let redraw_key = app.redraw_key.take();
    Box::new(move |fonts, viewport, env, wake, live_wake| {
        app.spec.fonts = with_fonts(app.spec.fonts, fonts);
        let observability = crate::frame::stage::new_host_observability(
            app.observability.take(),
            window_key.as_deref(),
        );
        #[cfg(debug_assertions)]
        let restored = restore_key.as_deref().and_then(super::super::web_take_dev_state);
        #[cfg(debug_assertions)]
        let ((mut rt, shared, compositor, on_frame_drawn, spec_fonts), dev_state) = {
            let _startup = observability.scope_stages(None);
            start_web_runtime_with_dev_state(app, viewport, env, wake.clone(), live_wake, restored)
        };
        #[cfg(not(debug_assertions))]
        let (mut rt, shared, compositor, on_frame_drawn, spec_fonts) = {
            let _startup = observability.scope_stages(None);
            start_web_runtime(app, viewport, env, wake.clone(), live_wake)
        };
        rt.core_mut().set_window_key(window_key.as_deref());
        rt.core_mut().set_subtree_capture_hosted(true);
        rt.core_mut().host.keep_awake = keep_awake;
        rt.core_mut().host.inhibit_shortcuts = inhibit_shortcuts;
        rt.core_mut().host.web_automation = automation;
        let mut menus = MenuGuard::attach(&shared, false);
        menus.sync_app_menu_title(rt.core_mut());
        let shortcuts = ShortcutsGuard::attach(&shared, wake, false, false);
        let boxed: Box<dyn WebApp> = if use_shared {
            let shared_core = shared.core.clone();
            let defaults = SharedIslandDefaults {
                fonts: spec_fonts,
                families,
                srgb_blend,
                test_id_attribute,
                web_automation: automation,
                keep_awake,
                inhibit_shortcuts,
                cpu_first,
                web_idle_surface_reconfigure,
                prewarm_effects,
            };
            let shared_rt = SharedIslandRuntime::from_primary(
                rt,
                shared,
                defaults,
                #[cfg(debug_assertions)]
                dev_state,
            )
            .with_on_quit_request(on_quit_request)
            .with_on_quit(on_quit)
            .with_on_rest(on_rest)
            .with_on_active_trim(on_active_trim)
            .with_redraw_key(redraw_key);
            Box::new(SharedWebApp {
                rt: shared_rt,
                shared_core,
                initial_shared,
                on_frame_drawn,
            })
        } else {
            Box::new(TypedWebApp {
                rt,
                shared,
                compositor,
                on_frame_drawn,
                on_quit_request,
                on_quit,
                on_rest,
                on_active_trim,
                unsupported_islands_reason,
                #[cfg(debug_assertions)]
                dev_state,
            })
        };
        StartedWebApp {
            app: boxed,
            menus,
            shortcuts,
            fonts: spec_fonts,
            observability,
            prewarm_shaders,
        }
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
    let web_idle_surface_reconfigure =
        island.web_idle_surface_reconfigure.unwrap_or(defaults.web_idle_surface_reconfigure);
    let cpu_first = island.cpu_first.unwrap_or(defaults.cpu_first);
    let on_ready: Option<OnWindow> = island.on_ready.take().map(|f| f as OnWindow);
    let on_frame_drawn: Option<crate::frame::encoded::OnFrameDrawn<S>> =
        island.on_frame_drawn.take().map(|f| f as crate::frame::encoded::OnFrameDrawn<S>);
    let on_frame_encoded = island.take_frame_encoded();
    let redraw_key = island.redraw_key.take();
    let shared_for_app = shared.clone();
    let spec_fonts = defaults.fonts;
    let start: RawStartFn = Box::new(move |_fonts, viewport, env, wake, live_wake| {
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
        let dummy_shared = Arc::new(Shared::<()>::default());
        let menus = MenuGuard::attach(&dummy_shared, false);
        let shortcuts = ShortcutsGuard::attach(&dummy_shared, wake, false, false);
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
    QueuedWebIsland {
        id: handle.inner.id(),
        canvas_id,
        size,
        fit_height,
        transparent,
        srgb_blend,
        prewarm_effects,
        click_through_empty,
        preserve_host_focus,
        keep_awake,
        inhibit_shortcuts,
        web_idle_surface_reconfigure,
        cpu_first,
        on_ready,
        on_frame_encoded,
        shared,
        control: handle.inner,
        start,
    }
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
        drain_runtime_updates_checked(&mut self.rt, &self.shared)
    }

    fn drain_island_updates_checked(
        &mut self,
        island_id: u64,
        is_alive: &dyn Fn() -> bool,
    ) -> (bool, bool) {
        drain_runtime_island_updates_checked(&mut self.rt, &self.shared, island_id, is_alive)
    }

    fn try_invoke_on_panic(&mut self, report: &crate::PanicReport) -> bool {
        self.rt.with_scoped_driver(|core, driver| {
            if !driver.has_on_panic() {
                return false;
            }
            core.invoke_on_panic(driver, report);
            true
        })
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
            || self.rt.frame.compositor_redraw_requested()
    }

    fn compositor_draws_own(&self) -> bool {
        self.compositor.as_ref().is_some_and(|c| c.draws_own())
    }

    fn render_compositor(&mut self, args: CompositorFrame<'_>) -> bool {
        let compositor = self.compositor.as_deref_mut();
        self.rt.in_turn_scope(|rt| crate::frame::compositor::render(compositor, rt, args))
    }

    fn render_cpu_compositor(
        &mut self,
        args: crate::frame::compositor::CpuCompositorArgs<'_>,
    ) -> crate::frame::compositor::CpuCompositorOutcome {
        let compositor = self.compositor.as_deref_mut();
        self.rt.in_turn_scope(|rt| crate::frame::compositor::render_cpu(compositor, rt, args))
    }

    fn release_compositor_gpu(&mut self) {
        if let Some(c) = self.compositor.as_mut() {
            c.release_gpu();
        }
    }

    fn inspect_frame(&mut self) {
        if let Some(hook) = self.on_frame_drawn.as_mut() {
            self.rt.in_turn_scope(|rt| hook(rt));
        }
    }

    fn take_queued_erased_web_islands(&mut self) -> Vec<QueuedWebIsland> {
        reject_queued_web_islands(
            &self.shared,
            self.unsupported_islands_reason,
            super::super::web_report_island_error,
        );
        Vec::new()
    }

    fn has_quit_request(&self) -> bool {
        self.on_quit_request.is_some()
    }

    fn run_on_quit_request(&mut self, reason: crate::QuitReason) -> Option<crate::QuitResponse> {
        let hook = self.on_quit_request?;
        let mut resp = crate::QuitResponse::Quit;
        crate::quit::with_scoped_quit(crate::quit::ScopedQuit::Request(reason), || {
            self.rt.update(|s, tx| {
                resp = hook.call(s, reason, tx);
            });
        });
        Some(resp)
    }

    fn run_on_quit_with_reason(&mut self, reason: crate::QuitReason) {
        let Some(f) = self.on_quit else {
            return;
        };
        crate::quit::with_scoped_quit(crate::quit::ScopedQuit::Quitting(reason), || {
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
        self.rt.in_turn_scope(|rt| Some(ds.save(&rt.state)))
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
        queued
            .into_iter()
            .map(|(island, handle)| {
                queued_from_shared(&self.rt, island, handle, self.shared_core.clone())
            })
            .collect()
    }
    #[cfg(debug_assertions)]
    fn save_dev_state(&mut self) -> Option<Vec<u8>> {
        self.rt.save_dev_state()
    }
}
