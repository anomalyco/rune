//! Opt-in per-window panic recovery for release and debug builds.
//!
//! When an app opts in via [`App::recover_panics`](crate::App::recover_panics),
//! [`App::recover_panics_with`](crate::App::recover_panics_with), or
//! [`App::on_panic`](crate::App::on_panic) (or their [`WindowSpec`](crate::WindowSpec)
//! forwarders), panics inside that window's `view`, virtual row builders, `poll`, event
//! handlers, or update callbacks are caught with `std::panic::catch_unwind`, leaving the
//! process's installed panic hook untouched unless the app also opts into
//! [`App::capture_panic_location`](crate::App::capture_panic_location).
//!
//! Each window tracks recovery through an explicit state machine ([`RecoveryState`],
//! [`step`]): a caught panic discards the failed build or handler transaction and renders a
//! fallback UI until [`Tx::recover_panic`](crate::Tx::recover_panic) or
//! [`Runtime::recover_panic`](crate::Runtime::recover_panic) clears it. A second panic within
//! [`REPEAT_WINDOW_SECS`] of reloading keeps the fallback latched and marks
//! [`PanicReport::is_repeat`] so a persistently broken view cannot loop.

use std::any::Any;
use std::fmt::{self, Write as _};
use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::color::{Color, oklch, oklcha};
use crate::el::{El, Tx, TxHandler, col, el, row, text};
use crate::machine::Effects;
use crate::tok::TextStyle;

use super::{Action, AppDriver, CommitWhy, Env, RuntimeCore, selectable};

mod boundary;
#[doc(hidden)] pub mod location;
pub use boundary::panic_boundary;
#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use location::in_recovery_scope;
#[doc(hidden)] pub use location::{
    LocationScopeGuard, RecoveryScopeGuard, format_panic_context, take_captured_location,
};
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use location::{hook_install_attempts_on_this_thread, record_location_for_test, record_location_into_active_slot_for_test};

/// Window (in unscaled runtime clock seconds) after a recovery attempt during which a second
/// panic is flagged as a rapid repeat ([`PanicReport::is_repeat`]) so the fallback stays
/// latched instead of looping.
#[doc(hidden)] pub const REPEAT_WINDOW_SECS: f64 = 5.0;
/// Which part of a window's turn panicked when opt-in panic recovery caught it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanicPhase {
    /// Inside the app's `view` function or a virtual row builder (`build_tree` / remount).
    View,
    /// Inside `AppSpec::poll`.
    Poll,
    /// Inside an element or window input/lifecycle handler (`on_press`, `on_key`, `on_drag`,
    /// `on_mount`, `on_unmount`, `on_focus`, `on_visibility`, `on_modifiers`, `on_ime`, etc.).
    Handler,
    /// Inside `Runtime::update` / `AppHandle::update` or a window lifecycle callback
    /// (`on_ready`, `on_close`, `on_rest`, `on_window_geometry`, etc.).
    Update,
}

impl PanicPhase {
    /// Short lowercase label for logs and [`PanicReport::details`].
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::View => "view",
            Self::Poll => "poll",
            Self::Handler => "handler",
            Self::Update => "update",
        }
    }
}

impl fmt::Display for PanicPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Cold heap-boxed strings carried by [`PanicReport`] so [`PanicReport`] stays within its
/// 32-byte size budget.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PanicDetails {
    message: Box<str>,
    location: Option<Box<str>>,
    context: Option<Box<str>>,
}

/// Details of a panic caught in a window with opt-in panic recovery enabled.
///
/// The process's installed panic hook still runs before Rune catches the unwind, so apps that
/// log backtraces or panic locations from their own hook continue to receive them unchanged.
/// Opt into [`App::capture_panic_location`](crate::App::capture_panic_location) to also populate
/// [`Self::location`] via a lazily chained panic hook (forwarding unconditionally to the previous
/// hook).
#[derive(Clone, Debug, PartialEq)]
pub struct PanicReport {
    #[doc(hidden)] pub phase: PanicPhase,
    #[doc(hidden)] pub repeat: bool,
    count: u32,
    clock: f64,
    details: Box<PanicDetails>,
}

