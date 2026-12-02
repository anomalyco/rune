//! Type-erased page runtime entry owned by [`PageStack`](super::stack::PageStack).

use std::sync::Arc;

use crate::app::{CloseResponse, RuntimeConfig, Shared, WindowRequests};
use crate::compose::Compositor;
use crate::el::{Shell, Tx};
#[cfg(target_os = "android")]
use crate::frame::clock::FrameClock;
#[cfg(target_os = "android")]
use crate::platform::embed::EmbedFrame;
#[cfg(target_os = "android")]
use crate::render::Renderer;
use std::rc::Rc;

use crate::runtime::{Env, HostRuntime, SharedState, SharedWindowDefaults, Waker, shared_runtime_for_spec};
#[cfg(test)]
use crate::runtime::RuntimeCore;
use crate::tooling::{AppSpec, runtime_for_configured};
use crate::window::WindowHandle;
use crate::windows::WindowSpec;
#[cfg(target_os = "android")]
use crate::Haptic;
use crate::{ColorScheme, KeyEvent, TouchPhase};

#[cfg(target_os = "android")]
use std::sync::Mutex;
#[cfg(target_os = "android")]
use super::document::Document;
#[cfg(target_os = "android")]
use super::editor::{self, EditorSnapshot};
#[cfg(target_os = "android")]
use super::host::ViewBridge;
#[cfg(target_os = "android")]
use super::ime_window::{self, ImeEdit, ImeWindow, WindowSync};
#[cfg(target_os = "android")]
use super::input::{self, TextInputAction};
#[cfg(target_os = "android")]
use crate::runtime::selection::touch_ui::{Handle, TouchSelectionSnapshot};
#[cfg(target_os = "android")]
use super::picker::{self, PickAnswer, PickStep};
#[cfg(target_os = "android")]
use super::selection::ToolbarActions;
#[cfg(target_os = "android")]
use super::surface::AndroidSurface;

/// Display, inset, and theme state shared across every page in the Android activity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct StackEnv {
    pub(crate) viewport: (f32, f32),
    pub(crate) scale: f32,
    pub(crate) dark: bool,
    pub(crate) safe_area: [f32; 4],
    pub(crate) keyboard_inset: f32,
    pub(crate) touch_long_press: Option<f64>,
}

impl Default for StackEnv {
    fn default() -> Self {
        Self {
            viewport: (360.0, 800.0),
            scale: 1.0,
            dark: true,
            safe_area: [0.0; 4],
            keyboard_inset: 0.0,
            touch_long_press: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PageShellAction {
    None,
    Close,
    UserCloseRequest,
}

#[inline]
fn effective_dark(scheme: ColorScheme, system_dark: bool) -> bool {
    match scheme {
        ColorScheme::System => system_dark,
        ColorScheme::Dark => true,
        ColorScheme::Light => false,
    }
}

/// Type-erased page entry created from a `WindowSpec<S>` / `AnyWindowSpec`.
pub(crate) struct PageEntry(pub(super) Box<dyn AndroidPage>);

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
        let handle = handle.unwrap_or_else(|| WindowHandle::new(&key));
        let start_visible = app.open && options.visible;
        let transparent = options.transparent;
        let keep_running = app.keep_running || secondary;
        let color_scheme = app.color_scheme;
        let compositor = app.compositor.take();
        let on_window = app.on_window.take();
        let on_window_released = app.on_window_released.take();
        let on_ready = app.on_ready.take();
        let on_close_request = app.on_close_request;
        let on_close = app.on_close;
        let shared_defaults = SharedWindowDefaults::from_app(&app);
        let shared_state = app.shared_state.take();
        let (app_spec, state, shared, runtime_config) = app.into_parts(None);
        let pending = match shared_state {
            Some(ss) => {
                ss.install(state);
                ss.set_defaults(shared_defaults.clone());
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
            color_scheme,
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
            pending: Some(pending),
            rt: None,
            #[cfg(target_os = "android")]
            clipboard: crate::clipboard::Client::default(),

            #[cfg(target_os = "android")]
            ime_window: ImeWindow::default(),
            #[cfg(target_os = "android")]
            clock: None,
            #[cfg(target_os = "android")]
            renderer: None,
            #[cfg(target_os = "android")]
            renderer_generation: 0,
            ready_notified: false,
            announced: false,
        }))
    }
}

