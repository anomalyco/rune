use super::*;
use crate::user_presence::{Request, UserPresenceError, UserPresenceOptions, UserPresenceResult};

impl RuntimeCore {
    /// The pending user-presence request from [`Tx::request_user_presence`], if one is open.
    pub fn user_presence(&self) -> Option<&UserPresenceOptions> {
        self.host.user_presence.pending().map(|p| &p.options)
    }

    /// Answers the pending user-presence request with `result`. Its callback runs on the next
    /// frame. For tests and headless drivers; Android native prompts answer themselves.
    pub fn resolve_user_presence(
        &mut self,
        result: UserPresenceResult,
    ) -> Result<(), UserPresenceError> {
        let id = self
            .host
            .user_presence
            .pending()
            .ok_or_else(|| UserPresenceError::Failed("no user-presence request is open".into()))?
            .id;
        self.answer_user_presence(id, result);
        Ok(())
    }

    /// Takes a handler's request. Validates options first, enforces one open request at a time,
    /// and refuses overlays with [`UserPresenceError::Unavailable`].
    #[doc(hidden)] pub fn request_user_presence(&mut self, request: Request) {
        let id = self.host.user_presence.alloc_id(request.on_answer);
        if let Err(err) = request.options.validate() {
            self.trace_event("user-presence:invalid");
            self.frame.queue.push(Action::UserPresence(id, Err(err)));
            return;
        }
        if self.host.native_overlay {
            self.trace_event("user-presence:overlay");
            self.frame
                .queue
                .push(Action::UserPresence(id, Err(UserPresenceError::Unavailable)));
            return;
        }
        if self.host.user_presence.is_open() {
            self.trace_event("user-presence:busy");
            self.frame.queue.push(Action::UserPresence(
                id,
                Err(UserPresenceError::Failed(
                    "a user-presence request is already open".into(),
                )),
            ));
            return;
        }
        self.trace_event("user-presence:open");
        self.host.user_presence.set_requested(id, request.options);
    }

    /// Returns the requested user-presence prompt for the host to show, marking it shown.
    #[doc(hidden)] pub fn take_user_presence(&mut self) -> Option<(u64, UserPresenceOptions)> {
        let p = self.host.user_presence.show()?;
        Some((p.id, p.options.clone()))
    }

    /// Queues prompt `id`'s answer for the next frame iff `id` matches the active prompt.
    /// Returns `true` when accepted, `false` when `id` is stale or unknown.
    #[doc(hidden)] pub fn answer_user_presence(&mut self, id: u64, result: UserPresenceResult) -> bool {
        if !self.host.user_presence.accept_answer(id) {
            return false;
        }
        self.frame.queue.push(Action::UserPresence(id, result));
        true
    }

    /// Refuses an unshown user-presence request with [`UserPresenceError::Unavailable`].
    /// Returns `true` when a request was refused so callers can schedule a redraw.
    #[doc(hidden)] pub fn refuse_user_presence(&mut self) -> bool {
        if let Some((id, _)) = self.take_user_presence() {
            return self.answer_user_presence(id, Err(UserPresenceError::Unavailable));
        }
        false
    }

    #[doc(hidden)] pub fn run_user_presence(
        &mut self,
        app: &mut dyn AppDriver,
        id: u64,
        result: UserPresenceResult,
        one: &mut Tx,
    ) -> bool {
        let Some(f) = self.host.user_presence.take_callback(id) else {
            return false;
        };
        let label = match &result {
            Ok(()) => "ok",
            Err(UserPresenceError::Unavailable) => "unavailable",
            Err(UserPresenceError::NotEnrolled) => "not-enrolled",
            Err(UserPresenceError::Cancelled) => "cancel",
            Err(UserPresenceError::LockedOut) => "locked-out",
            Err(UserPresenceError::Failed(_)) | Err(_) => "failed",
        };
        self.trace_event(format_args!("user-presence:answer:{label}"));
        f(app.states(), result, one);
        true
    }

    /// Cancels the open or waiting user-presence request with [`UserPresenceError::Cancelled`],
    /// running any queued callbacks while the window's state is still alive (bounded against a
    /// callback that keeps re-requesting on teardown).
    #[doc(hidden)] pub fn cancel_user_presence(&mut self, app: &mut dyn AppDriver) {
        for _ in 0..64 {
            if let Some(p) = self.host.user_presence.take_pending() {
                self.frame
                    .queue
                    .push(Action::UserPresence(p.id, Err(UserPresenceError::Cancelled)));
            }
            let Some(pos) = self
                .frame
                .queue
                .iter()
                .position(|a| matches!(a, Action::UserPresence(..)))
            else {
                return;
            };
            let Action::UserPresence(id, result) = self.frame.queue.remove(pos) else {
                unreachable!()
            };
            let mut one = self.transaction(app);
            self.run_user_presence(app, id, result, &mut one);
            self.latch_requests(app, &mut one);
            merge(&mut self.frame.pending, one);
            self.commit.dirty = true;
            self.commit.note_state_mutated();
        }
        eprintln!(
            "rune: user-presence callbacks kept asking while their window went away; dropping {}",
            self.host.user_presence.pending_callback_count()
        );
        self.host.user_presence.clear();
        self.frame
            .queue
            .retain(|a| !matches!(a, Action::UserPresence(..)));
    }

    #[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn user_presence_json(&self) -> Option<rune_json::Value> {
        self.host
            .user_presence
            .pending()
            .map(|p| p.options.to_json())
    }
}

impl<S: 'static> Runtime<S> {
    /// The pending user-presence request from [`Tx::request_user_presence`], if one is open.
    pub fn user_presence(&self) -> Option<&UserPresenceOptions> {
        self.core().user_presence()
    }

    /// Answers the pending user-presence request in headless runs and tests. Its callback runs on
    /// the next frame.
    pub fn resolve_user_presence(
        &mut self,
        result: UserPresenceResult,
    ) -> Result<(), UserPresenceError> {
        self.core_mut().resolve_user_presence(result)
    }

    #[doc(hidden)] pub fn cancel_user_presence(&mut self) {
        self.with_scoped_driver(|core, app| core.cancel_user_presence(app));
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn user_presence_json(&self) -> Option<rune_json::Value> {
        self.core().user_presence_json()
    }
}
