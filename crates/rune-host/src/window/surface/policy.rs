//! Swap-chain presentation mode selection, capability-safe fallback, and desktop environment
//! overrides (`RUNE_PRESENT_MODE`, `RUNE_VSYNC`).

/// Whether the current target is a desktop platform that honours non-vsync presentation requests
/// and desktop runtime presentation overrides (`RUNE_PRESENT_MODE`, `RUNE_VSYNC`): macOS, Windows,
/// and desktop Unix (Linux/BSD). Mobile platforms (iOS, Android) and the web ignore them.
#[doc(hidden)] pub const ALLOW_NO_VSYNC: bool = cfg!(any(
    target_os = "macos",
    target_os = "windows",
    all(unix, not(target_os = "ios"), not(target_os = "android")),
));

/// Whether `present_mode` represents a display-synchronized presentation mode (`true` for
/// `AutoVsync`, `Fifo`, `FifoRelaxed`, and `Mailbox`; `false` for `AutoNoVsync` and `Immediate`).
#[doc(hidden)] pub const fn present_mode_implies_vsync(present_mode: rune_gpu::PresentMode) -> bool {
    !matches!(
        present_mode,
        rune_gpu::PresentMode::AutoNoVsync | rune_gpu::PresentMode::Immediate
    )
}

/// What paces a non-display-link surface's frames for [`crate::SurfaceStats`].
///
/// An idle surface always reports [`crate::Pacing::Idle`] (it draws nothing). A moving surface
/// configured with [`wgpu::PresentMode::AutoNoVsync`] or [`wgpu::PresentMode::Immediate`] reports
/// [`crate::Pacing::Unpaced`] instead of [`crate::Pacing::Vsync`].
#[cfg_attr(target_os = "macos", allow(dead_code))]
#[doc(hidden)] pub const fn pacing_for_present_mode(
    moving: bool,
    present_mode: rune_gpu::PresentMode,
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
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[doc(hidden)] pub const fn present_mode_tracks_fifo_drain(present_mode: rune_gpu::PresentMode) -> bool {
    matches!(
        present_mode,
        rune_gpu::PresentMode::Fifo | rune_gpu::PresentMode::AutoVsync
    )
}

/// Parses a `RUNE_PRESENT_MODE` value (case-insensitive, `-` and `_` normalized).
///
/// Empty or whitespace-only strings return `Ok(None)`. Unrecognized non-empty values return
/// `Err(())` so the caller can warn once and fall back to lower-precedence settings.
#[doc(hidden)] pub fn parse_present_mode_env(raw: &str) -> Result<Option<rune_gpu::PresentMode>, ()> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let normalized: String = trimmed
        .chars()
        .map(|c| if c == '-' { '_' } else { c.to_ascii_lowercase() })
        .collect();
    match normalized.as_str() {
        "auto_vsync" | "autovsync" => Ok(Some(rune_gpu::PresentMode::AutoVsync)),
        "auto_no_vsync" | "autonovsync" => Ok(Some(rune_gpu::PresentMode::AutoNoVsync)),
        "fifo" => Ok(Some(rune_gpu::PresentMode::Fifo)),
        "fifo_relaxed" | "fiforelaxed" | "adaptive" => Ok(Some(rune_gpu::PresentMode::FifoRelaxed)),
        "mailbox" => Ok(Some(rune_gpu::PresentMode::Mailbox)),
        "immediate" => Ok(Some(rune_gpu::PresentMode::Immediate)),
        _ => Err(()),
    }
}

/// Parses `raw` as `RUNE_PRESENT_MODE`, invoking `on_invalid` when `raw` is non-empty and
/// unrecognized.
#[doc(hidden)] pub fn parse_present_mode_env_with_warn(
    raw: &str,
    on_invalid: impl FnOnce(&str),
) -> Option<rune_gpu::PresentMode> {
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
#[doc(hidden)] pub fn parse_vsync_env(raw: &str) -> Option<bool> {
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
#[doc(hidden)] pub fn env_present_mode_override() -> Option<rune_gpu::PresentMode> {
    if !ALLOW_NO_VSYNC {
        return None;
    }
    let raw = rune_core::env::var("RUNE_PRESENT_MODE")?;
    parse_present_mode_env_with_warn(&raw, warn_invalid_present_mode_once)
}

/// Reads the desktop `RUNE_VSYNC` runtime override via [`rune_core::env::var`].
///
/// Always returns `None` on mobile targets (`!ALLOW_NO_VSYNC`).
#[doc(hidden)] pub fn env_vsync_override() -> Option<bool> {
    if !ALLOW_NO_VSYNC {
        return None;
    }
    let raw = rune_core::env::var("RUNE_VSYNC")?;
    parse_vsync_env(&raw)
}