impl PageEntry {
    pub(crate) fn from_shared_spec<S: 'static>(
        spec: crate::SharedWindowSpec<S>,
        shared_state: Rc<SharedState<S>>,
        handle: WindowHandle,
    ) -> Self {
        let key = spec.key.clone();
        let keep_running = spec.keep_running;
        let start_visible = spec.options.visible;
        let transparent = spec.options.transparent;
        let color_scheme = spec.color_scheme;
        let on_close_request = spec.on_close_request;
        let on_close = spec.on_close;
        let on_created = spec
            .on_created
            .map(|f| Box::new(move |h| f(h)) as Box<dyn FnOnce(WindowHandle)>);
        let on_ready = spec
            .on_ready
            .map(|mut f| Box::new(move |h: &WindowHandle| f(h)) as crate::app::OnWindow);
        let defaults = shared_state.defaults();
        Self(Box::new(TypedPage {
            key,
            keep_running,
            start_visible,
            transparent,
            color_scheme,
            handle,
            shared: Arc::default(),
            shared_waker: Arc::new(|| {}),
            shared_defaults: Some(defaults),
            compositor: None,
            on_created,
            on_window: None,
            on_window_released: None,
            on_ready,
            on_close_request,
            on_close,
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
            ime_window: ImeWindow::default(),
            #[cfg(target_os = "android")]
            clock: None,
            #[cfg(target_os = "android")]
            renderer: None,
            #[cfg(target_os = "android")]
            renderer_generation: 0,
            ready_notified: false,
            announced: false,
        }))
    }
}

