pub mod scheme;
#[doc(hidden)] pub const MAX_LEN: usize = 8192;

/// Why a link was refused or didn't open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenUrlError {
    /// Nothing to open.
    Empty,
    /// Not a link: too long, has whitespace or control characters, or lacks a scheme or host.
    Invalid,
    /// A scheme other than `http`, `https`, `mailto`, `tel` or `sms` (lowercased).
    UnsupportedScheme(String),
    /// The system couldn't open it, or this platform has no way to.
    Failed(String),
}

impl std::fmt::Display for OpenUrlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("empty link"),
            Self::Invalid => f.write_str("not a valid link"),
            Self::UnsupportedScheme(s) => write!(f, "links with the {s}: scheme can't be opened"),
            Self::Failed(why) => write!(f, "couldn't open the link: {why}"),
        }
    }
}
impl std::error::Error for OpenUrlError {}

/// Whether a programmatic browser history update pushes a new entry or replaces the current one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryAction {
    /// Append a new entry (`history.pushState`, queued by [`crate::Tx::push_url`]).
    Push,
    /// Replace the current entry (`history.replaceState`, queued by [`crate::Tx::replace_url`]).
    Replace,
}

/// A validated browser history navigation request queued by [`crate::Tx::push_url`] or
/// [`crate::Tx::replace_url`] and recorded in headless runs for
/// [`crate::Runtime::take_history_requests`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryRequest {
    pub url: String,
    pub action: HistoryAction,
}

/// A link a handler asked to open, already checked.
#[derive(Clone, PartialEq, Eq)]
#[doc(hidden)] pub struct Link {
    pub url: String,
    /// `Tx::open_url_same_tab`: replace the page on web rather than open a tab.
    pub same_tab: bool,
    /// `Tx::open_in_app_browser`: prefer an in-app system browser sheet (`SFSafariViewController`
    /// on iOS, Chrome Custom Tabs on Android), falling back to the default browser elsewhere.
    pub in_app: bool,
    /// `Tx::open_url_redacted*`: omit the URL completely from failure logs and debug output.
    pub redact_logs: bool,
    /// `Tx::open_url_then`: what runs with the open's result.
    pub opened: Option<Opened>,
}

impl std::fmt::Debug for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut ds = f.debug_struct("Link");
        if self.redact_logs {
            ds.field("url", &"<redacted>");
        } else {
            ds.field("url", &self.url);
        }
        ds.field("same_tab", &self.same_tab)
            .field("in_app", &self.in_app)
            .field("redact_logs", &self.redact_logs)
            .field("opened", &self.opened)
            .finish()
    }
}

/// What `Tx::open_url_then` runs with the open's result.
#[doc(hidden)] pub type OpenedFn = Box<dyn FnOnce(crate::states::States<'_>, Result<(), OpenUrlError>, &mut crate::Tx)>;

/// A link's callback. `Tx` is `Clone`; clones share it and the runtime takes it once.
#[derive(Clone)]
#[doc(hidden)] pub struct Opened(std::rc::Rc<std::cell::Cell<Option<OpenedFn>>>);

impl Opened {
    #[doc(hidden)] pub fn take(&self) -> Option<OpenedFn> { self.0.take() }
}

impl std::fmt::Debug for Opened {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("Opened") }
}

impl PartialEq for Opened {
    fn eq(&self, other: &Self) -> bool { std::rc::Rc::ptr_eq(&self.0, &other.0) }
}
impl Eq for Opened {}

