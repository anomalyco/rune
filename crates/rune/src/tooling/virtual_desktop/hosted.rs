//! Hosting shared by the headless single-window driver and the `--desktop` virtual desktop:
//! the non-generic [`HostedApp`] boundary, a window's [`WindowLife`], one drain of the
//! requests a window made, and the offscreen draw and capture steps both frame hosts run.

use std::sync::Arc;

use crate::app::{SharedCore, WindowRequest, WindowRequests};
use crate::desktop::displays::VirtualDesktop;
use crate::el::Shell;
use crate::frame::compositor::CompositorArgs;
use crate::render::{Gpu, Renderer};
use crate::runtime::{AppDriver, RuntimeCore};
use crate::window::spec::WindowSizeLimits;
use crate::window::{Life, WakeEvent};
use crate::{AnyWindowSpec, CloseResponse, QuitResponse};

/// Everything a non-generic window host needs of its typed app state `S`: the runtime, the
/// driver bridge, the lifecycle hooks and the host-visible state.
///
/// `HeadlessApp` and `DesktopApp` are both this trait (each module re-exports it under its old
/// name), so a `Box<dyn HeadlessApp>` and a `Box<dyn DesktopApp>` are the same trait object and
/// one set of forwarders, lifecycle rules and request drains serves both.
pub(crate) trait HostedApp {
    /// Lends the typed `RuntimeCore` and `AppDriver` to `f` for one call.
    fn bridge(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver));
    fn rt(&self) -> &RuntimeCore;
    fn rt_mut(&mut self) -> &mut RuntimeCore;

    /// Runs the app's queued typed updates, draining menu callbacks after each, and returns the
    /// window requests they (or a peer) raised.
    fn drain_updates(&mut self, menus: &mut crate::native_menu::MenuGuard) -> WindowRequests {
        let _ = menus;
        WindowRequests::default()
    }
    fn has_updates(&self) -> bool { false }
    fn is_shared_stale(&self) -> bool { false }
    fn has_pending_shared_windows(&self) -> bool { false }
    fn take_pending_shared_windows(&mut self) -> Vec<AnyWindowSpec> { Vec::new() }

    fn has_compositor(&self) -> bool { false }
    fn compositor_features(&self) -> wgpu::Features { wgpu::Features::empty() }
    fn render_compositor(&mut self, _args: CompositorArgs<'_>) -> bool { false }
    fn compositor_summary(&mut self, _device: &wgpu::Device) -> Option<String> { None }

    /// What `App::on_close_request` decided for a user's close, before any `App::on_close`.
    fn close_response(&mut self) -> CloseResponse { CloseResponse::Close }
    fn run_on_close(&mut self) {}
    fn run_on_quit_request(&mut self, _reason: crate::QuitReason) -> Option<QuitResponse> { None }
    fn run_on_quit(&mut self, _reason: crate::QuitReason) {}
    fn run_on_reopen(&mut self, _has_visible_windows: bool) -> bool { false }
    fn run_on_power(&mut self, _event: crate::PowerEvent) {}
    fn run_open_url(&mut self, _url: &str) {}
    fn run_open_files(&mut self, _paths: &[std::path::PathBuf]) {}

    /// Headless `--settle` readiness; a desktop has no settle wait.
    fn settle_ready_timeout(&self) -> Option<std::time::Duration> { None }
    fn is_settle_ready(&mut self) -> bool { true }

    /// Headless motion-gate sampling; only a single-window headless run installs a gate.
    fn new_gate(&mut self, _hz: f64) -> crate::motion_gate::Sampler {
        unreachable!("only a headless single-window run samples the motion gate")
    }
    fn gate_before(&mut self, _gate: &mut crate::motion_gate::Sampler) {}
    fn gate_frame(&mut self, _gate: &mut crate::motion_gate::Sampler, _awake: bool) {}

    #[cfg(test)]
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        unreachable!("only the window host downcasts its typed app")
    }
}

