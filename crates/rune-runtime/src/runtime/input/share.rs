use super::*;

#[inline]
fn enqueue_share(queue: &mut ActionQueue, f: rune_el::share::DoneFn, result: crate::ShareResult) {
    queue.push(Action::Shared(f, result));
}

impl RuntimeCore {
    #[doc(hidden)] pub fn request_share(&mut self, request: rune_el::share::Request) {
        let queue = &mut self.frame.queue;
        self.host.sharing.request(request, self.host.native_overlay, |f, result| {
            enqueue_share(queue, f, result);
        });
    }

    #[inline]
    #[doc(hidden)] pub fn share_requested(&self) -> bool {
        self.host.sharing.is_requested()
    }

    /// Whether a host has queued a share answer that hasn't been drained into `frame.queue` yet.
    #[inline]
    #[doc(hidden)] pub fn has_share_answers(&self) -> bool {
        self.host.sharing.has_answers()
    }

    /// The share for the host to show, marked shown, with its answer's way back.
    #[cfg(any(any(test, feature = "test-helpers"), target_os = "ios", target_os = "macos", target_os = "android", target_arch = "wasm32"))]
    #[doc(hidden)] pub fn take_share(&mut self, wake: Waker) -> Option<rune_el::runtime_pods::share::Shown> {
        let anchor = match self.host.sharing.requested_anchor()? {
            crate::popup_menu::PopupAnchor::Key(key) => self.anchor_rect(key),
            &crate::popup_menu::PopupAnchor::Point(x, y) => Some([x, y, 0.0, 0.0]),
        };
        let anchor = anchor.map(|r| self.host.to_window(r));
        let queue = &mut self.frame.queue;
        self.host.sharing.take(wake, anchor, |f, result| {
            enqueue_share(queue, f, result);
        })
    }

    /// Answers a share this host can't show.
    #[doc(hidden)] pub fn refuse_share(&mut self, why: &str) {
        let queue = &mut self.frame.queue;
        self.host.sharing.refuse(why, |f, result| {
            enqueue_share(queue, f, result);
        });
    }

    /// Closes the native pickers showing this runtime's shares, which it answers itself.
    #[cfg(target_os = "macos")]
    #[inline]
    #[doc(hidden)] pub fn forget_native_shares(&self) {
        crate::runtime::hooks::share_forget_native(&self.host.sharing);
    }

    #[doc(hidden)] pub fn dismiss_share(&mut self) {
        let queue = &mut self.frame.queue;
        self.host.sharing.dismiss(|f, result| {
            enqueue_share(queue, f, result);
        });
    }

    #[inline]
    #[doc(hidden)] pub fn drop_shares(&mut self) {
        self.host.sharing.drop_all();
    }

    /// Queues what the hosts' sheets answered since the last frame. Returns `true` when at least
    /// one active share answer was enqueued.
    #[doc(hidden)] pub fn take_share_answers(&mut self) -> bool {
        let queue = &mut self.frame.queue;
        self.host.sharing.take_answers(|f, result| {
            enqueue_share(queue, f, result);
        })
    }

    #[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn share_json(&self) -> Option<rune_json::Value> {
        self.host.sharing.to_json()
    }

    #[doc(hidden)] pub fn resolve_share(&mut self, result: crate::ShareResult) -> Result<(), crate::ShareError> {
        let queue = &mut self.frame.queue;
        self.host.sharing.resolve(result, |f, r| {
            enqueue_share(queue, f, r);
        })
    }

    /// Answers the open or waiting share with `Ok(None)`, and runs any queued share callbacks now
    /// while the window's state is still alive. A callback that asks for another share is answered
    /// too, up to a bound against one that always asks again.
    #[doc(hidden)] pub fn cancel_shares(&mut self, app: &mut dyn AppDriver) {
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
            self.commit.note_state_mutated();
        }
        eprintln!("rune: share callbacks kept sharing while their window went away; dropping them");
        self.drop_shares();
        self.frame.queue.retain(|a| !matches!(a, Action::Shared(..)));
    }
}
