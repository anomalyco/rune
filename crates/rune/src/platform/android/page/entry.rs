//! [`PageEntry`], [`PendingPage`], [`StackEnv`], and runtime/lifecycle initialization for
//! [`TypedPage`].

use std::rc::Rc;
use std::sync::Arc;

use crate::ColorScheme;
use crate::app::{CloseResponse, RuntimeConfig, Shared, WindowRequests};
use crate::compose::Compositor;
use crate::el::{Shell, Tx};
#[cfg(target_os = "android")]
use crate::frame::clock::FrameClock;
#[cfg(target_os = "android")]
use crate::platform::embed_frame::EmbedDamage;
#[cfg(target_os = "android")]
use crate::render::Renderer;
use crate::runtime::{
    Env, HostRuntime, SharedState, SharedWindowDefaults, Waker, shared_runtime_for_spec,
};
use crate::tooling::{AppSpec, runtime_for_configured};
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
    pub(crate) text_scale: f32,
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
            text_scale: crate::platform::text_scale::DEFAULT,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::platform::android) enum PageShellAction {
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
                ss.install(*state);
                ss.set_defaults(shared_defaults.clone());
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
        let color_scheme = spec.color_scheme;
        let on_close_request = spec.on_close_request;
        let on_close = spec.on_close;
        let compositor = spec.take_compositor();
        let on_created = spec
            .on_created
            .map(|f| Box::new(f) as Box<dyn FnOnce(WindowHandle)>);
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
            compositor,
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
    color_scheme: ColorScheme,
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
    pending: Option<PendingPage<S>>,
    pub(super) rt: Option<HostRuntime<S>>,
    #[cfg(target_os = "android")]
    pub(super) clipboard: crate::clipboard::Client,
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

    pub(super) fn notify_ready_after_draw(&mut self) {
        if !self.ready_notified {
            self.ready_notified = true;
            self.handle.set_ready(true);
            if let Some(on_ready) = self.on_ready.as_mut() {
                on_ready(&self.handle);
            }
        }
    }

    pub(super) fn connect_shared_inner(&mut self, wake: Waker) {
        #[cfg(target_os = "android")]
        self.clipboard.connect(wake.clone());
        self.shared_waker = wake.clone();
        if let Some(rt) = &mut self.rt {
            rt.update_peer_waker(wake.clone());
        }
        self.shared.connect(wake);
    }

    pub(super) fn ensure_runtime_inner(&mut self, env: StackEnv, wake: &Waker) {
        if self.rt.is_some() {
            return;
        }
        let Some(pending) = self.pending.take() else {
            return;
        };
        let dark = effective_dark(self.color_scheme, env.dark);
        let mut rt = match pending {
            PendingPage::Owned {
                spec,
                state,
                runtime_config,
            } => HostRuntime::Owned(runtime_for_configured(
                &spec,
                state,
                env.viewport,
                Env::new(dark, env.scale),
                wake.clone(),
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
                    env.viewport,
                    Env::new(dark, env.scale),
                    wake.clone(),
                    Some(runtime_config),
                );
                let defaults = self.shared_defaults.clone().unwrap_or_default();
                HostRuntime::from_owned_with_shared(owned, shared_state, wake.clone(), defaults)
            }
            PendingPage::SharedSecondary { spec, shared_state } => {
                HostRuntime::Shared(shared_runtime_for_spec(
                    &spec,
                    shared_state,
                    env.viewport,
                    Env::new(dark, env.scale),
                    wake.clone(),
                    None,
                    true,
                ))
            }
        };
        let core = rt.core_mut();
        core.set_window_key(Some(&self.key));
        core.transparent = self.transparent;
        core.host.set_color_scheme(self.color_scheme);
        self.env_touch_controls = env.touch_controls;
        core.set_touch_controls(env.touch_controls);
        core.set_os_drag(false);
        core.set_pointer_lock_supported(false);
        #[cfg(target_os = "android")]
        {
            core.host.open_urls_natively = true;
            core.host.file_dialogs = true;
            core.host.user_presence_host = true;
            core.host.text_menus = true;
        }
        let now = crate::time::now();
        core.wall_start = Some(now);
        core.frame.set_record_events(false);
        core.set_safe_area(env.safe_area);
        core.set_keyboard_inset(env.keyboard_inset);
        core.set_display_features(env.display_features.as_deref().unwrap_or(&[]).iter().copied());
        if let Some(secs) = env.touch_long_press {
            core.set_touch_long_press(secs);
        }
        core.set_system_accent(env.accent);
        core.set_system_reduced_transparency(env.reduced_transparency);
        core.set_system_text_scale(env.text_scale);
        if self.compositor.is_some() {
            core.track_marks = true;
        }
        #[cfg(target_os = "android")]
        {
            self.clock = Some(FrameClock::new(now));
        }
        self.rt = Some(rt);
    }

    pub(super) fn sync_env_inner(&mut self, env: StackEnv) {
        let dark = effective_dark(self.color_scheme, env.dark);
        if let Some(rt) = &mut self.rt {
            let core = rt.core_mut();
            #[cfg(target_os = "android")]
            if core.env.scale.to_bits() != env.scale.to_bits() {
                self.damage.reset();
            }
            core.set_viewport(env.viewport, env.scale);
            core.set_system_dark(dark);
            core.set_safe_area(env.safe_area);
            core.set_keyboard_inset(env.keyboard_inset);
            core.set_display_features(env.display_features.as_deref().unwrap_or(&[]).iter().copied());
            if self.env_touch_controls != env.touch_controls {
                self.env_touch_controls = env.touch_controls;
                core.set_touch_controls(env.touch_controls);
            }
            core.set_touch_long_press(env.touch_long_press.unwrap_or(0.0));
            core.set_system_accent(env.accent);
            core.set_system_reduced_transparency(env.reduced_transparency);
            core.set_system_text_scale(env.text_scale);
        }
        self.handle.set_non_winit_scale(Some(f64::from(env.scale)));
    }

    pub(super) fn set_color_scheme_inner(&mut self, scheme: ColorScheme, system_dark: bool) {
        self.color_scheme = scheme;
        let dark = effective_dark(scheme, system_dark);
        if let Some(rt) = &mut self.rt {
            rt.core_mut().host.set_color_scheme(scheme);
            rt.core_mut().set_system_dark(dark);
        }
    }

    #[cfg(target_os = "android")]
    pub(super) fn srgb_blend_inner(&self) -> bool {
        self.rt.as_ref().map_or_else(
            || match self.pending.as_ref() {
                Some(
                    PendingPage::Owned { runtime_config, .. }
                    | PendingPage::PrimaryShared { runtime_config, .. },
                ) => runtime_config.srgb_blend,
                Some(PendingPage::SharedSecondary { spec, shared_state }) => spec
                    .srgb_blend
                    .unwrap_or_else(|| shared_state.defaults().srgb_blend),
                None => true,
            },
            |rt| rt.core().srgb_blend(),
        )
    }

    pub(super) fn announce_created_inner(&mut self) {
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

    #[cfg(target_os = "android")]
    fn release_hidden_damage(&mut self) {
        self.damage.reset();
        if let Some(renderer) = &mut self.renderer {
            renderer.release_damage_retained();
        }
    }

    pub(super) fn set_active_inner(
        &mut self,
        active: bool,
        host_visible: bool,
        host_focused: bool,
        env: StackEnv,
        wake: &Waker,
    ) {
        let visible = active && host_visible;
        let focused = active && host_focused;
        #[cfg(target_os = "android")]
        if !visible {
            self.release_hidden_damage();
        }
        self.shared.set_visible(visible);
        if active {
            self.ensure_runtime_inner(env.clone(), wake);
            self.sync_env_inner(env);
            if let Some(rt) = &mut self.rt {
                let page_focused = &mut self.focused;
                rt.with_driver(&mut |core, app| {
                    core.set_live_visible(app, visible);
                    if focused != *page_focused {
                        *page_focused = focused;
                        core.window_focus(app, focused);
                    }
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
                let page_focused = &mut self.focused;
                rt.with_driver(&mut |core, app| {
                    if *page_focused {
                        *page_focused = false;
                        core.window_focus(app, false);
                    }
                    core.set_live_visible(app, false);
                });
            }
            #[cfg(target_os = "android")]
            self.ime_window.clear();
        }
    }

    pub(super) fn set_host_visible_inner(&mut self, visible: bool) {
        #[cfg(target_os = "android")]
        if !visible {
            self.release_hidden_damage();
        }
        self.shared.set_visible(visible);
        if let Some(rt) = &mut self.rt {
            rt.with_driver(&mut |core, app| {
                core.set_live_visible(app, visible);
            });
        }
    }

    pub(super) fn set_host_focused_inner(&mut self, focused: bool) {
        if self.focused == focused {
            return;
        }
        if let Some(rt) = &mut self.rt {
            self.focused = focused;
            rt.with_driver(&mut |core, app| {
                core.window_focus(app, focused);
            });
        }
    }

    pub(super) fn mark_closed_inner(&mut self) {
        #[cfg(target_os = "android")]
        self.release_hidden_damage();
        self.notify_released();
        self.ready_notified = false;
        self.handle.set_ready(false);
        self.handle.set_non_winit_scale(None);
        self.shared.set_visible(false);
        if let Some(rt) = &mut self.rt {
            let page_focused = &mut self.focused;
            rt.with_driver(&mut |core, app| {
                if *page_focused {
                    *page_focused = false;
                    core.window_focus(app, false);
                }
                core.set_live_visible(app, false);
            });
        }
    }

    pub(super) fn drain_shared_inner(&mut self, env: StackEnv, wake: &Waker) -> WindowRequests {
        if self.rt.is_none() && !self.shared.has_updates() {
            return self.shared.core.take_window();
        }
        self.ensure_runtime_inner(env, wake);
        let Some(rt) = &mut self.rt else {
            return self.shared.core.take_window();
        };
        #[cfg(target_os = "android")]
        let _ = self.clipboard.receive_core(rt.core_mut());
        let mut updated = false;
        let mut batch = self.shared.drain_window(rt, |changed| updated |= changed);
        batch.woken |= updated;
        rt.sync_shared_revision();
        #[cfg(target_os = "android")]
        self.clipboard.flush_core(rt.core_mut());
        batch
    }

    pub(super) fn has_pending_shared_windows_inner(&self) -> bool {
        self.rt
            .as_ref()
            .is_some_and(|rt| !rt.core().host.pending_shared_windows.is_empty())
            || self.shared.has_shared_windows()
    }

    pub(super) fn take_pending_shared_windows_inner(&mut self) -> Vec<crate::AnyWindowSpec> {
        let Some(rt) = &mut self.rt else {
            return Vec::new();
        };
        let from_handle = self.shared.take_shared_windows();
        let waker = self.shared_waker.clone();
        rt.take_pending_shared_windows(waker, self.shared_defaults.as_ref(), from_handle)
    }

    pub(super) fn take_shell_action_inner(&mut self) -> PageShellAction {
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
}
