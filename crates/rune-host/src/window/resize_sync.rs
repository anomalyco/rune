//! Windows drag-only synchronized resize policy ([`ResizeSync`]).

/// Controls whether a Windows app window opts into Rune's drag-only synchronized resize path
/// between `WM_ENTERSIZEMOVE` and `WM_EXITSIZEMOVE`.
///
/// Configure per window with [`App::resize_sync`](crate::App::resize_sync) or
/// [`WindowSpec::resize_sync`](crate::WindowSpec::resize_sync). Defaults to [`ResizeSync::Auto`].
///
/// # What the path does
///
/// During a live border drag on an eligible Windows window (opaque, hardware D3D12 adapter,
/// 8-bit swap-chain format, DirectComposition `DxgiFromVisual` with a settled Rune-owned
/// `Handover`), Rune releases any active video layers, renders drag frames into a capacited
/// 2-slot D3D12 shared texture ring, synchronizes via shared fences into a D3D11
/// `DXGI_SWAP_EFFECT_DISCARD` copy-model HWND swap chain presented inside `WM_PAINT`
/// (`BeginPaint`/`EndPaint`), detaches the DirectComposition root (`IDCompositionTarget::SetRoot`)
/// once DWM has composed two frames after the first drag present,
/// and pairs with `WM_NCCALCSIZE` `WVR_VALIDRECTS` and `WM_ERASEBKGND` suppression so content
/// stays in step with left- and top-edge drags with zero presents to the hidden D3D12
/// composition swap chain. On `WM_EXITSIZEMOVE`, one normal D3D12 flip-model frame completes
/// before DirectComposition re-attaches and drag textures and the copy-model swap chain are freed.
///
/// To avoid unsynced steps at the start of a border drag while waiting for those two DWM
/// compositions, `WM_ENTERSIZEMOVE` entered from `WM_SYSCOMMAND(SC_SIZE)` (and never
/// `SC_MOVE` title-bar drags) wakes the window to pre-prime the first copy-model frame at the
/// current size and arm `WVR_VALIDRECTS` before the first resize step arrives.
///
/// # Cost and documented-API limit
///
/// - **Launch and non-drag cost**: zero. When disabled (the default today), during title-bar
///   moves (`SC_MOVE`), or before the first border resize, no D3D11 device, shared texture, or
///   second swap chain is created.
/// - **Drag and post-drag memory**: the lazily created D3D11 device, shared fences, capacited
///   2-slot shared texture ring, and copy-model swap chain live only for the active drag and are
///   trimmed and released as soon as the drag finishes and steady-state DirectComposition
///   presentation resumes, so idle windows retain zero drag GPU memory.
/// - **Hybrid GPU laptops**: per Microsoft Learn (*For best performance, use DXGI flip model*),
///   bitblt (`DXGI_SWAP_EFFECT_DISCARD`) presents can incur an extra cross-adapter copy on hybrid
///   laptops.
/// - **Occasional late step**: per Microsoft Learn (`DXGI_SWAP_EFFECT`, `DXGI_SCALING`,
///   `WM_NCCALCSIZE`, `IDCompositionTarget::SetRoot`), `DXGI_SWAP_EFFECT_DISCARD` requires
///   `DXGI_SCALING_STRETCH` (only flip-model supports `DXGI_SCALING_NONE`), so the HWND swap
///   chain resizes on each size step and an occasional step that straddles a refresh boundary
///   (~5% on fast 239 Hz drags) can still appear one step out of place. Rune uses public
///   Microsoft-documented APIs only; undocumented Windows resize-sync interfaces are not used.
///
/// # Environment override and kill switch
///
/// `RUNE_RESIZE_SYNC` overrides the configured builder value for every window without a rebuild:
///
/// - `"1"`, `"true"`, `"yes"`, or `"on"` (ASCII case-insensitive) selects [`ResizeSync::On`].
/// - `"0"`, `"false"`, `"no"`, or `"off"` selects [`ResizeSync::Off`] and acts as an unconditional
///   kill switch over [`ResizeSync::On`].
/// - `"auto"` selects [`ResizeSync::Auto`].
/// - Unset, empty, or unrecognized values leave the builder value in effect.
///
/// # Where it does nothing
///
/// On macOS, synchronous non-live-resize redraws (such as zoom / un-zoom frame animations) are
/// enabled by default under [`ResizeSync::Auto`] and [`ResizeSync::On`], and [`ResizeSync::Off`]
/// (or `RUNE_RESIZE_SYNC=0`) opts out to deferred redraws. On Linux, web (`wasm32`), iOS,
/// headless runs, overlays, transparent windows
/// (including `WindowBackdrop` and `El::system_material`), `WGPU_DX12_PRESENTATION_SYSTEM=hwnd`,
/// software/WARP adapters, non-8-bit (HDR) surface formats, and windows still on CPU-first,
/// handover, or rebinding modes.
///
/// ```no_run
/// use rune::{App, AppSpec, ResizeSync, el};
///
/// App::new(AppSpec::new("Settings", (620.0, 520.0), || (), |_, _| el()))
///     .resize_sync(ResizeSync::On)
///     .run();
/// ```
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ResizeSync {
    /// Framework default: currently resolves to off so Windows windows stay on DirectComposition
    /// flip-model presentation, and may turn on for eligible Windows windows in a later release
    /// once more GPU and Windows configurations have been verified.
    #[default]
    Auto,
    /// Opt into the drag-only synchronized resize path on eligible Windows hardware windows.
    On,
    /// Always stay on normal DirectComposition flip-model presentation during live drags.
    Off,
}

