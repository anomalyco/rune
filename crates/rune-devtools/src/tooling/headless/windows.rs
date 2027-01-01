//! Dynamic `open_window` and multi-window hosting for non-`--desktop` headless runs.

use std::sync::Arc;

use rune_json::{Value, json};

use crate::app::{SharedCore, WindowRequest};
use crate::desktop::displays::VirtualDesktop;
use crate::el::Shell;
use crate::runtime::{Env, Waker};
use crate::tooling::{Args, runtime_for_configured};
use crate::window::{Life, Sight, WakeEvent};
use crate::WindowHandle;

// This module is itself loaded by `#[path]`, so a child's implicit directory is `headless/`
// rather than `headless/windows/`; name the file so it is found beside this one.
#[path = "windows/pool.rs"] #[doc(hidden)] pub mod pool;
#[path = "windows/popup.rs"] #[doc(hidden)] pub mod popup;
#[path = "windows/quit.rs"] #[doc(hidden)] pub mod quit;
#[path = "windows/spec.rs"] #[doc(hidden)] pub mod spec;
#[doc(hidden)] pub use spec::AnyWindowSpecHeadlessExt;
#[path = "windows/target.rs"] #[doc(hidden)] pub mod target;

use super::HeadlessWake;
use super::app::{HeadlessApp, TypedHeadlessApp};
use super::frame::{step_window_frame, take_window_frame};

/// Bound on cross-window drain passes within one frame.
#[doc(hidden)] pub const PASSES: usize = 8;

/// Clears stale `open_window` specs on entry and on exit (including panics) so tests and
/// sequential headless runs on the same thread never leak specs across runs.
#[doc(hidden)] pub struct OpenedGuard;

impl OpenedGuard {
    #[doc(hidden)] pub fn new() -> Self { let _ = crate::windows::take_opened(); Self }
}

impl Drop for OpenedGuard {
    fn drop(&mut self) { let _ = crate::windows::take_opened(); }
}

/// What one window asked of the pool while draining its requests.
#[derive(Default)]
#[doc(hidden)] pub struct WindowChanges {
    #[doc(hidden)] pub front: bool,
    #[doc(hidden)] pub keys: bool,
    #[doc(hidden)] pub quit: Option<crate::quit::After>,
    #[doc(hidden)] pub tx_consent: Option<crate::quit::QuitConsentTx>,
    #[doc(hidden)] pub handle_consent: Option<crate::app::HandleQuitConsent>,
    #[doc(hidden)] pub user_close_request: bool,
    #[doc(hidden)] pub place: Option<crate::windows::PlaceRequest>,
}

/// One hosted window inside a non-`--desktop` headless run, whether initial (`"main"`, a
/// `run_windows` factory window, an `App::window` child) or opened dynamically via
/// `rune::open_window`.
#[doc(hidden)] pub struct HostedWindow {
    #[doc(hidden)] pub key: String,
    #[doc(hidden)] pub app: Box<dyn HeadlessApp>,
    #[doc(hidden)] pub handle: Option<WindowHandle>,
    #[doc(hidden)] pub shared_core: Arc<SharedCore>,
    #[doc(hidden)] pub shortcuts_core: Arc<rune_host::app::shell_hooks::ShortcutsCore>,
    #[doc(hidden)] pub shortcuts: rune_host::app::shell_hooks::ShortcutsGuard,
    #[doc(hidden)] pub menus: rune_host::app::shell_hooks::MenuGuard,
    #[doc(hidden)] pub transparent: bool,
    #[doc(hidden)] pub cpu_first: crate::CpuFirst,
    #[doc(hidden)] pub resize_anchor: crate::ResizeAnchor,
    #[doc(hidden)] pub app_options: crate::WindowOptions,
    #[doc(hidden)] pub keep_running: bool,
    #[doc(hidden)] pub on_top: bool,
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))] #[doc(hidden)] pub overlay_defaults: Option<crate::overlay::OverlayDefaults>,
    #[doc(hidden)] pub initial_gpu: Option<Arc<crate::render::Gpu>>,
    #[doc(hidden)] pub frame_sink: Option<Box<dyn crate::tooling::FrameSink>>,
    #[doc(hidden)] pub gpu_frame_sink: Option<Box<dyn crate::tooling::GpuFrameSink>>,
    #[doc(hidden)] pub on_ready: Option<crate::app::OnWindow>,
    #[doc(hidden)] pub on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
    #[doc(hidden)] pub observability: crate::frame::stage::HostObservability,
    #[doc(hidden)] pub life: Life,
    #[doc(hidden)] pub size: (f32, f32),
    #[doc(hidden)] pub limits: ((f32, f32), Option<(f32, f32)>),
    #[doc(hidden)] pub frame_anim: Option<crate::window::frame::FrameAnim>,
    #[doc(hidden)] pub idle: bool,
    #[doc(hidden)] pub early_place: Option<crate::windows::PlaceRequest>,
    #[doc(hidden)] pub placed: Option<Value>,
    #[doc(hidden)] pub resize_from: (f32, f32),
    #[doc(hidden)] pub opened_on_frame: Option<usize>,
    #[doc(hidden)] pub last_down: (f32, f32),
    #[doc(hidden)] pub drag_target: Option<(f32, f32)>,
    #[doc(hidden)] pub quit_hook_ran: bool,
    #[cfg(all(not(target_arch = "wasm32"), any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))] #[doc(hidden)] pub inspect: super::inspect::WindowInspectState,
}

