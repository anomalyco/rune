/// Default minimum scale factor.
pub const DEFAULT_MIN_SCALE: f32 = 0.25;

/// Default maximum scale factor.
pub const DEFAULT_MAX_SCALE: f32 = 8.0;

fn finite_or_zero(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

/// Keeps one axis of a scaled item of `size` covering a `viewport` it overflows, and centred in
/// one it fits. Adds `0.0` so `-0.0` normalizes to `0.0`.
pub fn clamp_axis(offset: f32, size: f32, viewport: f32) -> f32 {
    if !offset.is_finite() || !size.is_finite() || !viewport.is_finite() {
        return 0.0;
    }
    let limit = ((f64::from(size) - f64::from(viewport)) * 0.5).max(0.0);
    (f64::from(offset).clamp(-limit, limit) as f32) + 0.0
}

/// Whether a zoom/pan canvas clamps panning to its content bounds or allows free movement in an
/// infinite world plane.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CanvasBounds {
    /// Clamps panning so scaled content covers the padded viewport on overflowing axes and stays
    /// centred on axes that fit.
    #[default]
    Bounded,
    /// Fits content inside the padded viewport (`room()`), while clamping panning and testing
    /// overflow against the full unpadded viewport (`[viewport[0].max(1.0), viewport[1].max(1.0)]`).
    BoundedToViewport,
    /// Leaves panning unclamped in all directions (infinite canvas / node graph editor).
    Unbounded,
}

/// Discrete 90-degree clockwise content rotation around the content centre in screen-down
/// coordinates (`+X` right, `+Y` down).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum QuarterTurn {
    #[default]
    Zero,
    Cw90,
    Cw180,
    Cw270,
}

impl QuarterTurn {
    /// Clockwise quarter-turn count in `0..4`.
    pub const fn turns(self) -> u8 {
        match self {
            Self::Zero => 0,
            Self::Cw90 => 1,
            Self::Cw180 => 2,
            Self::Cw270 => 3,
        }
    }

    /// Constructs a [`QuarterTurn`] from any signed clockwise turn count (modulo 4).
    pub const fn from_turns(turns: i32) -> Self {
        match turns.rem_euclid(4) {
            0 => Self::Zero,
            1 => Self::Cw90,
            2 => Self::Cw180,
            _ => Self::Cw270,
        }
    }

    /// Next quarter turn 90 degrees clockwise.
    pub const fn cw(self) -> Self {
        Self::from_turns(self.turns() as i32 + 1)
    }

    /// Next quarter turn 90 degrees counter-clockwise.
    pub const fn ccw(self) -> Self {
        Self::from_turns(self.turns() as i32 - 1)
    }

    /// Inverse rotation (`Zero -> Zero`, `Cw90 <-> Cw270`, `Cw180 -> Cw180`).
    pub const fn inverse(self) -> Self {
        Self::from_turns(-(self.turns() as i32))
    }

    /// Relative clockwise turn taking `self` to `target`.
    pub const fn delta_to(self, target: Self) -> Self {
        Self::from_turns(target.turns() as i32 - self.turns() as i32)
    }

    /// Clockwise angle in degrees (`0.0`, `90.0`, `180.0`, `270.0`).
    pub const fn degrees(self) -> f32 {
        match self {
            Self::Zero => 0.0,
            Self::Cw90 => 90.0,
            Self::Cw180 => 180.0,
            Self::Cw270 => 270.0,
        }
    }

    /// Clockwise angle in radians (`0`, `π/2`, `π`, `3π/2`).
    pub const fn radians(self) -> f32 {
        match self {
            Self::Zero => 0.0,
            Self::Cw90 => std::f32::consts::FRAC_PI_2,
            Self::Cw180 => std::f32::consts::PI,
            Self::Cw270 => 3.0 * std::f32::consts::FRAC_PI_2,
        }
    }

    /// Whether this rotation swaps content width and height (`Cw90` or `Cw270`).
    pub const fn swaps_axes(self) -> bool {
        matches!(self, Self::Cw90 | Self::Cw270)
    }

