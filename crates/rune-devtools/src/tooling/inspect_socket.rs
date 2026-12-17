//! Live inspector and synthetic input socket (`--inspect-socket PATH`, Unix & Windows v2).
//!
//! Exposes a newline-delimited JSON-RPC 2.0 protocol over an owner-only (`0o600`) Unix domain
//! socket on Unix or a same-user explicit-DACL Windows named pipe (`\\.\pipe\<name>`) on Windows
//! for tooling builds (`dev_tooling_enabled()`). Reuses [`crate::tooling::tree_json_core`],
//! [`crate::tooling::try_parse_script`], [`crate::tooling::script_point`],
//! [`crate::tooling::script_input`], [`crate::rewind::capture`], and staged frame readback
//! (`crate::frame::capture`, with PNG encoding and file writes kept off the UI thread).
//!
//! Normal release builds (without `rune/tooling` or `rune/hot`) never parse `--inspect-socket`
//! from process argv and refuse explicit `App::args` requests.

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub mod protocol;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub mod query;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub mod recording;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub mod semantic;
#[cfg(any(unix, windows))]
#[doc(hidden)] pub mod stdin;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub mod transport;
#[cfg(unix)]
#[doc(hidden)] pub mod unix;
#[cfg(windows)]
#[doc(hidden)] pub mod windows;
#[cfg(all(
    not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")),
    any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"),
))]
#[doc(hidden)] pub mod desktop_host;
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub mod mobile;
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub mod writer;


/// Protocol identifier returned by `hello`.
#[doc(hidden)] pub const PROTOCOL_NAME: &str = "rune-inspect";
/// Minimum backwards-compatible wire protocol version supported by this server.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const PROTOCOL_MIN_VERSION: u32 = 1;
/// Wire protocol version returned by `hello`.
#[doc(hidden)] pub const PROTOCOL_VERSION: u32 = 2;
/// Rune crate package version advertised in `hello`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const RUNE_PKG_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Rune git revision captured at compile time (empty when built outside git/Cargo git checkout).
#[cfg(feature = "devtools")]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const RUNE_BUILD_REV: &str = rune_preview::RUNE_BUILD_REV;
/// Rune git revision captured at compile time (empty unless `RUNE_BUILD_REV` is set in the
/// build environment when `devtools` is disabled).
#[cfg(not(feature = "devtools"))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const RUNE_BUILD_REV: &str = match option_env!("RUNE_BUILD_REV") {
    Some(rev) => rev,
    None => "",
};
/// Maximum byte length of a single newline-delimited JSON-RPC request line (1 MiB).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const MAX_REQUEST_BYTES: usize = 1024 * 1024;
/// Maximum expanded script events accepted in a single `input` request.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const MAX_INPUT_EVENTS: usize = 4096;
/// Maximum concurrent client connections accepted on the inspect socket / named pipe.
#[cfg_attr(not(any(unix, windows)), allow(dead_code))]
#[doc(hidden)] pub const MAX_CLIENTS: usize = 8;
/// Maximum queued incoming requests waiting for the UI thread.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const MAX_PENDING_REQUESTS: usize = 256;
/// Maximum in-flight requests (including notifications and deferred waits/snaps) per client.
#[cfg_attr(not(any(unix, windows)), allow(dead_code))]
#[doc(hidden)] pub const MAX_INFLIGHT_PER_CLIENT: usize = 8;
/// Maximum total in-flight requests across all connected inspect clients.
#[cfg_attr(not(any(unix, windows)), allow(dead_code))]
#[doc(hidden)] pub const MAX_INFLIGHT_GLOBAL: usize = 64;
/// Maximum deferred `wait` / `awaitFrame` entries parked on the UI coordinator.
#[cfg_attr(any(target_arch = "wasm32", target_os = "android", not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub const MAX_PENDING_WAITS: usize = 64;
/// Maximum concurrent paced `input` batches parked on the UI coordinator.
#[cfg_attr(any(target_arch = "wasm32", target_os = "android", not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub const MAX_PACED_BATCHES: usize = 16;
/// Maximum concurrent in-flight `snap` GPU readback callbacks across all windows.
#[cfg_attr(any(target_arch = "wasm32", target_os = "android", not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub const MAX_PENDING_SNAPS: usize = 32;
/// Maximum UTF-16 code units allowed in a Win32 named pipe path (`\\.\pipe\<name>`).
#[doc(hidden)] pub const MAX_WINDOWS_PIPE_UNITS: usize = 256;
/// Maximum explicit `allowKeys` entries accepted in a single `tree.diff` or `capture.save` call.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const MAX_ALLOW_KEYS: usize = 256;
/// Default timeout (seconds) for `wait`, `input`, `action`, and `clock` (`awaitFrame: true`).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const DEFAULT_WAIT_TIMEOUT_S: f64 = 10.0;
/// Maximum timeout (seconds) accepted by `wait`, `input`, `action`, and `clock`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const MAX_WAIT_TIMEOUT_S: f64 = 300.0;
/// Maximum single virtual clock advance step (seconds).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const MAX_CLOCK_ADVANCE_S: f64 = 60.0;
/// Maximum total time span (seconds) allowed in one paced `input` batch.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const MAX_PACED_INPUT_SPAN_S: f64 = 60.0;