/// Parses a `RUNE_WIN32_COMPOSITOR_CLOCK` value (`0`/`false`/`off`/`no` -> `Some(false)`,
/// `1`/`true`/`on`/`yes` -> `Some(true)`, anything else -> `None`).
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
#[doc(hidden)] pub fn parse_compositor_clock_env(raw: &str) -> Option<bool> {
    parse_vsync_env(raw)
}

/// Reads the opt-in Windows `RUNE_WIN32_COMPOSITOR_CLOCK` runtime override via
/// [`rune_core::env::var`]. Defaults to `None` (off) on all platforms.
#[doc(hidden)] pub fn env_win32_compositor_clock_override() -> Option<bool> {
    #[cfg(target_os = "windows")]
    {
        let raw = rune_core::env::var("RUNE_WIN32_COMPOSITOR_CLOCK")?;
        parse_compositor_clock_env(&raw)
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

/// Which Windows pacing clock backs a DX12 `PresentMode::Mailbox` surface.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Win32ClockKind {
    /// No Windows pacing clock is available (non-Windows or disabled).
    None,
    /// Windows 11 (`build >= 22_000`) `DCompositionWaitForCompositorClock`: DWM-commit-aligned,
    /// permitting 1-per-tick `CopyRingTarget::Preserving` and `Present1` dirty rects.
    DcompCompositorClock,
    /// Windows 10 (`build < 22_000`, or missing `DCompositionWaitForCompositorClock` export)
    /// per-`HMONITOR` `IDXGIOutput::WaitForVBlank` fallback: scanout-aligned rather than
    /// DWM-commit-aligned, so `CompositorPace` forces `CopyRingTarget::NonPreserving` and whole
    /// `Present(0, 0)` to preserve `FlipSequentialGuard` back-buffer safety.
    DxgiVblankFallback,
}

impl Win32ClockKind {
    /// Whether any Windows pacing clock backend is available.
    #[inline]
    #[doc(hidden)] pub const fn is_available(self) -> bool {
        !matches!(self, Self::None)
    }

    /// Whether this clock ticks on DWM's composition commit boundary (allowing preserving
    /// `DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL` copy-ring restores and `Present1` dirty rects).
    ///
    /// Returns `true` only for Windows 11's [`Self::DcompCompositorClock`]. Windows 10's
    /// [`Self::DxgiVblankFallback`] aligns to monitor scanout rather than DWM commits, so
    /// callers must fail closed to `CopyRingTarget::NonPreserving` and whole `Present(0, 0)`.
    #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub const fn allows_preserving_copy_ring(self) -> bool {
        matches!(self, Self::DcompCompositorClock)
    }
}

/// Selects the Windows pacing clock backend from OS capabilities.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[inline]
#[doc(hidden)] pub const fn select_win32_clock_kind(
    dcomp_clock_supported: bool,
    dxgi_vblank_supported: bool,
) -> Win32ClockKind {
    if dcomp_clock_supported {
        Win32ClockKind::DcompCompositorClock
    } else if dxgi_vblank_supported {
        Win32ClockKind::DxgiVblankFallback
    } else {
        Win32ClockKind::None
    }
}

/// Returns the active Windows pacing clock backend for this OS build without creating any Win32
/// event, DXGI factory, or background thread.
#[doc(hidden)] pub fn win32_compositor_clock_kind() -> Win32ClockKind {
    #[cfg(target_os = "windows")]
    {
        crate::platform::win32::compositor_clock::clock_kind()
    }
    #[cfg(not(target_os = "windows"))]
    {
        Win32ClockKind::None
    }
}

/// Whether opt-in `RUNE_WIN32_COMPOSITOR_CLOCK=1` promotes default Windows DX12 presentation
/// (when `frame_latency >= 2` and `Mailbox` is advertised) from `AutoVsync` to `Mailbox`.
///
/// Default presentation (`env_compositor_clock == None`) stays on `AutoVsync` (`Fifo + Slot`)
/// on both Windows 10 and Windows 11.
#[inline]
#[doc(hidden)] pub const fn win32_compositor_clock_default_mailbox(
    env_compositor_clock: Option<bool>,
    clock_kind: Win32ClockKind,
    backend: rune_gpu::Backend,
) -> bool {
    matches!(env_compositor_clock, Some(true))
        && clock_kind.is_available()
        && matches!(backend, rune_gpu::Backend::Dx12)
}

