//! Pure-Rust state machine and configuration resolver for Chromium WebGPU idle surface
//! reconfiguration (`#7848`).
//!
//! Chromium's `WebGPUSwapBufferProvider` grows a multi-buffer swap-chain pool once a visible
//! `GPUCanvasContext` presents two or more frames and retains those spare buffers while the canvas
//! sits idle. Synchronously calling `configure()` in place (without a preceding `unconfigure()`) and
//! painting one full frame inside the same `requestAnimationFrame` callback while the window is
//! focused swaps the provider back down to a single backing texture without blanking the canvas.
//!
//! Kept in `platform::web_math` so every transition, timer quantization rule, and override parsing
//! case compiles and tests natively off `wasm32`.
#![cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]

use std::time::Duration;

use crate::machine::Effects;
use crate::time::Instant;

/// Default idle delay before a Chromium WebGPU canvas reconfigures its swapchain to reclaim spare
/// swap-chain buffers (`3 s`).
pub(crate) use crate::app::DEFAULT_WEB_IDLE_SURFACE_RECONFIGURE;

/// Upper-bound duration fallback so extreme delays (such as `Duration::MAX`) never overflow
/// `Instant::checked_add`.
const MAX_FALLBACK_IDLE_AFTER: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// Remaining-wait threshold under which [`IdleSurfaceState::wake_deadline`] skips 1-second upward
/// quantization and returns the exact `due` instant.
const QUANTIZE_EXACT_THRESHOLD: Duration = Duration::from_secs(1);

/// Resolved per-canvas idle WebGPU swap-buffer reclaim policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WebIdleSurfaceConfig {
    /// Automatic idle-reconfigure delay (`Some(d)` enables the idle timer while the window is
    /// focused and visible; `None` keeps multi-buffer surfaces untimed so only explicit
    /// `release_surface_buffers()` reclaims).
    pub(crate) auto_after: Option<Duration>,
    /// Whether explicit `AppHandle::release_surface_buffers()` /
    /// `IslandHandle::release_surface_buffers()` (and automatic reclaim when `auto_after.is_some()`)
    /// is permitted on this canvas. Always `false` on WebGL2/CPU and when the hard kill-switch
    /// `globalThis.RUNE_IDLE_SURFACE_RECONFIGURE` (`false`/`0`/`"off"`/`"no"`/`"none"`) is set.
    pub(crate) allow_release: bool,
}

impl WebIdleSurfaceConfig {
    /// Completely disabled policy (WebGL2, CPU 2D, or hard JS kill-switch).
    pub(crate) const DISABLED: Self = Self {
        auto_after: None,
        allow_release: false,
    };

    /// Whether automatic focused-idle reclaim is active.
    #[inline]
    pub(crate) const fn auto_enabled(self) -> bool {
        self.allow_release && self.auto_after.is_some()
    }
}

/// Parsed value of `globalThis.RUNE_IDLE_SURFACE_RECONFIGURE`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum IdleReconfigureJsOverride {
    /// Property undefined, `null`, or unrecognized: defer to Rust `App` / `WebIsland` settings.
    #[default]
    Unset,
    /// Hard kill-switch (`false`, `0`, `"0"`, `"false"`, `"off"`, `"no"`, `"none"`, `"0ms"`,
    /// `"0s"`): disables both automatic idle reclaim and explicit `release_surface_buffers()`.
    Disable,
    /// Explicit enable (`true`, `"1"`, `"true"`, `"on"`, `"auto"`, `"yes"`): enables automatic
    /// reclaim on Chromium WebGPU using the configured delay (or `DEFAULT_WEB_IDLE_SURFACE_RECONFIGURE`
    /// if the app/island disabled it).
    Enable,
    /// Positive custom delay (`500`, `"500"`, `"500ms"`, `"2s"`, `"1.5s"`): enables automatic
    /// reclaim with this delay on Chromium WebGPU.
    After(Duration),
    /// Forced WebGPU mode (`"force"`, `"force:<ms>"`, `"force:0"`): bypasses the Chromium check on
    /// WebGPU only (still never applies to WebGL2 or CPU 2D canvases). `None` uses the configured
    /// delay (or `DEFAULT_WEB_IDLE_SURFACE_RECONFIGURE`); `Some(Duration::ZERO)` enables immediate
    /// post-burst reclaim (`"force:0"`).
    Force(Option<Duration>),
}