/// Error returned when `--inspect-socket` is requested without dev tooling enabled.
#[doc(hidden)] pub const TOOLING_DISABLED_ERROR: &str =
    "--inspect-socket requires a debug build with the default rune/json feature or the rune/tooling feature (run with --features rune/tooling)";

/// Error returned on targets lacking both Unix domain sockets and Windows named pipes.
#[cfg_attr(any(unix, windows), allow(dead_code))]
#[doc(hidden)] pub const UNSUPPORTED_PLATFORM_ERROR: &str =
    "--inspect-socket is only supported on Unix (domain socket) and Windows (local named pipe)";

/// Whether `path` selects the local `stdin`/`stdout` JSON-RPC transport.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn is_stdin_transport_path(path: &std::path::Path) -> bool {
    path == std::path::Path::new("stdin")
}

/// Transport label advertised in `hello` for the active server transport.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const fn transport_name_for(is_stdin: bool) -> &'static str {
    if is_stdin {
        "stdin"
    } else {
        transport_name()
    }
}

/// Transport label advertised in `hello`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const fn transport_name() -> &'static str {
    #[cfg(unix)]
    {
        "unix"
    }
    #[cfg(windows)]
    {
        "windows-named-pipe"
    }
    #[cfg(not(any(unix, windows)))]
    {
        "unsupported"
    }
}

/// Checks whether `--inspect-socket` may start in this build and on this target platform.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn check_launch_support(dev_tooling: bool) -> Result<(), String> {
    if !dev_tooling {
        return Err(TOOLING_DISABLED_ERROR.to_owned());
    }
    #[cfg(any(unix, windows))]
    {
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    {
        Err(UNSUPPORTED_PLATFORM_ERROR.to_owned())
    }
}

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn pipe_err(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

/// Validates and normalizes a Windows local named-pipe path (`\\.\pipe\<name>`).
///
/// Rejects empty paths, NUL bytes, control characters, remote UNC pipe hosts (`\\server\pipe\...`),
/// non-pipe filesystem paths, trailing separators, `..` traversal components, and names longer
/// than 256 UTF-16 code units.
#[cfg_attr(not(any(windows, test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn normalize_windows_pipe_name(raw: &str) -> Result<String, String> {
    if raw.is_empty() {
        return Err("--inspect-socket needs a non-empty named pipe path".into());
    }
    if raw.contains('\0') {
        return Err("--inspect-socket pipe path must not contain NUL bytes".into());
    }
    if raw.chars().any(char::is_control) {
        return Err("--inspect-socket pipe path must not contain control characters".into());
    }
    let normalized = raw.replace('/', "\\");
    // ASCII case-insensitive prefix check without lower-casing a copy of the whole path.
    let Some(rest) = normalized
        .get(..9)
        .filter(|prefix| prefix.eq_ignore_ascii_case(r"\\.\pipe\"))
        .map(|_| &normalized[9..])
    else {
        return Err(pipe_err(format_args!(
            "--inspect-socket on Windows requires a local named pipe path starting with \\\\.\\pipe\\ (got {raw:?})"
        )));
    };
    if rest.is_empty() || rest.starts_with('\\') || rest.ends_with('\\') {
        return Err(pipe_err(format_args!(
            "--inspect-socket Windows pipe name after \\\\.\\pipe\\ must be non-empty without leading/trailing backslashes (got {raw:?})"
        )));
    }
    if rest.split('\\').any(|seg| seg.is_empty() || seg == "." || seg == "..") {
        return Err(pipe_err(format_args!(
            "--inspect-socket Windows pipe path contains invalid relative or empty segment (got {raw:?})"
        )));
    }
    let canonical = [r"\\.\pipe\", rest].concat();
    let utf16_len = canonical.encode_utf16().count();
    if utf16_len > MAX_WINDOWS_PIPE_UNITS {
        return Err(pipe_err(format_args!(
            "--inspect-socket Windows pipe path is {utf16_len} UTF-16 units, exceeding limit of {MAX_WINDOWS_PIPE_UNITS}"
        )));
    }
    Ok(canonical)
}

/// Optional deterministic virtual clock mode for one windowed `Host`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct VirtualClock {
    #[doc(hidden)] pub enabled: bool,
    #[doc(hidden)] pub pending_dt: f64,
}

#[allow(dead_code)]
impl VirtualClock {
    /// Whether this window is currently driven by manual virtual clock steps instead of wall time.
    #[inline]
    #[doc(hidden)] pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Switches between virtual clock mode (`true`) and normal wall clock mode (`false`).
    /// Leaving virtual mode clears any queued virtual `dt`.
    #[doc(hidden)] pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.pending_dt = 0.0;
        }
    }

    /// Queues `dt` seconds to advance on the next rendered frame. Returns `Err` when virtual mode
    /// is disabled or `dt` is invalid.
    #[doc(hidden)] pub fn queue_advance(&mut self, dt: f64) -> Result<(), &'static str> {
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
    #[doc(hidden)] pub fn has_pending_dt(&self) -> bool {
        self.enabled && self.pending_dt > 0.0
    }

    /// Consumes and returns the delta for the next rendered frame while in virtual mode, or `None`
    /// in wall clock mode.
    #[doc(hidden)] pub fn take_dt(&mut self) -> Option<f64> {
        if !self.enabled {
            return None;
        }
        let dt = self.pending_dt;
        self.pending_dt = 0.0;
        Some(dt)
    }

    /// Wire label for the current clock mode.
    #[doc(hidden)] pub const fn mode_str(&self) -> &'static str {
        if self.enabled { "virtual" } else { "wall" }
    }
}

