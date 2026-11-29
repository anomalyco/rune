//! Open a link in the system's default handler: [`Tx::open_url`](crate::Tx::open_url).
//!
//! Only `http:`, `https:` and `mailto:` links open, the same set the web build allows. Anything
//! else (`file:`, custom app schemes, `javascript:`) is refused with
//! [`OpenUrlError::UnsupportedScheme`] before anything runs, as are empty links and links with
//! spaces or control characters. The check runs when the handler calls `open_url`; the open
//! itself happens once the handler's frame is done.
//!
//! macOS asks `NSWorkspace`, Windows `ShellExecuteW`, Linux runs `xdg-open`, and Android sends
//! `Intent.ACTION_VIEW`. Headless runs and tests never open anything: they keep the requests for
//! [`crate::Runtime::take_url_requests`].
//!
//! [`Tx::open_url_then`](crate::Tx::open_url_then) also hands the app what came of the open, on
//! a later frame, for an inline error or a link to copy instead.

pub(crate) mod incoming;
pub(crate) mod instance;
pub(crate) mod scheme;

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

/// A link a handler asked to open, already checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Link {
    pub url: String,
    /// `Tx::open_url_same_tab`: replace the page on web rather than open a tab.
    pub same_tab: bool,
    /// `Tx::open_url_then`: what runs with the open's result.
    pub opened: Option<Opened>,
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
    /// .on_press_tx(|_: &mut App, tx: &mut Tx| {
    ///     let _ = tx.open_url_then("https://example.com/", |s: &mut App, result, _| {
    ///         s.link_error = result.err().map(|e| e.to_string());
    ///     });
    /// })
    /// # ;
    /// ```
    pub fn open_url_then<S: 'static>(&mut self, url: &str, on_result: impl FnOnce(&mut S, Result<(), OpenUrlError>, &mut crate::Tx) + 'static) -> Result<(), OpenUrlError> {
        let url = check(url)?;
        self.cold_mut().open_urls.push(Link { url, same_tab: false, opened: Some(opened(on_result)) });
        Ok(())
    }

    /// [`Tx::open_url_same_tab`](crate::Tx::open_url_same_tab) with
    /// [`Tx::open_url_then`](crate::Tx::open_url_then)'s result. On web a link the app's
    /// `same_tab_router` handles, or one the browser loads, reports `Ok(())`.
    pub fn open_url_same_tab_then<S: 'static>(&mut self, url: &str, on_result: impl FnOnce(&mut S, Result<(), OpenUrlError>, &mut crate::Tx) + 'static) -> Result<(), OpenUrlError> {
        let url = check_same_tab(url)?;
        self.cold_mut().open_urls.push(Link { url, same_tab: true, opened: Some(opened(on_result)) });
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
    let scheme = scheme.to_ascii_lowercase();
    if scheme.is_empty() || !scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        || !scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
        return Err(OpenUrlError::Invalid);
    }
    match scheme.as_str() {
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
        _ => return Err(OpenUrlError::UnsupportedScheme(scheme)),
    }
    Ok(format!("{scheme}:{rest}"))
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

impl crate::runtime::HostState {
    /// Opens `link`, or records it off a window, where it counts as taken.
    pub(crate) fn open_link(&mut self, link: &Link) -> Result<(), OpenUrlError> {
        if !self.open_urls_natively {
            self.push_url_request(link.url.clone());
            return Ok(());
        }
        #[cfg(target_arch = "wasm32")]
        let opened = if link.same_tab { crate::platform::web::open_url_same_tab(&link.url).map_err(OpenUrlError::Failed) } else { open(&link.url) };
        #[cfg(not(target_arch = "wasm32"))]
        let opened = open(&link.url);
        if let Err(e) = &opened { eprintln!("rune: open_url({}): {e}", link.url); }
        opened
    }
}

impl crate::runtime::RuntimeCore {
    pub(crate) fn open_urls(&mut self, links: Vec<Link>) {
        self.open_urls_with(links, crate::runtime::HostState::open_link);
    }