const _: () = assert!(std::mem::size_of::<PanicReport>() <= 32);

impl PanicReport {
    #[doc(hidden)] pub fn with_meta(
        phase: PanicPhase,
        message: String,
        count: u32,
        repeat: bool,
        clock: f64,
        location: Option<String>,
        context: Option<String>,
    ) -> Self {
        let location = location.filter(|s| !s.is_empty()).map(String::into_boxed_str);
        let context = context.filter(|s| !s.is_empty()).map(String::into_boxed_str);
        Self {
            phase,
            repeat,
            count,
            clock,
            details: Box::new(PanicDetails {
                message: message.into_boxed_str(),
                location,
                context,
            }),
        }
    }

    /// Which phase of the window's turn panicked.
    pub fn phase(&self) -> PanicPhase {
        self.phase
    }

    /// Message carried by the panic payload (`&'static str` or `String`, or
    /// `"<non-string panic>"` for custom payloads).
    pub fn message(&self) -> &str {
        &self.details.message
    }

    /// Source location (`file:line:col`) of the panic when known (populated on native targets
    /// when opted into [`App::capture_panic_location`](crate::App::capture_panic_location), or on
    /// `wasm32` from the web panic hook).
    pub fn location(&self) -> Option<&str> {
        self.details.location.as_deref()
    }

    /// Optional window, view, or element key/path context where the panic was caught when known
    /// (for example `"window=editor"`, `"element=save-btn"`, or
    /// `"window=editor, element=toolbar/save-btn"`).
    pub fn context(&self) -> Option<&str> {
        self.details.context.as_deref()
    }

    /// Number of panics caught in this recovery episode (1 on the first panic, incrementing on
    /// rapid repeat panics within the repeat window).
    pub fn count(&self) -> u32 {
        self.count
    }

    /// `true` when a second panic happened soon after reloading, indicating a persistent error
    /// where the fallback should stay visible instead of auto-retrying.
    pub fn is_repeat(&self) -> bool {
        self.repeat
    }

    /// Unscaled runtime clock (seconds) when the panic was caught.
    pub fn clock(&self) -> f64 {
        self.clock
    }

    /// Human-readable one-line summary suitable for display or copying to the clipboard.
    pub fn details(&self) -> String {
        let mut out = format!("[{}] {}", self.phase, self.details.message);
        if let Some(ctx) = self.details.context.as_deref() {
            out.push_str(" (");
            out.push_str(ctx);
            out.push(')');
        }
        if let Some(loc) = self.details.location.as_deref() {
            out.push_str(" at ");
            out.push_str(loc);
        }
        if self.count > 1 {
            write!(&mut out, " (repeated {}x)", self.count).ok();
        }
        out
    }
}

/// Extracts a readable message from a caught panic payload.
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "<non-string panic>".to_owned()
    }
}

/// Explicit per-window recovery state machine.
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum RecoveryState {
    /// Normal rendering with no recent panic.
    #[default]
    Healthy,
    /// A panic was caught and this window is rendering its fallback UI until recovered.
    Panicked { report: Box<PanicReport> },
    /// Recovery was requested at `recovered_at` after `prior_count` panics; a second panic
    /// before `recovered_at + REPEAT_WINDOW_SECS` marks `PanicReport::is_repeat`.
    Recovering { recovered_at: f64, prior_count: u32 },
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<RecoveryState>() <= 24);

/// Events driving [`step`].
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub enum RecoveryEvent {
    Panicked {
        phase: PanicPhase,
        message: String,
        location: Option<String>,
        context: Option<String>,
        now: f64,
    },
    Recover { now: f64 },
    HealthyBuild { now: f64 },
}

/// Effects returned by [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum RecoveryEffect {
    /// Notify the app's `on_panic` hook (if registered).
    NotifyApp,
    /// Clear the memo cache and mark the window dirty so the next commit rebuilds.
    Rebuild,
}

