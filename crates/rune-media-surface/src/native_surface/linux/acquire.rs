//! Linux Vulkan `VK_KHR_external_semaphore_fd` (`SYNC_FD`) GPU wait and `poll(2)` deferral helpers.

use crate::native_surface::pipeline::completion::OnRead;
use crate::native_surface::vk_sync_fd;
use rune_gpu::vk;
use std::os::fd::OwnedFd;

pub(crate) use vk_sync_fd::WaitSemGuard;
pub(super) use vk_sync_fd::{destroy_semaphores, make_wait_step, stage_wait_semaphores};

/// Imports a dup'd `sync_file` fd into a temporary binary `VkSemaphore`.
pub(super) fn import_sync_file_semaphore(
    device: &rune_gpu::Device,
    fd: OwnedFd,
) -> Result<vk::Semaphore, String> {
    vk_sync_fd::import_sync_file_semaphore(device, fd, "dmabufs need wgpu's Vulkan backend")
}

/// Holds producer `on_read` callbacks and staged `sync_file` wait semaphores for one
/// copy-fallback submission until Vulkan retires the submission (or the device is lost).
struct CopyCompletion {
    sem_device: Option<rune_gpu::Device>,
    wait_sems: Vec<vk::Semaphore>,
    callbacks: Vec<OnRead>,
}

impl CopyCompletion {
    fn new(
        sem_device: Option<rune_gpu::Device>,
        wait_sems: Vec<vk::Semaphore>,
        callbacks: Vec<OnRead>,
    ) -> Self {
        Self { sem_device, wait_sems, callbacks }
    }

    fn notify(&mut self, result: &Result<(), String>) {
        for f in self.callbacks.drain(..) {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(result.clone()))).ok();
        }
    }

    /// Runs once the GPU copy submission has completed (or the device was lost).
    fn complete(mut self) {
        if let Some(dev) = self.sem_device.take() {
            destroy_semaphores(&dev, std::mem::take(&mut self.wait_sems));
        }
        self.notify(&Ok(()));
    }
}

impl Drop for CopyCompletion {
    fn drop(&mut self) {
        if !self.callbacks.is_empty() {
            // `encoder.on_submitted_work_done` is dropped without running only when the command
            // buffer was rejected before `vkQueueSubmit` executed (or never submitted); in-flight
            // submissions stay retained until GPU completion or device loss (and are forgotten on
            // a non-loss idle-wait failure at shutdown). Leave `wait_sems` intact because a
            // recoverable `vkQueueSubmit` error restores staged waits onto the queue for the next
            // submission.
            let err =
                Err("submit the dmabuf copy: submission was rejected before execution".into());
            self.notify(&err);
        }
    }
}

/// Attaches producer `on_read` callbacks and GPU-side `VkSemaphore` cleanup to `encoder` so they
/// run only after the copy submission completes or the device is lost (never on a timeout or
/// importer teardown while GPU work may still be in flight).
///
/// Returns `true` when a completion callback was registered and the caller should wake the
/// completion worker after submitting `encoder`.
pub(super) fn attach_copy_completion(
    encoder: &rune_gpu::CommandEncoder,
    device: &rune_gpu::Device,
    wait_sems: Vec<vk::Semaphore>,
    callbacks: Vec<OnRead>,
) -> bool {
    if wait_sems.is_empty() && callbacks.is_empty() {
        return false;
    }
    let sem_device = (!wait_sems.is_empty()).then(|| device.clone());
    let completion = CopyCompletion::new(sem_device, wait_sems, callbacks);
    encoder.on_submitted_work_done(move || completion.complete());
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn copy_completion_notifies_ok_once_and_catches_panics() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_ok = Arc::clone(&seen);
        let callbacks: Vec<OnRead> = vec![
            Box::new(|_| panic!("producer callback panic must be caught")),
            Box::new(move |res| seen_ok.lock().unwrap().push(res)),
        ];
        CopyCompletion::new(None, Vec::new(), callbacks).complete();
        assert_eq!(*seen.lock().unwrap(), vec![Ok(())]);
    }

    #[test]
    fn copy_completion_drop_without_complete_reports_rejected_submit() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s1 = Arc::clone(&seen);
        let s2 = Arc::clone(&seen);
        let callbacks: Vec<OnRead> = vec![
            Box::new(move |res| s1.lock().unwrap().push(res)),
            Box::new(move |res| s2.lock().unwrap().push(res)),
        ];
        drop(CopyCompletion::new(None, Vec::new(), callbacks));
        let results = seen.lock().unwrap();
        assert_eq!(results.len(), 2);
        for res in results.iter() {
            let err = res.as_ref().expect_err("rejected submit must report Err");
            assert!(
                !err.starts_with("wait for the dmabuf copy:"),
                "pre-execution rejection must not look like an in-flight wait error: {err}"
            );
        }
    }

    #[test]
    fn attach_copy_completion_tracks_submission_and_skips_empty() {
        let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = rune_gpu::Backends::NOOP;
        desc.backend_options.noop.enable = true;
        let instance = rune_gpu::Instance::new(desc);
        let Ok(adapter) = rune_core::task::block_on(
            instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
        ) else {
            return;
        };
        let Ok((device, queue)) = rune_core::task::block_on(
            adapter.request_device(&rune_gpu::DeviceDescriptor::default()),
        ) else {
            return;
        };

        let empty_enc = device.create_command_encoder(&Default::default());
        assert!(!attach_copy_completion(&empty_enc, &device, Vec::new(), Vec::new()));

        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_cb = Arc::clone(&seen);
        let enc = device.create_command_encoder(&Default::default());
        assert!(attach_copy_completion(
            &enc,
            &device,
            Vec::new(),
            vec![Box::new(move |res| seen_cb.lock().unwrap().push(res))],
        ));
        let idx = queue.submit([enc.finish()]);
        device
            .poll(rune_gpu::PollType::Wait {
                submission_index: Some(idx),
                timeout: None,
            })
            .expect("poll noop copy submission");
        assert_eq!(*seen.lock().unwrap(), vec![Ok(())]);
    }
}