/// Resolves which Windows pacing clock backend engages for a surface configured with
/// `(present_mode, backend)`.
///
/// Engages `clock_kind` (`DcompCompositorClock` on Win11 or `DxgiVblankFallback` on Win10)
/// when `backend == Dx12`, `present_mode == Mailbox`, `clock_kind.is_available()`, and
/// `RUNE_WIN32_COMPOSITOR_CLOCK` is not explicitly set to `0`/`false`/`off`/`no`.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
#[inline]
#[doc(hidden)] pub const fn resolve_win32_pacer_clock(
    present_mode: rune_gpu::PresentMode,
    backend: rune_gpu::Backend,
    clock_kind: Win32ClockKind,
    env_compositor_clock: Option<bool>,
) -> Win32ClockKind {
    if matches!(present_mode, rune_gpu::PresentMode::Mailbox)
        && matches!(backend, rune_gpu::Backend::Dx12)
        && clock_kind.is_available()
        && !matches!(env_compositor_clock, Some(false))
    {
        clock_kind
    } else {
        Win32ClockKind::None
    }
}

/// Whether a Windows DX12 surface configured with `present_mode` should engage the Windows
/// compositor/vblank pacer (`DcompCompositorClock` on Win11 or `DxgiVblankFallback` on Win10).
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[inline]
#[doc(hidden)] pub const fn should_use_win32_compositor_pacer(
    present_mode: rune_gpu::PresentMode,
    backend: rune_gpu::Backend,
    clock_kind: Win32ClockKind,
    env_compositor_clock: Option<bool>,
) -> bool {
    resolve_win32_pacer_clock(present_mode, backend, clock_kind, env_compositor_clock)
        .is_available()
}

/// Capability-safe resolution for an explicit [`wgpu::PresentMode`] request so
/// `wgpu::Surface::configure` never panics on an unsupported mode.
///
/// - `AutoVsync` and `AutoNoVsync` pass straight through.
/// - `Immediate` uses `Immediate` when advertised, else `AutoNoVsync`.
/// - `Mailbox` uses `Mailbox` when advertised, else `AutoVsync`.
/// - `FifoRelaxed` uses `FifoRelaxed` when advertised, else `AutoVsync`.
/// - `Fifo` uses `Fifo` when advertised, else `AutoVsync`.
#[doc(hidden)] pub fn resolve_explicit_present_mode(
    modes: &[rune_gpu::PresentMode],
    requested: rune_gpu::PresentMode,
) -> rune_gpu::PresentMode {
    match requested {
        rune_gpu::PresentMode::AutoVsync => rune_gpu::PresentMode::AutoVsync,
        rune_gpu::PresentMode::AutoNoVsync => rune_gpu::PresentMode::AutoNoVsync,
        rune_gpu::PresentMode::Immediate => {
            if modes.contains(&rune_gpu::PresentMode::Immediate) {
                rune_gpu::PresentMode::Immediate
            } else {
                rune_gpu::PresentMode::AutoNoVsync
            }
        }
        rune_gpu::PresentMode::Mailbox => {
            if modes.contains(&rune_gpu::PresentMode::Mailbox) {
                rune_gpu::PresentMode::Mailbox
            } else {
                rune_gpu::PresentMode::AutoVsync
            }
        }
        rune_gpu::PresentMode::FifoRelaxed => {
            if modes.contains(&rune_gpu::PresentMode::FifoRelaxed) {
                rune_gpu::PresentMode::FifoRelaxed
            } else {
                rune_gpu::PresentMode::AutoVsync
            }
        }
        rune_gpu::PresentMode::Fifo => {
            if modes.contains(&rune_gpu::PresentMode::Fifo) {
                rune_gpu::PresentMode::Fifo
            } else {
                rune_gpu::PresentMode::AutoVsync
            }
        }
    }
}

/// Default tear-free vsync selection when neither explicit `.present_mode(...)`, `vsync(false)`,
/// nor runtime overrides are active.
fn default_vsync_present_mode(
    modes: &[rune_gpu::PresentMode],
    frame_callback_paced: bool,
    frame_latency: u32,
    win32_compositor_clock_mailbox: bool,
) -> rune_gpu::PresentMode {
    if frame_callback_paced && frame_latency <= 1 {
        if modes.contains(&rune_gpu::PresentMode::Fifo) {
            rune_gpu::PresentMode::Fifo
        } else {
            rune_gpu::PresentMode::AutoVsync
        }
    } else if (frame_callback_paced
        || (win32_compositor_clock_mailbox && frame_latency >= 2))
        && modes.contains(&rune_gpu::PresentMode::Mailbox)
    {
        rune_gpu::PresentMode::Mailbox
    } else {
        rune_gpu::PresentMode::AutoVsync
    }
}

