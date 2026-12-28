//! rune-light's rendering tests on a real device, in one binary so a change to `rune` relinks one
//! test executable for them instead of four. `builtin_shaders` stays its own target: the Metal
//! shader capture runs it alone by name.

mod continuous_corners;
mod field;
mod glass;
mod polygons;
mod resolve;
mod targets;
mod unlit;
