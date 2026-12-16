//! Open a link in the system's default handler: [`Tx::open_url`](crate::Tx::open_url).
//!
//! Only `http:`, `https:` and `mailto:` links open, the same set the web build allows. Anything
//! else (`file:`, custom app schemes, `javascript:`) is refused with
//! [`OpenUrlError::UnsupportedScheme`] before anything runs, as are empty links and links with
//! spaces or control characters. The check runs when the handler calls `open_url`; the open
//! itself happens once the handler's frame is done.
//!
//! macOS asks `NSWorkspace`, iOS asks `UIApplication`, Windows `ShellExecuteW`, Linux runs
//! `xdg-open`, and Android sends `Intent.ACTION_VIEW`. Headless runs and tests never open
//! anything: they keep the requests for
//! [`crate::Runtime::take_url_requests`].
//!
//! [`Tx::open_url_then`](crate::Tx::open_url_then) also hands the app what came of the open, on
//! a later frame, for an inline error or a link to copy instead. Failure logs redact userinfo,
//! non-root paths, query strings, fragments, and `mailto:` recipients by default; use
//! [`Tx::open_url_redacted`](crate::Tx::open_url_redacted) or
//! [`Tx::open_url_redacted_then`](crate::Tx::open_url_redacted_then) (and the `same_tab`
//! variants) to omit the URL completely from failure logs and debug output.

pub(crate) mod incoming;
pub(crate) mod instance;
pub(crate) mod scheme;
pub(crate) mod wayland;

const MAX_LEN: usize = 8192;

/// Why a link was refused or didn't open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenUrlError {
    /// Nothing to open.
    Empty,
    /// Not a link: too long, has whitespace or control characters, or lacks a scheme or host.
    Invalid,
    /// A scheme other than `http`, `https` or `mailto` (lowercased).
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
pub(crate) struct Link {
    pub url: String,
    /// `Tx::open_url_same_tab`: replace the page on web rather than open a tab.
    pub same_tab: bool,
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
            .field("redact_logs", &self.redact_logs)
            .field("opened", &self.opened)
            .finish()
    }
}

