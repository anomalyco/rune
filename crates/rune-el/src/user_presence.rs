//! Generic async user-presence / biometric verification: [`Tx::request_user_presence`].
//!
//! A handler queues a request with [`UserPresenceOptions`]; the host presents the system prompt
//! once the handler's frame finishes, and the answer runs the callback as an action on a later
//! frame. Requests are fenced by a monotonic request id so stale, duplicate, or out-of-order host
//! callbacks are ignored.
//!
//! - **Android** (API 26+, AndroidX-free): API 30+ uses `BiometricPrompt` with
//!   `setAllowedAuthenticators(BIOMETRIC_STRONG | DEVICE_CREDENTIAL)` or `BIOMETRIC_STRONG` plus a
//!   negative button; API 29 uses `setDeviceCredentialAllowed(true)` (without a negative button)
//!   or biometric plus negative button; API 28 uses `BiometricPrompt` for biometric-only and
//!   `KeyguardManager.createConfirmDeviceCredentialIntent` for device credentials; API 26–27 uses
//!   `KeyguardManager` for device credentials and returns [`UserPresenceError::Unavailable`] for
//!   biometric-only requests rather than silently downgrading.
//! - **Desktop (Windows, macOS, Linux), iOS, web, overlays, and default embedded views**: answer
//!   [`UserPresenceError::Unavailable`] in v1.
//! - **Headless runs and tests**: keep the request open in `--tree` (`userPresence`) until a
//!   script's `{"type": "user-presence", "status": …}` / `{"type": "user-presence-cancel"}` or
//!   [`Runtime::resolve_user_presence`](crate::Runtime::resolve_user_presence) answers it.

use std::cell::RefCell;
use std::rc::Rc;

use crate::Tx;

/// Options for [`Tx::request_user_presence`].
///
/// The caller supplies all user-visible text (`reason` and optional `cancel` label); Rune holds no
/// app-specific copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserPresenceOptions {
    /// Caller-supplied reason shown in the system prompt (for example, `"Unlock the app"`).
    pub reason: String,
    /// Label for the biometric-only prompt's cancel button (`allow_device_credential == false`).
    ///
    /// On Android API 29+, `BiometricPrompt` rejects `setNegativeButton` when device credentials
    /// are allowed (`allow_device_credential == true`). [`Self::effective_cancel`] therefore
    /// returns `None` whenever `allow_device_credential` is `true`, so callers who supply a
    /// cancel label alongside the default do not hit an `IllegalArgumentException`. When
    /// `allow_device_credential` is `false` and `cancel` is `None`, Android supplies its
    /// localized `android.R.string.cancel` label.
    pub cancel: Option<String>,
    /// Allow the OS to fall back to the device PIN, pattern, or password. Defaults to `true`.
    pub allow_device_credential: bool,
}

impl Default for UserPresenceOptions {
    fn default() -> Self {
        crate::el::used::mark_user_presence(); Self {
            reason: String::new(),
            cancel: None,
            allow_device_credential: true,
        }
    }
}

impl UserPresenceOptions {
    /// Creates options for the given caller-supplied `reason`, with `allow_device_credential`
    /// enabled (`true`) and no custom `cancel` label.
    pub fn new(reason: impl Into<String>) -> Self {
        crate::el::used::mark_user_presence(); Self {
            reason: reason.into(),
            cancel: None,
            allow_device_credential: true,
        }
    }

    /// Sets the label for the biometric-only prompt's cancel button.
    ///
    /// Ignored by [`Self::effective_cancel`] when `allow_device_credential` is `true` because
    /// Android's `BiometricPrompt` forbids `setNegativeButton` together with device-credential
    /// fallback.
    pub fn cancel(mut self, label: impl Into<String>) -> Self {
        self.cancel = Some(label.into());
        self
    }

    /// Controls whether the OS may fall back to the device PIN, pattern, or password.
    ///
    /// Defaults to `true`.
    pub fn allow_device_credential(mut self, allow: bool) -> Self {
        self.allow_device_credential = allow;
        self
    }

    /// Returns the trimmed cancel button label to pass to a biometric-only prompt, or `None` when
    /// device credentials are allowed (`allow_device_credential == true`) or no custom label was
    /// provided.
    ///
    /// Never returns `Some` when `allow_device_credential` is `true`, preventing Android API 29+
    /// `BiometricPrompt` `setNegativeButton` rejections.
    pub fn effective_cancel(&self) -> Option<&str> {
        if self.allow_device_credential {
            return None;
        }
        self.cancel.as_deref().map(str::trim).filter(|s| !s.is_empty())
    }

