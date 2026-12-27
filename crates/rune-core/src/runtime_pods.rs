//! Pure runtime PODs, constants, and validators shared between `rune-core` and `rune`.
//!
//! Kept in one `#[doc(hidden)]` module with zero GPU, windowing, or optional-feature dependencies
//! so `crates/rune` can re-export these items verbatim while keeping the `rune-core` module root
//! compact.

#![forbid(unsafe_code)]

/// System wall-clock and time-zone change classification.
pub mod clock {
    /// Kind of system wall-clock or time-zone change delivered to `App::on_clock_change`,
    /// `WindowSpec::on_clock_change`, `OverlaySpec::on_clock_change`, and
    /// `Runtime::set_on_clock_change`.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    #[non_exhaustive]
    pub enum ClockChangeKind {
        /// The system time zone or daylight-saving rules changed (macOS/iOS
        /// `NSSystemTimeZoneDidChangeNotification`, Windows `WM_TIMECHANGE` / `WM_SETTINGCHANGE`
        /// time-zone change, Linux `/etc/localtime` or `TZ` change, Android
        /// `ACTION_TIMEZONE_CHANGED`, or web `Date.getTimezoneOffset()` change on resume).
        TimeZoneChanged,
        /// A significant calendar or sleep/wake discontinuity occurred (macOS
        /// `NSWorkspaceDidWakeNotification`, iOS `UIApplicationSignificantTimeChangeNotification`,
        /// Windows `PBT_APMRESUMEAUTOMATIC`, Android `ACTION_DATE_CHANGED`, or web
        /// `visibilitychange` waking from background tab suspension with coarse wall-clock drift).
        SignificantTimeChange,
        /// The system wall clock was adjusted manually or stepped by NTP (macOS/iOS
        /// `NSSystemClockDidChangeNotification`, Windows `WM_TIMECHANGE`, Linux `timerfd`
        /// `CLOCK_REALTIME` `TFD_TIMER_CANCEL_ON_SET`, Android `ACTION_TIME_CHANGED`, or web
        /// backward/stepped wall-clock drift detection).
        SystemClockAdjusted,
    }
}

/// Frame-step clamping constants and split helper for animation time advancement.
pub mod frame_clock {
    /// The most a frame steps motion it starts. Its first frame shows one 120 Hz frame of
    /// movement, instead of repeating its start pose or jumping ahead by a late frame's gap or the
    /// time spent idle.
    pub const RESUME_STEP: f64 = 1.0 / 120.0;

    /// The longest gap, in seconds, charged to running motion. A hitch someone sees lasts a few
    /// frames; 250 ms is 30 frames at 120 Hz, past any hitch worth keeping time through and still
    /// shorter than a typical spring takes to settle. A longer gap means the host was suspended
    /// (App Nap, a debugger, sleep, a stalled main thread), hidden or occluded, so running motion
    /// moves at most this far rather than teleporting to its end.
    pub const MAX_GAP: f64 = 0.25;

    /// Split animation-time delta for one presented frame.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Step {
        /// Charged only to motion already running, before this frame's commits.
        pub catch_up: f64,
        /// This frame's step for all motion, including what its commits start.
        pub dt: f64,
    }

    impl Step {
        /// Combined seconds stepped by this frame (`catch_up + dt`).
        pub fn total(self) -> f64 {
            self.catch_up + self.dt
        }
    }

    /// The step for a frame `gap` seconds after the last. `running`: motion was still running
    /// after the previous frame. Running motion gets the whole gap, at most [`MAX_GAP`]; what
    /// starts on the frame gets at most [`RESUME_STEP`] of it. With nothing running the frame
    /// steps `gap` clamped to `0.0..=RESUME_STEP`, so motion it starts never jumps over a long
    /// idle and high-rate (>120 Hz) rest frames never advance animation time faster than wall
    /// clock.
    pub fn split(gap: f64, running: bool) -> Step {
        let total = gap.clamp(0.0, MAX_GAP);
        let dt = total.min(RESUME_STEP);
        Step {
            catch_up: if running { total - dt } else { 0.0 },
            dt,
        }
    }
}

/// Caret blink duration POD and sanitization bounds.
pub mod caret_blink {
    /// Default symmetric on/off blink duration in milliseconds where the platform exposes no rate.
    pub const DEFAULT_BLINK_MS: f64 = 500.0;
    /// Minimum allowed on/off phase in milliseconds to prevent spin from malformed OS settings.
    pub const MIN_BLINK_MS: f64 = 50.0;
    /// Maximum allowed on/off phase in milliseconds.
    pub const MAX_BLINK_MS: f64 = 60_000.0;
    /// Default seconds of caret inactivity before blinking/pulsing rests solid when neither the
    /// app nor the desktop sets a timeout (10 s on Linux to match GNOME/GTK, 60 s elsewhere).
    pub const DEFAULT_IDLE_TIMEOUT_SECS: f64 = if cfg!(target_os = "linux") { 10.0 } else { 60.0 };

