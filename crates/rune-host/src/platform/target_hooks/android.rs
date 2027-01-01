//! Non-generic Android page erasure boundary decoupling `window/spec/erased.rs` (and the future
//! `rune-host` crate) from `platform::android`.

use std::rc::Rc;
use std::sync::Arc;

use crate::ColorScheme;
use crate::app::saved_state::{SaveOutcome, SavedStateHooks};
use crate::app::shared_runtime::{HostRuntime, SharedWindowDefaults, shared_runtime_for_spec};
use crate::app::shell_hooks::OnShare;
use crate::app::{
    AppSpec, CloseResponse, OnWindow, RuntimeConfig, Shared, WindowRequests, runtime_for_configured,
};
use crate::compose::Compositor;
use crate::el::Tx;
#[cfg(target_os = "android")]
use crate::frame::compositor::{self, CompositorArgs};
use crate::frame::encoded::{FrameReports, OnFrameDrawn, OnFrameEncoded};
use crate::frame::stage::{
    HostObservability, ObservationRegistration, StageRegistration, WindowObservability,
    new_host_observability,
};
#[cfg(target_os = "android")]
use crate::runtime::Runtime;
use crate::runtime::{AppDriver, Env, RuntimeCore, SharedState, Waker};
use crate::window::WindowHandle;
use crate::windows::WindowSpec;

use super::incoming::MobileIncomingSinks;

/// Non-generic scoped runtime and compositor view passed to `AndroidSurface::draw_page`.
#[cfg(target_os = "android")]
#[doc(hidden)] pub trait AndroidDrawTarget {
    fn core(&self) -> &RuntimeCore;
    fn core_mut(&mut self) -> &mut RuntimeCore;
    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver));
    fn has_compositor(&self) -> bool;
    fn compositor_animating(&self) -> bool;
    fn compositor_draws_own(&self) -> bool;
    fn render_compositor(&mut self, args: CompositorArgs<'_>) -> bool;
    fn run_on_frame_drawn(&mut self);
}

#[cfg(target_os = "android")]
struct TypedAndroidDrawTarget<'a, S: 'static> {
    rt: &'a mut Runtime<S>,
    compositor: &'a mut Option<Box<dyn Compositor<S>>>,
    on_frame_drawn: &'a mut Option<OnFrameDrawn<S>>,
}

#[cfg(target_os = "android")]
impl<S: 'static> AndroidDrawTarget for TypedAndroidDrawTarget<'_, S> {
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

    fn has_compositor(&self) -> bool {
        self.compositor.is_some()
    }

    fn compositor_animating(&self) -> bool {
        self.compositor.as_ref().is_some_and(|c| c.animating())
    }

    fn compositor_draws_own(&self) -> bool {
        self.compositor.as_ref().is_some_and(|c| c.draws_own())
    }

    fn render_compositor(&mut self, args: CompositorArgs<'_>) -> bool {
        compositor::render(self.compositor.as_deref_mut(), self.rt, args)
    }

    fn run_on_frame_drawn(&mut self) {
        if let Some(hook) = self.on_frame_drawn.as_mut() {
            hook(self.rt);
        }
    }
}

