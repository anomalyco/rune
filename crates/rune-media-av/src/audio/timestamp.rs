//! Shared monotonic-clock timestamp anchoring and latency-compensation helpers for aligning
//! [`AudioInputStream`](super::AudioInputStream) capture with
//! [`AudioOutput`](super::AudioOutput) presentation on [`rune_core::time::Instant`].
//!
//! All conversion and sampling helpers are lock-free and perform zero heap allocations so they
//! are safe to call from audio capture callbacks and output worker threads.

#![allow(unsafe_code)]

use rune_core::time::Instant;
use std::time::Duration;

/// `kAudioTimeStampSampleTimeValid` (`CoreAudioBaseTypes.h`).
#[cfg(any(target_os = "macos", target_os = "ios", test))]
pub(crate) const K_AUDIO_TIME_STAMP_SAMPLE_TIME_VALID: u32 = 1 << 0;
/// `kAudioTimeStampHostTimeValid` (`CoreAudioBaseTypes.h`).
#[cfg(any(target_os = "macos", target_os = "ios", test))]
pub(crate) const K_AUDIO_TIME_STAMP_HOST_TIME_VALID: u32 = 1 << 1;

/// `AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY` (`AudioClient.h`).
#[cfg(any(all(target_os = "windows", feature = "windows-media"), test))]
pub(crate) const AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY: u32 = 0x1;
/// `AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR` (`AudioClient.h`).
#[cfg(any(all(target_os = "windows", feature = "windows-media"), test))]
pub(crate) const AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR: u32 = 0x4;

/// Internal per-chunk timing metadata produced by an audio capture backend or synthetic feeder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CaptureTiming {
    pub(crate) capture_time: Option<Instant>,
    pub(crate) hardware_latency: Option<Duration>,
    pub(crate) discontinuity: bool,
}

/// Internal per-quantum presentation timing returned by
/// [`SinkDevice::next_presentation_timing`](super::SinkDevice::next_presentation_timing).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct OutputTiming {
    pub(crate) presentation_time: Option<Instant>,
    pub(crate) hardware_latency: Option<Duration>,
}

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    all(target_os = "windows", feature = "windows-media"),
    test
))]
fn nanos_to_duration(nanos: u128) -> Option<Duration> {
    let secs = u64::try_from(nanos / 1_000_000_000).ok()?;
    let subsec = (nanos % 1_000_000_000) as u32;
    Some(Duration::new(secs, subsec))
}

/// Maps a monotonic tick timestamp (`target_ticks`) onto `Instant` using a concurrent
/// `(now_ticks, now)` anchor and rational `(numer, denom)` nanoseconds-per-tick timebase.
///
/// Returns `None` when `target_ticks == 0`, the timebase is zero, or the converted instant lies
/// outside `Instant`'s representable range.
#[cfg(any(target_os = "macos", target_os = "ios", test))]
pub(crate) fn anchor_ticks_to_instant(
    target_ticks: u64,
    now_ticks: u64,
    now: Instant,
    timebase: (u32, u32),
) -> Option<Instant> {
    let (numer, denom) = timebase;
    if target_ticks == 0 || numer == 0 || denom == 0 {
        return None;
    }
    let scale = |delta: u64| -> Option<Duration> {
        let nanos = u128::from(delta).checked_mul(u128::from(numer))? / u128::from(denom);
        nanos_to_duration(nanos)
    };
    if target_ticks >= now_ticks {
        now.checked_add(scale(target_ticks - now_ticks)?)
    } else {
        now.checked_sub(scale(now_ticks - target_ticks)?)
    }
}

/// Converts CoreAudio device + stream latency frame counts at `nominal_sample_rate` Hz into an
/// `Option<Duration>`, returning `None` when the rate is unknown or no non-zero latency was
/// reported.
#[cfg(any(target_os = "macos", target_os = "ios", test))]
pub(crate) fn coreaudio_hardware_latency(
    device_latency_frames: u32,
    stream_latency_frames: u32,
    nominal_sample_rate: u32,
) -> Option<Duration> {
    if nominal_sample_rate == 0 {
        return None;
    }
    let total = u64::from(device_latency_frames).saturating_add(u64::from(stream_latency_frames));
    if total == 0 {
        return None;
    }
    Some(super::machine::frames_to_duration(total, nominal_sample_rate))
}

