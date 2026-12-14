//! Non-blocking Metal idle spare-buffer relief helper for [`super::Renderer`] at rest.

#![forbid(unsafe_code)]

use super::super::Renderer;

impl Renderer {
    /// Drops completed idle Metal `Store::spares` non-blockingly at rest or soft trim using a
    /// zero-timeout `PollType::Wait { submission_index: None, timeout: Some(Duration::ZERO) }`.
    #[inline]
    pub(super) fn trim_metal_spares_at_rest(&self) {
        #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
        if let Some(device) = self.live_device_for_trim() {
            let _ = rune_gpu::health::poll(
                &device,
                wgpu::PollType::Wait {
                    submission_index: None,
                    timeout: Some(std::time::Duration::ZERO),
                },
            );
        }
    }
}
