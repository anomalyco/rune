use rune_motion::Spring;

/// Reported to [`App::on_frame_landed`](crate::App::on_frame_landed),
/// [`WindowSpec::on_frame_landed`](crate::WindowSpec::on_frame_landed), and
/// [`SharedWindowSpec::on_frame_landed`](crate::SharedWindowSpec::on_frame_landed) once a
/// programmatic window frame request ([`Tx::set_window_frame`](crate::Tx::set_window_frame),
/// [`Tx::resize_window`](crate::Tx::resize_window),
/// [`Tx::resize_window_instant`](crate::Tx::resize_window_instant),
/// [`Tx::center_window`](crate::Tx::center_window),
/// [`WindowHandle::set_frame`](crate::WindowHandle::set_frame),
/// [`WindowHandle::resize`](crate::WindowHandle::resize),
/// [`WindowHandle::resize_instant`](crate::WindowHandle::resize_instant), or
/// [`WindowHandle::center`](crate::WindowHandle::center)) settles or is replaced mid-flight.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameLanded {
    /// Applied content frame `[x, y, width, height]` in top-down logical desktop points.
    pub frame: [f32; 4],
    /// `true` when a later frame request replaced this one before its spring landed.
    pub superseded: bool,
}

/// Validates a requested content frame `[x, y, width, height]` in logical desktop points.
/// Negative `x`/`y` coordinates are valid (secondary displays left of or above the primary
/// display). Rejects non-finite coordinates and non-finite or non-positive dimensions.
#[doc(hidden)] pub fn sanitize_frame(frame: [f32; 4]) -> Option<[f32; 4]> {
    let [x, y, w, h] = frame;
    (x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0)
        .then_some(frame)
}

/// Normalizes a requested frame spring: returns `None` (instant jump) for [`Spring::NONE`] or
/// any out-of-range / non-finite parameters that cannot drive an analytical spring safely.
#[doc(hidden)] pub fn sanitize_spring(spring: Spring) -> Option<Spring> {
    (spring != Spring::NONE
        && spring.duration.is_finite()
        && spring.duration > 0.0
        && spring.duration < 1e4
        && spring.bounce.is_finite()
        && spring.bounce > -1.0
        && spring.bounce < 1.0)
        .then_some(spring)
}

/// What handlers asked of their window's frame, merged across a commit.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct FrameRequest {
    /// Content origin `(x, y)` in top-down logical desktop points (`Tx::set_window_frame`,
    /// `WindowHandle::set_frame`). Mutually exclusive with `center`; whichever came later wins.
    pub origin: Option<(f32, f32)>,
    /// Content size in points.
    pub size: Option<(f32, f32)>,
    /// Asked with `Tx::resize_window` / `Tx::set_window_frame` rather than an instant form.
    pub animate: bool,
    /// The spring the frame moves on; `None` jumps. Resolved when the runtime latches the
    /// request (`Tx::instant`, `Tx::motion`, reduced motion), or set explicitly by
    /// `WindowHandle::set_frame`.
    pub spring: Option<Spring>,
    pub center: bool,
    /// Start an interactive OS/compositor window resize from this edge (`Tx::drag_resize_window`).
    pub resize_drag: Option<crate::ResizeEdge>,
    /// `true` only for automatic `fit_content_height` resizes, which do not fire
    /// `on_frame_landed` unless merged with an explicit frame request in the same commit.
    pub automatic: bool,
}

impl FrameRequest {
    /// Whether this request asks to move, resize, or centre the window (ignoring resize drags).
    #[inline]
    pub fn has_frame_change(&self) -> bool {
        self.origin.is_some() || self.size.is_some() || self.center
    }

    /// Whether applying this request should emit [`FrameLanded`].
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub fn notifies(&self) -> bool {
        self.has_frame_change() && !self.automatic
    }

    /// Resolves this request's spring when latched from a [`Tx`](crate::Tx) commit.
    pub fn resolve_tx_spring(
        self,
        snaps: bool,
        reduced_motion: bool,
        motion: Option<Spring>,
    ) -> Option<Spring> {
        if !self.animate || snaps || reduced_motion {
            return None;
        }
        sanitize_spring(motion.unwrap_or(crate::tok::motion::DEFAULT))
    }

    /// Resolves this request's spring when delivered from [`WindowHandle`](crate::WindowHandle),
    /// preserving any explicit custom spring passed to `WindowHandle::set_frame`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn resolve_handle_spring(self, reduced_motion: bool) -> Option<Spring> {
        if !self.animate || reduced_motion {
            return None;
        }
        sanitize_spring(self.spring.unwrap_or(crate::tok::motion::DEFAULT))
    }

    /// A later request's origin, size, or resize drag replaces an earlier one's. A later
    /// explicit `origin` clears an earlier `center`, while a later `center` clears an earlier
    /// `origin`; otherwise `center` and `origin` stick across same-turn resizes.
    pub fn merge(self, later: FrameRequest) -> FrameRequest {
        let updates_motion = later.size.is_some() || later.origin.is_some();
        let (size, animate, spring) = if updates_motion {
            (later.size.or(self.size), later.animate, later.spring)
        } else {
            (self.size, self.animate, self.spring)
        };
        let (origin, center) = if later.center {
            (None, true)
        } else if later.origin.is_some() {
            (later.origin, false)
        } else {
            (self.origin, self.center)
        };
        let automatic = match (self.has_frame_change(), later.has_frame_change()) {
            (true, true) => self.automatic && later.automatic,
            (true, false) => self.automatic,
            (false, true) => later.automatic,
            (false, false) => false,
        };
        FrameRequest {
            origin,
            size,
            animate,
            spring,
            center,
            resize_drag: later.resize_drag.or(self.resize_drag),
            automatic,
        }
    }
}
