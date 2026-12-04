//! Dynamic `open_window` and multi-window hosting for non-`--desktop` headless runs.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::app::{SharedCore, WindowRequest};
use crate::desktop::displays::VirtualDesktop;
use crate::runtime::Env;
use crate::tooling::virtual_desktop::{
    HostedApp, WindowChanges, WindowHost, WindowLife, drain_window_requests,
    headless_size_limits, resolved_size,
};
use crate::tooling::{Args, runtime_for_configured};
use crate::window::{Life, Sight, WakeEvent};
use crate::{WindowHandle, WindowSpec};

// This module is itself loaded by `#[path]`, so a child's implicit directory is `headless/`
// rather than `headless/windows/`; name the file so it is found beside this one.
#[path = "windows/target.rs"]
mod target;

use super::HeadlessWake;
use super::app::{HeadlessApp, TypedHeadlessApp};
use super::frame::{step_window_frame, take_window_frame};

/// Bound on cross-window drain passes within one frame.
const PASSES: usize = 8;

/// Clears stale `open_window` specs on entry and on exit (including panics) so tests and
/// sequential headless runs on the same thread never leak specs across runs.
pub(crate) struct OpenedGuard;

impl OpenedGuard {
    pub(crate) fn new() -> Self {
        let _ = crate::windows::take_opened();
        Self
    }
}

impl Drop for OpenedGuard {
    fn drop(&mut self) {
        let _ = crate::windows::take_opened();
    }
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
    pub(super) on_top: bool,
    pub(super) initial_gpu: Option<Arc<crate::render::Gpu>>,
    pub(super) on_ready: Option<crate::app::OnWindow>,
    pub(super) on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
    pub(super) observability: crate::frame::stage::HostObservability,
    pub(super) life: WindowLife,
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
}

/// Everything a headless host has ready when it builds a [`HostedWindow`]: the typed app, its
/// shared and shortcut state, and the window options both constructors resolve before the same
/// finish step.
pub(super) struct HostedWindowParts {
    pub(super) key: String,
    pub(super) app: Box<dyn HeadlessApp>,
    pub(super) handle: Option<WindowHandle>,
    pub(super) shared_core: Arc<SharedCore>,
    pub(super) shortcuts_core: Arc<crate::shortcuts::HubCore>,
    pub(super) shortcuts: crate::shortcuts::Guard,
    pub(super) menus: crate::native_menu::MenuGuard,
    pub(super) chrome: crate::Chrome,
    pub(super) titlebar: Option<crate::Titlebar>,
    pub(super) borderless: bool,
    pub(super) transparent: bool,
    pub(super) fit_height: bool,
    pub(super) color_scheme: crate::ColorScheme,
    pub(super) resize_anchor: crate::ResizeAnchor,
    pub(super) scroll_bars: Option<crate::platform::scroll_bars::ScrollBars>,
    pub(super) key_warnings: bool,
    pub(super) app_options: crate::WindowOptions,
    pub(super) on_top: bool,
    pub(super) initial_gpu: Option<Arc<crate::render::Gpu>>,
    pub(super) on_ready: Option<crate::app::OnWindow>,
    pub(super) on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
    pub(super) observability: crate::frame::stage::HostObservability,
    pub(super) keep_running: bool,
    pub(super) size: (f32, f32),
    pub(super) spec_min: Option<(f32, f32)>,
    pub(super) visible: bool,
    pub(super) scale: f32,
}

fn inherited_headless_args(args: &Args, selected: bool, apply_scene: bool) -> Args {
    let mut inherited = args.clone();
    if !selected {
        inherited.size = None;
    }
    if !apply_scene {
        inherited.scene = None;
        inherited.playground = None;
        inherited.variant = None;
    }
    inherited
}