impl crate::Tx {
    /// [`Tx::open_url`](crate::Tx::open_url), and `on_result` runs, as an update on a later
    /// frame, with what came of the open: `Ok(())` once the system or browser took the link,
    /// or [`OpenUrlError::Failed`] when it couldn't, so the app can show an inline error or
    /// the link to copy. A link refused here returns its error and `on_result` never runs.
    ///
    /// What "took the link" means differs: macOS, Windows, and Android say whether a handler
    /// opened it; Linux tries the `OpenURI` portal (with `dbus`) and falls back to `xdg-open`,
    /// failing on a non-zero exit within a few seconds and treating a still-running opener as
    /// opened. The web can't see a blocked `noopener` tab; it fails calls outside a click or key
    /// press and reports `Ok(())` otherwise. Headless runs record the link and report `Ok(())`.
    ///
    /// ```
    /// # use rune::{Tx, el};
    /// # struct App { link_error: Option<String> }
    /// # let _ = el()
    /// .on_press(|_: &mut App, tx: &mut Tx| {
    ///     let _ = tx.open_url_then("https://example.com/", |s: &mut App, result, _| {
    ///         s.link_error = result.err().map(|e| e.to_string());
    ///     });
    /// })
    /// # ;
    /// ```
    pub fn open_url_then<S: 'static>(&mut self, url: &str, on_result: impl FnOnce(&mut S, Result<(), OpenUrlError>, &mut crate::Tx) + 'static) -> Result<(), OpenUrlError> {
        let url = check(url)?;
        self.cold_mut().open_urls.push(Link { url, same_tab: false, in_app: false, redact_logs: false, opened: Some(opened(on_result)) });
        Ok(())
    }

    /// [`Self::open_url_then`] delivering the active state via [`StateAccess`](crate::StateAccess)
    /// so non-generic handlers can observe URL open outcomes without naming `S`.
    ///
    /// Call [`StateAccess::cast`](crate::StateAccess::cast) inside `on_result` to skip cleanly if
    /// a playground stage was dropped.
    pub fn open_url_then_erased(
        &mut self,
        url: &str,
        on_result: impl FnOnce(crate::states::StateAccess<'_>, Result<(), OpenUrlError>, &mut crate::Tx) + 'static,
    ) -> Result<(), OpenUrlError> {
        let url = check(url)?;
        self.cold_mut().open_urls.push(Link { url, same_tab: false, in_app: false, redact_logs: false, opened: Some(opened_erased(on_result)) });
        Ok(())
    }

    /// [`Tx::open_url`](crate::Tx::open_url) for sensitive URLs (such as OAuth sign-in flows or
    /// magic links): omits the URL completely (including scheme and host) from failure logs and
    /// debug output. Headless runs and tests still record the validated URL in
    /// [`crate::Runtime::take_url_requests`].
    pub fn open_url_redacted(&mut self, url: &str) -> Result<(), OpenUrlError> {
        let url = check(url)?;
        self.cold_mut().open_urls.push(Link { url, same_tab: false, in_app: false, redact_logs: true, opened: None });
        Ok(())
    }

    /// [`Tx::open_url_then`](crate::Tx::open_url_then) for sensitive URLs (such as OAuth sign-in
    /// flows or magic links): omits the URL completely (including scheme and host) from failure
    /// logs and debug output while still reporting `Result<(), OpenUrlError>` to `on_result` on
    /// a later frame. Headless runs and tests still record the validated URL in
    /// [`crate::Runtime::take_url_requests`].
    ///
    /// ```
    /// # use rune::{Tx, el};
    /// # struct App { link_error: Option<String> }
    /// # let _el = el()
    /// .on_press(|app: &mut App, tx: &mut Tx| {
    ///     if let Err(err) = tx.open_url_redacted_then(
    ///         "https://auth.example.com/authorize?state=token",
    ///         |s: &mut App, result, _| {
    ///             s.link_error = result.err().map(|e| e.to_string());
    ///         },
    ///     ) {
    ///         app.link_error = Some(err.to_string());
    ///     }
    /// })
    /// # ;
    /// ```
    pub fn open_url_redacted_then<S: 'static>(&mut self, url: &str, on_result: impl FnOnce(&mut S, Result<(), OpenUrlError>, &mut crate::Tx) + 'static) -> Result<(), OpenUrlError> {
        let url = check(url)?;
        self.cold_mut().open_urls.push(Link { url, same_tab: false, in_app: false, redact_logs: true, opened: Some(opened(on_result)) });
        Ok(())
    }

    /// [`Self::open_url_redacted_then`] delivering the active state via
    /// [`StateAccess`](crate::StateAccess) so non-generic handlers can observe redacted URL open
    /// outcomes without naming `S`.
    ///
    /// Call [`StateAccess::cast`](crate::StateAccess::cast) inside `on_result` to skip cleanly if
    /// a playground stage was dropped.
    pub fn open_url_redacted_then_erased(
        &mut self,
        url: &str,
        on_result: impl FnOnce(crate::states::StateAccess<'_>, Result<(), OpenUrlError>, &mut crate::Tx) + 'static,
    ) -> Result<(), OpenUrlError> {
        let url = check(url)?;
        self.cold_mut().open_urls.push(Link { url, same_tab: false, in_app: false, redact_logs: true, opened: Some(opened_erased(on_result)) });
        Ok(())
    }

    /// [`Tx::open_url_same_tab`](crate::Tx::open_url_same_tab) with
    /// [`Tx::open_url_then`](crate::Tx::open_url_then)'s result. On web a link the app's
    /// `same_tab_router` handles, or one the browser loads, reports `Ok(())`.
    pub fn open_url_same_tab_then<S: 'static>(&mut self, url: &str, on_result: impl FnOnce(&mut S, Result<(), OpenUrlError>, &mut crate::Tx) + 'static) -> Result<(), OpenUrlError> {
        let url = check_same_tab(url)?;
        self.cold_mut().open_urls.push(Link { url, same_tab: true, in_app: false, redact_logs: false, opened: Some(opened(on_result)) });
        Ok(())
    }

    /// [`Self::open_url_same_tab_then`] delivering the active state via
    /// [`StateAccess`](crate::StateAccess) so non-generic handlers can observe same-tab URL open
    /// outcomes without naming `S`.
    ///
    /// Call [`StateAccess::cast`](crate::StateAccess::cast) inside `on_result` to skip cleanly if
    /// a playground stage was dropped.
    pub fn open_url_same_tab_then_erased(
        &mut self,
        url: &str,
        on_result: impl FnOnce(crate::states::StateAccess<'_>, Result<(), OpenUrlError>, &mut crate::Tx) + 'static,
    ) -> Result<(), OpenUrlError> {
        let url = check_same_tab(url)?;
        self.cold_mut().open_urls.push(Link { url, same_tab: true, in_app: false, redact_logs: false, opened: Some(opened_erased(on_result)) });
        Ok(())
    }

    /// [`Tx::open_url_same_tab`](crate::Tx::open_url_same_tab) for sensitive URLs: omits the URL
    /// completely from failure logs and debug output. Headless runs and tests still record the
    /// validated URL in [`crate::Runtime::take_url_requests`].
    pub fn open_url_same_tab_redacted(&mut self, url: &str) -> Result<(), OpenUrlError> {
        let url = check_same_tab(url)?;
        self.cold_mut().open_urls.push(Link { url, same_tab: true, in_app: false, redact_logs: true, opened: None });
        Ok(())
    }

    /// [`Tx::open_url_same_tab_then`](crate::Tx::open_url_same_tab_then) for sensitive URLs:
    /// omits the URL completely from failure logs and debug output while still reporting
    /// `Result<(), OpenUrlError>` to `on_result` on a later frame. Headless runs and tests
    /// still record the validated URL in [`crate::Runtime::take_url_requests`].
    pub fn open_url_same_tab_redacted_then<S: 'static>(&mut self, url: &str, on_result: impl FnOnce(&mut S, Result<(), OpenUrlError>, &mut crate::Tx) + 'static) -> Result<(), OpenUrlError> {
        let url = check_same_tab(url)?;
        self.cold_mut().open_urls.push(Link { url, same_tab: true, in_app: false, redact_logs: true, opened: Some(opened(on_result)) });
        Ok(())
    }

    /// [`Self::open_url_same_tab_redacted_then`] delivering the active state via
    /// [`StateAccess`](crate::StateAccess) so non-generic handlers can observe redacted same-tab
    /// URL open outcomes without naming `S`.
    ///
    /// Call [`StateAccess::cast`](crate::StateAccess::cast) inside `on_result` to skip cleanly if
    /// a playground stage was dropped.
    pub fn open_url_same_tab_redacted_then_erased(
        &mut self,
        url: &str,
        on_result: impl FnOnce(crate::states::StateAccess<'_>, Result<(), OpenUrlError>, &mut crate::Tx) + 'static,
    ) -> Result<(), OpenUrlError> {
        let url = check_same_tab(url)?;
        self.cold_mut().open_urls.push(Link { url, same_tab: true, in_app: false, redact_logs: true, opened: Some(opened_erased(on_result)) });
        Ok(())
    }

    /// Open an `http://` or `https://` page in an in-app system browser sheet without leaving the
    /// app: `SFSafariViewController` on iOS and Chrome Custom Tabs on Android (falling back to the
    /// default browser when no Custom Tabs provider is installed, and on macOS, Windows, Linux,
    /// and web). For OAuth logins and redirect-based flows, use [`Tx::open_auth`](crate::Tx::open_auth).
    ///
    /// Rejects non-HTTP(S) schemes (including `mailto:`, `tel:`, `sms:`, `file:`, and
    /// `javascript:`) with [`OpenUrlError::UnsupportedScheme`]. Headless runs and tests record the
    /// validated URL for [`crate::Runtime::take_url_requests`].
    pub fn open_in_app_browser(&mut self, url: &str) -> Result<(), OpenUrlError> {
        let url = check_http_url(url)?;
        self.cold_mut().open_urls.push(Link { url, same_tab: false, in_app: true, redact_logs: false, opened: None });
        Ok(())
    }
}

