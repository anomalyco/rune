//! One headless window in a `--desktop` run and its [`Member`] implementation.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::app::{Shared, SharedCore, WindowRequest, WindowRequests};
use crate::compose::Compositor;
use crate::desktop::Slot;
use crate::desktop::displays::VirtualDesktop;
use crate::frame::encoded::{FrameReports, OnFrameEncoded};
use crate::render::{Gpu, Renderer};
use crate::runtime::{AppDriver, Env, HostRuntime, RuntimeCore, SharedWindowDefaults};
#[cfg(test)]
use crate::runtime::Runtime;
use crate::time::Instant;
use crate::tooling::{Args, Kind, Trace};
use crate::window::Life;
use super::{HostedApp, WindowChanges, WindowHost, WindowLife};
use crate::{WindowHandle, WindowSpec};

mod member;

/// Corner radius of a titled window, in points.
const RADIUS: f32 = 10.0;

/// What a window asked of the desktop while it drained its requests.
pub(crate) use super::WindowChanges as Changes;

/// One window of a `--desktop` run, whatever its state type.
pub(crate) trait Member {
    fn key(&self) -> &str;
    /// x, y, width, height in global points.
    fn frame(&self) -> [f32; 4];
    fn visible(&self) -> bool;
    /// True after a non-`keep_running` window closed permanently.
    fn finished(&self) -> bool { false }
    fn enable_key_warnings(&mut self) {}
    fn run_on_ready(&mut self) -> bool { false }
    fn click_through(&self) -> bool;
    fn on_top(&self) -> bool;
    /// Corner radius in points.
    fn radius(&self) -> f32;
    fn shadow(&self) -> bool;
    fn features(&self) -> wgpu::Features;
    fn take_initial_gpu(&mut self) -> Option<Arc<Gpu>> { None }
    /// Its first frame: where it opens on `desktop` when it has no position.
    fn start(&mut self, desktop: &VirtualDesktop);
    fn trace_on(&mut self);
    /// Applies what the app asked since the last call (updates, show/hide, place, close).
    fn drain(&mut self, desktop: &VirtualDesktop, t: f64) -> Changes;
    /// Something asked of it since `drain`, such as by a focus change another window's drain made.
    fn pending(&self) -> bool;
    fn has_pending_shared_windows(&self) -> bool { false }
    fn take_pending_shared_windows(&mut self) -> Vec<crate::AnyWindowSpec> { Vec::new() }
    /// Its last frame no longer shows its state, size or input.
    fn stale(&self) -> bool;
    fn advance(&mut self, dt: f64);
    fn focus(&mut self, focused: bool);
    /// Resizes the window by `(dw, dh)` from the size where `(0, 0)` started.
    fn resize_by(&mut self, dw: f32, dh: f32);
    /// Pointer and keyboard input; pointer kinds at `at`, in window points.
    fn input(&mut self, kind: &Kind, at: (f32, f32));
    fn leave(&mut self);
    fn find(&self, key: &str) -> Option<(f32, f32)>;
    fn pointer(&self) -> Option<(f32, f32)>;
    fn shortcut(&self, shortcut: &crate::Shortcut) -> Result<(), crate::ShortcutError>;
    /// How reopening the app sees it.
    fn reopen_candidate(&self) -> crate::platform::reopen::Candidate;
    /// Runs `App::on_reopen`; true when it handled the reopen.
    fn reopen_hook(&mut self, has_visible_windows: bool) -> bool;
    /// Runs `App::on_power` if live.
    fn power_hook(&mut self, _event: crate::PowerEvent) {}
    /// Shows it in front with the keyboard, as the default reopen.
    fn reopen(&mut self) -> Changes;
    /// Runs `App::on_close_request` and closes the window unless it defers.
    fn close_requested(&mut self) {}
    /// Runs `App::on_quit_request` / `App::on_quit_request_with_reason` if live; returns
    /// `Some(QuitResponse)` when registered.
    fn quit_requested(&mut self, _reason: crate::QuitReason) -> Option<crate::QuitResponse> { None }
    fn menu(&self, item: &str) -> Result<(), crate::MenuError>;
    fn popup_open(&self) -> bool;
    fn resolve_popup(&mut self, picked: Option<&str>) -> Result<(), crate::PopupMenuError>;
    fn file_dialog_open(&self) -> bool;
    fn resolve_file_dialog(&mut self, path: Option<std::path::PathBuf>) -> Result<(), crate::FileDialogError>;
    fn resolve_file_dialog_files(&mut self, paths: Option<Vec<std::path::PathBuf>>) -> Result<(), crate::FileDialogError>;
    /// Draws its frame into `slot`, `px` device pixels.
    fn render(&mut self, gpu: &Gpu, slot: &Slot, px: (u32, u32), dt: f64, update_ms: f64, frame_start: Instant);
    fn flush_interaction(&mut self);
    fn backdrop_dark(&self) -> Option<bool>;
    fn tree(&self, t: f64) -> Value;
    fn trace(&mut self, trace: &mut Trace, t_ms: f64, cpu_ms: f64);
    fn summary(&mut self, device: &wgpu::Device) -> Option<String>;
}