    /// Effective `[width, height]` of `size` after applying this rotation.
    pub const fn rotated_size(self, size: [f32; 2]) -> [f32; 2] {
        if self.swaps_axes() { [size[1], size[0]] } else { size }
    }

    /// Rotates a 2D vector in screen-down coordinates (`+X` right, `+Y` down).
    ///
    /// For [`Self::Cw90`], `[x, y]` maps to `[-y, x]`.
    pub fn rotate_vec(self, v: [f32; 2]) -> [f32; 2] {
        match self {
            Self::Zero => [v[0] + 0.0, v[1] + 0.0],
            Self::Cw90 => [-v[1] + 0.0, v[0] + 0.0],
            Self::Cw180 => [-v[0] + 0.0, -v[1] + 0.0],
            Self::Cw270 => [v[1] + 0.0, -v[0] + 0.0],
        }
    }
}

/// How [`ZoomPanView::Fit`] sizes content inside the padded viewport room.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ZoomFitMode {
    /// Contain: fits the entire rotated content inside the padded viewport (default).
    #[default]
    Fit,
    /// Cover: fills the padded viewport on both axes (cropping overflow along one axis).
    Fill,
}

/// What a zoom/pan viewport holds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum ZoomPanView {
    /// Untouched: the content fits the pane, refitting automatically on resize.
    #[default]
    Fit,
    /// Placed manually: `pan` offsets the content's middle from the pane's middle, in viewport points.
    Held { scale: f32, pan: [f32; 2] },
}

/// The content size, viewport size, padding, scale limits, and pan-clamping mode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ZoomPanGeom {
    pub content: [f32; 2],
    pub viewport: [f32; 2],
    pub padding: f32,
    pub min_scale: f32,
    pub max_scale: f32,
    /// Whether `Fit` (and [`Self::fit_rect`]) may scale content above `1.0`.
    pub grows: bool,
    /// Bounded (clamped to content) vs unbounded (infinite canvas) pan behaviour.
    pub bounds: CanvasBounds,
}

impl Default for ZoomPanGeom {
    fn default() -> Self {
        Self {
            content: [1.0; 2],
            viewport: [0.0; 2],
            padding: 0.0,
            min_scale: DEFAULT_MIN_SCALE,
            max_scale: DEFAULT_MAX_SCALE,
            grows: false,
            bounds: CanvasBounds::Bounded,
        }
    }
}

impl ZoomPanGeom {
    /// Creates an unbounded (infinite-plane) geometry for a viewport of `viewport` points.
    pub fn unbounded(viewport: [f32; 2]) -> Self {
        Self { viewport, bounds: CanvasBounds::Unbounded, ..Self::default() }
    }

    /// Padded inner viewport area in which fitted content stays.
    pub fn room(&self) -> [f32; 2] {
        let pad = finite_or_zero(self.padding);
        let axis = |v: f32| {
            let v = finite_or_zero(v);
            (f64::from(v) - 2.0 * f64::from(pad)).clamp(1.0, f64::from(f32::MAX)) as f32
        };
        [axis(self.viewport[0]), axis(self.viewport[1])]
    }

    fn viewport_room(&self) -> [f32; 2] {
        [
            finite_or_zero(self.viewport[0]).max(1.0),
            finite_or_zero(self.viewport[1]).max(1.0),
        ]
    }

    fn sanitized_scale_bounds(&self) -> (f32, f32) {
        let lo = if self.min_scale.is_finite() && self.min_scale > 0.0 {
            self.min_scale
        } else {
            DEFAULT_MIN_SCALE
        };
        let hi = if self.max_scale.is_finite() && self.max_scale > 0.0 {
            self.max_scale
        } else {
            DEFAULT_MAX_SCALE
        };
        (lo, hi.max(lo))
    }

    /// Effective content `[width, height]` after applying `turn`.
    pub const fn rotated_content(&self, turn: QuarterTurn) -> [f32; 2] {
        turn.rotated_size(self.content)
    }

