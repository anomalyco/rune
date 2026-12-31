//! Open a link in the system's default handler: [`Tx::open_url`](crate::Tx::open_url).
//!
//! Only `http:`, `https:`, `mailto:`, `tel:` and `sms:` links open, the same set the web build allows. Anything
//! else (`file:`, custom app schemes, `javascript:`) is refused with
//! [`OpenUrlError::UnsupportedScheme`] before anything runs, as are empty links and links with
//! spaces or control characters. The check runs when the handler calls `open_url`; the open
//! itself happens once the handler's frame is done.
//!
//! macOS asks `NSWorkspace`, iOS asks `UIApplication`, Windows `ShellExecuteW`, Linux tries
//! `org.freedesktop.portal.OpenURI` (with `dbus`) and falls back to `xdg-open`, and Android sends
//! `Intent.ACTION_DIAL` (`tel:`), `Intent.ACTION_SENDTO` (`sms:`),
//! or `Intent.ACTION_VIEW`. Headless runs and tests never open
//! anything: they keep the requests for
//! [`crate::Runtime::take_url_requests`].
//!
//! [`Tx::open_url_then`](crate::Tx::open_url_then) also hands the app what came of the open, on
//! a later frame, for an inline error or a link to copy instead. Failure logs redact userinfo,
//! non-root paths, query strings, fragments, and `mailto:`/`tel:`/`sms:` recipients by default; use
//! [`Tx::open_url_redacted`](crate::Tx::open_url_redacted) or
//! [`Tx::open_url_redacted_then`](crate::Tx::open_url_redacted_then) (and the `same_tab`
//! variants) to omit the URL completely from failure logs and debug output.

#[doc(hidden)] pub mod incoming;
#[doc(hidden)] pub mod instance;
#[doc(hidden)] pub mod scheme;
#[doc(hidden)] pub mod wayland;

pub use rune_el::open_url::{HistoryAction, HistoryRequest, OpenUrlError};
#[doc(hidden)] pub use rune_el::open_url::{
    Link, Opened, OpenedFn, check, check_href, check_http_url, check_image_url, format_failure_log,
};
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use rune_el::open_url::OpenUrlReply;
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub use rune_el::open_url::check_history_url;
#[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
#[doc(hidden)] pub use rune_el::open_url::check_same_tab;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use rune_el::open_url::{check_link, has_scheme, opened, redact_url_for_log};

/// Opens `link` through the platform handler (or browser on web) and logs failures.
#[doc(hidden)] pub fn open_system(link: &Link) -> Result<(), OpenUrlError> {
    #[cfg(target_arch = "wasm32")]
    let opened = if link.same_tab {
        rune_host::platform::target_hooks::web_open_url_same_tab(&link.url)
            .map_err(OpenUrlError::Failed)
    } else {
        open(&link.url)
    };
    #[cfg(target_os = "ios")]
    let opened = if link.in_app {
        rune_host::platform::target_hooks::ios_open_in_app_browser(&link.url)
    } else {
        rune_host::platform::target_hooks::ios_open_url(&link.url, link.redact_logs)
    };
    #[cfg(target_os = "android")]
    let opened = if link.in_app {
        rune_host::platform::target_hooks::android_open_in_app_browser(&link.url)
            .map_err(OpenUrlError::Failed)
    } else {
        open(&link.url)
    };
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    let opened = open(&link.url);
    if let Err(e) = &opened {
        eprintln!("{}", format_failure_log(&link.url, link.redact_logs, e));
    }
    opened
}

/// Opens `link` off the UI thread on Unix desktop with an optional Wayland
/// `XDG_ACTIVATION_TOKEN`, logging failures and sending the outcome to `on_done`.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
#[doc(hidden)] pub fn open_system_with_token(
    link: &Link,
    token: Option<&str>,
    on_done: Option<OpenUrlReply>,
) -> Result<(), OpenUrlError> {
    let dispatched = wayland::open_xdg_async(
        link.url.clone(),
        link.redact_logs,
        token.filter(|t| !t.is_empty()).map(str::to_owned),
        on_done,
    );
    if let Err(e) = &dispatched {
        eprintln!("{}", format_failure_log(&link.url, link.redact_logs, e));
    }
    dispatched
}

#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub fn open(url: &str) -> Result<(), OpenUrlError> {
    rune_host::platform::target_hooks::web_open_url(url).map_err(OpenUrlError::Failed)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
#[doc(hidden)] pub fn open(url: &str) -> Result<(), OpenUrlError> {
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
#[doc(hidden)] pub fn build_macos_url(url: &str) -> Option<rune_objc::Retained<rune_objc::foundation::NSURL>> {
    use rune_objc::NSString;
    use rune_objc::foundation::{NSURL, NSURLComponents};
    let ns = NSString::from_str(&encode_outside_host(url));
    // Foundation IDNA-encodes the host (UTS 46, as Chrome's URL parser does) in `URLWithString:`
    // for apps linked with the macOS 14 SDK, and in `NSURLComponents` from macOS 13.
    NSURL::with_string(&ns).or_else(|| NSURLComponents::with_string(&ns).and_then(|c| c.url()))
}

/// Percent-encodes non-ASCII bytes everywhere but an http(s) link's host, which Foundation
/// IDNA-encodes. Only the host is left for it to fix, so it leaves existing `%XX` escapes alone.
#[cfg(any(target_vendor = "apple", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn encode_outside_host(url: &str) -> std::borrow::Cow<'_, str> {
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
#[doc(hidden)] pub fn open(url: &str) -> Result<(), OpenUrlError> {
    use rune_win32::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (verb, target) = (wide("open"), wide(url));
    // SAFETY: both strings are NUL-terminated and outlive the call; the other pointers are null.
    let result = unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), target.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL) };
    // Values above 32 are success.
    if result as usize > 32 { Ok(()) } else { Err(OpenUrlError::Failed(format!("ShellExecute returned {}", result as usize))) }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
#[doc(hidden)] pub fn open(url: &str) -> Result<(), OpenUrlError> {
    wayland::open_xdg(url, None)
}

#[cfg(target_os = "android")]
#[doc(hidden)] pub fn open(url: &str) -> Result<(), OpenUrlError> {
    rune_host::platform::target_hooks::android_open_url(url).map_err(OpenUrlError::Failed)
}

#[cfg(not(any(target_arch = "wasm32", target_os = "macos", target_os = "ios", target_os = "windows", target_os = "android", all(unix, not(any(target_os = "ios", target_os = "android"))))))]
#[doc(hidden)] pub fn open(_: &str) -> Result<(), OpenUrlError> { Err(OpenUrlError::Failed("this platform can't open links".into())) }
