//! Swap-chain presentation mode selection, capability-safe fallback, and desktop environment
//! overrides (`RUNE_PRESENT_MODE`, `RUNE_VSYNC`).

/// Whether the current target is a desktop platform that honours non-vsync presentation requests
/// and desktop runtime presentation overrides (`RUNE_PRESENT_MODE`, `RUNE_VSYNC`): macOS, Windows,
/// and desktop Unix (Linux/BSD). Mobile platforms (iOS, Android) and the web ignore them.
pub(crate) const ALLOW_NO_VSYNC: bool = cfg!(any(
    target_os = "macos",
    target_os = "windows",
    all(unix, not(target_os = "ios"), not(target_os = "android")),
));

/// Whether `present_mode` represents a display-synchronized presentation mode (`true` for
/// `AutoVsync`, `Fifo`, `FifoRelaxed`, and `Mailbox`; `false` for `AutoNoVsync` and `Immediate`).
pub(crate) const fn present_mode_implies_vsync(present_mode: wgpu::PresentMode) -> bool {
    !matches!(
        present_mode,
        wgpu::PresentMode::AutoNoVsync | wgpu::PresentMode::Immediate
    )
}

/// What paces a non-display-link surface's frames for [`crate::SurfaceStats`].
///
/// An idle surface always reports [`crate::Pacing::Idle`] (it draws nothing). A moving surface
/// configured with [`wgpu::PresentMode::AutoNoVsync`] or [`wgpu::PresentMode::Immediate`] reports
/// [`crate::Pacing::Unpaced`] instead of [`crate::Pacing::Vsync`].
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) const fn pacing_for_present_mode(
    moving: bool,
    present_mode: wgpu::PresentMode,
) -> crate::Pacing {
    if !moving {
        crate::Pacing::Idle
    } else if !present_mode_implies_vsync(present_mode) {
        crate::Pacing::Unpaced
    } else {
        crate::Pacing::Vsync
    }
}

/// Whether `present_mode` maintains a display-synced FIFO presentation queue that should feed
/// macOS `PresentDrain` lag recovery.
///
/// [`present_mode_with`] stores [`wgpu::PresentMode::AutoVsync`] in `wgpu::SurfaceConfiguration`
/// by default; `wgpu` resolves `AutoVsync` to `Fifo` only inside `Surface::configure` (Metal
/// advertises `Fifo` and `Immediate`), while `config.present_mode` keeps `AutoVsync`. Both `Fifo`
/// and `AutoVsync` therefore accumulate a `CAMetalLayer` FIFO backlog after a slow frame, whereas
/// `Immediate`, `AutoNoVsync`, `Mailbox`, and `FifoRelaxed` stay excluded.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub(crate) const fn present_mode_tracks_fifo_drain(present_mode: wgpu::PresentMode) -> bool {
    matches!(
        present_mode,
        wgpu::PresentMode::Fifo | wgpu::PresentMode::AutoVsync
    )
}

/// Parses a `RUNE_PRESENT_MODE` value (case-insensitive, `-` and `_` normalized).
///
/// Empty or whitespace-only strings return `Ok(None)`. Unrecognized non-empty values return
/// `Err(())` so the caller can warn once and fall back to lower-precedence settings.
pub(crate) fn parse_present_mode_env(raw: &str) -> Result<Option<wgpu::PresentMode>, ()> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let normalized: String = trimmed
        .chars()
        .map(|c| if c == '-' { '_' } else { c.to_ascii_lowercase() })
        .collect();
    match normalized.as_str() {
        "auto_vsync" | "autovsync" => Ok(Some(wgpu::PresentMode::AutoVsync)),
        "auto_no_vsync" | "autonovsync" => Ok(Some(wgpu::PresentMode::AutoNoVsync)),
        "fifo" => Ok(Some(wgpu::PresentMode::Fifo)),
        "fifo_relaxed" | "fiforelaxed" | "adaptive" => Ok(Some(wgpu::PresentMode::FifoRelaxed)),
        "mailbox" => Ok(Some(wgpu::PresentMode::Mailbox)),
        "immediate" => Ok(Some(wgpu::PresentMode::Immediate)),
        _ => Err(()),
    }
}

