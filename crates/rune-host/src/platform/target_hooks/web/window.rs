//! Type-erased in-canvas `WindowSpec<S>` runtime entry for single-canvas web hosts.

use std::sync::Arc;

use crate::app::{
    AppSpec, CloseResponse, OnWindow, RuntimeConfig, Shared, SharedCore, WindowRequests,
    runtime_for_configured,
};
use crate::el::Tx;
use crate::runtime::shared_state::SplitRuntime;
use crate::runtime::{AppDriver, RuntimeCore};
use crate::window::WindowHandle;
use crate::windows::{WindowOptions, WindowPlacement, WindowSpec};
use crate::{ColorScheme, Env, ResizeAnchor, Waker};

use super::geom::{
    DEFAULT_MIN_CONTENT, FrameMetrics, center_origin, clamp_content_size, clamp_origin,
    default_cascade_origin, sanitize_scale, window_placement,
};

/// Unstarted type-erased window spec destined for the web in-canvas manager.
#[doc(hidden)] pub struct PendingInCanvasWindow(#[doc(hidden)] pub Box<dyn InCanvasWindow>);

impl PendingInCanvasWindow {
    #[doc(hidden)] pub fn from_spec<S: 'static>(
        spec: WindowSpec<S>,
        handle: Option<WindowHandle>,
        secondary: bool,
    ) -> Self {
        let WindowSpec { mut app, options, key, on_created } = spec;
        app.window_options.copy_runtime_overrides(&options);
        let win = WindowState::new(WindowInit {
            key,
            handle,
            options,
            secondary,
            open: app.open,
            keep_running: app.keep_running,
            open_inactive: app.open_inactive,
            color_scheme: app.color_scheme,
            resize_anchor: app.resize_anchor,
            aspect_ratio: app.aspect_ratio,
            default_size: app.spec.size,
            spec_min_size: app.spec.min_size,
            logical_position: app.placement.logical_position,
            initial_placement: app.placement.initial_placement,
            centered: app.placement.centered,
            rest_after: app.rest_after,
            keep_awake: app.keep_awake,
            inhibit_shortcuts: app.inhibit_shortcuts,
            on_created,
            on_ready: app.on_ready.take(),
        });
        let (on_close_request, on_close, on_rest, on_active_trim) =
            (app.on_close_request, app.on_close, app.on_rest, app.on_active_trim);
        let (app_spec, state, shared, runtime_config) = app.into_parts(None);
        Self(Box::new(TypedInCanvasWindow {
            state: win,
            shared,
            on_close_request,
            on_close,
            on_rest,
            on_active_trim,
            pending: Some(PendingState { spec: app_spec, state, runtime_config }),
            rt: None,
        }))
    }
}

struct PendingState<S: 'static> {
    spec: AppSpec<S>,
    state: Box<S>,
    runtime_config: RuntimeConfig<S>,
}

/// Non-generic runtime interface for one in-canvas window.
#[doc(hidden)] pub trait InCanvasWindow {
    fn key(&self) -> &str;
    fn handle(&self) -> &WindowHandle;
    fn metrics(&self) -> FrameMetrics;
    fn transparent(&self) -> bool;
    fn shadow(&self) -> bool;
    fn always_on_top(&self) -> bool;
    fn set_always_on_top(&mut self, on: bool);
    fn click_through(&self) -> bool;
    fn start_visible(&self) -> bool;
    fn open_inactive(&self) -> bool;
    fn keep_running(&self) -> bool;
    fn visible(&self) -> bool;
    fn set_visible_flag(&mut self, visible: bool);
    fn outer(&self) -> [f32; 4];
    fn set_outer_rect(&mut self, outer: [f32; 4], canvas: (f32, f32), scale: f32);
    fn min_content(&self) -> (f32, f32);
    fn max_content(&self) -> Option<(f32, f32)>;
    fn set_size_limits(&mut self, min: (f32, f32), max: Option<(f32, f32)>);
    fn aspect_ratio(&self) -> Option<(f32, f32)>;
    fn set_aspect_ratio(&mut self, ratio: Option<(f32, f32)>);
    fn resize_anchor(&self) -> ResizeAnchor;
    fn set_resize_anchor(&mut self, anchor: ResizeAnchor);
    fn resolve_initial_frame(&mut self, canvas: (f32, f32), scale: f32, cascade: u32) -> bool;
    fn connect_shared(&mut self, wake: Waker);
    fn ensure_started(
        &mut self,
        canvas: (f32, f32),
        env: Env,
        wake: Waker,
        live_wake: Waker,
        wall_start: crate::time::Instant,
    );
    fn is_started(&self) -> bool;
    fn rt(&self) -> Option<&RuntimeCore>;
    fn rt_mut(&mut self) -> Option<&mut RuntimeCore>;
    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver));
    fn drain_updates(&mut self) -> bool;
    fn take_window_requests(&mut self) -> WindowRequests;
    fn run_on_close_request(&mut self) -> Option<CloseResponse>;
    fn run_on_close(&mut self);
    fn rest(&self) -> crate::window::Rest;
    fn rest_mut(&mut self) -> &mut crate::window::Rest;
    fn rest_after(&self) -> std::time::Duration;
    fn run_on_rest(&mut self) -> bool;
    fn run_on_active_trim(&mut self) -> bool;
    fn mark_presented(&mut self, canvas: (f32, f32), scale: f32) -> Option<(WindowHandle, OnWindow)>;
    fn sync_handle_placement(&self, canvas: (f32, f32), scale: f32);
    fn finish_close(&mut self, reason: Option<String>);
}

