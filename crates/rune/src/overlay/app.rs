//! Non-generic boundary between [`super::OverlayCore`] and the typed `Runtime<T>`,
//! `Compositor<T>`, `setup` hook and `Shared<T>` updates queue, plus the concrete non-generic
//! [`OverlayHost`] and the `#[cfg(test)]` [`Overlay<T>`] test harness.

use std::sync::Arc;
#[cfg(test)]
use std::cell::RefCell;
#[cfg(test)]
use std::rc::Rc;
#[cfg(test)]
use std::sync::Weak;
#[cfg(test)]
use std::time::Duration;

use super::frame::OverlayRenderArgs;
use super::requests::AfterHidden;
#[cfg(test)]
use super::requests::Update;
use super::{OverlayCore, OverlayHandle, Placement, Shared};
use crate::compose::Compositor;
use crate::el::Tx;
use crate::runtime::{AppDriver, Env, Runtime, RuntimeCore, Waker};
use crate::window::DriverBridge;
use crate::text::TextSystem;
#[cfg(test)]
use crate::time::Instant;
use crate::tooling::AppSpec;
use crate::OverlaySpec;

/// Everything the non-generic overlay host needs of its typed state `T`.
pub(super) trait OverlayApp {
    fn rt(&self) -> &RuntimeCore;
    fn rt_mut(&mut self) -> &mut RuntimeCore;
    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver));
    fn has_poll(&self) -> bool;
    fn run_setup(&mut self, waker: Waker);
    /// Runs the configured `on_availability` callback, returning whether one was installed.
    fn notify_availability(&mut self, availability: super::Availability) -> bool;
    /// Runs the configured `OverlaySpec::outside` callback, returning whether one was installed.
    #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    fn notify_outside_press(&mut self, button: crate::PointerButton) -> bool;
    /// Drains queued typed updates into `rt`, returning `(queued, updated)`.
    fn drain_updates(&mut self) -> (bool, bool);
    /// Closes the typed `updates` queue and drops all pending updates unrun outside the mutex.
    fn close_updates(&mut self);
    /// Moves newly queued `OverlayHandle::after_hidden` callbacks into this host's pending list.
    fn take_after_hidden(&mut self) -> bool;
    /// Runs all pending `after_hidden` callbacks once in FIFO order; returns whether any ran.
    fn run_after_hidden(&mut self) -> bool;
    /// Drops all pending `after_hidden` callbacks unrun (both moved and still in `Shared<T>`).
    fn drop_after_hidden(&mut self);
    /// Closes the `after_hidden` queue and drops all pending callbacks unrun.
    fn close_after_hidden(&mut self);
    /// Moves newly queued `OverlayHandle::after_presented` callbacks into `rt`.
    fn take_after_presented(&mut self) -> bool;
    /// Closes the `after_presented` queue and moves any queued callbacks into `rt`.
    fn close_after_presented(&mut self) -> bool;
    fn has_compositor(&self) -> bool;
    fn compositor_features(&self) -> wgpu::Features;
    fn compositor_animating(&self) -> bool;
    fn render_compositor(&mut self, args: OverlayRenderArgs<'_>) -> bool;
    fn release_compositor_gpu(&mut self);
    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    fn scene_names(&self) -> Vec<&'static str>;
    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    fn apply_scene(&mut self, name: &str) -> Result<(), String>;
    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    fn has_updates(&self) -> bool;
    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    fn has_pending_callbacks(&self) -> bool;
    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    fn compositor_summary(&mut self, device: &wgpu::Device) -> Option<String>;
    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    fn new_gate(&mut self, hz: f64) -> crate::motion_gate::Sampler;
    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    fn gate_before(&mut self, gate: &mut crate::motion_gate::Sampler);
    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    fn gate_frame(&mut self, gate: &mut crate::motion_gate::Sampler, awake: bool);
}

impl crate::window::DriverBridge for dyn OverlayApp + '_ {
    fn bridge(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        self.with_driver(f);
    }
}

/// The overlay host's calls into its app that a window host never makes
/// (`window::DriverBridge` has the shared ones).
impl dyn OverlayApp + '_ {
    pub(super) fn frame_split(&mut self, catch_up: f64, dt: f64) -> bool {
        self.driver(|rt, app| rt.frame_split(app, catch_up, dt))
    }

    pub(super) fn poll_hidden_for_wake(&mut self) -> bool {
        self.driver(|rt, app| rt.poll_hidden_or_arm_follow_up(app).1)
    }

    pub(super) fn drain_hidden_input(&mut self) {
        self.driver(|rt, app| {
            let wake_clock = rt.polled_at();
            rt.drain_hidden_input(app, wake_clock);
        });
    }

    pub(super) fn measure_content(&mut self) -> (f32, f32) {
        self.driver(|rt, app| rt.measure_content(app))
    }

    #[cfg(target_os = "macos")]
    pub(super) fn pointer_release_lost(&mut self, x: f32, y: f32) {
        self.driver(|rt, app| rt.pointer_release_lost(app, x, y));
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    pub(super) fn key_up(&mut self, key: crate::KeyEvent) -> bool {
        self.driver(|rt, app| rt.key_up(app, key))
    }
}

/// Owns parked `after_hidden` callbacks for one overlay host and closes the handle's queue on drop.
pub(super) struct AfterHiddenSlot<T: 'static> {
    shared: Arc<Shared<T>>,
    pending: Vec<AfterHidden<T>>,
}

impl<T: 'static> AfterHiddenSlot<T> {
    pub(super) fn new(shared: Arc<Shared<T>>) -> Self {
        Self { shared, pending: Vec::new() }
    }

    pub(super) fn take_from_shared(&mut self) -> bool {
        let newly = self
            .shared
            .after_hidden
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let any = !newly.is_empty();
        self.pending.extend(newly);
        any
    }

    pub(super) fn run(&mut self, rt: &mut Runtime<T>) -> bool {
        let callbacks = std::mem::take(&mut self.pending);
        if callbacks.is_empty() {
            return false;
        }
        for f in callbacks {
            rt.update(f);
        }
        true
    }

    pub(super) fn drop_all(&mut self) {
        let queued = self
            .shared
            .after_hidden
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let parked = std::mem::take(&mut self.pending);
        drop((queued, parked));
    }

    pub(super) fn close(&mut self) {
        let queued = self
            .shared
            .after_hidden
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .close();
        let parked = std::mem::take(&mut self.pending);
        drop((queued, parked));
    }
}