/// Pure transition function for per-window panic recovery.
#[doc(hidden)] pub fn step(state: &mut RecoveryState, event: RecoveryEvent) -> Effects<RecoveryEffect> {
    match (std::mem::take(state), event) {
        (RecoveryState::Healthy, RecoveryEvent::Panicked { phase, message, location, context, now }) => {
            *state = RecoveryState::Panicked {
                report: Box::new(PanicReport::with_meta(phase, message, 1, false, now, location, context)),
            };
            Effects::two(RecoveryEffect::NotifyApp, RecoveryEffect::Rebuild)
        }
        (
            RecoveryState::Recovering { recovered_at, prior_count },
            RecoveryEvent::Panicked { phase, message, location, context, now },
        ) => {
            let within_window = now - recovered_at < REPEAT_WINDOW_SECS;
            let (count, repeat) = if within_window {
                (prior_count.saturating_add(1), true)
            } else {
                (1, false)
            };
            *state = RecoveryState::Panicked {
                report: Box::new(PanicReport::with_meta(phase, message, count, repeat, now, location, context)),
            };
            Effects::two(RecoveryEffect::NotifyApp, RecoveryEffect::Rebuild)
        }
        (
            RecoveryState::Panicked { report },
            RecoveryEvent::Panicked { phase, message, location, context, now },
        ) => {
            let count = report.count.saturating_add(1);
            *state = RecoveryState::Panicked {
                report: Box::new(PanicReport::with_meta(phase, message, count, true, now, location, context)),
            };
            Effects::two(RecoveryEffect::NotifyApp, RecoveryEffect::Rebuild)
        }
        (RecoveryState::Panicked { report }, RecoveryEvent::Recover { now }) => {
            *state = RecoveryState::Recovering {
                recovered_at: now,
                prior_count: report.count,
            };
            Effects::one(RecoveryEffect::Rebuild)
        }
        (RecoveryState::Recovering { recovered_at, prior_count }, RecoveryEvent::HealthyBuild { now }) => {
            if now - recovered_at >= REPEAT_WINDOW_SECS {
                *state = RecoveryState::Healthy;
            } else {
                *state = RecoveryState::Recovering { recovered_at, prior_count };
            }
            Effects::none()
        }
        (prev, _) => {
            *state = prev;
            Effects::none()
        }
    }
}

/// Per-window panic recovery state owned by [`super::commit::CommitState`].
#[derive(Default)]
#[doc(hidden)] pub struct PanicRecovery {
    #[doc(hidden)] pub state: RecoveryState,
    cold: Option<Box<boundary::PanicRecoveryCold>>,
    flags: u8,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<PanicRecovery>() <= 40);

impl PanicRecovery {
    const FLAG_ENABLED: u8 = 1 << 0;
    const FLAG_IN_HOOK: u8 = 1 << 1;
    const FLAG_CAUGHT_IN_FRAME: u8 = 1 << 2;
    const FLAG_CAPTURE_LOCATION: u8 = 1 << 3;
    const FLAG_NEEDS_TEARDOWN: u8 = 1 << 4;
    const FLAG_IN_TEARDOWN: u8 = 1 << 5;

    #[inline]
    fn set_flag(&mut self, bit: u8, on: bool) {
        if on {
            self.flags |= bit;
        } else {
            self.flags &= !bit;
        }
    }