#[doc(hidden)] pub fn opened<S: 'static>(on_result: impl FnOnce(&mut S, Result<(), OpenUrlError>, &mut crate::Tx) + 'static) -> Opened {
    let f: OpenedFn = Box::new(move |s, result, tx| {
        // None once the playground has dropped the stage that asked.
        if let Some(s) = s.cast::<S>() { on_result(s, result, tx); }
    });
    Opened(std::rc::Rc::new(std::cell::Cell::new(Some(f))))
}

fn opened_erased(on_result: impl FnOnce(crate::states::StateAccess<'_>, Result<(), OpenUrlError>, &mut crate::Tx) + 'static) -> Opened {
    let f: OpenedFn = Box::new(move |s, result, tx| {
        on_result(crate::states::StateAccess::new(s), result, tx);
    });
    Opened(std::rc::Rc::new(std::cell::Cell::new(Some(f))))
}

/// Whether `url` starts with a URI scheme (`scheme:...`) before any `/`, `?` or `#`,
/// excluding scheme-relative `//...` references.
#[doc(hidden)] pub fn has_scheme(url: &str) -> bool {
    let url = url.trim();
    !url.starts_with("//") && url.find([':', '/', '?', '#']).is_some_and(|i| url.as_bytes()[i] == b':')
}