    /// `open_urls` with the opener as a seam, for tests: each `Tx::open_url_then` callback is
    /// queued with its link's result.
    pub(crate) fn open_urls_with(&mut self, links: Vec<Link>, mut open: impl FnMut(&mut crate::runtime::HostState, &Link) -> Result<(), OpenUrlError>) {
        for link in links {
            let result = open(&mut self.host, &link);
            if let Some(f) = link.opened.as_ref().and_then(Opened::take) { self.url_opened(f, result); }
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn open(url: &str) -> Result<(), OpenUrlError> { crate::platform::web::open_url(url).map_err(OpenUrlError::Failed) }

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn open(url: &str) -> Result<(), OpenUrlError> {
    use objc2::{class, msg_send, rc::autoreleasepool};
    // SAFETY: NSWorkspace's shared instance lives for the process; `openURL:` takes an NSURL
    // and returns BOOL. Handlers run on the UI thread.
    autoreleasepool(|_| unsafe {
        let url = build_macos_url(url).ok_or(OpenUrlError::Invalid)?;
        let workspace: *mut objc2::runtime::AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
        if workspace.is_null() { return Err(OpenUrlError::Failed("NSWorkspace unavailable".into())); }
        let opened: objc2::runtime::Bool = msg_send![workspace, openURL: &*url];
        if opened.as_bool() { Ok(()) } else { Err(OpenUrlError::Failed("no app opened it".into())) }
    })
}

#[cfg(target_os = "macos")]
fn build_macos_url(url: &str) -> Option<objc2::rc::Retained<objc2_foundation::NSURL>> {
    use objc2_foundation::{NSString, NSURL, NSURLComponents};
    let ns = NSString::from_str(&encode_outside_host(url));
    // Foundation IDNA-encodes the host (UTS 46, as Chrome's URL parser does) in `URLWithString:`
    // for apps linked with the macOS 14 SDK, and in `NSURLComponents` from macOS 13.
    NSURL::URLWithString(&ns).or_else(|| NSURLComponents::componentsWithString(&ns).and_then(|c| c.URL()))
}

/// Percent-encodes non-ASCII bytes everywhere but an http(s) link's host, which Foundation
/// IDNA-encodes. Only the host is left for it to fix, so it leaves existing `%XX` escapes alone.
#[cfg(any(target_os = "macos", test))]
fn encode_outside_host(url: &str) -> std::borrow::Cow<'_, str> {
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
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (verb, target) = (wide("open"), wide(url));
    // SAFETY: both strings are NUL-terminated and outlive the call; the other pointers are null.
    let result = unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), target.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL) };
    // Values above 32 are success.
    if result as usize > 32 { Ok(()) } else { Err(OpenUrlError::Failed(format!("ShellExecute returned {}", result as usize))) }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
fn open(url: &str) -> Result<(), OpenUrlError> {
    debug_assert!(!url.starts_with('-'));
    // xdg-open's argument loop rejects `--` as an unknown option; `check` guarantees a scheme prefix.
    let mut child = std::process::Command::new("xdg-open").arg(url)
        .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
        .spawn().map_err(|e| OpenUrlError::Failed(e.to_string()))?;
    // Reap it so it doesn't linger as a zombie.
    std::thread::spawn(move || { child.wait().ok(); });
    Ok(())
}

#[cfg(target_os = "android")]
fn open(url: &str) -> Result<(), OpenUrlError> {
    crate::platform::android::open_url(url).map_err(OpenUrlError::Failed)
}