#[doc(hidden)] pub fn inherited_headless_args(args: &Args, selected: bool, apply_scene: bool) -> Args {
    let mut inherited = args.clone();
    if !selected { (inherited.size, inherited.stage) = (None, None); }
    if !apply_scene {
        (inherited.scene, inherited.playground, inherited.variant, inherited.stage) = (None, None, None, None);
    }
    inherited
}

impl HostedWindow {
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn from_app<S: 'static>(
        key: String,
        mut app: crate::app::App<S>,
        options: crate::WindowOptions,
        handle: Option<WindowHandle>,
        secondary: bool,
        args: &Args,
        selected: bool,
        apply_scene: bool,
        scale: f32,
        dark: bool,
        wake: HeadlessWake,
    ) -> Result<Self, crate::tooling::StartError> {
        let own = app.try_resolve_args(inherited_headless_args(args, selected, apply_scene))?;
        let mut size = if selected {
            own.size.or_else(|| options.physical_size.map(|(w, h)| (w as f32 / scale, h as f32 / scale))).unwrap_or(app.spec.size)
        } else {
            options.physical_size.map(|(w, h)| (w as f32 / scale, h as f32 / scale)).unwrap_or(app.spec.size)
        };
        let transparent = options.transparent;
        let on_top = options.always_on_top;
        app.window_options = options.clone();
        let (chrome, titlebar, fit_height, resize_anchor, color_scheme, cpu_first) = (app.chrome, app.titlebar, app.fit_content_height, app.resize_anchor, app.color_scheme, app.cpu_first);
        let (open, keep_running) = (app.open, app.keep_running || secondary);
        let initial_gpu = app.gpu.take().map(Arc::new);
        let (frame_sink, gpu_frame_sink) = (app.frame_sink.take(), app.gpu_frame_sink.take());
        let comp = app.compositor.take();
        let (on_close_request, on_quit_request, on_close, on_quit, on_quit_cleanup, keep_visible_during_quit_cleanup, on_reopen, on_power, on_clipboard_change, on_open_url, on_open_files) = (
            app.on_close_request, app.on_quit_request, app.on_close, app.on_quit, app.on_quit_cleanup, app.keep_visible_during_quit_cleanup, app.on_reopen, app.on_power, app.on_clipboard_change, app.on_open_url, app.on_open_files,
        );
        let on_ready = app.on_ready.take().filter(|_| args.realtime || args.headless_inspect_socket());
        let on_frame_encoded = app.on_frame_encoded.take();
        let observability = crate::frame::stage::new_host_observability(app.observability.take(), Some(&key));
        let on_share = app.on_share.take();
        let on_services = std::mem::take(&mut app.on_services);
        let settle_ready = app.settle_ready.take();
        let (playground, attach_playground) = (app.playground.take(), app.attach_playground);
        let shared_defaults = crate::app::shared_runtime::SharedWindowDefaults::from_app(&app);
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))] let overlay_defaults = Some(crate::overlay::headless::overlay_defaults_from_app(&app));
        let shared_state = app.shared_state.take();
        rune_host::app::headless_run::note_headless_runtime();
        rune_host::app::headless_run::set_headless_popup_viewport(Some((size.0, size.1, scale)));
        let (spec, mut rt, shared, shortcuts, menus) = {
            let _startup = observability.scope_stages(None);
            let (spec, state, shared, mut runtime) = app
                .try_into_parts(own.scene.as_deref())
                .map_err(crate::tooling::StartError::Headless)?;
            runtime.respect_user_font_smoothing = false;
            if let Some(mode) = own.font_smoothing.or(args.font_smoothing) { runtime.font_smoothing = mode; }
            shared.core.connect(wake.waker());
            let shortcuts = rune_host::app::shell_hooks::ShortcutsGuard::attach(&shared, wake.waker(), true, false);
            let mut menus = rune_host::app::shell_hooks::MenuGuard::attach(&shared, true);
            let setup_waker: Waker = {
                let core = Arc::clone(&shared.core);
                Arc::new(move || core.wake_app())
            };
            let mut rt = runtime_for_configured(&spec, state, size, Env::new(dark, scale), setup_waker, Some(runtime));
            // Keep Live updates on their own wake lane so they do not trip `SharedCore::wake_app`'s `woken` flag.
            rt.set_live_waker(wake.waker());
            menus.sync_app_menu_title(rt.core_mut());
            (spec, rt, shared, shortcuts, menus)
        };
        rt.core_mut().set_window_key(Some(&key));
        own.apply_accessibility_preferences_with(args, rt.core_mut());
        if let Some(attach) = attach_playground {
            attach(&mut rt, playground, &spec, own.playground.clone(), own.variant.clone(), false)
                .map_err(crate::tooling::StartError::Headless)?;
        }
        if selected && own.playground.is_some() && let Some(stage) = own.stage && let Some(window) = crate::playground::window_size_for_stage(&rt, stage) {
            size = window;
            rt.set_viewport(size, scale);
            rune_host::app::headless_run::set_headless_popup_viewport(Some((size.0, size.1, scale)));
        }
        let shared_core = shared.core.clone();
        let shortcuts_core = shared.shortcuts.core_arc();
        let min_size = spec.min_size;
        let rt = match shared_state {
            Some(ss) => crate::app::shared_runtime::HostRuntime::from_owned_with_shared(
                rt,
                ss,
                wake.waker(),
                shared_defaults.clone(),
            ),
            None => crate::app::shared_runtime::HostRuntime::Owned(rt),
        };
        let mut typed: Box<dyn HeadlessApp> = Box::new(TypedHeadlessApp {
            rt, shared, shared_waker: wake.waker(), shared_defaults: Some(shared_defaults), comp, on_close_request, on_quit_request, on_close, on_quit,
            on_quit_cleanup, keep_visible_during_quit_cleanup, on_reopen, on_power, on_clipboard_change, on_open_url, on_open_files, on_share, on_services, settle_ready,
        });
        typed.rt_mut().headless_chrome(chrome, titlebar, options.borderless);
        typed.rt_mut().transparent = transparent;
        typed.rt_mut().host.set_fit_height(fit_height);
        typed.rt_mut().host.set_color_scheme(color_scheme);
        typed.rt_mut().host.set_resize_anchor(resize_anchor);
        if let Some(bars) = own.scroll_bars.or(args.scroll_bars) {
            typed.rt_mut().set_system_scroll_bars(bars);
        }
        let limits = (options.min_size.or(min_size).unwrap_or((0.0, 0.0)), options.max_size);
        if fit_height {
            let height = crate::window::frame::clamp_size((size.0, typed.content_height()), limits.0, limits.1).1;
            typed.rt_mut().set_viewport((size.0, height), scale);
        }
        if args.tree.is_some() {
            typed.rt_mut().enable_key_warnings();
        }
        let has_comp = typed.has_compositor();
        typed.rt_mut().track_marks = has_comp;
        let visible = options.visible && open;
        typed.set_live_visible(visible);
        shared_core.set_visible(visible);
        let resize_from = typed.rt().window_viewport();
        let life = if visible { Life::Shown { sight: Sight::Seen } } else { Life::Unopened };
        Ok(HostedWindow {
            key,
            app: typed,
            handle,
            shared_core,
            shortcuts_core,
            shortcuts,
            menus,
            transparent,
            cpu_first,
            resize_anchor,
            app_options: options,
            keep_running,
            on_top,
            #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))] overlay_defaults,
            initial_gpu,
            frame_sink,
            gpu_frame_sink,
            on_ready,
            on_frame_encoded,
            observability,
            life,
            size,
            limits,
            frame_anim: None,
            idle: true,
            early_place: None,
            placed: None,
            resize_from,
            opened_on_frame: None,
            last_down: (0.0, 0.0),
            drag_target: None,
            quit_hook_ran: false,
            #[cfg(all(not(target_arch = "wasm32"), any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))] inspect: Default::default(),
        })
    }

    #[doc(hidden)] pub fn start_on_desktop(&mut self, desktop: &VirtualDesktop) {
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))] if self.start_overlay_on_desktop(desktop) { return; }
        let opened = desktop.open_at(self.app_options.position, self.size);
        self.app.rt_mut().set_window_origin((opened[0], opened[1]));
    }

    #[doc(hidden)] pub fn effective_cpu_first(&self) -> crate::CpuFirst {
        let env = crate::env::var("RUNE_CPU_FIRST");
        if !cfg!(feature = "cpu-boot") {
            let _ = rune_host::window::cpu_first::warn_missing_cpu_boot(
                self.cpu_first,
                "RUNE_CPU_FIRST",
                env.as_deref(),
            );
        }
        self.cpu_first.resolve(env.as_deref())
    }

    #[doc(hidden)] pub fn visible(&self) -> bool { self.life.shown() }
    #[doc(hidden)] pub fn finished(&self) -> bool { self.life.finished() }
    #[doc(hidden)] pub fn can_key(&self) -> bool { self.life.shown() && !self.app_options.click_through }

    #[doc(hidden)] pub fn publish_visible(&mut self) {
        let visible = self.life.shown();
        self.app.set_live_visible(visible);
        self.shared_core.set_visible(visible);
    }

    #[doc(hidden)] pub fn show(&mut self) {
        if self.life.shown() || !self.life.show() { return; }
        self.app.rt_mut().settle_reveal();
        self.publish_visible();
    }

    #[doc(hidden)] pub fn hide(&mut self) {
        if !self.life.shown() { return; }
        self.life.hide(crate::platform::reopen::stamp);
        self.app.keys_lost();
        self.app.cancel_popups();
        self.app.cancel_file_dialogs();
        self.app.cancel_shares();
        self.app.cancel_auth_sessions();
        self.app.cancel_user_presence();
        self.app.rt_mut().cancel_pointer();
        self.publish_visible();
    }

    #[doc(hidden)] pub fn close(&mut self) {
        if !self.life.closes(self.keep_running, true) { return; }
        self.finish_close(true);
    }

    #[doc(hidden)] pub fn finish_close(&mut self, run_hook: bool) {
        if run_hook { self.app.run_on_close(); }
        self.hide();
        if !self.keep_running {
            self.app.cancel_popups();
            self.app.cancel_file_dialogs();
            self.app.cancel_shares();
            self.app.cancel_auth_sessions();
            self.app.cancel_user_presence();
            self.app.cancel_frame_captures(crate::CaptureError::WindowClosed);
            self.app.drop_compositor();
            self.life.finish();
        }
    }

    #[doc(hidden)] pub fn request(&mut self, request: WindowRequest, changes: &mut WindowChanges, quitting: bool) {
        match request {
            WindowRequest::Open(_) | WindowRequest::Show if self.life.finished() || quitting => {}
            WindowRequest::Open(_) => {
                self.show();
                changes.front = true;
                changes.keys = true;
            }
            WindowRequest::Show => {
                self.show();
                changes.front = true;
            }
            WindowRequest::Hide => self.hide(),
            WindowRequest::Close if quitting => {}
            WindowRequest::Close => self.close(),
        }
    }

    #[doc(hidden)] pub fn apply_place(&mut self, desktop: &VirtualDesktop, request: &crate::windows::PlaceRequest, t: f64) {
        let (display, frame) = desktop.place(request, self.size);
        self.app.rt_mut().set_window_origin((frame[0], frame[1]));
        let record = json!({ "t": t, "display": display, "frame": frame });
        println!("rune-placed {record}");
        self.placed = Some(record);
    }

    #[doc(hidden)] pub fn drain_requests(&mut self, desktop: &VirtualDesktop, t: f64, is_capture: bool, quitting: bool) -> WindowChanges {
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))] if let Some(ov) = self.drain_overlay_requests(desktop, t) { return ov; }
        let mut changes = WindowChanges::default();
        self.shortcuts.drain();
        let requests = self.shared_core.take_window();
        if let Some((order, req)) = requests.app_hide {
            self.app.rt_mut().host.latch_app_hide(order, req);
        }
        self.menus.drain();
        let _receiving = self.shortcuts.receiving();
        self.app.drain_updates(&mut self.menus);
        #[cfg(all(not(target_arch = "wasm32"), any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
        if self.app.rt_mut().take_urgent_frame() || requests.woken || requests.urgent { self.inspect.woken = true; }
        if let Some(p) = requests.position {
            self.app.rt_mut().set_window_origin(desktop.to_points(p));
        }
        if let Some((x, y)) = requests.logical_position {
            self.app.rt_mut().set_window_origin((x as f32, y as f32));
        }
        if let Some(after) = requests.quit {
            changes.quit = Some(changes.quit.map_or(after, |prev| prev.max(after)));
        }
        if let Some(consent) = requests.quit_consent {
            changes.handle_consent = Some(consent);
        }
        if let Some(req) = requests.window {
            self.request(req, &mut changes, quitting);
        }
        if requests.activation == Some(crate::app::Activation::Focus) && self.life.shown() {
            changes.front = true;
            changes.keys = true;
        }
        if let Some(place) = requests.place {
            if is_capture {
                changes.place = Some(place);
            } else {
                self.apply_place(desktop, &place, t);
            }
        }
        let queued = self.handle.as_ref().map(WindowHandle::take_headless).unwrap_or_default();
        for event in queued {
            match event {
                WakeEvent::Window(_, req) => self.request(req, &mut changes, quitting),
                WakeEvent::FullScreen(_, _) => {}
                WakeEvent::Place(_, place) => {
                    if is_capture {
                        changes.place = Some(*place);
                    } else {
                        self.apply_place(desktop, &place, t);
                    }
                }
                WakeEvent::Position(_, p) => { self.app.rt_mut().set_window_origin(desktop.to_points(p)); }
                WakeEvent::LogicalPosition(_, (x, y)) => { self.app.rt_mut().set_window_origin((x as f32, y as f32)); }
                WakeEvent::OuterFrame(_, (x, y), size) => {
                    if self.frame_anim.take().is_some_and(|a| a.notify) {
                        let rt = self.app.rt_mut();
                        let (ox, oy) = rt.host.window_origin();
                        let (vw, vh) = rt.window_viewport();
                        rt.push_frame_landed(crate::FrameLanded { frame: [ox, oy, vw, vh], superseded: true });
                    }
                    let (w, h) = crate::window::frame::clamp_size(size, self.limits.0, self.limits.1);
                    let rt = self.app.rt_mut();
                    rt.host.window_frame = None;
                    let scale = rt.window_scale();
                    rt.set_window_origin((x as f32, y as f32));
                    rt.set_viewport((w, h), scale);
                }
                WakeEvent::Zoom(_) => {}
                WakeEvent::Focus(_) if self.life.shown() => { changes.front = true; changes.keys = true; }
                WakeEvent::Level(_, on) => self.on_top = on,
                WakeEvent::ResizeAnchor(_, anchor) => {
                    self.resize_anchor = anchor;
                    self.app.rt_mut().host.set_resize_anchor(anchor);
                }
                WakeEvent::SizeLimits(_, limits) => self.limits = limits.as_tuple(),
                WakeEvent::Opacity(_, req) => if let Some(h) = &self.handle { h.set_opacity_state(req.target); },
                WakeEvent::BindOpacity(_, b) => if let (Some(h), Some(v)) = (&self.handle, b.peek_f32()) { h.set_opacity_state(v); },
                WakeEvent::Frame(_, mut request) => {
                    let rt = self.app.rt_mut();
                    request.spring = request.resolve_handle_spring(rt.reduced_motion);
                    rt.host.window_frame = Some(rt.host.window_frame.unwrap_or_default().merge(request));
                }
                _ => {}
            }
        }
        if !is_capture {
            for _ in 0..PASSES {
                let user_close = self.app.rt_mut().take_user_close_request();
                if let Some(next) = self.app.rt_mut().take_quit_consent() {
                    changes.tx_consent = Some(match changes.tx_consent {
                        Some(prev) => prev.merge(next),
                        None => next,
                    });
                }
                match self.app.rt_mut().shell_request.take() {
                    Some(Shell::Close) if !quitting => self.close(),
                    Some(Shell::Quit) => {
                        changes.quit = Some(changes.quit.map_or(crate::quit::After::Exit, |prev| prev.max(crate::quit::After::Exit)));
                        break;
                    }
                    Some(Shell::Relaunch) => {
                        changes.quit = Some(crate::quit::After::Relaunch);
                        break;
                    }
                    Some(Shell::Close) => {}
                    None if user_close && !quitting => {
                        changes.user_close_request = true;
                        break;
                    }
                    None => {}
                }
                if self.life.shown() {
                    self.app.open_popup_headless();
                } else {
                    self.app.cancel_popups();
                    self.app.rt_mut().refuse_file_dialog("cannot open a file dialog while the window is hidden");
                    self.app.rt_mut().refuse_share("cannot open a share sheet while the window is hidden");
                    self.app.rt_mut().refuse_auth_session("cannot open an authentication session while the window is hidden");
                    self.app.rt_mut().refuse_user_presence();
                    self.app.rt_mut().refuse_payment("cannot open a payment sheet while the window is hidden");
                }
                if self.app.rt().shell_request.is_none()
                    && !self.app.rt().has_quit_consent()
                    && !self.app.rt().has_user_close_request()
                {
                    break;
                }
            }
        } else {
            if let Some(next) = self.app.rt_mut().take_quit_consent() {
                changes.tx_consent = Some(match changes.tx_consent {
                    Some(prev) => prev.merge(next),
                    None => next,
                });
            }
            match self.app.rt_mut().shell_request.take() {
                Some(Shell::Close) if !quitting => self.close(),
                Some(Shell::Quit) => {
                    changes.quit = Some(changes.quit.map_or(crate::quit::After::Exit, |prev| prev.max(crate::quit::After::Exit)));
                }
                Some(Shell::Relaunch) => {
                    changes.quit = Some(crate::quit::After::Relaunch);
                }
                Some(Shell::Close) | None => {}
            }
        }
        changes
    }

    #[doc(hidden)] pub fn pending(&self) -> bool {
        self.shared_core.asks_window()
            || self.shared_core.has_quit_or_consent()
            || self.app.has_updates()
            || self.app.has_pending_shared_windows()
            || { #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))] { self.has_pending_overlays() } #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))] { false } }
            || self.app.rt().shell_request.is_some()
            || self.app.rt().has_quit_consent()
            || self.handle.as_ref().is_some_and(WindowHandle::headless_pending)
    }

    #[doc(hidden)] pub fn step_background(&mut self, dt: f64, real_t: f64, scale: f32, desktop: &VirtualDesktop, quitting: bool) -> bool {
        if self.finished() { return false; }
        take_window_frame(self.app.rt_mut(), &mut self.frame_anim, real_t, &mut self.limits);
        if !self.idle {
            step_window_frame(self.app.rt_mut(), &mut self.frame_anim, real_t, scale);
        }
        {
            let rt = self.app.rt_mut();
            rt.host.window_resting = self.frame_anim.is_none() && rt.host.window_frame.is_none();
        }
        self.app.tick_overlay(real_t);
        let animating = self.app.frame(dt);
        self.app.open_popup_headless();
        if let Some(limits) = self.app.rt_mut().host.window_size_limits.take() {
            self.limits = limits.as_tuple();
        }
        if self.app.rt().host.window_frame.is_some() {
            let shown = if self.app.rt_mut().host.fit.take_held() { 0.0 } else { dt };
            take_window_frame(self.app.rt_mut(), &mut self.frame_anim, real_t - shown, &mut self.limits);
        }
        self.idle = !animating && self.frame_anim.is_none();
        if let Some(place) = self.shared_core.take_place().or(self.early_place.take()) {
            self.apply_place(desktop, &place, real_t);
        }
        self.app.rt_mut().take_user_close_request() && !quitting
    }

    #[doc(hidden)] pub fn run_on_ready(&mut self) {
        if let Some(mut ready) = self.on_ready.take() {
            let handle = self.handle.clone().unwrap_or_else(|| WindowHandle::new(&self.key));
            ready(&handle);
        }
    }
}

