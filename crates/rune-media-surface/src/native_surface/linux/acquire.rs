//! Linux Vulkan `VK_KHR_external_semaphore_fd` (`SYNC_FD`) GPU wait and `poll(2)` deferral helpers.

use crate::native_surface::pipeline::completion::{OnRead, ReadWorker};
use crate::native_surface::vk_sync_fd;
use rune_gpu::vk;
use std::os::fd::OwnedFd;
use std::time::Duration;

pub(crate) use vk_sync_fd::WaitSemGuard;
pub(super) use vk_sync_fd::{destroy_semaphores, make_wait_step, stage_wait_semaphores};

/// Imports a dup'd `sync_file` fd into a temporary binary `VkSemaphore`.
pub(super) fn import_sync_file_semaphore(
    device: &rune_gpu::Device,
    fd: OwnedFd,
) -> Result<vk::Semaphore, String> {
    vk_sync_fd::import_sync_file_semaphore(device, fd, "dmabufs need wgpu's Vulkan backend")
}

/// Wraps producer `on_read` callbacks together with GPU-side `VkSemaphore` cleanup once
/// `submission` completes, or falls back to a bounded wait if the read thread stopped.
pub(super) fn finish_wait_semaphores(
    reads: &mut ReadWorker<(rune_gpu::SubmissionIndex, OnRead)>,
    device: &rune_gpu::Device,
    timeout: Duration,
    submission: rune_gpu::SubmissionIndex,
    wait_sems: Vec<vk::Semaphore>,
    callbacks: Vec<OnRead>,
) {
    if wait_sems.is_empty() && callbacks.is_empty() {
        return;
    }
    struct PendingCallbacks {
        callbacks: Vec<OnRead>,
    }
    impl PendingCallbacks {
        fn notify(&mut self, result: &Result<(), String>) {
            for f in self.callbacks.drain(..) {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(result.clone()))).ok();
            }
        }
    }
    impl Drop for PendingCallbacks {
        fn drop(&mut self) {
            if !self.callbacks.is_empty() {
                // `ReadWorker::stop()` discarded this queued submission while GPU work may still be
                // in flight: notify producers with a copy-wait error instead of silently dropping
                // their callbacks as if the frame had never been submitted.
                let err = Err("wait for the dmabuf copy: the dmabuf read thread stopped".into());
                self.notify(&err);
            }
        }
    }

    let dev_present = !wait_sems.is_empty();
    let dev = dev_present.then(|| device.clone());
    let mut pending = PendingCallbacks { callbacks };
    let on_read: OnRead = Box::new(move |result| {
        if let Some(dev) = &dev
            && result.is_ok()
        {
            destroy_semaphores(dev, wait_sems);
        }
        pending.notify(&result);
    });
    let has_sems = dev_present;
    if let Err((submission, f)) = reads.send_or_respawn((submission, on_read), || {
        ReadWorker::spawn_device("rune-dmabuf-read", device.clone(), timeout)
    }) {
        let res = if has_sems
            && device
                .poll(rune_gpu::PollType::Wait { submission_index: Some(submission), timeout: Some(timeout) })
                .is_ok()
        {
            Ok(())
        } else {
            Err("wait for the dmabuf copy: the dmabuf read thread stopped".into())
        };
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(res))).ok();
    }
}