/// The link to open, trimmed and with a lowercase scheme, or why it can't be.
#[doc(hidden)] pub fn check(url: &str) -> Result<String, OpenUrlError> { check_link(url, false) }

/// `check` for a same-tab link: on web a link without a scheme (`/notes/42`, `?q=a`, `#top`)
/// is relative to the page, and the browser resolves it.
#[doc(hidden)] pub fn check_same_tab(url: &str) -> Result<String, OpenUrlError> { check_link(url, cfg!(target_arch = "wasm32")) }

/// `check` for a web `<a href>` (the accessibility mirror and `--html` export): `http:`,
/// `https:`, `mailto:`, `tel:`, `sms:`, or a relative path/query/fragment that isn't
/// scheme-relative (`//`).
#[doc(hidden)] pub fn check_href(url: &str) -> Result<String, OpenUrlError> { check_link(url, true) }

fn check_web_url(url: &str) -> Result<String, OpenUrlError> {
    let checked = check_link(url, true)?;
    for scheme in ["mailto", "tel", "sms"] {
        if checked.strip_prefix(scheme).is_some_and(|rest| rest.starts_with(':')) {
            return Err(OpenUrlError::UnsupportedScheme(scheme.into()));
        }
    }
    Ok(checked)
}

/// `check` for an absolute `http://` or `https://` URL (used by [`crate::Tx::open_in_app_browser`]
/// and [`crate::Tx::open_auth`]). Rejects relative URLs, `mailto:`, `tel:`, `sms:`, `file:`,
/// `javascript:`, and all other non-HTTP(S) schemes.
#[doc(hidden)] pub fn check_http_url(url: &str) -> Result<String, OpenUrlError> {
    let checked = check_link(url, false)?;
    if checked.starts_with("https://") || checked.starts_with("http://") {
        Ok(checked)
    } else {
        let scheme = checked.split_once(':').map_or("", |(s, _)| s);
        Err(OpenUrlError::UnsupportedScheme(scheme.to_owned()))
    }
}

