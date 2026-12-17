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
    not(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))),
    allow(dead_code)
)]

#[allow(unused_imports)]
pub(crate) use crate::app::shell_hooks::{
    EXTERNAL_TOKEN_TIMEOUT, ExternalLinkEffect, ExternalLinkEvent, ExternalLinkQueue, MAX_IN_FLIGHT,
};

/// Builds the `xdg-open` child command for `url`, setting `XDG_ACTIVATION_TOKEN` solely on the
/// child process when a non-empty token is supplied and stripping any inherited startup token
/// otherwise. Never mutates Rune's own process environment.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn build_xdg_open_command(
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
    match activation_token.filter(|t| !t.is_empty()) {
        Some(token) => {
            cmd.env("XDG_ACTIVATION_TOKEN", token)
                .env_remove("DESKTOP_STARTUP_ID");
        }
        None => {
            cmd.env_remove("XDG_ACTIVATION_TOKEN");
        }
    }
    cmd
}

/// Spawns `xdg-open` non-blockingly and reaps the child in a detached thread so it never blocks
/// the UI thread or lingers as a zombie.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
pub(crate) fn open_xdg(url: &str, activation_token: Option<&str>) -> Result<(), super::OpenUrlError> {
    let mut child = build_xdg_open_command(url, activation_token)
        .spawn()
        .map_err(|e| super::OpenUrlError::Failed(e.to_string()))?;
    // Reap it so it doesn't linger as a zombie.
    std::thread::spawn(move || {
        child.wait().ok();
    });
    Ok(())
}

#[cfg(test)]
#[path = "wayland_tests.rs"]
mod tests;