/// Converts a CoreAudio input `AudioTimeStamp` into a hardware-compensated capture `Instant`.
///
/// Subtracts `hardware_latency` when present so the returned instant reflects when the first frame
/// reached the device input; falls back to the raw buffer host time when `hardware_latency` is
/// `None`. Returns `None` when `kAudioTimeStampHostTimeValid` is unset or `host_time == 0`.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn coreaudio_capture_time(
    flags: u32,
    host_time: u64,
    now_ticks: u64,
    now: Instant,
    timebase: (u32, u32),
    hardware_latency: Option<Duration>,
) -> Option<Instant> {
    if (flags & K_AUDIO_TIME_STAMP_HOST_TIME_VALID) == 0 {
        return None;
    }
    let buffer_time = anchor_ticks_to_instant(host_time, now_ticks, now, timebase)?;
    match hardware_latency {
        Some(lat) => buffer_time.checked_sub(lat),
        None => Some(buffer_time),
    }
}

/// Tracks CoreAudio input `mSampleTime` continuity across consecutive callbacks.
///
/// Returns `(discontinuity, next_expected_sample_time)`. Pass `f64::NAN` for `expected` before the
/// first valid callback.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn coreaudio_sample_time_discontinuity(
    flags: u32,
    sample_time: f64,
    frames: usize,
    expected: f64,
) -> (bool, f64) {
    if (flags & K_AUDIO_TIME_STAMP_SAMPLE_TIME_VALID) == 0
        || !sample_time.is_finite()
        || sample_time < 0.0
    {
        let next = if expected.is_finite() { expected + frames as f64 } else { f64::NAN };
        return (false, next);
    }
    let gap = expected.is_finite() && (sample_time - expected).abs() >= 1.0;
    (gap, sample_time + frames as f64)
}

/// Projects a CoreAudio `AudioQueueGetCurrentTime` reading to the hardware-compensated
/// presentation `Instant` of the next frame at `written_frames`.
///
/// Returns `None` when either `kAudioTimeStampSampleTimeValid` or `kAudioTimeStampHostTimeValid`
/// is unset, `sample_rate == 0`, `host_time == 0`, or `sample_time` is negative/non-finite.
#[cfg(any(target_os = "macos", target_os = "ios", test))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn coreaudio_presentation_time(
    flags: u32,
    sample_time: f64,
    host_time: u64,
    written_frames: u64,
    sample_rate: u32,
    now_ticks: u64,
    now: Instant,
    timebase: (u32, u32),
    hardware_latency: Option<Duration>,
) -> Option<Instant> {
    let required = K_AUDIO_TIME_STAMP_SAMPLE_TIME_VALID | K_AUDIO_TIME_STAMP_HOST_TIME_VALID;
    if (flags & required) != required
        || sample_rate == 0
        || !sample_time.is_finite()
        || sample_time < 0.0
    {
        return None;
    }
    let anchor = anchor_ticks_to_instant(host_time, now_ticks, now, timebase)?;
    let ahead_frames = (written_frames as f64 - sample_time).max(0.0);
    let ahead = Duration::try_from_secs_f64(ahead_frames / f64::from(sample_rate)).ok()?;
    let base = anchor.checked_add(ahead)?;
    match hardware_latency {
        Some(lat) => base.checked_add(lat),
        None => Some(base),
    }
}

/// Maps a WASAPI `pu64QPCPosition` (already scaled to 100-nanosecond units by Windows) onto
/// `Instant` using a concurrent `(now_qpc, qpc_freq, now)` anchor.
///
/// Returns `None` when `qpc_100ns == 0`, `now_qpc < 0`, `qpc_freq <= 0`, or the result falls
/// outside `Instant`'s representable range.
#[cfg(any(all(target_os = "windows", feature = "windows-media"), test))]
pub(crate) fn anchor_qpc_100ns_to_instant(
    qpc_100ns: u64,
    now_qpc: i64,
    qpc_freq: i64,
    now: Instant,
) -> Option<Instant> {
    if qpc_100ns == 0 || now_qpc < 0 || qpc_freq <= 0 {
        return None;
    }
    let now_100ns = (u128::from(now_qpc as u64) * 10_000_000) / u128::from(qpc_freq as u64);
    let target_100ns = u128::from(qpc_100ns);
    if target_100ns >= now_100ns {
        let delta = nanos_to_duration((target_100ns - now_100ns).checked_mul(100)?)?;
        now.checked_add(delta)
    } else {
        let delta = nanos_to_duration((now_100ns - target_100ns).checked_mul(100)?)?;
        now.checked_sub(delta)
    }
}

