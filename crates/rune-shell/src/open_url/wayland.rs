//! Wayland external-link `xdg_activation_v1` handoff: pure queue state machine and child-process
//! `xdg-open` environment wiring.
//!
//! When a regular Rune Wayland window opens an external URL via [`crate::Tx::open_url`], Rune
//! requests a fresh `xdg_activation_token_v1` non-blockingly using the requesting window's
//! `wl_surface` and latest captured input serial/seat (when available), then launches `xdg-open`
//! with `XDG_ACTIVATION_TOKEN` set solely on the child process environment so the compositor can
//! raise the target handler (e.g. an already-running browser window).
//!
//! Every enqueued link is guaranteed to launch exactly once:
//! - if the compositor answers `done` with a non-empty token, `xdg-open` receives it;
//! - if the compositor answers an empty token, never answers before [`EXTERNAL_TOKEN_TIMEOUT`],
//!   lacks `xdg_activation_v1`, loses the display, hits terminal GPU loss, or the source window
//!   hides/closes/drops, the unanswered token proxy is destroyed and `xdg-open` still runs without
//!   a token.

#![cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))),
    allow(dead_code)
)]

#[allow(unused_imports)]
#[doc(hidden)] pub use crate::app::shell_hooks::{
    EXTERNAL_TOKEN_TIMEOUT, ExternalLinkEffect, ExternalLinkEvent, ExternalLinkQueue, MAX_IN_FLIGHT,
};

/// Applies an optional Wayland `xdg_activation_v1` token solely to `cmd`'s child environment,
/// stripping any stale `DESKTOP_STARTUP_ID` when a fresh token is set and any inherited
/// `XDG_ACTIVATION_TOKEN` otherwise. Never mutates Rune's own process environment.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn apply_xdg_activation_env(
    cmd: &mut std::process::Command,
    activation_token: Option<&str>,
) {
    match activation_token.filter(|t| !t.is_empty()) {
        Some(token) => {
            cmd.env("XDG_ACTIVATION_TOKEN", token)
                .env_remove("DESKTOP_STARTUP_ID");
        }
        None => {
            cmd.env_remove("XDG_ACTIVATION_TOKEN");
        }
    }
}

/// Builds the `xdg-open` child command for `url`, setting `XDG_ACTIVATION_TOKEN` solely on the
/// child process when a non-empty token is supplied and stripping any inherited startup token
/// otherwise. Never mutates Rune's own process environment.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn build_xdg_open_command(
    url: &str,
    activation_token: Option<&str>,
) -> std::process::Command {
    debug_assert!(!url.starts_with('-'));
    // xdg-open's argument loop rejects `--` as an unknown option; `check` guarantees a scheme prefix.
    let mut cmd = std::process::Command::new("xdg-open");
    cmd.arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    apply_xdg_activation_env(&mut cmd, activation_token);
    cmd
}

/// How long a background launcher waits for `xdg-open` to exit before assuming it launched a
/// browser in the foreground and treating the link as opened.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub const XDG_OPEN_WAIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Outcome of an `org.freedesktop.portal.OpenURI.OpenURI` attempt before deciding whether to fall
/// back to `xdg-open`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PortalOpenOutcome {
    /// The portal reported success (`0`).
    Opened,
    /// The user cancelled the portal's app chooser (`1`); do not fall back to `xdg-open`.
    Cancelled,
    /// The portal was absent, refused, failed, or ended otherwise; fall back to `xdg-open`.
    Fallback,
}

/// Maps an `org.freedesktop.portal.Request::Response` status code from `OpenURI.OpenURI` to a
/// [`PortalOpenOutcome`].
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub const fn classify_portal_open_uri_status(status: u32) -> PortalOpenOutcome {
    match status {
        0 => PortalOpenOutcome::Opened,
        1 => PortalOpenOutcome::Cancelled,
        _ => PortalOpenOutcome::Fallback,
    }
}

/// Converts an `xdg-open` process exit status into an `open_url` result.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn xdg_exit_result(status: std::process::ExitStatus) -> Result<(), super::OpenUrlError> {
    if status.success() {
        return Ok(());
    }
    if let Some(code) = status.code() {
        return Err(super::OpenUrlError::Failed(format!("xdg-open exited with status {code}")));
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return Err(super::OpenUrlError::Failed(format!("xdg-open terminated by signal {sig}")));
        }
    }
    Err(super::OpenUrlError::Failed("xdg-open exited unsuccessfully".into()))
}

