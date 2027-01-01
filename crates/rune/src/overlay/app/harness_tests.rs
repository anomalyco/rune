//! Thin typed `#[cfg(test)]` wrapper around [`OverlayCore`] and `Runtime<T>` so unit tests can
//! inspect `rt.state`, `compositor`, and `OverlayCore` fields directly while exercising the real
//! non-generic [`OverlayCore`] methods.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Weak};
use std::time::Duration;

use super::host::build_parts;
use super::{
    AfterCommittedSlot, AfterHiddenSlot, AfterPresentedSlot, AppOverlayDefaults, OverlayApp,
    OverlayDefaults, TypedOverlayApp, close_shared_updates, drain_shared_updates, notify_callback,
    impl_overlay_app, run_setup_hook,
};
use crate::OverlaySpec;
use crate::compose::Compositor;
use crate::el::Tx;
use crate::overlay::frame::{self, OverlayRenderArgs};
use crate::overlay::requests::Update;
use crate::overlay::{
    Availability, OverlayCore, OverlayHandle, Shared, lifetime, pointer_inject, presence,
};
use crate::runtime::{AppDriver, Runtime, RuntimeCore, Waker};
use crate::time::Instant;
use crate::app::AppSpec;
use crate::window::DriverBridge;

pub(crate) struct Overlay<T: 'static> {
    pub(in crate::overlay) core: OverlayCore,
    pub(in crate::overlay) rt: Runtime<T>,
    pub(in crate::overlay) compositor: Option<Box<dyn Compositor<T>>>,
    pub(in crate::overlay) setup: Option<fn(&mut T, Waker)>,
    pub(in crate::overlay) on_availability: Option<fn(&mut T, Availability, &mut Tx)>,
    pub(in crate::overlay) on_outside_press: Option<fn(&mut T, crate::PointerButton, &mut Tx)>,
    pub(in crate::overlay) on_outside_press_detail: Option<fn(&mut T, crate::OutsidePress, &mut Tx)>,
    pub(in crate::overlay) on_placement: Option<fn(&mut T, crate::ResolvedPlacement, &mut Tx)>,
    pub(in crate::overlay) on_displays: Option<fn(&mut T, &crate::DisplayEvent, &[crate::Display], &mut Tx)>,
    pub(in crate::overlay) on_active_space: Option<fn(&mut T, &mut Tx)>,
    pub(in crate::overlay) on_frame_drawn: Option<crate::frame::encoded::OnFrameDrawn<T>>,
    pub(in crate::overlay) shared: Arc<Shared<T>>,
    pub(in crate::overlay) after_hidden_slot: AfterHiddenSlot<T>,
    pub(in crate::overlay) after_presented_slot: AfterPresentedSlot<T>,
    pub(in crate::overlay) after_committed_slot: AfterCommittedSlot<T>,
}

impl<T: 'static> std::ops::Deref for Overlay<T> {
    type Target = OverlayCore;
    fn deref(&self) -> &OverlayCore {
        &self.core
    }
}

impl<T: 'static> std::ops::DerefMut for Overlay<T> {
    fn deref_mut(&mut self) -> &mut OverlayCore {
        &mut self.core
    }
}

struct BorrowOverlayApp<'a, T: 'static> {
    rt: &'a mut Runtime<T>,
    compositor: &'a mut Option<Box<dyn Compositor<T>>>,
    setup: &'a mut Option<fn(&mut T, Waker)>,
    on_availability: Option<fn(&mut T, Availability, &mut Tx)>,
    on_outside_press: Option<fn(&mut T, crate::PointerButton, &mut Tx)>,
    on_outside_press_detail: Option<fn(&mut T, crate::OutsidePress, &mut Tx)>,
    on_placement: Option<fn(&mut T, crate::ResolvedPlacement, &mut Tx)>,
    on_displays: Option<fn(&mut T, &crate::DisplayEvent, &[crate::Display], &mut Tx)>,
    on_active_space: Option<fn(&mut T, &mut Tx)>,
    on_frame_drawn: &'a mut Option<crate::frame::encoded::OnFrameDrawn<T>>,
    shared: &'a Arc<Shared<T>>,
    after_hidden_slot: &'a mut AfterHiddenSlot<T>,
    after_presented_slot: &'a mut AfterPresentedSlot<T>,
    after_committed_slot: &'a mut AfterCommittedSlot<T>,
    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    scenes: &'static [(&'static str, fn(&mut T))],
}

