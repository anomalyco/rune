use super::*;
use crate::pay::{PaymentRequest, PaymentResult, Request};

impl RuntimeCore {
    /// The pending payment request from [`Tx::pay`], if one is open.
    pub fn payment(&self) -> Option<&PaymentRequest> {
        self.host.payments.pending().map(|p| &p.request)
    }

    /// Answers the pending payment request with `result`. Its callback runs on the next frame.
    /// For tests and headless drivers; native iOS and Android sheets answer themselves.
    pub fn resolve_payment(&mut self, result: PaymentResult) -> Result<(), String> {
        let id = self
            .host
            .payments
            .pending()
            .ok_or_else(|| "no payment request is open".to_owned())?
            .id;
        self.answer_payment(id, result);
        Ok(())
    }

    /// Takes a handler's request. Validates platform-independent fields first, enforces one open
    /// sheet at a time, and refuses overlays with [`PaymentResult::Failed`].
    #[doc(hidden)]
    pub fn request_payment(&mut self, request: Request) {
        let id = self.host.payments.alloc_id(request.on_result);
        if let Err(err) = request.request.validate() {
            self.trace_event("pay:invalid");
            self.frame
                .queue
                .push(Action::Payment(id, PaymentResult::Failed(err)));
            return;
        }
        if self.host.native_overlay {
            self.trace_event("pay:overlay");
            self.frame.queue.push(Action::Payment(
                id,
                PaymentResult::Failed("payment sheets are unavailable in overlays".into()),
            ));
            return;
        }
        if self.host.payments.is_open() {
            self.trace_event("pay:busy");
            self.frame.queue.push(Action::Payment(
                id,
                PaymentResult::Failed("a payment sheet is already open".into()),
            ));
            return;
        }
        self.trace_event("pay:open");
        self.host.payments.set_requested(id, request.request);
    }

    /// Returns the requested payment sheet for the host to present, marking it shown.
    #[doc(hidden)]
    pub fn take_payment(&mut self) -> Option<(u64, PaymentRequest)> {
        let p = self.host.payments.show()?;
        Some((p.id, p.request.clone()))
    }

    /// Queues payment `id`'s answer for the next frame iff `id` matches the active sheet.
    /// Returns `true` when accepted, `false` when `id` is stale or unknown.
    #[doc(hidden)]
    pub fn answer_payment(&mut self, id: u64, result: PaymentResult) -> bool {
        if !self.host.payments.accept_answer(id) {
            return false;
        }
        self.frame.queue.push(Action::Payment(id, result));
        true
    }

    /// Refuses an unshown payment request with [`PaymentResult::Failed`].
    /// Returns `true` when a request was refused so callers can schedule a redraw.
    #[doc(hidden)]
    pub fn refuse_payment(&mut self, reason: &str) -> bool {
        if let Some((id, _)) = self.take_payment() {
            return self.answer_payment(id, PaymentResult::Failed(reason.to_owned()));
        }
        false
    }

    #[doc(hidden)]
    pub fn run_payment(
        &mut self,
        app: &mut dyn AppDriver,
        id: u64,
        result: PaymentResult,
        one: &mut Tx,
    ) -> bool {
        let Some(f) = self.host.payments.take_callback(id) else {
            return false;
        };
        let label = match &result {
            PaymentResult::Paid { .. } => "paid",
            PaymentResult::Cancelled => "cancel",
            _ => "failed",
        };
        self.trace_event(format_args!("pay:answer:{label}"));
        f(app.states(), result, one);
        true
    }

    /// Cancels the open or waiting payment request with [`PaymentResult::Cancelled`], running any
    /// queued callbacks while the window's state is still alive (bounded against a callback that
    /// keeps re-requesting on teardown).
    #[doc(hidden)]
    pub fn cancel_payments(&mut self, app: &mut dyn AppDriver) {
        for _ in 0..64 {
            if let Some(p) = self.host.payments.take_pending() {
                self.frame
                    .queue
                    .push(Action::Payment(p.id, PaymentResult::Cancelled));
            }
            let Some(pos) = self
                .frame
                .queue
                .iter()
                .position(|a| matches!(a, Action::Payment(..)))
            else {
                return;
            };
            let Action::Payment(id, result) = self.frame.queue.remove(pos) else {
                unreachable!()
            };
            let mut one = self.transaction(app);
            self.run_payment(app, id, result, &mut one);
            self.latch_requests(app, &mut one);
            merge(&mut self.frame.pending, one);
            self.commit.dirty = true;
            self.commit.note_state_mutated();
        }
        eprintln!(
            "rune: payment callbacks kept asking while their window went away; dropping {}",
            self.host.payments.pending_callback_count()
        );
        self.host.payments.clear();
        self.frame
            .queue
            .retain(|a| !matches!(a, Action::Payment(..)));
    }
}

impl<S: 'static> Runtime<S> {
    /// The pending payment request from [`Tx::pay`], if one is open.
    pub fn payment(&self) -> Option<&PaymentRequest> {
        self.core().payment()
    }

    /// Answers the pending payment request in headless runs and tests. Its callback runs on the
    /// next frame.
    pub fn resolve_payment(&mut self, result: PaymentResult) -> Result<(), String> {
        self.core_mut().resolve_payment(result)
    }

    #[doc(hidden)]
    pub fn cancel_payments(&mut self) {
        self.with_scoped_driver(|core, app| core.cancel_payments(app));
    }
}