/// Manages all windows in a non-`--desktop` headless run: the initial window(s) plus any windows
/// opened dynamically through `rune::open_window`.
#[doc(hidden)] pub struct WindowPool {
    #[doc(hidden)] pub windows: Vec<HostedWindow>,
    #[doc(hidden)] pub z: Vec<usize>,
    #[doc(hidden)] pub active: Option<usize>,
    #[doc(hidden)] pub pointer_captured: Option<usize>,
    #[doc(hidden)] pub popup_pointer: popup::PopupPointerState,
    #[doc(hidden)] pub capture: Option<usize>,
    #[doc(hidden)] pub target_key: Option<String>,
    #[doc(hidden)] pub scale: f32,
    #[doc(hidden)] pub dark: bool,
    #[doc(hidden)] pub wake: HeadlessWake,
    #[doc(hidden)] pub clipboard: rune_transfer::clipboard::MemoryClipboard,
    #[doc(hidden)] pub script_prefs: crate::tooling::LivePrefs,
    #[doc(hidden)] pub quit: quit::PoolQuit,
    #[doc(hidden)] pub consent: quit::PoolConsent,
}

#[doc(hidden)] pub fn fire_in_pool<E>(pool: &WindowPool, f: impl Fn(&HostedWindow) -> Result<(), E>) -> Result<(), E> {
    let mut first = None;
    for i in pool.probe_order() {
        match f(&pool.windows[i]) {
            Ok(()) => return Ok(()),
            Err(e) => { first.get_or_insert(e); }
        }
    }
    first.map_or(Ok(()), Err)
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn await_key_in_pool(
    pool: &mut WindowPool,
    wake: &HeadlessWake,
    args: &Args,
    desktop: &VirtualDesktop,
    real_t: f64,
    k: usize,
    key: &str,
    wait_s: f64,
) -> Result<bool, crate::tooling::StartError> {
    if pool.any_has_key(key) {
        return Ok(false);
    }
    let deadline = crate::tooling::script::wait_until(crate::time::now(), wait_s)
        .map_err(|msg| crate::tooling::StartError::Headless(format!("script: {msg}")))?;
    loop {
        pool.drain_all(args, desktop, real_t, Some(k))?;
        if pool.exited() { return Ok(true); }
        for w in &mut pool.windows {
            if !w.finished() {
                w.app.frame(0.0);
                w.app.open_popup_headless();
            }
        }
        pool.drain_opened(args, desktop, Some(k), false)?;
        if pool.any_has_key(key) {
            return Ok(true);
        }
        let remaining = deadline.saturating_duration_since(crate::time::now());
        if remaining.is_zero() {
            return Err(crate::tooling::StartError::Headless(format!(
                "script: no element with key {key:?} after {wait_s} s"
            )));
        }
        wake.wait_timeout(remaining.min(super::AWAIT_KEY_POLL_STEP));
    }
}