/// The calls a non-generic host makes into its typed app, written once for either host.
///
/// They live on the trait object instead of default trait methods so neither host pays a vtable
/// slot per method per state type, and each one reaches the typed runtime through the single
/// [`HostedApp::bridge`]. `window::DriverBridge` carries the same driver helper for the native
/// window and overlay hosts, but its module is native-only while these hosts also build for wasm,
/// so the shared trait object keeps its own one-copy driver.
#[allow(dead_code)]
impl dyn HostedApp + '_ {
    fn driver<R>(&mut self, f: impl FnOnce(&mut RuntimeCore, &mut dyn AppDriver) -> R) -> R {
        let mut f = Some(f);
        let mut out = None;
        self.bridge(&mut |core, app| {
            out = Some(f.take().unwrap()(core, app));
        });
        out.unwrap()
    }

    pub(crate) fn content_height(&mut self) -> f32 {
        self.driver(|rt, app| rt.content_height(app))
    }

    pub(crate) fn frame(&mut self, dt: f64) -> bool {
        self.driver(|rt, app| rt.frame(app, dt))
    }

    pub(crate) fn settle_layout_passes(&mut self, max_passes: usize) -> (usize, Option<bool>) {
        self.driver(|rt, app| rt.settle_layout_passes(app, max_passes))
    }

    pub(crate) fn open_popup_headless(&mut self) {
        self.driver(|rt, app| rt.open_popup_headless(app));
    }

    pub(crate) fn resolve_popup(&mut self, picked: Option<&str>) -> Result<(), crate::PopupMenuError> {
        self.driver(|rt, app| rt.resolve_popup(app, picked))
    }

    pub(crate) fn script_input(&mut self, kind: &crate::tooling::Kind, at: (f32, f32)) {
        self.driver(|rt, app| { crate::tooling::script_input(rt, app, kind, at); });
    }

    pub(crate) fn set_live_visible(&mut self, visible: bool) {
        self.driver(|rt, app| rt.set_live_visible(app, visible));
    }

    pub(crate) fn window_focus(&mut self, focused: bool) {
        self.driver(|rt, app| { rt.window_focus(app, focused); });
    }

    pub(crate) fn cancel_popups(&mut self) {
        self.driver(|rt, app| rt.cancel_popups(app));
    }

    pub(crate) fn cancel_file_dialogs(&mut self) {
        self.driver(|rt, app| rt.cancel_file_dialogs(app));
    }

    /// Asks `App::on_close_request`, then `App::on_close` when it allowed the close.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn run_close_request(&mut self) -> CloseResponse {
        let decision = self.close_response();
        if decision == CloseResponse::Close { self.run_on_close(); }
        decision
    }

    /// Asks `App::on_quit_request`, then `App::on_quit` when it allowed the quit.
    pub(crate) fn run_quit_request(&mut self, reason: crate::QuitReason) -> QuitResponse {
        let decision = self.run_on_quit_request(reason).unwrap_or(QuitResponse::Quit);
        if decision == QuitResponse::Quit { self.run_on_quit(reason); }
        decision
    }

    /// Runs `App::on_reopen` as a reopen with no visible window check, as a single-window run
    /// has no pool to ask.
    pub(crate) fn run_reopen(&mut self) { self.run_on_reopen(true); }
    pub(crate) fn run_power(&mut self, event: crate::PowerEvent) { self.run_on_power(event); }
}

/// What a window asked of its host while it drained its requests.
#[derive(Default)]
pub(crate) struct WindowChanges {
    /// Shown or ordered in front: it goes to the top.
    pub(crate) front: bool,
    /// It takes the keyboard.
    pub(crate) keys: bool,
    /// A place request a capture window leaves for the run to apply after drawing.
    pub(crate) place: Option<crate::windows::PlaceRequest>,
}

/// A hosted window's life (`window::Life`) and whether closing keeps it for reopening.
///
/// The native host, the virtual desktop and a plain headless run share the rules: a close asks
/// `App::on_close_request`, runs `App::on_close` once when allowed, hides the window, and
/// finishes it unless `keep_running` keeps it hidden for a later reopen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WindowLife {
    life: Life,
    keep_running: bool,
}

impl WindowLife {
    pub(crate) fn new(life: Life, keep_running: bool) -> Self { Self { life, keep_running } }

    pub(crate) fn shown(self) -> bool { self.life.shown() }
    pub(crate) fn finished(self) -> bool { self.life.finished() }
    pub(crate) fn hidden_at(self) -> Option<u64> { self.life.hidden_at() }

    fn publish(&self, app: &mut dyn HostedApp, shared: &Arc<SharedCore>) {
        let visible = self.life.shown();
        app.set_live_visible(visible);
        shared.set_visible(visible);
    }

