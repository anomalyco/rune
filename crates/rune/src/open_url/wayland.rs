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

use std::collections::VecDeque;
use std::time::Duration;

use crate::machine::{Attempt, Seq};
use crate::time::Instant;

/// Bounded wait for `xdg_activation_token_v1.done` when opening an external link before falling
/// back to launching `xdg-open` without a token.
pub(crate) const EXTERNAL_TOKEN_TIMEOUT: Duration = Duration::from_millis(500);

/// Maximum number of concurrent in-flight `xdg_activation_token_v1` requests for external links
/// per window. Additional links beyond this cap launch immediately without a token rather than
/// dropping the request or creating unbounded Wayland protocol objects.
pub(crate) const MAX_IN_FLIGHT: usize = 16;

struct PendingLink<T> {
    attempt: Attempt,
    deadline: Instant,
    link: T,
}

/// Pure state machine tracking in-flight Wayland `xdg_activation_token_v1` requests for external
/// links opened from one window.
pub(crate) struct ExternalLinkQueue<T> {
    seq: Seq,
    pending: VecDeque<PendingLink<T>>,
}

impl<T> Default for ExternalLinkQueue<T> {
    fn default() -> Self {
        Self { seq: Seq::default(), pending: VecDeque::new() }
    }
}

/// Inputs driving [`ExternalLinkQueue::step`].
pub(crate) enum ExternalLinkEvent<T> {
    /// A new external link was requested from the window.
    Enqueue {
        link: T,
        can_request_token: bool,
        now: Instant,
    },
    /// Issuing or flushing the `xdg_activation_token_v1` request for `attempt` failed.
    TokenStartFailed {
        attempt: Attempt,
    },
    /// Compositor delivered `xdg_activation_token_v1.done { token }` for `attempt`.
    TokenDone {
        attempt: Attempt,
        token: String,
    },
    /// Event-loop turn reached `now`.
    Tick {
        now: Instant,
    },
    /// Display/protocol became unavailable, terminal GPU loss tripped, or the window is
    /// hiding/closing/releasing/dropping: destroy all unanswered token objects and launch every
    /// pending link without a token.
    FlushAll,
}

/// Side effects emitted by [`ExternalLinkQueue::step`] in execution order.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ExternalLinkEffect<T> {
    /// Commit a non-blocking `xdg_activation_token_v1` request tagged with `attempt`.
    RequestToken { attempt: Attempt },
    /// Destroy the `xdg_activation_token_v1` proxy belonging to `attempt`, if still live.
    DestroyToken { attempt: Attempt },
    /// Spawn the external URL opener for `link`, passing `token` via `XDG_ACTIVATION_TOKEN` when
    /// `Some`.
    Launch { link: T, token: Option<String> },
}

impl<T> ExternalLinkQueue<T> {
    /// True while at least one external-link token request is awaiting compositor `done`.
    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Number of in-flight external-link token requests.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.pending.len()
    }

    /// Earliest timeout deadline among in-flight external-link token requests.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.pending.iter().map(|entry| entry.deadline).min()
    }

    /// Advances the queue for `event` and returns the effects to execute in order.
    pub(crate) fn step(&mut self, event: ExternalLinkEvent<T>) -> Vec<ExternalLinkEffect<T>> {
        let mut effects = Vec::new();
        match event {
            ExternalLinkEvent::Enqueue { link, can_request_token, now } => {
                if can_request_token && self.pending.len() < MAX_IN_FLIGHT {
                    let attempt = self.seq.next();
                    self.pending.push_back(PendingLink {
                        attempt,
                        deadline: now + EXTERNAL_TOKEN_TIMEOUT,
                        link,
                    });
                    effects.push(ExternalLinkEffect::RequestToken { attempt });
                } else {
                    effects.push(ExternalLinkEffect::Launch { link, token: None });
                }
            }
            ExternalLinkEvent::TokenStartFailed { attempt } => {
                if let Some(pos) = self.pending.iter().position(|e| e.attempt == attempt)
                    && let Some(entry) = self.pending.remove(pos)
                {
                    effects.push(ExternalLinkEffect::DestroyToken { attempt });
                    effects.push(ExternalLinkEffect::Launch { link: entry.link, token: None });
                }
            }
            ExternalLinkEvent::TokenDone { attempt, token } => {
                if let Some(pos) = self.pending.iter().position(|e| e.attempt == attempt)
                    && let Some(entry) = self.pending.remove(pos)
                {
                    effects.push(ExternalLinkEffect::DestroyToken { attempt });
                    effects.push(ExternalLinkEffect::Launch {
                        link: entry.link,
                        token: (!token.is_empty()).then_some(token),
                    });
                }
            }
            ExternalLinkEvent::Tick { now } => {
                while self.pending.front().is_some_and(|e| e.deadline <= now)
                    && let Some(entry) = self.pending.pop_front()
                {
                    effects.push(ExternalLinkEffect::DestroyToken { attempt: entry.attempt });
                    effects.push(ExternalLinkEffect::Launch { link: entry.link, token: None });
                }
                let mut i = 1;
                while i < self.pending.len() {
                    if self.pending[i].deadline <= now
                        && let Some(entry) = self.pending.remove(i)
                    {
                        effects.push(ExternalLinkEffect::DestroyToken { attempt: entry.attempt });
                        effects.push(ExternalLinkEffect::Launch { link: entry.link, token: None });
                    } else {
                        i += 1;
                    }
                }
            }
            ExternalLinkEvent::FlushAll => {
                for entry in self.pending.drain(..) {
                    effects.push(ExternalLinkEffect::DestroyToken { attempt: entry.attempt });
                    effects.push(ExternalLinkEffect::Launch { link: entry.link, token: None });
                }
            }
        }
        effects
    }
}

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