#[cfg(not(any(target_arch = "wasm32", target_os = "macos", target_os = "windows", target_os = "android", all(unix, not(any(target_os = "ios", target_os = "android"))))))]
fn open(_: &str) -> Result<(), OpenUrlError> { Err(OpenUrlError::Failed("this platform can't open links".into())) }

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cx, Env, Runtime, el::{El, el}};

    #[test]
    fn allows_web_and_mail_links_only() {
        assert_eq!(check("  https://example.com/a?b=1#c ").as_deref(), Ok("https://example.com/a?b=1#c"));
        assert_eq!(check("HTTP://example.com").as_deref(), Ok("http://example.com"));
        assert_eq!(check("https://[::1]:8080/path").as_deref(), Ok("https://[::1]:8080/path"));
        assert_eq!(check("mailto:someone@example.com?subject=Hi").as_deref(), Ok("mailto:someone@example.com?subject=Hi"));
        assert_eq!(check("file:///etc/passwd"), Err(OpenUrlError::UnsupportedScheme("file".into())));
        assert_eq!(check("JavaScript:alert(1)"), Err(OpenUrlError::UnsupportedScheme("javascript".into())));
        assert_eq!(check("myapp://do/thing"), Err(OpenUrlError::UnsupportedScheme("myapp".into())));
        assert_eq!(check(""), Err(OpenUrlError::Empty));
        assert_eq!(check("  "), Err(OpenUrlError::Empty));
        for bad in [
            "example.com", "https:", "https://", "https:///x", "https://a b", "https://a\n.com",
            "mailto:", "mailto://example.com", "1http://x", "://x",
            "https://\\evil.com", "https://example.com/\"--flag", "https://example.com/a\\b",
            "https://example.com/%ZZ", "https://example.com/%00", "https://example.com/%2",
            "https://@/", "https://user@/", "https://:80/", "https://example.com:abc/",
            "https://evil%2f.com/", "https://.example.com", "https://a..b.com",
            "https://example.com/a[0]", "https://[not-ipv6]/", "https://[::1]abc/",
        ] {
            assert_eq!(check(bad), Err(OpenUrlError::Invalid), "{bad:?}");
        }
    }

    #[test]
    fn same_tab_links_may_be_relative_only_on_web() {
        for relative in ["/", "/notes/42", "/notes//42", "notes/42?x=1", "?q=a", "?//x", "#top", "#//x", "./a", "../c", "a/b:c"] {
            assert_eq!(check_link(relative, true).as_deref(), Ok(relative), "{relative:?}");
            assert_eq!(check_link(relative, false), Err(OpenUrlError::Invalid), "{relative:?}");
        }
        assert_eq!(check_link("  /notes/42 ", true).as_deref(), Ok("/notes/42"));
        assert_eq!(check_link("  /notes/42 ", false), Err(OpenUrlError::Invalid));
        assert_eq!(check_link("javascript:alert(1)", true), Err(OpenUrlError::UnsupportedScheme("javascript".into())));
        assert_eq!(check_link("/a b", true), Err(OpenUrlError::Invalid));
        assert_eq!(check_link("HTTPS://example.com/x", true).as_deref(), Ok("https://example.com/x"));
        assert_eq!(check_same_tab("/notes/42"), Err(OpenUrlError::Invalid), "native has no page to resolve against");
    }

    #[test]
    fn scheme_relative_and_authority_like_links_are_refused() {
        for bad in [
            "//evil.example/x", "//evil.example", "//evil.example:8080/x",
            "//user@evil.example/x", "//evil.example?q=1#top", "//https://evil.example/x",
            "//", "///evil.example/x", "////evil.example/x",
            "  //evil.example/x  ", "\t//evil.example/x", "\n//evil.example/x",
            "\r//evil.example/x", "\u{00a0}//evil.example/x",
            "\x00//evil.example/x", "\x01//evil.example/x", "\x1f//evil.example/x",
            "\x7f//evil.example/x", " \x01//evil.example/x",
            "/\t/evil.example/x", "/\n/evil.example/x", "/\r/evil.example/x",
            "/ /evil.example/x", "/\x00/evil.example/x",
            "\\\\evil.example/x", "/\\evil.example/x", "\\/evil.example/x",
            "\\evil.example/x", "  /\\evil.example/x", "  \\\\evil.example/x",
            "///\\evil.example/x",
        ] {
            assert_eq!(check_link(bad, true), Err(OpenUrlError::Invalid), "web: {bad:?}");
            assert_eq!(check_link(bad, false), Err(OpenUrlError::Invalid), "native: {bad:?}");
        }
    }

    #[test]
    fn check_href_blocks_unsafe_schemes_and_allows_web_and_relative_links() {
        for (raw, want) in [
            ("http://example.com/a?b=1#c", "http://example.com/a?b=1#c"),
            ("HTTP://example.com/a", "http://example.com/a"),
            ("https://example.com/docs?a=1&b=2", "https://example.com/docs?a=1&b=2"),
            ("  HTTPS://example.com/docs  ", "https://example.com/docs"),
            ("mailto:someone@example.com?subject=Hi", "mailto:someone@example.com?subject=Hi"),
            ("MAILTO:someone@example.com", "mailto:someone@example.com"),
            ("/", "/"),
            ("/docs", "/docs"),
            ("  /notes/42 ", "/notes/42"),
            ("notes/42?x=1", "notes/42?x=1"),
            ("?q=a", "?q=a"),
            ("#install", "#install"),
            ("./a", "./a"),
            ("../c", "../c"),
            ("a/b:c", "a/b:c"),
        ] {
            assert_eq!(check_href(raw).as_deref(), Ok(want), "{raw:?}");
        }
        for bad in [
            "", "   ",
            "javascript:alert(1)", "JAVASCRIPT:alert(1)", "JaVaScRiPt:void(0)",
            "javascript://%0aalert(1)",
            "  javascript:alert(1)  ", "\tjavascript:alert(1)", "\njavascript:alert(1)",
            "\rjavascript:alert(1)", "\x0cjavascript:alert(1)", "\u{00a0}javascript:alert(1)",
            "\x00javascript:alert(1)", "\x01javascript:alert(1)", "\x1fjavascript:alert(1)",
            "\x7fjavascript:alert(1)", " \x01javascript:alert(1)",
            "java\tscript:alert(1)", "java\nscript:alert(1)", "java\rscript:alert(1)",
            "java\x00script:alert(1)",
            "data:text/html,<script>alert(1)</script>", "data:text/html;base64,PHNjcmlwdD4=",
            "DATA:text/plain,hi", "  DaTa:text/plain,hi",
            "vbscript:msgbox(1)", "VbScript:msgbox(1)", " \tVBSCRIPT:msgbox(1)",
            "file:///etc/passwd", "blob:https://example.com/1",
            "//evil.example/x", "///evil.example/x", "  //evil.example/x",
            "/\\evil.example/x", "\\\\evil.example/x",
            "\x00https://example.com", "\x01/docs", "/docs\x00",
        ] {
            assert!(check_href(bad).is_err(), "must refuse {bad:?}");
        }
    }

    #[test]
    fn headless_runs_record_the_request_and_open_nothing() {
        fn view(seen: &Vec<&'static str>, _: &mut Cx<Vec<&'static str>>) -> El {
            let _ = seen;
            el().key("btn").size(10.0, 10.0).on_press_tx(|seen: &mut Vec<&'static str>, tx| {
                seen.push("handler");
                tx.open_url("https://example.com/clicked").unwrap();
            })
        }
        let mut rt = Runtime::new(Vec::new(), view, (50.0, 50.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let mut results = Vec::new();
        rt.update(|_, tx| {
            results.push(tx.open_url("https://example.com/docs"));
            results.push(tx.open_url("file:///etc/hosts"));
            results.push(tx.open_url("mailto:a@example.com"));
            results.push(tx.open_url_same_tab("https://example.com/here"));
        });
        rt.pointer_down(5.0, 5.0);
        rt.pointer_up(5.0, 5.0);
        rt.frame(0.0);
        assert_eq!(results, [Ok(()), Err(OpenUrlError::UnsupportedScheme("file".into())), Ok(()), Ok(())]);
        assert_eq!(rt.take_url_requests(), [
            "https://example.com/docs",
            "mailto:a@example.com",
            "https://example.com/here",
            "https://example.com/clicked",
        ]);
        assert!(rt.take_url_requests().is_empty());
    }

    #[test]
    fn open_url_then_hands_the_app_each_open_result_on_a_later_frame() {
        type Seen = Vec<(&'static str, Result<(), OpenUrlError>)>;
        let mut rt = Runtime::new(Seen::new(), |_, _| el().size(10.0, 10.0), (50.0, 50.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let mut refused = None;
        rt.update(|_, tx| {
            tx.open_url_then("https://example.com/docs", |seen: &mut Seen, result, _| seen.push(("docs", result))).unwrap();
            refused = Some(tx.open_url_then("file:///etc/hosts", |seen: &mut Seen, result, _| seen.push(("file", result))));
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(refused, Some(Err(OpenUrlError::UnsupportedScheme("file".into()))));
        assert_eq!(rt.state, [("docs", Ok(()))], "a recorded link counts as taken; a refused one never calls back");
        assert_eq!(rt.take_url_requests(), ["https://example.com/docs"]);

        rt.state.clear();
        let link = |url: &str, name: &'static str| Link {
            url: url.into(),
            same_tab: false,
            opened: Some(opened(move |seen: &mut Seen, result, _| seen.push((name, result)))),
        };
        let links = vec![link("https://example.com/a", "a"), Link { opened: None, ..link("https://example.com/b", "b") }, link("https://example.com/c", "c")];
        rt.core_mut().open_urls_with(links, |_, link| {
            if link.url.ends_with("/a") { Ok(()) } else { Err(OpenUrlError::Failed("blocked".into())) }
        });
        assert!(!rt.core().rests(), "a queued result asks for a frame");
        assert!(rt.keys_queued(), "a hidden window, say behind the browser, steps a frame to deliver it");
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state, [("a", Ok(())), ("c", Err(OpenUrlError::Failed("blocked".into())))]);
        assert!(rt.take_url_requests().is_empty(), "the seam's opener stands in for the host");
    }

    #[test]
    fn macos_url_prep_preserves_host_and_encodes_rest() {
        assert_eq!(encode_outside_host("https://münchen.de"), "https://münchen.de");
        assert_eq!(
            encode_outside_host("https://münchen.de/a%20b/straße?q=café%20latte#ü%20x"),
            "https://münchen.de/a%20b/stra%C3%9Fe?q=caf%C3%A9%20latte#%C3%BC%20x",
        );
        assert_eq!(
            encode_outside_host("https://üser%201:päss@münchen.de:8443/straße"),
            "https://%C3%BCser%201:p%C3%A4ss@münchen.de:8443/stra%C3%9Fe",
        );
        assert_eq!(
            encode_outside_host("https://[::1]:8080/straße"),
            "https://[::1]:8080/stra%C3%9Fe",
        );
        assert_eq!(
            encode_outside_host("mailto:user@münchen.de?subject=Grüß%20Gott"),
            "mailto:user@m%C3%BCnchen.de?subject=Gr%C3%BC%C3%9F%20Gott",
        );
        assert_eq!(
            encode_outside_host("https://example.com/a%20b?c=%2F"),
            "https://example.com/a%20b?c=%2F",
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_build_url_idna_encodes_host_without_double_encoding() {
        use objc2::rc::autoreleasepool;
        use objc2_foundation::{NSString, NSURLComponents};
        autoreleasepool(|_| {
            for (input, want) in [
                ("https://münchen.de", "https://xn--mnchen-3ya.de"),
                ("https://MÜNCHEN.DE/Path", "https://xn--mnchen-3ya.de/Path"),
                ("https://faß.de/", "https://xn--fa-hia.de/"),
                ("https://日本語.jp/パス", "https://xn--wgv71a119e.jp/%E3%83%91%E3%82%B9"),
                ("https://a\u{3002}b.example/", "https://a.b.example/"),
                ("https://e\u{0301}.example/", "https://xn--9ca.example/"),
                (
                    "https://münchen.de/a%20b/straße?q=café%20latte#ü%20x",
                    "https://xn--mnchen-3ya.de/a%20b/stra%C3%9Fe?q=caf%C3%A9%20latte#%C3%BC%20x",
                ),
                (
                    "https://üser%201:päss@münchen.de:8443/a%20b/ü",
                    "https://%C3%BCser%201:p%C3%A4ss@xn--mnchen-3ya.de:8443/a%20b/%C3%BC",
                ),
                ("https://example.com/café%20latte", "https://example.com/caf%C3%A9%20latte"),
                (
                    "mailto:user@münchen.de?subject=Grüß%20Gott",
                    "mailto:user@m%C3%BCnchen.de?subject=Gr%C3%BC%C3%9F%20Gott",
                ),
            ] {
                let built = build_macos_url(input).unwrap_or_else(|| panic!("expected NSURL for {input:?}"));
                let got = built.absoluteString().expect("absoluteString").to_string();
                assert_eq!(got, want, "{input:?}");
            }
            assert!(build_macos_url("https://-münchen.de/").is_none(), "invalid IDNA host must be rejected");
            // The macOS 13 fallback path (NSURLComponents) must also IDNA-encode the host without
            // double-encoding existing %XX escapes in the path, query, or fragment.
            let prepared = encode_outside_host("https://münchen.de/a%20b/straße?q=café%20latte#ü%20x");
            let fallback = NSURLComponents::componentsWithString(&NSString::from_str(&prepared))
                .and_then(|c| c.URL())
                .expect("NSURLComponents fallback");
            assert_eq!(
                fallback.absoluteString().expect("absoluteString").to_string(),
                "https://xn--mnchen-3ya.de/a%20b/stra%C3%9Fe?q=caf%C3%A9%20latte#%C3%BC%20x",
            );
        });
    }
}