impl<T: 'static> Drop for AfterHiddenSlot<T> {
    fn drop(&mut self) {
        self.close();
    }
}

/// Moves `OverlayHandle::after_presented` callbacks from `Shared<T>` into `RuntimeCore` and
/// closes the shared queue on drop.
pub(super) struct AfterPresentedSlot<T: 'static> {
    shared: Arc<Shared<T>>,
}

impl<T: 'static> AfterPresentedSlot<T> {
    pub(super) fn new(shared: Arc<Shared<T>>) -> Self {
        Self { shared }
    }

    fn enqueue_all(rt: &mut RuntimeCore, callbacks: Vec<super::requests::AfterPresented<T>>) -> bool {
        let any = !callbacks.is_empty();
        for f in callbacks {
            rt.enqueue_after_presented_fn(Box::new(move |states, outcome, tx| {
                if let Some(s) = states.cast::<T>() {
                    f(s, outcome, tx);
                }
            }));
        }
        any
    }

    pub(super) fn take_into(&mut self, rt: &mut RuntimeCore) -> bool {
        let newly = self
            .shared
            .after_presented
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        Self::enqueue_all(rt, newly)
    }

    pub(super) fn close_into(&mut self, rt: &mut RuntimeCore) -> bool {
        let queued = self
            .shared
            .after_presented
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .close();
        Self::enqueue_all(rt, queued)
    }
}

impl<T: 'static> Drop for AfterPresentedSlot<T> {
    fn drop(&mut self) {
        let queued = self
            .shared
            .after_presented
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .close();
        drop(queued);
    }
}
/// The only per-state-type structure owned by a live overlay host.
pub(super) struct TypedOverlayApp<T: 'static> {
    pub(super) rt: Runtime<T>,
    pub(super) compositor: Option<Box<dyn Compositor<T>>>,
    pub(super) setup: Option<fn(&mut T, Waker)>,
    pub(super) on_availability: Option<fn(&mut T, super::Availability, &mut Tx)>,
    pub(super) on_outside_press: Option<fn(&mut T, crate::PointerButton, &mut Tx)>,
    pub(super) shared: Arc<Shared<T>>,
    pub(super) after_hidden_slot: AfterHiddenSlot<T>,
    pub(super) after_presented_slot: AfterPresentedSlot<T>,
    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    pub(super) scenes: &'static [(&'static str, fn(&mut T))],
}

impl<T: 'static> OverlayApp for TypedOverlayApp<T> {
    fn rt(&self) -> &RuntimeCore { self.rt.core() }

    fn rt_mut(&mut self) -> &mut RuntimeCore { self.rt.core_mut() }

    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        let (core, mut driver) = self.rt.split_mut();
        f(core, &mut driver);
    }

    fn has_poll(&self) -> bool { self.rt.poll.is_some() }

    fn run_setup(&mut self, waker: Waker) {
        if let Some(setup) = self.setup.take() {
            #[cfg(feature = "hot")]
            {
                self.rt.hooks.setup = Some((setup, waker.clone()));
            }
            crate::text::lend(&mut self.rt.text, || {
                #[cfg(feature = "hot")]
                if crate::hot::enabled() {
                    crate::hot::patched_or_original!("setup", setup, &mut self.rt.state, waker);
                    return;
                }
                setup(&mut self.rt.state, waker);
            });
        }
    }

    fn notify_availability(&mut self, availability: super::Availability) -> bool {
        let Some(f) = self.on_availability else { return false };
        self.rt.update(|state, tx| {
            #[cfg(feature = "hot")]
            crate::hot::patched_or_original!("callback", f, state, availability, tx);
            #[cfg(not(feature = "hot"))]
            f(state, availability, tx);
        });
        true
    }

    fn notify_outside_press(&mut self, button: crate::PointerButton) -> bool {
        let Some(f) = self.on_outside_press else { return false };
        self.rt.update(|state, tx| {
            #[cfg(feature = "hot")]
            crate::hot::patched_or_original!("callback", f, state, button, tx);
            #[cfg(not(feature = "hot"))]
            f(state, button, tx);
        });
        true
    }

    fn drain_updates(&mut self) -> (bool, bool) {
        let updates = self.shared.updates.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        let queued = !updates.is_empty();
        let mut updated = false;
        for f in updates {
            updated |= self.rt.update_if(f);
        }
        (queued, updated)
    }

    fn close_updates(&mut self) {
        let pending = self.shared.updates.lock().unwrap_or_else(std::sync::PoisonError::into_inner).close();
        drop(pending);
    }

    fn take_after_hidden(&mut self) -> bool { self.after_hidden_slot.take_from_shared() }

    fn run_after_hidden(&mut self) -> bool { self.after_hidden_slot.run(&mut self.rt) }

    fn drop_after_hidden(&mut self) { self.after_hidden_slot.drop_all(); }

    fn close_after_hidden(&mut self) { self.after_hidden_slot.close(); }

    fn take_after_presented(&mut self) -> bool { self.after_presented_slot.take_into(self.rt.core_mut()) }

    fn close_after_presented(&mut self) -> bool { self.after_presented_slot.close_into(self.rt.core_mut()) }

    fn has_compositor(&self) -> bool { self.compositor.is_some() }

    fn compositor_features(&self) -> wgpu::Features {
        self.compositor.as_ref().map_or(wgpu::Features::empty(), |c| c.features())
    }

    fn compositor_animating(&self) -> bool {
        self.compositor.as_ref().is_some_and(|c| c.animating()) || self.rt.frame.compositor_redraw_requested()
    }

    fn render_compositor(&mut self, args: OverlayRenderArgs<'_>) -> bool {
        crate::frame::compositor::render(self.compositor.as_deref_mut(), &mut self.rt, args)
    }

    fn release_compositor_gpu(&mut self) {
        if let Some(c) = self.compositor.as_mut() {
            c.release_gpu();
        }
    }

    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    fn scene_names(&self) -> Vec<&'static str> {
        self.scenes.iter().map(|(name, _)| *name).collect()
    }

    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    fn apply_scene(&mut self, name: &str) -> Result<(), String> {
        let f = self
            .scenes
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, f)| *f)
            .ok_or_else(|| {
                let names: Vec<_> = self.scenes.iter().map(|(n, _)| *n).collect();
                format!("no scene {name:?}; scenes: {}", names.join(", "))
            })?;
        f(&mut self.rt.state);
        self.rt.core_mut().commit.dirty = true;
        Ok(())
    }

    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    fn has_updates(&self) -> bool {
        !crate::sync::lock_unpoisoned(&self.shared.updates).is_empty()
    }

    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    fn has_pending_callbacks(&self) -> bool {
        !crate::sync::lock_unpoisoned(&self.shared.after_hidden).is_empty()
            || !crate::sync::lock_unpoisoned(&self.shared.after_presented).is_empty()
    }

    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    fn compositor_summary(&mut self, device: &wgpu::Device) -> Option<String> {
        self.compositor.as_mut().and_then(|c| c.summary(device))
    }

    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    fn new_gate(&mut self, hz: f64) -> crate::motion_gate::Sampler {
        crate::motion_gate::Sampler::new(&mut self.rt, hz)
    }

    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    fn gate_before(&mut self, gate: &mut crate::motion_gate::Sampler) {
        gate.before(&mut self.rt);
    }

    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    fn gate_frame(&mut self, gate: &mut crate::motion_gate::Sampler, awake: bool) {
        gate.frame(&mut self.rt, awake);
    }
}

