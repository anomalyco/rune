//! Window frame changes app code asks for (`Tx::resize_window`, `Tx::center_window`): where
//! the frame lands, and the spring that carries it there one display frame at a time.

use rune_motion::Spring;

impl<S: 'static> crate::App<S> {
    /// Which edge or corner stays fixed when Rune resizes this window
    /// ([`Self::fit_content_height`], [`Tx::resize_window`](crate::Tx::resize_window),
    /// [`Tx::resize_window_instant`](crate::Tx::resize_window_instant),
    /// [`WindowHandle::resize`](crate::WindowHandle::resize),
    /// [`WindowHandle::resize_instant`](crate::WindowHandle::resize_instant)).
    ///
    /// Defaults to [`ResizeAnchor::TopLeft`](crate::ResizeAnchor::TopLeft). Update at runtime with
    /// [`Tx::set_resize_anchor`](crate::Tx::set_resize_anchor) or
    /// [`WindowHandle::set_resize_anchor`](crate::WindowHandle::set_resize_anchor).
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, ResizeAnchor, el};
    ///
    /// App::new(AppSpec::new("Launcher", (600.0, 400.0), || (), |_, _| el()))
    ///     .fit_content_height()
    ///     .resize_anchor(ResizeAnchor::Bottom)
    ///     .run();
    /// ```
    pub fn resize_anchor(mut self, anchor: crate::ResizeAnchor) -> Self {
        self.resize_anchor = anchor;
        self
    }

    /// Called once when a programmatic window frame request
    /// ([`Tx::set_window_frame`](crate::Tx::set_window_frame),
    /// [`Tx::resize_window`](crate::Tx::resize_window),
    /// [`Tx::resize_window_instant`](crate::Tx::resize_window_instant),
    /// [`Tx::center_window`](crate::Tx::center_window),
    /// [`WindowHandle::set_frame`](crate::WindowHandle::set_frame),
    /// [`WindowHandle::resize`](crate::WindowHandle::resize),
    /// [`WindowHandle::resize_instant`](crate::WindowHandle::resize_instant), or
    /// [`WindowHandle::center`](crate::WindowHandle::center)) settles, on the frame its spring
    /// finishes (with `superseded: false`), or when a later request replaces it mid-flight (with
    /// `superseded: true`). Automatic [`Self::fit_content_height`] updates do not invoke this hook
    /// unless merged with an explicit frame request in the same commit.
    ///
    /// Runs before the frame's commit, so state changes or chained `Tx::set_window_frame` calls
    /// made inside the callback take effect on the exact frame the spring lands. Zero overhead when
    /// unset.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, FrameLanded, el};
    ///
    /// #[derive(Default)]
    /// struct State { last: Option<FrameLanded> }
    ///
    /// let spec = AppSpec::new("Panel", (400.0, 300.0), State::default, |_, _| el());
    /// let _app = App::new(spec).on_frame_landed(|s, landed, _tx| {
    ///     s.last = Some(landed);
    /// });
    /// ```
    pub fn on_frame_landed(mut self, f: impl Fn(&mut S, FrameLanded, &mut crate::Tx) + 'static) -> Self {
        self.runtime.on_frame_landed = Some(std::rc::Rc::new(f));
        self
    }
}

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
pub(crate) fn sanitize_frame(frame: [f32; 4]) -> Option<[f32; 4]> {
    let [x, y, w, h] = frame;
    (x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0)
        .then_some(frame)
}

