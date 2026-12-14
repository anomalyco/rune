//! Design-system-agnostic visual look tokens ([`NodeGraphLook`]) for [`NodeGraph`](super::NodeGraph).

use rune::Color;

use super::types::{DEFAULT_PORT_RADIUS, PortTone};

/// Default pointer hit target diameter for each port handle in world points.
pub const DEFAULT_PORT_HIT_SIZE: f32 = 18.0;

/// Default resting stroke width for edges at `1.0` zoom scale, in logical points.
pub const DEFAULT_EDGE_WIDTH: f32 = 1.75;

/// Coordinate space in which pointer hit-test tolerances and port snap radii are measured.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum HitSpace {
    /// Measured in graph world points (scales visually on screen as the camera zooms).
    #[default]
    World,
    /// Measured in viewport screen points (stays constant in screen pixels across zoom levels).
    Screen,
}

/// Per-edge visual stroke overrides (dash pattern, opacity, and resting width) stored sparsely
/// on [`NodeGraphState`](super::NodeGraphState).
#[derive(Clone, Debug, PartialEq)]
pub struct EdgeStroke {
    dash: Vec<f32>,
    opacity: f32,
    width: Option<f32>,
}

impl Default for EdgeStroke {
    fn default() -> Self {
        Self::new()
    }
}

impl EdgeStroke {
    /// Creates a solid, full-opacity stroke override inheriting [`NodeGraphLook::edge_width`].
    pub fn new() -> Self {
        Self { dash: Vec::new(), opacity: 1.0, width: None }
    }

    /// Sets the dash pattern in world points (`[on, off, ...]`). An empty iterator or any
    /// non-finite / non-positive entry resets the stroke to solid.
    pub fn with_dash(mut self, pattern: impl IntoIterator<Item = f32>) -> Self {
        let collected: Vec<f32> = pattern.into_iter().collect();
        if collected.is_empty() || collected.iter().any(|v| !v.is_finite() || *v <= 0.0) {
            self.dash.clear();
        } else {
            self.dash = collected;
        }
        self
    }

    /// Sets the stroke opacity multiplier, clamped to `0.0..=1.0` (default `1.0`).
    pub fn with_opacity(mut self, opacity: f32) -> Self {
        if !opacity.is_nan() {
            self.opacity = opacity.clamp(0.0, 1.0);
        }
        self
    }

    /// Sets a per-edge resting stroke width in world points, overriding
    /// [`NodeGraphLook::edge_width`].
    pub fn with_width(mut self, width: f32) -> Self {
        if width.is_finite() && width > 0.0 {
            self.width = Some(width);
        }
        self
    }

    /// Dash pattern in world points (empty slice means solid).
    pub fn dash(&self) -> &[f32] {
        &self.dash
    }

    /// Stroke opacity multiplier in `0.0..=1.0`.
    pub fn opacity(&self) -> f32 {
        self.opacity
    }

    /// Per-edge resting stroke width override in world points, if set.
    pub fn width(&self) -> Option<f32> {
        self.width
    }

    /// Whether this stroke carries a non-empty dash pattern.
    pub fn is_dashed(&self) -> bool {
        !self.dash.is_empty()
    }
}

/// Built-in geometric shape painted for a connection port handle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PortShape {
    #[default]
    Circle,
    Square,
    Diamond,
    Triangle,
}

/// Optional per-port visual and hit-target overrides resolved ahead of [`NodeGraphLook`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PortStyle {
    shape: Option<PortShape>,
    radius: Option<f32>,
    hit_size: Option<f32>,
}

impl From<PortShape> for PortStyle {
    fn from(shape: PortShape) -> Self {
        Self::new().with_shape(shape)
    }
}

impl PortStyle {
    /// Creates an empty [`PortStyle`] inheriting every metric from lower-precedence defaults.
    pub fn new() -> Self {
        Self::default()
    }

    /// Overrides the built-in [`PortShape`] for this port.
    pub fn with_shape(mut self, shape: PortShape) -> Self {
        self.shape = Some(shape);
        self
    }

    /// Overrides the visual port radius in world points.
    pub fn with_radius(mut self, radius: f32) -> Self {
        if radius.is_finite() && radius > 0.0 {
            self.radius = Some(radius);
        }
        self
    }

    /// Overrides the pointer hit-target diameter in world points.
    pub fn with_hit_size(mut self, hit_size: f32) -> Self {
        if hit_size.is_finite() && hit_size > 0.0 {
            self.hit_size = Some(hit_size);
        }
        self
    }

    /// Per-port shape override, if set.
    pub fn shape(&self) -> Option<PortShape> {
        self.shape
    }

    /// Per-port visual radius override in world points, if set.
    pub fn radius(&self) -> Option<f32> {
        self.radius
    }

    /// Per-port pointer hit-target diameter override in world points, if set.
    pub fn hit_size(&self) -> Option<f32> {
        self.hit_size
    }
}

/// Resolved per-port rendering state passed to custom [`NodeGraph::port_view`](super::NodeGraph::port_view)
/// renderers.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct PortRenderCtx {
    pub node_selected: bool,
    pub connecting_source: bool,
    pub keyboard_target: bool,
    pub read_only: bool,
    pub scale: f32,
    pub shape: PortShape,
    pub radius: f32,
    pub hit_size: f32,
}