/// Type-erased typed state, runtime, compositor, and `App<S>` hooks owned by an Android stack page.
#[doc(hidden)] pub trait AndroidPageState {
    fn is_started(&self) -> bool;
    fn has_pending(&self) -> bool;
    fn core(&self) -> Option<&RuntimeCore>;
    fn core_mut(&mut self) -> Option<&mut RuntimeCore>;
    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver));
    fn has_compositor(&self) -> bool;
    fn compositor_features(&self) -> rune_gpu::Features;
    #[cfg(target_os = "android")]
    fn compositor_animating(&self) -> bool;
    #[cfg(target_os = "android")]
    fn release_compositor_gpu(&mut self);
    fn trim_compositor_caches(&mut self, trim: crate::compose::CacheTrim) -> bool;
    fn has_back_gesture_handler(&self) -> bool;
    fn device_signal_mask(&self) -> i32;
    fn connect_shared(&mut self, wake: Waker);
    fn set_shared_visible(&self, visible: bool);
    fn has_shared_updates(&self) -> bool;
    fn take_shared_window_requests(&self) -> WindowRequests;
    fn drain_shared(&mut self) -> WindowRequests;
    fn has_pending_shared_windows(&self) -> bool;
    fn take_pending_shared_windows(
        &mut self,
        waker: Waker,
        defaults: Option<&SharedWindowDefaults>,
    ) -> Vec<crate::AnyWindowSpec>;
    fn save_state(&mut self) -> SaveOutcome;
    fn restore_state(&mut self, bytes: &[u8]) -> bool;
    fn take_initial_saved_state(&mut self) -> Option<Vec<u8>>;
    fn clear_staged_initial_saved_state(&mut self);
    fn start_runtime(
        &mut self,
        viewport: (f32, f32),
        env: Env,
        wake: Waker,
        defaults: Option<&SharedWindowDefaults>,
    ) -> bool;
    #[cfg(target_os = "android")]
    fn srgb_blend(&self) -> bool;
    fn has_on_close_request(&self) -> bool;
    fn run_on_close_request(&mut self) -> Option<CloseResponse>;
    fn has_on_close(&self) -> bool;
    fn run_on_close(&mut self) -> bool;
    fn has_on_quit(&self) -> bool;
    fn take_and_run_on_quit(&mut self) -> bool;
    fn run_trim_hooks(&mut self, invoke_rest: bool, invoke_memory_warning: bool) -> (bool, bool);
    #[cfg(target_os = "android")]
    fn with_draw_target(&mut self, f: &mut dyn FnMut(&mut dyn AndroidDrawTarget));
    #[cfg(any(test, feature = "test-hooks"))]
    fn run_on_frame_drawn(&mut self);
}

enum PendingPage<S: 'static> {
    Owned {
        spec: AppSpec<S>,
        state: Box<S>,
        runtime_config: RuntimeConfig<S>,
    },
    PrimaryShared {
        spec: AppSpec<S>,
        shared_state: Rc<SharedState<S>>,
        runtime_config: RuntimeConfig<S>,
    },
    SharedSecondary {
        spec: Box<crate::SharedWindowSpec<S>>,
        shared_state: Rc<SharedState<S>>,
    },
}

struct TypedAndroidPageState<S: 'static> {
    shared: Arc<Shared<S>>,
    compositor: Option<Box<dyn Compositor<S>>>,
    on_close_request: Option<fn(&mut S, &mut Tx) -> CloseResponse>,
    on_close: Option<fn(&mut S, &mut Tx)>,
    on_quit: Option<fn(&mut S, &mut Tx)>,
    on_rest: Option<fn(&mut S, &mut Tx) -> bool>,
    on_memory_warning: Option<fn(&mut S, &mut Tx) -> bool>,
    on_share: Option<OnShare<S>>,
    #[cfg(any(target_os = "android", test, feature = "test-hooks"))]
    on_frame_drawn: Option<OnFrameDrawn<S>>,
    saved_state: SavedStateHooks<S>,
    pending: Option<PendingPage<S>>,
    rt: Option<HostRuntime<S>>,
}