impl ResizeSync {
    /// Environment variable overriding [`App::resize_sync`](crate::App::resize_sync) and
    /// [`WindowSpec::resize_sync`](crate::WindowSpec::resize_sync) without a rebuild.
    #[doc(hidden)] pub const ENV_VAR: &str = "RUNE_RESIZE_SYNC";

    /// Parses a `RUNE_RESIZE_SYNC` environment value.
    #[doc(hidden)] pub fn parse_env(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed == "1"
            || trimmed.eq_ignore_ascii_case("true")
            || trimmed.eq_ignore_ascii_case("yes")
            || trimmed.eq_ignore_ascii_case("on")
        {
            Some(Self::On)
        } else if trimmed == "0"
            || trimmed.eq_ignore_ascii_case("false")
            || trimmed.eq_ignore_ascii_case("no")
            || trimmed.eq_ignore_ascii_case("off")
        {
            Some(Self::Off)
        } else if trimmed.eq_ignore_ascii_case("auto") {
            Some(Self::Auto)
        } else {
            None
        }
    }

    /// Resolves the effective mode from this builder value and an optional `RUNE_RESIZE_SYNC`
    /// override. A recognized override wins over `self` (so `0`/`false`/`no`/`off` is an
    /// unconditional kill switch over [`Self::On`]).
    #[doc(hidden)] pub fn resolve(self, env: Option<&str>) -> Self {
        env.and_then(Self::parse_env).unwrap_or(self)
    }

    /// Effective mode for this window, resolving `RUNE_RESIZE_SYNC` over `self`.
    #[cfg_attr(not(any(target_os = "windows", target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn effective(self) -> Self {
        self.resolve(crate::env::var(Self::ENV_VAR).as_deref())
    }

    /// Whether the Windows drag-only synchronized resize path is enabled for this effective mode.
    ///
    /// Today [`Self::Auto`] resolves to `false`; [`Self::On`] resolves to `true`; [`Self::Off`]
    /// resolves to `false`.
    #[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn is_enabled(self) -> bool {
        matches!(self, Self::On)
    }

    /// Whether macOS synchronous non-live-resize redraws (such as zoom / un-zoom frame
    /// animations) are enabled for this effective mode: on for [`Self::Auto`] and [`Self::On`],
    /// and opted out only for [`Self::Off`].
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn allows_macos_sync_redraw(self) -> bool {
        !matches!(self, Self::Off)
    }
}