impl_overlay_app!(BorrowOverlayApp<'_, T>, *);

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
            on_outside_press_detail: $self.on_outside_press_detail,
            on_placement: $self.on_placement,
            on_displays: $self.on_displays,
            on_active_space: $self.on_active_space,
            on_frame_drawn: &mut $self.on_frame_drawn,
            shared: &$self.shared,
            after_hidden_slot: &mut $self.after_hidden_slot,
            after_presented_slot: &mut $self.after_presented_slot,
            after_committed_slot: &mut $self.after_committed_slot,
            scenes: &[],
        };
        $body
    }};
}

macro_rules! forward_core_app {
    ($($(#[$meta:meta])* fn $name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)?;)*) => {
        $(
            $(#[$meta])*
            pub(in crate::overlay) fn $name(&mut self, $($arg: $ty),*) $(-> $ret)? {
                with_app!(self, |core, app| core.$name(&mut app $(, $arg)*))
            }
        )*
    };
}

macro_rules! forward_core_rt_mut {
    ($($(#[$meta:meta])* fn $name:ident($($arg:ident: $ty:ty),* $(,)?);)*) => {
        $(
            $(#[$meta])*
            pub(in crate::overlay) fn $name(&mut self, $($arg: $ty),*) {
                self.core.$name(self.rt.core_mut() $(, $arg)*);
            }
        )*
    };
}

impl<T: 'static> Overlay<T> {
    pub(in crate::overlay) fn new<S: 'static>(
        spec: OverlaySpec<T>,
        state: T,
        app: &AppSpec<S>,
    ) -> (Self, OverlayHandle<T>) {
        let defaults = OverlayDefaults::bare_from_spec(app, AppOverlayDefaults::default());
        let (shared, handle) = OverlayHandle::<T>::pending();
        let (core, typed, _) = build_parts(spec, state, &defaults, shared);
        let TypedOverlayApp {
            rt,
            compositor,
            setup,
            on_availability,
            on_outside_press,
            on_outside_press_detail,
            on_placement,
            on_displays,
            on_active_space,
            on_frame_drawn,
            shared,
            after_hidden_slot,
            after_presented_slot,
            after_committed_slot,
            ..
        } = typed;
        (
            Overlay {
                core,
                rt,
                compositor,
                setup,
                on_availability,
                on_outside_press,
                on_outside_press_detail,
                on_placement,
                on_displays,
                on_active_space,
                on_frame_drawn,
                shared,
                after_hidden_slot,
                after_presented_slot,
                after_committed_slot,
            },
            handle,
        )
    }

    forward_core_app! {
        fn deliver_outside_press(button: crate::PointerButton);
        fn connect(wake: Waker, frame_wake: Waker, slot_wake: Waker, gpu: Rc<RefCell<Weak<crate::render::Gpu>>>);
        #[cfg(target_os = "macos")]
        fn warm();
        fn warm_offscreen(size: (u32, u32));
        fn advance();
        #[cfg(target_os = "macos")]
        fn advance_at(now: Instant);
        fn wake_due(now: Instant);
        fn hide();
        fn hide_for_suspend();
        fn file_dialog_due() -> bool;
        fn open_popup();
        fn apply_window_focus(focused: bool);
        fn apply_key_modifier_state(state: crate::KeyModifierState) -> bool;
        fn open_file_dialog() -> bool;
        fn refuse_hidden_file_dialog() -> bool;
        fn ready(showing: bool);
        fn fail(reason: String);
        fn set_availability_notify(a: Availability) -> bool;
        fn surface_refused(reason: String);
        fn poll_terminal_gpu_loss() -> bool;
        fn poll_device_for_terminal_loss() -> bool;
        fn note_frame_texture_released();
        fn layer_closed(reason: Option<&str>);
        fn layer_output_gone();
        fn drop_hidden_images();
        fn hide_fading(fade: Duration);
        fn presence_due(now: Instant);
        fn after_hidden_new_turn();
        fn poll_after_hidden();
        fn cancel_after_hidden();
        fn close_after_hidden();
        fn record_overlay_presented(ids: Vec<u64>, wait: Option<crate::frame::after_presented::WaitKind>);
        fn poll_after_presented();
        fn on_layer_frames_done(done_ids: &[u64]);
        fn apply_wayland_presentation_outcomes(outcomes: &[(u64, crate::PresentedOutcome)]);
        fn close_after_presented();
        fn sync_after_committed();
        fn note_overlay_committed(prewarm: bool, ok: bool);
        fn poll_after_committed();
        fn fail_waiting_after_committed();
        fn close_host();
        #[cfg(target_os = "macos")]
        fn refresh_for_reveal_at(now: Instant);
        fn resume_live();
        fn fit_for_show();
        fn apply_scale_factor_changed(scale: f32, work_area: Option<(f32, f32)>);
        fn hidden_input();
        fn dispatch_immediate_keyboard() -> bool;
        fn dispatch_immediate_pointer() -> bool;
        fn left_button(pressed: bool, point: Option<(f32, f32)>);
        fn cursor_moved(x: f32, y: f32);
        fn drain_injected_pointers();
        fn dispatch_pointer(source: pointer_inject::InputSource, event: crate::PointerInput);
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
        fn surface_input(input: crate::platform::layer_shell::Input);
        fn drag_ends_due();
        fn missed(missed: crate::window::Missed, paced: bool, stepped: bool);
        fn missed_at(missed: crate::window::Missed, paced: bool, stepped: bool, now: Instant);
        fn acquire_missed(missed: crate::window::Missed, paced: bool, prewarm: bool, built: bool);
        #[cfg(target_os = "macos")]
        fn occluded(occluded: bool);
        #[cfg(target_os = "macos")]
        fn occluded_at(occluded: bool, now: Instant);
        #[cfg(target_os = "macos")]
        fn set_occluded(occluded: bool);
        #[cfg(target_os = "macos")]
        fn sync_occlusion();
        #[cfg(target_os = "macos")]
        fn left_edge(lost: Option<(f32, f32)>, pressed: bool, point: Option<(f32, f32)>);
        #[cfg(target_os = "macos")]
        fn native_left(pointer: &crate::platform::macos::PointerState, pressed: bool);
        #[cfg(target_os = "macos")]
        fn native_moved(pointer: &crate::platform::macos::PointerState, x: f32, y: f32);
        #[cfg(target_os = "macos")]
        fn turn_position(pointer: &crate::platform::macos::PointerState) -> Option<(f32, f32)>;
        fn observe_pointer(x: f32, y: f32);
    }

    forward_core_rt_mut! {
        fn accent_changed(accent: crate::SystemAccent);
        fn scroll_bars_changed(bars: crate::platform::scroll_bars::SystemScrollBars);
        fn theme_changed(dark: bool);
        fn origin_moved(origin: (f32, f32));
        fn take_window_requests();
        fn settle_before_reveal();
    }

    pub(in crate::overlay) fn wake_deadline(&self) -> Option<Instant> {
        self.core.wake_deadline(self.rt.core())
    }

    pub(in crate::overlay) fn has_active_file_dialog(&self) -> bool {
        self.core.has_active_file_dialog(self.rt.core())
    }

    pub(in crate::overlay) fn open_file_dialog_with<F>(&mut self, show: F) -> bool
    where
        F: FnOnce(
            crate::FileDialogKind,
            bool,
            crate::FileDialogOptions,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::file_dialog::DialogOutcome>>>,
    {
        with_app!(self, |core, app| core.open_file_dialog_with(&mut app, show))
    }

    pub(in crate::overlay) fn draw(&mut self) -> bool {
        with_app!(self, |core, app| core.draw(&mut app, None))
    }

    pub(in crate::overlay) fn note_presented_with(&mut self, now: Instant, low: bool) {
        self.core.note_presented_with(now, low);
    }

    pub(in crate::overlay) fn latch_terminal_loss_latch(
        &mut self,
        kind: crate::render::loss_latch::GpuFailureKind,
        reason: impl Into<String>,
    ) {
        with_app!(self, |core, app| core
            .latch_terminal_loss_latch(&mut app, kind, reason));
    }

    pub(in crate::overlay) fn finish_prepare_output_gone(&mut self, showing: bool) {
        with_app!(self, |core, app| {
            core.finish_prepare(&mut app, showing, lifetime::PrepareOutcome::OutputGone);
        });
    }

    pub(in crate::overlay) fn sync_after_hidden(&mut self) {
        with_app!(self, |core, app| {
            if app.take_after_hidden() {
                core.after_hidden_queued(&mut app);
            }
        });
    }

    pub(in crate::overlay) fn mark_shown_for_test(&mut self) {
        with_app!(self, |core, app| {
            let effects = core.presence.step(presence::Event::Show, core.release);
            core.carry_out(&mut app, effects);
            core.after_hidden_shown(&mut app);
        });
    }

    pub(in crate::overlay) fn sync_after_presented(&mut self) {
        with_app!(self, |core, app| {
            if app.take_after_presented() && core.presence.drawing() {
                core.dirty = true;
                core.release_frame_hold();
            }
        });
    }

    pub(in crate::overlay) fn after_presented_new_turn(&mut self) {
        self.core.after_presented_new_turn();
    }

    pub(in crate::overlay) fn after_committed_new_turn(&mut self) {
        self.core.after_committed_new_turn();
    }

    pub(in crate::overlay) fn is_current_state_committed(&mut self) -> bool {
        with_app!(self, |core, app| core.is_current_state_committed(&app))
    }

    pub(in crate::overlay) fn rearm_wayland_presentation_with(
        &mut self,
        request_feedback: impl FnOnce() -> Option<u64>,
    ) -> Option<u64> {
        self.core.rearm_wayland_presentation_with(request_feedback)
    }

    pub(in crate::overlay) fn unchanged_frame_with_commit(
        &mut self,
        commit_layer: impl FnOnce(&mut OverlayCore),
    ) -> bool {
        self.unchanged_frame_with_commit_flag(true, commit_layer)
    }

    pub(in crate::overlay) fn unchanged_frame_with_commit_flag(
        &mut self,
        force_regions_changed: bool,
        commit_layer: impl FnOnce(&mut OverlayCore),
    ) -> bool {
        with_app!(self, |core, app| core.unchanged_frame_with_commit(
            &mut app,
            force_regions_changed,
            commit_layer
        ))
    }

    pub(in crate::overlay) fn apply_input(&mut self) {
        self.core.apply_input(self.rt.core());
    }

    pub(in crate::overlay) fn touch_event(&mut self, touch: &winit::event::Touch) {
        with_app!(self, |core, app| core.handle_touch(&mut app, touch));
    }

    pub(in crate::overlay) fn apply_wake(&mut self, woken: bool, updates: Vec<Update<T>>) {
        let queued = !updates.is_empty();
        let mut updated = false;
        for f in updates {
            updated |= self.rt.update_if(f);
        }
        with_app!(self, |core, app| core
            .apply_wake_drained(&mut app, woken, queued, updated));
    }

    pub(in crate::overlay) fn apply_poll_wake(&mut self) {
        with_app!(self, |core, app| core.apply_poll_wake(&mut app));
    }

    pub(in crate::overlay) fn step_frame(&mut self, at: Instant, prewarm: bool) -> (bool, f64) {
        with_app!(self, |core, app| frame::step(
            &mut app,
            &mut core.clock,
            at,
            prewarm
        ))
    }

    pub(in crate::overlay) fn loop_gate(
        &mut self,
        prewarm: bool,
        first_surface_frame: bool,
        native_blocking: bool,
    ) -> frame::LoopGate {
        with_app!(self, |core, app| {
            core.loop_gate(&app, prewarm, first_surface_frame, native_blocking)
        })
    }

    pub(in crate::overlay) fn step_runtime_frame(
        &mut self,
        at: Instant,
        prewarm: bool,
        first_surface_frame: bool,
        native_blocking: bool,
    ) -> frame::FrameStep {
        with_app!(self, |core, app| {
            let only_loops = core
                .loop_gate(&app, prewarm, first_surface_frame, native_blocking)
                .allowed();
            let stepped = frame::step_runtime_core(
                &mut app,
                &mut core.clock,
                at,
                prewarm,
                core.runtime_idle,
                core.dirty,
                only_loops,
            );
            core.dirty = false;
            core.idle = frame::idle_after(app.rt(), stepped.animating, None);
            core.runtime_idle = !prewarm && core.idle;
            stepped
        })
    }

    pub(in crate::overlay) fn quiet_step_frame(
        &mut self,
        presented: &crate::window::Presented,
        config: &rune_gpu::SurfaceConfiguration,
        now: Instant,
        next_tick: Option<Instant>,
    ) -> Option<(bool, f64)> {
        with_app!(self, |core, app| {
            frame::quiet_step(&mut app, &mut core.clock, presented, config, now, next_tick)
        })
    }

    pub(in crate::overlay) fn rests_now(&mut self, runtime_idle: bool, dirty: bool) -> bool {
        with_app!(self, |_core, app| frame::rests(&app, runtime_idle, dirty))
    }

    pub(in crate::overlay) fn rest_frame(&mut self, frame_time: Instant) -> (bool, f64) {
        with_app!(self, |core, app| frame::rest(
            &mut app,
            &mut core.clock,
            frame_time
        ))
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::overlay) fn render_offscreen(
        &mut self,
        gpu: &crate::render::Gpu,
        enc: &mut rune_gpu::CommandEncoder,
        target: &rune_gpu::TextureView,
        format: rune_gpu::TextureFormat,
        size: (u32, u32),
        dt: f64,
    ) -> bool {
        with_app!(self, |core, app| {
            let renderer = core.renderer.as_mut().unwrap();
            frame::render_frame(
                &mut app,
                OverlayRenderArgs {
                    device: &gpu.device,
                    queue: &gpu.queue,
                    encoder: enc,
                    target,
                    format,
                    size,
                    dt,
                    update_ms: 0.0,
                    ui: renderer,
                },
            )
        })
    }
}