/// Visual colours and metric knobs for a headless or themed [`NodeGraph`](super::NodeGraph).
///
/// [`NodeGraphLook::dark`] and [`NodeGraphLook::light`] provide crisp neutral palettes with zero
/// design-system dependency. Themed wrappers (such as `rune_kit_core::node_graph::look_from_kit`)
/// derive a [`NodeGraphLook`] from semantic theme tokens and let callers override individual
/// colours or geometry knobs via `.with_look(...)`, `.edge_width(...)`, `.port_radius(...)`, and
/// `.port_hit_size(...)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NodeGraphLook {
    pub pane_fill: Color,
    pub grid: Color,
    pub edge: Color,
    pub edge_hover: Color,
    pub edge_selected: Color,
    pub accent: Color,
    pub success: Color,
    pub warning: Color,
    pub danger: Color,
    pub info: Color,
    pub port_neutral: Color,
    pub port_ring: Color,
    pub port_active_ring: Color,
    pub marquee_fill: Color,
    pub marquee_border: Color,
    pub focus_ring: Color,
    pub focus_ring_width: f32,
    pub edge_width: f32,
    pub edge_hover_extra: f32,
    pub edge_selected_extra: f32,
    pub port_radius: f32,
    pub port_hit_size: f32,
    pub port_shape: PortShape,
}

impl Default for NodeGraphLook {
    fn default() -> Self {
        Self::dark()
    }
}

impl NodeGraphLook {
    /// Neutral dark palette suitable for standalone headless node graphs.
    pub fn dark() -> Self {
        let focus = Color::srgb(0x4c8dff);
        Self {
            pane_fill: Color::srgb(0x141518),
            grid: Color::srgb(0x2e3138).alpha(0.75),
            edge: Color::srgb(0x525763),
            edge_hover: Color::srgb(0x9ca3af),
            edge_selected: focus,
            accent: focus,
            success: Color::srgb(0x34c77b),
            warning: Color::srgb(0xe5a93c),
            danger: Color::srgb(0xf05656),
            info: Color::srgb(0x4da3ff),
            port_neutral: Color::srgb(0x9ca3af),
            port_ring: Color::srgb(0x1b1d22),
            port_active_ring: Color::srgb(0x141518),
            marquee_fill: focus.alpha(0.14),
            marquee_border: focus,
            focus_ring: focus,
            focus_ring_width: 2.0,
            edge_width: DEFAULT_EDGE_WIDTH,
            edge_hover_extra: 0.6,
            edge_selected_extra: 1.0,
            port_radius: DEFAULT_PORT_RADIUS,
            port_hit_size: DEFAULT_PORT_HIT_SIZE,
            port_shape: PortShape::Circle,
        }
    }

    /// Neutral light palette suitable for standalone headless node graphs.
    pub fn light() -> Self {
        let focus = Color::srgb(0x2563eb);
        Self {
            pane_fill: Color::srgb(0xf7f8fa),
            grid: Color::srgb(0xcbd1dc).alpha(0.75),
            edge: Color::srgb(0x9aa3b2),
            edge_hover: Color::srgb(0x4b5563),
            edge_selected: focus,
            accent: focus,
            success: Color::srgb(0x16a34a),
            warning: Color::srgb(0xd97706),
            danger: Color::srgb(0xdc2626),
            info: Color::srgb(0x2563eb),
            port_neutral: Color::srgb(0x6b7280),
            port_ring: Color::srgb(0xffffff),
            port_active_ring: Color::srgb(0xf7f8fa),
            marquee_fill: focus.alpha(0.14),
            marquee_border: focus,
            focus_ring: focus,
            focus_ring_width: 2.0,
            edge_width: DEFAULT_EDGE_WIDTH,
            edge_hover_extra: 0.6,
            edge_selected_extra: 1.0,
            port_radius: DEFAULT_PORT_RADIUS,
            port_hit_size: DEFAULT_PORT_HIT_SIZE,
            port_shape: PortShape::Circle,
        }
    }

    /// Resolves a [`PortTone`] to its resting edge stroke colour (`Neutral` maps to `self.edge`).
    pub fn edge_tone(&self, tone: PortTone) -> Color {
        match tone {
            PortTone::Neutral => self.edge,
            PortTone::Accent => self.accent,
            PortTone::Success => self.success,
            PortTone::Warning => self.warning,
            PortTone::Danger => self.danger,
            PortTone::Info => self.info,
        }
    }

    /// Resolves a [`PortTone`] to its port handle colour (`Neutral` maps to `self.port_neutral`).
    pub fn port_tone(&self, tone: PortTone) -> Color {
        match tone {
            PortTone::Neutral => self.port_neutral,
            PortTone::Accent => self.accent,
            PortTone::Success => self.success,
            PortTone::Warning => self.warning,
            PortTone::Danger => self.danger,
            PortTone::Info => self.info,
        }
    }

    /// Returns a copy with finite, in-range numeric metrics substituted for any NaN/invalid inputs.
    pub(crate) fn sanitized(mut self) -> Self {
        if !self.focus_ring_width.is_finite() || self.focus_ring_width < 0.0 {
            self.focus_ring_width = 2.0;
        }
        if !self.edge_width.is_finite() || self.edge_width <= 0.0 {
            self.edge_width = DEFAULT_EDGE_WIDTH;
        }
        if !self.edge_hover_extra.is_finite() || self.edge_hover_extra < 0.0 {
            self.edge_hover_extra = 0.6;
        }
        if !self.edge_selected_extra.is_finite() || self.edge_selected_extra < 0.0 {
            self.edge_selected_extra = 1.0;
        }
        if !self.port_radius.is_finite() || self.port_radius <= 0.0 {
            self.port_radius = DEFAULT_PORT_RADIUS;
        }
        if !self.port_hit_size.is_finite() || self.port_hit_size <= 0.0 {
            self.port_hit_size = DEFAULT_PORT_HIT_SIZE;
        }
        self
    }
}