    /// Validates options before presenting a prompt.
    ///
    /// Rejects blank `reason`, embedded NUL bytes in `reason` or `cancel`, and an explicitly
    /// supplied blank `cancel` label when `allow_device_credential` is `false`.
    pub fn validate(&self) -> Result<(), UserPresenceError> {
        if self.reason.trim().is_empty() {
            return Err(UserPresenceError::Failed(
                "user presence reason must not be empty".into(),
            ));
        }
        if self.reason.contains('\0') {
            return Err(UserPresenceError::Failed(
                "user presence reason must not contain NUL bytes".into(),
            ));
        }
        if self.cancel.as_deref().is_some_and(|c| c.contains('\0')) {
            return Err(UserPresenceError::Failed(
                "user presence cancel label must not contain NUL bytes".into(),
            ));
        }
        if !self.allow_device_credential
            && self.cancel.as_deref().is_some_and(|c| c.trim().is_empty())
        {
            return Err(UserPresenceError::Failed(
                "user presence cancel label must not be empty".into(),
            ));
        }
        Ok(())
    }

    #[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn to_json(&self) -> serde_json::Value {
        let mut v = serde_json::json!({
            "reason": self.reason.trim(),
            "allowDeviceCredential": self.allow_device_credential,
        });
        if let Some(cancel) = self.effective_cancel() {
            v["cancel"] = cancel.into();
        }
        v
    }
}

/// Why a [`Tx::request_user_presence`] check did not verify the user.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UserPresenceError {
    /// User-presence verification is unavailable on this platform, OS version, host, overlay,
    /// hidden window, or hardware (including desktop, iOS, and web in v1).
    Unavailable,
    /// The device supports user-presence verification, but no biometric or device lock credential
    /// (PIN, pattern, or password) is enrolled for the requested mode.
    NotEnrolled,
    /// The user dismissed or cancelled the prompt, or the window or activity paused, hid, or
    /// closed while verification was pending.
    Cancelled,
    /// Too many failed attempts temporarily or permanently locked out authentication.
    LockedOut,
    /// Verification failed or could not be started (for example invalid options, a request
    /// already in flight, a host timeout, or an OS error).
    Failed(String),
}

impl std::fmt::Display for UserPresenceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable => f.write_str("user presence verification is unavailable"),
            Self::NotEnrolled => f.write_str("no biometric or device credential is enrolled"),
            Self::Cancelled => f.write_str("user presence verification was cancelled"),
            Self::LockedOut => f.write_str("user presence verification is locked out"),
            Self::Failed(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for UserPresenceError {}

/// Outcome delivered to [`Tx::request_user_presence`]'s callback: `Ok(())` when the OS confirmed
/// user presence, or a typed [`UserPresenceError`].
pub type UserPresenceResult = Result<(), UserPresenceError>;

#[doc(hidden)] pub type AnswerFn = Box<dyn FnOnce(crate::states::States<'_>, UserPresenceResult, &mut Tx)>;

#[doc(hidden)] pub struct Request {
    pub options: UserPresenceOptions,
    pub on_answer: AnswerFn,
}

/// A `Tx`'s user-presence request. `Tx` is `Clone`; clones share the request and the runtime takes
/// it once.
#[derive(Clone)]
#[doc(hidden)] pub struct Call(Rc<RefCell<Option<Request>>>);

impl Call {
    #[doc(hidden)] pub fn take(&self) -> Option<Request> {
        self.0.borrow_mut().take()
    }
}

impl std::fmt::Debug for Call {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let request = self.0.borrow();
        f.debug_tuple("UserPresenceCall")
            .field(&request.as_ref().map(|r| &r.options))
            .finish()
    }
}

/// The runtime's pending user-presence prompt, from request until its fenced answer is queued.
#[doc(hidden)] pub struct Pending {
    pub id: u64,
    pub options: UserPresenceOptions,
}

/// State machine for the runtime's single active user-presence request.
#[derive(Default)]
#[doc(hidden)] pub enum PresenceState {
    #[default]
    Idle,
    Requested(Pending),
    Showing(Pending),
}

/// Per-runtime user-presence state and id-fenced callback table stored in `HostState`.
#[derive(Default)]
#[doc(hidden)] pub struct Presence {
    state: PresenceState,
    next: u64,
    answers: Vec<(u64, AnswerFn)>,
}