/// Pure presentation-mode resolution applying full precedence and capability-safe fallbacks:
///
/// 1. `env_present_mode` (`RUNE_PRESENT_MODE`, desktop `allow_no_vsync` targets only)
/// 2. `env_vsync` (`RUNE_VSYNC`, desktop `allow_no_vsync` targets only)
/// 3. `requested_mode` (explicit builder `.present_mode(...)`; non-vsync modes ignored when
///    `!allow_no_vsync`)
/// 4. `vsync` (builder `.vsync(bool)`; `false` honoured only when `allow_no_vsync`)
/// 5. `win32_compositor_clock_mailbox` (`RUNE_WIN32_COMPOSITOR_CLOCK=1` on Win11 DX12 when
///    `frame_latency >= 2` and `Mailbox` is advertised)
/// 6. Default `AutoVsync` (or Wayland frame-callback-paced `Mailbox`/`Fifo`)
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn resolve_present_mode_with_compositor_clock(
    modes: &[rune_gpu::PresentMode],
    frame_callback_paced: bool,
    vsync: bool,
    requested_mode: Option<rune_gpu::PresentMode>,
    env_present_mode: Option<rune_gpu::PresentMode>,
    env_vsync: Option<bool>,
    allow_no_vsync: bool,
    frame_latency: u32,
    win32_compositor_clock_mailbox: bool,
) -> rune_gpu::PresentMode {
    let win32_mailbox = allow_no_vsync && win32_compositor_clock_mailbox;
    if allow_no_vsync {
        if let Some(mode) = env_present_mode {
            return resolve_explicit_present_mode(modes, mode);
        }
        if let Some(forced_vsync) = env_vsync {
            return if !forced_vsync {
                rune_gpu::PresentMode::AutoNoVsync
            } else {
                default_vsync_present_mode(modes, frame_callback_paced, frame_latency, false)
            };
        }
    }
    if let Some(mode) = requested_mode {
        if allow_no_vsync || present_mode_implies_vsync(mode) {
            return resolve_explicit_present_mode(modes, mode);
        }
        return default_vsync_present_mode(
            modes,
            frame_callback_paced,
            frame_latency,
            win32_mailbox,
        );
    }
    if !vsync && allow_no_vsync {
        rune_gpu::PresentMode::AutoNoVsync
    } else {
        default_vsync_present_mode(modes, frame_callback_paced, frame_latency, win32_mailbox)
    }
}

/// Pure presentation-mode resolution with `win32_compositor_clock_mailbox == false`.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn resolve_present_mode(
    modes: &[rune_gpu::PresentMode],
    frame_callback_paced: bool,
    vsync: bool,
    requested_mode: Option<rune_gpu::PresentMode>,
    env_present_mode: Option<rune_gpu::PresentMode>,
    env_vsync: Option<bool>,
    allow_no_vsync: bool,
    frame_latency: u32,
) -> rune_gpu::PresentMode {
    resolve_present_mode_with_compositor_clock(
        modes,
        frame_callback_paced,
        vsync,
        requested_mode,
        env_present_mode,
        env_vsync,
        allow_no_vsync,
        frame_latency,
        false,
    )
}

/// Picks the swap-chain presentation mode from the surface's advertised `modes`, honouring an
/// opt-in `vsync == false` request (`App::vsync(false)`) where `allow_no_vsync` is true and
/// pairing an explicit `frame_latency <= 1` request on frame-callback-paced Wayland surfaces with
/// [`wgpu::PresentMode::Fifo`].
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn present_mode_with_latency(
    modes: &[rune_gpu::PresentMode],
    frame_callback_paced: bool,
    vsync: bool,
    allow_no_vsync: bool,
    frame_latency: u32,
) -> rune_gpu::PresentMode {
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
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn present_mode_with(
    modes: &[rune_gpu::PresentMode],
    frame_callback_paced: bool,
    vsync: bool,
    allow_no_vsync: bool,
) -> rune_gpu::PresentMode {
    present_mode_with_latency(modes, frame_callback_paced, vsync, allow_no_vsync, 2)
}

/// Picks the default (vsync-enabled) swap-chain presentation mode from the surface's advertised
/// `modes`: [`wgpu::PresentMode::Mailbox`] on Wayland frame-callback-paced surfaces when offered,
/// otherwise [`wgpu::PresentMode::AutoVsync`].
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn present_mode(
    modes: &[rune_gpu::PresentMode],
    frame_callback_paced: bool,
) -> rune_gpu::PresentMode {
    present_mode_with(modes, frame_callback_paced, true, ALLOW_NO_VSYNC)
}