    const TIMEOUT_UNSET: u64 = u64::MAX;
    static APP_IDLE_TIMEOUT_BITS: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(TIMEOUT_UNSET);
    static SYSTEM_IDLE_TIMEOUT_BITS: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(TIMEOUT_UNSET);

    /// Converts a [`std::time::Duration`] caret blink timeout into seconds, mapping
    /// [`std::time::Duration::MAX`] to [`f64::INFINITY`] (never rest).
    #[inline]
    pub fn duration_to_timeout_secs(timeout: std::time::Duration) -> f64 {
        if timeout == std::time::Duration::MAX {
            f64::INFINITY
        } else {
            timeout.as_secs_f64()
        }
    }

    /// Sets how long an idle focused text caret blinks (or pulses) before resting solid, for the
    /// whole process. Overrides the desktop setting (such as GNOME's `cursor-blink-timeout`) on
    /// every platform, including when `leave_preferences_to_app` is active.
    ///
    /// Pass [`Duration::ZERO`](std::time::Duration::ZERO) to rest immediately with no blink wakes
    /// (steady caret), or [`Duration::MAX`](std::time::Duration::MAX) to keep blinking without
    /// resting. When unset, the timeout defaults to 10 s on Linux and 60 s on other platforms.
    pub fn set_caret_blink_timeout(timeout: std::time::Duration) {
        let secs = duration_to_timeout_secs(timeout);
        APP_IDLE_TIMEOUT_BITS.store(secs.to_bits(), std::sync::atomic::Ordering::Relaxed);
    }

    /// Records the desktop-reported caret blink idle timeout in seconds (or clears it on `None`).
    #[doc(hidden)]
    pub fn set_system_idle_timeout_secs(secs: Option<f64>) {
        let bits = secs.filter(|s| *s >= 0.0).map_or(TIMEOUT_UNSET, f64::to_bits);
        SYSTEM_IDLE_TIMEOUT_BITS.store(bits, std::sync::atomic::Ordering::Relaxed);
    }

    /// Effective caret blink idle timeout in seconds: app override, then desktop setting, then
    /// [`DEFAULT_IDLE_TIMEOUT_SECS`].
    #[inline]
    pub fn idle_timeout_secs() -> f64 {
        use std::sync::atomic::Ordering::Relaxed;
        let app = APP_IDLE_TIMEOUT_BITS.load(Relaxed);
        if app != TIMEOUT_UNSET {
            return f64::from_bits(app);
        }
        let sys = SYSTEM_IDLE_TIMEOUT_BITS.load(Relaxed);
        if sys != TIMEOUT_UNSET {
            return f64::from_bits(sys);
        }
        DEFAULT_IDLE_TIMEOUT_SECS
    }

    /// System caret blink durations in seconds: visible (`on`) followed by hidden (`off`).
    /// `None` where `Option<CaretBlinkTiming>` is stored means the user disabled blinking (steady
    /// caret).
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct CaretBlinkTiming {
        pub on: f64,
        pub off: f64,
    }

    impl CaretBlinkTiming {
        /// Fallback timing (0.5 s on, 0.5 s off) for web, headless, and platforms without a system
        /// rate.
        pub const DEFAULT: Self = Self {
            on: DEFAULT_BLINK_MS / 1000.0,
            off: DEFAULT_BLINK_MS / 1000.0,
        };

        /// Builds a timing from millisecond on/off periods, returning `None` when either side is
        /// non-positive or non-finite (steady caret), and clamping positive values to
        /// `MIN_BLINK_MS..=MAX_BLINK_MS`.
        #[inline]
        pub fn from_millis(on_ms: f64, off_ms: f64) -> Option<Self> {
            if !on_ms.is_finite() || !off_ms.is_finite() || on_ms <= 0.0 || off_ms <= 0.0 {
                return None;
            }
            Some(Self {
                on: on_ms.clamp(MIN_BLINK_MS, MAX_BLINK_MS) / 1000.0,
                off: off_ms.clamp(MIN_BLINK_MS, MAX_BLINK_MS) / 1000.0,
            })
        }

        /// Builds a timing from second on/off periods, returning `None` when either side is
        /// non-positive or non-finite, and clamping positive values to the safe millisecond range.
        #[inline]
        pub fn from_secs(on: f64, off: f64) -> Option<Self> {
            Self::from_millis(on * 1000.0, off * 1000.0)
        }

        /// Returns the `(on, off)` durations in seconds.
        #[inline]
        pub const fn as_secs_pair(self) -> (f64, f64) {
            (self.on, self.off)
        }
    }
}

