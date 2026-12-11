/// Default minimum scale factor.
pub const DEFAULT_MIN_SCALE: f32 = 0.25;

/// Default maximum scale factor.
pub const DEFAULT_MAX_SCALE: f32 = 8.0;

/// Keeps one axis of a scaled item of `size` covering a `viewport` it overflows, and centred in
/// one it fits. Adds `0.0` so `-0.0` normalizes to `0.0`.
pub fn clamp_axis(offset: f32, size: f32, viewport: f32) -> f32 {
    let limit = ((size - viewport) / 2.0).max(0.0);
    offset.clamp(-limit, limit) + 0.0
}

/// Whether a zoom/pan canvas clamps panning to its content bounds or allows free movement in an
/// infinite world plane.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CanvasBounds {
    /// Clamps panning so scaled content covers the padded viewport on overflowing axes and stays
    /// centred on axes that fit.
    #[default]
    Bounded,
    /// Leaves panning unclamped in all directions (infinite canvas / node graph editor).
    Unbounded,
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
        [
            (self.viewport[0] - 2.0 * self.padding).max(1.0),
            (self.viewport[1] - 2.0 * self.padding).max(1.0),
        ]
    }

    /// Clamps `scale` to `[min_scale, max(min_scale, max_scale)]`.
    pub fn clamp_scale(&self, scale: f32) -> f32 {
        scale.clamp(self.min_scale, self.max_scale.max(self.min_scale))
    }

    /// Scale factor that fits `self.content` inside [`Self::room`], respecting `grows` and scale limits.
    pub fn fit_scale(&self) -> f32 {
        let room = self.room();
        let fit = (room[0] / self.content[0].max(1.0)).min(room[1] / self.content[1].max(1.0));
        let fit = if self.grows { fit } else { fit.min(1.0) };
        self.clamp_scale(fit)
    }

    /// Computes `(scale, pan)` fitting an arbitrary world-space rectangle `[x, y, w, h]` into
    /// [`Self::room`], clamped according to `self.bounds` and scale limits.
    pub fn fit_rect(&self, world_rect: [f32; 4]) -> (f32, [f32; 2]) {
        let room = self.room();
        let w = world_rect[2].max(1.0);
        let h = world_rect[3].max(1.0);
        let raw = (room[0] / w).min(room[1] / h);
        let raw = if self.grows { raw } else { raw.min(1.0) };
        let scale = self.clamp_scale(raw);
        let cx = world_rect[0] + world_rect[2] * 0.5;
        let cy = world_rect[1] + world_rect[3] * 0.5;
        let pan = [
            (self.content[0] * 0.5 - cx) * scale + 0.0,
            (self.content[1] * 0.5 - cy) * scale + 0.0,
        ];
        (scale, self.clamp_pan(scale, pan))
    }

    /// Clamps `pan` when [`CanvasBounds::Bounded`], or passes it through unchanged when
    /// [`CanvasBounds::Unbounded`].
    pub fn clamp_pan(&self, scale: f32, pan: [f32; 2]) -> [f32; 2] {
        match self.bounds {
            CanvasBounds::Bounded => {
                let room = self.room();
                [
                    clamp_axis(pan[0], self.content[0] * scale, room[0]),
                    clamp_axis(pan[1], self.content[1] * scale, room[1]),
                ]
            }
            CanvasBounds::Unbounded => [pan[0] + 0.0, pan[1] + 0.0],
        }
    }

    /// Resolves `view` into effective `(scale, pan)` under this geometry's limits.
    pub fn resolve(&self, view: ZoomPanView) -> (f32, [f32; 2]) {
        match view {
            ZoomPanView::Fit => (self.fit_scale(), [0.0, 0.0]),
            ZoomPanView::Held { scale, pan } => {
                let scale = self.clamp_scale(scale);
                (scale, self.clamp_pan(scale, pan))
            }
        }
    }

    /// Top-left position of the scaled content before applying `pan`.
    pub fn content_origin(&self, scale: f32) -> [f32; 2] {
        [
            (self.viewport[0] - self.content[0] * scale) / 2.0,
            (self.viewport[1] - self.content[1] * scale) / 2.0,
        ]
    }

    /// Drawn rectangle `[x, y, w, h]` of `self.content` in viewport points.
    pub fn content_rect(&self, scale: f32, pan: [f32; 2]) -> [f32; 4] {
        let (w, h) = (self.content[0] * scale, self.content[1] * scale);
        [
            self.viewport[0] / 2.0 + pan[0] - w / 2.0,
            self.viewport[1] / 2.0 + pan[1] - h / 2.0,
            w,
            h,
        ]
    }

    /// Converts a point in viewport coordinates (from top-left) to world / content coordinates.
    pub fn screen_to_world(&self, scale: f32, pan: [f32; 2], at: [f32; 2]) -> [f32; 2] {
        let [x, y, _, _] = self.content_rect(scale, pan);
        let denom = if scale.abs() < f32::EPSILON { f32::EPSILON } else { scale };
        [(at[0] - x) / denom, (at[1] - y) / denom]
    }

    /// Converts a point in world / content coordinates to viewport coordinates (from top-left).
    pub fn world_to_screen(&self, scale: f32, pan: [f32; 2], at: [f32; 2]) -> [f32; 2] {
        let [x, y, _, _] = self.content_rect(scale, pan);
        [x + at[0] * scale, y + at[1] * scale]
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
        if target_scale.is_nan() {
            return None;
        }
        let next = self.clamp_scale(target_scale);
        let denom = if from_scale.abs() < f32::EPSILON { f32::EPSILON } else { from_scale };
        let ratio = next / denom;
        let a = [anchor[0] - self.viewport[0] / 2.0, anchor[1] - self.viewport[1] / 2.0];
        let raw_pan = [
            a[0] - (a[0] - from_pan[0]) * ratio,
            a[1] - (a[1] - from_pan[1]) * ratio,
        ];
        Some((next, self.clamp_pan(next, raw_pan)))
    }

    /// Whether the view can currently pan (always `true` for [`CanvasBounds::Unbounded`], or when
    /// scaled content overflows the padded viewport on either axis for [`CanvasBounds::Bounded`]).
    pub fn overflows(&self, scale: f32) -> bool {
        match self.bounds {
            CanvasBounds::Unbounded => true,
            CanvasBounds::Bounded => {
                let room = self.room();
                self.content[0] * scale > room[0] + 0.5 || self.content[1] * scale > room[1] + 0.5
            }
        }
    }
}