/// Safely converts a finite non-negative millisecond value into a `Duration` without panicking on
/// overflow.
fn duration_from_millis_f64(ms: f64) -> Duration {
    let secs = (ms / 1000.0).min(MAX_FALLBACK_IDLE_AFTER.as_secs_f64());
    Duration::from_secs_f64(secs.max(0.0))
}

/// Parses a non-negative duration token (`"<num>ms"`, `"<num>s"`, or bare `"<num>"` in ms).
fn parse_duration_token(raw: &str) -> Option<Duration> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (num_str, multiplier_ms) = if let Some(prefix) = trimmed
        .strip_suffix("ms")
        .or_else(|| trimmed.strip_suffix("MS"))
        .or_else(|| trimmed.strip_suffix("Ms"))
        .or_else(|| trimmed.strip_suffix("mS"))
    {
        (prefix.trim(), 1.0)
    } else if let Some(prefix) = trimmed.strip_suffix('s').or_else(|| trimmed.strip_suffix('S')) {
        (prefix.trim(), 1000.0)
    } else {
        (trimmed, 1.0)
    };
    if num_str.is_empty() || num_str.starts_with('+') {
        return None;
    }
    let value: f64 = num_str.parse().ok()?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    if value == 0.0 {
        return Some(Duration::ZERO);
    }
    Some(duration_from_millis_f64(value * multiplier_ms))
}

/// Parses a numeric `globalThis.RUNE_IDLE_SURFACE_RECONFIGURE` value (milliseconds).
pub(crate) fn parse_idle_reconfigure_override_number(ms: f64) -> IdleReconfigureJsOverride {
    if !ms.is_finite() || ms < 0.0 {
        return IdleReconfigureJsOverride::Unset;
    }
    if ms == 0.0 {
        return IdleReconfigureJsOverride::Disable;
    }
    IdleReconfigureJsOverride::After(duration_from_millis_f64(ms))
}

/// Parses a string `globalThis.RUNE_IDLE_SURFACE_RECONFIGURE` value.
pub(crate) fn parse_idle_reconfigure_override_str(raw: &str) -> IdleReconfigureJsOverride {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return IdleReconfigureJsOverride::Unset;
    }
    if trimmed.eq_ignore_ascii_case("false")
        || trimmed == "0"
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("no")
        || trimmed.eq_ignore_ascii_case("none")
    {
        return IdleReconfigureJsOverride::Disable;
    }
    if trimmed.eq_ignore_ascii_case("true")
        || trimmed == "1"
        || trimmed.eq_ignore_ascii_case("on")
        || trimmed.eq_ignore_ascii_case("auto")
        || trimmed.eq_ignore_ascii_case("yes")
    {
        return IdleReconfigureJsOverride::Enable;
    }
    if trimmed.eq_ignore_ascii_case("force") {
        return IdleReconfigureJsOverride::Force(None);
    }
    if let Some((head, tail)) = trimmed.split_once(':')
        && head.trim().eq_ignore_ascii_case("force")
    {
        return match parse_duration_token(tail) {
            Some(delay) => IdleReconfigureJsOverride::Force(Some(delay)),
            None => IdleReconfigureJsOverride::Unset,
        };
    }
    match parse_duration_token(trimmed) {
        Some(delay) if delay.is_zero() => IdleReconfigureJsOverride::Disable,
        Some(delay) => IdleReconfigureJsOverride::After(delay),
        None => IdleReconfigureJsOverride::Unset,
    }
}