impl<S: 'static> crate::App<S> {
    /// Controls the Windows drag-only synchronized resize path for this app's window
    /// ([`ResizeSync`]).
    ///
    /// Defaults to [`ResizeSync::Auto`], which resolves to off today so Windows windows keep
    /// normal DirectComposition flip-model presentation, and may turn on for eligible Windows
    /// windows in a later release once more GPU and OS configurations have been verified.
    /// [`ResizeSync::On`] opts eligible opaque hardware D3D12 windows into the drag-only
    /// copy-model path between `WM_ENTERSIZEMOVE` and `WM_EXITSIZEMOVE` (with an accepted ~5%
    /// occasional late step on very fast high-refresh drags, a transient D3D11 device released
    /// when the drag ends, and extra cross-adapter copy work on hybrid GPU laptops per
    /// Microsoft Learn *For best performance, use DXGI flip model*). [`ResizeSync::Off`] stays
    /// on normal DirectComposition flip-model presentation.
    ///
    /// `RUNE_RESIZE_SYNC` overrides this setting without a rebuild (`1`/`true`/`yes`/`on` =>
    /// `On`, `0`/`false`/`no`/`off` => `Off` kill switch, `auto` => `Auto`). Ignored on macOS,
    /// Linux, web, iOS, headless runs, overlays, transparent windows, `DxgiFromHwnd`, WARP,
    /// HDR formats, and CPU/handover/rebinding windows.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, ResizeSync, el};
    ///
    /// App::new(AppSpec::new("Settings", (620.0, 520.0), || (), |_, _| el()))
    ///     .resize_sync(ResizeSync::On)
    ///     .run();
    /// ```
    pub fn resize_sync(mut self, mode: ResizeSync) -> Self {
        self.resize_sync = mode;
        self
    }
}

/// Outcome of a single `WaitForSingleObject` call on a D3D11 fence's auto-reset Win32 event.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum FenceWaitOutcome {
    Signaled,
    TimedOut,
    Failed(u32),
}

/// Waits on an auto-reset Win32 event until `completed()` reaches `target`, clearing any stale
/// signal via `reset_event()` before calling `arm_event(target)` and looping on `completed()`
/// after every wakeup so a late completion from an earlier timed-out wait can never prematurely
/// satisfy a later drag's wait.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn wait_for_fence_value(
    target: u64,
    timeout_ms: u32,
    mut completed: impl FnMut() -> u64,
    mut reset_event: impl FnMut(),
    mut arm_event: impl FnMut(u64) -> Result<(), String>,
    mut wait_event: impl FnMut(u32) -> FenceWaitOutcome,
    mut elapsed_ms: impl FnMut() -> u32,
) -> Result<(), String> {
    const WAIT_TIMEOUT_CODE: u32 = 0x102;
    if target == 0 {
        return Ok(());
    }
    let check = |value: u64| -> Option<Result<(), String>> {
        if value == u64::MAX {
            Some(Err("D3D11 release fence reported device removal".into()))
        } else if value >= target {
            Some(Ok(()))
        } else {
            None
        }
    };
    if let Some(done) = check(completed()) {
        return done;
    }
    reset_event();
    arm_event(target)?;
    loop {
        if let Some(done) = check(completed()) {
            return done;
        }
        let remaining = timeout_ms.saturating_sub(elapsed_ms());
        if remaining == 0 {
            return Err(fence_wait_err(WAIT_TIMEOUT_CODE));
        }
        match wait_event(remaining) {
            FenceWaitOutcome::Signaled => {
                // Re-check `completed()` at the top of the loop: a stale auto-reset signal from
                // an earlier timed-out `SetEventOnCompletion` must not wake this wait early.
            }
            FenceWaitOutcome::TimedOut => {
                if let Some(done) = check(completed()) {
                    return done;
                }
                return Err(fence_wait_err(WAIT_TIMEOUT_CODE));
            }
            FenceWaitOutcome::Failed(code) => {
                return Err(fence_wait_err(code));
            }
        }
    }
}

