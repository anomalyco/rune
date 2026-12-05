use super::*;

impl RuntimeCore {
    /// Queues a [`Tx::share`] callback with what the system share sheet answered.
    pub(crate) fn share_done(&mut self, f: crate::share::DoneFn, result: crate::ShareResult) {
        self.frame.queue.push(Action::Shared(f, result));
    }

    /// Answers the open or waiting share with `Ok(None)`, and runs any queued share callbacks now
    /// while the window's state is still alive. A callback that asks for another share is answered
    /// too, up to a bound against one that always asks again.
    pub(crate) fn cancel_shares(&mut self, app: &mut dyn AppDriver) {
        #[cfg(target_os = "macos")]
        self.forget_native_shares();
        for _ in 0..64 {
            self.dismiss_share();
            let Some(pos) = self.frame.queue.iter().position(|a| matches!(a, Action::Shared(..))) else {
                return;
            };
            let Action::Shared(f, result) = self.frame.queue.remove(pos) else { unreachable!() };
            let mut one = self.transaction(app);
            f(app.states(), result, &mut one);
            self.latch_requests(app, &mut one);
            merge(&mut self.frame.pending, one);
            self.commit.dirty = true;
        }
        eprintln!("rune: share callbacks kept sharing while their window went away; dropping them");
        self.drop_shares();
        self.frame.queue.retain(|a| !matches!(a, Action::Shared(..)));
    }
}
