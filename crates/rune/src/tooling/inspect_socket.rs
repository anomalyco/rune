//! Live inspector and synthetic input socket (`--inspect-socket PATH`, experimental Unix v1).
//!
//! Exposes a newline-delimited JSON-RPC 2.0 protocol over an owner-only (`0o600`) Unix domain
//! socket for tooling builds (`dev_tooling_enabled()`). Reuses [`crate::tooling::tree_json_core`],
//! [`crate::tooling::try_parse_script`], [`crate::tooling::script_point`],
//! [`crate::tooling::script_input`], and staged frame readback (`crate::frame::capture`, with PNG
//! encoding and file writes kept off the UI thread).
//!
//! Normal release builds (without `rune/tooling` or `rune/hot`) never parse `--inspect-socket`
//! from process argv and refuse explicit `App::args` requests. Non-Unix targets return a clear
//! unsupported error in v1.

pub(crate) mod protocol;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) mod transport;

#[cfg(test)]
mod tests;

/// Protocol identifier returned by `hello`.
pub(crate) const PROTOCOL_NAME: &str = "rune-inspect";
/// Wire protocol version returned by `hello`.
pub(crate) const PROTOCOL_VERSION: u32 = 1;
/// Maximum byte length of a single newline-delimited JSON-RPC request line (1 MiB).
pub(crate) const MAX_REQUEST_BYTES: usize = 1024 * 1024;
/// Maximum expanded script events accepted in a single `input` request.
pub(crate) const MAX_INPUT_EVENTS: usize = 4096;
/// Maximum concurrent client connections accepted on the Unix socket.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) const MAX_CLIENTS: usize = 8;
/// Maximum queued incoming requests waiting for the UI thread.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) const MAX_PENDING_REQUESTS: usize = 256;
/// Default timeout (seconds) for `wait`, `input` (`awaitFrame: true`), and `clock` (`advance`).
pub(crate) const DEFAULT_WAIT_TIMEOUT_S: f64 = 10.0;
/// Maximum timeout (seconds) accepted by `wait`, `input`, and `clock`.
pub(crate) const MAX_WAIT_TIMEOUT_S: f64 = 300.0;
/// Maximum single virtual clock advance step (seconds).
pub(crate) const MAX_CLOCK_ADVANCE_S: f64 = 60.0;

/// Error returned when `--inspect-socket` is requested without dev tooling enabled.
pub(crate) const TOOLING_DISABLED_ERROR: &str =
    "--inspect-socket requires a debug build or the rune/tooling feature (run with --features rune/tooling)";

/// Error returned on non-Unix targets in v1.
pub(crate) const UNSUPPORTED_PLATFORM_ERROR: &str =
    "--inspect-socket is currently supported on Unix targets only (Windows named-pipe transport is not yet implemented)";

/// Checks whether `--inspect-socket` may start in this build and on this target platform.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn check_launch_support(dev_tooling: bool) -> Result<(), String> {
    if !dev_tooling {
        return Err(TOOLING_DISABLED_ERROR.to_owned());
    }
    #[cfg(unix)]
    {
        Ok(())
    }
    #[cfg(not(unix))]
    {
        Err(UNSUPPORTED_PLATFORM_ERROR.to_owned())
    }
}

/// Optional deterministic virtual clock mode for one windowed `Host`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct VirtualClock {
    enabled: bool,
    pending_dt: f64,
}

impl VirtualClock {
    /// Whether this window is currently driven by manual virtual clock steps instead of wall time.
    #[inline]
    pub(crate) const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Switches between virtual clock mode (`true`) and normal wall clock mode (`false`).
    /// Leaving virtual mode clears any queued virtual `dt`.
    pub(crate) fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.pending_dt = 0.0;
        }
    }

    /// Queues `dt` seconds to advance on the next rendered frame. Returns `Err` when virtual mode
    /// is disabled or `dt` is invalid.
    pub(crate) fn queue_advance(&mut self, dt: f64) -> Result<(), &'static str> {
        if !self.enabled {
            return Err("clock is in wall mode; switch to virtual mode first with {\"mode\": \"virtual\"}");
        }
        if !(dt.is_finite() && (0.0..=MAX_CLOCK_ADVANCE_S).contains(&dt)) {
            return Err("clock advance must be finite and between 0 and 60 seconds");
        }
        self.pending_dt = (self.pending_dt + dt).min(MAX_CLOCK_ADVANCE_S);
        Ok(())
    }

    /// Whether a positive virtual delta is still queued for a redraw.
    #[inline]
    pub(crate) fn has_pending_dt(&self) -> bool {
        self.enabled && self.pending_dt > 0.0
    }

    /// Consumes and returns the delta for the next rendered frame while in virtual mode, or `None`
    /// in wall clock mode.
    pub(crate) fn take_dt(&mut self) -> Option<f64> {
        if !self.enabled {
            return None;
        }
        let dt = self.pending_dt;
        self.pending_dt = 0.0;
        Some(dt)
    }

    /// Wire label for the current clock mode.
    pub(crate) const fn mode_str(&self) -> &'static str {
        if self.enabled { "virtual" } else { "wall" }
    }
}

/// Per-window state maintained for live inspector socket commands (`Host::inspect`).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct HostInspectState {
    pub(crate) last_down: (f32, f32),
    pub(crate) drag_target: Option<(f32, f32)>,
    pub(crate) virtual_clock: VirtualClock,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl HostInspectState {
    #[inline]
    pub(crate) const fn virtual_clock_enabled(&self) -> bool {
        self.virtual_clock.is_enabled()
    }

    #[inline]
    pub(crate) fn has_pending_virtual_dt(&self) -> bool {
        self.virtual_clock.has_pending_dt()
    }

    #[inline]
    pub(crate) fn take_virtual_dt(&mut self) -> Option<f64> {
        self.virtual_clock.take_dt()
    }
}