//! Page entries and the state they retain before and after runtime initialization.

mod lifecycle;

use std::rc::Rc;
use std::sync::Arc;

use crate::ColorScheme;
use crate::app::{AppSpec, CloseResponse, RuntimeConfig, Shared};
use crate::compose::Compositor;
use crate::el::Tx;
#[cfg(target_os = "android")]
use crate::frame::clock::FrameClock;
#[cfg(target_os = "android")]
use crate::platform::embed_frame::EmbedDamage;
#[cfg(target_os = "android")]
use crate::render::Renderer;
use crate::app::shared_runtime::{HostRuntime, SharedWindowDefaults};
use crate::runtime::{SharedState, Waker};
use crate::window::WindowHandle;
use crate::windows::WindowSpec;

#[cfg(target_os = "android")]
use crate::platform::android::ime_window::ImeWindow;

use super::AndroidPage;

/// Display, inset, and theme state shared across every page in the Android activity.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StackEnv {
    pub(crate) viewport: (f32, f32),
    pub(crate) scale: f32,
    pub(crate) dark: bool,
    pub(crate) safe_area: [f32; 4],
    pub(crate) keyboard_inset: f32,
    pub(crate) display_features: Option<Rc<[crate::DisplayFeature]>>,
    pub(crate) touch_controls: bool,
    pub(crate) touch_long_press: Option<f64>,
    pub(crate) accent: crate::SystemAccent,
    pub(crate) reduced_transparency: bool,
    pub(crate) reduced_motion: bool,
    pub(crate) increased_contrast: bool,
    pub(crate) text_scale: f32,
    pub(crate) languages: Option<Rc<[String]>>,
    pub(crate) network_status: Option<crate::NetworkStatus>,
    pub(crate) hour_cycle: Option<crate::HourCycle>,
}

