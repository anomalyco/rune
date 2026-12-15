//! Extended Dynamic Range (EDR) display headroom reported on [`Cx::edr_headroom`],
//! [`Frame::edr_headroom`](crate::compose::Frame::edr_headroom), and
//! [`Runtime::edr_headroom`](crate::Runtime::edr_headroom).
//!
//! Values are unitless linear luminance multipliers relative to SDR reference white (`1.0`).
//! Platforms without an EDR/HDR headroom query (Linux, Android, Web, and headless runs until
//! overridden via [`Runtime::set_edr_headroom`](crate::Runtime::set_edr_headroom)) report
//! [`EdrHeadroom::SDR`] (`current: 1.0`, `potential: 1.0`, `reference: None`).

use super::*;

/// Extended Dynamic Range (EDR) headroom of the display hosting a window, expressed as unitless
/// linear luminance multipliers relative to SDR reference white (`1.0`).
///
/// Highlights above [`Self::current`] clip on the active panel, so wide-color views and
/// [`Compositor`](crate::Compositor) passes can tone-map against `current` and observe
/// [`Self::potential`] to tell whether the hosting display is HDR-capable.
///
/// - **macOS**: queried directly from the hosting `NSScreen`'s
///   `maximumExtendedDynamicRangeColorComponentValue`,
///   `maximumPotentialExtendedDynamicRangeColorComponentValue`, and
///   `maximumReferenceExtendedDynamicRangeColorComponentValue` (`0.0` normalized to `None`).
/// - **iOS**: queried per frame from the hosting `UIScreen`'s `currentEDRHeadroom` and
///   `potentialEDRHeadroom` on iOS 16+ (`reference: None`).
/// - **Windows**: derived from `wgpu::Surface::display_hdr_info` DXGI luminance
///   (`max_nits / sdr_white_nits`) while HDR output is active, or [`Self::SDR`] on SDR output.
/// - **Linux, Android, Web, headless**: [`Self::SDR`] unless overridden via
///   [`Runtime::set_edr_headroom`](crate::Runtime::set_edr_headroom).
///
/// Every value constructed via [`Self::new`] or [`Self::sanitized`] guarantees:
/// - `current` is finite and `>= 1.0`
/// - `potential` is finite and `>= current`
/// - `reference` is `None` or `Some(r)` where `r` is finite and `>= 1.0`
///
/// ```
/// use rune::EdrHeadroom;
///
/// assert_eq!(EdrHeadroom::default(), EdrHeadroom::SDR);
/// assert!(!EdrHeadroom::SDR.is_hdr_active());
/// assert!(!EdrHeadroom::SDR.is_hdr_capable());
///
/// let xdr = EdrHeadroom::new(4.0, 16.0, Some(10.0));
/// assert!(xdr.is_hdr_active());
/// assert!(xdr.is_hdr_capable());
/// assert_eq!(xdr.current, 4.0);
/// assert_eq!(xdr.potential, 16.0);
/// assert_eq!(xdr.reference, Some(10.0));
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct EdrHeadroom {
    /// Headroom available right now (`>= 1.0`, where `1.0` is SDR reference white).
    ///
    /// Moves dynamically with brightness, ambient light, power/thermal limits, screen moves, and
    /// the ~2.25 s EDR ramp after wide-color HDR content appears on macOS XDR displays.
    pub current: f32,
    /// Maximum headroom the hosting display can reach under optimal conditions (`>= current`,
    /// `>= 1.0`).
    pub potential: f32,
    /// Reference-mode headroom when an HDR reference display preset is active (`>= 1.0`), or
    /// `None` when no reference preset is active or the platform does not report one.
    pub reference: Option<f32>,
}

/// Sanitizes an EDR multiplier: non-finite and sub-`1.0` values clamp to `1.0`.
#[inline]
fn sanitize_factor(v: f32) -> f32 {
    if v.is_finite() && v > 1.0 { v } else { 1.0 }
}

/// Sanitizes an optional reference-mode multiplier: non-finite or `<= 0.0` (including AppKit's
/// `0.0` sentinel when no reference preset is active) becomes `None`; positive values `< 1.0`
/// clamp to `Some(1.0)`.
#[inline]
fn sanitize_reference(v: f32) -> Option<f32> {
    if !v.is_finite() || v <= 0.0 {
        None
    } else if v < 1.0 {
        Some(1.0)
    } else {
        Some(v)
    }
}

impl EdrHeadroom {
    /// Standard Dynamic Range headroom (`current: 1.0`, `potential: 1.0`, `reference: None`).
    pub const SDR: Self = Self {
        current: 1.0,
        potential: 1.0,
        reference: None,
    };