impl Presence {
    #[doc(hidden)] pub fn alloc_id(&mut self, on_answer: AnswerFn) -> u64 {
        self.next += 1;
        let id = self.next;
        self.answers.push((id, on_answer));
        id
    }

    #[doc(hidden)] pub fn pending(&self) -> Option<&Pending> {
        match &self.state {
            PresenceState::Idle => None,
            PresenceState::Requested(p) | PresenceState::Showing(p) => Some(p),
        }
    }

    #[doc(hidden)] pub fn is_open(&self) -> bool {
        !matches!(self.state, PresenceState::Idle)
    }

    #[doc(hidden)] pub fn set_requested(&mut self, id: u64, options: UserPresenceOptions) {
        self.state = PresenceState::Requested(Pending { id, options });
    }

    /// Marks a `Requested` prompt as `Showing` and returns it once.
    #[doc(hidden)] pub fn show(&mut self) -> Option<&Pending> {
        let PresenceState::Requested(_) = self.state else {
            return None;
        };
        let PresenceState::Requested(p) = std::mem::take(&mut self.state) else {
            unreachable!()
        };
        self.state = PresenceState::Showing(p);
        self.pending()
    }

    /// Closes the pending prompt iff its request id matches `id`. Returns `true` when matched.
    #[doc(hidden)] pub fn accept_answer(&mut self, id: u64) -> bool {
        if self.pending().is_some_and(|p| p.id == id) {
            self.state = PresenceState::Idle;
            true
        } else {
            false
        }
    }

    /// Removes whatever prompt is `Requested` or `Showing` so teardown can cancel it.
    #[doc(hidden)] pub fn take_pending(&mut self) -> Option<Pending> {
        match std::mem::take(&mut self.state) {
            PresenceState::Idle => None,
            PresenceState::Requested(p) | PresenceState::Showing(p) => Some(p),
        }
    }

    #[doc(hidden)] pub fn take_callback(&mut self, id: u64) -> Option<AnswerFn> {
        let i = self.answers.iter().position(|(req, _)| *req == id)?;
        Some(self.answers.remove(i).1)
    }

    #[doc(hidden)] pub fn pending_callback_count(&self) -> usize {
        self.answers.len()
    }

    #[doc(hidden)] pub fn clear(&mut self) {
        self.state = PresenceState::Idle;
        self.answers.clear();
    }
}

impl Tx {
    /// Ask the operating system to verify user presence (biometric or device credential) once this
    /// handler's frame finishes. `on_answer` runs as an action on a later frame with `Ok(())` on
    /// verification or a typed [`UserPresenceError`].
    ///
    /// One request runs at a time per runtime: a second call while one is open answers with
    /// [`UserPresenceError::Failed`] without disturbing the active prompt. Desktop, iOS, web,
    /// overlays, and default embedded views answer [`UserPresenceError::Unavailable`] in v1.
    /// Headless runs expose the request in `--tree` under `"userPresence"` until resolved via
    /// [`Runtime::resolve_user_presence`](crate::Runtime::resolve_user_presence) or a script's
    /// `{"type": "user-presence", "status": …}` event.
    ///
    /// ```
    /// # use rune::{Tx, UserPresenceError, UserPresenceOptions, el};
    /// # struct App { unlocked: bool, needs_enroll: bool }
    /// # let _ = el()
    /// .on_press(|_: &mut App, tx: &mut Tx| {
    ///     let opts = UserPresenceOptions::new("Unlock the vault");
    ///     tx.request_user_presence(opts, |s: &mut App, result, _| match result {
    ///         Ok(()) => s.unlocked = true,
    ///         Err(UserPresenceError::NotEnrolled) => s.needs_enroll = true,
    ///         Err(_) => {}
    ///     });
    /// })
    /// # ;
    /// ```
    pub fn request_user_presence<S: 'static>(
        &mut self,
        options: UserPresenceOptions,
        on_answer: impl FnOnce(&mut S, UserPresenceResult, &mut Tx) + 'static,
    ) {
        crate::el::used::mark_user_presence();
        let on_answer: AnswerFn = Box::new(move |s, result, tx| {
            // None once a playground stage that issued the request has been dropped.
            if let Some(s) = s.cast::<S>() {
                on_answer(s, result, tx);
            }
        });
        self.cold_mut()
            .user_presence
            .push(Call(Rc::new(RefCell::new(Some(Request {
                options,
                on_answer,
            })))));
    }
}
