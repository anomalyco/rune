//! Dynamic `open_window` and multi-window hosting for non-`--desktop` headless runs.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::app::{SharedCore, WindowRequest};
use crate::desktop::displays::VirtualDesktop;
use crate::el::Shell;
use crate::runtime::Env;
use crate::tooling::{Args, runtime_for_configured};
use crate::window::{Life, Sight, WakeEvent};
use crate::{WindowHandle, WindowSpec};

// This module is itself loaded by `#[path]`, so a child's implicit directory is `headless/`
// rather than `headless/windows/`; name the file so it is found beside this one.
#[path = "windows/quit.rs"] mod quit;
#[path = "windows/target.rs"] mod target;
#[cfg(all(test, not(target_arch = "wasm32")))] #[path = "windows/focus_tests.rs"] mod focus_tests;
#[cfg(all(test, not(target_arch = "wasm32")))] #[path = "windows/quit_tests.rs"] mod quit_tests;
#[cfg(all(test, not(target_arch = "wasm32")))] #[path = "windows/target_tests.rs"] mod target_tests;

use super::HeadlessWake;
use super::app::{HeadlessApp, TypedHeadlessApp};
use super::frame::{step_window_frame, take_window_frame};

/// Bound on cross-window drain passes within one frame.
const PASSES: usize = 8;

/// Clears stale `open_window` specs on entry and on exit (including panics) so tests and
/// sequential headless runs on the same thread never leak specs across runs.
pub(crate) struct OpenedGuard;

impl OpenedGuard {
    pub(crate) fn new() -> Self { let _ = crate::windows::take_opened(); Self }
}

impl Drop for OpenedGuard {
    fn drop(&mut self) { let _ = crate::windows::take_opened(); }
}

/// What one window asked of the pool while draining its requests.
#[derive(Default)]
pub(super) struct WindowChanges {
    pub(super) front: bool,
    pub(super) keys: bool,
    pub(super) quit: bool,
    pub(super) place: Option<crate::windows::PlaceRequest>,
}

/// One hosted window inside a non-`--desktop` headless run, whether initial (`"main"`, a
/// `run_windows` factory window, an `App::window` child) or opened dynamically via
/// `rune::open_window`.
pub(crate) struct HostedWindow {
    pub(super) key: String,
    pub(super) app: Box<dyn HeadlessApp>,
    pub(super) handle: Option<WindowHandle>,
    pub(super) shared_core: Arc<SharedCore>,
    pub(super) shortcuts_core: Arc<crate::shortcuts::HubCore>,
    pub(super) shortcuts: crate::shortcuts::Guard,
    pub(super) menus: crate::native_menu::MenuGuard,
    pub(super) transparent: bool,
    pub(super) resize_anchor: crate::ResizeAnchor,
    pub(super) app_options: crate::WindowOptions,
    pub(super) keep_running: bool,
    pub(super) on_top: bool,
    #[cfg(not(target_arch = "wasm32"))] pub(super) overlay_defaults: Option<crate::overlay::OverlayDefaults>,
    pub(super) initial_gpu: Option<Arc<crate::render::Gpu>>,
    pub(super) frame_sink: Option<Box<dyn crate::tooling::FrameSink>>,
    pub(super) gpu_frame_sink: Option<Box<dyn crate::tooling::GpuFrameSink>>,
    pub(super) on_ready: Option<crate::app::OnWindow>,
    pub(super) on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
    pub(super) observability: crate::frame::stage::HostObservability,
    pub(super) life: Life,
    pub(super) size: (f32, f32),
    pub(super) limits: ((f32, f32), Option<(f32, f32)>),
    pub(super) frame_anim: Option<crate::window::frame::FrameAnim>,
    pub(super) idle: bool,
    pub(super) early_place: Option<crate::windows::PlaceRequest>,
    pub(super) placed: Option<Value>,
    pub(super) resize_from: (f32, f32),
    pub(super) opened_on_frame: Option<usize>,
    pub(super) last_down: (f32, f32),
    pub(super) drag_target: Option<(f32, f32)>,
    pub(super) quit_hook_ran: bool,
    #[cfg(not(target_arch = "wasm32"))] pub(super) inspect: super::inspect::WindowInspectState,
}