/// `check` for a display-only web `<img src>` (`El::web_image`): `http:`, `https:`, or a
/// relative path/query/fragment that isn't scheme-relative (`//`). Rejects `mailto:`, `tel:`,
/// `sms:`, and other non-HTTP schemes.
#[doc(hidden)] pub fn check_image_url(url: &str) -> Result<String, OpenUrlError> {
    check_web_url(url)
}

/// `check` for browser history mutations (`Tx::push_url`, `Tx::replace_url`, `rune::web::push_url`,
/// `rune::web::replace_url`): accepts `http:`, `https:`, or a relative path/query/fragment that
/// isn't scheme-relative (`//`), on every target so cross-platform apps and headless tests validate
/// identically. Rejects `mailto:`, `tel:`, `sms:`, and other non-HTTP schemes.
#[doc(hidden)] pub fn check_history_url(url: &str) -> Result<String, OpenUrlError> {
    check_web_url(url)
}

#[doc(hidden)] pub fn check_link(url: &str, relative: bool) -> Result<String, OpenUrlError> {
    let url = url.trim();
    if url.is_empty() { return Err(OpenUrlError::Empty); }
    if url.len() > MAX_LEN
        || url.chars().any(|c| c.is_whitespace() || c.is_control()
            || matches!(c, '\\' | '"' | '<' | '>' | '`' | '^' | '{' | '|' | '}'))
        || bad_percent(url.as_bytes())
    {
        return Err(OpenUrlError::Invalid);
    }
    if relative && !url.starts_with("//") && url.find([':', '/', '?', '#']).is_none_or(|i| url.as_bytes()[i] != b':') {
        return Ok(url.to_owned());
    }
    let (scheme, rest) = url.split_once(':').ok_or(OpenUrlError::Invalid)?;
    if scheme.is_empty() || !scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        || !scheme.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')) {
        return Err(OpenUrlError::Invalid);
    }
    let canon_scheme = if scheme.eq_ignore_ascii_case("http") {
        "http"
    } else if scheme.eq_ignore_ascii_case("https") {
        "https"
    } else if scheme.eq_ignore_ascii_case("mailto") {
        "mailto"
    } else if scheme.eq_ignore_ascii_case("tel") {
        "tel"
    } else if scheme.eq_ignore_ascii_case("sms") {
        "sms"
    } else {
        return Err(OpenUrlError::UnsupportedScheme(scheme.to_ascii_lowercase()));
    };
    match canon_scheme {
        "http" | "https" => {
            let after = rest.strip_prefix("//").ok_or(OpenUrlError::Invalid)?;
            let tail_start = after.find(['/', '?', '#']).unwrap_or(after.len());
            let (authority, tail) = after.split_at(tail_start);
            if tail.contains(['[', ']']) || !valid_authority(authority) {
                return Err(OpenUrlError::Invalid);
            }
        }
        "mailto" => {
            if rest.is_empty() || rest.starts_with("//") || rest.contains(['[', ']']) {
                return Err(OpenUrlError::Invalid);
            }
        }
        "tel" => {
            if rest.is_empty()
                || rest.starts_with("//")
                || rest.contains(['[', ']'])
                || has_ussd_char(rest)
            {
                return Err(OpenUrlError::Invalid);
            }
        }
        "sms" => {
            let recipient = rest.split_once('?').map_or(rest, |(r, _)| r);
            if rest.is_empty()
                || rest.starts_with("//")
                || rest.contains(['[', ']'])
                || has_ussd_char(recipient)
            {
                return Err(OpenUrlError::Invalid);
            }
        }
        _ => unreachable!(),
    }
    let mut out = String::with_capacity(canon_scheme.len() + 1 + rest.len());
    out.push_str(canon_scheme);
    out.push(':');
    out.push_str(rest);
    Ok(out)
}

