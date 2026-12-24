//! One-shot release notification invoked once the last handle (host or GPU) drops.

#[cfg(any(target_os = "macos", test))]
use std::sync::Weak;
use std::sync::{Arc, Mutex};

type Callback = Box<dyn FnOnce() + Send>;

/// Invokes its callback at most once when the last [`Arc`] referencing it is dropped.
pub(crate) struct ReleaseGuard {
    callback: Mutex<Option<Callback>>,
}

impl ReleaseGuard {
    pub(crate) fn new(f: impl FnOnce() + Send + 'static) -> Self {
        Self { callback: Mutex::new(Some(Box::new(f))) }
    }

    fn disarm(&mut self) -> Option<Callback> {
        self.callback.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner).take()
    }
}

impl Drop for ReleaseGuard {
    fn drop(&mut self) {
        let Some(f) = self.disarm() else {
            return;
        };
        // Never unwind across a GPU completion callback, CoreVideo release, or active unwind.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).ok();
    }
}

/// Weak observer for checking whether a [`ReleaseGuard`] is still held (for example by an
/// in-flight GPU command buffer) without extending its lifetime.
#[cfg(any(target_os = "macos", test))]
pub(crate) struct ReleaseProbe(Weak<ReleaseGuard>);

#[cfg(any(target_os = "macos", test))]
impl ReleaseProbe {
    pub(crate) fn new(guard: &Arc<ReleaseGuard>) -> Self {
        Self(Arc::downgrade(guard))
    }

    pub(crate) fn is_pending(&self) -> bool {
        self.0.strong_count() > 0
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn matches(&self, guard: &Arc<ReleaseGuard>) -> bool {
        std::ptr::eq(self.0.as_ptr(), Arc::as_ptr(guard))
    }
}

/// Disarms and drops `arc`'s callback outside any lock without invoking it when `arc` is the
/// sole owner; otherwise drops this reference so remaining clones keep the callback armed.
pub(crate) fn disarm_if_unique(arc: Arc<ReleaseGuard>) {
    let disarmed = match Arc::try_unwrap(arc) {
        Ok(mut guard) => guard.disarm(),
        Err(shared) => {
            drop(shared);
            None
        }
    };
    drop(disarmed);
}

/// Installs `f` in `slot`, replacing any prior guard. When the prior guard is uniquely owned
/// (chained `.on_release(a).on_release(b)`), its callback is disarmed and dropped outside any
/// lock without running; when another clone still shares it, that clone retains the prior guard.
pub(crate) fn replace(slot: &mut Option<Arc<ReleaseGuard>>, f: impl FnOnce() + Send + 'static) {
    if let Some(prev) = slot.replace(Arc::new(ReleaseGuard::new(f))) {
        disarm_if_unique(prev);
    }
}
