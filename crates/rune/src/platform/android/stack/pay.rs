//! Payment-sheet draining and result routing on Android's [`PageStack`].

use crate::pay::PaymentResult;
use crate::pay::plan::{GooglePayPlan, plan_google_pay};

use super::PageStack;

impl PageStack {
    /// Takes a pending payment request from the topmost visible page that requested one,
    /// validating Google Pay credentials and recording the owning page slot.
    pub(crate) fn take_pending_payment(&mut self, needs_redraw: &mut bool) -> Option<GooglePayPlan> {
        if !cfg!(feature = "pay") || !crate::runtime::hooks::payment_registered() {
            return None;
        }
        let slots: Vec<usize> = self.visible_stack.iter().rev().copied().collect();
        for slot in slots {
            let Some(Some(page)) = self.slots.get_mut(slot) else {
                continue;
            };
            let Some((id, request)) = page.take_payment() else {
                continue;
            };
            match plan_google_pay(id, &request) {
                Ok(plan) => {
                    self.pending_payment_owner = Some((id, slot));
                    return Some(plan);
                }
                Err(reason) => {
                    page.deliver_payment(id, PaymentResult::Failed(reason));
                    *needs_redraw = true;
                }
            }
        }
        None
    }

    /// Routes a completed, cancelled, or failed Google Pay result back to its owning page.
    pub(crate) fn deliver_payment(&mut self, id: u64, result: PaymentResult) {
        let target = self
            .pending_payment_owner
            .filter(|&(req_id, _)| req_id == id)
            .map(|(_, slot)| slot)
            .or_else(|| self.visible_stack.last().copied());
        if self
            .pending_payment_owner
            .is_some_and(|(req_id, _)| req_id == id)
        {
            self.pending_payment_owner = None;
        }
        if let Some(slot) = target
            && let Some(Some(page)) = self.slots.get_mut(slot)
        {
            page.deliver_payment(id, result);
        }
    }
}
