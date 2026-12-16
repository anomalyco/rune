use super::*;
use crate::runtime::RuntimeCore;
pub use rune_el::runtime::cx::edr_headroom::EdrHeadroom;
use rune_el::runtime::cx::edr_headroom::sanitize_factor;

impl<S> crate::compose::Frame<'_, S> {
    /// Current Extended Dynamic Range (EDR) headroom of the display hosting this window, for
    /// tone-mapping wide-color content inside [`Compositor::render`](crate::Compositor::render).
    ///
    /// Matches [`Runtime::edr_headroom`](crate::Runtime::edr_headroom) and defaults to
    /// [`EdrHeadroom::SDR`] (`1.0`) when unavailable or in headless runs until overridden with
    /// [`Runtime::set_edr_headroom`](crate::Runtime::set_edr_headroom).
    #[inline(always)]
    pub fn edr_headroom(&self) -> EdrHeadroom {
        self.rt.edr_headroom()
    }
}

impl RuntimeCore {
    /// Current stored [`EdrHeadroom`] for this window (`EdrHeadroom::SDR` by default).
    #[inline]
    pub(crate) fn edr_headroom(&self) -> EdrHeadroom {
        self.host.edr_headroom.get()
    }

    /// Updates the stored [`EdrHeadroom`] (sanitized), marking the view dirty only when the value
    /// changed and the last committed view (or a reused `memo` / `region`) read
    /// [`Cx::edr_headroom`]. Returns whether the stored value changed.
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

    /// Sets [`EdrHeadroom`] for [`Cx::edr_headroom`],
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


/// Derives [`EdrHeadroom`] from a [`wgpu::DisplayHdrInfo`] snapshot (Apple `headroom` when
/// populated, or Windows DXGI `max_nits / sdr_white_nits` when HDR output is active). Returns
/// `None` when the backend reported no usable HDR or SDR signal.
#[cfg_attr(all(not(test), any(target_arch = "wasm32", target_os = "macos")), allow(dead_code))]
pub(crate) fn from_display_hdr_info(info: &rune_gpu::DisplayHdrInfo) -> Option<EdrHeadroom> {
    if let Some(h) = info.headroom
        && (h.current.is_some() || h.potential.is_some() || h.reference.is_some())
    {
        let current = h.current.unwrap_or(1.0);
        let potential = h.potential.unwrap_or(current);
        return Some(EdrHeadroom::new(current, potential, h.reference));
    }
    let hdr_active = info.coarse.and_then(|c| c.high_dynamic_range);
    if let Some(lum) = info.luminance {
        if hdr_active == Some(false) {
            return Some(EdrHeadroom::SDR);
        }
        if let (Some(max_nits), Some(sdr_nits)) = (lum.max_nits, lum.sdr_white_nits)
            && max_nits.is_finite()
            && sdr_nits.is_finite()
            && max_nits > 0.0
            && sdr_nits > 0.0
        {
            let ratio = max_nits / sdr_nits;
            let potential = sanitize_factor(ratio);
            let current = if hdr_active == Some(true) { potential } else { 1.0 };
            return Some(EdrHeadroom::new(current, potential, None));
        }
    }
    (hdr_active == Some(false)).then_some(EdrHeadroom::SDR)
}