/// Resolves the effective [`WebIdleSurfaceConfig`] for a web canvas from:
/// - `app_after`: owning `App::web_idle_surface_reconfigure` setting (default `Some(3s)`),
/// - `island_after`: optional `WebIsland::web_idle_surface_reconfigure` override (`None` inherits
///   `app_after`, `Some(None)` opts out, `Some(Some(d))` overrides),
/// - `is_webgpu`: true only for `wgpu::Backend::BrowserWebGpu` (never WebGL2 or CPU 2D),
/// - `is_chromium`: whether the browser runs Blink/Chromium,
/// - `js_override`: parsed `globalThis.RUNE_IDLE_SURFACE_RECONFIGURE` override.
pub(crate) fn resolve_web_idle_surface_reconfigure(
    app_after: Option<Duration>,
    island_after: Option<Option<Duration>>,
    is_webgpu: bool,
    is_chromium: bool,
    js_override: IdleReconfigureJsOverride,
) -> WebIdleSurfaceConfig {
    if !is_webgpu {
        return WebIdleSurfaceConfig::DISABLED;
    }
    let normalize = |d: Option<Duration>| d.filter(|d| !d.is_zero());
    let configured = match island_after {
        Some(override_after) => normalize(override_after),
        None => normalize(app_after),
    };
    match js_override {
        IdleReconfigureJsOverride::Disable => WebIdleSurfaceConfig::DISABLED,
        IdleReconfigureJsOverride::Unset => WebIdleSurfaceConfig {
            auto_after: is_chromium.then_some(configured).flatten(),
            allow_release: true,
        },
        IdleReconfigureJsOverride::Enable => WebIdleSurfaceConfig {
            auto_after: is_chromium
                .then(|| configured.unwrap_or(DEFAULT_WEB_IDLE_SURFACE_RECONFIGURE)),
            allow_release: true,
        },
        IdleReconfigureJsOverride::After(delay) => WebIdleSurfaceConfig {
            auto_after: is_chromium.then(|| normalize(Some(delay))).flatten(),
            allow_release: true,
        },
        IdleReconfigureJsOverride::Force(override_delay) => WebIdleSurfaceConfig {
            auto_after: Some(
                override_delay
                    .unwrap_or_else(|| configured.unwrap_or(DEFAULT_WEB_IDLE_SURFACE_RECONFIGURE)),
            ),
            allow_release: true,
        },
    }
}

/// Origin of a queued [`IdleSurfaceState::PendingReclaim`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReclaimKind {
    /// Queued by the automatic idle timer while focused; deferred if focus is lost before `rAF`.
    Automatic,
    /// Queued explicitly via `release_surface_buffers()`; executes even while unfocused.
    Explicit,
}

/// Explicit per-canvas idle WebGPU swap-buffer reclaim state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum IdleSurfaceState {
    /// No frame presented on the current configuration (or reset by resize/unconfigure/reclaim/loss).
    #[default]
    Cold,
    /// Exactly one frame has been presented on `configure_gen`: Chromium's swapchain holds at most
    /// one buffer. Zero timers are armed and blur/release are no-ops.
    SingleBuffer { configure_gen: u64 },
    /// Two or more frames have been presented on `configure_gen` with automatic idle reclaim
    /// enabled, paused because the browser window is unfocused. Zero timers are armed until focus
    /// returns (`WindowFocused`) or an explicit `ReleaseRequested` runs.
    MultiBufferUnfocused { configure_gen: u64 },
    /// Two or more frames have been presented on `configure_gen` while automatic timed reclaim is
    /// disabled. Zero timers are armed; only explicit `ReleaseRequested` transitions to
    /// `PendingReclaim`.
    MultiBufferUntimed { configure_gen: u64 },
    /// Two or more frames have been presented on `configure_gen` with automatic idle reclaim
    /// enabled while focused. `due` refreshes on each present while `anchor` pins 1-second upward
    /// quantization under `FrameCap`.
    Armed { configure_gen: u64, due: Instant, anchor: Instant },
    /// Reclaim is queued for `configure_gen` and waiting for the next `requestAnimationFrame`
    /// (`BeginRafReclaim`) to execute synchronous in-place `configure` + full redraw.
    PendingReclaim { configure_gen: u64, kind: ReclaimKind },
}

/// Inputs driving [`step_idle_surface`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IdleSurfaceEvent {
    /// Surface resized, unconfigured, reconfigured externally, lost, or switched off WebGPU.
    Reset,
    /// A WebGPU frame presented cleanly on `configure_gen` at `now`.
    Presented { now: Instant, configure_gen: u64, window_focused: bool },
    /// Event loop woke at `now` (`about_to_wait` or `ResumeTimeReached`).
    Tick { now: Instant },
    /// Browser window lost focus (blur).
    WindowBlurred,
    /// Browser window gained focus at `now`.
    WindowFocused { now: Instant },
    /// Explicit `AppHandle::release_surface_buffers()` or `IslandHandle::release_surface_buffers()`.
    ReleaseRequested,
    /// Top of browser `requestAnimationFrame` (`RedrawRequested`) on a live, visible, drawable
    /// WebGPU surface at `current_gen`.
    BeginRafReclaim { current_gen: u64, window_focused: bool },
}