    #[inline]
    #[doc(hidden)] pub fn enabled(&self) -> bool {
        self.flags & Self::FLAG_ENABLED != 0
    }

    #[inline]
    #[doc(hidden)] pub fn set_enabled(&mut self, enabled: bool) {
        self.set_flag(Self::FLAG_ENABLED, enabled);
    }

    #[inline]
    #[doc(hidden)] pub fn capture_location(&self) -> bool {
        self.flags & Self::FLAG_CAPTURE_LOCATION != 0
    }

    #[inline]
    #[doc(hidden)] pub fn set_capture_location(&mut self, enabled: bool) {
        self.set_flag(Self::FLAG_CAPTURE_LOCATION, enabled);
    }

    #[inline]
    fn in_hook(&self) -> bool {
        self.flags & Self::FLAG_IN_HOOK != 0
    }

    #[inline]
    fn set_in_hook(&mut self, on: bool) {
        self.set_flag(Self::FLAG_IN_HOOK, on);
    }

    #[inline] #[doc(hidden)] pub fn in_teardown(&self) -> bool { self.flags & Self::FLAG_IN_TEARDOWN != 0 }
    #[inline] fn set_in_teardown(&mut self, on: bool) { self.set_flag(Self::FLAG_IN_TEARDOWN, on); }
    #[inline]
    fn take_pending_teardown(&mut self) -> bool {
        let pending = self.flags & Self::FLAG_NEEDS_TEARDOWN != 0;
        self.set_flag(Self::FLAG_NEEDS_TEARDOWN, false);
        pending
    }

    #[inline]
    #[doc(hidden)] pub fn is_panicked(&self) -> bool {
        matches!(self.state, RecoveryState::Panicked { .. })
    }

    #[inline]
    #[doc(hidden)] pub fn report(&self) -> Option<&PanicReport> {
        match &self.state {
            RecoveryState::Panicked { report } => Some(report.as_ref()),
            _ => None,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn caught_in_frame(&self) -> bool {
        self.flags & Self::FLAG_CAUGHT_IN_FRAME != 0
    }

    #[inline]
    #[doc(hidden)] pub fn clear_caught_in_frame(&mut self) {
        self.set_flag(Self::FLAG_CAUGHT_IN_FRAME, false);
    }

    /// Records a panic during view measurement, deferring `on_panic` until `commit` regains
    /// `&mut dyn AppDriver`.
    #[doc(hidden)] pub fn note_view_panic(
        &mut self,
        message: String,
        location: Option<String>,
        context: Option<String>,
        now: f64,
    ) -> PanicReport {
        self.set_flag(Self::FLAG_CAUGHT_IN_FRAME, true);
        self.set_flag(Self::FLAG_NEEDS_TEARDOWN, true);
        let effects = step(
            &mut self.state,
            RecoveryEvent::Panicked {
                phase: PanicPhase::View,
                message,
                location,
                context,
                now,
            },
        );
        let report = self.report().expect("Panicked state holds a report").clone();
        if effects.into_iter().any(|e| e == RecoveryEffect::NotifyApp) {
            self.push_pending_notify(report.clone());
        }
        report
    }

    /// Notes a clean non-fallback view build so `Recovering` clears once the repeat window
    /// has elapsed.
    #[doc(hidden)] pub fn note_healthy_build(&mut self, now: f64) {
        let _ = step(&mut self.state, RecoveryEvent::HealthyBuild { now });
    }
}

/// Built-in plain fallback UI rendered when a window with panic recovery enabled catches a
/// panic and has no custom fallback view (or when the custom fallback view itself panics).
#[doc(hidden)] pub fn default_fallback_view(report: &PanicReport, env: Env) -> El {
    let dark = env.system_dark;
    let bg = if dark { oklch(0.19, 0.005, 260.0) } else { oklch(0.97, 0.003, 260.0) };
    let card = if dark { oklch(0.24, 0.006, 260.0) } else { Color::WHITE };
    let border = if dark { oklcha(1.0, 0.0, 0.0, 0.12) } else { oklcha(0.0, 0.0, 0.0, 0.12) };
    let fg = if dark { oklch(0.95, 0.004, 260.0) } else { oklch(0.18, 0.006, 260.0) };
    let muted = if dark { oklch(0.75, 0.008, 260.0) } else { oklch(0.48, 0.008, 260.0) };
    let primary_bg = if dark { oklch(0.94, 0.004, 260.0) } else { oklch(0.20, 0.006, 260.0) };
    let primary_fg = if dark { oklch(0.16, 0.005, 260.0) } else { Color::WHITE };
    let secondary_bg = if dark { oklcha(1.0, 0.0, 0.0, 0.08) } else { oklcha(0.0, 0.0, 0.0, 0.06) };

    let heading = if report.is_repeat() {
        "Something keeps going wrong in this window"
    } else {
        "Something went wrong in this window"
    };
    let details = report.details();
    let copy_details = details.clone();
    let mut details_el = text(details)
        .key("rune-panic-details")
        .font(TextStyle::new(13.0, 400.0).mono())
        .color(muted)
        .wrap();
    details_el.set_selectable_if_hooked();

    col()
        .key("rune-panic-fallback")
        .w_full()
        .h_full()
        .center()
        .padding(24.0)
        .fill(bg)
        .child(
            col()
                .key("rune-panic-card")
                .max_w(480.0)
                .padding(20.0)
                .gap(12.0)
                .fill(card)
                .radius(10.0)
                .border(1.0, border)
                .child(
                    text(heading)
                        .key("rune-panic-heading")
                        .font(TextStyle::new(16.0, 600.0))
                        .color(fg)
                        .wrap(),
                )
                .child(details_el)
                .child(
                    row()
                        .key("rune-panic-actions")
                        .gap(8.0)
                        .child(
                            el()
                                .key("rune-panic-reload")
                                .role("button").focusable(true).press_on_return().tab_always(true)
                                .px(14.0)
                                .py(8.0)
                                .radius(6.0)
                                .fill(primary_bg)
                                .on_press(TxHandler::any(|tx| { tx.instant(); tx.recover_panic(); }))
                                .child(
                                    text("Reload")
                                        .font(TextStyle::new(13.0, 600.0))
                                        .color(primary_fg),
                                ),
                        )
                        .child(
                            el()
                                .key("rune-panic-copy")
                                .role("button").focusable(true).press_on_return().tab_always(true)
                                .px(14.0)
                                .py(8.0)
                                .radius(6.0)
                                .fill(secondary_bg)
                                .border(1.0, border)
                                .on_press(TxHandler::any(move |tx| tx.copy_if_registered(copy_details.clone())))
                                .child(
                                    text("Copy details")
                                        .font(TextStyle::new(13.0, 500.0))
                                        .color(fg),
                                ),
                        ),
                ),
        )
}

