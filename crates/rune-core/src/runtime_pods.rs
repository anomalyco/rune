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

    /// Process-wide caret blink rate policy passed to [`set_caret_blink_rate`].
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub enum CaretBlinkRate {
        /// Follow the OS or host-page caret blink rate (500 ms on / 500 ms off on web and other
        /// platforms that expose no system setting).
        #[default]
        System,
        /// Disable caret blinking and smooth pulsing (steady solid caret).
        Off,
        /// Explicit visible (`on`) and hidden (`off`) phase durations.
        ///
        /// Passing [`Duration::ZERO`](std::time::Duration::ZERO) for either phase disables
        /// blinking (steady caret). Positive phases are clamped to `50 ms..=60 s`.
        Period {
            /// Visible phase duration.
            on: std::time::Duration,
            /// Hidden phase duration.
            off: std::time::Duration,
        },
    }

    impl CaretBlinkRate {
        /// Symmetric blink rate with equal visible and hidden `phase` durations.
        #[inline]
        pub const fn symmetric(phase: std::time::Duration) -> Self {
            Self::Period { on: phase, off: phase }
        }

        /// Converts this policy into an override over the platform rate: `None` follows the
        /// platform, `Some(None)` disables blinking, and `Some(Some(timing))` uses the clamped
        /// `(on, off)` durations.
        #[doc(hidden)]
        #[inline]
        pub fn override_timing(self) -> Option<Option<CaretBlinkTiming>> {
            match self {
                Self::System => None,
                Self::Off => Some(None),
                Self::Period { on, off } => {
                    Some(CaretBlinkTiming::from_secs(on.as_secs_f64(), off.as_secs_f64()))
                }
            }
        }
    }

    const RATE_SYSTEM: u64 = 0;
    const RATE_OFF: u64 = 1;
    const MIN_BLINK_US: u32 = 50_000;
    const MAX_BLINK_US: u32 = 60_000_000;
    static APP_BLINK_RATE_BITS: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(RATE_SYSTEM);
    static APP_BLINK_RATE_GEN: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);

    /// Packs a caret blink override into a single `u64` for tear-free atomic storage.
    #[doc(hidden)]
    #[inline]
    pub fn encode_rate_override(timing: Option<Option<CaretBlinkTiming>>) -> u64 {
        match timing {
            None => RATE_SYSTEM,
            Some(None) => RATE_OFF,
            Some(Some(t)) => {
                let lo = f64::from(MIN_BLINK_US);
                let hi = f64::from(MAX_BLINK_US);
                let on = (t.on * 1_000_000.0).round().clamp(lo, hi) as u32;
                let off = (t.off * 1_000_000.0).round().clamp(lo, hi) as u32;
                u64::from(on) | (u64::from(off) << 32)
            }
        }
    }

    /// Unpacks a value produced by [`encode_rate_override`].
    #[doc(hidden)]
    #[inline]
    pub fn decode_rate_override(bits: u64) -> Option<Option<CaretBlinkTiming>> {
        match bits {
            RATE_SYSTEM => None,
            RATE_OFF => Some(None),
            _ => {
                let on = (bits as u32).clamp(MIN_BLINK_US, MAX_BLINK_US);
                let off = ((bits >> 32) as u32).clamp(MIN_BLINK_US, MAX_BLINK_US);
                Some(Some(CaretBlinkTiming {
                    on: f64::from(on) / 1_000_000.0,
                    off: f64::from(off) / 1_000_000.0,
                }))
            }
        }
    }

    /// Sets the focused text caret blink rate for the whole process.
    ///
    /// Overrides the OS setting (and, on web, the host page's `globalThis.rune.setCaretBlink` /
    /// `globalThis.RUNE_CARET_BLINK` value and the 500 ms fallback) on every platform, including
    /// when `leave_preferences_to_app` is active. Pass [`CaretBlinkRate::System`] to return to the
    /// platform or host-page rate, or [`CaretBlinkRate::Off`] for a steady solid caret.
    ///
    /// Browsers expose no API to read the OS cursor blink rate (such as Windows'
    /// `GetCaretBlinkTime`), so web apps that want a user-configured blink rate can call this
    /// setter or supply it from the host page. `El::caret_blink(false)` still keeps carets steady,
    /// and reduced motion (`prefers-reduced-motion: reduce` / `Cx::reduced_motion`) keeps smooth
    /// `CaretStyle::pulse` carets steady while leaving discrete on/off blinking to this setting.
    pub fn set_caret_blink_rate(rate: CaretBlinkRate) {
        use std::sync::atomic::Ordering;
        let next = encode_rate_override(rate.override_timing());
        if APP_BLINK_RATE_BITS.swap(next, Ordering::AcqRel) != next {
            APP_BLINK_RATE_GEN.fetch_add(1, Ordering::Release);
        }
    }

    /// Active process-wide caret blink override set via [`set_caret_blink_rate`], or `None` when
    /// following the platform/host-page setting.
    #[doc(hidden)]
    #[inline]
    pub fn app_caret_blink_override() -> Option<Option<CaretBlinkTiming>> {
        decode_rate_override(APP_BLINK_RATE_BITS.load(std::sync::atomic::Ordering::Acquire))
    }

    /// Monotonic counter incremented whenever [`set_caret_blink_rate`] changes the active value.
    #[doc(hidden)]
    #[inline]
    pub fn app_caret_blink_gen() -> u64 {
        APP_BLINK_RATE_GEN.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Resolves the effective caret blink timing by applying any process-wide
    /// [`set_caret_blink_rate`] override ahead of `system`.
    #[doc(hidden)]
    #[inline]
    pub fn resolve_caret_blink(system: Option<CaretBlinkTiming>) -> Option<CaretBlinkTiming> {
        app_caret_blink_override().unwrap_or(system)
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

/// Shared mouse button identity used across `rune-present`, `rune-el`, and `rune`.
pub mod pointer {
    /// A mouse button. Only `Primary` reaches `on_press` and `on_drag` unless an element opts in
    /// to others with `El::pointer_buttons`. `Secondary` opens `on_secondary_press` on a click
    /// within the 4 pt click slop, and also drives `on_drag` when opted in with
    /// `El::pointer_buttons`. Non-primary, non-secondary buttons also bubble through
    /// `El::on_button`.
    #[non_exhaustive]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub enum PointerButton {
        #[default]
        Primary,
        Secondary,
        Middle,
        Back,
        Forward,
        /// Any other button, by the platform's number for it.
        Other(u16),
    }

    impl PointerButton {
        /// Its bit in `CanvasInput::buttons`; none for the primary button.
        #[doc(hidden)]
        pub fn bit(self) -> u8 {
            match self {
                Self::Primary => 0,
                Self::Middle => 1,
                Self::Back => 2,
                Self::Forward => 4,
                Self::Other(_) => 8,
                Self::Secondary => 16,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::caret_blink::*;
    use std::time::Duration;

    #[test]
    fn caret_blink_rate_encodes_clamps_and_updates_global_override() {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                set_caret_blink_rate(CaretBlinkRate::System);
            }
        }
        let _reset = Reset;

        assert_eq!(CaretBlinkRate::default(), CaretBlinkRate::System);
        assert_eq!(CaretBlinkRate::System.override_timing(), None);
        assert_eq!(CaretBlinkRate::Off.override_timing(), Some(None));
        assert_eq!(CaretBlinkRate::symmetric(Duration::ZERO).override_timing(), Some(None));
        assert_eq!(
            CaretBlinkRate::Period { on: Duration::from_millis(500), off: Duration::ZERO }
                .override_timing(),
            Some(None),
        );
        assert_eq!(
            CaretBlinkRate::symmetric(Duration::from_millis(10)).override_timing(),
            Some(Some(CaretBlinkTiming { on: 0.05, off: 0.05 })),
        );
        assert_eq!(
            CaretBlinkRate::symmetric(Duration::MAX).override_timing(),
            Some(Some(CaretBlinkTiming { on: 60.0, off: 60.0 })),
        );

        for sample in [
            None,
            Some(None),
            Some(Some(CaretBlinkTiming { on: 0.05, off: 60.0 })),
            Some(Some(CaretBlinkTiming { on: 0.53, off: 0.53 })),
            Some(Some(CaretBlinkTiming { on: 0.6, off: 0.4 })),
        ] {
            assert_eq!(decode_rate_override(encode_rate_override(sample)), sample);
        }

        let start_gen = app_caret_blink_gen();
        set_caret_blink_rate(CaretBlinkRate::Off);
        assert_eq!(app_caret_blink_override(), Some(None));
        assert_eq!(resolve_caret_blink(Some(CaretBlinkTiming::DEFAULT)), None);
        let off_gen = app_caret_blink_gen();
        assert_eq!(off_gen, start_gen + 1);

        // Setting the same effective override does not bump the generation.
        set_caret_blink_rate(CaretBlinkRate::symmetric(Duration::ZERO));
        assert_eq!(app_caret_blink_gen(), off_gen);

        set_caret_blink_rate(CaretBlinkRate::Period {
            on: Duration::from_millis(600),
            off: Duration::from_millis(400),
        });
        assert_eq!(
            resolve_caret_blink(None),
            Some(CaretBlinkTiming { on: 0.6, off: 0.4 }),
        );
        assert_eq!(app_caret_blink_gen(), off_gen + 1);

        set_caret_blink_rate(CaretBlinkRate::System);
        assert_eq!(app_caret_blink_override(), None);
        assert_eq!(
            resolve_caret_blink(Some(CaretBlinkTiming::DEFAULT)),
            Some(CaretBlinkTiming::DEFAULT),
        );
        assert_eq!(app_caret_blink_gen(), off_gen + 2);
    }
}