type DesktopRenderArgs<'a> = crate::frame::compositor::CompositorArgs<'a>;

/// The `--desktop` run hosts the same non-generic app boundary as a headless run; this name
/// keeps the desktop window reading as a desktop host.
pub(super) use super::HostedApp as DesktopApp;

pub(super) struct TypedDesktopApp<S: 'static> {
    pub(super) rt: HostRuntime<S>,
    pub(super) shared: Arc<Shared<S>>,
    pub(super) shared_defaults: Option<SharedWindowDefaults>,
    pub(super) comp: Option<Box<dyn Compositor<S>>>,
    pub(super) on_close_request: Option<fn(&mut S, &mut crate::Tx) -> crate::CloseResponse>,
    pub(super) on_quit_request: Option<crate::app::QuitRequestHook<S>>,
    pub(super) on_close: Option<fn(&mut S, &mut crate::Tx)>,
    pub(super) on_reopen: Option<fn(&mut S, bool, &mut crate::Tx) -> bool>,
    pub(super) on_power: Option<crate::power::OnPower<S>>,
}

impl<S: 'static> HostedApp for TypedDesktopApp<S> {
    fn rt(&self) -> &RuntimeCore { self.rt.core() }
    fn rt_mut(&mut self) -> &mut RuntimeCore { self.rt.core_mut() }
    fn bridge(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        self.rt.with_driver(f);
    }

    fn drain_updates(&mut self, menus: &mut crate::native_menu::MenuGuard) -> WindowRequests {
        let reqs = self.shared.drain(|f| {
            self.rt.update_if(f);
            menus.drain();
        });
        self.rt.sync_shared_revision();
        reqs
    }
    fn has_updates(&self) -> bool { self.shared.has_updates() || self.rt.is_shared_stale() }
    fn is_shared_stale(&self) -> bool { self.rt.is_shared_stale() }
    fn has_pending_shared_windows(&self) -> bool {
        !self.rt.core().host.pending_shared_windows.is_empty() || self.shared.has_shared_windows()
    }
    fn take_pending_shared_windows(&mut self) -> Vec<crate::AnyWindowSpec> {
        let from_handle = self.shared.take_shared_windows();
        self.rt.take_pending_shared_windows(Arc::new(|| {}), self.shared_defaults.as_ref(), from_handle)
    }

    fn has_compositor(&self) -> bool { self.comp.is_some() }
    fn compositor_features(&self) -> wgpu::Features {
        self.comp.as_ref().map_or(wgpu::Features::empty(), |c| c.features())
    }
    fn render_compositor(&mut self, args: DesktopRenderArgs<'_>) -> bool {
        let Some(comp) = self.comp.as_deref_mut() else { return false };
        self.rt.with_runtime_mut(|rt| crate::frame::compositor::render(Some(comp), rt, args))
    }
    fn compositor_summary(&mut self, device: &wgpu::Device) -> Option<String> {
        self.comp.as_mut().and_then(|c| c.summary(device))
    }

    fn close_response(&mut self) -> crate::CloseResponse {
        let Some(f) = self.on_close_request else { return crate::CloseResponse::Close };
        let mut resp = crate::CloseResponse::Close;
        self.rt.update(|s, tx| resp = f(s, tx));
        resp
    }
    fn run_on_close(&mut self) {
        if let Some(f) = self.on_close { self.rt.update(f); }
    }
    fn run_on_quit_request(&mut self, reason: crate::QuitReason) -> Option<crate::QuitResponse> {
        let hook = self.on_quit_request?;
        let mut resp = crate::QuitResponse::Quit;
        self.rt.update(|s, tx| resp = hook.call(s, reason, tx));
        Some(resp)
    }
    fn run_on_reopen(&mut self, has_visible_windows: bool) -> bool {
        let Some(f) = self.on_reopen else { return false };
        let mut handled = false;
        self.rt.update(|s, tx| handled = f(s, has_visible_windows, tx));
        handled
    }
    fn run_on_power(&mut self, event: crate::PowerEvent) {
        if let Some(f) = self.on_power { self.rt.update(|s, tx| f(s, event, tx)); }
    }

    #[cfg(test)]
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any { self }
}