impl RuntimeCore {
    #[inline]
    #[doc(hidden)] pub fn panic_recovery_enabled(&self) -> bool {
        self.commit.panic.enabled()
    }

    #[inline]
    #[doc(hidden)] pub fn panic_location_capture_enabled(&self) -> bool {
        self.commit.panic.enabled() && self.commit.panic.capture_location()
    }

    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn set_panic_recovery_enabled(&mut self, enabled: bool) {
        self.commit.panic.set_enabled(enabled);
    }

    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn set_panic_location_capture_enabled(&mut self, enabled: bool) {
        self.commit.panic.set_capture_location(enabled);
    }

    #[inline]
    #[doc(hidden)] pub fn is_panicked(&self) -> bool {
        self.commit.panic.is_panicked()
    }

    #[inline]
    #[doc(hidden)] pub fn panic_report(&self) -> Option<&PanicReport> {
        self.commit.panic.report()
    }

    /// Programmatically clears a window's panicked state so the next commit rebuilds the app's
    /// view from a fresh memo cache.
    #[doc(hidden)] pub fn recover_panic(&mut self) {
        let now = self.now_clock();
        self.recover_panic_at(now);
    }

    #[doc(hidden)] pub fn recover_panic_at(&mut self, now: f64) {
        // Prevent an `on_panic` callback that unconditionally calls `tx.recover_panic()` from
        // spinning in an automatic retry loop when a repeat panic has already happened.
        if self.commit.panic.in_hook() && self.commit.panic.report().is_some_and(PanicReport::is_repeat) {
            return;
        }
        let effects = step(&mut self.commit.panic.state, RecoveryEvent::Recover { now });
        for effect in effects {
            if effect == RecoveryEffect::Rebuild {
                self.commit.panic.clear_boundaries();
                self.commit.clear_memo(&mut self.tree, &mut self.scene);
                self.commit.request_reveal_settle();
                self.commit.dirty = true;
                self.frame.set_poll_capped(false);
            }
        }
    }

    /// Handles a panic caught outside `measure_view` (poll, event handler, or update callback):
    /// advances the recovery state machine, clears memo cache, marks dirty, and notifies
    /// `App::on_panic` safely inside its own `catch_unwind`.
    #[doc(hidden)] pub fn handle_caught_panic(&mut self, app: &mut dyn AppDriver, phase: PanicPhase, payload: Box<dyn Any + Send>) {
        self.handle_caught_panic_in(app, phase, None, payload);
    }

    /// Like [`Self::handle_caught_panic`], attaching optional element key/path context alongside
    /// the window key (if any) and any opt-in captured source location.
    #[doc(hidden)] pub fn handle_caught_panic_in(
        &mut self,
        app: &mut dyn AppDriver,
        phase: PanicPhase,
        element_context: Option<&str>,
        payload: Box<dyn Any + Send>,
    ) {
        let message = panic_message(&*payload);
        let location = take_captured_location(self.panic_location_capture_enabled());
        let context = format_panic_context(self.window_key(), element_context);
        let now = self.now_clock();
        self.commit.panic.set_flag(PanicRecovery::FLAG_CAUGHT_IN_FRAME, true);
        self.teardown_on_caught_panic(app);
        let effects = step(
            &mut self.commit.panic.state,
            RecoveryEvent::Panicked {
                phase,
                message,
                location,
                context,
                now,
            },
        );
        let mut notify = false;
        for effect in effects {
            match effect {
                RecoveryEffect::NotifyApp => notify = true,
                RecoveryEffect::Rebuild => {
                    self.commit.clear_memo(&mut self.tree, &mut self.scene);
                    self.commit.request_reveal_settle();
                    self.commit.dirty = true;
                }
            }
        }
        if notify && let Some(report) = self.commit.panic.report().cloned() {
            self.invoke_on_panic(app, &report);
        }
    }

    /// Tears down transient input, IME, drag, selection, interactive keyboard, and pop-up state
    /// after a caught panic so nothing stays latched behind the fallback view.
    fn teardown_on_caught_panic(&mut self, app: &mut dyn AppDriver) {
        if self.commit.panic.in_teardown() { return; }
        self.commit.panic.set_flag(PanicRecovery::FLAG_NEEDS_TEARDOWN, false);
        self.commit.panic.set_in_teardown(true);
        self.kbd.clear_held();
        self.disarm_space_for_pointer(None);
        self.cancel_pending_keymap();
        self.cancel_pending_pastes();
        self.finish_touch_keyboard_dismiss(true);
        self.drop_drag_out_request();
        self.select_step(selectable::phase::Event::Release);
        self.edit.clear_input_click();
        self.stop_drag_edge_scroll();
        self.clear_pointer_for_stage();
        let was_app_composing = self.edit.app_ime_composing();
        let had_empty_ime = std::mem::take(&mut self.edit.ime_empty_preedit);
        let had_field_composing = self.focused_input().is_some_and(|i| i.edit.is_composing());
        let _ = self.edit.step_app_ime(&crate::Ime::Disabled);
        self.edit.app_ime_owner = None;
        self.kbd.clear_ime_key_up();
        let mut dropped_ime = false;
        self.frame.queue.retain(|action| {
            let is_ime = matches!(
                action,
                Action::Ime(_)
                    | Action::FinishIme { .. }
                    | Action::KeyboardEdit { .. }
                    | Action::KeyboardClosed(_)
                    | Action::Key { ime_commit: true, .. }
            );
            dropped_ime |= is_ime;
            !is_ime
        });
        if was_app_composing || had_empty_ime || dropped_ime || had_field_composing {
            self.edit.ime_reset = true;
            self.edit.composition_gen = self.edit.composition_gen.wrapping_add(1);
        }
        self.clear_popup_fallback();
        if !self.host.popups.is_empty() {
            let _scope = RecoveryScopeGuard::enter();
            for _ in 0..64 {
                let (this, driver) = (&mut *self, &mut *app);
                if catch_unwind(AssertUnwindSafe(|| this.cancel_popups(driver))).is_ok() { break; }
                self.clear_popup_fallback();
            }
            if !self.host.popups.is_empty() { self.host.popups = Default::default(); }
        }
        self.commit.panic.set_in_teardown(false);
    }

    /// Runs any deferred view-panic teardown and delivers a deferred `on_panic` notification
    /// recorded during `measure_view` once `commit` has `&mut dyn AppDriver` again.
    #[doc(hidden)] pub fn flush_pending_panic_hook(&mut self, app: &mut dyn AppDriver) {
        if self.commit.panic.take_pending_teardown() {
            self.teardown_on_caught_panic(app);
        }
        for report in self.commit.panic.take_pending_notifies() {
            self.invoke_on_panic(app, &report);
        }
    }

    /// Invokes the app's `on_panic` callback (if registered) inside `catch_unwind`, dropping
    /// its `Tx` if the hook itself panics.
    #[doc(hidden)] pub fn invoke_on_panic(&mut self, app: &mut dyn AppDriver, report: &PanicReport) {
        if !app.has_on_panic() || self.commit.panic.in_hook() {
            return;
        }
        self.commit.panic.set_in_hook(true);
        let mut one = self.transaction(app);
        let _scope = RecoveryScopeGuard::enter();
        let ok = catch_unwind(AssertUnwindSafe(|| app.on_panic(report, &mut one))).is_ok();
        if ok {
            self.latch_requests(app, &mut one);
            super::merge(&mut self.frame.pending, one);
            self.commit.dirty = true;
        }
        self.commit.panic.set_in_hook(false);
    }

    /// Runs `app.poll(clock, one)`, catching panics when panic recovery is enabled.
    /// Returns `Some(changed)` on normal return, or `None` when a panic was caught.
    #[doc(hidden)] pub fn run_poll_step(
        &mut self,
        app: &mut dyn AppDriver,
        clock: f64,
        one: &mut Tx,
        _record_on_frame: bool,
    ) -> Option<bool> {
        if self.is_panicked() {
            return Some(false);
        }
        let _wd_phase = crate::runtime::watchdog::enter_phase(crate::runtime::watchdog::UiPhase::Poll);
        let commit_gen = self.commit.commit_gen();
        let res = if !self.panic_recovery_enabled() {
            let changed = crate::runtime::tooling_hooks::timed("poll", || Self::invoke_poll_with_shared_popups(app, commit_gen, clock, one));
            Some(self.frame.record_poll(changed))
        } else {
            let _loc = LocationScopeGuard::enter(self.panic_location_capture_enabled());
            match catch_unwind(AssertUnwindSafe(|| crate::runtime::tooling_hooks::timed("poll", || Self::invoke_poll_with_shared_popups(app, commit_gen, clock, one)))) {
                Ok(changed) => Some(self.frame.record_poll(changed)),
                Err(payload) => {
                    self.handle_caught_panic(app, PanicPhase::Poll, payload);
                    None
                }
            }
        };
        if res != Some(false) { self.commit.note_state_mutated(); }
        res
    }

    /// Runs a handler closure on `out`, catching panics when panic recovery is enabled and
    /// restoring `out` to its pre-call snapshot if the closure unwinds.
    #[doc(hidden)] pub fn run_guarded_handler(
        &mut self,
        app: &mut dyn AppDriver,
        out: &mut Tx,
        f: impl FnOnce(&mut Self, &mut dyn AppDriver, &mut Tx),
    ) -> bool {
        let _wd_phase = crate::runtime::watchdog::enter_phase(crate::runtime::watchdog::UiPhase::Handler);
        if !self.panic_recovery_enabled() {
            f(self, app, out);
            return true;
        }
        let saved = out.clone();
        let _loc = LocationScopeGuard::enter(self.panic_location_capture_enabled());
        match catch_unwind(AssertUnwindSafe(|| f(self, app, out))) {
            Ok(()) => true,
            Err(payload) => {
                *out = saved;
                self.handle_caught_panic(app, PanicPhase::Handler, payload);
                false
            }
        }
    }

    /// Helper used by `frame_step` to run the initial `poll` with panic recovery support.
    #[doc(hidden)] pub fn run_frame_poll(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        frame_had_input: bool,
        ran: &mut bool,
        ran_shared: &mut bool,
        why: &mut u16,
    ) {
        if self.is_panicked() {
            return;
        }
        tx.request_poll = false;
        let mut one = self.transaction(app);
        one.input_waiting = frame_had_input;
        match self.run_poll_step(app, self.clock, &mut one, true) {
            Some(changed) => {
                if changed {
                    *ran = true;
                    if !one.stays_local() { *ran_shared = true; }
                    *why |= CommitWhy::POLL;
                    self.commit.watch.meter.poll();
                }
                super::merge(tx, one);
            }
            None => {
                // Poll panicked: drop `one` and commit the fallback UI this frame.
                *ran = true;
                *ran_shared = true;
                *why |= CommitWhy::DIRTY;
            }
        }
    }
}
