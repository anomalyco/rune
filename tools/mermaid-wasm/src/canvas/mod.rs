//! Guest canvas module forwarding directly to `crates/rune-mermaid/src/canvas/*` without any
//! host `El` / `Transition` / `procwatch` runtime dependencies.

#[path = "../../../../crates/rune-mermaid/src/canvas/builder.rs"]
mod builder;
#[path = "../../../../crates/rune-mermaid/src/canvas/code.rs"]
pub(crate) mod code;
#[path = "../../../../crates/rune-mermaid/src/canvas/curves.rs"]
pub(crate) mod curves;
#[path = "../../../../crates/rune-mermaid/src/canvas/geometry.rs"]
mod geometry;
#[path = "../../../../crates/rune-mermaid/src/canvas/hover.rs"]
pub(crate) mod hover;
#[path = "../../../../crates/rune-mermaid/src/canvas/ink.rs"]
mod ink;
#[path = "../../../../crates/rune-mermaid/src/canvas/model.rs"]
pub(crate) mod model;
#[path = "../../../../crates/rune-mermaid/src/canvas/parts.rs"]
pub(crate) mod parts;
#[path = "../../../../crates/rune-mermaid/src/canvas/shape.rs"]
pub(crate) mod shape;
#[path = "../../../../crates/rune-mermaid/src/canvas/svg.rs"]
pub(crate) mod svg;

pub(crate) use builder::{
    Canvas, Measured, group_border, measure, measure_balanced, measure_wrap, over_color,
};
pub(crate) use geometry::{
    arc, arrowhead, bezier, contains_polygon, diamond_head, dist, ellipse, lerp, rounded_rect,
    smooth, unit,
};
pub(crate) use model::{CARD_PAD, Hover, Label, Op, Scene, TITLE_GAP, room, title_font};