struct WindowInit {
    key: String,
    handle: Option<WindowHandle>,
    options: WindowOptions,
    secondary: bool,
    open: bool,
    keep_running: bool,
    open_inactive: bool,
    color_scheme: ColorScheme,
    resize_anchor: ResizeAnchor,
    aspect_ratio: Option<(f32, f32)>,
    default_size: (f32, f32),
    spec_min_size: Option<(f32, f32)>,
    logical_position: Option<(f64, f64)>,
    initial_placement: Option<WindowPlacement>,
    centered: bool,
    rest_after: std::time::Duration,
    keep_awake: bool,
    inhibit_shortcuts: bool,
    on_created: Option<Box<dyn FnOnce(WindowHandle)>>,
    on_ready: Option<OnWindow>,
}

/// Non-generic geometry, placement, and lifecycle metadata shared across all `S` windows.
struct WindowState {
    key: String,
    metrics: FrameMetrics,
    transparent: bool,
    shadow: bool,
    always_on_top: bool,
    initial_click_through: bool,
    start_visible: bool,
    open_inactive: bool,
    keep_running: bool,
    color_scheme: ColorScheme,
    resize_anchor: ResizeAnchor,
    min_content: (f32, f32),
    max_content: Option<(f32, f32)>,
    aspect_ratio: Option<(f32, f32)>,
    default_size: (f32, f32),
    initial_position: Option<(i32, i32)>,
    initial_physical_size: Option<(u32, u32)>,
    logical_position: Option<(f64, f64)>,
    initial_placement: Option<WindowPlacement>,
    centered: bool,
    handle: WindowHandle,
    on_created: Option<Box<dyn FnOnce(WindowHandle)>>,
    on_ready: Option<OnWindow>,
    rest: crate::window::Rest,
    rest_after: std::time::Duration,
    wake: Option<Waker>,
    outer: [f32; 4],
    visible: bool,
    presented: bool,
    positioned: bool,
}

impl WindowState {
    #[inline(never)]
    fn new(init: WindowInit) -> Self {
        let handle = init.handle.unwrap_or_else(|| WindowHandle::new(&init.key));
        handle.seed_keep_awake(init.keep_awake);
        handle.seed_inhibit_shortcuts(init.inhibit_shortcuts);
        let rest_after = init.options.rest_after_override().unwrap_or(init.rest_after);
        let min_content = init
            .options
            .min_size
            .or(init.spec_min_size)
            .unwrap_or(DEFAULT_MIN_CONTENT);
        let metrics = FrameMetrics {
            titled: !init.options.borderless,
            resizable: init.options.resizable && !init.options.borderless,
        };
        Self {
            key: init.key,
            metrics,
            transparent: init.options.transparent,
            shadow: !init.options.borderless || !init.options.transparent,
            always_on_top: init.options.always_on_top,
            initial_click_through: init.options.click_through,
            start_visible: init.open && init.options.visible,
            open_inactive: init.open_inactive,
            keep_running: init.keep_running || init.secondary,
            color_scheme: init.color_scheme,
            resize_anchor: init.resize_anchor,
            min_content,
            max_content: init.options.max_size,
            aspect_ratio: init.aspect_ratio,
            default_size: init.default_size,
            initial_position: init.options.position,
            initial_physical_size: init.options.physical_size,
            logical_position: init.logical_position,
            initial_placement: init.initial_placement,
            centered: init.centered,
            handle,
            on_created: init.on_created,
            on_ready: init.on_ready,
            rest: crate::window::Rest::default(),
            rest_after,
            wake: None,
            outer: [0.0, 0.0, 1.0, 1.0],
            visible: false,
            presented: false,
            positioned: false,
        }
    }