enum PendingPage<S: 'static> {
    Owned {
        spec: AppSpec<S>,
        state: S,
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

pub(super) trait AndroidPage {
    fn key(&self) -> &str;
    fn keep_running(&self) -> bool;
    fn start_visible(&self) -> bool;
    fn transparent(&self) -> bool;
    fn handle(&self) -> &WindowHandle;
    fn connect_shared(&mut self, wake: Waker);
    fn ensure_runtime(&mut self, env: StackEnv, wake: &Waker);
    fn sync_env(&mut self, env: StackEnv);
    fn set_color_scheme(&mut self, scheme: ColorScheme, system_dark: bool);
    #[cfg(target_os = "android")]
    fn srgb_blend(&self) -> bool;
    fn announce_created(&mut self);
    fn set_active(&mut self, active: bool, env: StackEnv, wake: &Waker);
    fn mark_closed(&mut self);
    fn drain_shared(&mut self, env: StackEnv, wake: &Waker) -> WindowRequests;
    fn has_pending_shared_windows(&self) -> bool;
    fn take_pending_shared_windows(&mut self) -> Vec<crate::AnyWindowSpec>;
    fn take_shell_action(&mut self) -> PageShellAction;
    fn dispatch_escape(&mut self, env: StackEnv, wake: &Waker) -> bool;
    fn run_on_close_request(&mut self, env: StackEnv, wake: &Waker) -> Option<CloseResponse>;
    fn run_on_close(&mut self, env: StackEnv, wake: &Waker);
    #[allow(clippy::too_many_arguments)]
    fn touch(&mut self, id: u64, phase: TouchPhase, x: f32, y: f32, time_secs: f64, env: StackEnv, wake: &Waker);
    #[cfg(target_os = "android")]
    fn take_haptics(&mut self) -> Vec<Haptic>;
    #[cfg(target_os = "android")]
    fn take_file_pick(&mut self) -> PickStep;
    #[cfg(target_os = "android")]
    fn deliver_file_pick(&mut self, id: u64, answer: PickAnswer, bridge: &Arc<Mutex<Option<ViewBridge>>>);
    fn cancel_file_dialogs(&mut self);
    #[cfg(target_os = "android")]
    fn media_keys(&self) -> bool;
    #[cfg(target_os = "android")]
    fn text_input(&mut self, action: TextInputAction, env: StackEnv, wake: &Waker) -> bool;
    #[cfg(target_os = "android")]
    fn ime_edit(&mut self, edit: ImeEdit, env: StackEnv, wake: &Waker) -> bool;
    #[cfg(target_os = "android")]
    fn ime_window(&self) -> &ImeWindow;
    #[cfg(target_os = "android")]
    fn key_up(&mut self, ev: KeyEvent, env: StackEnv, wake: &Waker) -> bool;
    #[cfg(target_os = "android")]
    fn finish_composition(&mut self);
    #[cfg(target_os = "android")]
    fn sample_editor(&mut self) -> (EditorSnapshot, WindowSync);
    #[cfg(target_os = "android")]
    fn clear_ime_window(&mut self);
    #[cfg(target_os = "android")]
    fn selection_snapshot(&self) -> Option<TouchSelectionSnapshot>;
    #[cfg(target_os = "android")]
    fn take_text_menu(&mut self, can_select_all: bool) -> Option<ToolbarActions>;
    #[cfg(target_os = "android")]
    fn resolve_text_menu(&mut self, picked: Option<&str>);
    #[cfg(target_os = "android")]
    fn open_selection_text_menu(&mut self) -> bool;
    #[cfg(target_os = "android")]
    fn handle_grab(&mut self, handle: Handle, x: f32, y: f32) -> bool;
    #[cfg(target_os = "android")]
    fn handle_drag(&mut self, x: f32, y: f32) -> bool;
    #[cfg(target_os = "android")]
    fn handle_release(&mut self);
    #[cfg(all(target_os = "android", feature = "accessibility"))]
    fn a11y_receive(&mut self, a11y: &mut crate::a11y::android::Adapter) -> bool;
    #[cfg(all(target_os = "android", feature = "accessibility"))]
    fn a11y_sync(
        &mut self,
        a11y: &mut crate::a11y::android::Adapter,
        now: crate::time::Instant,
    ) -> Option<crate::a11y::android::SyncOutcome>;
    #[cfg(all(target_os = "android", feature = "accessibility"))]
    fn a11y_wake(
        &mut self,
        a11y: &mut crate::a11y::android::Adapter,
        attempt: crate::machine::Attempt,
        now: crate::time::Instant,
    ) -> Option<crate::a11y::android::SyncOutcome>;
    #[cfg(target_os = "android")]
    fn draw(
        &mut self,
        surface: &mut AndroidSurface,
        env: StackEnv,
        wake: &Waker,
    ) -> Result<EmbedFrame, String>;
    #[cfg(test)]
    fn step_headless_frame(&mut self, dt: f64, env: StackEnv, wake: &Waker) -> bool;
    #[cfg(test)]
    fn tap_key(&mut self, element_key: &str, env: StackEnv, wake: &Waker) -> bool;
    #[cfg(test)]
    fn send_key(&mut self, ev: KeyEvent, env: StackEnv, wake: &Waker);
    #[cfg(test)]
    fn has_focus(&self) -> bool;
    #[cfg(test)]
    fn runtime_core(&self) -> Option<&RuntimeCore>;
}

struct TypedPage<S: 'static> {
    key: String,
    keep_running: bool,
    start_visible: bool,
    transparent: bool,
    color_scheme: ColorScheme,
    handle: WindowHandle,
    shared: Arc<Shared<S>>,
    shared_waker: Waker,
    shared_defaults: Option<SharedWindowDefaults>,
    compositor: Option<Box<dyn Compositor<S>>>,
    on_created: Option<Box<dyn FnOnce(WindowHandle)>>,
    on_window: Option<crate::app::OnWindow>,
    on_window_released: Option<crate::app::OnWindow>,
    on_ready: Option<crate::app::OnWindow>,
    on_close_request: Option<fn(&mut S, &mut Tx) -> CloseResponse>,
    on_close: Option<fn(&mut S, &mut Tx)>,
    pending: Option<PendingPage<S>>,
    rt: Option<HostRuntime<S>>,
    #[cfg(target_os = "android")]
    clipboard: crate::clipboard::Client,

    #[cfg(target_os = "android")]
    ime_window: ImeWindow,
    #[cfg(target_os = "android")]
    clock: Option<FrameClock>,
    #[cfg(target_os = "android")]
    renderer: Option<Renderer>,
    #[cfg(target_os = "android")]
    renderer_generation: u64,
    ready_notified: bool,
    announced: bool,
}