impl HostedWindow {
    /// The shared tail of every headless window: applies the app's chrome, limits, fit and
    /// visibility, records its [`WindowLife`], and builds the [`HostedWindow`].
    pub(super) fn finish(parts: HostedWindowParts) -> Self {
        let HostedWindowParts {
            key, mut app, handle, shared_core, shortcuts_core, shortcuts, menus, chrome, titlebar,
            borderless, transparent, fit_height, color_scheme, resize_anchor, scroll_bars,
            key_warnings, app_options, on_top, initial_gpu, on_ready, on_frame_encoded,
            observability, keep_running, size, spec_min, visible, scale,
        } = parts;
        {
            let rt = app.rt_mut();
            rt.headless_chrome(chrome, titlebar, borderless);
            rt.transparent = transparent;
            rt.host.set_fit_height(fit_height);
            rt.host.set_color_scheme(color_scheme);
            rt.host.set_resize_anchor(resize_anchor);
            if let Some(bars) = scroll_bars { rt.set_system_scroll_bars(bars); }
        }
        let limits = headless_size_limits(&app_options, spec_min);
        if fit_height {
            let height = crate::window::frame::clamp_size((size.0, app.content_height()), limits.0, limits.1).1;
            app.rt_mut().set_viewport((size.0, height), scale);
        }
        if key_warnings {
            app.rt_mut().commit.enable_key_warnings();
        }
        let has_comp = app.has_compositor();
        app.rt_mut().track_marks = has_comp;
        app.set_live_visible(visible);
        shared_core.set_visible(visible);
        let resize_from = app.rt().window_viewport();
        let life = WindowLife::new(
            if visible { Life::Shown { sight: Sight::Seen } } else { Life::Unopened },
            keep_running,
        );
        Self {
            key,
            app,
            handle,
            shared_core,
            shortcuts_core,
            shortcuts,
            menus,
            transparent,
            resize_anchor,
            app_options,
            on_top,
            initial_gpu,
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
        }
    }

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
    ) -> Self {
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
    ) -> Self {
        let own = app.resolve_args(inherited_headless_args(args, selected, apply_scene));
        let size = resolved_size(own.size, options.physical_size, scale, app.spec.size, selected);
        let transparent = options.transparent;
        let on_top = options.always_on_top;
        app.window_options = options.clone();
        let (chrome, titlebar, fit_height, resize_anchor, color_scheme) = (app.chrome, app.titlebar, app.fit_content_height, app.resize_anchor, app.color_scheme);
        let (open, keep_running) = (app.open, app.keep_running || secondary);
        let initial_gpu = app.gpu.take().map(Arc::new);
        let comp = app.compositor.take();
        let (on_close_request, on_quit_request, on_close, on_quit, on_reopen, on_power, on_open_url, on_open_files) = (
            app.on_close_request, app.on_quit_request, app.on_close, app.on_quit, app.on_reopen, app.on_power, app.on_open_url, app.on_open_files,
        );
        let on_ready = app.on_ready.take().filter(|_| args.realtime);
        let on_frame_encoded = app.on_frame_encoded.take();
        let observability = crate::frame::stage::HostObservability::new(app.observability.take(), Some(&key));
        let settle_ready = app.settle_ready.take();
        let (playground, attach_playground) = (app.playground.take(), app.attach_playground);
        let shared_defaults = crate::runtime::SharedWindowDefaults::from_app(&app);
        let shared_state = app.shared_state.take();
        crate::credentials::note_headless_runtime();
        let (spec, mut rt, shared, shortcuts, menus) = {
            let _startup = observability.scope_stages(None);
            let (spec, state, shared, mut runtime) = app.into_parts(own.scene.as_deref());
            runtime.respect_user_font_smoothing = false;
            if let Some(mode) = own.font_smoothing.or(args.font_smoothing) { runtime.font_smoothing = mode; }
            shared.core.connect(wake.waker());
            let shortcuts = crate::shortcuts::Guard::attach(&shared, wake.waker(), true, false);
            let menus = crate::native_menu::MenuGuard::attach(&shared, true);
            let rt = runtime_for_configured(&spec, state, size, Env::new(dark, scale), wake.waker(), Some(runtime));
            (spec, rt, shared, shortcuts, menus)
        };
        rt.core_mut().set_window_key(Some(&key));
        if let Some(attach) = attach_playground {
            attach(&mut rt, playground, &spec, own.playground.clone(), own.variant.clone(), false);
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
        let typed: Box<dyn HeadlessApp> = Box::new(TypedHeadlessApp {
            rt, shared, shared_waker: wake.waker(), shared_defaults: Some(shared_defaults), comp, on_close_request, on_quit_request, on_close, on_quit,
            on_reopen, on_power, on_open_url, on_open_files, settle_ready,
        });
        let borderless = options.borderless;
        let visible = options.visible && open;
        let scroll_bars = own.scroll_bars.or(args.scroll_bars);
        let key_warnings = args.tree.is_some();
        HostedWindow::finish(HostedWindowParts {
            key,
            app: typed,
            handle,
            shared_core,
            shortcuts_core,
            shortcuts,
            menus,
            chrome,
            titlebar,
            borderless,
            transparent,
            fit_height,
            color_scheme,
            resize_anchor,
            scroll_bars,
            key_warnings,
            app_options: options,
            on_top,
            initial_gpu,
            on_ready,
            on_frame_encoded,
            observability,
            keep_running,
            size,
            spec_min: min_size,
            visible,
            scale,
        })
    }

    pub(super) fn start_on_desktop(&mut self, desktop: &VirtualDesktop) {
        let opened = desktop.open_at(self.app_options.position, self.size);
        self.app.rt_mut().set_window_origin((opened[0], opened[1]));
    }

    pub(super) fn visible(&self) -> bool { self.life.shown() }
    pub(super) fn finished(&self) -> bool { self.life.finished() }
    pub(super) fn can_key(&self) -> bool { self.life.shown() && !self.app_options.click_through }

    pub(super) fn close_requested(&mut self) {
        self.life.close_requested(&mut *self.app, &self.shared_core);
    }

    pub(super) fn close(&mut self) {
        self.life.close(&mut *self.app, &self.shared_core);
    }

    fn request(&mut self, request: WindowRequest, changes: &mut WindowChanges) {
        self.life.request(request, &mut *self.app, &self.shared_core, changes, false);
    }

    fn apply_place(&mut self, desktop: &VirtualDesktop, request: &crate::windows::PlaceRequest, t: f64) {
        let (display, frame) = desktop.place(request, self.size);
        self.app.rt_mut().set_window_origin((frame[0], frame[1]));
        let record = json!({ "t": t, "display": display, "frame": frame });
        println!("rune-placed {record}");
        self.placed = Some(record);
    }

    pub(super) fn drain_requests(&mut self, desktop: &VirtualDesktop, t: f64, is_capture: bool) -> WindowChanges {
        self.shortcuts.drain();
        let requests = self.shared_core.take_window();
        self.menus.drain();
        let _receiving = self.shortcuts.receiving();
        self.app.drain_updates(&mut self.menus);
        drain_window_requests(self, requests, desktop, t, is_capture)
    }

    pub(super) fn pending(&self) -> bool {
        self.shared_core.asks_window()
            || self.app.has_updates()
            || self.app.has_pending_shared_windows()
            || self.app.rt().shell_request.is_some()
            || self.handle.as_ref().is_some_and(WindowHandle::headless_pending)
    }

    pub(super) fn step_background(&mut self, dt: f64, real_t: f64, scale: f32, desktop: &VirtualDesktop) {
        if self.finished() { return; }
        take_window_frame(self.app.rt_mut(), &mut self.frame_anim, real_t, &mut self.limits);
        if !self.idle {
            step_window_frame(self.app.rt_mut(), &mut self.frame_anim, real_t, scale);
        }
        {
            let rt = self.app.rt_mut();
            rt.host.window_resting = self.frame_anim.is_none() && rt.host.window_frame.is_none();
        }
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
        if self.app.rt_mut().take_user_close_request() {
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

impl WindowHost for HostedWindow {
    fn app(&mut self) -> &mut dyn HostedApp { &mut *self.app }
    fn shown(&self) -> bool { self.life.shown() }

    fn request_window(&mut self, request: WindowRequest, changes: &mut WindowChanges) {
        self.request(request, changes);
    }

    fn set_origin(&mut self, at: (f32, f32)) {
        self.app.rt_mut().set_window_origin(at);
    }

    fn place_request(&mut self, desktop: &VirtualDesktop, request: &crate::windows::PlaceRequest, t: f64) {
        self.apply_place(desktop, request, t);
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

    fn close(&mut self) { HostedWindow::close(self); }
    fn close_requested(&mut self) { HostedWindow::close_requested(self); }

    fn take_queued(&mut self) -> Vec<WakeEvent> {
        self.handle.as_ref().map(WindowHandle::take_headless).unwrap_or_default()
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
    ) -> Self {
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
        z.sort_by_key(|&i| windows[i].on_top);
        let active = capture
            .filter(|&i| windows[i].can_key())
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
            wake,
        };
        // Drain any windows opened during initial state creation (`init`, `--scene`, `setup`).
        pool.drain_opened(args, desktop, None, true);
        // When `--window KEY` matched a window opened during startup, ensure it starts active.
        if let Some(cap) = pool.capture && pool.windows[cap].can_key() {
            pool.bring_to_front(cap);
            pool.active = Some(cap);
        }
        pool
    }

    pub(super) fn take_initial_gpu(&mut self) -> Option<Arc<crate::render::Gpu>> {
        if let Some(cap) = self.capture
            && let Some(gpu) = self.windows[cap].initial_gpu.take()
        {
            return Some(gpu);
        }
        self.windows.iter_mut().find_map(|w| w.initial_gpu.take())
    }

    pub(super) fn bring_to_front(&mut self, i: usize) {
        self.z.retain(|&j| j != i);
        self.z.push(i);
        let windows = &self.windows;
        self.z.sort_by_key(|&j| windows[j].on_top);
    }

    pub(super) fn focus(&mut self, next: Option<usize>) {
        if self.active == next { return; }
        let had_multiple = self.windows.len() > 1 || self.active.is_some();
        if let Some(old) = self.active {
            if self.pointer_captured == Some(old) { self.pointer_captured = None; }
            if had_multiple {
                self.windows[old].app.window_focus(false);
            }
        }
        if let Some(new) = next && had_multiple {
            self.windows[new].app.window_focus(true);
        }
        self.active = next;
    }

    fn topmost_visible(&self) -> Option<usize> {
        self.z.iter().rev().copied().find(|&i| self.windows[i].can_key())
    }

    pub(super) fn settle_active(&mut self) {
        if self.pointer_captured.is_some_and(|i| !self.windows[i].visible()) {
            self.pointer_captured = None;
        }
        if self.active.is_some_and(|i| self.windows[i].can_key()) {
            return;
        }
        let next = self.topmost_visible();
        if next != self.active {
            self.focus(next);
        }
    }

    /// Drains any windows queued by `rune::open_window`. Returns true when at least one new
    /// window was hosted.
    fn has_pending_opens(&self) -> bool {
        crate::windows::has_opened()
            || self.windows.iter().any(|w| !w.finished() && w.app.has_pending_shared_windows())
    }

    pub(super) fn drain_opened(
        &mut self,
        args: &Args,
        desktop: &VirtualDesktop,
        current_frame: Option<usize>,
        startup: bool,
    ) -> bool {
        let mut added = false;
        while self.has_pending_opens() {
            let mut raw = crate::windows::take_opened();
            for w in &mut self.windows {
                if !w.finished() && w.app.has_pending_shared_windows() {
                    raw.extend(w.app.take_pending_shared_windows());
                }
            }
            let specs = crate::windows::flatten(raw);
            if specs.is_empty() { break; }
            for spec in specs {
                if spec.key().is_empty() {
                    eprintln!("rune: empty window key");
                    continue;
                }
                if self.windows.iter().any(|w| !w.finished() && w.key == spec.key()) {
                    eprintln!("rune: a window keyed {:?} is already open", spec.key());
                    continue;
                }
                let is_target = self.target_key.as_deref() == Some(spec.key());
                let mut win = spec.into_headless(args, is_target, false, self.scale, self.dark, self.wake.clone());
                win.start_on_desktop(desktop);
                win.opened_on_frame = current_frame;
                let idx = self.windows.len();
                let visible = win.visible();
                let can_key = win.can_key();
                self.windows.push(win);
                self.z.push(idx);
                let windows = &self.windows;
                self.z.sort_by_key(|&j| windows[j].on_top);
                if is_target {
                    self.capture = Some(idx);
                }
                if visible {
                    self.bring_to_front(idx);
                    if !startup && can_key {
                        self.focus(Some(idx));
                    } else if startup && is_target && can_key {
                        self.active = Some(idx);
                    }
                }
                if current_frame.is_some() {
                    self.windows[idx].app.frame(0.0);
                    self.windows[idx].app.open_popup_headless();
                }
                added = true;
            }
        }
        added
    }

    pub(super) fn drain_all(
        &mut self,
        args: &Args,
        desktop: &VirtualDesktop,
        t: f64,
        current_frame: Option<usize>,
    ) -> Option<crate::windows::PlaceRequest> {
        let mut capture_place = None;
        for _ in 0..PASSES {
            self.drain_opened(args, desktop, current_frame, false);
            let mut i = 0;
            while i < self.windows.len() {
                let is_capture = self.capture == Some(i);
                let changes = self.windows[i].drain_requests(desktop, t, is_capture);
                if is_capture && let Some(p) = changes.place {
                    capture_place = Some(p);
                }
                if changes.front && self.windows[i].visible() {
                    self.bring_to_front(i);
                }
                if changes.keys && self.windows[i].can_key() {
                    self.focus(Some(i));
                }
                i += 1;
            }
            self.settle_active();
            if !self.has_pending_opens() && !self.windows.iter().any(HostedWindow::pending) {
                break;
            }
        }
        capture_place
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
) -> Result<bool, String> {
    if pool.any_has_key(key) {
        return Ok(false);
    }
    let deadline = crate::tooling::script::wait_until(crate::time::now(), wait_s)?;
    loop {
        pool.drain_all(args, desktop, real_t, Some(k));
        for w in &mut pool.windows {
            if !w.finished() {
                w.app.frame(0.0);
                w.app.open_popup_headless();
            }
        }
        pool.drain_opened(args, desktop, Some(k), false);
        if pool.any_has_key(key) {
            return Ok(true);
        }
        let remaining = deadline.saturating_duration_since(crate::time::now());
        if remaining.is_zero() {
            return Err(format!("no element with key {key:?} after {wait_s} s"));
        }
        wake.wait_timeout(remaining.min(super::AWAIT_KEY_POLL_STEP));
    }
}