impl<S: 'static> AndroidPageState for TypedAndroidPageState<S> {
    fn is_started(&self) -> bool { self.rt.is_some() }
    fn has_pending(&self) -> bool { self.pending.is_some() }
    fn core(&self) -> Option<&RuntimeCore> { self.rt.as_ref().map(HostRuntime::core) }
    fn core_mut(&mut self) -> Option<&mut RuntimeCore> { self.rt.as_mut().map(HostRuntime::core_mut) }
    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        if let Some(rt) = &mut self.rt { rt.with_driver(f); }
    }
    fn has_compositor(&self) -> bool { self.compositor.is_some() }
    fn compositor_features(&self) -> rune_gpu::Features { self.compositor.as_ref().map_or(rune_gpu::Features::empty(), |c| c.features()) }

    #[cfg(target_os = "android")]
    fn compositor_animating(&self) -> bool {
        self.compositor.as_ref().is_some_and(|c| c.animating())
    }

    #[cfg(target_os = "android")]
    fn release_compositor_gpu(&mut self) {
        if let Some(c) = self.compositor.as_mut() {
            c.release_gpu();
        }
    }
    fn trim_compositor_caches(&mut self, trim: crate::compose::CacheTrim) -> bool {
        self.compositor.as_mut().is_some_and(|c| c.trim_caches(trim))
    }

    fn has_back_gesture_handler(&self) -> bool {
        if let Some(rt) = &self.rt {
            return rt.core().has_back_gesture_handler(rt.has_on_back_gesture());
        }
        match &self.pending {
            Some(
                PendingPage::Owned { runtime_config, .. }
                | PendingPage::PrimaryShared { runtime_config, .. },
            ) => runtime_config.on_back_gesture.is_some(),
            Some(PendingPage::SharedSecondary { spec, .. }) => spec.on_back_gesture.is_some(),
            None => false,
        }
    }
    fn device_signal_mask(&self) -> i32 {
        if let Some(rt) = &self.rt { return rt.device_signal_mask(); }
        match &self.pending {
            Some(PendingPage::Owned { runtime_config: c, .. } | PendingPage::PrimaryShared { runtime_config: c, .. }) =>
                i32::from(c.on_shake.is_some()) | (i32::from(c.on_screenshot.is_some()) << 1),
            _ => 0,
        }
    }

    fn connect_shared(&mut self, wake: Waker) {
        if let Some(rt) = &mut self.rt {
            rt.update_peer_waker(wake.clone());
        }
        self.shared.connect(wake);
    }

    fn set_shared_visible(&self, visible: bool) {
        self.shared.set_visible(visible);
    }

    fn has_shared_updates(&self) -> bool {
        self.shared.has_updates()
    }

    fn take_shared_window_requests(&self) -> WindowRequests {
        self.shared.core.take_window()
    }

    fn drain_shared(&mut self) -> WindowRequests {
        let Some(rt) = &mut self.rt else {
            return self.shared.core.take_window();
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut updated = false;
            let mut batch =
                self.shared
                    .drain_window_with_share(rt, self.on_share.as_ref(), |changed| {
                        updated |= changed
                    });
            batch.woken |= updated;
            rt.sync_shared_revision();
            batch
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (&self.on_share, rt);
            self.shared.core.take_window()
        }
    }

    fn has_pending_shared_windows(&self) -> bool {
        self.rt
            .as_ref()
            .is_some_and(|rt| !rt.core().host.pending_shared_windows.is_empty())
            || self.shared.has_shared_windows()
    }

    fn take_pending_shared_windows(
        &mut self,
        waker: Waker,
        defaults: Option<&SharedWindowDefaults>,
    ) -> Vec<crate::AnyWindowSpec> {
        let Some(rt) = &mut self.rt else {
            return Vec::new();
        };
        let from_handle = self.shared.take_shared_windows();
        rt.take_pending_shared_windows(waker, defaults, from_handle)
    }

    fn save_state(&mut self) -> SaveOutcome {
        if let Some(rt) = &mut self.rt {
            let hooks = &mut self.saved_state;
            return rt.with_scoped_state_ref(|s| hooks.save(s));
        }
        match &self.pending {
            Some(PendingPage::Owned { state, .. }) => self.saved_state.save(state),
            Some(PendingPage::PrimaryShared { shared_state, .. }) => {
                let state = shared_state.borrow();
                self.saved_state.save(&state)
            }
            Some(PendingPage::SharedSecondary { .. }) | None => SaveOutcome::Empty,
        }
    }

    fn restore_state(&mut self, bytes: &[u8]) -> bool {
        if let Some(pending) = &mut self.pending {
            let applied = match pending {
                PendingPage::Owned { state, .. } => self.saved_state.restore(state, bytes),
                PendingPage::PrimaryShared { shared_state, .. } => {
                    let mut state = shared_state.borrow_mut();
                    self.saved_state.restore(&mut state, bytes)
                }
                PendingPage::SharedSecondary { .. } => false,
            };
            if applied {
                let discarded = self.saved_state.take_initial();
                drop(discarded);
            }
            return applied;
        }
        if let Some(rt) = &mut self.rt {
            if !self.saved_state.has_restore() {
                return false;
            }
            let hooks = &mut self.saved_state;
            let mut applied = false;
            rt.update(|state, _| {
                applied = hooks.restore(state, bytes);
            });
            if applied {
                let discarded = self.saved_state.take_initial();
                drop(discarded);
            }
            return applied;
        }
        false
    }

    fn take_initial_saved_state(&mut self) -> Option<Vec<u8>> {
        self.saved_state.take_initial()
    }

    fn clear_staged_initial_saved_state(&mut self) {
        self.saved_state.clear_staged_initial();
    }

    fn start_runtime(
        &mut self,
        viewport: (f32, f32),
        env: Env,
        wake: Waker,
        defaults: Option<&SharedWindowDefaults>,
    ) -> bool {
        if self.rt.is_some() {
            return true;
        }
        let Some(pending) = self.pending.take() else {
            return false;
        };
        let rt = match pending {
            PendingPage::Owned {
                spec,
                state,
                runtime_config,
            } => HostRuntime::Owned(runtime_for_configured(
                &spec,
                state,
                viewport,
                env,
                wake,
                Some(runtime_config),
            )),
            PendingPage::PrimaryShared {
                spec,
                shared_state,
                runtime_config,
            } => {
                let state = Box::new(shared_state.take_state_for_init());
                let owned = runtime_for_configured(
                    &spec,
                    state,
                    viewport,
                    env,
                    wake.clone(),
                    Some(runtime_config),
                );
                let defaults = defaults.cloned().unwrap_or_default();
                HostRuntime::from_owned_with_shared(owned, shared_state, wake, defaults)
            }
            PendingPage::SharedSecondary { spec, shared_state } => HostRuntime::Shared(
                shared_runtime_for_spec(&spec, shared_state, viewport, env, wake, None, true),
            ),
        };
        self.rt = Some(rt);
        true
    }

    #[cfg(target_os = "android")]
    fn srgb_blend(&self) -> bool {
        self.rt.as_ref().map_or_else(
            || match self.pending.as_ref() {
                Some(
                    PendingPage::Owned { runtime_config, .. }
                    | PendingPage::PrimaryShared { runtime_config, .. },
                ) => runtime_config.srgb_blend,
                Some(PendingPage::SharedSecondary { spec, shared_state }) => {
                    spec.srgb_blend.unwrap_or_else(|| {
                        shared_state
                            .defaults_clone::<SharedWindowDefaults>()
                            .srgb_blend
                    })
                }
                None => true,
            },
            |rt| rt.core().srgb_blend(),
        )
    }

    fn has_on_close_request(&self) -> bool {
        self.on_close_request.is_some()
    }

    fn run_on_close_request(&mut self) -> Option<CloseResponse> {
        let f = self.on_close_request?;
        let rt = self.rt.as_mut()?;
        let mut response = CloseResponse::Close;
        rt.update(|s, tx| {
            response = f(s, tx);
        });
        Some(response)
    }

    fn has_on_close(&self) -> bool {
        self.on_close.is_some()
    }

    fn run_on_close(&mut self) -> bool {
        let Some(f) = self.on_close else {
            return false;
        };
        let Some(rt) = &mut self.rt else {
            return false;
        };
        rt.update(f);
        true
    }

    fn has_on_quit(&self) -> bool {
        self.on_quit.is_some()
    }

    fn take_and_run_on_quit(&mut self) -> bool {
        let Some(f) = self.on_quit.take() else {
            return false;
        };
        let Some(rt) = &mut self.rt else {
            return false;
        };
        rt.update(f);
        true
    }

    fn run_trim_hooks(&mut self, invoke_rest: bool, invoke_memory_warning: bool) -> (bool, bool) {
        let Some(rt) = &mut self.rt else {
            return (false, false);
        };
        let mut stale = false;
        let mut invoked_hook = false;
        if invoke_rest && let Some(on_rest) = self.on_rest {
            invoked_hook = true;
            stale |= rt.update_if(on_rest);
        }
        if invoke_memory_warning && let Some(on_memory_warning) = self.on_memory_warning {
            invoked_hook = true;
            stale |= rt.update_if(on_memory_warning);
        }
        (invoked_hook, stale)
    }

    #[cfg(target_os = "android")]
    fn with_draw_target(&mut self, f: &mut dyn FnMut(&mut dyn AndroidDrawTarget)) {
        let Some(rt) = &mut self.rt else {
            return;
        };
        let compositor = &mut self.compositor;
        let on_frame_drawn = &mut self.on_frame_drawn;
        rt.with_runtime_mut(|rt| {
            let mut target = TypedAndroidDrawTarget {
                rt,
                compositor,
                on_frame_drawn,
            };
            f(&mut target);
        });
    }

    #[cfg(any(test, feature = "test-hooks"))]
    fn run_on_frame_drawn(&mut self) {
        if let (Some(rt), Some(hook)) = (&mut self.rt, self.on_frame_drawn.as_mut()) {
            rt.with_runtime_mut(|rt| hook(rt));
        }
    }
}