fn inherited_window_args(args: &Args, selected: bool) -> Args {
    // --size is the whole output here; each window keeps its own size.
    let mut inherited = args.clone();
    inherited.size = None;
    if !selected { inherited.scene = None; inherited.playground = None; inherited.variant = None; }
    inherited
}

pub(super) struct WindowInit {
    pub(super) key: String,
    pub(super) shared_core: Arc<SharedCore>,
    pub(super) shortcuts_core: Arc<crate::shortcuts::HubCore>,
    pub(super) shortcuts: crate::shortcuts::Guard,
    pub(super) menus: crate::native_menu::MenuGuard,
    pub(super) handle: Option<WindowHandle>,
    pub(super) options: crate::WindowOptions,
    pub(super) native: crate::MacWindowOptions,
    pub(super) chrome: crate::Chrome,
    pub(super) titlebar: Option<crate::Titlebar>,
    pub(super) fit_height: bool,
    pub(super) centered: bool,
    pub(super) color_scheme: crate::ColorScheme,
    pub(super) resize_anchor: crate::ResizeAnchor,
    pub(super) aspect_ratio: Option<(f32, f32)>,
    pub(super) keep_awake: bool,
    pub(super) min_size: Option<(f32, f32)>,
    pub(super) initial_gpu: Option<Arc<Gpu>>,
    pub(super) on_ready: Option<crate::app::OnWindow>,
    pub(super) on_frame_encoded: Option<OnFrameEncoded>,
    pub(super) fps: f64,
    pub(super) scroll_bars: Option<crate::platform::scroll_bars::ScrollBars>,
    pub(super) key_warnings: bool,
    pub(super) open: bool,
    pub(super) keep_running: bool,
    pub(super) main: bool,
    pub(super) size: (f32, f32),
}

pub(crate) struct Window {
    key: String,
    app: Box<dyn DesktopApp>,
    shared_core: Arc<SharedCore>,
    shortcuts_core: Arc<crate::shortcuts::HubCore>,
    shortcuts: crate::shortcuts::Guard,
    menus: crate::native_menu::MenuGuard,
    handle: Option<WindowHandle>,
    initial_gpu: Option<Arc<Gpu>>, on_ready: Option<crate::app::OnWindow>,
    renderer: Option<Renderer>,
    reports: FrameReports,
    launcher: bool,
    /// A nonactivating panel, launcher or not: reopening never brings it back.
    panel: bool,
    /// The app's own window, not one `App::window` added.
    main: bool,
    fit_height: bool,
    centered: bool,
    resize_anchor: crate::ResizeAnchor,
    aspect_ratio: Option<(f32, f32)>,
    visible: [f32; 4],
    limits: ((f32, f32), Option<(f32, f32)>),
    frame_anim: Option<crate::window::frame::FrameAnim>,
    idle: bool,
    virtual_t: f64,
    shadow: bool,
    click_through: bool,
    on_top: bool,
    radius: f32,
    position: Option<(i32, i32)>,
    /// `WindowOptions::physical_size`, in pixels of the display the window opens on.
    physical: Option<(u32, u32)>,
    frame: [f32; 4],
    resize_from: (f32, f32),
    life: WindowLife,
    placed: Option<Value>,
}

