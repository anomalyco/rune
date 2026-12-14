//! Design-system-agnostic visual look tokens ([`NodeGraphLook`]) for [`NodeGraph`](super::NodeGraph).

use rune::Color;

use super::types::{DEFAULT_PORT_RADIUS, PortTone};

/// Default pointer hit target diameter for each port handle in world points.
pub const DEFAULT_PORT_HIT_SIZE: f32 = 18.0;

/// Default resting stroke width for edges at `1.0` zoom scale, in logical points.
pub const DEFAULT_EDGE_WIDTH: f32 = 1.75;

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