/// Type-erased unstarted Android stack page produced by `AnyWindowSpec::into_android_page`.
#[doc(hidden)] pub struct ErasedAndroidPage {
    #[doc(hidden)] pub key: String,
    #[doc(hidden)] pub keep_running: bool,
    #[doc(hidden)] pub start_visible: bool,
    #[doc(hidden)] pub transparent: bool,
    #[doc(hidden)] pub present_mode: Option<rune_gpu::PresentMode>,
    #[doc(hidden)] pub gpu: Option<crate::render::Gpu>,
    #[cfg(all(
        not(target_arch = "wasm32"),
        any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "json"),
            test, feature = "test-hooks"
        )
    ))]
    #[doc(hidden)] pub inspect_deny_input: bool,
    #[doc(hidden)] pub exclude_from_capture: bool,
    #[doc(hidden)] pub inhibit_shortcuts: bool,
    #[doc(hidden)] pub color_scheme: ColorScheme,
    #[doc(hidden)] pub prewarm_effects: crate::PrewarmEffects,
    #[doc(hidden)] pub prewarm_effects_explicit: bool,
    #[doc(hidden)] pub prewarm_shaders: Vec<crate::ShaderSpec>,
    #[doc(hidden)] pub handle: WindowHandle,
    #[doc(hidden)] pub shared_defaults: Option<SharedWindowDefaults>,
    #[doc(hidden)] pub on_created: Option<Box<dyn FnOnce(WindowHandle)>>,
    #[doc(hidden)] pub on_window: Option<OnWindow>,
    #[doc(hidden)] pub on_window_released: Option<OnWindow>,
    #[doc(hidden)] pub on_ready: Option<OnWindow>,
    #[doc(hidden)] pub frame_reports: FrameReports,
    #[doc(hidden)] pub observability: HostObservability,
    #[doc(hidden)] pub state: Box<dyn AndroidPageState>,
}

