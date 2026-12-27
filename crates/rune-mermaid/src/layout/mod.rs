//! Layered (Sugiyama) graph layout, within-layer ordering, edge routing, connectors,
//! shared layered scene rendering and monotonic streaming stability.

pub(crate) mod connector;
pub(crate) mod draw;
mod fan;
pub(crate) mod grid;
pub(crate) mod layered;
mod nested;
mod order;
pub(crate) mod route;
pub(crate) mod steady;