    /// Clamps `scale` to finite positive `[min_scale, max(min_scale, max_scale)]` bounds.
    pub fn clamp_scale(&self, scale: f32) -> f32 {
        let (lo, hi) = self.sanitized_scale_bounds();
        if scale.is_nan() {
            1.0_f32.clamp(lo, hi)
        } else {
            scale.clamp(lo, hi)
        }
    }

    /// Scale factor that fits `self.content` inside [`Self::room`], respecting `grows` and scale limits.
    pub fn fit_scale(&self) -> f32 {
        self.fit_scale_with(ZoomFitMode::Fit, QuarterTurn::Zero)
    }

    /// Scale factor sizing rotated `self.content` into [`Self::room`] under `mode` (`Fit` contain
    /// or `Fill` cover), respecting `grows` and scale limits.
    pub fn fit_scale_with(&self, mode: ZoomFitMode, turn: QuarterTurn) -> f32 {
        let room = self.room();
        let size = self.rotated_content(turn);
        let sx = room[0] / size[0].max(1.0);
        let sy = room[1] / size[1].max(1.0);
        let fit = match mode {
            ZoomFitMode::Fit => sx.min(sy),
            ZoomFitMode::Fill => sx.max(sy),
        };
        let fit = if self.grows { fit } else { fit.min(1.0) };
        self.clamp_scale(fit)
    }

    /// Computes `(scale, pan)` fitting an arbitrary world-space rectangle `[x, y, w, h]` into
    /// [`Self::room`], clamped according to `self.bounds` and scale limits.
    pub fn fit_rect(&self, world_rect: [f32; 4]) -> (f32, [f32; 2]) {
        self.fit_rect_rotated(world_rect, QuarterTurn::Zero)
    }

    /// Like [`Self::fit_rect`], accounting for a discrete content rotation `turn`.
    pub fn fit_rect_rotated(&self, world_rect: [f32; 4], turn: QuarterTurn) -> (f32, [f32; 2]) {
        if !world_rect.iter().all(|v| v.is_finite()) {
            return (self.fit_scale_with(ZoomFitMode::Fit, turn), [0.0, 0.0]);
        }
        let room = self.room();
        let [rw, rh] = turn.rotated_size([world_rect[2].max(1.0), world_rect[3].max(1.0)]);
        let raw = (room[0] / rw).min(room[1] / rh);
        let raw = if self.grows { raw } else { raw.min(1.0) };
        let scale = self.clamp_scale(raw);
        let content_x = finite_or_zero(self.content[0]);
        let content_y = finite_or_zero(self.content[1]);
        let cx = f64::from(world_rect[0]) + f64::from(world_rect[2]) * 0.5;
        let cy = f64::from(world_rect[1]) + f64::from(world_rect[3]) * 0.5;
        let dx = (cx - f64::from(content_x) * 0.5) as f32;
        let dy = (cy - f64::from(content_y) * 0.5) as f32;
        let d_rot = turn.rotate_vec([dx, dy]);
        let pan = [-d_rot[0] * scale + 0.0, -d_rot[1] * scale + 0.0];
        (scale, self.clamp_pan_rotated(scale, pan, turn))
    }

    /// Clamps `pan` when [`CanvasBounds::Bounded`] (against padded [`Self::room`]) or
    /// [`CanvasBounds::BoundedToViewport`] (against the full unpadded viewport), or passes it
    /// through unchanged when [`CanvasBounds::Unbounded`].
    pub fn clamp_pan(&self, scale: f32, pan: [f32; 2]) -> [f32; 2] {
        self.clamp_pan_rotated(scale, pan, QuarterTurn::Zero)
    }

    /// Like [`Self::clamp_pan`], clamping against the rotated content extent for `turn`.
    pub fn clamp_pan_rotated(&self, scale: f32, pan: [f32; 2], turn: QuarterTurn) -> [f32; 2] {
        let pan = [finite_or_zero(pan[0]) + 0.0, finite_or_zero(pan[1]) + 0.0];
        let scale = if scale.is_finite() { scale.max(0.0) } else { 0.0 };
        match self.bounds {
            CanvasBounds::Bounded => {
                let room = self.room();
                let size = self.rotated_content(turn);
                [
                    clamp_axis(pan[0], size[0] * scale, room[0]),
                    clamp_axis(pan[1], size[1] * scale, room[1]),
                ]
            }
            CanvasBounds::BoundedToViewport => {
                let room = self.viewport_room();
                let size = self.rotated_content(turn);
                [
                    clamp_axis(pan[0], size[0] * scale, room[0]),
                    clamp_axis(pan[1], size[1] * scale, room[1]),
                ]
            }
            CanvasBounds::Unbounded => pan,
        }
    }