/// App-wide runtime defaults inherited by overlays unless overridden on `OverlaySpec`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct AppOverlayDefaults {
    pub(crate) font_smoothing: crate::FontSmoothing,
    pub(crate) wheel_glide: bool,
    pub(crate) wheel_curve: crate::WheelCurve,
    pub(crate) wheel_line: Option<f32>,
    pub(crate) trackpad_momentum: Option<bool>,
    pub(crate) in_window_popup_menus: bool,
}

impl Default for AppOverlayDefaults {
    fn default() -> Self {
        Self {
            font_smoothing: crate::FontSmoothing::default(),
            wheel_glide: true,
            wheel_curve: crate::WheelCurve::Chromium,
            wheel_line: None,
            trackpad_momentum: None,
            in_window_popup_menus: false,
        }
    }
}

/// App-level defaults inherited by overlays added dynamically through `AppHandle::overlay`.
#[derive(Clone)]
pub(crate) struct OverlayDefaults {
    pub fonts: &'static [&'static [u8]],
    pub families: (&'static str, &'static str),
    pub poll: Option<Arc<dyn std::any::Any + Send + Sync>>,
    pub app: AppOverlayDefaults,
    pub emoji_family: Option<String>,
    pub prewarm_effects: crate::PrewarmEffects,
    pub gpu_loss_latch: Option<Arc<crate::render::loss_latch::GpuLossLatch>>,
}

impl OverlayDefaults {
    pub(crate) fn from_spec<S: 'static>(
        spec: &AppSpec<S>,
        app: AppOverlayDefaults,
        emoji_family: Option<String>,
        prewarm_effects: crate::PrewarmEffects,
        gpu_loss_latch: Option<Arc<crate::render::loss_latch::GpuLossLatch>>,
    ) -> Self {
        Self {
            fonts: spec.fonts,
            families: spec.families,
            poll: spec.poll.map(|f| Arc::new(f) as Arc<dyn std::any::Any + Send + Sync>),
            app,
            emoji_family,
            prewarm_effects,
            gpu_loss_latch,
        }
    }
}

/// Deferred overlay builder queued by `AppHandle::overlay` and run on the UI thread in the next turn.
pub(crate) type OverlayBuilder =
    Box<dyn FnOnce(&OverlayDefaults) -> Option<Box<dyn super::PendingOverlay>> + Send>;

/// Allocates a live `OverlayHandle<T>` immediately and pairs it with a deferred builder that
/// constructs its `OverlayHost` on the UI thread against that same shared state.
pub(crate) fn make_pending_overlay<T: 'static>(
    build: impl FnOnce() -> (OverlaySpec<T>, T) + Send + 'static,
) -> (OverlayBuilder, OverlayHandle<T>) {
    let (shared, handle) = OverlayHandle::<T>::pending();
    let builder: OverlayBuilder = Box::new(move |defaults| {
        if shared.core.is_closed() {
            return None;
        }
        let (spec, state) = build();
        if shared.core.is_closed() {
            return None;
        }
        Some(Box::new(OverlayHost::from_shared(spec, state, defaults, shared)))
    });
    (builder, handle)
}

#[derive(Clone, Copy)]
struct InheritedOverlaySettings {
    font_smoothing: bool,
    wheel_glide: bool,
    wheel_curve: bool,
    wheel_line: bool,
    trackpad_momentum: bool,
    in_window_popup_menus: bool,
}

/// Non-generic overlay host stored in `App::overlays` and `Windows::hosts`.
pub(crate) struct OverlayHost {
    pub(super) core: OverlayCore,
    pub(super) app: Box<dyn OverlayApp>,
    inherited: InheritedOverlaySettings,
    /// Requests snapshotted before polling the session lock for a `WaylandSurface::SessionLock`
    /// overlay so a concurrent `lock_session` + `show` cannot race across the two queues.
    pub(super) staged_requests: Option<super::requests::Requests>,
}

impl Drop for OverlayHost {
    fn drop(&mut self) {
        self.app.close_updates();
    }
}

