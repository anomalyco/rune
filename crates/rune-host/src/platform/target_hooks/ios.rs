//! Non-generic iOS application erasure boundary decoupling `app/run.rs` (and the future
//! `rune-host` crate) from `platform::ios` and `platform::embed`.

use std::sync::Arc;

use rune_transfer::drag_out::{DragOperation, DragOutStart};

use crate::app::remote_notification::RemoteNotificationHost;
use crate::app::shell_hooks::MenuGuard;
use crate::app::{App, AppSpec, OnWindow, RuntimeConfig, Shared, runtime_for_configured};
use crate::compose::Compositor;
use crate::el::{PointerTelemetry, Tx};
use crate::frame::compositor::{self, CompositorArgs};
use crate::frame::stage::WindowObservability;
use crate::runtime::{
    AppDriver, EditAction, Env, LargeContentItem, PointerTarget, Runtime, RuntimeCore, Waker,
};
use crate::window::displays::edr::OnEdrHeadroom;
use crate::{
    ClockChangeKind, ColorScheme, CpuFirst, EdrHeadroom, KeyEvent, NetworkStatus, PhysicalInput,
    SystemChrome, SystemContextMenuTarget, TouchPhase, WideColorBlend, WideColorDepth,
};

use super::incoming::MobileIncomingSinks;

/// Non-generic active runtime and compositor view passed to `platform::embed::ErasedLayerHost`.
#[doc(hidden)] pub trait IosRuntimeTarget {
    fn core(&self) -> &RuntimeCore;
    fn core_mut(&mut self) -> &mut RuntimeCore;
    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver));
    fn with_core_and_release_gpu(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn FnMut()));
    fn has_compositor(&self) -> bool;
    fn compositor_animating(&self) -> bool;
    fn render_compositor(&mut self, args: CompositorArgs<'_>) -> bool;
}

struct TypedIosRuntime<'a, S: 'static> {
    rt: &'a mut Runtime<S>,
    compositor: &'a mut Option<Box<dyn Compositor<S>>>,
}

impl<S: 'static> IosRuntimeTarget for TypedIosRuntime<'_, S> {
    fn core(&self) -> &RuntimeCore {
        self.rt.core()
    }

    fn core_mut(&mut self) -> &mut RuntimeCore {
        self.rt.core_mut()
    }

    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        let (core, mut app) = self.rt.split_mut();
        f(core, &mut app);
    }

    fn with_core_and_release_gpu(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn FnMut())) {
        let comp = &mut *self.compositor;
        let mut release = || {
            if let Some(c) = comp.as_mut() {
                c.release_gpu();
            }
        };
        f(self.rt.core_mut(), &mut release);
    }

    fn has_compositor(&self) -> bool {
        self.compositor.is_some()
    }

    fn compositor_animating(&self) -> bool {
        self.compositor.as_ref().is_some_and(|c| c.animating())
    }

    fn render_compositor(&mut self, args: CompositorArgs<'_>) -> bool {
        compositor::render(self.compositor.as_deref_mut(), self.rt, args)
    }
}