/// Per-window state maintained for live inspector socket commands (`Host::inspect`).
#[allow(dead_code)]
#[derive(Debug, Default)]
#[doc(hidden)] pub struct HostInspectState {
    #[doc(hidden)] pub last_down: (f32, f32),
    #[doc(hidden)] pub drag_target: Option<(f32, f32)>,
    /// Starting logical viewport captured on the opening `(0, 0)` step of an eased `resize`
    /// gesture so subsequent cumulative offsets apply relative to the gesture origin.
    #[doc(hidden)] pub resize_from: Option<(f32, f32)>,
    #[doc(hidden)] pub virtual_clock: VirtualClock,
    #[doc(hidden)] pub semantic: semantic::SemanticTracker,
    /// Keeps this window non-activating under `--inspect-background` until explicitly promoted
    /// via `window.foreground`.
    #[doc(hidden)] pub background_lock: bool,
    /// Count of offscreen fallback frames rendered while this window was occluded or stalled.
    #[doc(hidden)] pub offscreen_presents: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

#[allow(dead_code)]
impl HostInspectState {
    #[inline]
    #[doc(hidden)] pub const fn virtual_clock_enabled(&self) -> bool {
        self.virtual_clock.is_enabled()
    }

    #[inline]
    #[doc(hidden)] pub fn has_pending_virtual_dt(&self) -> bool {
        self.virtual_clock.has_pending_dt()
    }

    #[inline]
    #[doc(hidden)] pub fn take_virtual_dt(&mut self) -> Option<f64> {
        self.virtual_clock.take_dt()
    }

    #[inline]
    #[doc(hidden)] pub fn offscreen_presents(&self) -> u64 {
        self.offscreen_presents
            .load(std::sync::atomic::Ordering::Acquire)
    }

    #[inline]
    #[doc(hidden)] pub fn record_offscreen_present(&self) -> u64 {
        self.offscreen_presents
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
            .saturating_add(1)
    }

    #[inline]
    #[doc(hidden)] pub fn offscreen_counter(&self) -> std::sync::Arc<std::sync::atomic::AtomicU64> {
        std::sync::Arc::clone(&self.offscreen_presents)
    }
}