/// Waits up to `timeout` for a spawned `xdg-open` child to exit and reports its exit status.
///
/// If the child is still running when `timeout` expires (as happens when `xdg-open` runs the
/// browser directly in the foreground), hands it off to a detached reaper thread so it never
/// lingers as a zombie or pins a portal worker slot, and returns `Ok(())`.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn wait_for_xdg_open(
    mut child: std::process::Child,
    timeout: std::time::Duration,
) -> Result<(), super::OpenUrlError> {
    use std::time::Duration;

    const MIN_POLL: Duration = Duration::from_millis(10);
    const MAX_POLL: Duration = Duration::from_millis(100);

    let start = rune_core::time::now();
    let mut step = MIN_POLL;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return xdg_exit_result(status),
            Err(e) => return Err(super::OpenUrlError::Failed(e.to_string())),
            Ok(None) => {}
        }
        let elapsed = start.elapsed();
        if elapsed >= timeout {
            std::thread::Builder::new()
                .name("rune-xdg-reap".into())
                .spawn(move || {
                    child.wait().ok();
                })
                .ok();
            return Ok(());
        }
        std::thread::sleep(step.min(timeout - elapsed));
        step = step.saturating_mul(2).min(MAX_POLL);
    }
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
fn try_open_uri_portal(url: &str, activation_token: Option<&str>) -> PortalOpenOutcome {
    use std::collections::HashMap;
    use std::time::Duration;

    use rune_dbus::{Connection, Value};

    use crate::platform::portal::{self, RequestError, RequestTimeouts};

    const RPC_TIMEOUT: Duration = Duration::from_secs(5);
    let Ok(conn) = Connection::session_timeout(RPC_TIMEOUT) else {
        return PortalOpenOutcome::Fallback;
    };
    portal::register_app_id(&conn);
    let handle_token = portal::next_token("open_url");
    let mut options = HashMap::from([("handle_token", Value::from(handle_token.as_str()))]);
    if let Some(tok) = activation_token.filter(|t| !t.is_empty()) {
        options.insert("activation_token", Value::from(tok));
    }
    let body = ("", url, options);
    let outcome = match portal::request(
        &conn,
        "org.freedesktop.portal.OpenURI",
        &handle_token,
        "OpenURI",
        &body,
        RequestTimeouts { rpc: RPC_TIMEOUT, response: None },
        None,
    ) {
        Ok((status, _)) => classify_portal_open_uri_status(status),
        Err(RequestError::Cancelled) => PortalOpenOutcome::Cancelled,
        Err(
            RequestError::Unavailable
            | RequestError::Dbus(_)
            | RequestError::TimedOut
            | RequestError::Disconnected,
        ) => PortalOpenOutcome::Fallback,
    };
    conn.close();
    outcome
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
fn run_open_url(url: &str, activation_token: Option<&str>) -> Result<(), super::OpenUrlError> {
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    match try_open_uri_portal(url, activation_token) {
        PortalOpenOutcome::Opened => return Ok(()),
        PortalOpenOutcome::Cancelled => {
            return Err(super::OpenUrlError::Failed("open cancelled".into()));
        }
        PortalOpenOutcome::Fallback => {}
    }
    let child = build_xdg_open_command(url, activation_token)
        .spawn()
        .map_err(|e| super::OpenUrlError::Failed(e.to_string()))?;
    wait_for_xdg_open(child, XDG_OPEN_WAIT_TIMEOUT)
}

/// Opens `url` on a background thread: on Linux with `dbus`, tries
/// `org.freedesktop.portal.OpenURI.OpenURI` (passing `activation_token` when present) so the
/// desktop session resolves browsers regardless of the app's `XDG_DATA_DIRS`, then falls back to
/// `xdg-open` and waits up to [`XDG_OPEN_WAIT_TIMEOUT`] for its exit status.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
#[doc(hidden)] pub fn open_xdg_async(
    url: String,
    redact_logs: bool,
    activation_token: Option<String>,
    on_done: Option<super::OpenUrlReply>,
) -> Result<(), super::OpenUrlError> {
    let job = move || {
        let result = run_open_url(&url, activation_token.as_deref());
        if let Err(ref e) = result {
            eprintln!("{}", super::format_failure_log(&url, redact_logs, e));
        }
        if let Some(reply) = on_done {
            reply.send(result);
        }
    };
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    {
        crate::platform::portal::spawn(job).map_err(super::OpenUrlError::Failed)
    }
    #[cfg(not(all(target_os = "linux", feature = "dbus")))]
    {
        std::thread::Builder::new()
            .name("rune-open-url".into())
            .spawn(job)
            .map(|_| ())
            .map_err(|e| super::OpenUrlError::Failed(e.to_string()))
    }
}

/// Spawns `xdg-open` non-blockingly and reaps the child in a detached thread so it never blocks
/// the UI thread or lingers as a zombie.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
#[doc(hidden)] pub fn open_xdg(url: &str, activation_token: Option<&str>) -> Result<(), super::OpenUrlError> {
    let mut child = build_xdg_open_command(url, activation_token)
        .spawn()
        .map_err(|e| super::OpenUrlError::Failed(e.to_string()))?;
    // Reap it so it doesn't linger as a zombie.
    std::thread::spawn(move || {
        child.wait().ok();
    });
    Ok(())
}
