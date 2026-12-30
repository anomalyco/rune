//! In-app secure browser authentication sessions: [`Tx::open_auth`] and [`Tx::open_auth_with`].
//!
//! A handler queues a request with [`AuthSessionOptions`]; the host presents the system's secure
//! authentication browser sheet once the handler's frame finishes, and the outcome runs the
//! callback as an action on a later frame. Requests are fenced by a monotonic request id so stale,
//! duplicate, or out-of-order host callbacks are ignored.
//!
//! - **iOS** (15+): `ASWebAuthenticationSession` (`AuthenticationServices.framework`) with a
//!   `presentationContextProvider` anchored to the `RuneView`'s `UIWindow`.
//! - **macOS** (`desktop-shell`): `ASWebAuthenticationSession` loaded lazily from
//!   `AuthenticationServices.framework` on first use, anchored to the host `NSWindow`.
//! - **Android**: Chrome Custom Tabs (`Intent.ACTION_VIEW` with
//!   `android.support.customtabs.extra.SESSION`, falling back to the default browser when no
//!   Custom Tabs provider is installed). Matching incoming `ACTION_VIEW` redirects are consumed by
//!   the active session instead of being forwarded to `App::on_open_url`; returning to
//!   `RuneActivity` without a matching redirect delivers [`AuthResult::Cancelled`].
//! - **Windows, Linux, web, overlays, hidden windows, and default embedded views**: answer
//!   [`AuthResult::Failed`].
//! - **Headless runs and tests**: keep the request open until
//!   [`Runtime::resolve_auth_session`](crate::Runtime::resolve_auth_session) answers it or the
//!   window closes.

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use crate::Tx;
use crate::open_url::{self, redact_url_for_log};
use crate::states::StateAccess;

/// Apple's `ASWebAuthenticationSessionErrorDomain` constant.
#[doc(hidden)]
pub const APPLE_AUTH_ERROR_DOMAIN: &str =
    "com.apple.AuthenticationServices.WebAuthenticationSession";

/// Apple's `ASWebAuthenticationSessionErrorCodeCanceledLogin` constant.
#[doc(hidden)]
pub const APPLE_AUTH_ERROR_CANCELED_LOGIN: isize = 1;

/// Schemes forbidden as [`AuthSessionOptions::callback_scheme`] because they are either web
/// transport schemes (rejected by `ASWebAuthenticationSession`'s custom-scheme initializer) or
/// unsafe/local URI schemes.
const FORBIDDEN_CALLBACK_SCHEMES: &[&str] = &[
    "about",
    "blob",
    "content",
    "data",
    "file",
    "http",
    "https",
    "intent",
    "javascript",
    "vbscript",
];

/// Options for [`Tx::open_auth_with`].
///
/// Construct with [`AuthSessionOptions::new`] and configure optional flags with builder methods.
#[non_exhaustive]
#[derive(Clone, PartialEq, Eq)]
pub struct AuthSessionOptions {
    /// The `http://` or `https://` URL to open in the secure browser sheet.
    pub url: String,
    /// The custom RFC 3986 URL scheme (without `:` or `//`) expected on the redirect callback,
    /// such as `"myapp"` or `"com.example.app"`.
    pub callback_scheme: String,
    /// Request a private, non-persistent browser session (`prefersEphemeralWebBrowserSession` on
    /// iOS and macOS). Defaults to `false`.
    ///
    /// On Android, standard Custom Tabs do not guarantee an ephemeral session, so this flag is
    /// treated as a hint and ignored by browsers that do not provide one.
    pub ephemeral: bool,
}

impl fmt::Debug for AuthSessionOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthSessionOptions")
            .field("url", &redact_url_for_log(&self.url))
            .field("callback_scheme", &self.callback_scheme)
            .field("ephemeral", &self.ephemeral)
            .finish()
    }
}

impl AuthSessionOptions {
    /// Creates options for opening `url` and waiting for a redirect to `callback_scheme`.
    pub fn new(url: impl Into<String>, callback_scheme: impl Into<String>) -> Self {
        Self::new_inner(url.into(), callback_scheme.into())
    }

    fn new_inner(url: String, callback_scheme: String) -> Self {
        crate::el::used::mark_auth_session();
        Self {
            url,
            callback_scheme,
            ephemeral: false,
        }
    }

    /// Sets whether the session prefers an ephemeral (private, non-persistent) web browser
    /// session on platforms that support it (iOS and macOS).
    pub fn ephemeral(mut self, ephemeral: bool) -> Self {
        self.ephemeral = ephemeral;
        self
    }

    /// Validates and normalizes `url` and `callback_scheme`, returning `(url, callback_scheme)`
    /// with lowercased schemes.
    pub fn validate(&self) -> Result<(String, String), String> {
        let url = open_url::check_http_url(&self.url).map_err(|e| e.to_string())?;
        let scheme = check_callback_scheme(&self.callback_scheme)?;
        Ok((url, scheme))
    }
}

/// Outcome delivered to [`Tx::open_auth`] and [`Tx::open_auth_with`]'s callback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthResult {
    /// The browser redirected to a URL matching the requested callback scheme.
    Done(String),
    /// The user cancelled or dismissed the browser sheet, or the window closed while it was open.
    Cancelled,
    /// The session could not start or failed (for example invalid options, a session already in
    /// flight, an unsupported platform, or an OS error).
    Failed(String),
}