impl<S: 'static> Drop for TypedPage<S> {
    fn drop(&mut self) {
        self.notify_released();
    }
}

impl<S: 'static> TypedPage<S> {
    fn notify_released(&mut self) {
        if self.announced {
            self.announced = false;
            if let Some(on_released) = self.on_window_released.as_mut() {
                on_released(&self.handle);
            }
        }
    }

    fn notify_ready_after_draw(&mut self) {
        if !self.ready_notified {
            self.ready_notified = true;
            self.handle.set_ready(true);
            if let Some(on_ready) = self.on_ready.as_mut() {
                on_ready(&self.handle);
            }
        }
    }
}

impl<S: 'static> AndroidPage for TypedPage<S> {
    fn key(&self) -> &str {
        &self.key
    }

    fn keep_running(&self) -> bool {
        self.keep_running
    }

    fn start_visible(&self) -> bool {
        self.start_visible
    }

    fn transparent(&self) -> bool {
        self.transparent
    }

    fn handle(&self) -> &WindowHandle {
        &self.handle
    }

    fn connect_shared(&mut self, wake: Waker) {
        #[cfg(target_os = "android")]
        self.clipboard.connect(wake.clone());
        self.shared_waker = wake.clone();
        if let Some(rt) = &mut self.rt {
            rt.update_peer_waker(wake.clone());
        }
        self.shared.connect(wake);
    }

    fn ensure_runtime(&mut self, env: StackEnv, wake: &Waker) {
        if self.rt.is_some() {
            return;
        }
        let Some(pending) = self.pending.take() else {
            return;
        };
        let dark = effective_dark(self.color_scheme, env.dark);
        let mut rt = match pending {
            PendingPage::Owned { spec, state, runtime_config } => HostRuntime::Owned(
                runtime_for_configured(
                    &spec,
                    state,
                    env.viewport,
                    Env::new(dark, env.scale),
                    wake.clone(),
                    Some(runtime_config),
                ),
            ),
            PendingPage::PrimaryShared { spec, shared_state, runtime_config } => {
                let state = shared_state.take_state_for_init();
                let owned = runtime_for_configured(
                    &spec,
                    state,
                    env.viewport,
                    Env::new(dark, env.scale),
                    wake.clone(),
                    Some(runtime_config),
                );
                let defaults = self.shared_defaults.clone().unwrap_or_default();
                HostRuntime::from_owned_with_shared(owned, shared_state, wake.clone(), defaults)
            }
            PendingPage::SharedSecondary { spec, shared_state } => HostRuntime::Shared(
                shared_runtime_for_spec(
                    &spec,
                    shared_state,
                    env.viewport,
                    Env::new(dark, env.scale),
                    wake.clone(),
                    None,
                    true,
                ),
            ),
        };
        let core = rt.core_mut();
        core.transparent = self.transparent;
        core.set_touch_controls(true);
        core.set_os_drag(false);
        core.set_pointer_lock_supported(false);
        #[cfg(target_os = "android")]
        {
            core.host.open_urls_natively = true;
            core.host.file_dialogs = true;
            core.host.text_menus = true;
        }
        let now = crate::time::now();
        core.wall_start = Some(now);
        core.frame.set_record_events(false);
        core.set_safe_area(env.safe_area);
        core.set_keyboard_inset(env.keyboard_inset);
        if let Some(secs) = env.touch_long_press {
            core.set_touch_long_press(secs);
        }
        if self.compositor.is_some() {
            core.track_marks = true;
        }
        #[cfg(target_os = "android")]
        {
            self.clock = Some(FrameClock::new(now));
        }
        self.rt = Some(rt);
    }

    fn sync_env(&mut self, env: StackEnv) {
        let dark = effective_dark(self.color_scheme, env.dark);
        if let Some(rt) = &mut self.rt {
            let core = rt.core_mut();
            core.set_viewport(env.viewport, env.scale);
            core.set_system_dark(dark);
            core.set_safe_area(env.safe_area);
            core.set_keyboard_inset(env.keyboard_inset);
            core.set_touch_long_press(env.touch_long_press.unwrap_or(0.0));
        }
        self.handle.set_non_winit_scale(Some(f64::from(env.scale)));
    }

    fn set_color_scheme(&mut self, scheme: ColorScheme, system_dark: bool) {
        self.color_scheme = scheme;
        let dark = effective_dark(scheme, system_dark);
        if let Some(rt) = &mut self.rt {
            rt.core_mut().set_system_dark(dark);
        }
    }

    #[cfg(target_os = "android")]
    fn srgb_blend(&self) -> bool {
        self.rt.as_ref().map_or_else(
            || match self.pending.as_ref() {
                Some(PendingPage::Owned { runtime_config, .. } | PendingPage::PrimaryShared { runtime_config, .. }) => {
                    runtime_config.srgb_blend
                }
                Some(PendingPage::SharedSecondary { spec, shared_state }) => {
                    spec.srgb_blend.unwrap_or_else(|| shared_state.defaults().srgb_blend)
                }
                None => true,
            },
            |rt| rt.core().srgb_blend(),
        )
    }

    fn announce_created(&mut self) {
        if self.announced {
            return;
        }
        self.announced = true;
        if let Some(created) = self.on_created.take() {
            created(self.handle.clone());
        }
        if let Some(on_window) = self.on_window.as_mut() {
            on_window(&self.handle);
        }
    }

    fn set_active(&mut self, active: bool, env: StackEnv, wake: &Waker) {
        self.shared.set_visible(active);
        if active {
            self.ensure_runtime(env, wake);
            self.sync_env(env);
            if let Some(rt) = &mut self.rt {
                rt.with_driver(&mut |core, app| {
                    core.set_live_visible(app, true);
                    core.window_focus(app, true);
                });
                #[cfg(target_os = "android")]
                {
                    rt.core_mut().edit.ime_reset = true;
                }
                rt.core_mut().invalidate();
            }
        } else {
            self.handle.set_non_winit_scale(None);
            if let Some(rt) = &mut self.rt {
                #[cfg(target_os = "android")]
                rt.core_mut().finish_composition();
                rt.with_driver(&mut |core, app| {
                    core.window_focus(app, false);
                    core.set_live_visible(app, false);
                });
            }
            #[cfg(target_os = "android")]
            self.ime_window.clear();
        }
    }

    fn mark_closed(&mut self) {
        self.notify_released();
        self.ready_notified = false;
        self.handle.set_ready(false);
        self.handle.set_non_winit_scale(None);
        self.shared.set_visible(false);
        if let Some(rt) = &mut self.rt {
            rt.with_driver(&mut |core, app| {
                core.window_focus(app, false);
                core.set_live_visible(app, false);
            });
        }
    }

    fn drain_shared(&mut self, env: StackEnv, wake: &Waker) -> WindowRequests {
        if self.rt.is_none() && !self.shared.has_updates() {
            return self.shared.core.take_window();
        }
        self.ensure_runtime(env, wake);
        let Some(rt) = &mut self.rt else {
            return self.shared.core.take_window();
        };
        #[cfg(target_os = "android")]
        let _ = self.clipboard.receive_core(rt.core_mut());
        let batch = self.shared.drain_window(rt, |_| {});
        rt.sync_shared_revision();
        #[cfg(target_os = "android")]
        self.clipboard.flush_core(rt.core_mut());
        batch
    }

    fn has_pending_shared_windows(&self) -> bool {
        self.rt.as_ref().is_some_and(|rt| !rt.core().host.pending_shared_windows.is_empty())
            || self.shared.has_shared_windows()
    }

    fn take_pending_shared_windows(&mut self) -> Vec<crate::AnyWindowSpec> {
        let Some(rt) = &mut self.rt else { return Vec::new() };
        let from_handle = self.shared.take_shared_windows();
        let waker = self.shared_waker.clone();
        rt.take_pending_shared_windows(waker, self.shared_defaults.as_ref(), from_handle)
    }

    fn take_shell_action(&mut self) -> PageShellAction {
        let Some(rt) = &mut self.rt else {
            return PageShellAction::None;
        };
        let core = rt.core_mut();
        let shell = core.shell_request.take();
        let user_close = std::mem::take(&mut core.host.user_close_request);
        match shell {
            Some(Shell::Close) => PageShellAction::Close,
            _ if user_close => PageShellAction::UserCloseRequest,
            _ => PageShellAction::None,
        }
    }

    fn dispatch_escape(&mut self, env: StackEnv, wake: &Waker) -> bool {
        self.ensure_runtime(env, wake);
        let Some(rt) = &mut self.rt else {
            return false;
        };
        #[cfg(target_os = "android")]
        let was_animating =
            rt.core().animating || self.compositor.as_ref().is_some_and(|c| c.animating()) || rt.core().frame.compositor_redraw_requested();
        let mut consumed = false;
        rt.with_driver(&mut |core, app| {
            if core.commit.commits == 0 {
                core.frame(app, 0.0);
            }
            consumed = super::machine::dispatch_back_escape_core(core, app);
            crate::platform::embed_frame::flush_requests_with(core, app, true);
        });
        #[cfg(target_os = "android")]
        {
            self.clipboard.flush_core(rt.core_mut());
            if !was_animating && consumed
                && let Some(clock) = &mut self.clock
            {
                clock.hold(crate::time::now());
            }
        }
        consumed
    }

    fn run_on_close_request(&mut self, env: StackEnv, wake: &Waker) -> Option<CloseResponse> {
        let f = self.on_close_request?;
        self.ensure_runtime(env, wake);
        let rt = self.rt.as_mut()?;
        let mut response = CloseResponse::Close;
        rt.update(|s, tx| {
            response = f(s, tx);
        });
        #[cfg(target_os = "android")]
        self.clipboard.flush_core(rt.core_mut());
        #[cfg(not(target_os = "android"))]
        crate::clipboard::flush_memory(rt.core_mut());
        Some(response)
    }

    fn run_on_close(&mut self, env: StackEnv, wake: &Waker) {
        let Some(f) = self.on_close else {
            return;
        };
        self.ensure_runtime(env, wake);
        if let Some(rt) = &mut self.rt {
            rt.update(f);
            #[cfg(target_os = "android")]
            self.clipboard.flush_core(rt.core_mut());
            #[cfg(not(target_os = "android"))]
            crate::clipboard::flush_memory(rt.core_mut());
        }
    }

    fn touch(
        &mut self,
        id: u64,
        phase: TouchPhase,
        x: f32,
        y: f32,
        time_secs: f64,
        env: StackEnv,
        wake: &Waker,
    ) {
        self.ensure_runtime(env, wake);
        if let Some(rt) = &mut self.rt {
            rt.with_driver(&mut |core, app| {
                core.touch(app, id, phase, x, y, time_secs);
            });
        }
    }

    #[cfg(target_os = "android")]
    fn take_haptics(&mut self) -> Vec<Haptic> {
        self.rt.as_mut().map(|rt| rt.core_mut().host.haptics.take()).unwrap_or_default()
    }

    #[cfg(target_os = "android")]
    fn take_file_pick(&mut self) -> PickStep {
        self.rt.as_mut().map_or(PickStep::None, |rt| picker::take_pick(rt.core_mut()))
    }

    #[cfg(target_os = "android")]
    fn deliver_file_pick(&mut self, id: u64, answer: PickAnswer, bridge: &Arc<Mutex<Option<ViewBridge>>>) {
        if let Some(rt) = &mut self.rt {
            let bridge = Arc::clone(bridge);
            picker::deliver_pick(rt.core_mut(), id, answer, move |uri| {
                Document::new(Arc::clone(&bridge), uri)
            });
        }
    }

    fn cancel_file_dialogs(&mut self) {
        if let Some(rt) = &mut self.rt {
            rt.with_driver(&mut |core, app| { core.cancel_file_dialogs(app); });
        }
    }

    #[cfg(target_os = "android")]
    fn media_keys(&self) -> bool {
        self.rt.as_ref().is_some_and(|rt| rt.core().media_keys())
    }

    #[cfg(target_os = "android")]
    fn text_input(&mut self, action: TextInputAction, env: StackEnv, wake: &Waker) -> bool {
        self.ensure_runtime(env, wake);
        let Some(rt) = &mut self.rt else { return false };
        input::apply_text_input(rt.core_mut(), action)
    }

    #[cfg(target_os = "android")]
    fn ime_edit(&mut self, edit: ImeEdit, env: StackEnv, wake: &Waker) -> bool {
        self.ensure_runtime(env, wake);
        let Some(rt) = &mut self.rt else { return false };
        ime_window::apply_ime_edit(rt.core_mut(), &mut self.ime_window, edit)
    }

    #[cfg(target_os = "android")]
    fn ime_window(&self) -> &ImeWindow {
        &self.ime_window
    }

    #[cfg(target_os = "android")]
    fn key_up(&mut self, ev: KeyEvent, env: StackEnv, wake: &Waker) -> bool {
        self.ensure_runtime(env, wake);
        let Some(rt) = &mut self.rt else { return false };
        let mut ev = Some(ev);
        let mut took = false;
        rt.with_driver(&mut |core, app| {
            if let Some(ev) = ev.take() {
                took = core.key_up(app, ev);
            }
        });
        took
    }

    #[cfg(target_os = "android")]
    fn finish_composition(&mut self) {
        if let Some(rt) = &mut self.rt {
            rt.core_mut().finish_composition();
        }
    }

    #[cfg(target_os = "android")]
    fn sample_editor(&mut self) -> (EditorSnapshot, WindowSync) {
        let Some(rt) = &mut self.rt else {
            self.ime_window.clear();
            return (EditorSnapshot::default(), WindowSync::NONE);
        };
        let core = rt.core_mut();
        let editor = editor::sample_editor(core);
        let ime_allowed = editor.config.is_some();
        let ime_text = if ime_allowed { core.ime_text() } else { None };
        let preedit = if ime_allowed { core.focused_preedit() } else { None };
        let window_sync =
            self.ime_window.sync_after_frame(ime_allowed, ime_text, preedit, editor.reset);
        (editor, window_sync)
    }

    #[cfg(target_os = "android")]
    fn clear_ime_window(&mut self) {
        self.ime_window.clear();
    }

    #[cfg(target_os = "android")]
    fn selection_snapshot(&self) -> Option<TouchSelectionSnapshot> {
        self.rt.as_ref()?.core().touch_selection_snapshot()
    }

    #[cfg(target_os = "android")]
    fn take_text_menu(&mut self, can_select_all: bool) -> Option<ToolbarActions> {
        let show = self.rt.as_mut()?.core_mut().take_text_menu()?;
        Some(ToolbarActions::from_popup_menu(&show.menu, can_select_all))
    }

    #[cfg(target_os = "android")]
    fn resolve_text_menu(&mut self, picked: Option<&str>) {
        if let Some(rt) = &mut self.rt {
            rt.with_driver(&mut |core, app| { let _ = core.resolve_popup(app, picked); });
        }
    }

    #[cfg(target_os = "android")]
    fn open_selection_text_menu(&mut self) -> bool {
        let Some(rt) = &mut self.rt else { return false };
        let mut opened = false;
        rt.with_driver(&mut |core, app| { opened = core.open_selection_text_menu(app); });
        opened
    }

    #[cfg(target_os = "android")]
    fn handle_grab(&mut self, handle: Handle, x: f32, y: f32) -> bool {
        self.rt.as_mut().is_some_and(|rt| rt.core_mut().touch_handle_grab(handle, x, y))
    }

    #[cfg(target_os = "android")]
    fn handle_drag(&mut self, x: f32, y: f32) -> bool {
        let Some(rt) = &mut self.rt else { return false };
        let mut dragged = false;
        rt.with_driver(&mut |core, app| { dragged = core.touch_handle_drag(app, x, y); });
        dragged
    }

    #[cfg(target_os = "android")]
    fn handle_release(&mut self) {
        if let Some(rt) = &mut self.rt {
            rt.core_mut().touch_handle_release();
        }
    }

    #[cfg(all(target_os = "android", feature = "accessibility"))]
    fn a11y_receive(&mut self, a11y: &mut crate::a11y::android::Adapter) -> bool {
        self.rt.as_mut().is_some_and(|rt| a11y.receive(rt.core_mut(), ""))
    }

    #[cfg(all(target_os = "android", feature = "accessibility"))]
    fn a11y_sync(
        &mut self,
        a11y: &mut crate::a11y::android::Adapter,
        now: crate::time::Instant,
    ) -> Option<crate::a11y::android::SyncOutcome> {
        Some(a11y.sync_on_frame(self.rt.as_mut()?.core_mut(), now))
    }

    #[cfg(all(target_os = "android", feature = "accessibility"))]
    fn a11y_wake(
        &mut self,
        a11y: &mut crate::a11y::android::Adapter,
        attempt: crate::machine::Attempt,
        now: crate::time::Instant,
    ) -> Option<crate::a11y::android::SyncOutcome> {
        Some(a11y.sync_on_wake(self.rt.as_mut()?.core_mut(), attempt, now))
    }

    #[cfg(target_os = "android")]
    fn draw(
        &mut self,
        surface: &mut AndroidSurface,
        env: StackEnv,
        wake: &Waker,
    ) -> Result<EmbedFrame, String> {
        self.ensure_runtime(env, wake);
        let Some(rt) = &mut self.rt else {
            return Ok(EmbedFrame::default());
        };
        let effective_transparent = surface.sync_transparent(self.transparent, rt.core().srgb_blend());
        rt.core_mut().transparent = effective_transparent;
        let clock = self.clock.get_or_insert_with(|| FrameClock::new(crate::time::now()));
        let generation = surface.generation();
        if self.renderer.is_none() {
            let renderer = surface.new_renderer(rt.core_mut())?;
            self.renderer = Some(renderer);
            self.renderer_generation = generation;
        } else if self.renderer_generation != generation {
            if let Some(renderer) = &mut self.renderer {
                surface.sync_renderer(renderer, rt.core_mut());
            }
            self.renderer_generation = generation;
        }
        let _ = self.clipboard.receive_core(rt.core_mut());
        let renderer = self.renderer.as_mut().expect("renderer initialized above");
        let outcome = rt.with_runtime_mut(|rt| surface.draw_page(renderer, clock, &mut self.compositor, rt));
        self.clipboard.flush_core(rt.core_mut());
        if outcome.drew {
            self.notify_ready_after_draw();
        }
        Ok(outcome)
    }

    #[cfg(test)]
    fn step_headless_frame(&mut self, dt: f64, env: StackEnv, wake: &Waker) -> bool {
        self.ensure_runtime(env, wake);
        let Some(rt) = &mut self.rt else {
            return false;
        };
        let mut animating = false;
        rt.with_driver(&mut |core, app| { animating = core.frame(app, dt); });
        self.notify_ready_after_draw();
        animating
    }

    #[cfg(test)]
    fn tap_key(&mut self, element_key: &str, env: StackEnv, wake: &Waker) -> bool {
        self.ensure_runtime(env, wake);
        let Some(rt) = &mut self.rt else {
            return false;
        };
        let mut tapped = false;
        rt.with_driver(&mut |core, app| {
            if core.commit.commits == 0 {
                core.frame(app, 0.0);
            }
            if let Some((x, y)) = core.find(element_key) {
                core.pointer_down(app, x, y);
                core.pointer_up(app, x, y);
                core.frame(app, 1.0 / 60.0);
                tapped = true;
            }
        });
        tapped
    }

    #[cfg(test)]
    fn send_key(&mut self, ev: KeyEvent, env: StackEnv, wake: &Waker) {
        self.ensure_runtime(env, wake);
        if let Some(rt) = &mut self.rt {
            let mut ev = Some(ev);
            rt.with_driver(&mut |core, app| {
                if core.commit.commits == 0 {
                    core.frame(app, 0.0);
                }
                if let Some(ev) = ev.take() {
                    core.key(ev);
                }
                core.frame(app, 0.0);
            });
        }
    }

    #[cfg(test)]
    fn has_focus(&self) -> bool {
        self.rt.as_ref().is_some_and(|rt| rt.core().has_focus())
    }

    #[cfg(test)]
    fn runtime_core(&self) -> Option<&RuntimeCore> {
        self.rt.as_ref().map(HostRuntime::core)
    }
}