/// Normalizes a requested frame spring: returns `None` (instant jump) for [`Spring::NONE`] or
/// any out-of-range / non-finite parameters that cannot drive an analytical spring safely.
pub(crate) fn sanitize_spring(spring: Spring) -> Option<Spring> {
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
pub(crate) struct FrameRequest {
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

/// Content aspect ratio constraint used when clamping a requested outer frame to an upper
/// bound (the screen's usable area or `max_size`): `ratio` is the content width-to-height
/// ratio `(w, h)`, and `chrome` is the non-client frame delta `(outer - content)` in the same
/// coordinate units as `outer` and `visible_size`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct AspectConstraint {
    pub ratio: (f32, f32),
    pub chrome: (f32, f32),
}

/// Clamps a requested outer size to the screen's usable area without shrinking below
/// `min_outer`. Non-positive visible dimensions leave the corresponding axis unchanged.
///
/// When `aspect` is `Some` with a positive finite content ratio and at least one axis overflows
/// `visible_size`, the content area (`outer - chrome`) scales down proportionally at that
/// ratio to fit inside the available content space (`visible_size - chrome`), never shrinking
/// below `min_outer` or exceeding the requested size.
pub(crate) fn clamp_outer_to_visible(
    outer: (f32, f32),
    min_outer: (f32, f32),
    visible_size: (f32, f32),
    aspect: Option<AspectConstraint>,
) -> (f32, f32) {
    let clamp_axis = |v: f32, min: f32, avail: f32| {
        if avail > 0.0 { v.min(avail.max(min)) } else { v }
    };
    let clamped = (
        clamp_axis(outer.0, min_outer.0, visible_size.0),
        clamp_axis(outer.1, min_outer.1, visible_size.1),
    );
    let Some((r, chrome)) = aspect.and_then(|a| {
        let r = f64::from(a.ratio.0) / f64::from(a.ratio.1);
        (a.ratio.0.is_finite()
            && a.ratio.1.is_finite()
            && a.ratio.0 > 0.0
            && a.ratio.1 > 0.0
            && r.is_finite()
            && r > 0.0)
            .then_some((r, a.chrome))
    }) else {
        return clamped;
    };
    if clamped == outer {
        return outer;
    }
    let chrome_w = if chrome.0.is_finite() { f64::from(chrome.0.max(0.0)) } else { 0.0 };
    let chrome_h = if chrome.1.is_finite() { f64::from(chrome.1.max(0.0)) } else { 0.0 };
    let req_cw = (f64::from(outer.0) - chrome_w).max(0.0);
    let req_ch = (f64::from(outer.1) - chrome_h).max(0.0);
    let box_cw = (f64::from(clamped.0) - chrome_w).max(0.0);
    let box_ch = (f64::from(clamped.1) - chrome_h).max(0.0);
    let min_cw = (f64::from(min_outer.0) - chrome_w).max(0.0).min(req_cw);
    let min_ch = (f64::from(min_outer.1) - chrome_h).max(0.0).min(req_ch);
    let (fit_cw, fit_ch) = if box_cw <= box_ch * r {
        (box_cw, box_cw / r)
    } else {
        (box_ch * r, box_ch)
    };
    let cw = fit_cw.max(min_cw).min(box_cw);
    let ch = fit_ch.max(min_ch).min(box_ch);
    ((cw + chrome_w) as f32, (ch + chrome_h) as f32)
}

/// Where a frame request lands, in top-down screen coordinates `[x, y, w, h]`. `current` is the
/// window's outer frame, `outer` the outer size for the requested content size, `min_outer`
/// the window's minimum outer size, `visible` the usable area of its screen, `anchor` which
/// edge or corner stays fixed when `center` is false, and `aspect` the active content aspect
/// ratio (if any). When `outer` is `Some`, the requested frame is clamped to `visible` without
/// going below `min_outer`, scaling content proportionally when `aspect` is set. Centring
/// follows AppKit's `center` (centred across, a quarter of the spare height above). A frame
/// never moves further off the visible area than it already was.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn target(
    current: [f32; 4],
    outer: Option<(f32, f32)>,
    min_outer: (f32, f32),
    center: bool,
    visible: [f32; 4],
    anchor: crate::ResizeAnchor,
    aspect: Option<AspectConstraint>,
) -> [f32; 4] {
    target_with_origin(current, None, outer, min_outer, center, visible, anchor, aspect)
}