/// Parses `raw` as `RUNE_PRESENT_MODE`, invoking `on_invalid` when `raw` is non-empty and
/// unrecognized.
pub(crate) fn parse_present_mode_env_with_warn(
    raw: &str,
    on_invalid: impl FnOnce(&str),
) -> Option<wgpu::PresentMode> {
    match parse_present_mode_env(raw) {
        Ok(mode) => mode,
        Err(()) => {
            on_invalid(raw.trim());
            None
        }
    }
}

/// Parses a `RUNE_VSYNC` value (`0`/`false`/`off`/`no` -> `Some(false)`,
/// `1`/`true`/`on`/`yes` -> `Some(true)`, anything else -> `None`).
pub(crate) fn parse_vsync_env(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "0" | "false" | "off" | "no" => Some(false),
        "1" | "true" | "on" | "yes" => Some(true),
        _ => None,
    }
}

fn warn_invalid_present_mode_once(raw: &str) {
    static WARNED: std::sync::Once = std::sync::Once::new();
    WARNED.call_once(|| {
        eprintln!(
            "rune: ignoring unrecognized RUNE_PRESENT_MODE={raw:?}; expected one of: \
             auto_vsync, auto_no_vsync, fifo, fifo_relaxed, adaptive, mailbox, immediate"
        );
    });
}

/// Reads the desktop `RUNE_PRESENT_MODE` runtime override via [`rune_core::env::var`].
///
/// Always returns `None` on mobile targets (`!ALLOW_NO_VSYNC`).
pub(crate) fn env_present_mode_override() -> Option<wgpu::PresentMode> {
    if !ALLOW_NO_VSYNC {
        return None;
    }
    let raw = rune_core::env::var("RUNE_PRESENT_MODE")?;
    parse_present_mode_env_with_warn(&raw, warn_invalid_present_mode_once)
}

/// Reads the desktop `RUNE_VSYNC` runtime override via [`rune_core::env::var`].
///
/// Always returns `None` on mobile targets (`!ALLOW_NO_VSYNC`).
pub(crate) fn env_vsync_override() -> Option<bool> {
    if !ALLOW_NO_VSYNC {
        return None;
    }
    let raw = rune_core::env::var("RUNE_VSYNC")?;
    parse_vsync_env(&raw)
}

/// Capability-safe resolution for an explicit [`wgpu::PresentMode`] request so
/// `wgpu::Surface::configure` never panics on an unsupported mode.
///
/// - `AutoVsync` and `AutoNoVsync` pass straight through.
/// - `Immediate` uses `Immediate` when advertised, else `AutoNoVsync`.
/// - `Mailbox` uses `Mailbox` when advertised, else `AutoVsync`.
/// - `FifoRelaxed` uses `FifoRelaxed` when advertised, else `AutoVsync`.
/// - `Fifo` uses `Fifo` when advertised, else `AutoVsync`.
pub(crate) fn resolve_explicit_present_mode(
    modes: &[wgpu::PresentMode],
    requested: wgpu::PresentMode,
) -> wgpu::PresentMode {
    match requested {
        wgpu::PresentMode::AutoVsync => wgpu::PresentMode::AutoVsync,
        wgpu::PresentMode::AutoNoVsync => wgpu::PresentMode::AutoNoVsync,
        wgpu::PresentMode::Immediate => {
            if modes.contains(&wgpu::PresentMode::Immediate) {
                wgpu::PresentMode::Immediate
            } else {
                wgpu::PresentMode::AutoNoVsync
            }
        }
        wgpu::PresentMode::Mailbox => {
            if modes.contains(&wgpu::PresentMode::Mailbox) {
                wgpu::PresentMode::Mailbox
            } else {
                wgpu::PresentMode::AutoVsync
            }
        }
        wgpu::PresentMode::FifoRelaxed => {
            if modes.contains(&wgpu::PresentMode::FifoRelaxed) {
                wgpu::PresentMode::FifoRelaxed
            } else {
                wgpu::PresentMode::AutoVsync
            }
        }
        wgpu::PresentMode::Fifo => {
            if modes.contains(&wgpu::PresentMode::Fifo) {
                wgpu::PresentMode::Fifo
            } else {
                wgpu::PresentMode::AutoVsync
            }
        }
    }
}

