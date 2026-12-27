//! Vector canvas, text measurement, geometry primitives and scene assembly for [`crate::render`].

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod builder;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) mod code;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) mod curves;
pub(crate) mod drawing;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod geometry;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) mod hover;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod ink;
pub(crate) mod model;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) mod parts;
pub(crate) mod fences;
mod scene;
pub(crate) mod scenes;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) mod shape;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) mod svg;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) use builder::{
    Canvas, Measured, group_border, measure, measure_balanced, measure_wrap, over_color,
};
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
pub(crate) use builder::{MAX_DASH_STEPS, expand_dashes};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) use geometry::{
    arc, arrowhead, bezier, contains_polygon, diamond_head, dist, ellipse, lerp, rounded_rect,
    smooth, unit,
};
pub(crate) use model::{CARD_PAD, Label, Op, Scene, TITLE_GAP, room, title_font};