    /// Resolves `view` into effective `(scale, pan)` under this geometry's limits.
    pub fn resolve(&self, view: ZoomPanView) -> (f32, [f32; 2]) {
        self.resolve_with(view, ZoomFitMode::Fit, QuarterTurn::Zero)
    }

    /// Resolves `view` into effective `(scale, pan)` under `mode` and `turn`.
    pub fn resolve_with(
        &self,
        view: ZoomPanView,
        mode: ZoomFitMode,
        turn: QuarterTurn,
    ) -> (f32, [f32; 2]) {
        match view {
            ZoomPanView::Fit => (self.fit_scale_with(mode, turn), [0.0, 0.0]),
            ZoomPanView::Held { scale, pan } => {
                let scale = self.clamp_scale(scale);
                (scale, self.clamp_pan_rotated(scale, pan, turn))
            }
        }
    }

    /// Top-left position of the scaled content before applying `pan`.
    pub fn content_origin(&self, scale: f32) -> [f32; 2] {
        self.content_origin_rotated(scale, QuarterTurn::Zero)
    }

    /// Top-left position of the rotated, scaled content bounding box before applying `pan`.
    pub fn content_origin_rotated(&self, scale: f32, turn: QuarterTurn) -> [f32; 2] {
        let size = self.rotated_content(turn);
        [
            (self.viewport[0] - size[0] * scale) / 2.0,
            (self.viewport[1] - size[1] * scale) / 2.0,
        ]
    }

    /// Drawn rectangle `[x, y, w, h]` of `self.content` in viewport points.
    pub fn content_rect(&self, scale: f32, pan: [f32; 2]) -> [f32; 4] {
        self.content_rect_rotated(scale, pan, QuarterTurn::Zero)
    }

    /// Drawn bounding rectangle `[x, y, w, h]` of `self.content` rotated by `turn` in viewport points.
    pub fn content_rect_rotated(&self, scale: f32, pan: [f32; 2], turn: QuarterTurn) -> [f32; 4] {
        let size = self.rotated_content(turn);
        let (w, h) = (size[0] * scale, size[1] * scale);
        [
            self.viewport[0] / 2.0 + pan[0] - w / 2.0,
            self.viewport[1] / 2.0 + pan[1] - h / 2.0,
            w,
            h,
        ]
    }

    /// Converts a point in viewport coordinates (from top-left) to world / content coordinates.
    pub fn screen_to_world(&self, scale: f32, pan: [f32; 2], at: [f32; 2]) -> [f32; 2] {
        self.screen_to_world_rotated(scale, pan, at, QuarterTurn::Zero)
    }

    /// Like [`Self::screen_to_world`], inverting the screen-down rotation `turn` around content
    /// centre.
    pub fn screen_to_world_rotated(
        &self,
        scale: f32,
        pan: [f32; 2],
        at: [f32; 2],
        turn: QuarterTurn,
    ) -> [f32; 2] {
        let denom = if scale.abs() < f32::EPSILON { f32::EPSILON } else { scale };
        let cx = self.viewport[0] * 0.5 + pan[0];
        let cy = self.viewport[1] * 0.5 + pan[1];
        let d_w = turn.inverse().rotate_vec([(at[0] - cx) / denom, (at[1] - cy) / denom]);
        [self.content[0] * 0.5 + d_w[0], self.content[1] * 0.5 + d_w[1]]
    }

    /// Converts a point in world / content coordinates to viewport coordinates (from top-left).
    pub fn world_to_screen(&self, scale: f32, pan: [f32; 2], at: [f32; 2]) -> [f32; 2] {
        self.world_to_screen_rotated(scale, pan, at, QuarterTurn::Zero)
    }