/// Type-erased typed state, runtime, compositor, queues, and hooks owned by `platform::ios`'s
/// `BoxedApp`.
#[doc(hidden)] pub trait IosAppState {
    fn has_pending(&self) -> bool;
    fn start_runtime(&mut self, size: (f32, f32), env: Env, wake: Waker) -> Result<(), String>;
    fn has_compositor(&self) -> bool;
    fn compositor_features(&self) -> rune_gpu::Features;
    fn drop_runtime_and_pending(&mut self);

    fn core(&self) -> Option<&RuntimeCore>;
    fn core_mut(&mut self) -> Option<&mut RuntimeCore>;
    fn with_runtime_mut(&mut self, f: &mut dyn FnMut(&mut dyn IosRuntimeTarget));
    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver));
    fn with_scoped_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver));

    fn shared_connect(&self, wake: Waker);
    fn shared_set_visible(&self, visible: bool);
    fn shared_drain_window(&mut self, after: &mut dyn FnMut(bool));
    fn remote_notifications_has_pending(&self) -> bool;
    fn remote_notifications_drain(&mut self) -> bool;
    fn remote_notifications_shutdown(&mut self);

    fn run_on_edr_headroom(&mut self, headroom: EdrHeadroom);
    fn run_on_rest(&mut self);
    fn run_on_memory_warning(&mut self);
    fn trim_compositor_caches(&mut self, trim: crate::compose::CacheTrim) -> bool;
    fn run_on_close(&mut self);
    fn run_on_quit(&mut self);

    fn set_live_visible(&mut self, visible: bool);
    fn window_focus(&mut self, focused: bool);
    fn set_network_status(&mut self, status: NetworkStatus) -> bool;
    fn notify_network_path_change(&mut self);
    fn notify_clock_change(&mut self, kind: ClockChangeKind);
    fn scroll_to_top(&mut self) -> bool;
    fn has_on_screenshot(&self) -> bool;
    fn shake(&mut self) -> bool;
    fn screenshot(&mut self) -> bool;
    fn dispatch_window_platform_pointer(
        &mut self,
        id: u64,
        phase: TouchPhase,
        x: f32,
        y: f32,
        time_secs: f64,
        telemetry: PointerTelemetry,
    );
    fn dispatch_window_hover(&mut self, x: f32, y: f32, telemetry: PointerTelemetry) -> bool;
    fn pointer_target_at_window(&self, x: f32, y: f32) -> PointerTarget;
    fn system_context_menu_at_window(&self, x: f32, y: f32) -> Option<SystemContextMenuTarget>;
    fn invoke_system_context_menu_action(&mut self, path: &str, action_id: &str) -> bool;
    fn large_content_at_window(&self, x: f32, y: f32) -> Option<LargeContentItem>;
    fn activate_large_content_node_window(
        &mut self,
        id: rune_motion::NodeId,
        point: (f32, f32),
    ) -> bool;
    fn map_window_point(&self, x: f32, y: f32) -> Option<(f32, f32)>;
    fn evaluate_drop_operation(&self) -> Option<DragOperation>;
    fn begin_drag_out_at_window(&mut self, x: f32, y: f32) -> Option<DragOutStart>;
    fn key_up(&mut self, ev: KeyEvent);
    fn physical_then(&mut self, event: PhysicalInput, key: Option<KeyEvent>, base: Option<char>);
    fn physical_observation(&mut self, event: PhysicalInput);
    fn can_perform_edit_action(&mut self, action: EditAction) -> bool;
    fn perform_edit_action(&mut self, action: EditAction) -> bool;
    fn resolve_popup(&mut self, picked: Option<&str>) -> bool;
    fn poll_hidden(&mut self) -> bool;
    #[cfg(feature = "accessibility")]
    fn perform_magic_tap(&mut self) -> bool;
    #[cfg(feature = "accessibility")]
    fn perform_magic_tap_node(&mut self, target: rune_a11y::NodeId) -> bool;
}

struct PendingApp<S: 'static> {
    spec: AppSpec<S>,
    state: Box<S>,
    runtime_config: RuntimeConfig<S>,
}

struct TypedIosAppState<S: 'static> {
    pending: Option<PendingApp<S>>,
    compositor: Option<Box<dyn Compositor<S>>>,
    rt: Option<Box<Runtime<S>>>,
    shared: Arc<Shared<S>>,
    on_rest: Option<fn(&mut S, &mut Tx) -> bool>,
    on_memory_warning: Option<fn(&mut S, &mut Tx) -> bool>,
    on_close: Option<fn(&mut S, &mut Tx)>,
    on_quit: Option<fn(&mut S, &mut Tx)>,
    on_edr_headroom: Option<OnEdrHeadroom<S>>,
    remote_notifications: RemoteNotificationHost<S>,
}