    /// Shows the window unless it finished, landing any reveal motion when `settle_reveal` is set.
    pub(crate) fn show(&mut self, app: &mut dyn HostedApp, shared: &Arc<SharedCore>, settle_reveal: bool) {
        if self.life.shown() || !self.life.show() { return; }
        if settle_reveal { app.rt_mut().settle_reveal(); }
        self.publish(app, shared);
    }

    /// Hides the window, letting go of keys, pop-ups, file dialogs and the pointer.
    pub(crate) fn hide(&mut self, app: &mut dyn HostedApp, shared: &Arc<SharedCore>) {
        if !self.life.shown() { return; }
        self.life.hide(crate::platform::reopen::stamp);
        app.rt_mut().keys_lost();
        app.cancel_popups();
        app.cancel_file_dialogs();
        app.rt_mut().cancel_pointer();
        self.publish(app, shared);
    }

    /// Applies an `AppHandle`/`Tx` window request. A launcher takes keys when shown and keeps
    /// its frame current while hidden, so it skips the reveal settle.
    pub(crate) fn request(
        &mut self,
        request: WindowRequest,
        app: &mut dyn HostedApp,
        shared: &Arc<SharedCore>,
        changes: &mut WindowChanges,
        launcher: bool,
    ) {
        match request {
            WindowRequest::Open(_) | WindowRequest::Show if self.life.finished() => {}
            WindowRequest::Open(_) => {
                self.show(app, shared, !launcher);
                changes.front = true;
                changes.keys = true;
            }
            WindowRequest::Show => {
                self.show(app, shared, !launcher);
                changes.front = true;
                changes.keys |= launcher;
            }
            WindowRequest::Hide => self.hide(app, shared),
            WindowRequest::Close => self.close(app, shared),
        }
    }

    /// As the native host handles a user-initiated close: asks before closing.
    pub(crate) fn close_requested(&mut self, app: &mut dyn HostedApp, shared: &Arc<SharedCore>) {
        if !self.life.closes(self.keep_running, true) { return; }
        if app.close_response() == CloseResponse::Close { self.finish(app, shared, true); }
    }

    /// As the host closes a window without asking (`Tx::close_window`): runs the close hook.
    pub(crate) fn close(&mut self, app: &mut dyn HostedApp, shared: &Arc<SharedCore>) {
        if !self.life.closes(self.keep_running, true) { return; }
        self.finish(app, shared, true);
    }

    /// Runs `App::on_close` when `run_hook`, hides the window, and finishes it unless it keeps
    /// running.
    fn finish(&mut self, app: &mut dyn HostedApp, shared: &Arc<SharedCore>, run_hook: bool) {
        if run_hook { app.run_on_close(); }
        self.hide(&mut *app, shared);
        if !self.keep_running {
            app.cancel_popups();
            app.cancel_file_dialogs();
            self.life.finish();
        }
    }
}

/// Bound on cross-window drain passes within one frame.
const DRAIN_PASSES: usize = 8;

/// The window-level half of one hosted window that [`drain_window_requests`] drives.
pub(crate) trait WindowHost {
    fn app(&mut self) -> &mut dyn HostedApp;
    fn shown(&self) -> bool;
    fn request_window(&mut self, request: WindowRequest, changes: &mut WindowChanges);
    fn set_origin(&mut self, at: (f32, f32));
    fn place_request(&mut self, desktop: &VirtualDesktop, request: &crate::windows::PlaceRequest, t: f64);
    #[cfg(not(target_arch = "wasm32"))]
    fn set_on_top(&mut self, on: bool);
    fn set_resize_anchor(&mut self, anchor: crate::ResizeAnchor);
    fn set_limits(&mut self, limits: WindowSizeLimits);
    fn set_aspect_ratio(&mut self, _ratio: Option<(f32, f32)>) {}
    fn set_keep_awake(&mut self, _on: bool) {}
    #[cfg(not(target_arch = "wasm32"))]
    fn set_color_scheme(&mut self, _scheme: crate::ColorScheme) {}
    /// A headless desktop has no Dock to minimize into; only it steps its minimize machine.
    fn minimize_step(&mut self) {}
    fn close(&mut self);
    fn close_requested(&mut self);
    fn take_queued(&mut self) -> Vec<WakeEvent>;
}

