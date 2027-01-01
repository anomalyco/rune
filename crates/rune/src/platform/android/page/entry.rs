//! Page entries and the state they retain before and after runtime initialization.

mod lifecycle;

use std::rc::Rc;
use std::sync::Arc;

use crate::ColorScheme;
use crate::app::shared_runtime::SharedWindowDefaults;
#[cfg(target_os = "android")]
use crate::frame::clock::FrameClock;
#[cfg(target_os = "android")]
use crate::platform::embed_frame::EmbedDamage;
use crate::platform::target_hooks::{AndroidPageState, ErasedAndroidPage};
#[cfg(target_os = "android")]
use crate::render::Renderer;
#[cfg(test)]
use crate::runtime::SharedState;
use crate::runtime::Waker;
use crate::window::WindowHandle;
#[cfg(test)]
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
    pub(crate) app_color_scheme: ColorScheme,
    pub(crate) safe_area: [f32; 4],
    pub(crate) keyboard_inset: f32,
    pub(crate) interactive_keyboard: bool,
    pub(crate) display_features: Option<Rc<[crate::DisplayFeature]>>,
    pub(crate) touch_controls: bool,
    pub(crate) touch_long_press: Option<f64>,
    pub(crate) pointer_lock_supported: bool,
    pub(crate) accent: crate::SystemAccent,
    pub(crate) reduced_transparency: bool,
    pub(crate) reduced_motion: bool,
    pub(crate) increased_contrast: bool,
    pub(crate) screen_reader: bool,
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
            app_color_scheme: ColorScheme::System,
            safe_area: [0.0; 4],
            keyboard_inset: 0.0,
            interactive_keyboard: true,
            display_features: None,
            touch_controls: true,
            touch_long_press: None,
            pointer_lock_supported: false,
            accent: crate::SystemAccent::DEFAULT,
            reduced_transparency: false,
            reduced_motion: false,
            increased_contrast: false,
            screen_reader: false,
            text_scale: crate::platform::text_scale::DEFAULT,
            languages: None,
            network_status: None,
            hour_cycle: None,
        }
    }
}

impl StackEnv {
    /// Applies interactive keyboard-dismiss capability and the current keyboard inset to `core`.
    pub(super) fn apply_keyboard(&self, core: &mut crate::runtime::RuntimeCore, host_sample: bool) {
        let mode = if self.interactive_keyboard {
            crate::runtime::InteractiveKeyboardMode::HostDriven
        } else {
            crate::runtime::InteractiveKeyboardMode::FallbackOnDrag
        };
        core.set_interactive_keyboard_mode(mode);
        if host_sample {
            core.set_host_keyboard_inset(self.keyboard_inset);
        } else {
            core.set_keyboard_inset(self.keyboard_inset);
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
    pub(crate) fn from_erased(
        erased: ErasedAndroidPage,
        incoming: crate::open_url::incoming::Listeners,
    ) -> Self {
        Self(Box::new(TypedPage {
            key: erased.key,
            keep_running: erased.keep_running,
            start_visible: erased.start_visible,
            transparent: erased.transparent,
            present_mode: erased.present_mode,
            initial_gpu: erased.gpu.map(Arc::new),
            #[cfg(all(
                not(target_arch = "wasm32"),
                any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)
            ))]
            inspect_deny_input: erased.inspect_deny_input,
            exclude_from_capture: erased.exclude_from_capture,
            inhibit_shortcuts: erased.inhibit_shortcuts,
            color_scheme: erased.color_scheme,
            prewarm_effects: erased.prewarm_effects,
            prewarm_effects_explicit: erased.prewarm_effects_explicit,
            prewarm_shaders: erased.prewarm_shaders,
            handle: erased.handle,
            shared_waker: Arc::new(|| {}),
            shared_defaults: erased.shared_defaults,
            on_created: erased.on_created,
            on_window: erased.on_window,
            on_window_released: erased.on_window_released,
            on_ready: erased.on_ready,
            frame_reports: erased.frame_reports,
            observability: erased.observability,
            touch_latency: None,
            #[cfg(target_os = "android")]
            gpu_telemetry: None,
            saved_state_delivered: false,
            state: erased.state,
            #[cfg(target_os = "android")]
            clipboard: crate::clipboard::Client::default(),
            #[cfg(target_os = "android")]
            frame_capture: crate::frame::capture::CaptureClient::default(),
            #[cfg(target_os = "android")]
            subtree_readbacks: Default::default(),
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

    #[cfg(test)]
    pub(crate) fn from_spec<S: 'static>(
        spec: WindowSpec<S>,
        handle: Option<WindowHandle>,
        secondary: bool,
    ) -> Self {
        let mut incoming = None;
        let erased = ErasedAndroidPage::from_spec(spec, handle, secondary, &mut |sinks| {
            incoming = Some(crate::open_url::incoming::listen_mobile(sinks));
        });
        Self::from_erased(erased, incoming.unwrap_or_default())
    }

    #[cfg(test)]
    pub(crate) fn from_shared_spec<S: 'static>(
        spec: crate::SharedWindowSpec<S>,
        shared_state: Rc<SharedState<S>>,
        handle: WindowHandle,
    ) -> Self {
        Self::from_erased(
            ErasedAndroidPage::from_shared_spec(spec, shared_state, handle),
            crate::open_url::incoming::Listeners::default(),
        )
    }
}

