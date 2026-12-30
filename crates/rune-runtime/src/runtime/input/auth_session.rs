use rune_el::auth_session::{AuthResult, AuthSessionOptions, DoneFn, Request};

use super::*;

#[inline]
fn enqueue_auth_session(queue: &mut ActionQueue, f: DoneFn, result: AuthResult) {
    queue.push(Action::AuthSession(f, result));
}

impl RuntimeCore {
    /// The pending authentication session from [`Tx::open_auth`], if one is open.
    #[inline]
    pub fn auth_session(&self) -> Option<&AuthSessionOptions> {
        self.host.auth_sessions.pending()
    }

    #[doc(hidden)]
    pub fn request_auth_session(&mut self, request: Request) {
        let queue = &mut self.frame.queue;
        self.host
            .auth_sessions
            .request(request, self.host.native_overlay, |f, result| {
                enqueue_auth_session(queue, f, result);
            });
    }

    #[inline]
    #[doc(hidden)]
    pub fn auth_session_requested(&self) -> bool {
        self.host.auth_sessions.is_requested()
    }

    /// Whether a host has queued an auth-session answer not yet drained into `frame.queue`.
    #[inline]
    #[doc(hidden)]
    pub fn has_auth_session_answers(&self) -> bool {
        self.host.auth_sessions.has_answers()
    }

    /// The validated auth session for the host to present, marked shown, with its reply handle.
    #[cfg(any(
        test,
        feature = "test-helpers",
        target_os = "ios",
        target_os = "macos",
        target_os = "android",
    ))]
    #[doc(hidden)]
    pub fn take_auth_session(
        &mut self,
        wake: Waker,
    ) -> Option<rune_el::runtime_pods::auth_session::Shown> {
        let queue = &mut self.frame.queue;
        self.host.auth_sessions.take(wake, |f, result| {
            enqueue_auth_session(queue, f, result);
        })
    }

    /// Answers an auth session this host cannot present with [`AuthResult::Failed`].
    #[doc(hidden)]
    pub fn refuse_auth_session(&mut self, why: &str) {
        let queue = &mut self.frame.queue;
        self.host.auth_sessions.refuse(why, |f, result| {
            enqueue_auth_session(queue, f, result);
        });
    }

    /// Cancels any native macOS `ASWebAuthenticationSession` owned by this runtime.
    #[cfg(target_os = "macos")]
    #[inline]
    #[doc(hidden)]
    pub fn forget_native_auth_sessions(&self) {
        crate::runtime::hooks::auth_session_forget_native(&self.host.auth_sessions);
    }

    #[doc(hidden)]
    pub fn dismiss_auth_session(&mut self) {
        let queue = &mut self.frame.queue;
        self.host.auth_sessions.dismiss(|f, result| {
            enqueue_auth_session(queue, f, result);
        });
    }

    #[inline]
    #[doc(hidden)]
    pub fn drop_auth_sessions(&mut self) {
        self.host.auth_sessions.drop_all();
    }

    /// Queues what the host's auth session answered since the last frame. Returns `true` when at
    /// least one active answer was enqueued.
    #[doc(hidden)]
    pub fn take_auth_session_answers(&mut self) -> bool {
        let queue = &mut self.frame.queue;
        self.host.auth_sessions.take_answers(|f, result| {
            enqueue_auth_session(queue, f, result);
        })
    }

    /// Answers the pending authentication session in headless runs and tests.
    #[doc(hidden)]
    pub fn resolve_auth_session(&mut self, result: AuthResult) -> Result<(), String> {
        let queue = &mut self.frame.queue;
        self.host.auth_sessions.resolve(result, |f, r| {
            enqueue_auth_session(queue, f, r);
        })
    }

    /// Cancels the open or waiting auth session with [`AuthResult::Cancelled`], and runs any
    /// queued callbacks now while the window's state is still alive (bounded against callbacks
    /// that keep re-requesting).
    #[doc(hidden)]
    pub fn cancel_auth_sessions(&mut self, app: &mut dyn AppDriver) {
        #[cfg(target_os = "macos")]
        self.forget_native_auth_sessions();
        for _ in 0..64 {
            self.dismiss_auth_session();
            let Some(pos) = self
                .frame
                .queue
                .iter()
                .position(|a| matches!(a, Action::AuthSession(..)))
            else {
                return;
            };
            let Action::AuthSession(f, result) = self.frame.queue.remove(pos) else {
                unreachable!()
            };
            let mut one = self.transaction(app);
            f(app.states(), result, &mut one);
            self.latch_requests(app, &mut one);
            merge(&mut self.frame.pending, one);
            self.commit.dirty = true;
            self.commit.note_state_mutated();
        }
        eprintln!(
            "rune: auth session callbacks kept reopening while their window went away; dropping them"
        );
        self.drop_auth_sessions();
        self.frame
            .queue
            .retain(|a| !matches!(a, Action::AuthSession(..)));
    }
}