fn build_parts<T: 'static>(
    mut spec: OverlaySpec<T>,
    state: T,
    defaults: &OverlayDefaults,
    shared: Arc<Shared<T>>,
) -> (OverlayCore, TypedOverlayApp<T>, InheritedOverlaySettings) {
    if spec.runtime.emoji_family.is_none() {
        spec.runtime.emoji_family = defaults.emoji_family.clone();
    }
    let OverlaySpec {
        name, size, edge, margin, align, inset, interactive, view,
        options, on_key, on_created, on_availability, poll, compositor, setup, mut runtime, font_smoothing,
        wheel_glide, wheel_curve, wheel_line, trackpad_momentum, in_window_popup_menus, macos_level, macos_color_space, window_backdrop, frame_latency, wide_color, wide_color_blend, vsync, keyboard_dispatch, pointer_dispatch,
        on_materials, animate_reveal, release_after, renderer, sizing, min_size, max_size,
        outside_namespace, outside_all_outputs, outside_layer, outside_hole_frame, on_outside_press, wayland_layer, wayland_surface, scenes,
    } = spec;
    let inherited = InheritedOverlaySettings {
        font_smoothing: font_smoothing.is_none(),
        wheel_glide: wheel_glide.is_none(),
        wheel_curve: wheel_curve.is_none(),
        wheel_line: wheel_line.is_none(),
        trackpad_momentum: trackpad_momentum.is_none(),
        in_window_popup_menus: in_window_popup_menus.is_none(),
    };
    runtime.font_smoothing = font_smoothing.unwrap_or(defaults.app.font_smoothing);
    runtime.wheel_glide = wheel_glide.unwrap_or(defaults.app.wheel_glide);
    runtime.wheel_curve = wheel_curve.unwrap_or(defaults.app.wheel_curve);
    runtime.wheel_line = wheel_line.unwrap_or(defaults.app.wheel_line);
    runtime.trackpad_momentum = Some(
        trackpad_momentum
            .or(defaults.app.trackpad_momentum)
            .unwrap_or(crate::runtime::NATIVE_TRACKPAD_MOMENTUM),
    );
    runtime.in_window_popup_menus = in_window_popup_menus.unwrap_or(defaults.app.in_window_popup_menus);
    let shared_core = shared.core.clone();
    let text = TextSystem::for_window(defaults.fonts, defaults.families);
    let mut rt = Runtime::with_text(state, view, size, Env::default(), text);
    rt.configure(runtime);
    rt.track_marks = compositor.is_some();
    rt.on_key = on_key;
    // App and overlay may use different state types. Downcast the function pointer
    // once, without a per-frame adapter or changing App::overlay's generic API.
    rt.poll = poll.or_else(|| {
        defaults
            .poll
            .as_deref()
            .and_then(|f| f.downcast_ref::<fn(&mut T, f64, &mut Tx) -> bool>())
            .copied()
    });
    rt.set_live_visible(false);
    rt.core_mut().host.content_sizing = sizing;
    rt.core_mut().host.content_limits = (min_size, max_size);
    let at = Placement { size, edge, margin, align, inset };
    let mut core = OverlayCore::new(
        rt.core_mut(),
        shared_core,
        name,
        at,
        interactive,
        options,
        on_created,
        macos_level,
        macos_color_space,
        window_backdrop,
        animate_reveal,
        release_after,
    );
    core.frame_latency = frame_latency;
    core.wide_color = wide_color;
    core.wide_color_blend = wide_color_blend;
    core.vsync = vsync;
    core.keyboard_dispatch = keyboard_dispatch;
    core.pointer_dispatch = pointer_dispatch;
    core.on_materials = on_materials;
    core.requested_renderer = renderer;
    core.sizing = super::sizing::SizingConfig { mode: sizing, min_size, max_size };
    core.wayland_layer = wayland_layer;
    core.sync_runtime_sizing(rt.core_mut());
    core.prewarm_effects = defaults.prewarm_effects;
    core.terminal_loss.set_latch(defaults.gpu_loss_latch.clone());
    core.outside_namespace = outside_namespace;
    core.outside_all_outputs = outside_all_outputs;
    core.outside_layer = outside_layer;
    core.outside_hole_frame = outside_hole_frame;
    core.wayland_surface = wayland_surface;
    let after_hidden_slot = AfterHiddenSlot::new(shared.clone());
    let after_presented_slot = AfterPresentedSlot::new(shared.clone());
    let typed = TypedOverlayApp { rt, compositor, setup, on_availability, on_outside_press, shared, after_hidden_slot, after_presented_slot, scenes };
    (core, typed, inherited)
}

impl OverlayHost {
    pub(crate) fn new<S: 'static, T: 'static>(
        spec: OverlaySpec<T>,
        state: T,
        app: &AppSpec<S>,
        app_defaults: AppOverlayDefaults,
    ) -> (Self, OverlayHandle<T>) {
        let defaults = OverlayDefaults::from_spec(app, app_defaults, None, crate::PrewarmEffects::NONE, None);
        let (shared, handle) = OverlayHandle::<T>::pending();
        let host = Self::from_shared(spec, state, &defaults, shared);
        (host, handle)
    }

    pub(in crate::overlay) fn from_shared<T: 'static>(
        spec: OverlaySpec<T>,
        state: T,
        defaults: &OverlayDefaults,
        shared: Arc<Shared<T>>,
    ) -> Self {
        let (core, typed, inherited) = build_parts(spec, state, defaults, shared);
        OverlayHost { core, app: Box::new(typed), inherited, staged_requests: None }
    }

    pub(super) fn inherit_font_smoothing(&mut self, mode: crate::FontSmoothing) {
        if self.inherited.font_smoothing {
            self.app.rt_mut().set_font_smoothing(mode);
        }
    }

    pub(super) fn inherit_wheel_glide(&mut self, on: bool) {
        if self.inherited.wheel_glide {
            self.app.rt_mut().set_wheel_glide(on);
        }
    }

    pub(super) fn inherit_wheel_curve(&mut self, curve: crate::WheelCurve) {
        if self.inherited.wheel_curve {
            self.app.rt_mut().set_wheel_curve(curve);
        }
    }

    pub(super) fn inherit_wheel_line(&mut self, points: Option<f32>) {
        if self.inherited.wheel_line {
            self.app.rt_mut().set_wheel_line(points);
        }
    }

    pub(super) fn inherit_trackpad_momentum(&mut self, on: bool) {
        if self.inherited.trackpad_momentum {
            self.app.rt_mut().set_trackpad_momentum(on);
        }
    }

    pub(super) fn inherit_in_window_popup_menus(&mut self, enabled: bool) {
        if self.inherited.in_window_popup_menus {
            self.app.rt_mut().set_in_window_popup_menus(enabled);
        }
    }

    pub(crate) fn set_prewarm_effects(&mut self, effects: crate::PrewarmEffects) {
        self.core.prewarm_effects = effects;
    }

    pub(crate) fn set_gpu_loss_latch(&mut self, latch: Option<Arc<crate::render::loss_latch::GpuLossLatch>>) {
        self.core.terminal_loss.set_latch(latch);
    }

    #[cfg(test)]
    pub(crate) fn has_staged_show(&self) -> bool {
        matches!(
            self.staged_requests.as_ref().and_then(|r| r.visibility),
            Some(super::requests::Visibility::Show(_))
        )
    }
}

