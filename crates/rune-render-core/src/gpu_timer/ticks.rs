//! Hardware GPU timestamp tick conversion, strict benchmark validation, and quantile summaries.

use std::fmt;

/// Converts a resolved `[begin, end]` hardware GPU timestamp tick pair and `period_ns`
/// (`wgpu::Queue::get_timestamp_period()`, nanoseconds per tick) into rounded microseconds.
///
/// Returns `None` when `period_ns` is non-finite or `<= 0.0`, `end < begin`, or both ticks are
/// `0` (unwritten query slots). Saturates at `u32::MAX` for extreme durations.
#[inline]
pub fn ticks_to_gpu_us(begin: u64, end: u64, period_ns: f32) -> Option<u32> {
    if !period_ns.is_finite() || period_ns <= 0.0 || end < begin || (begin == 0 && end == 0) {
        return None;
    }
    let us = ((end - begin) as f64) * f64::from(period_ns) / 1_000.0;
    if !us.is_finite() || us < 0.0 {
        return None;
    }
    let rounded = (us + 0.5).floor();
    Some(if rounded >= f64::from(u32::MAX) {
        u32::MAX
    } else {
        rounded as u32
    })
}

/// Validation failure returned by [`strict_ticks_to_gpu_ms`] and [`summarize_strict_gpu_series_ms`]
/// when a benchmark timestamp pair cannot represent a valid positive GPU pass duration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BenchmarkTimestampError {
    /// `wgpu::Queue::get_timestamp_period()` was non-finite or `<= 0.0`.
    InvalidPeriod { period_ns: f32 },
    /// Either timestamp equaled `u64::MAX` (driver/Metal counter error sentinel).
    ErrorSentinel { begin: u64, end: u64 },
    /// Either timestamp equaled `0` (unwritten or unresolved query slot).
    Unwritten { begin: u64, end: u64 },
    /// End timestamp was strictly earlier than begin timestamp (`end < begin`).
    Reversed { begin: u64, end: u64 },
    /// Begin and end timestamps were equal (`begin == end`), yielding zero elapsed ticks.
    Equal { ticks: u64 },
    /// Computed duration in milliseconds was non-finite or `<= 0.0`.
    NonFiniteDuration {
        begin: u64,
        end: u64,
        period_ns: f32,
    },
}

impl fmt::Display for BenchmarkTimestampError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::InvalidPeriod { period_ns } => {
                write!(
                    f,
                    "invalid timestamp period {period_ns} ns/tick (expected finite > 0)"
                )
            }
            Self::ErrorSentinel { begin, end } => {
                write!(
                    f,
                    "timestamp error sentinel encountered (begin={begin}, end={end}; u64::MAX indicates invalid counter sample)"
                )
            }
            Self::Unwritten { begin, end } => {
                write!(
                    f,
                    "unwritten timestamp slot (begin={begin}, end={end}; expected non-zero ticks)"
                )
            }
            Self::Reversed { begin, end } => {
                write!(
                    f,
                    "reversed timestamp pair (begin={begin} > end={end}, delta=-{} ticks)",
                    begin.saturating_sub(end)
                )
            }
            Self::Equal { ticks } => {
                write!(f, "zero-duration timestamp pair (begin == end == {ticks})")
            }
            Self::NonFiniteDuration {
                begin,
                end,
                period_ns,
            } => {
                write!(
                    f,
                    "non-finite or non-positive GPU duration (begin={begin}, end={end}, period_ns={period_ns})"
                )
            }
        }
    }
}

impl std::error::Error for BenchmarkTimestampError {}

/// Strictly validates a resolved `[begin, end]` GPU timestamp pair for benchmark reporting and
/// converts it to milliseconds using `period_ns` (`wgpu::Queue::get_timestamp_period()`).
///
/// Fails closed when `period_ns` is non-finite or `<= 0.0`, either tick is `0` (unwritten) or
/// `u64::MAX` (counter error sentinel), `end <= begin` (reversed or zero-duration), or the
/// resulting millisecond duration is not finite and strictly positive.
#[inline]
pub fn strict_ticks_to_gpu_ms(
    begin: u64,
    end: u64,
    period_ns: f32,
) -> Result<f64, BenchmarkTimestampError> {
    if !period_ns.is_finite() || period_ns <= 0.0 {
        return Err(BenchmarkTimestampError::InvalidPeriod { period_ns });
    }
    if begin == u64::MAX || end == u64::MAX {
        return Err(BenchmarkTimestampError::ErrorSentinel { begin, end });
    }
    if begin == 0 || end == 0 {
        return Err(BenchmarkTimestampError::Unwritten { begin, end });
    }
    if end < begin {
        return Err(BenchmarkTimestampError::Reversed { begin, end });
    }
    if end == begin {
        return Err(BenchmarkTimestampError::Equal { ticks: begin });
    }
    let ms = ((end - begin) as f64) * (f64::from(period_ns) / 1_000_000.0);
    if !ms.is_finite() || ms <= 0.0 {
        return Err(BenchmarkTimestampError::NonFiniteDuration {
            begin,
            end,
            period_ns,
        });
    }
    Ok(ms)
}

/// Validates every `[begin, end]` sample in `pairs` via [`strict_ticks_to_gpu_ms`] and returns
/// `(median_ms, p90_ms)` using `scratch` for sorting (`scratch[len / 2]`, `scratch[len * 9 / 10]`).
///
/// Fails closed on an invalid period, an empty slice, or any single invalid sample, returning
/// `Err((sample_idx, error))` without silently dropping or clamping bogus ticks.
pub fn summarize_strict_gpu_series_ms(
    pairs: &[[u64; 2]],
    period_ns: f32,
    scratch: &mut Vec<f64>,
) -> Result<(f64, f64), (usize, BenchmarkTimestampError)> {
    scratch.clear();
    if !period_ns.is_finite() || period_ns <= 0.0 {
        return Err((0, BenchmarkTimestampError::InvalidPeriod { period_ns }));
    }
    if pairs.is_empty() {
        return Err((0, BenchmarkTimestampError::Unwritten { begin: 0, end: 0 }));
    }
    scratch.reserve(pairs.len());
    for (sample_idx, &[begin, end]) in pairs.iter().enumerate() {
        let ms = strict_ticks_to_gpu_ms(begin, end, period_ns).map_err(|err| (sample_idx, err))?;
        scratch.push(ms);
    }
    rune_core::sort::small_sort_unstable_by(scratch, |a, b| a.total_cmp(b).is_lt());
    let len = scratch.len();
    Ok((scratch[len / 2], scratch[len * 9 / 10]))
}
