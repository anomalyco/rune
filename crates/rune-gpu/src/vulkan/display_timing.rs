//! Non-blocking `VK_GOOGLE_display_timing` helpers for `VulkanSwapchain`.

use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, TryLockError};

use super::swapchain::SwapchainGeneration;
use super::vk_ffi as vk;
use crate::types::PastPresentationTiming;

const DRAIN_BATCH_CAP: usize = 16;
const MAX_DRAIN_BATCHES: usize = 4;

/// Per-swapchain staged `presentID` for the next `vkQueuePresentKHR` (`0` = untagged).
#[derive(Clone, Copy, Debug)]
pub(crate) struct PresentTimingState {
    supported: bool,
    next_present_id: u32,
}

impl PresentTimingState {
    #[must_use]
    pub(crate) const fn new(supported: bool) -> Self {
        Self {
            supported,
            next_present_id: 0,
        }
    }

    #[inline]
    pub(crate) fn set_next(&mut self, id: u32) {
        if self.supported {
            self.next_present_id = id;
        }
    }

    #[inline]
    pub(crate) fn take_for_present(&mut self) -> u32 {
        core::mem::replace(&mut self.next_present_id, 0)
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.next_present_id = 0;
    }
}

fn try_lock_unpoison(lock: &Mutex<()>) -> Option<MutexGuard<'_, ()>> {
    match lock.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(err)) => Some(err.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// Drains past presentation timings across up to [`MAX_DRAIN_BATCHES`] batches without discarding
/// consumed entries on `VK_INCOMPLETE`.
pub(crate) fn drain_with(
    out: &mut Vec<PastPresentationTiming>,
    mut call: impl FnMut(&mut [vk::PastPresentationTimingGOOGLE]) -> Result<(usize, bool), vk::Result>,
) -> Result<(), vk::Result> {
    let mut buf = [vk::PastPresentationTimingGOOGLE::default(); DRAIN_BATCH_CAP];
    for _ in 0..MAX_DRAIN_BATCHES {
        let (written, incomplete) = call(&mut buf)?;
        let count = written.min(buf.len());
        for raw in &buf[..count] {
            out.push(PastPresentationTiming {
                present_id: raw.present_id,
                desired_present_time_ns: raw.desired_present_time,
                actual_present_time_ns: raw.actual_present_time,
                earliest_present_time_ns: raw.earliest_present_time,
                present_margin_ns: raw.present_margin,
            });
        }
        if !incomplete || count == 0 {
            break;
        }
    }
    Ok(())
}

/// Queries the swapchain's refresh cycle duration in nanoseconds without blocking if `op_lock` is
/// contended (e.g. while `PresentWorker` runs `vkQueuePresentKHR`).
pub(crate) fn refresh_cycle_duration_ns(
    generation: &SwapchainGeneration,
    retired: &AtomicBool,
    op_lock: &Mutex<()>,
) -> Option<u64> {
    if !generation.device.has_display_timing
        || retired.load(Ordering::Acquire)
        || generation.device.is_lost()
    {
        return None;
    }
    let _op = try_lock_unpoison(op_lock)?;
    if retired.load(Ordering::Acquire) || generation.device.is_lost() {
        return None;
    }
    // SAFETY: serialized by `op_lock`; `generation.raw` is live and non-retired on `device.raw`.
    unsafe {
        generation
            .device
            .raw
            .get_refresh_cycle_duration_google(generation.raw)
    }
    .ok()
    .filter(|&ns| ns > 0)
}

/// Drains available past presentation timings without blocking when `op_lock` is contended.
/// Graceful no-op when unsupported, retired, lost, or outdated.
pub(crate) fn drain_swapchain(
    generation: &SwapchainGeneration,
    retired: &AtomicBool,
    op_lock: &Mutex<()>,
    out: &mut Vec<PastPresentationTiming>,
) {
    if !generation.device.has_display_timing
        || retired.load(Ordering::Acquire)
        || generation.device.is_lost()
    {
        return;
    }
    let lost = {
        let Some(_op) = try_lock_unpoison(op_lock) else {
            return;
        };
        if retired.load(Ordering::Acquire) || generation.device.is_lost() {
            return;
        }
        let res = drain_with(out, |buf| {
            // SAFETY: serialized by `op_lock`; `generation.raw` is live and non-retired on `device.raw`.
            unsafe {
                generation
                    .device
                    .raw
                    .drain_past_presentation_timing_google(generation.raw, buf)
            }
        });
        if res == Err(vk::Result::ERROR_DEVICE_LOST) {
            generation.device.mark_hardware_lost_locked();
            true
        } else {
            false
        }
    };
    if lost {
        generation.device.notify_hardware_lost();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(id: u32, actual: u64) -> vk::PastPresentationTimingGOOGLE {
        vk::PastPresentationTimingGOOGLE {
            present_id: id,
            desired_present_time: 0,
            actual_present_time: actual,
            earliest_present_time: actual,
            present_margin: 120_000,
        }
    }

    #[test]
    fn present_timing_state_respects_support_take_and_clear() {
        let mut off = PresentTimingState::new(false);
        off.set_next(7);
        assert_eq!(off.take_for_present(), 0);

        let mut on = PresentTimingState::new(true);
        on.set_next(42);
        assert_eq!(on.take_for_present(), 42);
        assert_eq!(on.take_for_present(), 0);
        on.set_next(99);
        on.clear();
        assert_eq!(on.take_for_present(), 0);
    }

    #[test]
    fn drain_with_preserves_batches_across_incomplete_and_caps_loops() {
        let mut out = Vec::new();
        let mut calls = 0usize;
        drain_with(&mut out, |buf| {
            calls += 1;
            match calls {
                1 => {
                    buf[0] = raw(1, 10_000);
                    buf[1] = raw(2, 20_000);
                    Ok((2, true))
                }
                2 => {
                    buf[0] = raw(3, 30_000);
                    Ok((1, false))
                }
                _ => panic!("must stop once incomplete is false"),
            }
        })
        .unwrap();
        assert_eq!(calls, 2);
        assert_eq!(
            out.iter()
                .map(|t| (t.present_id, t.actual_present_time_ns))
                .collect::<Vec<_>>(),
            vec![(1, 10_000), (2, 20_000), (3, 30_000)]
        );

        let mut capped = Vec::new();
        let mut cap_calls = 0usize;
        drain_with(&mut capped, |buf| {
            cap_calls += 1;
            buf[0] = raw(cap_calls as u32, 100);
            Ok((1, true))
        })
        .unwrap();
        assert_eq!(cap_calls, MAX_DRAIN_BATCHES);
        assert_eq!(capped.len(), MAX_DRAIN_BATCHES);

        let mut zero_calls = 0usize;
        drain_with(&mut capped, |_| {
            zero_calls += 1;
            Ok((0, true))
        })
        .unwrap();
        assert_eq!(zero_calls, 1);

        let mut err_out = Vec::new();
        assert_eq!(
            drain_with(&mut err_out, |_| Err(vk::Result::ERROR_OUT_OF_DATE_KHR)),
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR)
        );
    }
}
