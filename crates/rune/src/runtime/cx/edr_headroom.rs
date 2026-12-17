use crate::runtime::RuntimeCore;
pub use rune_el::runtime::cx::edr_headroom::EdrHeadroom;

impl RuntimeCore {
    /// Current stored [`EdrHeadroom`] for this window (`EdrHeadroom::SDR` by default).
    #[inline]
    pub(crate) fn edr_headroom(&self) -> EdrHeadroom {
        self.host.edr_headroom.get()
    }

    /// Updates the stored [`EdrHeadroom`] (sanitized), marking the view dirty only when the value
    /// changed and the last committed view (or a reused `memo` / `region`) read
    /// [`Cx::edr_headroom`](crate::Cx::edr_headroom). Returns whether the stored value changed.
    #[inline]
    pub(crate) fn sync_edr_headroom(&mut self, headroom: EdrHeadroom) -> bool {
        let clean = headroom.sanitized();
        if self.host.edr_headroom.get() == clean {
            return false;
        }
        self.host.edr_headroom.set(clean);
        if self.host.edr_headroom_read {
            self.commit.dirty = true;
        }
        true
    }

    /// Sets [`EdrHeadroom`] for [`Cx::edr_headroom`](crate::Cx::edr_headroom),
    /// [`Frame::edr_headroom`](crate::compose::Frame::edr_headroom), and
    /// [`Runtime::edr_headroom`](crate::Runtime::edr_headroom), dirtying the view only when
    /// changed and previously read.
    #[inline]
    pub fn set_edr_headroom(&mut self, headroom: EdrHeadroom) {
        let _ = self.sync_edr_headroom(headroom);
    }
}

#[cfg(test)]
#[path = "edr_headroom_tests.rs"]
mod tests;