/// Applies everything the app asked of one window since the last drain: the positions, place
/// and window requests it queued, the events its handle delivered, and the shell requests its
/// own handlers raised. `capture` leaves place requests for the run to apply after drawing.
pub(crate) fn drain_window_requests(
    host: &mut impl WindowHost,
    requests: WindowRequests,
    desktop: &VirtualDesktop,
    t: f64,
    capture: bool,
) -> WindowChanges {
    let mut changes = WindowChanges::default();
    if let Some(p) = requests.position { host.set_origin(desktop.to_points(p)); }
    if let Some((x, y)) = requests.logical_position { host.set_origin((x as f32, y as f32)); }
    if let Some(request) = requests.window { host.request_window(request, &mut changes); }
    if requests.activation == Some(crate::app::Activation::Focus) && host.shown() {
        changes.front = true;
        changes.keys = true;
    }
    if let Some(place) = requests.place {
        if capture {
            changes.place = Some(place);
        } else {
            host.place_request(desktop, &place, t);
        }
    }
    for event in host.take_queued() {
        match event {
            WakeEvent::Window(_, request) => host.request_window(request, &mut changes),
            WakeEvent::Place(_, place) => {
                if capture {
                    changes.place = Some(*place);
                } else {
                    host.place_request(desktop, &place, t);
                }
            }
            WakeEvent::Position(_, p) => host.set_origin(desktop.to_points(p)),
            WakeEvent::LogicalPosition(_, (x, y)) => host.set_origin((x as f32, y as f32)),
            WakeEvent::Focus(_) if host.shown() => {
                changes.front = true;
                changes.keys = true;
            }
            #[cfg(not(target_arch = "wasm32"))]
            WakeEvent::Level(_, on) => host.set_on_top(on),
            #[cfg(not(target_arch = "wasm32"))]
            WakeEvent::ColorScheme(_, scheme) => host.set_color_scheme(scheme),
            WakeEvent::ResizeAnchor(_, anchor) => host.set_resize_anchor(anchor),
            WakeEvent::SizeLimits(_, limits) => host.set_limits(limits),
            WakeEvent::AspectRatio(_, ratio) => host.set_aspect_ratio(ratio),
            WakeEvent::KeepAwake(_, on) => host.set_keep_awake(on),
            WakeEvent::Frame(_, mut request) => {
                let rt = host.app().rt_mut();
                request.spring = (request.animate && !rt.reduced_motion).then_some(crate::tok::motion::DEFAULT);
                rt.host.window_frame = Some(rt.host.window_frame.unwrap_or_default().merge(request));
            }
            _ => {}
        }
    }
    if capture {
        match host.app().rt_mut().shell_request.take() {
            Some(Shell::Close) => host.close(),
            Some(Shell::Quit | Shell::Relaunch) | None => {}
        }
        return changes;
    }
    for _ in 0..DRAIN_PASSES {
        host.minimize_step();
        let user_close = host.app().rt_mut().take_user_close_request();
        match host.app().rt_mut().shell_request.take() {
            Some(Shell::Close) => host.close(),
            Some(Shell::Quit | Shell::Relaunch) => {}
            None if user_close => host.close_requested(),
            None => {}
        }
        if host.shown() {
            host.app().open_popup_headless();
        } else {
            host.app().cancel_popups();
            host.app().rt_mut().refuse_file_dialog("cannot open a file dialog while the window is hidden");
        }
        if host.app().rt().shell_request.is_none() && !host.app().rt().has_user_close_request() { break; }
    }
    changes
}

/// Draws one hosted frame: the app's compositor when it has one, else its retained tree.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_frame_ui(
    app: &mut dyn HostedApp,
    renderer: &mut Renderer,
    gpu: &Gpu,
    encoder: &mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    format: wgpu::TextureFormat,
    size: (u32, u32),
    dt: f64,
    update_ms: f64,
) -> bool {
    if app.has_compositor() {
        app.render_compositor(CompositorArgs {
            device: &gpu.device,
            queue: &gpu.queue,
            encoder,
            target: view,
            format,
            size,
            dt,
            update_ms,
            ui: renderer,
        })
    } else {
        let rt = app.rt_mut();
        let clear = rt.clear_color();
        crate::frame::host_step::draw_ui(renderer, gpu, encoder, view, rt, size, clear);
        false
    }
}