/// Validates and lowercases a custom RFC 3986 callback URL scheme for [`Tx::open_auth`].
///
/// Rejects empty strings, `:` / `//`, whitespace, control characters, schemes longer than 256
/// bytes, `http`/`https`, and unsafe/local schemes (`javascript`, `vbscript`, `file`, `data`,
/// `blob`, `about`, `content`, `intent`).
#[doc(hidden)]
pub fn check_callback_scheme(scheme: &str) -> Result<String, String> {
    let lower = open_url::scheme::check(scheme)
        .map_err(|_| "callback scheme must be a valid URL scheme without ':' or '//'".to_owned())?;
    if FORBIDDEN_CALLBACK_SCHEMES.contains(&lower.as_str()) {
        return Err(format!(
            "callback scheme '{lower}' is not allowed; use a custom app URL scheme"
        ));
    }
    Ok(lower)
}

/// Returns `true` when `url` is a valid non-empty URI without whitespace or control characters
/// whose scheme matches `expected_scheme` (ASCII case-insensitive).
#[doc(hidden)]
pub fn matches_callback_scheme(url: &str, expected_scheme: &str) -> bool {
    if url.is_empty()
        || url.len() > 16 * 1024
        || url.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    let Some((scheme, rest)) = url.split_once(':') else {
        return false;
    };
    !rest.is_empty()
        && open_url::scheme::is_scheme(scheme)
        && scheme.eq_ignore_ascii_case(expected_scheme)
}

/// Maps an `ASWebAuthenticationSession` completion callback into an [`AuthResult`].
#[doc(hidden)]
pub fn map_apple_auth_outcome(
    callback_url: Option<&str>,
    error_domain: Option<&str>,
    error_code: isize,
    error_desc: Option<&str>,
    expected_scheme: &str,
) -> AuthResult {
    if let Some(domain) = error_domain {
        if domain == APPLE_AUTH_ERROR_DOMAIN && error_code == APPLE_AUTH_ERROR_CANCELED_LOGIN {
            return AuthResult::Cancelled;
        }
        let msg = error_desc
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(
                || format!("authentication session failed ({domain} {error_code})"),
                str::to_owned,
            );
        return AuthResult::Failed(msg);
    }
    let Some(raw) = callback_url else {
        return AuthResult::Failed("authentication session returned no callback URL".into());
    };
    let trimmed = raw.trim();
    if !matches_callback_scheme(trimmed, expected_scheme) {
        return AuthResult::Failed(
            "authentication session returned a callback URL with an unexpected scheme".into(),
        );
    }
    AuthResult::Done(trimmed.to_owned())
}

#[doc(hidden)]
pub type DoneFn = Box<dyn FnOnce(crate::states::States<'_>, AuthResult, &mut Tx)>;

#[doc(hidden)]
pub struct Request {
    pub options: AuthSessionOptions,
    pub on_done: DoneFn,
}

/// A `Tx`'s auth-session request. `Tx` is `Clone`; clones share the request and the runtime takes
/// it once.
#[derive(Clone)]
#[doc(hidden)]
pub struct Call(Rc<RefCell<Option<Request>>>);

impl Call {
    #[doc(hidden)]
    pub fn take(&self) -> Option<Request> {
        self.0.borrow_mut().take()
    }
}

impl fmt::Debug for Call {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let request = self.0.borrow();
        f.debug_tuple("AuthSessionCall")
            .field(&request.as_ref().map(|r| &r.options))
            .finish()
    }
}

impl Tx {
    /// Open `url` in the system's secure in-app authentication browser sheet and wait for a
    /// redirect to `callback_scheme` (without `:` or `//`).
    ///
    /// Shorthand for [`Tx::open_auth_with`] with default [`AuthSessionOptions`]. Only `http://`
    /// and `https://` URLs and custom app callback schemes are accepted; invalid inputs, a second
    /// call while a session is already open, and unsupported platforms deliver
    /// [`AuthResult::Failed`] to `on_result` on a later frame.
    pub fn open_auth<S: 'static>(
        &mut self,
        url: &str,
        callback_scheme: &str,
        on_result: impl FnOnce(&mut S, AuthResult, &mut Tx) + 'static,
    ) {
        self.open_auth_with(AuthSessionOptions::new(url, callback_scheme), on_result);
    }

    /// Open a secure in-app authentication browser session configured by `options` (for example
    /// [`AuthSessionOptions::ephemeral`]). `on_result` runs as an action on a later frame with
    /// [`AuthResult::Done`], [`AuthResult::Cancelled`], or [`AuthResult::Failed`].
    ///
    /// One session runs at a time per runtime. Uses `ASWebAuthenticationSession` on iOS and macOS,
    /// and Chrome Custom Tabs (with default-browser fallback) on Android.
    pub fn open_auth_with<S: 'static>(
        &mut self,
        options: AuthSessionOptions,
        on_result: impl FnOnce(&mut S, AuthResult, &mut Tx) + 'static,
    ) {
        let on_done: DoneFn = Box::new(move |s, result, tx| {
            // None once a playground stage that issued the request has been dropped.
            if let Some(s) = s.cast::<S>() {
                on_result(s, result, tx);
            }
        });
        self.push_auth_session(options, on_done);
    }

    /// [`Self::open_auth_with`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can observe authentication outcomes without naming `S`.
    pub fn open_auth_with_erased(
        &mut self,
        options: AuthSessionOptions,
        on_result: impl FnOnce(StateAccess<'_>, AuthResult, &mut Tx) + 'static,
    ) {
        let on_done: DoneFn = Box::new(move |s, result, tx| {
            on_result(StateAccess::new(s), result, tx);
        });
        self.push_auth_session(options, on_done);
    }

    fn push_auth_session(&mut self, options: AuthSessionOptions, on_done: DoneFn) {
        crate::el::used::mark_auth_session();
        self.cold_mut()
            .auth_sessions
            .push(Call(Rc::new(RefCell::new(Some(Request {
                options,
                on_done,
            })))));
    }
}