impl Window {
    pub(crate) fn new<S: 'static>(spec: WindowSpec<S>, handle: Option<WindowHandle>, args: &Args, selected: bool, main: bool, scale: f32) -> Self {
        let WindowSpec { key, mut app, options, .. } = spec;
        let own = app.resolve_args(inherited_window_args(args, selected));
        let (initial_gpu, comp) = (app.gpu.take().map(Arc::new), app.compositor.take());
        let on_ready = app.on_ready.take().filter(|_| args.realtime);
        let on_frame_encoded = app.on_frame_encoded.take();
        let keep_awake = app.keep_awake;
        let color_scheme = app.color_scheme;
        let (open, keep_running, fit_height, centered, resize_anchor, aspect_ratio, on_close_request, on_quit_request, on_close, on_reopen, on_power) = (
            app.open, app.keep_running, app.fit_content_height, app.placement.centered, app.resize_anchor, app.aspect_ratio, app.on_close_request, app.on_quit_request, app.on_close, app.on_reopen, app.on_power,
        );
        let native = std::mem::take(&mut app.macos_window);
        let (chrome, titlebar) = (app.chrome, app.titlebar);
        let (playground, attach_playground) = (app.playground.take(), app.attach_playground);
        let shared_defaults = SharedWindowDefaults::from_app(&app);
        let shared_state = app.shared_state.take();
        crate::credentials::note_headless_runtime();
        let (spec, state, shared, mut runtime) = app.into_parts(own.scene.as_deref());
        runtime.respect_user_font_smoothing = false;
        if let Some(mode) = own.font_smoothing.or(args.font_smoothing) { runtime.font_smoothing = mode; }
        let shortcuts = crate::shortcuts::Guard::attach(&shared, Arc::new(|| {}), true, false);
        let menus = crate::native_menu::MenuGuard::attach(&shared, true);
        let size = own.size.unwrap_or(spec.size);
        let min_size = spec.min_size;
        let dark = own.theme.as_deref() != Some("light");
        let mut rt = crate::tooling::runtime_for_configured(&spec, state, size, Env::new(dark, scale), Arc::new(|| {}), Some(runtime));
        rt.core_mut().set_window_key(Some(&key));
        if let Some(attach) = attach_playground {
            attach(&mut rt, playground, &spec, own.playground.clone(), own.variant.clone(), false);
        }
        let (shared_core, shortcuts_core) = (shared.core.clone(), shared.shortcuts.core.clone());
        let rt = match shared_state {
            Some(ss) => HostRuntime::from_owned_with_shared(rt, ss, Arc::new(|| {}), shared_defaults.clone()),
            None => HostRuntime::Owned(rt),
        };
        let typed = Box::new(TypedDesktopApp { rt, shared, shared_defaults: Some(shared_defaults), comp, on_close_request, on_quit_request, on_close, on_reopen, on_power });
        Self::from_app(typed, WindowInit {
            key,
            shared_core,
            shortcuts_core,
            shortcuts,
            menus,
            handle,
            options,
            native,
            chrome,
            titlebar,
            fit_height,
            centered,
            color_scheme,
            resize_anchor,
            aspect_ratio,
            keep_awake,
            min_size,
            initial_gpu, on_ready,
            on_frame_encoded,
            fps: args.fps.max(1.0),
            scroll_bars: own.scroll_bars.or(args.scroll_bars),
            key_warnings: selected && args.tree.is_some(),
            open,
            keep_running,
            main,
            size,
        })
    }

    pub(super) fn from_app(mut app: Box<dyn DesktopApp>, init: WindowInit) -> Self {
        let WindowInit {
            key, shared_core, shortcuts_core, shortcuts, menus, handle, options, native,
            chrome, titlebar, fit_height, centered, color_scheme, resize_anchor, aspect_ratio, keep_awake, min_size, initial_gpu, on_ready, on_frame_encoded, fps, scroll_bars,
            key_warnings, open, keep_running, main, size,
        } = init;
        let has_comp = app.has_compositor();
        {
            let rt = app.rt_mut();
            if let Some(bars) = scroll_bars { rt.set_system_scroll_bars(bars); }
            rt.headless_chrome(chrome, titlebar, options.borderless);
            rt.transparent = options.transparent;
            rt.host.set_fit_height(fit_height);
            rt.host.set_color_scheme(color_scheme);
            rt.host.set_resize_anchor(resize_anchor);
            rt.host.keep_awake = keep_awake;
            if let Some(h) = &handle { h.seed_keep_awake(keep_awake); }
            rt.track_marks = has_comp;
            if key_warnings { rt.commit.enable_key_warnings(); }
        }
        let mut reports = FrameReports::new(on_frame_encoded, Some(&key));
        reports.set_refresh(Some(fps));
        let limits = crate::tooling::virtual_desktop::headless_size_limits(&options, min_size);
        let visible = options.visible && open;
        app.set_live_visible(visible);
        shared_core.set_visible(visible);
        let decorated = !options.borderless && !options.transparent;
        Window {
            key,
            app,
            shared_core,
            shortcuts_core,
            shortcuts,
            menus,
            handle,
            initial_gpu, on_ready,
            renderer: None,
            reports,
            launcher: native.launcher,
            panel: native.nonactivating_panel,
            main,
            fit_height,
            centered,
            resize_anchor,
            aspect_ratio,
            visible: [0.0, 0.0, 1920.0, 1080.0],
            limits,
            frame_anim: None,
            idle: true,
            virtual_t: 0.0,
            shadow: native.shadow != Some(false),
            click_through: options.click_through,
            on_top: options.always_on_top,
            radius: if decorated { RADIUS } else { 0.0 },
            position: options.position,
            physical: options.physical_size,
            frame: [0.0, 0.0, size.0, size.1],
            resize_from: size,
            life: WindowLife::new(
                if visible { Life::Shown { sight: crate::window::Sight::Seen } } else { Life::Unopened },
                keep_running,
            ),
            placed: None,
        }
    }

    #[cfg(test)]
    pub(super) fn rt_mut<S: 'static>(&mut self) -> &mut Runtime<S> {
        self.app.as_any_mut().downcast_mut::<TypedDesktopApp<S>>().expect("desktop window state type").rt.as_owned_mut()
    }

    fn request(&mut self, request: WindowRequest, changes: &mut Changes) {
        self.life.request(request, &mut *self.app, &self.shared_core, changes, self.launcher);
    }

    /// As the native host handles a user-initiated close request: asks `App::on_close_request`
    /// before closing, and keeps the window open on `CloseResponse::Defer`.
    fn close_requested(&mut self) {
        self.life.close_requested(&mut *self.app, &self.shared_core);
    }

    /// As the native host closes (`Life::closes`): a headless window always exists.
    fn close(&mut self) {
        self.life.close(&mut *self.app, &self.shared_core);
    }

    fn place(&mut self, desktop: &VirtualDesktop, request: &crate::windows::PlaceRequest, t: f64) {
        let size = (self.frame[2], self.frame[3]);
        let (display, frame) = desktop.place(request, size);
        if let Some(d) = desktop.displays.iter().find(|d| d.id == display) {
            self.visible = d.frame.map(|v| v as f32);
        }
        let record = json!({ "t": t, "window": self.key, "display": display, "frame": frame });
        println!("rune-placed {record}");
        self.placed = Some(record);
        self.position = None;
        self.resize(frame);
    }

    fn take_desktop_frame(&mut self, start: f64) {
        if let Some(anchor) = self.app.rt_mut().host.window_resize_anchor.take() {
            self.resize_anchor = anchor;
        }
        if let Some(limits) = self.app.rt_mut().host.window_size_limits.take() {
            self.limits = limits.as_tuple();
        }
        if let Some(ratio) = self.app.rt_mut().host.window_aspect_ratio.take() {
            self.aspect_ratio = ratio;
        }
        if let Some(keep_awake) = self.app.rt_mut().host.window_keep_awake.take()
            && let Some(h) = &self.handle
        {
            h.set_keep_awake_state(keep_awake);
        }
        let rt = self.app.rt_mut();
        rt.host.fit.take_held();
        let Some(request) = rt.host.window_frame.take() else { return };
        if request.size.is_none() && !request.center { return; }
        let size = request.size.map(|s| {
            crate::window::frame::clamp_size_with_aspect(s, self.limits.0, self.limits.1, self.aspect_ratio)
        });
        let scale = rt.window_scale();
        let base = self.frame_anim.as_ref().map_or(self.frame, |a| a.to);
        let aspect = self.aspect_ratio.map(|ratio| crate::window::frame::AspectConstraint {
            ratio,
            chrome: (0.0, 0.0),
        });
        let to = crate::window::frame::snap_anchored(
            crate::window::frame::target(base, size, self.limits.0, request.center, self.visible, self.resize_anchor, aspect),
            scale,
            self.resize_anchor,
        );
        self.frame_anim = Some(crate::window::frame::FrameAnim::retarget(
            self.frame_anim.as_ref(),
            request.spring,
            start,
            self.frame,
            to,
        ));
    }

    fn step_desktop_frame(&mut self, scale: f32) {
        let Some(moving) = self.frame_anim else { return };
        let rect = crate::window::frame::snap_anchored(moving.sample(self.virtual_t).0, scale, self.resize_anchor);
        if self.frame != rect {
            self.frame = rect;
            self.resize_from = (rect[2], rect[3]);
            let rt = self.app.rt_mut();
            rt.step_viewport((rect[2], rect[3]), scale);
            rt.set_window_origin((rect[0], rect[1]));
        }
        if moving.done(self.virtual_t) { self.frame_anim = None; }
    }

    fn move_to(&mut self, (x, y): (f32, f32)) {
        self.frame[0] = x;
        self.frame[1] = y;
        self.app.rt_mut().set_window_origin((x, y));
    }

    fn resize(&mut self, frame: [f32; 4]) {
        self.frame = frame;
        self.resize_from = (frame[2], frame[3]);
        let rt = self.app.rt_mut();
        let scale = rt.window_scale();
        rt.set_viewport((frame[2], frame[3]), scale);
        rt.set_window_origin((frame[0], frame[1]));
    }
}