/// [`wait_for_fence_value`]'s timeout or failure message, outlined so each closure-generic copy of
/// the wait loop doesn't carry its own formatting code.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[cold]
#[inline(never)]
fn fence_wait_err(code: u32) -> String {
    format!("D3D11 present fence wait timed out or failed ({code:#x})")
}

/// Win32 `WM_SYSCOMMAND` low-4-bit mask documented on Microsoft Learn: bits `0..=3` carry
/// internal system codes (such as `WMSZ_*` resize edges), so callers must mask `wParam` with
/// `0xFFF0` before comparing against `SC_SIZE`.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const SYSCOMMAND_MASK: usize = 0xFFF0;

/// Win32 `SC_SIZE` system command identifier (`0xF000`).
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const SYSCOMMAND_SC_SIZE: usize = 0xF000;

/// Returns `true` when a `WM_SYSCOMMAND` `wParam` starts a window resize loop (`SC_SIZE`,
/// covering mouse border/corner drags `SC_SIZE | 1..=8` and keyboard system-menu Size
/// `SC_SIZE | 0`), and `false` for title-bar moves (`SC_MOVE = 0xF010`) and other commands.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const fn syscommand_is_size(wparam: usize) -> bool {
    (wparam & SYSCOMMAND_MASK) == SYSCOMMAND_SC_SIZE
}

/// Pending modal size-move edge transitions captured by the Win32 `dpi_drag` subclass.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct ResizeSyncSignal {
    pub entered: bool,
    /// `true` when `WM_ENTERSIZEMOVE` fired inside `WM_SYSCOMMAND(SC_SIZE)` (border/corner drag
    /// or keyboard system-menu Size), `false` for `SC_MOVE` title-bar drags or loops entered
    /// outside `WM_SYSCOMMAND(SC_SIZE)`.
    pub size_drag: bool,
    pub exited: bool,
    pub destroyed: bool,
}

/// Pure per-HWND flag tracker for the Win32 `dpi_drag` subclass handoff of
/// `WM_SYSCOMMAND(SC_SIZE)`, `WM_ENTERSIZEMOVE`, and `WM_EXITSIZEMOVE` to `Host`.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct ResizeSyncFlags {
    pub active: bool,
    #[doc(hidden)] pub size_command_depth: u32,
    #[doc(hidden)] pub entered: bool,
    #[doc(hidden)] pub size_drag: bool,
    #[doc(hidden)] pub exited: bool,
    #[doc(hidden)] pub destroyed: bool,
}

#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
impl ResizeSyncFlags {
    /// Marks entry into a `WM_SYSCOMMAND(SC_SIZE)` dispatch frame on this HWND's call stack.
    #[doc(hidden)] pub fn push_size_command(&mut self) {
        self.size_command_depth = self.size_command_depth.saturating_add(1);
    }

    /// Marks exit from a `WM_SYSCOMMAND(SC_SIZE)` dispatch frame on normal return or unwind.
    #[doc(hidden)] pub fn pop_size_command(&mut self) {
        self.size_command_depth = self.size_command_depth.saturating_sub(1);
    }

    /// Records `WM_ENTERSIZEMOVE`. Returns `true` when entered inside `WM_SYSCOMMAND(SC_SIZE)`
    /// so the subclass wakes `Host` to pre-prime the copy-model swap chain at the current size
    /// before the first resize step arrives.
    #[doc(hidden)] pub fn on_enter_size_move(&mut self) -> bool {
        let is_size = self.size_command_depth > 0;
        self.entered = true;
        self.size_drag = is_size;
        self.exited = false;
        is_size
    }

    /// Records `WM_EXITSIZEMOVE`, clearing `active` (`WVR_VALIDRECTS` / erase suppression) and
    /// any unconsumed `size_drag` pre-prime hint so a brief click-and-release allocates nothing.
    #[doc(hidden)] pub fn on_exit_size_move(&mut self) {
        self.active = false;
        self.size_drag = false;
        self.exited = true;
    }

    /// Drains all pending edge flags for this HWND.
    #[doc(hidden)] pub fn take(&mut self) -> ResizeSyncSignal {
        ResizeSyncSignal {
            entered: std::mem::take(&mut self.entered),
            size_drag: std::mem::take(&mut self.size_drag),
            exited: std::mem::take(&mut self.exited),
            destroyed: std::mem::take(&mut self.destroyed),
        }
    }
}

