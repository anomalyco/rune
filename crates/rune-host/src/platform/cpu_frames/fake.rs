//! Tests: CPU frames with no display behind them, which count what a display would have had.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::{Canvas, Put};

#[doc(hidden)] pub struct Frames {
    /// Frames sent so far (a Wayland commit with a buffer, an X11 image).
    #[doc(hidden)] pub sent: Arc<AtomicUsize>,
    /// Stands for a Wayland compositor with `wp_linux_drm_syncobj_manager_v1`.
    #[doc(hidden)] pub explicit_sync: bool,
    #[doc(hidden)] pub alpha: bool,
    buffer: Vec<u8>,
    size: (u32, u32),
    painted: bool,
}

impl Frames {
    #[allow(clippy::new_ret_no_self)]
    #[doc(hidden)] pub fn new(explicit_sync: bool) -> (super::Frames, Arc<AtomicUsize>) {
        let sent = Arc::new(AtomicUsize::new(0));
        (super::Frames::Fake(Frames { sent: sent.clone(), explicit_sync, alpha: false, buffer: Vec::new(), size: (0, 0), painted: false }), sent)
    }

    #[doc(hidden)] pub fn begin(&mut self, size: (u32, u32)) -> Option<Canvas<'_>> {
        if self.size != size {
            self.buffer = vec![0; size.0 as usize * size.1 as usize * 4];
            self.size = size;
            self.painted = false;
        }
        Some(Canvas { bytes: &mut self.buffer, stride: size.0 as usize * 4, kept: self.painted })
    }

    #[doc(hidden)] pub fn stride(&self) -> usize { self.size.0 as usize * 4 }

    #[doc(hidden)] pub fn painted_size(&self) -> Option<(u32, u32)> { self.painted.then_some(self.size) }

    #[doc(hidden)] pub fn present(&mut self, put: Put<'_>) -> bool {
        self.painted = true;
        if put.is_empty() { return false; }
        self.sent.fetch_add(1, Ordering::Relaxed);
        true
    }

    #[doc(hidden)] pub fn forget(&mut self) { self.painted = false; }

    #[doc(hidden)] pub fn last(&self) -> Option<(Vec<u8>, (u32, u32))> {
        self.painted.then(|| (self.buffer.clone(), self.size))
    }
}
