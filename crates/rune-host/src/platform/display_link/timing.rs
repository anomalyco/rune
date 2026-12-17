#![allow(deprecated)] // CVTime/CVTimeFlags support the macOS 12–13 CVDisplayLink fallback.

use std::time::Duration;

use rune_objc::core_video::{CVTime, CVTimeFlags};

use crate::time::Instant;

#[doc(hidden)] pub fn cv_period_ns(value: i64, scale: i32) -> Option<u64> {
    if value <= 0 || scale <= 0 {
        return None;
    }
    let period = Duration::try_from_secs_f64(value as f64 / scale as f64).ok()?;
    u64::try_from(period.as_nanos()).ok().filter(|&ns| ns > 0)
}

#[doc(hidden)] pub fn nominal_period_ns(time: CVTime) -> Option<u64> {
    if time.flags & CVTimeFlags::IsIndefinite.0 != 0 {
        return None;
    }
    cv_period_ns(time.timeValue, time.timeScale)
}

#[doc(hidden)] pub fn millihertz_period_ns(mhz: u32) -> Option<u64> {
    if mhz == 0 {
        return None;
    }
    let period = Duration::try_from_secs_f64(1000.0 / f64::from(mhz)).ok()?;
    u64::try_from(period.as_nanos()).ok().filter(|&ns| ns > 0)
}

#[doc(hidden)] pub fn target_time(
    now: Instant,
    host_now: u64,
    host_target: u64,
    frequency: f64,
) -> Instant {
    let delta = Duration::from_secs_f64(host_target.abs_diff(host_now) as f64 / frequency);
    if host_target >= host_now {
        now + delta
    } else {
        now - delta
    }
}