/// Thin typed wrapper used only by unit tests so tests can inspect `rt.state`, `compositor`, and
/// `OverlayCore` fields while exercising the real non-generic `OverlayCore` methods.
#[cfg(test)]
pub(super) struct Overlay<T: 'static> {
    pub(super) core: OverlayCore,
    pub(super) rt: Runtime<T>,
    pub(super) compositor: Option<Box<dyn Compositor<T>>>,
    pub(super) setup: Option<fn(&mut T, Waker)>,
    pub(super) on_availability: Option<fn(&mut T, super::Availability, &mut Tx)>,
    pub(super) on_outside_press: Option<fn(&mut T, crate::PointerButton, &mut Tx)>,
    pub(super) shared: Arc<Shared<T>>,
    pub(super) after_hidden_slot: AfterHiddenSlot<T>,
    pub(super) after_presented_slot: AfterPresentedSlot<T>,
}

#[cfg(test)]
impl<T: 'static> std::ops::Deref for Overlay<T> {
    type Target = OverlayCore;
    fn deref(&self) -> &OverlayCore { &self.core }
}

#[cfg(test)]
impl<T: 'static> std::ops::DerefMut for Overlay<T> {
    fn deref_mut(&mut self) -> &mut OverlayCore { &mut self.core }
}

#[cfg(test)]
struct BorrowOverlayApp<'a, T: 'static> {
    rt: &'a mut Runtime<T>,
    compositor: &'a mut Option<Box<dyn Compositor<T>>>,
    setup: &'a mut Option<fn(&mut T, Waker)>,
    on_availability: Option<fn(&mut T, super::Availability, &mut Tx)>,
    on_outside_press: Option<fn(&mut T, crate::PointerButton, &mut Tx)>,
    shared: &'a Arc<Shared<T>>,
    after_hidden_slot: &'a mut AfterHiddenSlot<T>,
    after_presented_slot: &'a mut AfterPresentedSlot<T>,
}

#[cfg(test)]
impl<T: 'static> OverlayApp for BorrowOverlayApp<'_, T> {
    fn rt(&self) -> &RuntimeCore { self.rt.core() }
    fn rt_mut(&mut self) -> &mut RuntimeCore { self.rt.core_mut() }
    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        let (core, mut driver) = self.rt.split_mut();
        f(core, &mut driver);
    }
    fn has_poll(&self) -> bool { self.rt.poll.is_some() }
    fn run_setup(&mut self, waker: Waker) {
        if let Some(setup) = self.setup.take() {
            #[cfg(feature = "hot")]
            {
                self.rt.hooks.setup = Some((setup, waker.clone()));
            }
            crate::text::lend(&mut self.rt.text, || {
                #[cfg(feature = "hot")]
                if crate::hot::enabled() {
                    crate::hot::patched_or_original!("setup", setup, &mut self.rt.state, waker);
                    return;
                }
                setup(&mut self.rt.state, waker);
            });
        }
    }
    fn notify_availability(&mut self, availability: super::Availability) -> bool {
        let Some(f) = self.on_availability else { return false };
        self.rt.update(|state, tx| {
            #[cfg(feature = "hot")]
            crate::hot::patched_or_original!("callback", f, state, availability, tx);
            #[cfg(not(feature = "hot"))]
            f(state, availability, tx);
        });
        true
    }
    fn notify_outside_press(&mut self, button: crate::PointerButton) -> bool {
        let Some(f) = self.on_outside_press else { return false };
        self.rt.update(|state, tx| {
            #[cfg(feature = "hot")]
            crate::hot::patched_or_original!("callback", f, state, button, tx);
            #[cfg(not(feature = "hot"))]
            f(state, button, tx);
        });
        true
    }
    fn drain_updates(&mut self) -> (bool, bool) {
        let updates = self.shared.updates.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        let queued = !updates.is_empty();
        let mut updated = false;
        for f in updates { updated |= self.rt.update_if(f); }
        (queued, updated)
    }
    fn close_updates(&mut self) {
        let pending = self.shared.updates.lock().unwrap_or_else(std::sync::PoisonError::into_inner).close();
        drop(pending);
    }
    fn take_after_hidden(&mut self) -> bool { self.after_hidden_slot.take_from_shared() }
    fn run_after_hidden(&mut self) -> bool { self.after_hidden_slot.run(self.rt) }
    fn drop_after_hidden(&mut self) { self.after_hidden_slot.drop_all(); }
    fn close_after_hidden(&mut self) { self.after_hidden_slot.close(); }
    fn take_after_presented(&mut self) -> bool { self.after_presented_slot.take_into(self.rt.core_mut()) }
    fn close_after_presented(&mut self) -> bool { self.after_presented_slot.close_into(self.rt.core_mut()) }
    fn has_compositor(&self) -> bool { self.compositor.is_some() }
    fn compositor_features(&self) -> wgpu::Features {
        self.compositor.as_ref().map_or(wgpu::Features::empty(), |c| c.features())
    }
    fn compositor_animating(&self) -> bool {
        self.compositor.as_ref().is_some_and(|c| c.animating()) || self.rt.frame.compositor_redraw_requested()
    }
    fn render_compositor(&mut self, args: OverlayRenderArgs<'_>) -> bool {
        crate::frame::compositor::render(self.compositor.as_deref_mut(), &mut *self.rt, args)
    }

    fn release_compositor_gpu(&mut self) {
        if let Some(c) = self.compositor.as_mut() {
            c.release_gpu();
        }
    }

    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    fn scene_names(&self) -> Vec<&'static str> { Vec::new() }
    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    fn apply_scene(&mut self, name: &str) -> Result<(), String> {
        Err(format!("no scene {name:?}; scenes: "))
    }
    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    fn has_updates(&self) -> bool {
        !crate::sync::lock_unpoisoned(&self.shared.updates).is_empty()
    }
    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    fn has_pending_callbacks(&self) -> bool {
        !crate::sync::lock_unpoisoned(&self.shared.after_hidden).is_empty()
            || !crate::sync::lock_unpoisoned(&self.shared.after_presented).is_empty()
    }
    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    fn compositor_summary(&mut self, device: &wgpu::Device) -> Option<String> {
        self.compositor.as_mut().and_then(|c| c.summary(device))
    }
    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    fn new_gate(&mut self, hz: f64) -> crate::motion_gate::Sampler {
        crate::motion_gate::Sampler::new(&mut *self.rt, hz)
    }
    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    fn gate_before(&mut self, gate: &mut crate::motion_gate::Sampler) {
        gate.before(&mut *self.rt);
    }
    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    fn gate_frame(&mut self, gate: &mut crate::motion_gate::Sampler, awake: bool) {
        gate.frame(&mut *self.rt, awake);
    }
}