/// Side effects requested by [`step_idle_surface`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IdleSurfaceEffect {
    /// Schedule one uncapped browser `requestAnimationFrame` redraw so reclaim runs inside `rAF`.
    RequestRedraw,
    /// Synchronously reconfigure the WebGPU surface in place and force a full redraw in this
    /// `rAF`.
    ReconfigureNow,
}

impl IdleSurfaceState {
    /// Whether this canvas currently has a reclaim queued for the next `rAF`.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline]
    pub(crate) const fn is_pending_reclaim(self) -> bool {
        matches!(self, Self::PendingReclaim { .. })
    }

    /// Event-loop wake deadline for automatic idle surface reconfiguration:
    /// - `None` while `paced == true` (a browser `rAF` redraw is already armed) for zero timer
    ///   churn during continuous animation.
    /// - Exact `Some(due)` when settled `idle == true` (or within `1 s` of `due`).
    /// - 1-second upward quantized anchored at `anchor` (`due <= result < due + 1s`) while unpaced
    ///   and actively drawing under `FrameCap` (`!paced && !idle`).
    /// - `None` in `Cold`, `SingleBuffer`, `MultiBufferUnfocused`, `MultiBufferUntimed`, and
    ///   `PendingReclaim`.
    #[inline]
    pub(crate) fn wake_deadline(self, paced: bool, idle: bool, now: Instant) -> Option<Instant> {
        if paced {
            return None;
        }
        match self {
            Self::Armed { due, anchor, .. } => {
                if idle || due.saturating_duration_since(now) <= QUANTIZE_EXACT_THRESHOLD {
                    Some(due)
                } else {
                    Some(quantize_due(due, anchor))
                }
            }
            Self::Cold
            | Self::SingleBuffer { .. }
            | Self::MultiBufferUnfocused { .. }
            | Self::MultiBufferUntimed { .. }
            | Self::PendingReclaim { .. } => None,
        }
    }
}

fn compute_idle_deadline(now: Instant, delay: Duration) -> Instant {
    now.checked_add(delay)
        .or_else(|| now.checked_add(MAX_FALLBACK_IDLE_AFTER))
        .unwrap_or(now)
}

fn quantize_due(due: Instant, anchor: Instant) -> Instant {
    if due <= anchor {
        let d = anchor.saturating_duration_since(due);
        let floored = Duration::from_secs(d.as_secs());
        anchor.checked_sub(floored).unwrap_or(due)
    } else {
        let d = due.saturating_duration_since(anchor);
        let ceiled = Duration::from_secs(
            d.as_secs().saturating_add(u64::from(d.subsec_nanos() != 0)),
        );
        anchor.checked_add(ceiled).unwrap_or(due)
    }
}

fn multi_buffer_state(
    configure_gen: u64,
    now: Instant,
    prev_anchor: Option<Instant>,
    window_focused: bool,
    config: WebIdleSurfaceConfig,
) -> IdleSurfaceState {
    match config.auto_after {
        Some(after) if window_focused => IdleSurfaceState::Armed {
            configure_gen,
            due: compute_idle_deadline(now, after),
            anchor: prev_anchor.unwrap_or(now),
        },
        Some(_) => IdleSurfaceState::MultiBufferUnfocused { configure_gen },
        None => IdleSurfaceState::MultiBufferUntimed { configure_gen },
    }
}

fn paused_multi_buffer_state(configure_gen: u64, config: WebIdleSurfaceConfig) -> IdleSurfaceState {
    if config.auto_enabled() {
        IdleSurfaceState::MultiBufferUnfocused { configure_gen }
    } else {
        IdleSurfaceState::MultiBufferUntimed { configure_gen }
    }
}