/// Encodes any `El::capture` requests this frame, answering them through the app; `None` when
/// none were made.
pub(crate) fn answer_captures(
    app: &mut dyn HostedApp,
    device: &wgpu::Device,
    encoder: &mut wgpu::CommandEncoder,
    texture: &wgpu::Texture,
    format: wgpu::TextureFormat,
    size: (u32, u32),
    scale: f32,
) -> Option<crate::frame::capture::GpuCaptureBatch> {
    let captures = app.rt_mut().take_frame_captures();
    if captures.is_empty() { return None; }
    crate::frame::capture::encode_gpu_captures(
        device,
        encoder,
        texture,
        true,
        format,
        size,
        scale,
        captures,
        &mut |id, res| app.rt_mut().answer_frame_capture(id, res),
    )
}

/// A hosted window's logical size: the selected window's own size, else its physical size at
/// `scale`, else the spec's size. Shared by every headless host that builds a window from a
/// spec so a secondary window opens the same size whichever host runs it.
pub(crate) fn resolved_size(
    own: Option<(f32, f32)>,
    physical: Option<(u32, u32)>,
    scale: f32,
    spec: (f32, f32),
    selected: bool,
) -> (f32, f32) {
    let own = if selected { own } else { None };
    own.or_else(|| physical.map(|(w, h)| (w as f32 / scale, h as f32 / scale))).unwrap_or(spec)
}