/// Like [`target`], accepting an optional explicit outer-frame `origin` in top-down screen
/// coordinates (`Tx::set_window_frame`, `WindowHandle::set_frame`). When `origin` is `Some`
/// and `center` is `false`, `ResizeAnchor` is bypassed and the requested frame is clamped inside
/// `visible` (like `center`), without inheriting any previous off-screen margin.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn target_with_origin(
    current: [f32; 4],
    origin: Option<(f32, f32)>,
    outer: Option<(f32, f32)>,
    min_outer: (f32, f32),
    center: bool,
    visible: [f32; 4],
    anchor: crate::ResizeAnchor,
    aspect: Option<AspectConstraint>,
) -> [f32; 4] {
    let [vx, vy, vw, vh] = visible;
    let (w, h) = match outer {
        Some((ow, oh)) => clamp_outer_to_visible((ow, oh), min_outer, (vw, vh), aspect),
        None => (current[2], current[3]),
    };
    let explicit_pos = center || origin.is_some();
    let (mut x, mut y) = if center {
        (vx + ((vw - w) / 2.0).floor(), vy + ((vh - h) / 4.0).floor())
    } else if let Some((ox, oy)) = origin {
        (ox, oy)
    } else {
        let x = if anchor.pins_right() {
            current[0] + current[2] - w
        } else if anchor.centers_x() {
            current[0] + (current[2] - w) / 2.0
        } else {
            current[0]
        };
        let y = if anchor.pins_bottom() {
            current[1] + current[3] - h
        } else if anchor.centers_y() {
            current[1] + (current[3] - h) / 2.0
        } else {
            current[1]
        };
        (x, y)
    };
    let (left, top) = if explicit_pos { (vx, vy) } else { (current[0].min(vx), current[1].min(vy)) };
    let right = if explicit_pos { vx + vw } else { (current[0] + current[2]).max(vx + vw) };
    let bottom = if explicit_pos { vy + vh } else { (current[1] + current[3]).max(vy + vh) };
    x = if !explicit_pos && anchor.pins_right() {
        x.max(left).min(right - w)
    } else {
        x.min(right - w).max(left)
    };
    y = if !explicit_pos && anchor.pins_bottom() {
        y.max(top).min(bottom - h)
    } else {
        y.min(bottom - h).max(top)
    };
    [x, y, w, h]
}

/// Picks the usable work area from `screens` (each `(bounds, visible)` in identical top-down
/// coordinates) best matching an explicit target `rect`: largest intersection area with `bounds`,
/// breaking ties and off-screen targets by smallest squared distance from `rect`'s center to
/// `bounds`. Returns `None` when `screens` is empty.
#[cfg_attr(any(target_arch = "wasm32", target_os = "windows"), allow(dead_code))]
pub(crate) fn pick_visible_area(rect: [f32; 4], screens: &[([f32; 4], [f32; 4])]) -> Option<[f32; 4]> {
    let rx0 = rect[0];
    let ry0 = rect[1];
    let rx1 = rect[0] + rect[2].max(0.0);
    let ry1 = rect[1] + rect[3].max(0.0);
    let cx = (rx0 + rx1) * 0.5;
    let cy = (ry0 + ry1) * 0.5;
    let mut best_area = 0.0f64;
    let mut best_vis = None;
    for &(b, vis) in screens {
        let ix = f64::from((rx1.min(b[0] + b[2]) - rx0.max(b[0])).max(0.0));
        let iy = f64::from((ry1.min(b[1] + b[3]) - ry0.max(b[1])).max(0.0));
        let area = ix * iy;
        if area > best_area {
            best_area = area;
            best_vis = Some(vis);
        }
    }
    if best_vis.is_some() {
        return best_vis;
    }
    screens
        .iter()
        .min_by(|(a, _), (b, _)| {
            let dist = |s: [f32; 4]| {
                let dx = f64::from(cx - cx.clamp(s[0], s[0] + s[2].max(0.0)));
                let dy = f64::from(cy - cy.clamp(s[1], s[1] + s[3].max(0.0)));
                dx * dx + dy * dy
            };
            dist(*a).total_cmp(&dist(*b))
        })
        .map(|&(_, vis)| vis)
}