/// What `Tx::open_url_then` runs with the open's result.
pub(crate) type OpenedFn = Box<dyn FnOnce(crate::states::States<'_>, Result<(), OpenUrlError>, &mut crate::Tx)>;

/// A link's callback. `Tx` is `Clone`; clones share it and the runtime takes it once.
#[derive(Clone)]
pub(crate) struct Opened(std::rc::Rc<std::cell::Cell<Option<OpenedFn>>>);

impl Opened {
    pub(crate) fn take(&self) -> Option<OpenedFn> { self.0.take() }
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
    /// opened it; Linux whether `xdg-open` started, not whether it found a browser. The web can't see a
    /// blocked tab, since a tab opened without an opener is never handed back; it fails a link
    /// asked for outside a click or key press, which browsers block, and reports `Ok(())` for
    /// the rest. Headless runs and tests record the link and report `Ok(())`.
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
        self.cold_mut().open_urls.push(Link { url, same_tab: false, redact_logs: false, opened: Some(opened(on_result)) });
        Ok(())
    }

    /// [`Tx::open_url`](crate::Tx::open_url) for sensitive URLs (such as OAuth sign-in flows or
    /// magic links): omits the URL completely (including scheme and host) from failure logs and
    /// debug output. Headless runs and tests still record the validated URL in
    /// [`crate::Runtime::take_url_requests`].
    pub fn open_url_redacted(&mut self, url: &str) -> Result<(), OpenUrlError> {
        let url = check(url)?;
        self.cold_mut().open_urls.push(Link { url, same_tab: false, redact_logs: true, opened: None });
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
        self.cold_mut().open_urls.push(Link { url, same_tab: false, redact_logs: true, opened: Some(opened(on_result)) });
        Ok(())
    }

    /// [`Tx::open_url_same_tab`](crate::Tx::open_url_same_tab) with
    /// [`Tx::open_url_then`](crate::Tx::open_url_then)'s result. On web a link the app's
    /// `same_tab_router` handles, or one the browser loads, reports `Ok(())`.
    pub fn open_url_same_tab_then<S: 'static>(&mut self, url: &str, on_result: impl FnOnce(&mut S, Result<(), OpenUrlError>, &mut crate::Tx) + 'static) -> Result<(), OpenUrlError> {
        let url = check_same_tab(url)?;
        self.cold_mut().open_urls.push(Link { url, same_tab: true, redact_logs: false, opened: Some(opened(on_result)) });
        Ok(())
    }

    /// [`Tx::open_url_same_tab`](crate::Tx::open_url_same_tab) for sensitive URLs: omits the URL
    /// completely from failure logs and debug output. Headless runs and tests still record the
    /// validated URL in [`crate::Runtime::take_url_requests`].
    pub fn open_url_same_tab_redacted(&mut self, url: &str) -> Result<(), OpenUrlError> {
        let url = check_same_tab(url)?;
        self.cold_mut().open_urls.push(Link { url, same_tab: true, redact_logs: true, opened: None });
        Ok(())
    }

    /// [`Tx::open_url_same_tab_then`](crate::Tx::open_url_same_tab_then) for sensitive URLs:
    /// omits the URL completely from failure logs and debug output while still reporting
    /// `Result<(), OpenUrlError>` to `on_result` on a later frame. Headless runs and tests
    /// still record the validated URL in [`crate::Runtime::take_url_requests`].
    pub fn open_url_same_tab_redacted_then<S: 'static>(&mut self, url: &str, on_result: impl FnOnce(&mut S, Result<(), OpenUrlError>, &mut crate::Tx) + 'static) -> Result<(), OpenUrlError> {
        let url = check_same_tab(url)?;
        self.cold_mut().open_urls.push(Link { url, same_tab: true, redact_logs: true, opened: Some(opened(on_result)) });
        Ok(())
    }
}

fn opened<S: 'static>(on_result: impl FnOnce(&mut S, Result<(), OpenUrlError>, &mut crate::Tx) + 'static) -> Opened {
    let f: OpenedFn = Box::new(move |s, result, tx| {
        // None once the playground has dropped the stage that asked.
        if let Some(s) = s.cast::<S>() { on_result(s, result, tx); }
    });
    Opened(std::rc::Rc::new(std::cell::Cell::new(Some(f))))
}

/// Whether `url` starts with a URI scheme (`scheme:...`) before any `/`, `?` or `#`,
/// excluding scheme-relative `//...` references.
pub(crate) fn has_scheme(url: &str) -> bool {
    let url = url.trim();
    !url.starts_with("//") && url.find([':', '/', '?', '#']).is_some_and(|i| url.as_bytes()[i] == b':')
}

/// The link to open, trimmed and with a lowercase scheme, or why it can't be.
pub(crate) fn check(url: &str) -> Result<String, OpenUrlError> { check_link(url, false) }

/// `check` for a same-tab link: on web a link without a scheme (`/notes/42`, `?q=a`, `#top`)
/// is relative to the page, and the browser resolves it.
pub(crate) fn check_same_tab(url: &str) -> Result<String, OpenUrlError> { check_link(url, cfg!(target_arch = "wasm32")) }

/// `check` for a web `<a href>` (the accessibility mirror and `--html` export): `http:`,
/// `https:`, `mailto:`, or a relative path/query/fragment that isn't scheme-relative (`//`).
pub(crate) fn check_href(url: &str) -> Result<String, OpenUrlError> { check_link(url, true) }