impl ErasedAndroidPage {
    #[doc(hidden)] pub fn from_spec<S: 'static>(
        spec: WindowSpec<S>,
        handle: Option<WindowHandle>,
        secondary: bool,
        subscribe: &mut dyn FnMut(MobileIncomingSinks),
    ) -> Self {
        let WindowSpec {
            mut app,
            options,
            key,
            on_created,
        } = spec;
        subscribe(MobileIncomingSinks::from_app(&app));
        let handle = handle.unwrap_or_else(|| WindowHandle::new(&key));
        let start_visible = app.open && options.visible;
        let transparent = options.transparent;
        let present_mode = app.present_mode;
        let gpu = app.gpu.take();
        #[cfg(all(
            not(target_arch = "wasm32"),
            any(
                feature = "tooling",
                feature = "hot",
                all(debug_assertions, feature = "json"),
                test, feature = "test-hooks"
            )
        ))]
        let inspect_deny_input = options.is_inspect_input_denied();
        let exclude_from_capture = app.exclude_from_capture.unwrap_or(false);
        let inhibit_shortcuts = app.inhibit_shortcuts;
        handle.seed_inhibit_shortcuts(inhibit_shortcuts);
        let keep_running = app.keep_running || secondary;
        let color_scheme = app.color_scheme;
        let prewarm_effects = app.prewarm_effects;
        let prewarm_effects_explicit = app.prewarm_effects_explicit;
        let compositor = app.compositor.take();
        let on_window = app.on_window.take();
        let on_window_released = app.on_window_released.take();
        let on_ready = app.on_ready.take();
        let on_close_request = app.on_close_request;
        let on_close = app.on_close;
        let on_quit = app.on_quit;
        let on_rest = app.on_rest;
        let on_memory_warning = app.on_memory_warning;
        let on_share = app.on_share.take();
        let on_frame_encoded = app.on_frame_encoded.take();
        #[cfg(any(target_os = "android", test, feature = "test-hooks"))]
        let on_frame_drawn = app.on_frame_drawn.take();
        let observability = new_host_observability(app.observability.take(), Some(&key));
        let frame_reports = FrameReports::with_observability(
            on_frame_encoded,
            observability.wants_stages(),
            observability.observation_slot(),
            Some(&key),
        );
        let saved_state = std::mem::take(&mut app.saved_state);
        let shared_defaults = SharedWindowDefaults::from_app(&app);
        let prewarm_shaders = std::mem::take(&mut app.prewarm_shaders);
        let shared_state = app.shared_state.take();
        let (app_spec, state, shared, runtime_config) = app.into_parts(None);
        #[cfg(not(target_arch = "wasm32"))] handle.bind_update_sink(shared.core.id(), &shared);
        let pending = match shared_state {
            Some(ss) => {
                ss.install(*state);
                ss.set_defaults_any(Box::new(shared_defaults.clone()));
                ss.set_turn_scope(runtime_config.turn_scope);
                PendingPage::PrimaryShared {
                    spec: app_spec,
                    shared_state: ss,
                    runtime_config,
                }
            }
            None => PendingPage::Owned {
                spec: app_spec,
                state,
                runtime_config,
            },
        };
        Self {
            key,
            keep_running,
            start_visible,
            transparent,
            present_mode,
            #[cfg(all(
                not(target_arch = "wasm32"),
                any(
                    feature = "tooling",
                    feature = "hot",
                    all(debug_assertions, feature = "json"),
                    test, feature = "test-hooks"
                )
            ))]
            inspect_deny_input,
            exclude_from_capture,
            inhibit_shortcuts,
            color_scheme,
            prewarm_effects,
            prewarm_effects_explicit,
            prewarm_shaders,
            handle,
            gpu,
            shared_defaults: Some(shared_defaults),
            on_created,
            on_window,
            on_window_released,
            on_ready,
            frame_reports,
            observability,
            state: Box::new(TypedAndroidPageState {
                shared,
                compositor,
                on_close_request,
                on_close,
                on_quit,
                on_rest,
                on_memory_warning,
                on_share,
                #[cfg(any(target_os = "android", test, feature = "test-hooks"))]
                on_frame_drawn,
                saved_state,
                pending: Some(pending),
                rt: None,
            }),
        }
    }

    #[doc(hidden)] pub fn from_shared_spec<S: 'static>(
        mut spec: crate::SharedWindowSpec<S>,
        shared_state: Rc<SharedState<S>>,
        handle: WindowHandle,
    ) -> Self {
        let key = spec.key.clone();
        let keep_running = spec.keep_running;
        let start_visible = spec.options.visible;
        let transparent = spec.options.transparent;
        #[cfg(all(
            not(target_arch = "wasm32"),
            any(
                feature = "tooling",
                feature = "hot",
                all(debug_assertions, feature = "json"),
                test, feature = "test-hooks"
            )
        ))]
        let inspect_deny_input = spec.options.is_inspect_input_denied();
        let inhibit_shortcuts = spec.inhibit_shortcuts;
        handle.seed_inhibit_shortcuts(inhibit_shortcuts);
        let on_close_request = spec.on_close_request;
        let on_close = spec.on_close;
        let compositor = spec.take_compositor();
        let on_created = spec
            .on_created
            .map(|f| Box::new(f) as Box<dyn FnOnce(WindowHandle)>);
        let on_ready = spec
            .on_ready
            .map(|mut f| Box::new(move |h: &WindowHandle| f(h)) as OnWindow);
        let defaults = shared_state.defaults_clone::<SharedWindowDefaults>();
        let color_scheme = spec.color_scheme.unwrap_or(defaults.color_scheme);
        let present_mode = match (spec.present_mode, spec.vsync) {
            (Some(mode), _) => Some(mode),
            (None, Some(_)) => None,
            (None, None) => defaults.present_mode,
        };
        let prewarm_effects = defaults.prewarm_effects;
        let prewarm_effects_explicit = defaults.prewarm_effects_explicit;
        let prewarm_shaders = spec
            .prewarm_shaders
            .take()
            .unwrap_or_else(|| defaults.prewarm_shaders.clone());
        #[cfg(any(target_os = "android", test, feature = "test-hooks"))]
        let on_frame_drawn = spec
            .on_frame_drawn
            .take()
            .map(|mut f| Box::new(move |rt: &crate::Runtime<S>| f(rt)) as OnFrameDrawn<S>);
        let on_frame_encoded = spec
            .on_frame_encoded
            .take()
            .map(|mut f| Box::new(move |e: &crate::FrameEncoded| f(e)) as OnFrameEncoded);
        let on_frame_stage = spec
            .on_frame_stage
            .take()
            .map(|(gate, mut f)| StageRegistration {
                gate,
                hook: Box::new(move |e: &crate::FrameStageEvent| f(e)),
            });
        let on_frame_observation =
            spec.on_frame_observation
                .take()
                .map(|(gate, mut f)| ObservationRegistration {
                    gate,
                    hook: Box::new(move |e: crate::FrameObservation<'_>| f(e)),
                });
        let observability = new_host_observability(
            WindowObservability {
                on_frame_stage,
                on_frame_observation,
                ..Default::default()
            },
            Some(&key),
        );
        let frame_reports = FrameReports::with_observability(
            on_frame_encoded,
            observability.wants_stages(),
            observability.observation_slot(),
            Some(&key),
        );
        let shared: Arc<Shared<S>> = Arc::default(); #[cfg(not(target_arch = "wasm32"))] handle.bind_update_sink(defaults.owner_app_id, &shared);
        Self {
            key,
            keep_running,
            start_visible,
            transparent,
            present_mode,
            #[cfg(all(
                not(target_arch = "wasm32"),
                any(
                    feature = "tooling",
                    feature = "hot",
                    all(debug_assertions, feature = "json"),
                    test, feature = "test-hooks"
                )
            ))]
            inspect_deny_input,
            exclude_from_capture: false,
            inhibit_shortcuts,
            color_scheme,
            prewarm_effects,
            prewarm_effects_explicit,
            prewarm_shaders,
            handle,
            gpu: None,
            shared_defaults: Some(defaults),
            on_created,
            on_window: None,
            on_window_released: None,
            on_ready,
            frame_reports,
            observability,
            state: Box::new(TypedAndroidPageState {
                shared,
                compositor,
                on_close_request,
                on_close,
                on_quit: None,
                on_rest: None,
                on_memory_warning: None,
                on_share: None,
                #[cfg(any(target_os = "android", test, feature = "test-hooks"))]
                on_frame_drawn,
                saved_state: SavedStateHooks::default(),
                pending: Some(PendingPage::SharedSecondary {
                    spec: Box::new(crate::SharedWindowSpec {
                        on_created: None,
                        on_ready: None,
                        ..spec
                    }),
                    shared_state,
                }),
                rt: None,
            }),
        }
    }
}