impl<S: 'static> IosAppState for TypedIosAppState<S> {
    fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    fn start_runtime(&mut self, size: (f32, f32), env: Env, wake: Waker) -> Result<(), String> {
        let Some(pending) = self.pending.take() else {
            return Err("iOS host has neither a pending app nor a live LayerHost".into());
        };
        let rt = runtime_for_configured(
            &pending.spec,
            pending.state,
            size,
            env,
            wake,
            Some(pending.runtime_config),
        );
        self.rt = Some(rt);
        Ok(())
    }

    fn has_compositor(&self) -> bool {
        self.compositor.is_some()
    }

    fn compositor_features(&self) -> rune_gpu::Features {
        self.compositor.as_ref().map_or(rune_gpu::Features::empty(), |c| c.features())
    }

    fn drop_runtime_and_pending(&mut self) {
        // Match `LayerHost<S>`'s drop order (after `ErasedLayerHost` drops `core`): compositor,
        // then runtime, then any unstarted pending app.
        self.compositor = None;
        self.rt = None;
        self.pending = None;
    }

    fn core(&self) -> Option<&RuntimeCore> {
        self.rt.as_deref().map(Runtime::core)
    }

    fn core_mut(&mut self) -> Option<&mut RuntimeCore> {
        self.rt.as_deref_mut().map(Runtime::core_mut)
    }

    fn with_runtime_mut(&mut self, f: &mut dyn FnMut(&mut dyn IosRuntimeTarget)) {
        let Some(rt) = self.rt.as_deref_mut() else {
            return;
        };
        let mut target = TypedIosRuntime {
            rt,
            compositor: &mut self.compositor,
        };
        f(&mut target);
    }

    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        if let Some(rt) = self.rt.as_deref_mut() {
            let (core, mut app) = rt.split_mut();
            f(core, &mut app);
        }
    }

    fn with_scoped_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        if let Some(rt) = self.rt.as_deref_mut() {
            rt.with_scoped_driver(|core, app| f(core, app));
        }
    }

    fn shared_connect(&self, wake: Waker) {
        self.shared.connect(wake);
    }

    fn shared_set_visible(&self, visible: bool) {
        self.shared.set_visible(visible);
    }

    fn shared_drain_window(&mut self, after: &mut dyn FnMut(bool)) {
        if let Some(rt) = self.rt.as_deref_mut() {
            let _ = self.shared.drain_window(rt, after);
        }
    }

    fn remote_notifications_has_pending(&self) -> bool {
        self.remote_notifications.has_pending()
    }

    fn remote_notifications_drain(&mut self) -> bool {
        self.rt
            .as_deref_mut()
            .is_some_and(|rt| self.remote_notifications.drain(rt))
    }

    fn remote_notifications_shutdown(&mut self) {
        self.remote_notifications.shutdown();
    }

    fn run_on_edr_headroom(&mut self, headroom: EdrHeadroom) {
        if let (Some(rt), Some(on_edr)) = (self.rt.as_deref_mut(), self.on_edr_headroom) {
            let _ = rt.update_if(|s, tx| on_edr(s, headroom, tx));
        }
    }

    fn run_on_rest(&mut self) {
        if let (Some(rt), Some(on_rest)) = (self.rt.as_deref_mut(), self.on_rest) {
            let _ = rt.update_if(|s, tx| on_rest(s, tx));
        }
    }

    fn run_on_memory_warning(&mut self) {
        if let (Some(rt), Some(on_memory_warning)) =
            (self.rt.as_deref_mut(), self.on_memory_warning)
        {
            let _ = rt.update_if(|s, tx| on_memory_warning(s, tx));
        }
    }

    fn trim_compositor_caches(&mut self, trim: crate::compose::CacheTrim) -> bool {
        self.compositor.as_mut().is_some_and(|c| c.trim_caches(trim))
    }

    fn run_on_close(&mut self) {
        if let (Some(rt), Some(on_close)) = (self.rt.as_deref_mut(), self.on_close) {
            rt.update(|s, tx| on_close(s, tx));
        }
    }

    fn run_on_quit(&mut self) {
        if let (Some(rt), Some(on_quit)) = (self.rt.as_deref_mut(), self.on_quit) {
            rt.update(|s, tx| on_quit(s, tx));
        }
    }

    fn set_live_visible(&mut self, visible: bool) {
        if let Some(rt) = self.rt.as_deref_mut() {
            rt.set_live_visible(visible);
        }
    }

    fn window_focus(&mut self, focused: bool) {
        if let Some(rt) = self.rt.as_deref_mut() {
            rt.window_focus(focused);
        }
    }

    fn set_network_status(&mut self, status: NetworkStatus) -> bool {
        self.rt
            .as_deref_mut()
            .is_some_and(|rt| rt.set_network_status(status))
    }

    fn notify_network_path_change(&mut self) {
        if let Some(rt) = self.rt.as_deref_mut() {
            rt.notify_network_path_change();
        }
    }

    fn notify_clock_change(&mut self, kind: ClockChangeKind) {
        if let Some(rt) = self.rt.as_deref_mut() {
            rt.notify_clock_change(kind);
        }
    }

    fn scroll_to_top(&mut self) -> bool {
        self.rt.as_deref_mut().is_some_and(Runtime::scroll_to_top)
    }

    fn dispatch_window_platform_pointer(
        &mut self,
        id: u64,
        phase: TouchPhase,
        x: f32,
        y: f32,
        time_secs: f64,
        telemetry: PointerTelemetry,
    ) {
        if let Some(rt) = self.rt.as_deref_mut() {
            let _ = rt.dispatch_window_platform_pointer(id, phase, x, y, time_secs, telemetry);
        }
    }

    fn dispatch_window_hover(&mut self, x: f32, y: f32, telemetry: PointerTelemetry) -> bool {
        self.rt
            .as_deref_mut()
            .is_some_and(|rt| rt.dispatch_window_hover(x, y, telemetry))
    }

    fn pointer_target_at_window(&self, x: f32, y: f32) -> PointerTarget {
        self.rt
            .as_deref()
            .map_or_else(Default::default, |rt| rt.pointer_target_at_window(x, y))
    }

    fn system_context_menu_at_window(&self, x: f32, y: f32) -> Option<SystemContextMenuTarget> {
        self.rt.as_deref()?.system_context_menu_at_window(x, y)
    }

    fn invoke_system_context_menu_action(&mut self, path: &str, action_id: &str) -> bool {
        self.rt
            .as_deref_mut()
            .is_some_and(|rt| rt.invoke_system_context_menu_action(path, action_id))
    }

    fn large_content_at_window(&self, x: f32, y: f32) -> Option<LargeContentItem> {
        self.rt.as_deref()?.large_content_at_window(x, y)
    }

    fn activate_large_content_node_window(
        &mut self,
        id: rune_motion::NodeId,
        point: (f32, f32),
    ) -> bool {
        self.rt
            .as_deref_mut()
            .is_some_and(|rt| rt.activate_large_content_node_window(id, point))
    }

    fn map_window_point(&self, x: f32, y: f32) -> Option<(f32, f32)> {
        self.rt.as_deref()?.map_window_point(x, y)
    }

    fn evaluate_drop_operation(&self) -> Option<DragOperation> {
        self.rt.as_deref()?.evaluate_drop_operation()
    }

    fn begin_drag_out_at_window(&mut self, x: f32, y: f32) -> Option<DragOutStart> {
        let rt = self.rt.as_deref_mut()?;
        let mut start = rt.begin_drag_out_at_window(x, y)?;
        let core = rt.core_mut();
        let scale = core.env.scale;
        crate::render::offscreen::resolve_drag_item_image(&mut start.item, core, start.bounds, scale, None);
        Some(start)
    }

    fn key_up(&mut self, ev: KeyEvent) {
        if let Some(rt) = self.rt.as_deref_mut() {
            let _ = rt.key_up(ev);
        }
    }

    fn physical_then(&mut self, event: PhysicalInput, key: Option<KeyEvent>, base: Option<char>) {
        if let Some(rt) = self.rt.as_deref_mut() {
            let _ = rt.physical_then(event, key, base, None);
        }
    }

    fn physical_observation(&mut self, event: PhysicalInput) {
        if let Some(rt) = self.rt.as_deref_mut() {
            let _ = rt.physical_observation(event);
        }
    }

    fn can_perform_edit_action(&mut self, action: EditAction) -> bool {
        self.rt
            .as_deref_mut()
            .is_some_and(|rt| rt.can_perform_edit_action(action))
    }

    fn perform_edit_action(&mut self, action: EditAction) -> bool {
        self.rt
            .as_deref_mut()
            .is_some_and(|rt| rt.perform_edit_action(action))
    }

    fn resolve_popup(&mut self, picked: Option<&str>) -> bool {
        self.rt
            .as_deref_mut()
            .is_some_and(|rt| rt.resolve_popup(picked).is_ok())
    }

    fn poll_hidden(&mut self) -> bool {
        self.rt.as_deref_mut().is_some_and(Runtime::poll_hidden)
    }

    fn has_on_screenshot(&self) -> bool {
        if let Some(rt) = &self.rt {
            return rt.hooks.on_screenshot.is_some();
        }
        self.pending
            .as_ref()
            .is_some_and(|p| p.runtime_config.on_screenshot.is_some())
    }

    fn shake(&mut self) -> bool {
        self.rt.as_deref_mut().is_some_and(Runtime::shake)
    }

    fn screenshot(&mut self) -> bool {
        self.rt.as_deref_mut().is_some_and(Runtime::screenshot)
    }

    #[cfg(feature = "accessibility")]
    fn perform_magic_tap(&mut self) -> bool {
        self.rt
            .as_deref_mut()
            .is_some_and(Runtime::perform_magic_tap)
    }

    #[cfg(feature = "accessibility")]
    fn perform_magic_tap_node(&mut self, target: rune_a11y::NodeId) -> bool {
        self.rt
            .as_deref_mut()
            .is_some_and(|rt| rt.perform_magic_tap_node(target))
    }
}