#[cfg(test)]
macro_rules! with_app {
    ($self:ident, |$core:ident, $app:ident| $body:expr) => {{
        let $core = &mut $self.core;
        #[allow(unused_mut)]
        let mut $app = BorrowOverlayApp {
            rt: &mut $self.rt,
            compositor: &mut $self.compositor,
            setup: &mut $self.setup,
            on_availability: $self.on_availability,
            on_outside_press: $self.on_outside_press,
            shared: &$self.shared,
            after_hidden_slot: &mut $self.after_hidden_slot,
            after_presented_slot: &mut $self.after_presented_slot,
        };
        $body
    }};
}

#[cfg(test)]
impl<T: 'static> Overlay<T> {
    pub(super) fn new<S: 'static>(spec: OverlaySpec<T>, state: T, app: &AppSpec<S>) -> (Self, OverlayHandle<T>) {
        let defaults = OverlayDefaults::from_spec(app, AppOverlayDefaults::default(), None, crate::PrewarmEffects::NONE, None);
        let (shared, handle) = OverlayHandle::<T>::pending();
        let (core, typed, _) = build_parts(spec, state, &defaults, shared);
        let TypedOverlayApp { rt, compositor, setup, on_availability, on_outside_press, shared, after_hidden_slot, after_presented_slot, .. } = typed;
        (Overlay { core, rt, compositor, setup, on_availability, on_outside_press, shared, after_hidden_slot, after_presented_slot }, handle)
    }

    pub(super) fn deliver_outside_press(&mut self, button: crate::PointerButton) {
        with_app!(self, |core, app| core.deliver_outside_press(&mut app, button))
    }

    pub(super) fn wake_deadline(&self) -> Option<Instant> { self.core.wake_deadline(self.rt.core()) }
    pub(super) fn connect(&mut self, wake: Waker, frame_wake: Waker, slot_wake: Waker, gpu: Rc<RefCell<Weak<crate::render::Gpu>>>) {
        with_app!(self, |core, app| core.connect(&mut app, wake, frame_wake, slot_wake, gpu))
    }
    pub(super) fn draw(&mut self) -> bool { with_app!(self, |core, app| core.draw(&mut app, None)) }
    #[cfg(target_os = "macos")]
    pub(super) fn warm(&mut self) { with_app!(self, |core, app| core.warm(&mut app)) }
    pub(super) fn warm_offscreen(&mut self, size: (u32, u32)) { with_app!(self, |core, app| core.warm_offscreen(&mut app, size)) }
    pub(super) fn advance(&mut self) { with_app!(self, |core, app| core.advance(&mut app)) }
    #[cfg(target_os = "macos")]
    pub(super) fn advance_at(&mut self, now: Instant) { with_app!(self, |core, app| core.advance_at(&mut app, now)) }
    pub(super) fn wake_due(&mut self, now: Instant) { with_app!(self, |core, app| core.wake_due(&mut app, now)) }
    pub(super) fn note_presented_with(&mut self, now: Instant, low: bool) { self.core.note_presented_with(now, low) }
    pub(super) fn hide(&mut self) { with_app!(self, |core, app| core.hide(&mut app)) }
    pub(super) fn ready(&mut self, showing: bool) { with_app!(self, |core, app| core.ready(&mut app, showing)) }
    pub(super) fn fail(&mut self, reason: String) { with_app!(self, |core, app| core.fail(&mut app, reason)) }
    pub(super) fn set_availability_notify(&mut self, a: super::Availability) -> bool { with_app!(self, |core, app| core.set_availability_notify(&mut app, a)) }
    pub(super) fn surface_refused(&mut self, reason: String) { with_app!(self, |core, app| core.surface_refused(&mut app, reason)) }
    pub(super) fn poll_terminal_gpu_loss(&mut self) -> bool { with_app!(self, |core, app| core.poll_terminal_gpu_loss(&mut app)) }
    pub(super) fn poll_device_for_terminal_loss(&mut self) -> bool { with_app!(self, |core, app| core.poll_device_for_terminal_loss(&mut app)) }
    pub(super) fn note_frame_texture_released(&mut self) { with_app!(self, |core, app| core.note_frame_texture_released(&mut app)) }
    pub(super) fn latch_terminal_loss_latch(&mut self, kind: crate::render::loss_latch::GpuFailureKind, reason: impl Into<String>) {
        with_app!(self, |core, app| core.latch_terminal_loss_latch(&mut app, kind, reason))
    }
    pub(super) fn layer_closed(&mut self, reason: Option<&str>) { with_app!(self, |core, app| core.layer_closed(&mut app, reason)) }
    pub(super) fn layer_output_gone(&mut self) { with_app!(self, |core, app| core.layer_output_gone(&mut app)) }
    pub(super) fn finish_prepare_output_gone(&mut self, showing: bool) { with_app!(self, |core, app| core.finish_prepare(&mut app, showing, super::lifetime::PrepareOutcome::OutputGone)) }
    pub(super) fn drop_hidden_images(&mut self) { with_app!(self, |core, app| core.drop_hidden_images(&mut app)) }
    pub(super) fn hide_fading(&mut self, fade: Duration) { with_app!(self, |core, app| core.hide_fading(&mut app, fade)) }
    pub(super) fn presence_due(&mut self, now: Instant) { with_app!(self, |core, app| core.presence_due(&mut app, now)) }
    pub(super) fn sync_after_hidden(&mut self) {
        with_app!(self, |core, app| {
            if app.take_after_hidden() {
                core.after_hidden_queued(&mut app);
            }
        })
    }
    pub(super) fn mark_shown_for_test(&mut self) {
        with_app!(self, |core, app| {
            let effects = core.presence.step(super::presence::Event::Show, core.release);
            core.carry_out(&mut app, effects);
            core.after_hidden_shown(&mut app);
        })
    }
    pub(super) fn after_hidden_new_turn(&mut self) { with_app!(self, |core, app| core.after_hidden_new_turn(&mut app)) }
    pub(super) fn poll_after_hidden(&mut self) { with_app!(self, |core, app| core.poll_after_hidden(&mut app)) }
    pub(super) fn cancel_after_hidden(&mut self) { with_app!(self, |core, app| core.cancel_after_hidden(&mut app)) }
    pub(super) fn close_after_hidden(&mut self) { with_app!(self, |core, app| core.close_after_hidden(&mut app)) }
    pub(super) fn sync_after_presented(&mut self) {
        with_app!(self, |core, app| {
            if app.take_after_presented() && core.presence.drawing() {
                core.dirty = true;
                core.release_frame_hold();
            }
        })
    }
    pub(super) fn record_overlay_presented(&mut self, ids: Vec<u64>, wait: Option<crate::frame::after_presented::WaitKind>) {
        with_app!(self, |core, app| core.record_overlay_presented(&mut app, ids, wait))
    }
    pub(super) fn after_presented_new_turn(&mut self) { self.core.after_presented_new_turn(); }
    pub(super) fn poll_after_presented(&mut self) { with_app!(self, |core, app| core.poll_after_presented(&mut app)) }
    pub(super) fn on_layer_frames_done(&mut self, done_ids: &[u64]) { with_app!(self, |core, app| core.on_layer_frames_done(&mut app, done_ids)) }
    pub(super) fn apply_wayland_presentation_outcomes(&mut self, outcomes: &[(u64, crate::PresentedOutcome)]) {
        with_app!(self, |core, app| core.apply_wayland_presentation_outcomes(&mut app, outcomes))
    }
    pub(super) fn rearm_wayland_presentation_with(&mut self, request_feedback: impl FnOnce() -> Option<u64>) -> Option<u64> {
        self.core.rearm_wayland_presentation_with(request_feedback)
    }
    pub(super) fn unchanged_frame_with_commit(&mut self, commit_layer: impl FnOnce(&mut OverlayCore)) -> bool {
        with_app!(self, |core, app| core.unchanged_frame_with_commit(&mut app, true, commit_layer))
    }
    pub(super) fn close_after_presented(&mut self) { with_app!(self, |core, app| core.close_after_presented(&mut app)) }
    pub(super) fn close_host(&mut self) { with_app!(self, |core, app| core.close_host(&mut app)) }
    pub(super) fn accent_changed(&mut self, accent: crate::SystemAccent) { self.core.accent_changed(self.rt.core_mut(), accent) }
    pub(super) fn scroll_bars_changed(&mut self, bars: crate::platform::scroll_bars::SystemScrollBars) { self.core.scroll_bars_changed(self.rt.core_mut(), bars) }
    pub(super) fn theme_changed(&mut self, dark: bool) { self.core.theme_changed(self.rt.core_mut(), dark) }
    #[cfg(target_os = "macos")]
    pub(super) fn origin_moved(&mut self, origin: (f32, f32)) { self.core.origin_moved(self.rt.core_mut(), origin) }
    #[cfg(target_os = "macos")]
    pub(super) fn refresh_for_reveal_at(&mut self, now: Instant) { with_app!(self, |core, app| core.refresh_for_reveal_at(&mut app, now)) }
    pub(super) fn resume_live(&mut self) { with_app!(self, |core, app| core.resume_live(&mut app)) }
    pub(super) fn fit_for_show(&mut self) { with_app!(self, |core, app| core.fit_for_show(&mut app)) }
    pub(super) fn take_window_requests(&mut self) { self.core.take_window_requests(self.rt.core_mut()) }
    pub(super) fn settle_before_reveal(&mut self) { self.core.settle_before_reveal(self.rt.core_mut()) }
    pub(super) fn hidden_input(&mut self) { with_app!(self, |core, app| core.hidden_input(&mut app)) }
    #[cfg(test)]
    pub(super) fn dispatch_immediate_keyboard(&mut self) -> bool {
        with_app!(self, |core, app| core.dispatch_immediate_keyboard(&mut app))
    }
    #[cfg(test)]
    pub(super) fn dispatch_immediate_pointer(&mut self) -> bool {
        with_app!(self, |core, app| core.dispatch_immediate_pointer(&mut app))
    }
    pub(super) fn apply_input(&mut self) { self.core.apply_input(self.rt.core()) }
    pub(super) fn left_button(&mut self, pressed: bool, point: Option<(f32, f32)>) { with_app!(self, |core, app| core.left_button(&mut app, pressed, point)) }
    #[cfg(test)]
    pub(super) fn cursor_moved(&mut self, x: f32, y: f32) { with_app!(self, |core, app| core.cursor_moved(&mut app, x, y)) }
    #[cfg(test)]
    pub(super) fn drain_injected_pointers(&mut self) { with_app!(self, |core, app| core.drain_injected_pointers(&mut app)) }
    #[cfg(test)]
    pub(super) fn dispatch_pointer(&mut self, source: super::pointer_inject::InputSource, event: crate::PointerInput) {
        with_app!(self, |core, app| core.dispatch_pointer(&mut app, source, event))
    }
    #[cfg(all(test, unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    pub(super) fn surface_input(&mut self, input: crate::platform::layer_shell::Input) {
        with_app!(self, |core, app| core.surface_input(&mut app, input))
    }

    pub(super) fn touch_event(&mut self, touch: &winit::event::Touch) {
        with_app!(self, |core, app| {
            let app: &mut dyn OverlayApp = &mut app;
            app.touch(touch);
            core.take_titlebar_action(app);
            core.begin_drag_out(app.rt_mut());
            if matches!(touch.phase, winit::event::TouchPhase::Ended | winit::event::TouchPhase::Cancelled) {
                core.position_owner.step(super::input::PositionEvent::LeftReleased);
            }
            core.dirty = true;
        })
    }
    pub(super) fn drag_ends_due(&mut self) { with_app!(self, |core, app| core.drag_ends_due(&mut app)) }
    pub(super) fn missed(&mut self, missed: crate::window::Missed, paced: bool, stepped: bool) { with_app!(self, |core, app| core.missed(&mut app, missed, paced, stepped)) }
    #[cfg(test)]
    pub(super) fn missed_at(&mut self, missed: crate::window::Missed, paced: bool, stepped: bool, now: Instant) { with_app!(self, |core, app| core.missed_at(&mut app, missed, paced, stepped, now)) }
    pub(super) fn acquire_missed(&mut self, missed: crate::window::Missed, paced: bool, prewarm: bool, built: bool) {
        with_app!(self, |core, app| core.acquire_missed(&mut app, missed, paced, prewarm, built))
    }
    pub(super) fn apply_wake(&mut self, woken: bool, updates: Vec<Update<T>>) {
        let queued = !updates.is_empty();
        let mut updated = false;
        for f in updates { updated |= self.rt.update_if(f); }
        with_app!(self, |core, app| core.apply_wake_drained(&mut app, woken, queued, updated))
    }
    pub(super) fn step_frame(&mut self, at: Instant, prewarm: bool) -> (bool, f64) {
        with_app!(self, |core, app| super::frame::step(&mut app, &mut core.clock, at, prewarm))
    }
    pub(super) fn loop_gate(&mut self, prewarm: bool, first_surface_frame: bool, native_blocking: bool) -> super::frame::LoopGate {
        with_app!(self, |core, app| core.loop_gate(&app, prewarm, first_surface_frame, native_blocking))
    }
    pub(super) fn step_runtime_frame(
        &mut self,
        at: Instant,
        prewarm: bool,
        first_surface_frame: bool,
        native_blocking: bool,
    ) -> super::frame::FrameStep {
        with_app!(self, |core, app| {
            let only_loops = core.loop_gate(&app, prewarm, first_surface_frame, native_blocking).allowed();
            let stepped = super::frame::step_runtime_core(
                &mut app,
                &mut core.clock,
                at,
                prewarm,
                core.runtime_idle,
                core.dirty,
                only_loops,
            );
            core.dirty = false;
            core.idle = super::frame::idle_after(app.rt(), stepped.animating, None);
            core.runtime_idle = !prewarm && core.idle;
            stepped
        })
    }
    pub(super) fn quiet_step_frame(&mut self, presented: &crate::window::Presented, config: &wgpu::SurfaceConfiguration, now: Instant, next_tick: Option<Instant>) -> Option<(bool, f64)> {
        with_app!(self, |core, app| super::frame::quiet_step(&mut app, &mut core.clock, presented, config, now, next_tick))
    }
    pub(super) fn rests_now(&mut self, runtime_idle: bool, dirty: bool) -> bool {
        with_app!(self, |_core, app| super::frame::rests(&app, runtime_idle, dirty))
    }
    pub(super) fn rest_frame(&mut self, frame_time: Instant) -> (bool, f64) {
        with_app!(self, |core, app| super::frame::rest(&mut app, &mut core.clock, frame_time))
    }
    pub(super) fn render_offscreen(&mut self, gpu: &crate::render::Gpu, enc: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, format: wgpu::TextureFormat, size: (u32, u32), dt: f64) -> bool {
        with_app!(self, |core, app| {
            let renderer = core.renderer.as_mut().unwrap();
            super::frame::render_frame(&mut app, OverlayRenderArgs {
                device: &gpu.device, queue: &gpu.queue, encoder: enc, target, format, size, dt, update_ms: 0.0, ui: renderer,
            })
        })
    }
    #[cfg(target_os = "macos")]
    pub(super) fn occluded(&mut self, occluded: bool) { with_app!(self, |core, app| core.occluded(&mut app, occluded)) }
    #[cfg(target_os = "macos")]
    pub(super) fn occluded_at(&mut self, occluded: bool, now: Instant) { with_app!(self, |core, app| core.occluded_at(&mut app, occluded, now)) }
    #[cfg(target_os = "macos")]
    pub(super) fn set_occluded(&mut self, occluded: bool) { with_app!(self, |core, app| core.set_occluded(&mut app, occluded)) }
    #[cfg(target_os = "macos")]
    pub(super) fn sync_occlusion(&mut self) { with_app!(self, |core, app| core.sync_occlusion(&mut app)) }
    #[cfg(target_os = "macos")]
    pub(super) fn left_edge(&mut self, lost: Option<(f32, f32)>, pressed: bool, point: Option<(f32, f32)>) {
        with_app!(self, |core, app| core.left_edge(&mut app, lost, pressed, point))
    }
    #[cfg(target_os = "macos")]
    pub(super) fn native_left(&mut self, pointer: &crate::platform::macos::PointerState, pressed: bool) {
        with_app!(self, |core, app| core.native_left(&mut app, pointer, pressed))
    }
    #[cfg(target_os = "macos")]
    pub(super) fn native_moved(&mut self, pointer: &crate::platform::macos::PointerState, x: f32, y: f32) {
        with_app!(self, |core, app| core.native_moved(&mut app, pointer, x, y))
    }
    #[cfg(target_os = "macos")]
    pub(super) fn turn_position(&mut self, pointer: &crate::platform::macos::PointerState) -> Option<(f32, f32)> {
        with_app!(self, |core, app| core.turn_position(&mut app, pointer))
    }
    #[cfg(target_os = "macos")]
    pub(super) fn observe_pointer(&mut self, x: f32, y: f32) {
        with_app!(self, |core, app| core.observe_pointer(&mut app, x, y))
    }
}

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;
#[cfg(all(test, unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
#[path = "clipboard_tests.rs"]
mod clipboard_tests;
#[cfg(test)]
#[path = "primary_selection_tests.rs"]
mod primary_selection_tests;