/// Converts a top-down content rect `[x, y, w, h]` to its outer rect given positive non-client
/// chrome insets `[left, top, right, bottom]` in the same coordinate units.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn outer_rect_from_insets(content: [f32; 4], insets: [f32; 4]) -> [f32; 4] {
    let [cx, cy, cw, ch] = content;
    let [l, t, r, b] = insets;
    [cx - l, cy - t, (cw + l + r).max(0.0), (ch + t + b).max(0.0)]
}

/// Converts a top-down outer rect `[x, y, w, h]` back to its content rect given positive
/// non-client chrome insets `[left, top, right, bottom]` in the same coordinate units.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn content_rect_from_insets(outer: [f32; 4], insets: [f32; 4]) -> [f32; 4] {
    let [ox, oy, ow, oh] = outer;
    let [l, t, r, b] = insets;
    [ox + l, oy + t, (ow - l - r).max(0.0), (oh - t - b).max(0.0)]
}

/// A frame moving to `to` on a spring, sampled on the host's clock (seconds). Each component
/// is its own closed-form track, so a retarget keeps position and velocity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FrameAnim {
    pub spring: Option<Spring>,
    start: f64,
    from: [f32; 4],
    velocity: [f32; 4],
    pub to: [f32; 4],
    end: f64,
    /// Whether settling or superseding this animation reports [`FrameLanded`].
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub notify: bool,
    /// Whether an explicit origin was requested (snaps all four edges instead of `ResizeAnchor`).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub explicit_origin: bool,
}

/// Half a device pixel at 2x: the frame rounds to whole pixels, so closer is landed.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
const EPSILON: f32 = 0.25;

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl FrameAnim {
    pub fn new(spring: Option<Spring>, now: f64, from: [f32; 4], velocity: [f32; 4], to: [f32; 4]) -> FrameAnim {
        let end = spring.map_or(0.0, |s| (0..4).map(|i| s.settling_duration_from(from[i], velocity[i], to[i], EPSILON)).fold(0.0f32, f32::max));
        FrameAnim { spring, start: now, from, velocity, to, end: now + f64::from(end), notify: false, explicit_origin: false }
    }

    /// Attaches landing-notification and snapping metadata to this animation.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn with_meta(mut self, notify: bool, explicit_origin: bool) -> Self {
        self.notify = notify;
        self.explicit_origin = explicit_origin;
        self
    }

    /// Snaps a sampled frame to whole device pixels using edge-consistent snapping for explicit
    /// moves and anchor-pinned snapping for edge-anchored resizes.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn snap_rect(&self, rect: [f32; 4], scale: f32, anchor: crate::ResizeAnchor) -> [f32; 4] {
        if self.explicit_origin {
            snap_edges(rect, scale)
        } else {
            snap_anchored(rect, scale, anchor)
        }
    }

    /// Starts from where an earlier animation is now, at its speed, or from rest at `from`.
    pub fn retarget(previous: Option<&FrameAnim>, spring: Option<Spring>, now: f64, from: [f32; 4], to: [f32; 4]) -> FrameAnim {
        let (from, velocity) = previous.map_or((from, [0.0; 4]), |p| p.sample(now));
        FrameAnim::new(spring, now, from, if spring.is_some() { velocity } else { [0.0; 4] }, to)
    }

    pub fn sample(&self, now: f64) -> ([f32; 4], [f32; 4]) {
        let Some(spring) = self.spring.filter(|_| now < self.end) else { return (self.to, [0.0; 4]) };
        let t = (now - self.start).max(0.0) as f32;
        let mut at = [0.0; 4];
        let mut velocity = [0.0; 4];
        for i in 0..4 {
            (at[i], velocity[i]) = spring.sample(self.from[i], self.velocity[i], self.to[i], t);
        }
        (at, velocity)
    }

    pub fn done(&self, now: f64) -> bool { self.spring.is_none() || now >= self.end }

    /// Moves the whole path by `(dx, dy)`: someone dragged the window mid-flight, and the
    /// size carries on from where they put it.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn shift(&mut self, dx: f32, dy: f32) {
        for rect in [&mut self.from, &mut self.to] {
            rect[0] += dx;
            rect[1] += dy;
        }
    }
}