    /// Creates a sanitized [`EdrHeadroom`].
    ///
    /// Non-finite and `< 1.0` `current`/`potential` values clamp to `1.0`, `potential` is raised
    /// to at least `current`, and non-finite or `<= 0.0` `reference` values become `None`
    /// (positive finite `< 1.0` clamps to `Some(1.0)`).
    #[inline]
    pub fn new(current: f32, potential: f32, reference: Option<f32>) -> Self {
        let current = sanitize_factor(current);
        let potential = sanitize_factor(potential).max(current);
        let reference = reference.and_then(sanitize_reference);
        Self { current, potential, reference }
    }

    /// Returns a copy with all fields normalized by the same rules as [`Self::new`].
    #[inline]
    pub fn sanitized(self) -> Self {
        Self::new(self.current, self.potential, self.reference)
    }

    /// Whether extended headroom above SDR white is available right now (`self.current > 1.0`).
    #[inline]
    pub const fn is_hdr_active(self) -> bool {
        self.current > 1.0
    }

    /// Whether the hosting display can reach headroom above SDR white (`self.potential > 1.0`).
    #[inline]
    pub const fn is_hdr_capable(self) -> bool {
        self.potential > 1.0
    }

    /// Converts raw Apple `CGFloat` (`f64`) EDR properties (`NSScreen` / `UIScreen`) into a
    /// sanitized [`EdrHeadroom`]. Treats `reference <= 0.0` (AppKit's inactive-preset sentinel)
    /// and any non-finite component safely.
    #[cfg_attr(not(any(test, target_os = "macos", target_os = "ios")), allow(dead_code))]
    #[inline]
    pub(crate) fn from_raw_apple(
        current: f64,
        potential: Option<f64>,
        reference: Option<f64>,
    ) -> Self {
        let c = if current.is_finite() { current as f32 } else { 1.0 };
        let p = potential.and_then(|v| v.is_finite().then_some(v as f32)).unwrap_or(c);
        let r = reference.and_then(|v| v.is_finite().then_some(v as f32));
        Self::new(c, p, r)
    }

    /// Derives [`EdrHeadroom`] from a [`wgpu::DisplayHdrInfo`] snapshot (Apple `headroom` when
    /// populated, or Windows DXGI `max_nits / sdr_white_nits` when HDR output is active). Returns
    /// `None` when the backend reported no usable HDR or SDR signal.
    #[cfg_attr(all(not(test), any(target_arch = "wasm32", target_os = "macos")), allow(dead_code))]
    pub(crate) fn from_display_hdr_info(info: &rune_gpu::DisplayHdrInfo) -> Option<Self> {
        if let Some(h) = info.headroom
            && (h.current.is_some() || h.potential.is_some() || h.reference.is_some())
        {
            let current = h.current.unwrap_or(1.0);
            let potential = h.potential.unwrap_or(current);
            return Some(Self::new(current, potential, h.reference));
        }
        let hdr_active = info.coarse.and_then(|c| c.high_dynamic_range);
        if let Some(lum) = info.luminance {
            if hdr_active == Some(false) {
                return Some(Self::SDR);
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
                return Some(Self::new(current, potential, None));
            }
        }
        (hdr_active == Some(false)).then_some(Self::SDR)
    }
}

impl Default for EdrHeadroom {
    #[inline]
    fn default() -> Self {
        Self::SDR
    }
}

impl CxCore {
    /// Current hosting display [`EdrHeadroom`], recording a lazy read for the view and any
    /// enclosing `memo` / `region` scope.
    #[inline]
    pub(crate) fn edr_headroom(&self) -> EdrHeadroom {
        let value = self.edr_headroom.get();
        self.edr_headroom_read.set(true);
        crate::memo::read_edr_headroom(&self.edr_headroom, value);
        value
    }
}

impl<S> Cx<S> {
    /// Current Extended Dynamic Range (EDR) headroom of the display hosting this window
    /// ([`EdrHeadroom::SDR`] when unavailable or in headless runs until overridden via
    /// [`Runtime::set_edr_headroom`](crate::Runtime::set_edr_headroom)).
    ///
    /// Lazy read-tracked: views, `memo`, and `region` scopes that read this rebuild automatically
    /// when headroom changes (for example during a macOS XDR ramp, brightness change, or when the
    /// window moves between displays), while unrelated memos and views that never call this stay
    /// cached.
    ///
    /// ```
    /// # use rune::{Cx, EdrHeadroom, El, Env, Runtime, el};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     let hdr = cx.edr_headroom();
    ///     el().key(if hdr.is_hdr_active() { "hdr" } else { "sdr" }).size(10.0, 10.0)
    /// }
    /// let mut rt = Runtime::new((), view, (200.0, 100.0), Env::default());
    /// rt.frame(0.0);
    /// assert!(rt.find("sdr").is_some());
    /// rt.set_edr_headroom(EdrHeadroom::new(4.0, 16.0, None));
    /// rt.frame(1.0 / 60.0);
    /// assert!(rt.find("hdr").is_some());
    /// ```
    #[inline(always)]
    pub fn edr_headroom(&self) -> EdrHeadroom {
        self.core.edr_headroom()
    }
}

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