impl Default for StackEnv {
    fn default() -> Self {
        Self {
            viewport: (360.0, 800.0),
            scale: 1.0,
            dark: true,
            safe_area: [0.0; 4],
            keyboard_inset: 0.0,
            display_features: None,
            touch_controls: true,
            touch_long_press: None,
            accent: crate::SystemAccent::DEFAULT,
            reduced_transparency: false,
            reduced_motion: false,
            increased_contrast: false,
            text_scale: crate::platform::text_scale::DEFAULT,
            languages: None,
            network_status: None,
            hour_cycle: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::platform::android) enum PageShellAction {
    None,
    Close,
    UserCloseRequest,
}

/// Type-erased page entry created from a `WindowSpec<S>` / `AnyWindowSpec`.
pub(crate) struct PageEntry(pub(in crate::platform::android) Box<dyn AndroidPage>);

impl PageEntry {
    pub(crate) fn from_spec<S: 'static>(
        spec: WindowSpec<S>,
        handle: Option<WindowHandle>,
        secondary: bool,
    ) -> Self {
        let WindowSpec {
            mut app,
            options,
            key,
            on_created,
        } = spec;
        let incoming = crate::open_url::incoming::listen(&app);
        let handle = handle.unwrap_or_else(|| WindowHandle::new(&key));
        let start_visible = app.open && options.visible;
        let transparent = options.transparent;
        let present_mode = app.present_mode;
        #[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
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
        let on_frame_drawn = app.on_frame_drawn.take();
        let observability = crate::frame::stage::new_host_observability(
            app.observability.take(),
            Some(&key),
        );
        let frame_reports = crate::frame::encoded::FrameReports::with_observability(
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
        Self(Box::new(TypedPage {
            key,
            keep_running,
            start_visible,
            transparent,
            present_mode,
            #[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
            inspect_deny_input,
            exclude_from_capture,
            inhibit_shortcuts,
            color_scheme,
            prewarm_effects,
            prewarm_effects_explicit,
            prewarm_shaders,
            handle,
            shared,
            shared_waker: Arc::new(|| {}),
            shared_defaults: Some(shared_defaults),
            compositor,
            on_created,
            on_window,
            on_window_released,
            on_ready,
            on_close_request,
            on_close,
            on_quit,
            on_rest,
            on_memory_warning,
            on_share,
            on_frame_drawn,
            frame_reports,
            observability,
            #[cfg(target_os = "android")]
            gpu_telemetry: None,
            saved_state,
            saved_state_delivered: false,
            pending: Some(pending),
            rt: None,
            #[cfg(target_os = "android")]
            clipboard: crate::clipboard::Client::default(),
            #[cfg(target_os = "android")]
            frame_capture: crate::frame::capture::CaptureClient::default(),
            #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
            presented_frames: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            #[cfg(target_os = "android")]
            ime_window: ImeWindow::default(),
            #[cfg(target_os = "android")]
            clock: None,
            #[cfg(target_os = "android")]
            renderer: None,
            #[cfg(target_os = "android")]
            damage: EmbedDamage::default(),
            #[cfg(target_os = "android")]
            renderer_generation: 0,
            #[cfg(target_os = "android")]
            renderer_gpu_generation: 0,
            env_touch_controls: true,
            focused: false,
            _incoming: incoming,
            ready_notified: false,
            announced: false,
        }))
    }

    pub(crate) fn from_shared_spec<S: 'static>(
        mut spec: crate::SharedWindowSpec<S>,
        shared_state: Rc<SharedState<S>>,
        handle: WindowHandle,
    ) -> Self {
        let key = spec.key.clone();
        let keep_running = spec.keep_running;
        let start_visible = spec.options.visible;
        let transparent = spec.options.transparent;
        #[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
        let inspect_deny_input = spec.options.is_inspect_input_denied();
        let color_scheme = spec.color_scheme;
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
            .map(|mut f| Box::new(move |h: &WindowHandle| f(h)) as crate::app::OnWindow);
        let defaults = shared_state.defaults_clone::<SharedWindowDefaults>();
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
        let on_frame_drawn = spec
            .on_frame_drawn
            .take()
            .map(|mut f| Box::new(move |rt: &crate::Runtime<S>| f(rt)) as crate::frame::encoded::OnFrameDrawn<S>);
        let on_frame_encoded = spec
            .on_frame_encoded
            .take()
            .map(|mut f| Box::new(move |e: &crate::FrameEncoded| f(e)) as crate::frame::encoded::OnFrameEncoded);
        let on_frame_stage = spec.on_frame_stage.take().map(|(gate, mut f)| {
            crate::frame::stage::StageRegistration {
                gate,
                hook: Box::new(move |e: &crate::FrameStageEvent| f(e)),
            }
        });
        let on_frame_observation = spec.on_frame_observation.take().map(|(gate, mut f)| {
            crate::frame::stage::ObservationRegistration {
                gate,
                hook: Box::new(move |e: crate::FrameObservation<'_>| f(e)),
            }
        });
        let observability = crate::frame::stage::new_host_observability(
            crate::frame::stage::WindowObservability {
                on_frame_stage,
                on_frame_observation,
                ..Default::default()
            },
            Some(&key),
        );
        let frame_reports = crate::frame::encoded::FrameReports::with_observability(
            on_frame_encoded,
            observability.wants_stages(),
            observability.observation_slot(),
            Some(&key),
        );
        Self(Box::new(TypedPage {
            key,
            keep_running,
            start_visible,
            transparent,
            present_mode,
            #[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
            inspect_deny_input,
            exclude_from_capture: false,
            inhibit_shortcuts,
            color_scheme,
            prewarm_effects,
            prewarm_effects_explicit,
            prewarm_shaders,
            handle,
            shared: Arc::default(),
            shared_waker: Arc::new(|| {}),
            shared_defaults: Some(defaults),
            compositor,
            on_created,
            on_window: None,
            on_window_released: None,
            on_ready,
            on_close_request,
            on_close,
            on_quit: None,
            on_rest: None,
            on_memory_warning: None,
            on_share: None,
            on_frame_drawn,
            frame_reports,
            observability,
            #[cfg(target_os = "android")]
            gpu_telemetry: None,
            saved_state: crate::app::SavedStateHooks::default(),
            saved_state_delivered: false,
            pending: Some(PendingPage::SharedSecondary {
                spec: Box::new(crate::SharedWindowSpec {
                    on_created: None,
                    on_ready: None,
                    ..spec
                }),
                shared_state,
            }),
            rt: None,
            #[cfg(target_os = "android")]
            clipboard: crate::clipboard::Client::default(),
            #[cfg(target_os = "android")]
            frame_capture: crate::frame::capture::CaptureClient::default(),
            #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
            presented_frames: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            #[cfg(target_os = "android")]
            ime_window: ImeWindow::default(),
            #[cfg(target_os = "android")]
            clock: None,
            #[cfg(target_os = "android")]
            renderer: None,
            #[cfg(target_os = "android")]
            damage: EmbedDamage::default(),
            #[cfg(target_os = "android")]
            renderer_generation: 0,
            #[cfg(target_os = "android")]
            renderer_gpu_generation: 0,
            env_touch_controls: true,
            focused: false,
            _incoming: crate::open_url::incoming::Listeners::default(),
            ready_notified: false,
            announced: false,
        }))
    }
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

pub(super) struct TypedPage<S: 'static> {
    pub(super) key: String,
    pub(super) keep_running: bool,
    pub(super) start_visible: bool,
    pub(super) transparent: bool,
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(super) present_mode: Option<rune_gpu::PresentMode>,
    #[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    pub(super) inspect_deny_input: bool,
    pub(super) exclude_from_capture: bool,
    pub(super) inhibit_shortcuts: bool,
    color_scheme: ColorScheme,
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(super) prewarm_effects: crate::PrewarmEffects,
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(super) prewarm_effects_explicit: bool,
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(super) prewarm_shaders: Vec<crate::ShaderSpec>,
    pub(super) handle: WindowHandle,
    shared: Arc<Shared<S>>,
    shared_waker: Waker,
    shared_defaults: Option<SharedWindowDefaults>,
    pub(super) compositor: Option<Box<dyn Compositor<S>>>,
    on_created: Option<Box<dyn FnOnce(WindowHandle)>>,
    on_window: Option<crate::app::OnWindow>,
    on_window_released: Option<crate::app::OnWindow>,
    on_ready: Option<crate::app::OnWindow>,
    pub(super) on_close_request: Option<fn(&mut S, &mut Tx) -> CloseResponse>,
    pub(super) on_close: Option<fn(&mut S, &mut Tx)>,
    pub(super) on_quit: Option<fn(&mut S, &mut Tx)>,
    pub(super) on_rest: Option<fn(&mut S, &mut Tx) -> bool>,
    pub(super) on_memory_warning: Option<fn(&mut S, &mut Tx) -> bool>,
    pub(super) on_share: Option<crate::share::incoming::OnShare<S>>,
    pub(super) on_frame_drawn: Option<crate::frame::encoded::OnFrameDrawn<S>>,
    pub(super) frame_reports: crate::frame::encoded::FrameReports,
    pub(super) observability: crate::frame::stage::HostObservability,
    #[cfg(target_os = "android")]
    pub(super) gpu_telemetry: Option<Box<crate::platform::android::surface::AndroidGpuTelemetry>>,
    pub(super) saved_state: crate::app::SavedStateHooks<S>,
    pub(super) saved_state_delivered: bool,
    pending: Option<PendingPage<S>>,
    pub(super) rt: Option<HostRuntime<S>>,
    #[cfg(target_os = "android")]
    pub(super) clipboard: crate::clipboard::Client,
    #[cfg(target_os = "android")]
    pub(super) frame_capture: crate::frame::capture::CaptureClient,
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    pub(super) presented_frames: Arc<std::sync::atomic::AtomicU64>,
    #[cfg(target_os = "android")]
    pub(super) ime_window: ImeWindow,
    #[cfg(target_os = "android")]
    pub(super) clock: Option<FrameClock>,
    #[cfg(target_os = "android")]
    pub(super) renderer: Option<Renderer>,
    #[cfg(target_os = "android")]
    pub(super) damage: EmbedDamage,
    #[cfg(target_os = "android")]
    pub(super) renderer_generation: u64,
    #[cfg(target_os = "android")]
    pub(super) renderer_gpu_generation: u64,
    env_touch_controls: bool,
    focused: bool,
    _incoming: crate::open_url::incoming::Listeners,
    ready_notified: bool,
    announced: bool,
}

impl<S: 'static> TypedPage<S> {
    #[inline]
    pub(super) fn note_input_dispatch_now(&mut self) {
        if self.frame_reports.wants_input_clock() {
            self.frame_reports.note_input_dispatch(crate::time::now());
        }
    }

    pub(super) fn set_inhibit_shortcuts_inner(&mut self, inhibit: bool) -> bool {
        self.inhibit_shortcuts = inhibit;
        self.handle.set_inhibit_shortcuts_state(inhibit);
        let status = if inhibit {
            crate::ShortcutsInhibitStatus::Unsupported
        } else {
            crate::ShortcutsInhibitStatus::Inactive
        };
        if let Some(rt) = &mut self.rt {
            let core = rt.core_mut();
            let _ = core.set_inhibit_shortcuts(inhibit);
            let _ = core.host.window_inhibit_shortcuts.take();
            return core.sync_shortcuts_inhibit_status(status);
        }
        false
    }

    pub(super) fn sync_tx_inhibit_shortcuts_inner(&mut self) {
        if let Some(inhibit) = self.rt.as_mut().and_then(|rt| rt.core_mut().host.window_inhibit_shortcuts.take()) {
            let _ = self.set_inhibit_shortcuts_inner(inhibit);
        }
    }
}

#[cfg(target_os = "android")]
impl<S: 'static> TypedPage<S> {
    pub(super) fn commit_content_inner(
        &mut self,
        mime: &str,
        bytes: Vec<u8>,
        link_uri: Option<&str>,
        env: StackEnv,
        wake: &Waker,
    ) -> bool {
        self.note_input_dispatch_now();
        self.ensure_runtime_inner(env, wake);
        let Some(rt) = &mut self.rt else {
            return false;
        };
        let was_animating = rt.core().animating
            || self.compositor.as_ref().is_some_and(|c| c.animating())
            || rt.core().frame.compositor_redraw_requested();
        let mut bytes = Some(bytes);
        let mut accepted = false;
        rt.with_driver(&mut |core, app| {
            if core.commit_generation() == 0 {
                core.frame(app, 0.0);
            }
            if let Some(bytes) = bytes.take() {
                accepted = crate::platform::android::commit_content::dispatch_commit_content_core(
                    core, app, mime, bytes, link_uri,
                );
            }
            if accepted {
                crate::platform::embed_frame::flush_requests_with(core, app, true);
            }
        });
        if accepted {
            self.clipboard.flush_core(rt.core_mut());
            if !was_animating
                && let Some(clock) = &mut self.clock
            {
                clock.hold(crate::time::now());
            }
        }
        accepted
    }
}