/// Rejects literal or percent-encoded `*` and `#` so `tel:` and `sms:` recipients cannot carry
/// USSD/MMI dialer codes.
fn has_ussd_char(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'*' | b'#' => return true,
            b'%' if i + 2 < bytes.len()
                && bytes[i + 1] == b'2'
                && matches!(bytes[i + 2], b'a' | b'A' | b'3') =>
            {
                return true;
            }
            _ => i += 1,
        }
    }
    false
}

fn bad_percent(bytes: &[u8]) -> bool {
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let (Some(&a), Some(&b)) = (bytes.get(i + 1), bytes.get(i + 2)) else { return true };
            if !a.is_ascii_hexdigit() || !b.is_ascii_hexdigit() || (a == b'0' && b == b'0') {
                return true;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    false
}

fn valid_authority(authority: &str) -> bool {
    let (userinfo, host_port) = match authority.rsplit_once('@') {
        Some((u, hp)) => (Some(u), hp),
        None => (None, authority),
    };
    if userinfo.is_some_and(|u| u.is_empty() || u.contains(['[', ']', '@'])) { return false; }
    let port = if let Some(rest) = host_port.strip_prefix('[') {
        let Some((ipv6, port)) = rest.split_once(']') else { return false };
        if ipv6.len() < 2 || !ipv6.contains(':') || ipv6.starts_with('.') || ipv6.contains("..")
            || !ipv6.chars().all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.'))
        {
            return false;
        }
        if !port.is_empty() && !port.starts_with(':') { return false; }
        port.strip_prefix(':')
    } else if host_port.contains(['[', ']']) {
        return false;
    } else {
        let (host, port) = match host_port.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (host_port, None),
        };
        if host.is_empty() || host.starts_with('.') || host.contains("..") || host.contains(['%', ':']) {
            return false;
        }
        port
    };
    port.is_none_or(|p| !p.is_empty() && p.parse::<u16>().is_ok())
}

/// Returns a log-safe form of `url` that strips credentials, non-root paths, query strings,
/// fragments, and `mailto:` recipients.
///
/// - `http:` and `https:` keep only `scheme://host[:port]` (or `scheme://host[:port]/` for a
///   bare root URL without userinfo), replacing any userinfo, non-root path, query, or fragment
///   with `/<redacted>`.
/// - `mailto:`, `tel:`, and `sms:` become `mailto:<redacted>`, `tel:<redacted>`, and `sms:<redacted>`.
/// - Relative or unrecognized URLs become `<redacted>`.
#[doc(hidden)] pub fn redact_url_for_log(url: &str) -> String {
    let url = url.trim();
    if let Some((scheme, rest)) = url.split_once(':') {
        if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
            let scheme_lower = if scheme.len() == 4 { "http" } else { "https" };
            if let Some(after) = rest.strip_prefix("//") {
                let tail_start = after.find(['/', '?', '#', '\\']).unwrap_or(after.len());
                let (authority, tail) = after.split_at(tail_start);
                let (has_userinfo, host_port) = match authority.rsplit_once('@') {
                    Some((_, hp)) => (true, hp),
                    None => (false, authority),
                };
                if valid_authority(host_port)
                    && !host_port.chars().any(|c| {
                        c.is_whitespace()
                            || c.is_control()
                            || matches!(c, '\\' | '"' | '<' | '>' | '`' | '^' | '{' | '|' | '}')
                    })
                {
                    let has_sensitive_tail = !tail.is_empty() && tail != "/";
                    if has_userinfo || has_sensitive_tail {
                        return [scheme_lower, "://", host_port, "/<redacted>"].concat();
                    }
                    return [scheme_lower, "://", host_port, tail].concat();
                }
            }
        } else if scheme.eq_ignore_ascii_case("mailto") {
            return "mailto:<redacted>".to_owned();
        } else if scheme.eq_ignore_ascii_case("tel") {
            return "tel:<redacted>".to_owned();
        } else if scheme.eq_ignore_ascii_case("sms") {
            return "sms:<redacted>".to_owned();
        }
    }
    "<redacted>".to_owned()
}