fn inherited_headless_args(args: &Args, selected: bool, apply_scene: bool) -> Args {
    let mut inherited = args.clone();
    if !selected { (inherited.size, inherited.stage) = (None, None); }
    if !apply_scene {
        (inherited.scene, inherited.playground, inherited.variant, inherited.stage) = (None, None, None, None);
    }
    inherited
}

impl HostedWindow {
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    pub(crate) fn from_spec<S: 'static>(
        spec: WindowSpec<S>,
        handle: Option<WindowHandle>,
        secondary: bool,
        args: &Args,
        selected: bool,
        apply_scene: bool,
        scale: f32,
        dark: bool,
        wake: HeadlessWake,
    ) -> Result<Self, crate::tooling::StartError> {
        Self::from_app(
            spec.key,
            spec.app,
            spec.options,
            handle,
            secondary,
            args,
            selected,
            apply_scene,
            scale,
            dark,
            wake,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn from_app<S: 'static>(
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
        let (chrome, titlebar, fit_height, resize_anchor, color_scheme) = (app.chrome, app.titlebar, app.fit_content_height, app.resize_anchor, app.color_scheme);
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
        let on_services = std::mem::take(&mut app.on_services);
        let settle_ready = app.settle_ready.take();
        let (playground, attach_playground) = (app.playground.take(), app.attach_playground);
        let shared_defaults = crate::runtime::SharedWindowDefaults::from_app(&app);
        #[cfg(not(target_arch = "wasm32"))] let overlay_defaults = Some(crate::overlay::headless::overlay_defaults_from_app(&app));
        let shared_state = app.shared_state.take();
        crate::credentials::note_headless_runtime();
        let (spec, mut rt, shared, shortcuts, menus) = {
            let _startup = observability.scope_stages(None);
            let (spec, state, shared, mut runtime) = app
                .try_into_parts(own.scene.as_deref())
                .map_err(crate::tooling::StartError::Headless)?;
            runtime.respect_user_font_smoothing = false;
            if let Some(mode) = own.font_smoothing.or(args.font_smoothing) { runtime.font_smoothing = mode; }
            shared.core.connect(wake.waker());
            let shortcuts = crate::shortcuts::Guard::attach(&shared, wake.waker(), true, false);
            let menus = crate::native_menu::MenuGuard::attach(&shared, true);
            let rt = runtime_for_configured(&spec, state, size, Env::new(dark, scale), wake.waker(), Some(runtime));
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
        }
        let shared_core = shared.core.clone();
        let shortcuts_core = shared.shortcuts.core.clone();
        let min_size = spec.min_size;
        let rt = match shared_state {
            Some(ss) => crate::runtime::HostRuntime::from_owned_with_shared(
                rt,
                ss,
                wake.waker(),
                shared_defaults.clone(),
            ),
            None => crate::runtime::HostRuntime::Owned(rt),
        };
        let mut typed: Box<dyn HeadlessApp> = Box::new(TypedHeadlessApp {
            rt, shared, shared_waker: wake.waker(), shared_defaults: Some(shared_defaults), comp, on_close_request, on_quit_request, on_close, on_quit,
            on_quit_cleanup, keep_visible_during_quit_cleanup, on_reopen, on_power, on_clipboard_change, on_open_url, on_open_files, on_services, settle_ready,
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
            resize_anchor,
            app_options: options,
            keep_running,
            on_top,
            #[cfg(not(target_arch = "wasm32"))] overlay_defaults,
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
            #[cfg(not(target_arch = "wasm32"))] inspect: Default::default(),
        })
    }

    pub(super) fn start_on_desktop(&mut self, desktop: &VirtualDesktop) {
        #[cfg(not(target_arch = "wasm32"))] if self.start_overlay_on_desktop(desktop) { return; }
        let opened = desktop.open_at(self.app_options.position, self.size);
        self.app.rt_mut().set_window_origin((opened[0], opened[1]));
    }

    pub(super) fn visible(&self) -> bool { self.life.shown() }
    pub(super) fn finished(&self) -> bool { self.life.finished() }
    pub(super) fn can_key(&self) -> bool { self.life.shown() && !self.app_options.click_through }

    fn publish_visible(&mut self) {
        let visible = self.life.shown();
        self.app.set_live_visible(visible);
        self.shared_core.set_visible(visible);
    }

    fn show(&mut self) {
        if self.life.shown() || !self.life.show() { return; }
        self.app.rt_mut().settle_reveal();
        self.publish_visible();
    }

    pub(super) fn hide(&mut self) {
        if !self.life.shown() { return; }
        self.life.hide(crate::platform::reopen::stamp);
        self.app.rt_mut().keys_lost();
        self.app.cancel_popups();
        self.app.cancel_file_dialogs();
        self.app.cancel_shares();
        self.app.cancel_user_presence();
        self.app.rt_mut().cancel_pointer();
        self.publish_visible();
    }

    pub(super) fn close_requested(&mut self) {
        if !self.life.closes(self.keep_running, true) { return; }
        if self.app.run_close_request() == crate::CloseResponse::Close {
            self.finish_close(false);
        }
    }

    pub(super) fn close(&mut self) {
        if !self.life.closes(self.keep_running, true) { return; }
        self.finish_close(true);
    }

    fn finish_close(&mut self, run_hook: bool) {
        if run_hook { self.app.run_on_close(); }
        self.hide();
        if !self.keep_running {
            self.app.cancel_popups();
            self.app.cancel_file_dialogs();
            self.app.cancel_shares();
            self.app.cancel_user_presence();
            self.app.cancel_frame_captures(crate::CaptureError::WindowClosed);
            self.app.drop_compositor();
            self.life.finish();
        }
    }

    fn request(&mut self, request: WindowRequest, changes: &mut WindowChanges, quitting: bool) {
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

    pub(super) fn apply_place(&mut self, desktop: &VirtualDesktop, request: &crate::windows::PlaceRequest, t: f64) {
        let (display, frame) = desktop.place(request, self.size);
        self.app.rt_mut().set_window_origin((frame[0], frame[1]));
        let record = json!({ "t": t, "display": display, "frame": frame });
        println!("rune-placed {record}");
        self.placed = Some(record);
    }

    pub(super) fn drain_requests(&mut self, desktop: &VirtualDesktop, t: f64, is_capture: bool, quitting: bool) -> WindowChanges {
        #[cfg(not(target_arch = "wasm32"))] if let Some(ov) = self.drain_overlay_requests(desktop, t) { return ov; }
        let mut changes = WindowChanges::default();
        self.shortcuts.drain();
        let requests = self.shared_core.take_window();
        self.menus.drain();
        let _receiving = self.shortcuts.receiving();
        self.app.drain_updates(&mut self.menus);
        #[cfg(not(target_arch = "wasm32"))]
        if self.app.rt_mut().take_urgent_frame() || requests.woken || requests.urgent { self.inspect.woken = true; }
        if let Some(p) = requests.position {
            self.app.rt_mut().set_window_origin(desktop.to_points(p));
        }
        if let Some((x, y)) = requests.logical_position {
            self.app.rt_mut().set_window_origin((x as f32, y as f32));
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
                match self.app.rt_mut().shell_request.take() {
                    Some(Shell::Close) if !quitting => self.close(),
                    Some(Shell::Quit) => { changes.quit = true; break; }
                    Some(Shell::Close | Shell::Relaunch) => {}
                    None if user_close && !quitting => self.close_requested(),
                    None => {}
                }
                if self.life.shown() {
                    self.app.open_popup_headless();
                } else {
                    self.app.cancel_popups();
                    self.app.rt_mut().refuse_file_dialog("cannot open a file dialog while the window is hidden");
                    self.app.rt_mut().refuse_share("cannot open a share sheet while the window is hidden");
                    self.app.rt_mut().refuse_user_presence();
                }
                if self.app.rt().shell_request.is_none() && !self.app.rt().has_user_close_request() {
                    break;
                }
            }
        } else {
            match self.app.rt_mut().shell_request.take() {
                Some(Shell::Close) if !quitting => self.close(),
                Some(Shell::Quit) => changes.quit = true,
                Some(Shell::Close | Shell::Relaunch) | None => {}
            }
        }
        changes
    }

    pub(super) fn pending(&self) -> bool {
        self.shared_core.asks_window()
            || self.app.has_updates()
            || self.app.has_pending_shared_windows()
            || { #[cfg(not(target_arch = "wasm32"))] { self.has_pending_overlays() } #[cfg(target_arch = "wasm32")] { false } }
            || self.app.rt().shell_request.is_some()
            || self.handle.as_ref().is_some_and(WindowHandle::headless_pending)
    }

    pub(super) fn step_background(&mut self, dt: f64, real_t: f64, scale: f32, desktop: &VirtualDesktop, quitting: bool) {
        if self.finished() { return; }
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
        if self.app.rt_mut().take_user_close_request() && !quitting {
            self.close_requested();
        }
    }

    pub(super) fn run_on_ready(&mut self) {
        if let Some(mut ready) = self.on_ready.take() {
            let handle = self.handle.clone().unwrap_or_else(|| WindowHandle::new(&self.key));
            ready(&handle);
        }
    }
}

/// Manages all windows in a non-`--desktop` headless run: the initial window(s) plus any windows
/// opened dynamically through `rune::open_window`.
pub(super) struct WindowPool {
    pub(super) windows: Vec<HostedWindow>,
    pub(super) z: Vec<usize>,
    pub(super) active: Option<usize>,
    pub(super) pointer_captured: Option<usize>,
    pub(super) capture: Option<usize>,
    pub(super) target_key: Option<String>,
    pub(super) scale: f32,
    pub(super) dark: bool,
    pub(super) wake: HeadlessWake,
    pub(super) script_prefs: crate::tooling::LivePrefs,
    quit: quit::PoolQuit,
}

impl WindowPool {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        mut windows: Vec<HostedWindow>,
        args: &Args,
        desktop: &VirtualDesktop,
        scale: f32,
        dark: bool,
        wake: HeadlessWake,
    ) -> Result<Self, crate::tooling::StartError> {
        for w in &mut windows {
            w.start_on_desktop(desktop);
        }
        let target_key = args.window.clone();
        let capture = match &target_key {
            Some(key) => windows.iter().position(|w| !w.finished() && w.key == *key),
            None if !windows.is_empty() => Some(0),
            None => None,
        };
        let mut z: Vec<usize> = (0..windows.len()).collect();
        z.sort_unstable_by_key(|&i| ({ #[cfg(not(target_arch = "wasm32"))] { windows[i].z_rank() } #[cfg(target_arch = "wasm32")] { u8::from(windows[i].on_top) } }, i));
        let active = capture
            .filter(|&i| windows[i].can_key() || target_key.is_some())
            .or_else(|| z.iter().rev().copied().find(|&i| windows[i].can_key()));
        let mut pool = WindowPool {
            windows,
            z,
            active,
            pointer_captured: None,
            capture,
            target_key,
            scale,
            dark,
            wake, script_prefs: Default::default(), quit: quit::PoolQuit::default(),
        };
        // Drain any windows opened during initial state creation (`init`, `--scene`, `setup`).
        pool.drain_opened(args, desktop, None, true)?;
        // When `--window KEY` matched a window (initial or opened during startup), ensure it
        // starts active even if registered hidden or click-through.
        if let Some(cap) = pool.capture && pool.can_script_window(cap) {
            if pool.windows[cap].visible() {
                pool.bring_to_front(cap);
            }
            pool.active = Some(cap);
        }
        if !args.list_windows && let Some(initial) = pool.active.take() {
            pool.focus(Some(initial));
        }
        Ok(pool)
    }

    pub(super) fn take_initial_gpu(&mut self) -> Option<Arc<crate::render::Gpu>> {
        if let Some(cap) = self.capture && let Some(gpu) = self.windows[cap].initial_gpu.take() {
            return Some(gpu);
        }
        self.windows.iter_mut().find_map(|w| w.initial_gpu.take())
    }

    pub(super) fn take_frame_sink(&mut self) -> Option<Box<dyn crate::tooling::FrameSink>> { self.capture.and_then(|c| self.windows[c].frame_sink.take()).or_else(|| self.windows.iter_mut().find_map(|w| w.frame_sink.take())) }
    pub(super) fn take_gpu_frame_sink(&mut self) -> Option<Box<dyn crate::tooling::GpuFrameSink>> { self.capture.and_then(|c| self.windows[c].gpu_frame_sink.take()).or_else(|| self.windows.iter_mut().find_map(|w| w.gpu_frame_sink.take())) }

    pub(super) fn bring_to_front(&mut self, i: usize) {
        self.z.retain(|&j| j != i);
        self.z.push(i);
        sort_z(&mut self.z, &self.windows);
    }

    pub(super) fn focus(&mut self, next: Option<usize>) {
        if self.active == next { return; }
        if let Some(old) = self.active {
            if self.pointer_captured == Some(old) { self.pointer_captured = None; }
            self.windows[old].app.window_focus(false);
        }
        if let Some(new) = next {
            self.windows[new].app.window_focus(true);
        }
        self.active = next;
    }

    fn topmost_visible(&self) -> Option<usize> {
        self.z.iter().rev().copied().find(|&i| self.windows[i].can_key())
    }

    pub(super) fn settle_active(&mut self) {
        if self.pointer_captured.is_some_and(|i| !self.can_script_window(i)) {
            self.pointer_captured = None;
        }
        if self.active.is_some_and(|i| self.can_script_window(i)) {
            return;
        }
        let next = self.topmost_visible().or_else(|| self.capture.filter(|&i| self.can_script_window(i)));
        if next != self.active {
            self.focus(next);
        }
    }

    /// Drains any windows queued by `rune::open_window`. Returns true when at least one new
    /// window was hosted.
    fn has_pending_opens(&self) -> bool {
        !self.quitting()
            && (crate::windows::has_opened()
                || self.windows.iter().any(|w| !w.finished() && (w.app.has_pending_shared_windows() || { #[cfg(not(target_arch = "wasm32"))] { w.has_pending_overlays() } #[cfg(target_arch = "wasm32")] { false } })))
    }

    pub(super) fn drain_opened(
        &mut self,
        args: &Args,
        desktop: &VirtualDesktop,
        current_frame: Option<usize>,
        startup: bool,
    ) -> Result<bool, crate::tooling::StartError> {
        let mut added = false;
        let mut opened_target = None;
        let mut last_focusable = None;
        while self.has_pending_opens() {
            let mut raw = crate::windows::take_opened();
            for w in &mut self.windows {
                if !w.finished() && w.app.has_pending_shared_windows() { raw.extend(w.app.take_pending_shared_windows()); }
                #[cfg(not(target_arch = "wasm32"))]
                if !w.finished() && w.has_pending_overlays() { raw.extend(w.take_pending_overlays()); }
            }
            let specs = crate::windows::flatten_with_overlays(raw);
            if specs.is_empty() { break; }
            for spec in specs {
                if spec.key().is_empty() {
                    eprintln!("rune: empty window key");
                    spec.reject("empty window key".into());
                    continue;
                }
                if self.windows.iter().any(|w| !w.finished() && w.key == spec.key()) {
                    let reason = format!("a window keyed {:?} is already open", spec.key());
                    eprintln!("rune: {reason}");
                    spec.reject(reason);
                    continue;
                }
                let is_target = self.target_key.as_deref() == Some(spec.key());
                let mut win = spec.into_headless(args, is_target, false, self.scale, self.dark, self.wake.clone())?;
                self.script_prefs.apply_to(win.app.rt_mut());
                win.start_on_desktop(desktop);
                win.opened_on_frame = current_frame;
                let idx = self.windows.len();
                let visible = win.visible();
                let can_key = win.can_key();
                self.windows.push(win);
                self.z.push(idx);
                sort_z(&mut self.z, &self.windows);
                if is_target {
                    self.capture = Some(idx);
                    opened_target = Some(idx);
                }
                if visible {
                    self.bring_to_front(idx);
                    if !startup && can_key {
                        last_focusable = Some(idx);
                    }
                }
                if current_frame.is_some() {
                    self.windows[idx].app.frame(0.0);
                    self.windows[idx].app.open_popup_headless();
                }
                added = true;
            }
        }
        if let Some(target) = opened_target.filter(|&i| !self.windows[i].finished()) {
            if self.windows[target].visible() {
                self.bring_to_front(target);
            }
            if startup {
                self.active = Some(target);
            } else {
                self.focus(Some(target));
            }
        } else if let Some(idx) = last_focusable.filter(|&i| self.windows[i].can_key()) {
            self.focus(Some(idx));
        }
        Ok(added)
    }

    pub(super) fn drain_all(
        &mut self,
        args: &Args,
        desktop: &VirtualDesktop,
        t: f64,
        current_frame: Option<usize>,
    ) -> Result<Option<crate::windows::PlaceRequest>, crate::tooling::StartError> {
        if self.poll_quit_cleanup(t) || self.exited() { return Ok(None); }
        let mut capture_place = None;
        for _ in 0..PASSES {
            self.drain_opened(args, desktop, current_frame, false)?;
            let mut i = 0;
            while i < self.windows.len() {
                let (is_capture, was_visible, quitting) = (self.capture == Some(i), self.windows[i].visible(), self.quitting());
                let changes = self.windows[i].drain_requests(desktop, t, is_capture, quitting);
                if was_visible && !self.windows[i].visible() && self.pointer_captured == Some(i) {
                    self.pointer_captured = None;
                }
                if is_capture && let Some(p) = changes.place { capture_place = Some(p); }
                if changes.front && self.windows[i].visible() { self.bring_to_front(i); }
                if changes.keys && self.windows[i].can_key() { self.focus(Some(i)); }
                if changes.quit {
                    self.begin_quit(crate::QuitReason::User, t);
                    if self.exited() { return Ok(capture_place); }
                }
                i += 1;
            }
            if self.poll_quit_cleanup(t) { return Ok(capture_place); }
            self.settle_active();
            if !self.has_pending_opens() && !self.windows.iter().any(|w| !w.finished() && w.pending()) {
                break;
            }
        }
        Ok(capture_place)
    }

    pub(super) fn compositor_features(&self) -> wgpu::Features {
        self.windows.iter().fold(wgpu::Features::empty(), |f, w| f | w.app.compositor_features())
    }

    pub(super) fn missing_window_error(&self) -> String {
        match &self.target_key {
            Some(key) => format!("no window {key:?}; use --list-windows"),
            None => "the app created no windows".into(),
        }
    }
}

fn sort_z(z: &mut [usize], windows: &[HostedWindow]) {
    let rank = |i: usize| { #[cfg(not(target_arch = "wasm32"))] { windows[i].z_rank() } #[cfg(target_arch = "wasm32")] { u8::from(windows[i].on_top) } };
    for i in 1..z.len() { let mut j = i; while j > 0 && rank(z[j - 1]) > rank(z[j]) { z.swap(j - 1, j); j -= 1; } }
}
pub(super) fn fire_in_pool<E>(pool: &WindowPool, f: impl Fn(&HostedWindow) -> Result<(), E>) -> Result<(), E> {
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
pub(super) fn await_key_in_pool(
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
