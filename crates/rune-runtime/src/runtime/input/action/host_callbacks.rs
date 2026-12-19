//! Accessibility, frame-capture, and `after_presented` action queue helpers and bounded teardown
//! drains on [`RuntimeCore`].
use super::*;
use crate::PointerButton;
use crate::runtime::semantic::{A11yAct, QueuedActionFence};
use crate::frame::capture::{CapturedData, PendingCapture};

macro_rules! queue_a11y_actions {
    (@push $(#[$meta:meta])* $vis:vis fn $name:ident($($arg:ident: $ty:ty),*) => $action:expr) => {
        $(#[$meta])*
        $vis fn $name(&mut self $(, $arg: $ty)*) {
            self.frame.queue.push($action);
        }
    };
    (@fenced $(#[$meta:meta])* $vis:vis fn $name:ident($($arg:ident: $ty:ty),*) => $action:expr) => {
        $(#[$meta])*
        $vis fn $name(&mut self $(, $arg: $ty)*, fence: QueuedActionFence) {
            self.frame.queue.push_a11y($action, fence);
        }
    };
    ($($(#[$meta:meta])* $kind:ident $(#[$vmeta:meta])* $vis:vis fn $name:ident($($args:tt)*) => $action:expr;)*) => {
        $(queue_a11y_actions!(@$kind $(#[$meta])* $(#[$vmeta])* $vis fn $name($($args)*) => $action);)*
    };
}

#[inline(always)]
fn frame_capture_enabled() -> bool {
    cfg!(feature = "hot") || crate::el::used::frame_capture_used()
}

macro_rules! host_callback_queue {
    (
        field: $field:ident, variant: $variant:ident, pending: $pending:ty, result: $result:ty,
        $(guard: $guard:expr,)?
        has_pending: $has_pending:ident, take: $take:ident, answer: $answer:ident, run: $run:ident,
        cancel: $cancel:ident($($carg:ident: $cty:ty),*) => $make_val:expr, msg: $msg:literal,
    ) => {
        #[inline(always)]
        #[doc(hidden)] pub fn $has_pending(&self) -> bool {
            $(if !$guard { return false; })?
            self.host.$field.has_pending()
        }
        #[inline(always)]
        #[doc(hidden)] pub fn $take(&mut self) -> Vec<$pending> {
            $(if !$guard { return Vec::new(); })?
            self.host.$field.take_pending()
        }
        #[inline]
        #[doc(hidden)] pub fn $answer(&mut self, id: u64, result: $result) {
            $(if !$guard { return; })?
            self.frame.queue.push(Action::$variant(id, result));
        }
        #[inline]
        #[doc(hidden)] pub fn $run(
            &mut self,
            app: &mut dyn AppDriver,
            id: u64,
            result: $result,
            one: &mut Tx,
        ) -> bool {
            $(if !$guard { return false; })?
            let Some(f) = self.host.$field.take_callback(id) else {
                return false;
            };
            f(app.states(), result, one);
            true
        }
        #[inline]
        #[doc(hidden)] pub fn $cancel(&mut self, app: &mut dyn AppDriver $(, $carg: $cty)*) {
            $(if !$guard { return; })?
            self.cancel_queued_callbacks(
                app,
                |rt| {
                    for id in rt.host.$field.take_all_unanswered_ids() {
                        rt.frame.queue.push(Action::$variant(id, $make_val));
                    }
                },
                |a| matches!(a, Action::$variant(..)),
                |rt, app, action, one| {
                    let Action::$variant(id, val) = action else {
                        unreachable!()
                    };
                    rt.$run(app, id, val, one);
                },
                |rt| {
                    eprintln!(
                        concat!("rune: ", $msg, " during teardown; dropping {}"),
                        rt.host.$field.len_callbacks()
                    );
                    rt.host.$field.clear();
                },
            );
        }
    };
}

impl RuntimeCore {
    queue_a11y_actions! {
        #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
        push #[doc(hidden)] pub fn queue_a11y(path: String, act: A11yAct) => Action::A11y(path, act);
        fenced #[doc(hidden)] pub fn queue_a11y_fenced(path: String, act: A11yAct) => Action::A11y(path, act);
        #[cfg(any(test, feature = "test-helpers"))]
        push #[doc(hidden)] pub fn queue_a11y_press(path: String) => Action::Press(path, PointerButton::Primary, false, None, 0);
        fenced #[doc(hidden)] pub fn queue_a11y_press_fenced(path: String) => Action::Press(path, PointerButton::Primary, false, None, 0);
        fenced #[doc(hidden)] pub fn queue_a11y_secondary_press_fenced(path: String, ev: PointerEvent) => Action::SecondaryPress(path, ev, 0);
        #[cfg(any(test, feature = "test-helpers"))]
        push #[doc(hidden)] pub fn queue_a11y_link(path: String, link: usize) => Action::Link(path, link, PointerButton::Primary, false, None, 0);
        fenced #[doc(hidden)] pub fn queue_a11y_link_fenced(path: String, link: usize) => Action::Link(path, link, PointerButton::Primary, false, None, 0);
        fenced #[doc(hidden)] pub fn queue_a11y_link_secondary_fenced(path: String, link: usize, ev: PointerEvent) => Action::LinkSecondary(path, link, ev, false, 0);
    }

    #[doc(hidden)] pub fn clear_a11y_proxy_actions(&mut self) {
        self.frame.queue.retain(|a| match a {
            Action::A11y(_, A11yAct::Delegate(del)) => del.proxy.is_none(),
            Action::A11y(_, A11yAct::DelegateText(_)) => false,
            _ => true,
        });
    }

    #[doc(hidden)] pub fn clear_revisioned_a11y_actions(&mut self) {
        self.frame
            .queue
            .retain_queued(|q| q.a11y_fence.is_none_or(|f| !f.is_revisioned()));
    }

    #[doc(hidden)] pub fn clear_a11y_steps(&mut self, path: &str) -> bool {
        let before = self.frame.queue.len();
        self.frame
            .queue
            .retain(|a| !matches!(a, Action::A11y(p, A11yAct::Step(_)) if p == path));
        self.frame.queue.len() != before
    }

    /// Shared 64-round bounded teardown drain for host callback queues (`frame_captures` and
    /// `after_presented`) that may re-register themselves while app state is still alive.
    fn cancel_queued_callbacks(
        &mut self,
        app: &mut dyn AppDriver,
        mut enqueue_unanswered: impl FnMut(&mut Self),
        is_action: fn(&Action) -> bool,
        mut run: impl FnMut(&mut Self, &mut dyn AppDriver, Action, &mut Tx),
        on_overflow: impl FnOnce(&mut Self),
    ) {
        for _ in 0..64 {
            enqueue_unanswered(self);
            let Some(pos) = self.frame.queue.iter().position(is_action) else {
                return;
            };
            let action = self.frame.queue.remove(pos);
            let mut one = self.transaction(app);
            run(self, app, action, &mut one);
            self.latch_requests(app, &mut one);
            merge(&mut self.frame.pending, one);
            self.commit.dirty = true;
            self.commit.note_state_mutated();
        }
        on_overflow(self);
        self.frame.queue.retain(|a| !is_action(a));
    }

    host_callback_queue! {
        field: frame_captures, variant: FrameCaptured, pending: PendingCapture,
        result: Result<CapturedData, crate::CaptureError>,
        guard: frame_capture_enabled(),
        has_pending: has_pending_frame_captures, take: take_frame_captures,
        answer: answer_frame_capture, run: run_frame_capture,
        cancel: cancel_frame_captures(error: crate::CaptureError) => Err(error.clone()),
        msg: "frame capture callbacks kept requesting captures",
    }

    host_callback_queue! {
        field: after_presented, variant: AfterPresented, pending: u64,
        result: crate::PresentedOutcome,
        has_pending: has_pending_after_presented, take: take_after_presented,
        answer: answer_after_presented, run: run_after_presented,
        cancel: cancel_after_presented() => crate::PresentedOutcome::Discarded,
        msg: "after_presented callbacks kept re-registering",
    }

    /// Claims pending `after_presented` callback IDs inline with zero heap allocation in the
    /// common 1–2 callback steady state.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn take_after_presented_inline(&mut self) -> crate::frame::after_presented::InlineU64s {
        self.host.after_presented.take_pending_inline()
    }

    /// Enqueues a pre-boxed callback (used by `OverlayHandle::after_presented`) for the next
    /// visible frame.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn enqueue_after_presented_fn(
        &mut self,
        f: crate::frame::after_presented::AfterPresentedFn,
    ) {
        self.host.after_presented.enqueue_fn(f);
    }

    /// Queues an `on_frame_landed` delivery when a hook is installed; returns whether queued.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn push_frame_landed(&mut self, landed: crate::FrameLanded) -> bool {
        if !self.host.has_on_frame_landed {
            return false;
        }
        self.frame.queue.push(Action::FrameLanded(landed));
        true
    }

    /// Runs one `after_presented` callback immediately on the UI thread inside an update
    /// transaction, latching all `Tx` requests it makes.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn deliver_after_presented(
        &mut self,
        app: &mut dyn AppDriver,
        id: u64,
        outcome: crate::PresentedOutcome,
    ) -> bool {
        let Some(f) = self.host.after_presented.take_callback(id) else {
            return false;
        };
        let (mut one, stall) = self.begin_update(app);
        if self.panic_recovery_enabled() {
            let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(self.panic_location_capture_enabled());
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                f(app.states(), outcome, &mut one);
            })) {
                Ok(()) => {
                    self.finish_update(app, stall, one, true, false);
                }
                Err(payload) => {
                    drop(one);
                    stall.end_named("an `after_presented` callback");
                    self.handle_caught_panic(app, crate::PanicPhase::Update, payload);
                }
            }
        } else {
            f(app.states(), outcome, &mut one);
            self.finish_update(app, stall, one, true, false);
        }
        true
    }
}
