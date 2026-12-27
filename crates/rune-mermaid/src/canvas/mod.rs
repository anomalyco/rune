//! Vector canvas, text measurement, geometry primitives and scene assembly for [`crate::render`].

#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
mod builder;
#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
pub(crate) mod code;
#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
pub(crate) mod curves;
#[cfg(feature = "ui")]
pub(crate) mod drawing;
#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
mod geometry;
#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
pub(crate) mod hover;
#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
mod ink;
pub(crate) mod model;
#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
pub(crate) mod parts;
#[cfg(feature = "ui")]
pub(crate) mod fences;
#[cfg(feature = "ui")]
mod scene;
#[cfg(feature = "ui")]
pub(crate) mod scenes;
#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
pub(crate) mod shape;
#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
pub(crate) mod svg;

#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
pub(crate) use builder::{
    Canvas, Measured, group_border, measure, measure_balanced, measure_wrap, over_color,
    with_svg_only,
};
#[cfg(all(test, not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown"))))]
pub(crate) use builder::{MAX_DASH_STEPS, expand_dashes};
#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
pub(crate) use geometry::{
    arc, arrowhead, bezier, contains_polygon, diamond_head, dist, ellipse, lerp, rounded_rect,
    smooth, unit,
};
#[cfg(any(test, feature = "ui"))]
pub(crate) use model::Label;
pub(crate) use model::{CARD_PAD, Op, Scene, TITLE_GAP, room, title_font};