/// `check` for a display-only web `<img src>` (`El::web_image`): `http:`, `https:`, or a
/// relative path/query/fragment that isn't scheme-relative (`//`). Rejects `mailto:` and
/// non-HTTP schemes.
pub(crate) fn check_image_url(url: &str) -> Result<String, OpenUrlError> {
    let checked = check_link(url, true)?;
    if checked.starts_with("mailto:") {
        return Err(OpenUrlError::UnsupportedScheme("mailto".into()));
    }
    Ok(checked)
}

/// `check` for browser history mutations (`Tx::push_url`, `Tx::replace_url`, `rune::web::push_url`,
/// `rune::web::replace_url`): accepts `http:`, `https:`, or a relative path/query/fragment that
/// isn't scheme-relative (`//`), on every target so cross-platform apps and headless tests validate
/// identically. Rejects `mailto:` and non-HTTP schemes.
pub(crate) fn check_history_url(url: &str) -> Result<String, OpenUrlError> {
    let checked = check_link(url, true)?;
    if checked.starts_with("mailto:") {
        return Err(OpenUrlError::UnsupportedScheme("mailto".into()));
    }
    Ok(checked)
}

fn check_link(url: &str, relative: bool) -> Result<String, OpenUrlError> {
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
        _ => unreachable!(),
    }
    let mut out = String::with_capacity(canon_scheme.len() + 1 + rest.len());
    out.push_str(canon_scheme);
    out.push(':');
    out.push_str(rest);
    Ok(out)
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
/// - `mailto:` becomes `mailto:<redacted>`.
/// - Relative or unrecognized URLs become `<redacted>`.
pub(crate) fn redact_url_for_log(url: &str) -> String {
    let url = url.trim();
    if let Some((scheme, rest)) = url.split_once(':') {
        if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
            let scheme_lower = if scheme.len() == 4 { "http" } else { "https" };
            if let Some(after) = rest.strip_prefix("//") {
                let tail_start = after.find(['/', '?', '#']).unwrap_or(after.len());
                let (authority, tail) = after.split_at(tail_start);
                let (has_userinfo, host_port) = match authority.rsplit_once('@') {
                    Some((_, hp)) => (true, hp),
                    None => (false, authority),
                };
                if !host_port.is_empty()
                    && !host_port.chars().any(|c| c.is_whitespace() || c.is_control())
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
        }
    }
    "<redacted>".to_owned()
}