    #[inline(never)]
    fn sync_runtime_geometry(&self, core: Option<&mut RuntimeCore>, scale: f32) {
        let content = self.metrics.content_from_outer(self.outer);
        if let Some(core) = core {
            let _ = core.set_window_origin((content[0], content[1]));
            core.set_viewport((content[2], content[3]), sanitize_scale(scale));
        }
    }

    #[inline(never)]
    fn sync_handle_placement(&self, started: bool, canvas: (f32, f32), scale: f32) {
        if self.visible && started {
            let content = self.metrics.content_from_outer(self.outer);
            let pl = window_placement(self.outer, content, canvas, scale);
            self.handle.set_non_winit_scale(Some(f64::from(sanitize_scale(scale))));
            self.handle.set_non_winit_placement(Some(pl), Some((self.outer[2], self.outer[3])));
        } else {
            self.handle.set_non_winit_scale(None);
            self.handle.set_non_winit_placement(None, None);
        }
    }

    #[inline(never)]
    fn set_visible_flag(&mut self, shared_core: &SharedCore, visible: bool) -> bool {
        self.visible = visible;
        shared_core.set_visible(visible);
        if !visible {
            self.presented = false;
            self.handle.set_ready(false);
            true
        } else {
            false
        }
    }

    #[inline(never)]
    fn set_outer_rect(&mut self, core: Option<&mut RuntimeCore>, outer: [f32; 4], canvas: (f32, f32), scale: f32) {
        self.outer = outer;
        self.positioned = true;
        let started = core.is_some();
        self.sync_runtime_geometry(core, scale);
        self.sync_handle_placement(started, canvas, scale);
    }

    #[inline(never)]
    fn resolve_initial_frame(
        &mut self,
        core: Option<&mut RuntimeCore>,
        canvas: (f32, f32),
        scale: f32,
        cascade: u32,
    ) -> bool {
        if self.positioned {
            return false;
        }
        let s = sanitize_scale(scale);
        let raw_content = if let Some(pl) = &self.initial_placement
            && crate::window::placement::placement_has_size(pl)
        {
            pl.logical_content_size()
        } else if let Some((pw, ph)) = self.initial_physical_size {
            (pw as f32 / s, ph as f32 / s)
        } else {
            self.default_size
        };
        let content_size = clamp_content_size(raw_content, self.min_content, self.max_content, self.aspect_ratio);
        let outer_size = self.metrics.outer_from_content(content_size);
        let (origin, used_cascade) = if let Some(pl) = &self.initial_placement {
            let (lx, ly) = pl.logical_position();
            (clamp_origin((lx as f32, ly as f32), outer_size, canvas, self.metrics.titled), false)
        } else if let Some((lx, ly)) = self.logical_position
            && (lx as f32).is_finite()
            && (ly as f32).is_finite()
        {
            ((lx as f32, ly as f32), false)
        } else if let Some((px, py)) = self.initial_position {
            ((px as f32 / s, py as f32 / s), false)
        } else if self.centered {
            (center_origin(outer_size, canvas), false)
        } else {
            (default_cascade_origin(outer_size, canvas, cascade, self.metrics.titled), true)
        };
        self.outer = [origin.0, origin.1, outer_size.0, outer_size.1];
        self.positioned = true;
        let started = core.is_some();
        self.sync_runtime_geometry(core, s);
        self.sync_handle_placement(started, canvas, s);
        used_cascade
    }

    #[inline(never)]
    fn connect_shared(&mut self, shared_core: &SharedCore, wake: Waker) {
        self.handle.seed_click_through_flag(self.initial_click_through);
        self.wake = Some(wake.clone());
        shared_core.connect(wake);
    }

    #[inline(never)]
    fn configure_started_core(
        &self,
        core: &mut RuntimeCore,
        content: [f32; 4],
        live_wake: Waker,
        wall_start: crate::time::Instant,
    ) {
        core.transparent = self.transparent;
        core.set_window_key(Some(&self.key));
        core.host.set_color_scheme(self.color_scheme);
        core.host.set_resize_anchor(self.resize_anchor);
        core.set_os_drag(false);
        core.set_live_waker(live_wake);
        core.host.open_urls_natively = true;
        core.enable_live_page_url();
        core.wall_start = Some(wall_start);
        core.frame.set_record_events(false);
        let _ = core.set_window_origin((content[0], content[1]));
        crate::render::cpu_boot::attach_text(&mut core.text.atlas);
        core.set_renderer_kind(crate::RendererKind::Cpu);
    }