impl WindowHost for Window {
    fn app(&mut self) -> &mut dyn HostedApp { &mut *self.app }
    fn shown(&self) -> bool { self.life.shown() }

    fn request_window(&mut self, request: WindowRequest, changes: &mut WindowChanges) {
        self.request(request, changes);
    }

    fn set_origin(&mut self, at: (f32, f32)) { self.move_to(at); }

    fn place_request(&mut self, desktop: &VirtualDesktop, request: &crate::windows::PlaceRequest, t: f64) {
        self.place(desktop, request, t);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn set_on_top(&mut self, on: bool) { self.on_top = on; }

    fn set_resize_anchor(&mut self, anchor: crate::ResizeAnchor) {
        self.resize_anchor = anchor;
        self.app.rt_mut().host.set_resize_anchor(anchor);
    }

    fn set_limits(&mut self, limits: crate::window::spec::WindowSizeLimits) {
        self.limits = limits.as_tuple();
    }

    fn set_aspect_ratio(&mut self, ratio: Option<(f32, f32)>) { self.aspect_ratio = ratio; }

    fn set_keep_awake(&mut self, on: bool) {
        if let Some(h) = &self.handle { h.set_keep_awake_state(on); }
        self.app.rt_mut().set_keep_awake(on);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn set_color_scheme(&mut self, scheme: crate::ColorScheme) {
        self.app.rt_mut().host.set_color_scheme(scheme);
    }

    fn minimize_step(&mut self) {
        self.app.rt_mut().minimize_step(crate::window::MinimizeEvent::Lost);
    }

    fn close(&mut self) { Window::close(self); }
    fn close_requested(&mut self) { Window::close_requested(self); }

    fn take_queued(&mut self) -> Vec<crate::window::WakeEvent> {
        self.handle.as_ref().map(WindowHandle::take_headless).unwrap_or_default()
    }
}