/// Formats the `stderr` failure line for an outgoing URL launch without leaking sensitive URL data.
///
/// When `redact_logs` is `true`, the URL is omitted completely (`<redacted>`). Otherwise,
/// [`redact_url_for_log`] keeps at most `scheme://host[:port]` and redacts userinfo, non-root
/// paths, query strings, fragments, and `mailto:` recipients.
pub(crate) fn format_failure_log(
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

/// Opens `link` through the platform handler (or browser on web) and logs failures.
pub(crate) fn open_system(link: &Link) -> Result<(), OpenUrlError> {
    #[cfg(target_arch = "wasm32")]
    let opened = if link.same_tab {
        crate::platform::web::open_url_same_tab(&link.url).map_err(OpenUrlError::Failed)
    } else {
        open(&link.url)
    };
    #[cfg(target_os = "ios")]
    let opened = crate::platform::ios::links::open_url(&link.url, link.redact_logs);
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios")))]
    let opened = open(&link.url);
    if let Err(e) = &opened {
        eprintln!("{}", format_failure_log(&link.url, link.redact_logs, e));
    }
    opened
}

/// Opens `link` on Unix desktop with an optional Wayland `XDG_ACTIVATION_TOKEN` and logs failures.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
pub(crate) fn open_system_with_token(link: &Link, token: Option<&str>) -> Result<(), OpenUrlError> {
    let opened = wayland::open_xdg(&link.url, token);
    if let Err(e) = &opened {
        eprintln!("{}", format_failure_log(&link.url, link.redact_logs, e));
    }
    opened
}

#[cfg(target_arch = "wasm32")]
fn open(url: &str) -> Result<(), OpenUrlError> { crate::platform::web::open_url(url).map_err(OpenUrlError::Failed) }

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn open(url: &str) -> Result<(), OpenUrlError> {
    use rune_objc::{AnyObject, BOOL, autoreleasepool, class, from_objc_bool, msg_send};
    autoreleasepool(|| {
        let url = build_macos_url(url).ok_or(OpenUrlError::Invalid)?;
        // SAFETY: NSWorkspace's shared instance lives for the process; `openURL:` takes an NSURL
        // and returns BOOL. Handlers run on the UI thread.
        unsafe {
            let workspace: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
            if workspace.is_null() { return Err(OpenUrlError::Failed("NSWorkspace unavailable".into())); }
            let opened: BOOL = msg_send![workspace, openURL: url.as_ptr()];
            if from_objc_bool(opened) { Ok(()) } else { Err(OpenUrlError::Failed("no app opened it".into())) }
        }
    })
}

#[cfg(target_os = "macos")]
fn build_macos_url(url: &str) -> Option<rune_objc::Retained<rune_objc::foundation::NSURL>> {
    use rune_objc::NSString;
    use rune_objc::foundation::{NSURL, NSURLComponents};
    let ns = NSString::from_str(&encode_outside_host(url));
    // Foundation IDNA-encodes the host (UTS 46, as Chrome's URL parser does) in `URLWithString:`
    // for apps linked with the macOS 14 SDK, and in `NSURLComponents` from macOS 13.
    NSURL::with_string(&ns).or_else(|| NSURLComponents::with_string(&ns).and_then(|c| c.url()))
}

/// Percent-encodes non-ASCII bytes everywhere but an http(s) link's host, which Foundation
/// IDNA-encodes. Only the host is left for it to fix, so it leaves existing `%XX` escapes alone.
#[cfg(any(target_vendor = "apple", test))]
pub(crate) fn encode_outside_host(url: &str) -> std::borrow::Cow<'_, str> {
    if url.is_ascii() { return std::borrow::Cow::Borrowed(url); }
    let host = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")).map(|after| {
        let start = url.len() - after.len();
        let authority = &after[..after.find(['/', '?', '#']).unwrap_or(after.len())];
        let host_start = authority.rfind('@').map_or(0, |i| i + 1);
        let host_end = authority[host_start..].find(':').map_or(authority.len(), |i| host_start + i);
        start + host_start..start + host_end
    });
    let host = host.unwrap_or(0..0);
    let mut out = String::with_capacity(url.len() + 16);
    let encode = |out: &mut String, part: &str| for &b in part.as_bytes() {
        if b < 0x80 {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            write!(out, "%{b:02X}").ok();
        }
    };
    encode(&mut out, &url[..host.start]);
    out.push_str(&url[host.clone()]);
    encode(&mut out, &url[host.end..]);
    std::borrow::Cow::Owned(out)
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn open(url: &str) -> Result<(), OpenUrlError> {
    use rune_win32::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (verb, target) = (wide("open"), wide(url));
    // SAFETY: both strings are NUL-terminated and outlive the call; the other pointers are null.
    let result = unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), target.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL) };
    // Values above 32 are success.
    if result as usize > 32 { Ok(()) } else { Err(OpenUrlError::Failed(format!("ShellExecute returned {}", result as usize))) }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
fn open(url: &str) -> Result<(), OpenUrlError> {
    wayland::open_xdg(url, None)
}

#[cfg(target_os = "android")]
fn open(url: &str) -> Result<(), OpenUrlError> {
    crate::platform::android::open_url(url).map_err(OpenUrlError::Failed)
}

#[cfg(not(any(target_arch = "wasm32", target_os = "macos", target_os = "ios", target_os = "windows", target_os = "android", all(unix, not(any(target_os = "ios", target_os = "android"))))))]
fn open(_: &str) -> Result<(), OpenUrlError> { Err(OpenUrlError::Failed("this platform can't open links".into())) }

#[cfg(test)]
mod tests;