    #[inline(never)]
    fn finish_started(&mut self, canvas: (f32, f32), scale: f32) {
        self.sync_handle_placement(true, canvas, scale);
        if let Some(on_created) = self.on_created.take() {
            on_created(self.handle.clone());
        }
    }

    #[inline(never)]
    fn mark_presented(
        &mut self,
        core: Option<&mut RuntimeCore>,
        canvas: (f32, f32),
        scale: f32,
    ) -> Option<(WindowHandle, OnWindow)> {
        if !self.visible {
            return None;
        }
        let started = core.is_some();
        let ready = if self.presented {
            None
        } else {
            self.presented = true;
            self.handle.set_ready(true);
            self.sync_handle_placement(started, canvas, scale);
            self.on_ready.take().map(|cb| (self.handle.clone(), cb))
        };
        if let Some(core) = core {
            let ids = core.take_after_presented();
            if !ids.is_empty() {
                for id in ids {
                    core.answer_after_presented(id, crate::PresentedOutcome::Presented(None));
                }
                if let Some(wake) = &self.wake {
                    wake();
                }
            }
        }
        ready
    }

    #[inline(never)]
    fn begin_finish_close(&mut self, shared_core: &SharedCore, reason: Option<String>) {
        self.visible = false;
        self.presented = false;
        self.rest = crate::window::Rest::Rested;
        self.handle.set_non_winit_scale(None);
        self.handle.set_non_winit_placement(None, None);
        self.handle.mark_closed(reason.clone());
        if let Some(why) = reason {
            shared_core.set_window_error(Some(why));
        }
    }
}

#[inline(never)]
fn cancel_pending_close_callbacks(core: &mut RuntimeCore, app: &mut dyn AppDriver) {
    for _ in 0..16 {
        core.cancel_after_presented(app);
        core.cancel_frame_captures(app, crate::CaptureError::WindowClosed);
        if !core.has_pending_after_presented() && !core.has_pending_frame_captures() {
            break;
        }
    }
}

struct TypedInCanvasWindow<S: 'static> {
    state: WindowState,
    shared: Arc<Shared<S>>,
    on_close_request: Option<fn(&mut S, &mut Tx) -> CloseResponse>,
    on_close: Option<fn(&mut S, &mut Tx)>,
    on_rest: Option<fn(&mut S, &mut Tx) -> bool>,
    on_active_trim: Option<fn(&mut S, &mut Tx) -> bool>,
    pending: Option<PendingState<S>>,
    rt: Option<SplitRuntime<S>>,
}