/// System text-size scale bounds and sanitizer.
pub mod text_scale {
    /// Default text-size scale factor when no OS preference or preset is active.
    pub const DEFAULT: f32 = 1.0;
    /// Lower bound for a sanitized text-size scale factor (covers Chrome's minimum font size and
    /// iOS XS).
    pub const MIN: f32 = 0.25;
    /// Upper bound for a sanitized text-size scale factor (covers iOS Accessibility XXXL
    /// 53/17 ≈ 3.12 and Chrome's 72 px maximum 4.5).
    pub const MAX: f32 = 5.0;

    /// Sanitizes a positive finite scale factor into `MIN..=MAX`, rejecting zero, negative, NaN or
    /// infinite values.
    #[inline]
    pub fn sanitize(scale: f32) -> Option<f32> {
        (scale.is_finite() && scale > 0.0).then(|| scale.clamp(MIN, MAX))
    }
}

/// Application default constants.
pub mod app {
    /// Default HTML attribute name emitted for `El::test_id`.
    pub const DEFAULT_TEST_ID_ATTRIBUTE: &str = "data-testid";
}

/// Frame-pacing constants for surfaces without a display link.
pub mod pacing {
    use std::time::Duration;

    /// Motion's frame interval when no display link paces a surface.
    pub const TIMER_FRAME: Duration = Duration::from_micros(16_667);
}

/// Window idle-rest timeout constants.
pub mod rest {
    use std::time::Duration;

    /// How long a window or overlay draws nothing before it gives back what its screen doesn't use.
    pub const REST_AFTER: Duration = Duration::from_secs(2);
}

/// Frame profiling phase identifiers, phase count, and raw thread-CPU clock mark.
pub mod frame_profile {
    #[cfg(windows)]
    use std::sync::OnceLock;

    /// Frame phases timed by opt-in profiling, commit budgets, interaction timing, and stage
    /// hooks. Variant order matches the indices of `[T; PHASES]`.
    #[derive(Clone, Copy)]
    pub enum Phase {
        View,
        Commit,
        Layout,
        Text,
        Paint,
        Apply,
    }

    /// Phases timed, each with a wall and a CPU column.
    pub const PHASES: usize = 6;

    /// A reading of this thread's CPU clock in its raw units (`thread_cpu_mark`), taken now and
    /// converted later (`thread_cpu_since`): a mark taken before Windows knows the cycles' rate
    /// still measures from that moment once it does.
    #[derive(Clone, Copy, Debug)]
    pub struct ThreadCpuMark(u64);

    #[cfg(windows)]
    static RAW_CPU_NS: OnceLock<fn(u64) -> Option<f64>> = OnceLock::new();

    /// Registers the host raw-cycle-to-nanosecond converter used by `ThreadCpuMark::delta_ns` on
    /// Windows.
    ///
    /// Kept behind a one-time hook while `crates/rune/src/frame/live_log.rs` calls
    /// `ThreadCpuMark::delta_ns` directly; switching that single call to
    /// `raw_cpu_ns(a.raw_delta(b))` allows removing this hook and `delta_ns`.
    #[cfg(windows)]
    #[doc(hidden)]
    #[inline]
    pub fn register_raw_cpu_ns(convert: fn(u64) -> Option<f64>) {
        RAW_CPU_NS.get_or_init(|| convert);
    }

    impl ThreadCpuMark {
        /// Wraps a raw host thread-CPU reading (cycles on Windows, ns elsewhere).
        #[doc(hidden)]
        #[inline]
        pub const fn from_raw(raw: u64) -> Self {
            Self(raw)
        }

        /// Returns the raw host thread-CPU reading (cycles on Windows, ns elsewhere).
        #[doc(hidden)]
        #[inline]
        pub const fn raw(self) -> u64 {
            self.0
        }

        /// Raw thread-CPU units elapsed from `self` to `later` (cycles on Windows, ns elsewhere).
        #[doc(hidden)]
        #[inline]
        pub const fn raw_delta(self, later: Self) -> u64 {
            later.0.saturating_sub(self.0)
        }

        /// Nanoseconds of thread CPU from `self` to `later`, or `None` until Windows knows the
        /// cycles' rate or where there is no CPU clock.
        #[doc(hidden)]
        #[inline]
        pub fn delta_ns(self, later: Self) -> Option<f64> {
            #[cfg(windows)]
            {
                RAW_CPU_NS
                    .get()
                    .and_then(|convert| convert(self.raw_delta(later)))
            }
            #[cfg(unix)]
            {
                Some(self.raw_delta(later) as f64)
            }
            #[cfg(not(any(unix, windows)))]
            {
                let _ = (self, later);
                None
            }
        }
    }
}