/// A hosted window's minimum and maximum content sizes: its options' minimum, else the spec's,
/// else none (headless hosts do not apply the native default minimum), clamped to `max` the way
/// `WindowOptions::size_limits` and `WindowSizeLimits::new` clamp them.
pub(crate) fn headless_size_limits(
    options: &crate::WindowOptions,
    spec_min: Option<(f32, f32)>,
) -> ((f32, f32), Option<(f32, f32)>) {
    WindowSizeLimits::new(options.min_size.or(spec_min), options.max_size).as_tuple()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{SharedCore, WindowRequest};
    use crate::runtime::{AppDriver, Cx, Runtime, RuntimeCore};
    use crate::window::Life;
    use crate::{CloseResponse, Env, QuitResponse, el};

    fn runtime() -> Runtime<()> {
        Runtime::new((), |_: &(), _: &mut Cx<()>| el(), (100.0, 100.0), Env::default())
    }

    /// A hosted app over a real runtime, counting the lifecycle hooks the tests observe.
    struct FakeHost {
        rt: Runtime<()>,
        closes: usize,
        reply: CloseResponse,
        quit: Option<QuitResponse>,
    }

    impl FakeHost {
        fn new(reply: CloseResponse) -> Self {
            Self { rt: runtime(), closes: 0, reply, quit: None }
        }
    }

    impl HostedApp for FakeHost {
        fn bridge(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
            let (core, mut app) = self.rt.split_mut();
            f(core, &mut app);
        }
        fn rt(&self) -> &RuntimeCore { self.rt.core() }
        fn rt_mut(&mut self) -> &mut RuntimeCore { self.rt.core_mut() }
        fn close_response(&mut self) -> CloseResponse { self.reply }
        fn run_on_close(&mut self) { self.closes += 1; }
        fn run_on_quit_request(&mut self, _reason: crate::QuitReason) -> Option<QuitResponse> { self.quit }
    }

    #[test]
    fn show_and_hide_publish_visibility_and_reveal_once() {
        let mut app = FakeHost::new(CloseResponse::Close);
        let shared: Arc<SharedCore> = Arc::default();
        let mut life = WindowLife::new(Life::Unopened, false);
        assert!(!life.shown());

        life.show(&mut app, &shared, true);
        assert!(life.shown());
        assert!(shared.is_visible());
        life.show(&mut app, &shared, true);
        assert!(life.shown());

        life.hide(&mut app, &shared);
        assert!(!life.shown());
        assert!(!shared.is_visible());
        assert!(life.hidden_at().is_some());
        life.hide(&mut app, &shared);
        assert!(!life.shown());
    }

    #[test]
    fn close_requested_runs_the_hook_once_and_finishes_without_keep_running() {
        let mut app = FakeHost::new(CloseResponse::Close);
        let shared: Arc<SharedCore> = Arc::default();
        let mut life = WindowLife::new(Life::Shown { sight: crate::window::Sight::Seen }, false);

        life.close_requested(&mut app, &shared);
        assert_eq!(app.closes, 1);
        assert!(life.finished());
        assert!(!shared.is_visible());

        // A further request changes nothing.
        life.close_requested(&mut app, &shared);
        assert_eq!(app.closes, 1);
        assert!(life.finished());
    }

    #[test]
    fn deferred_close_stays_shown_and_keep_running_hides_instead_of_finishing() {
        let shared: Arc<SharedCore> = Arc::default();

        let mut deferred = FakeHost::new(CloseResponse::Defer);
        let mut life = WindowLife::new(Life::Shown { sight: crate::window::Sight::Seen }, false);
        life.close_requested(&mut deferred, &shared);
        assert_eq!(deferred.closes, 0);
        assert!(life.shown());

        let mut kept = FakeHost::new(CloseResponse::Close);
        let mut life = WindowLife::new(Life::Shown { sight: crate::window::Sight::Seen }, true);
        life.close(&mut kept, &shared);
        assert_eq!(kept.closes, 1);
        assert!(!life.shown());
        assert!(!life.finished(), "keep_running hides for a later reopen");
    }

    #[test]
    fn requests_show_hide_and_close_like_the_native_host() {
        let mut app = FakeHost::new(CloseResponse::Close);
        let shared: Arc<SharedCore> = Arc::default();
        let mut life = WindowLife::new(Life::Unopened, false);
        let mut changes = WindowChanges::default();

        life.request(WindowRequest::Open(None), &mut app, &shared, &mut changes, false);
        assert!(life.shown());
        assert!(changes.front && changes.keys);

        let mut changes = WindowChanges::default();
        life.request(WindowRequest::Hide, &mut app, &shared, &mut changes, false);
        assert!(!life.shown());
        assert!(!changes.front && !changes.keys);

        let mut changes = WindowChanges::default();
        life.request(WindowRequest::Close, &mut app, &shared, &mut changes, false);
        assert!(life.finished());
        assert_eq!(app.closes, 1);

        let mut changes = WindowChanges::default();
        life.request(WindowRequest::Show, &mut app, &shared, &mut changes, false);
        assert!(life.finished(), "a finished window never shows again");
        assert!(!changes.front);
    }

    #[test]
    fn a_launcher_show_takes_keys_and_skips_the_reveal_settle() {
        let mut app = FakeHost::new(CloseResponse::Close);
        let shared: Arc<SharedCore> = Arc::default();
        let mut life = WindowLife::new(Life::Hidden { at: 0 }, true);
        let mut changes = WindowChanges::default();
        life.request(WindowRequest::Show, &mut app, &shared, &mut changes, true);
        assert!(life.shown());
        assert!(changes.front && changes.keys);
    }

    #[test]
    fn resolved_size_prefers_the_selected_arguments_then_physical_then_spec() {
        assert_eq!(resolved_size(Some((300.0, 200.0)), None, 2.0, (100.0, 80.0), true), (300.0, 200.0));
        assert_eq!(resolved_size(Some((300.0, 200.0)), None, 2.0, (100.0, 80.0), false), (100.0, 80.0));
        assert_eq!(resolved_size(None, Some((600, 400)), 2.0, (100.0, 80.0), true), (300.0, 200.0));
        assert_eq!(resolved_size(None, None, 2.0, (100.0, 80.0), true), (100.0, 80.0));
    }

    #[test]
    fn size_limits_prefer_options_then_spec_then_none() {
        let mut options = crate::WindowOptions::default();
        assert_eq!(headless_size_limits(&options, None).0, (0.0, 0.0));
        assert_eq!(headless_size_limits(&options, Some((120.0, 90.0))).0, (120.0, 90.0));
        options.min_size = Some((200.0, 150.0));
        options.max_size = Some((800.0, 600.0));
        assert_eq!(headless_size_limits(&options, Some((120.0, 90.0))), ((200.0, 150.0), Some((800.0, 600.0))));
        options.min_size = Some((900.0, 700.0));
        assert_eq!(
            headless_size_limits(&options, None),
            ((800.0, 600.0), Some((800.0, 600.0))),
            "min clamps to max like WindowOptions::size_limits",
        );
    }
}