/// Prepared, type-erased iOS app ready to wrap in `platform::ios`'s `BoxedApp` (after
/// `App::init` and `RemoteNotificationHost::from_app` have run).
#[doc(hidden)] pub struct PreparedIosApp {
    #[doc(hidden)] pub color_scheme: ColorScheme,
    #[doc(hidden)] pub system_chrome: SystemChrome,
    #[doc(hidden)] pub keep_awake: bool,
    #[doc(hidden)] pub inhibit_shortcuts: bool,
    #[doc(hidden)] pub wide_color: bool,
    #[doc(hidden)] pub wide_color_blend: WideColorBlend,
    #[doc(hidden)] pub wide_color_depth: WideColorDepth,
    #[doc(hidden)] pub frame_latency: Option<u32>,
    #[doc(hidden)] pub gpu: Option<crate::render::Gpu>,
    #[doc(hidden)] pub prewarm_effects: crate::PrewarmEffects,
    #[doc(hidden)] pub prewarm_shaders: Vec<crate::ShaderSpec>,
    #[doc(hidden)] pub observability: WindowObservability,
    #[doc(hidden)] pub on_window: Option<OnWindow>,
    #[doc(hidden)] pub on_window_released: Option<OnWindow>,
    #[doc(hidden)] pub on_ready: Option<OnWindow>,
    #[doc(hidden)] pub window_key: String,
    #[doc(hidden)] pub inspect_socket: Option<String>,
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    #[doc(hidden)] pub inspect_deny_input: bool,
    #[cfg(feature = "accessibility")]
    #[doc(hidden)] pub root_name: String,
    #[doc(hidden)] pub menus: MenuGuard,
    #[doc(hidden)] pub state: Box<dyn IosAppState>,
}