    /// Like [`Self::world_to_screen`], applying the screen-down rotation `turn` around content
    /// centre.
    pub fn world_to_screen_rotated(
        &self,
        scale: f32,
        pan: [f32; 2],
        at: [f32; 2],
        turn: QuarterTurn,
    ) -> [f32; 2] {
        let d_rot = turn.rotate_vec([at[0] - self.content[0] * 0.5, at[1] - self.content[1] * 0.5]);
        [
            self.viewport[0] * 0.5 + pan[0] + d_rot[0] * scale,
            self.viewport[1] * 0.5 + pan[1] + d_rot[1] * scale,
        ]
    }

    /// Computes clamped `(next_scale, next_pan)` keeping the world point under `anchor` (viewport
    /// points from top-left) stationary. Returns `None` when `target_scale` is `NaN`.
    pub fn zoom_about(
        &self,
        from_scale: f32,
        from_pan: [f32; 2],
        target_scale: f32,
        anchor: [f32; 2],
    ) -> Option<(f32, [f32; 2])> {
        self.zoom_about_rotated(from_scale, from_pan, target_scale, anchor, QuarterTurn::Zero)
    }

    /// Like [`Self::zoom_about`], clamping the resulting pan against the rotated content bounds for
    /// `turn`. Returns `None` when `target_scale` is `NaN` or `anchor` is non-finite.
    pub fn zoom_about_rotated(
        &self,
        from_scale: f32,
        from_pan: [f32; 2],
        target_scale: f32,
        anchor: [f32; 2],
        turn: QuarterTurn,
    ) -> Option<(f32, [f32; 2])> {
        if target_scale.is_nan() || !anchor[0].is_finite() || !anchor[1].is_finite() {
            return None;
        }
        let next = self.clamp_scale(target_scale);
        let from_scale = if from_scale.is_finite() { from_scale } else { self.clamp_scale(1.0) };
        let denom = if from_scale.abs() < f32::EPSILON { f32::EPSILON } else { from_scale };
        let ratio = f64::from(next) / f64::from(denom);
        let from_pan = [finite_or_zero(from_pan[0]), finite_or_zero(from_pan[1])];
        let ax = f64::from(anchor[0]) - f64::from(finite_or_zero(self.viewport[0])) * 0.5;
        let ay = f64::from(anchor[1]) - f64::from(finite_or_zero(self.viewport[1])) * 0.5;
        let raw_pan = [
            (ax - (ax - f64::from(from_pan[0])) * ratio) as f32,
            (ay - (ay - f64::from(from_pan[1])) * ratio) as f32,
        ];
        Some((next, self.clamp_pan_rotated(next, raw_pan, turn)))
    }

    /// Whether the view can currently pan (always `true` for [`CanvasBounds::Unbounded`], when
    /// scaled content overflows the padded viewport on either axis for [`CanvasBounds::Bounded`],
    /// or when it overflows the full unpadded viewport for [`CanvasBounds::BoundedToViewport`]).
    pub fn overflows(&self, scale: f32) -> bool {
        self.overflows_rotated(scale, QuarterTurn::Zero)
    }

    /// Like [`Self::overflows`], testing the rotated content extent for `turn`.
    pub fn overflows_rotated(&self, scale: f32, turn: QuarterTurn) -> bool {
        match self.bounds {
            CanvasBounds::Unbounded => true,
            CanvasBounds::Bounded => {
                let room = self.room();
                let size = self.rotated_content(turn);
                size[0] * scale > room[0] + 0.5 || size[1] * scale > room[1] + 0.5
            }
            CanvasBounds::BoundedToViewport => {
                if !self.viewport[0].is_finite()
                    || !self.viewport[1].is_finite()
                    || self.viewport[0] <= 0.0
                    || self.viewport[1] <= 0.0
                {
                    return false;
                }
                let room = self.viewport_room();
                let size = self.rotated_content(turn);
                size[0] * scale > room[0] + 0.5 || size[1] * scale > room[1] + 0.5
            }
        }
    }
}