impl<S: 'static> InCanvasWindow for TypedInCanvasWindow<S> {
    fn key(&self) -> &str { &self.state.key }
    fn handle(&self) -> &WindowHandle { &self.state.handle }
    fn metrics(&self) -> FrameMetrics { self.state.metrics }
    fn transparent(&self) -> bool { self.state.transparent }
    fn shadow(&self) -> bool { self.state.shadow }
    fn always_on_top(&self) -> bool { self.state.always_on_top }
    fn set_always_on_top(&mut self, on: bool) { self.state.always_on_top = on; }

    fn click_through(&self) -> bool {
        self.state.handle.is_click_through_flag()
    }

    fn start_visible(&self) -> bool { self.state.start_visible }
    fn open_inactive(&self) -> bool { self.state.open_inactive }
    fn keep_running(&self) -> bool { self.state.keep_running }
    fn visible(&self) -> bool { self.state.visible }

    fn set_visible_flag(&mut self, visible: bool) {
        if self.state.set_visible_flag(&self.shared.core, visible) && let Some(rt) = &mut self.rt {
            rt.with_scoped_driver(|core, app| core.cancel_after_presented(app));
        }
    }

    fn outer(&self) -> [f32; 4] { self.state.outer }

    fn set_outer_rect(&mut self, outer: [f32; 4], canvas: (f32, f32), scale: f32) {
        self.state.set_outer_rect(self.rt.as_mut().map(SplitRuntime::core_mut), outer, canvas, scale);
    }

    fn min_content(&self) -> (f32, f32) { self.state.min_content }
    fn max_content(&self) -> Option<(f32, f32)> { self.state.max_content }

    fn set_size_limits(&mut self, min: (f32, f32), max: Option<(f32, f32)>) {
        self.state.min_content = min;
        self.state.max_content = max;
    }

    fn aspect_ratio(&self) -> Option<(f32, f32)> { self.state.aspect_ratio }
    fn set_aspect_ratio(&mut self, ratio: Option<(f32, f32)>) { self.state.aspect_ratio = ratio; }
    fn resize_anchor(&self) -> ResizeAnchor { self.state.resize_anchor }

    fn set_resize_anchor(&mut self, anchor: ResizeAnchor) {
        self.state.resize_anchor = anchor;
        if let Some(rt) = &mut self.rt {
            rt.core_mut().host.set_resize_anchor(anchor);
        }
    }

    fn resolve_initial_frame(&mut self, canvas: (f32, f32), scale: f32, cascade: u32) -> bool {
        self.state.resolve_initial_frame(self.rt.as_mut().map(SplitRuntime::core_mut), canvas, scale, cascade)
    }

    fn connect_shared(&mut self, wake: Waker) {
        self.state.connect_shared(&self.shared.core, wake);
    }

    fn ensure_started(
        &mut self,
        canvas: (f32, f32),
        env: Env,
        wake: Waker,
        live_wake: Waker,
        wall_start: crate::time::Instant,
    ) {
        if self.rt.is_some() {
            return;
        }
        let Some(pending) = self.pending.take() else { return };
        let content = self.state.metrics.content_from_outer(self.state.outer);
        let mut rt = runtime_for_configured(
            &pending.spec,
            pending.state,
            (content[2], content[3]),
            env,
            wake,
            Some(pending.runtime_config),
        );
        self.state.configure_started_core(rt.core_mut(), content, live_wake, wall_start);
        self.rt = Some(SplitRuntime::from_boxed_runtime(rt));
        self.state.finish_started(canvas, env.scale);
    }

    fn is_started(&self) -> bool { self.rt.is_some() }
    fn rt(&self) -> Option<&RuntimeCore> { self.rt.as_ref().map(SplitRuntime::core) }
    fn rt_mut(&mut self) -> Option<&mut RuntimeCore> { self.rt.as_mut().map(SplitRuntime::core_mut) }

    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        if let Some(rt) = &mut self.rt {
            rt.with_scoped_driver(|core, driver| f(core, driver));
        }
    }

    fn drain_updates(&mut self) -> bool {
        let updates = self.shared.take_updates();
        if updates.is_empty() {
            return false;
        }
        let mut changed = false;
        if let Some(rt) = &mut self.rt {
            for update in updates {
                if rt.update_if(update) {
                    changed = true;
                }
            }
        }
        changed
    }

    fn take_window_requests(&mut self) -> WindowRequests {
        self.shared.core.take_window()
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

    fn run_on_close(&mut self) {
        let Some(f) = self.on_close else { return };
        if let Some(rt) = &mut self.rt {
            rt.update(f);
        }
    }

    fn rest(&self) -> crate::window::Rest { self.state.rest }
    fn rest_mut(&mut self) -> &mut crate::window::Rest { &mut self.state.rest }
    fn rest_after(&self) -> std::time::Duration { self.state.rest_after }

    fn run_on_rest(&mut self) -> bool {
        let Some(f) = self.on_rest else { return false };
        let Some(rt) = &mut self.rt else { return false };
        rt.update_if(f)
    }

    fn run_on_active_trim(&mut self) -> bool {
        let Some(f) = self.on_active_trim else { return false };
        let Some(rt) = &mut self.rt else { return false };
        rt.update_if(f)
    }

    fn mark_presented(&mut self, canvas: (f32, f32), scale: f32) -> Option<(WindowHandle, OnWindow)> {
        self.state.mark_presented(self.rt.as_mut().map(SplitRuntime::core_mut), canvas, scale)
    }

    fn sync_handle_placement(&self, canvas: (f32, f32), scale: f32) {
        self.state.sync_handle_placement(self.rt.is_some(), canvas, scale);
    }

    fn finish_close(&mut self, reason: Option<String>) {
        self.state.begin_finish_close(&self.shared.core, reason);
        self.shared.close_host();
        if let Some(rt) = &mut self.rt {
            rt.with_scoped_driver(|core, app| cancel_pending_close_callbacks(core, app));
        }
        self.rt = None;
        self.pending = None;
        self.state.wake = None;
    }
}

/// Validates and extracts a `WindowOptions` minimum/maximum pair for unit tests.
#[cfg(any(test, feature = "test-hooks"))]
#[allow(dead_code)]
#[doc(hidden)] pub fn _options_is_borderless(options: &crate::windows::WindowOptions) -> bool {
    options.borderless
}
