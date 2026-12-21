// Process-local locks mirroring `render/prewarm_tests.rs` and
// `render/image_upload_offthread_tests.rs` so split harnesses running in their own OS process
// serialize access to process-global GPU state without duplicating those test modules.

static PREWARM_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static GPU_IMAGE_TEST_LOCK: std::sync::RwLock<()> = std::sync::RwLock::new(());

#[allow(dead_code)]
pub(crate) struct PrewarmTestGuard {
    _guard: std::sync::MutexGuard<'static, ()>,
}

impl Drop for PrewarmTestGuard {
    fn drop(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = crate::shutdown_gpu();
            crate::render::device::reopen_prewarm();
        }
    }
}

#[allow(dead_code)]
pub(crate) fn lock_prewarm_for_test() -> PrewarmTestGuard {
    let guard = PREWARM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = crate::shutdown_gpu();
        crate::render::device::reopen_prewarm();
    }
    PrewarmTestGuard { _guard: guard }
}

#[allow(dead_code)]
pub(crate) mod image_upload_offthread_tests {
    pub(crate) fn lock_gpu_image_test_exclusive() -> std::sync::RwLockWriteGuard<'static, ()> {
        super::GPU_IMAGE_TEST_LOCK
            .write()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn lock_gpu_image_test_shared() -> std::sync::RwLockReadGuard<'static, ()> {
        super::GPU_IMAGE_TEST_LOCK
            .read()
            .unwrap_or_else(|e| e.into_inner())
    }
}