/// Converts a WASAPI `IAudioCaptureClient::GetBuffer` flag mask and `pu64QPCPosition` into
/// [`CaptureTiming`].
///
/// WASAPI stamps `pu64QPCPosition` when the audio endpoint device recorded the first frame and
/// does not expose a separate ADC latency beyond the endpoint, so `hardware_latency` is `None`.
#[cfg(any(all(target_os = "windows", feature = "windows-media"), test))]
pub(crate) fn wasapi_capture_timing(
    flags: u32,
    qpc_100ns: u64,
    anchor: Option<(i64, i64, Instant)>,
) -> CaptureTiming {
    let discontinuity = (flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY) != 0;
    let capture_time = if (flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR) != 0 {
        None
    } else {
        anchor.and_then(|(now_qpc, qpc_freq, now)| {
            anchor_qpc_100ns_to_instant(qpc_100ns, now_qpc, qpc_freq, now)
        })
    };
    CaptureTiming { capture_time, hardware_latency: None, discontinuity }
}

/// Projects a WASAPI `IAudioClock::GetPosition` reading to the presentation `Instant` of the next
/// frame at `written_frames`.
///
/// Uses 128-bit integer nanoseconds so long-running streams do not lose precision.
#[cfg(any(all(target_os = "windows", feature = "windows-media"), test))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn wasapi_presentation_time(
    written_frames: u64,
    sample_rate: u32,
    clock_pos: u64,
    clock_freq: u64,
    qpc_100ns: u64,
    now_qpc: i64,
    qpc_freq: i64,
    now: Instant,
) -> Option<Instant> {
    if sample_rate == 0 || clock_freq == 0 {
        return None;
    }
    let anchor = anchor_qpc_100ns_to_instant(qpc_100ns, now_qpc, qpc_freq, now)?;
    let written_ns = (u128::from(written_frames) * 1_000_000_000) / u128::from(sample_rate);
    let played_ns = (u128::from(clock_pos) * 1_000_000_000) / u128::from(clock_freq);
    let ahead = nanos_to_duration(written_ns.saturating_sub(played_ns))?;
    anchor.checked_add(ahead)
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod apple_clock {
    use super::{OutputTiming, coreaudio_presentation_time};
    use crate::audio::coreaudio::{AudioQueueGetCurrentTime, AudioTimeStamp};
    use rune_core::time::Instant;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    #[repr(C)]
    struct MachTimebaseInfo {
        numer: u32,
        denom: u32,
    }

    unsafe extern "C" {
        fn mach_timebase_info(info: *mut MachTimebaseInfo) -> i32;
        fn mach_absolute_time() -> u64;
    }

    static CACHED_TIMEBASE: AtomicU64 = AtomicU64::new(0);

    /// Returns the cached `(numer, denom)` ratio from `mach_timebase_info` (lock-free).
    pub(crate) fn mach_timebase() -> Option<(u32, u32)> {
        let packed = CACHED_TIMEBASE.load(Ordering::Relaxed);
        if packed != 0 {
            return Some(((packed >> 32) as u32, packed as u32));
        }
        let mut info = MachTimebaseInfo { numer: 0, denom: 0 };
        // SAFETY: `info` is a live, writable `mach_timebase_info_data_t`.
        if unsafe { mach_timebase_info(&mut info) } != 0 || info.numer == 0 || info.denom == 0 {
            return None;
        }
        let value = (u64::from(info.numer) << 32) | u64::from(info.denom);
        CACHED_TIMEBASE.store(value, Ordering::Relaxed);
        Some((info.numer, info.denom))
    }

    /// Brackets `rune_core::time::now()` with two `mach_absolute_time()` reads to produce a
    /// low-jitter, lock-free `(now_ticks, now)` anchor.
    pub(crate) fn sample_mach_anchor() -> (u64, Instant) {
        // SAFETY: `mach_absolute_time` is an infallible, thread-safe monotonic clock read.
        let t0 = unsafe { mach_absolute_time() };
        let now = rune_core::time::now();
        // SAFETY: `mach_absolute_time` is an infallible, thread-safe monotonic clock read.
        let t1 = unsafe { mach_absolute_time() };
        (t0.saturating_add(t1.saturating_sub(t0) / 2), now)
    }

    /// Queries `AudioQueueGetCurrentTime` on a started output `AudioQueueRef` and computes the
    /// presentation timing of the next frame at `written_frames`.
    ///
    /// # Safety
    ///
    /// `queue` must be a live, non-null `AudioQueueRef`.
    pub(crate) unsafe fn query_queue_presentation_timing(
        queue: *mut c_void,
        written_frames: u64,
        sample_rate: u32,
        timebase: Option<(u32, u32)>,
        hardware_latency: Option<Duration>,
    ) -> OutputTiming {
        let Some(timebase) = timebase else {
            return OutputTiming { presentation_time: None, hardware_latency };
        };
        let mut ts = AudioTimeStamp::default();
        // SAFETY: Caller guarantees `queue` is a live `AudioQueueRef`; `ts` is a valid writable
        // `AudioTimeStamp` and optional timeline pointers are null.
        let status = unsafe {
            AudioQueueGetCurrentTime(queue, std::ptr::null_mut(), &mut ts, std::ptr::null_mut())
        };
        let presentation_time = if status == 0 {
            let (now_ticks, now) = sample_mach_anchor();
            coreaudio_presentation_time(
                ts.flags,
                ts.sample_time,
                ts.host_time,
                written_frames,
                sample_rate,
                now_ticks,
                now,
                timebase,
                hardware_latency,
            )
        } else {
            None
        };
        OutputTiming { presentation_time, hardware_latency }
    }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(crate) use apple_clock::*;

#[cfg(all(target_os = "windows", feature = "windows-media"))]
mod windows_clock {
    use rune_core::time::Instant;
    use rune_win32::Win32::System::Performance::{
        QueryPerformanceCounter, QueryPerformanceFrequency,
    };
    use std::sync::atomic::{AtomicU64, Ordering};

    static CACHED_QPC_FREQ: AtomicU64 = AtomicU64::new(0);

    fn qpc_frequency() -> Option<i64> {
        let cached = CACHED_QPC_FREQ.load(Ordering::Relaxed);
        if cached != 0 {
            return i64::try_from(cached).ok();
        }
        let mut freq = 0i64;
        // SAFETY: Plain out-parameter for `QueryPerformanceFrequency` (fixed at boot).
        if unsafe { QueryPerformanceFrequency(&mut freq) } == 0 || freq <= 0 {
            return None;
        }
        CACHED_QPC_FREQ.store(freq as u64, Ordering::Relaxed);
        Some(freq)
    }

    /// Brackets `rune_core::time::now()` with two `QueryPerformanceCounter` reads to produce a
    /// low-jitter, lock-free `(now_qpc, qpc_freq, now)` anchor.
    pub(crate) fn sample_qpc_anchor() -> Option<(i64, i64, Instant)> {
        let freq = qpc_frequency()?;
        let (mut t0, mut t1) = (0i64, 0i64);
        // SAFETY: Plain out-parameters for `QueryPerformanceCounter`.
        if unsafe { QueryPerformanceCounter(&mut t0) } == 0 {
            return None;
        }
        let now = rune_core::time::now();
        // SAFETY: Plain out-parameters for `QueryPerformanceCounter`.
        if unsafe { QueryPerformanceCounter(&mut t1) } == 0 || t0 < 0 || t1 < t0 {
            return None;
        }
        let mid = t0 + (t1 - t0) / 2;
        Some((mid, freq, now))
    }
}

#[cfg(all(target_os = "windows", feature = "windows-media"))]
pub(crate) use windows_clock::*;

#[cfg(test)]
#[path = "timestamp_tests.rs"]
mod tests;