/// Formats the `stderr` failure line for an outgoing URL launch without leaking sensitive URL data.
///
/// When `redact_logs` is `true`, the URL is omitted completely (`<redacted>`). Otherwise,
/// [`redact_url_for_log`] keeps at most `scheme://host[:port]` and redacts userinfo, non-root
/// paths, query strings, fragments, and `mailto:` recipients.
#[doc(hidden)] pub fn format_failure_log(
    url: &str,
    redact_logs: bool,
    error: &dyn std::fmt::Display,
) -> String {
    if redact_logs {
        format!("rune: open_url(<redacted>): {error}")
    } else {
        format!("rune: open_url({}): {error}", redact_url_for_log(url))
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod pending;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use pending::{OpenUrlPending, OpenUrlReply};

#[cfg(test)]
mod tests {
    use super::redact_url_for_log;

    #[test]
    fn redact_url_for_log_splits_backslash_and_validates_authority() {
        for (raw, want) in [
            (r"https://example.com\secret\token", "https://example.com/<redacted>"),
            (r"https://example.com\", "https://example.com/<redacted>"),
            (r"https://user:pass@example.com\@evil", "https://example.com/<redacted>"),
            (r"https://user:pass@\evil", "<redacted>"),
            ("https://bad host.example/x", "<redacted>"),
            ("https://bad\thost.example/x", "<redacted>"),
            ("https://bad\x00host.example/x", "<redacted>"),
            ("https://bad\"host.example/x", "<redacted>"),
            ("https://bad<host.example/x", "<redacted>"),
            ("https://bad>host.example/x", "<redacted>"),
            ("https://bad`host.example/x", "<redacted>"),
            ("https://bad^host.example/x", "<redacted>"),
            ("https://bad{host.example/x", "<redacted>"),
            ("https://bad|host.example/x", "<redacted>"),
            ("https://bad}host.example/x", "<redacted>"),
            ("https://example.com:99999/secret", "<redacted>"),
            ("https://example.com:abc/secret", "<redacted>"),
            ("https://example.com:/secret", "<redacted>"),
            ("https://.example.com/secret", "<redacted>"),
            ("https://a..b.example/secret", "<redacted>"),
            ("https://example.com%2fsecret", "<redacted>"),
            ("https://[::1/secret", "<redacted>"),
            ("https://a:b:c/secret", "<redacted>"),
            ("https://@example.com/secret", "https://example.com/<redacted>"),
            ("http://münchen.de/straße?token=secret", "http://münchen.de/<redacted>"),
            ("https://[::1]:8443/secret", "https://[::1]:8443/<redacted>"),
            ("https://example.com/", "https://example.com/"),
            ("https://example.com:443", "https://example.com:443"),
            ("mailto:user@example.com?body=secret", "mailto:<redacted>"),
            ("tel:+1-415-555-0101", "tel:<redacted>"),
            ("TEL:+14155550101", "tel:<redacted>"),
            ("sms:+14155550101?body=secret", "sms:<redacted>"),
            ("SMS:+14155550101", "sms:<redacted>"),
        ] {
            assert_eq!(redact_url_for_log(raw), want, "{raw:?}");
        }
    }

    #[test]
    fn tel_and_sms_rejected_for_image_and_history_urls() {
        use super::{OpenUrlError, check_history_url, check_image_url};
        for (raw, scheme) in [
            ("mailto:a@example.com", "mailto"),
            ("tel:+1-415-555-0101", "tel"),
            ("sms:+14155550101?body=Join%20me", "sms"),
        ] {
            assert_eq!(check_image_url(raw), Err(OpenUrlError::UnsupportedScheme(scheme.into())));
            assert_eq!(check_history_url(raw), Err(OpenUrlError::UnsupportedScheme(scheme.into())));
        }
    }
}