pub(super) struct TypedPage {
    pub(super) key: String,
    pub(super) keep_running: bool,
    pub(super) start_visible: bool,
    pub(super) transparent: bool,
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(super) present_mode: Option<rune_gpu::PresentMode>,
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(super) initial_gpu: Option<Arc<crate::render::Gpu>>,
    #[cfg(all(
        not(target_arch = "wasm32"),
        any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)
    ))]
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
    shared_waker: Waker,
    shared_defaults: Option<SharedWindowDefaults>,
    on_created: Option<Box<dyn FnOnce(WindowHandle)>>,
    on_window: Option<crate::app::OnWindow>,
    on_window_released: Option<crate::app::OnWindow>,
    on_ready: Option<crate::app::OnWindow>,
    pub(super) frame_reports: crate::frame::encoded::FrameReports,
    pub(super) observability: crate::frame::stage::HostObservability,
    pub(super) touch_latency: Option<Box<crate::frame::stage::TouchLatencyTracker>>,
    #[cfg(target_os = "android")]
    pub(super) gpu_telemetry: Option<Box<crate::platform::android::surface::AndroidGpuTelemetry>>,
    pub(super) saved_state_delivered: bool,
    pub(super) state: Box<dyn AndroidPageState>,
    #[cfg(target_os = "android")]
    pub(super) clipboard: crate::clipboard::Client,
    #[cfg(target_os = "android")]
    pub(super) frame_capture: crate::frame::capture::CaptureClient,
    #[cfg(target_os = "android")]
    pub(super) subtree_readbacks: crate::render::subtree_readback::SubtreeReadbackQueue,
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

impl TypedPage {
    #[inline]
    pub(super) fn note_input_dispatch_now(&mut self) {
        if self.frame_reports.wants_input_clock() {
            self.frame_reports.note_input_dispatch(crate::time::now());
        }
    }

    #[inline]
    pub(super) fn note_touch_dispatch(&mut self, event_time_ns: i64) {
        if let Some((gate_epoch, _)) = self.frame_reports.obs_fast_path_target() {
            let dispatch_at = crate::time::now();
            let dispatch_mono_ns = crate::platform::android::surface::telemetry::monotonic_now_ns();
            self.frame_reports.note_input_dispatch(dispatch_at);
            self.touch_latency
                .get_or_insert_with(|| Box::new(crate::frame::stage::TouchLatencyTracker::new()))
                .on_touch(gate_epoch, event_time_ns, dispatch_at, dispatch_mono_ns);
        } else {
            if let Some(tracker) = self.touch_latency.as_deref_mut() {
                tracker.clear();
            }
            self.note_input_dispatch_now();
        }
    }

    #[inline]
    pub(super) fn clear_unlatched_touch(&mut self) {
        if let Some(tracker) = self.touch_latency.as_deref_mut() {
            tracker.clear_unlatched();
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
        if let Some(core) = self.state.core_mut() {
            let _ = core.set_inhibit_shortcuts(inhibit);
            let _ = core.host.window_inhibit_shortcuts.take();
            return core.sync_shortcuts_inhibit_status(status);
        }
        false
    }

    pub(super) fn sync_tx_inhibit_shortcuts_inner(&mut self) {
        if let Some(inhibit) = self
            .state
            .core_mut()
            .and_then(|core| core.host.window_inhibit_shortcuts.take())
        {
            let _ = self.set_inhibit_shortcuts_inner(inhibit);
        }
    }

    pub(super) fn poll_wake_after_secs_inner(&self) -> Option<f64> {
        let core = self.state.core()?;
        core.next_wake_duration(core.poll_wake_deadline())
            .map(|d| d.as_secs_f64())
    }

    /// Runs a non-drawing background turn (`poll_hidden`, plus clipboard drain/flush on Android)
    /// without touching any surface, renderer, or layout. Returns `(dirty, wake_after_secs)`
    /// reflecting only `poll_wake_deadline`.
    pub(super) fn background_tick_inner(&mut self) -> (bool, Option<f64>) {
        if !self.state.is_started() {
            return (false, None);
        }
        let mut dirty = false;
        #[cfg(target_os = "android")]
        if let Some(core) = self.state.core_mut() {
            dirty |= self.clipboard.receive_core(core);
            dirty |= self.frame_capture.receive_core(core);
        }
        self.state.with_driver(&mut |core, app| {
            dirty |= core.poll_hidden(app);
        });
        let wake_after_secs = if let Some(core) = self.state.core_mut() {
            #[cfg(target_os = "android")]
            self.clipboard.flush_core(core);
            core.next_wake_duration(core.poll_wake_deadline())
                .map(|d| d.as_secs_f64())
        } else {
            None
        };
        (dirty, wake_after_secs)
    }

    pub(super) fn device_signal_mask_inner(&self) -> i32 {
        self.state.device_signal_mask()
    }

    pub(super) fn dispatch_shake_inner(&mut self) -> bool {
        let mut handled = false;
        self.state.with_driver(&mut |core, app| {
            handled = core.shake(app);
        });
        handled
    }

    pub(super) fn dispatch_screenshot_inner(&mut self) -> bool {
        let mut handled = false;
        self.state.with_driver(&mut |core, app| {
            handled = core.screenshot(app);
        });
        handled
    }
}

#[cfg(target_os = "android")]
impl TypedPage {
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
        let Some(core) = self.state.core() else {
            return false;
        };
        let was_animating = core.animating
            || self.state.compositor_animating()
            || core.frame.compositor_redraw_requested();
        let mut bytes = Some(bytes);
        let mut accepted = false;
        self.state.with_driver(&mut |core, app| {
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
            if let Some(core) = self.state.core_mut() {
                self.clipboard.flush_core(core);
            }
            if !was_animating
                && let Some(clock) = &mut self.clock
            {
                clock.hold(crate::time::now());
            }
        }
        accepted
    }
}