/// A requested content size inside the window's minimum and maximum sizes.
pub(crate) fn clamp_size(size: (f32, f32), min: (f32, f32), max: Option<(f32, f32)>) -> (f32, f32) {
    let (max_w, max_h) = max.unwrap_or((f32::INFINITY, f32::INFINITY));
    (size.0.max(min.0).min(max_w), size.1.max(min.1).min(max_h))
}

/// Like [`clamp_size`], scaling down proportionally at `aspect_ratio` when `max` constrains an
/// oversized request, without shrinking below `min`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn clamp_size_with_aspect(
    size: (f32, f32),
    min: (f32, f32),
    max: Option<(f32, f32)>,
    aspect_ratio: Option<(f32, f32)>,
) -> (f32, f32) {
    let Some(ratio) = aspect_ratio else {
        return clamp_size(size, min, max);
    };
    let floored = (size.0.max(min.0), size.1.max(min.1));
    match max {
        Some(max) => clamp_outer_to_visible(
            floored,
            min,
            max,
            Some(AspectConstraint { ratio, chrome: (0.0, 0.0) }),
        ),
        None => floored,
    }
}

/// Rounds a frame to whole device pixels, so content and drawable sizes agree.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn snap(rect: [f32; 4], scale: f32) -> [f32; 4] {
    rect.map(|v| (v * scale).round() / scale)
}

/// Rounds a frame to whole device pixels while keeping `anchor`'s pinned right/bottom edge
/// invariant (avoiding 1-pixel jitter when `round(y) + round(h)` rounds both halves up).
pub(crate) fn snap_anchored(rect: [f32; 4], scale: f32, anchor: crate::ResizeAnchor) -> [f32; 4] {
    let r = |v: f32| (v * scale).round() / scale;
    let w = r(rect[2]);
    let h = r(rect[3]);
    let x = if anchor.pins_right() { r(rect[0] + rect[2]) - w } else { r(rect[0]) };
    let y = if anchor.pins_bottom() { r(rect[1] + rect[3]) - h } else { r(rect[1]) };
    [x, y, w, h]
}

/// Rounds all four edges (`left`, `top`, `right`, `bottom`) independently to whole device pixels
/// so every edge stays within `0.5 / scale` logical points of the analytical spring during a
/// combined move + resize (`Tx::set_window_frame` / `WindowHandle::set_frame`).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn snap_edges(rect: [f32; 4], scale: f32) -> [f32; 4] {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let r = |v: f32| (v * scale).round() / scale;
    let min_px = 1.0 / scale;
    let x = r(rect[0]);
    let y = r(rect[1]);
    let w = (r(rect[0] + rect[2]) - x).max(min_px);
    let h = (r(rect[1] + rect[3]) - y).max(min_px);
    [x, y, w, h]
}

/// The drawable size a window takes when its scale changes from `from` to `to` and it keeps its
/// logical size, rounded as winit rounds it.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn rescaled(size: (u32, u32), from: f64, to: f64) -> (u32, u32) {
    let scale = |v: u32| (f64::from(v) / from * to).round() as u32;
    (scale(size.0), scale(size.1))
}

/// The drawable size a Windows window takes on `ScaleFactorChanged`. A normal window's
/// `inner_size` is still at `from` because winit resizes it after the event; a maximised or
/// full-screen window keeps `size` because winit does not resize it and Windows already sent
/// `Resized` with the new monitor's size.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn scale_change_size(size: (u32, u32), from: f64, to: f64, maximized: bool, fullscreen: bool) -> (u32, u32) {
    if maximized || fullscreen { size } else { rescaled(size, from, to) }
}

#[cfg(test)]
#[path = "frame_tests.rs"]
mod tests;