/// Inputs deciding whether a drained `WM_ENTERSIZEMOVE` signal should pre-prime the drag-resize
/// copy-model swap chain at the window's current size before the first resize step arrives.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct PreprimeInputs {
    /// Caller is on an idle wake or paint rather than a `WM_SIZE` handler that already holds
    /// the next size step (prevents back-to-back rendering of stale and new sizes).
    pub allow_preprime: bool,
    /// `WM_ENTERSIZEMOVE` fired inside `WM_SYSCOMMAND(SC_SIZE)` (never `SC_MOVE`).
    pub size_drag: bool,
    /// `WM_EXITSIZEMOVE` was already captured in the same drained batch.
    pub exited: bool,
    /// Window is still inside the modal size-move loop.
    pub in_size_move: bool,
    /// Window is shown, uncovered, and not minimized.
    pub drawable: bool,
    /// Current swap-chain configuration size `(width, height)`.
    pub config_size: (u32, u32),
    /// Current live client inner size mapped through `drawable_size`.
    pub client_drawable_size: (u32, u32),
}

/// Returns the current drawable size to pre-prime at `WM_ENTERSIZEMOVE`, or `None` to stay in
/// `State::Entering` with zero GPU allocations until a resize step arrives.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const fn preprime_target_size(inputs: PreprimeInputs) -> Option<(u32, u32)> {
    let (w, h) = inputs.config_size;
    if inputs.allow_preprime
        && inputs.size_drag
        && !inputs.exited
        && inputs.in_size_move
        && inputs.drawable
        && w > 0
        && h > 0
        && inputs.client_drawable_size.0 == w
        && inputs.client_drawable_size.1 == h
    {
        Some((w, h))
    } else {
        None
    }
}

/// Action taken by a `Redraw` tick while `ResizeSync` is in `DcompPhase::Priming`.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PrimingRedrawAction {
    /// DWM has already composed at least `detach_frames` compositions since the first drag
    /// present and the window has no animation or dirty state pending: detach DirectComposition
    /// directly without a redundant GPU render and present.
    DetachWithoutRender,
    /// DWM composition timing became unavailable: abort drag sync and fall back cleanly to
    /// normal DirectComposition presentation.
    AbortUnavailable,
    /// Render and present a drag frame (either the window needs a new frame, or DWM has not yet
    /// reached `presented_at + detach_frames` so a present nudges composition even on PSR panels).
    RenderAndPoll,
}

/// Chooses how a `Redraw` during `DcompPhase::Priming` advances the DWM detach gate.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const fn priming_redraw_action(
    needs_frame: bool,
    presented_at: u64,
    dwm_frame: Option<u64>,
    detach_frames: u64,
) -> PrimingRedrawAction {
    if needs_frame {
        return PrimingRedrawAction::RenderAndPoll;
    }
    match dwm_frame {
        None => PrimingRedrawAction::AbortUnavailable,
        Some(now) if now >= presented_at && now - presented_at >= detach_frames => {
            PrimingRedrawAction::DetachWithoutRender
        }
        Some(_) => PrimingRedrawAction::RenderAndPoll,
    }
}