#[cfg(all(
    not(target_arch = "wasm32"),
    debug_assertions,
    feature = "json",
    not(any(feature = "devtools", test, feature = "test-hooks"))
))]
#[allow(dead_code)]
#[doc(hidden)] pub mod live_helpers {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use rune_json::json;

    use crate::frame::capture::{CaptureKind, CapturedData};
    use crate::runtime::RuntimeCore;
    use crate::tooling::PreferPrefsExt;

    use super::protocol::{ERR_GUARD_REQUIRED, ERR_RECORDING, WaitCondition};
    use super::query::AppearancePatch;
    use super::recording::{LiveRecorder, MAX_ACTIVE_RECORDINGS};
    use super::transport::ReplyHandle;

    impl WaitCondition {
        #[doc(hidden)] pub fn next_frame(before_frame: u64) -> Self {
            Self { frame: Some(before_frame.saturating_add(1)), ..Default::default() }
        }
    }

    impl AppearancePatch {
        #[doc(hidden)] pub fn apply_appearance_patch_to_runtime<H>(
            &self,
            target: &mut H,
            rt_mut: impl Fn(&mut H) -> &mut RuntimeCore,
            set_scheme: impl FnOnce(&mut H, crate::ColorScheme),
        ) {
            if let Some(scheme) = self.scheme {
                let cs = scheme.to_color_scheme();
                rt_mut(target).host.set_theme_override(match cs {
                    crate::ColorScheme::System => None,
                    other => Some(other),
                });
                set_scheme(target, cs);
                match cs {
                    crate::ColorScheme::Dark => rt_mut(target).set_system_dark(true),
                    crate::ColorScheme::Light => rt_mut(target).set_system_dark(false),
                    crate::ColorScheme::System => {}
                }
            }
            self.prefer.apply_to(rt_mut(target));
            if let Some(ts) = self.text_scale {
                let _changed = rt_mut(target).set_system_text_scale(ts);
            }
        }
    }

    impl ReplyHandle {
        #[doc(hidden)] pub fn window_resize_immediate_json(
            frame: u64,
            window: &str,
            width: f32,
            height: f32,
        ) -> rune_json::Value {
            json!({ "frame": frame, "window": window, "width": width, "height": height, "presented": false })
        }

        #[doc(hidden)] pub fn send_window_resize_immediate(self, frame: u64, window: &str, width: f32, height: f32) {
            self.send_ok(Self::window_resize_immediate_json(frame, window, width, height));
        }

        #[doc(hidden)] pub fn send_window_appearance_immediate(self, frame: u64, window: &str, dark: bool) {
            self.send_ok(json!({ "frame": frame, "window": window, "dark": dark, "presented": false }));
        }

        #[doc(hidden)] pub fn confirm_quit(self, confirm: bool) -> bool {
            if !confirm {
                self.send_err(
                    ERR_GUARD_REQUIRED,
                    "quit requires {\"confirm\": true} to terminate the application",
                    None,
                );
                return false;
            }
            self.send_ok(json!({ "quitting": true }));
            true
        }

        #[doc(hidden)] pub fn check_record_slot(self, already_active: bool, active_count: usize, key: &str) -> Option<Self> {
            if already_active {
                self.send_err(
                    ERR_RECORDING,
                    format!("recording is already active for window {key:?}"),
                    Some(json!({ "window": key })),
                );
                return None;
            }
            if active_count >= MAX_ACTIVE_RECORDINGS {
                self.send_err(
                    ERR_RECORDING,
                    format!("maximum of {MAX_ACTIVE_RECORDINGS} concurrent recordings reached"),
                    Some(json!({ "window": key })),
                );
                return None;
            }
            Some(self)
        }
    }

    impl LiveRecorder {
        #[doc(hidden)] pub fn enqueue_srgb_capture(
            &mut self,
            rt: &mut RuntimeCore,
            capture_in_flight: &Arc<AtomicBool>,
        ) -> bool {
            if capture_in_flight.swap(true, Ordering::AcqRel) {
                self.repeat_last_frame();
                return false;
            }
            let Some(sink) = self.frame_sender() else {
                capture_in_flight.store(false, Ordering::Release);
                return false;
            };
            let in_flight = Arc::clone(capture_in_flight);
            rt.host.frame_captures.enqueue_raw(
                None,
                CaptureKind::Srgb8,
                Box::new(move |_states, result, _tx| {
                    in_flight.store(false, Ordering::Release);
                    if let Ok(CapturedData::Srgb8(pixels)) = result {
                        sink.push(pixels);
                    }
                }),
            );
            true
        }

        #[doc(hidden)] pub fn stop_by_key<T>(
            recordings: &mut Vec<T>,
            target_key: Option<String>,
            rec_of: impl Fn(&T) -> &Self,
            into_rec: impl FnOnce(T) -> Self,
            reply: ReplyHandle,
        ) {
            let Some(target_key) = target_key else {
                reply.send_err(ERR_RECORDING, "no active recording found", None);
                return;
            };
            let Some(pos) = recordings.iter().position(|r| rec_of(r).window == target_key) else {
                reply.send_err(
                    ERR_RECORDING,
                    format!("no active recording for window {target_key:?}"),
                    Some(json!({ "window": target_key })),
                );
                return;
            };
            into_rec(recordings.remove(pos)).stop_async(reply);
        }
    }
}