/// Default tear-free vsync selection when neither explicit `.present_mode(...)`, `vsync(false)`,
/// nor runtime overrides are active.
fn default_vsync_present_mode(
    modes: &[wgpu::PresentMode],
    frame_callback_paced: bool,
    frame_latency: u32,
) -> wgpu::PresentMode {
    if frame_callback_paced && frame_latency <= 1 {
        if modes.contains(&wgpu::PresentMode::Fifo) {
            wgpu::PresentMode::Fifo
        } else {
            wgpu::PresentMode::AutoVsync
        }
    } else if frame_callback_paced && modes.contains(&wgpu::PresentMode::Mailbox) {
        wgpu::PresentMode::Mailbox
    } else {
        wgpu::PresentMode::AutoVsync
    }
}

/// Pure presentation-mode resolution applying full precedence and capability-safe fallbacks:
///
/// 1. `env_present_mode` (`RUNE_PRESENT_MODE`, desktop `allow_no_vsync` targets only)
/// 2. `env_vsync` (`RUNE_VSYNC`, desktop `allow_no_vsync` targets only)
/// 3. `requested_mode` (explicit builder `.present_mode(...)`; non-vsync modes ignored when
///    `!allow_no_vsync`)
/// 4. `vsync` (builder `.vsync(bool)`; `false` honoured only when `allow_no_vsync`)
///
/// When all overrides are unset and `vsync` is `true`, preserves Rune's default hardware-vblank
/// pacing unchanged.
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_present_mode(
    modes: &[wgpu::PresentMode],
    frame_callback_paced: bool,
    vsync: bool,
    requested_mode: Option<wgpu::PresentMode>,
    env_present_mode: Option<wgpu::PresentMode>,
    env_vsync: Option<bool>,
    allow_no_vsync: bool,
    frame_latency: u32,
) -> wgpu::PresentMode {
    if allow_no_vsync {
        if let Some(mode) = env_present_mode {
            return resolve_explicit_present_mode(modes, mode);
        }
        if let Some(forced_vsync) = env_vsync {
            return if !forced_vsync {
                wgpu::PresentMode::AutoNoVsync
            } else {
                default_vsync_present_mode(modes, frame_callback_paced, frame_latency)
            };
        }
    }
    if let Some(mode) = requested_mode {
        if allow_no_vsync || present_mode_implies_vsync(mode) {
            return resolve_explicit_present_mode(modes, mode);
        }
        return default_vsync_present_mode(modes, frame_callback_paced, frame_latency);
    }
    if !vsync && allow_no_vsync {
        wgpu::PresentMode::AutoNoVsync
    } else {
        default_vsync_present_mode(modes, frame_callback_paced, frame_latency)
    }
}

/// Picks the swap-chain presentation mode from the surface's advertised `modes`, honouring an
/// opt-in `vsync == false` request (`App::vsync(false)`) where `allow_no_vsync` is true and
/// pairing an explicit `frame_latency <= 1` request on frame-callback-paced Wayland surfaces with
/// [`wgpu::PresentMode::Fifo`].
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn present_mode_with_latency(
    modes: &[wgpu::PresentMode],
    frame_callback_paced: bool,
    vsync: bool,
    allow_no_vsync: bool,
    frame_latency: u32,
) -> wgpu::PresentMode {
    resolve_present_mode(
        modes,
        frame_callback_paced,
        vsync,
        None,
        None,
        None,
        allow_no_vsync,
        frame_latency,
    )
}

/// [`present_mode_with_latency`] using the default unset frame latency (`2`) for
/// frame-callback-paced surfaces.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn present_mode_with(
    modes: &[wgpu::PresentMode],
    frame_callback_paced: bool,
    vsync: bool,
    allow_no_vsync: bool,
) -> wgpu::PresentMode {
    present_mode_with_latency(modes, frame_callback_paced, vsync, allow_no_vsync, 2)
}

/// Picks the default (vsync-enabled) swap-chain presentation mode from the surface's advertised
/// `modes`: [`wgpu::PresentMode::Mailbox`] on Wayland frame-callback-paced surfaces when offered,
/// otherwise [`wgpu::PresentMode::AutoVsync`].
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn present_mode(
    modes: &[wgpu::PresentMode],
    frame_callback_paced: bool,
) -> wgpu::PresentMode {
    present_mode_with(modes, frame_callback_paced, true, ALLOW_NO_VSYNC)
}
