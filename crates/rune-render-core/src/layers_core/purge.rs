//! Non-blocking Metal idle spare-buffer and retained-damage purgeability relief at rest.

#![forbid(unsafe_code)]

use crate::Renderer;

impl Renderer {
    /// Drops completed idle Metal `Store::spares` non-blockingly at rest using a
    /// zero-timeout `PollType::Wait { submission_index: None, timeout: Some(Duration::ZERO) }`.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)]
    pub fn trim_metal_spares_at_rest(&self) {
        #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
        if let Some(device) = self.live_device_for_trim() {
            rune_gpu::health::poll(
                &device,
                rune_gpu::PollType::Wait {
                    submission_index: None,
                    timeout: Some(std::time::Duration::ZERO),
                },
            )
            .ok();
        }
    }

    /// Runs non-blocking Metal spare-buffer relief during `trim_unused`, reusing the single
    /// zero-timeout `health::poll` result on Apple Metal (or calling
    /// `mark_damage_retained_volatile` elsewhere) to mark any surviving allocated retained damage
    /// texture `Volatile`.
    #[inline]
    #[doc(hidden)]
    pub fn trim_unused_volatile_at_rest(&mut self) {
        #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
        {
            let gpu_idle = self.live_device_for_trim().is_some_and(|device| {
                matches!(
                    rune_gpu::health::poll(
                        &device,
                        rune_gpu::PollType::Wait {
                            submission_index: None,
                            timeout: Some(std::time::Duration::ZERO),
                        },
                    ),
                    Ok(rune_gpu::PollStatus::QueueEmpty)
                )
            });
            let _ = self.mark_damage_retained_volatile_if_confirmed_idle(gpu_idle);
        }
        #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
        {
            let _ = self.mark_damage_retained_volatile();
        }
    }
}