impl PreparedIosApp {
    #[doc(hidden)] pub fn from_app<S: 'static>(
        mut app: App<S>,
        subscribe: &mut dyn FnMut(MobileIncomingSinks),
    ) -> Self {
        subscribe(MobileIncomingSinks::from_app(&app));
        let remote_notifications = RemoteNotificationHost::from_app(&mut app);
        let color_scheme = app.color_scheme;
        let (system_chrome, keep_awake, inhibit_shortcuts) =
            (app.system_chrome, app.keep_awake, app.inhibit_shortcuts);
        let (wide_color, wide_color_blend, wide_color_depth, frame_latency) = (
            app.wide_color,
            app.wide_color_blend,
            app.wide_color_depth,
            app.frame_latency,
        );
        let gpu = app.gpu.take();
        let prewarm_effects = app.prewarm_effects;
        let prewarm_shaders = std::mem::take(&mut app.prewarm_shaders);
        let compositor = app.compositor.take();
        let observability = app.observability.take();
        let on_window = app.on_window.take();
        let on_window_released = app.on_window_released.take();
        let on_ready = app.on_ready.take();
        let on_rest = app.on_rest;
        let on_memory_warning = app.on_memory_warning;
        let on_close = app.on_close;
        let on_quit = app.on_quit;
        let on_edr_headroom = app.on_edr_headroom;
        let window_key = app.primary_window_key().to_owned();
        let inspect_socket = app.inspect_socket.take();
        #[cfg(any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "json"),
            test, feature = "test-hooks"
        ))]
        let inspect_deny_input = app.window_options.is_inspect_input_denied();
        let (spec, state, shared, mut runtime_config) = app.into_parts(None);
        runtime_config.trackpad_momentum.get_or_insert(true);
        let menus = MenuGuard::attach(&shared, false);
        #[cfg(feature = "accessibility")]
        let root_name = spec.title.as_ref().to_owned();
        Self {
            color_scheme,
            system_chrome,
            keep_awake,
            inhibit_shortcuts,
            wide_color,
            wide_color_blend,
            wide_color_depth,
            frame_latency,
            gpu,
            prewarm_effects,
            prewarm_shaders,
            observability,
            on_window,
            on_window_released,
            on_ready,
            window_key,
            inspect_socket,
            #[cfg(any(
                feature = "tooling",
                feature = "hot",
                all(debug_assertions, feature = "json"),
                test, feature = "test-hooks"
            ))]
            inspect_deny_input,
            #[cfg(feature = "accessibility")]
            root_name,
            menus,
            state: Box::new(TypedIosAppState {
                pending: Some(PendingApp {
                    spec,
                    state,
                    runtime_config,
                }),
                rt: None,
                shared,
                compositor,
                on_rest,
                on_memory_warning,
                on_close,
                on_quit,
                on_edr_headroom,
                remote_notifications,
            }),
        }
    }
}

