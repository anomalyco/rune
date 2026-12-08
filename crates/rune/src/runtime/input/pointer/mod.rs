//! Pointer press, drag, drag-out, cursor and wheel/fling input entry.

use super::*;

pub(in crate::runtime) mod claim;
mod cursor;
mod drag;
mod map;
mod press;
pub(in crate::runtime) mod velocity;
mod wheel;

/// How far (points, per axis) a click may travel and still pair into a double click.
pub(in crate::runtime) const CLICK_SLOP: f32 = 4.0;

#[cfg(test)]
mod control_click_presses_tests;
#[cfg(test)]
mod map_tests;