/// Pure transition function for [`IdleSurfaceState`].
pub(crate) fn step_idle_surface(
    state: &mut IdleSurfaceState,
    event: IdleSurfaceEvent,
    config: WebIdleSurfaceConfig,
) -> Effects<IdleSurfaceEffect> {
    if matches!(event, IdleSurfaceEvent::Reset) || !config.allow_release {
        *state = IdleSurfaceState::Cold;
        return Effects::none();
    }
    match (*state, event) {
        (IdleSurfaceState::Cold, IdleSurfaceEvent::Presented { configure_gen, .. }) => {
            *state = IdleSurfaceState::SingleBuffer { configure_gen };
            Effects::none()
        }
        (
            IdleSurfaceState::SingleBuffer { configure_gen: prev_gen }
            | IdleSurfaceState::MultiBufferUnfocused { configure_gen: prev_gen }
            | IdleSurfaceState::MultiBufferUntimed { configure_gen: prev_gen },
            IdleSurfaceEvent::Presented { now, configure_gen, window_focused },
        ) => {
            *state = if prev_gen == configure_gen {
                multi_buffer_state(configure_gen, now, None, window_focused, config)
            } else {
                IdleSurfaceState::SingleBuffer { configure_gen }
            };
            Effects::none()
        }
        (
            IdleSurfaceState::PendingReclaim { configure_gen: prev_gen, .. },
            IdleSurfaceEvent::Presented { configure_gen, .. },
        ) => {
            if prev_gen != configure_gen {
                *state = IdleSurfaceState::SingleBuffer { configure_gen };
            }
            Effects::none()
        }
        (
            IdleSurfaceState::Armed { configure_gen: prev_gen, anchor, .. },
            IdleSurfaceEvent::Presented { now, configure_gen, window_focused },
        ) => {
            *state = if prev_gen == configure_gen {
                multi_buffer_state(configure_gen, now, Some(anchor), window_focused, config)
            } else {
                IdleSurfaceState::SingleBuffer { configure_gen }
            };
            Effects::none()
        }
        (IdleSurfaceState::Armed { configure_gen, due, .. }, IdleSurfaceEvent::Tick { now })
            if now >= due =>
        {
            if config.auto_enabled() {
                *state = IdleSurfaceState::PendingReclaim {
                    configure_gen,
                    kind: ReclaimKind::Automatic,
                };
                Effects::one(IdleSurfaceEffect::RequestRedraw)
            } else {
                *state = IdleSurfaceState::MultiBufferUntimed { configure_gen };
                Effects::none()
            }
        }
        (
            IdleSurfaceState::Armed { configure_gen, .. }
            | IdleSurfaceState::PendingReclaim { configure_gen, kind: ReclaimKind::Automatic },
            IdleSurfaceEvent::WindowBlurred,
        ) => {
            *state = paused_multi_buffer_state(configure_gen, config);
            Effects::none()
        }
        (
            IdleSurfaceState::MultiBufferUnfocused { configure_gen },
            IdleSurfaceEvent::WindowFocused { now },
        ) => {
            *state = multi_buffer_state(configure_gen, now, None, true, config);
            Effects::none()
        }
        (
            IdleSurfaceState::Armed { configure_gen, .. }
            | IdleSurfaceState::MultiBufferUnfocused { configure_gen }
            | IdleSurfaceState::MultiBufferUntimed { configure_gen }
            | IdleSurfaceState::PendingReclaim { configure_gen, kind: ReclaimKind::Automatic },
            IdleSurfaceEvent::ReleaseRequested,
        ) => {
            *state = IdleSurfaceState::PendingReclaim {
                configure_gen,
                kind: ReclaimKind::Explicit,
            };
            Effects::one(IdleSurfaceEffect::RequestRedraw)
        }
        (
            IdleSurfaceState::PendingReclaim { configure_gen, kind },
            IdleSurfaceEvent::BeginRafReclaim { current_gen, window_focused },
        ) => {
            if current_gen == configure_gen && !window_focused && kind == ReclaimKind::Automatic {
                *state = paused_multi_buffer_state(configure_gen, config);
                Effects::none()
            } else {
                *state = IdleSurfaceState::Cold;
                if current_gen == configure_gen {
                    Effects::one(IdleSurfaceEffect::ReconfigureNow)
                } else {
                    Effects::none()
                }
            }
        }
        _ => Effects::none(),
    }
}

#[cfg(test)]
#[path = "idle_surface_tests.rs"]
mod tests;