#[allow(clippy::type_complexity)]
#[doc(hidden)] pub type IosAppInit = Box<dyn FnOnce(&mut dyn FnMut(MobileIncomingSinks)) -> PreparedIosApp>;

/// Deferred, type-erased iOS [`App`] preserving `platform::ios`'s pre-`init` startup sequence
/// (main-thread check, optional `embed::prewarm()`, and `incoming::prepare()` /
/// `remote_notification::prepare()`).
#[doc(hidden)] pub struct ErasedIosApp {
    #[doc(hidden)] pub cpu_first: CpuFirst,
    #[doc(hidden)] pub has_gpu: bool,
    #[doc(hidden)] pub compositor_features: rune_gpu::Features,
    init: IosAppInit,
}

impl ErasedIosApp {
    #[doc(hidden)] pub fn from_app<S: 'static>(app: App<S>) -> Self {
        let compositor_features = app.compositor.as_ref().map_or(rune_gpu::Features::empty(), |c| c.features());
        Self {
            cpu_first: app.cpu_first,
            has_gpu: app.gpu.is_some(),
            compositor_features,
            init: Box::new(move |subscribe| PreparedIosApp::from_app(app, subscribe)),
        }
    }

    #[doc(hidden)] pub fn prepare(self, subscribe: &mut dyn FnMut(MobileIncomingSinks)) -> PreparedIosApp {
        (self.init)(subscribe)
    }
}
