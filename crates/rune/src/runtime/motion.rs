//! Render-side motion tracks, growth rows/runs, flights, reveals, loop/timer clocks, live latches,
//! idle metering and rewind recording.
use super::*;

pub(super) mod completion;
pub(super) mod content_slide;
pub(super) mod flight_clip;
pub(super) mod flights;
pub(super) mod launches;
pub(super) mod fold_hold;
pub(super) mod growth_rows;
pub(super) mod growth_runs;
pub(super) mod idle_meter;
pub(in crate::runtime) mod landed;
pub(super) mod landing_hold;
pub(super) mod live_check;
pub(super) mod live_latch;
pub(super) mod loop_clock;
pub(super) mod motion_elements;
pub(super) mod props;
pub(super) mod reorder;
pub(super) mod reveal_phase;
pub(super) mod rewind;
mod shape_links;
pub(super) mod timer_wake;
pub(super) mod tracks;
pub(super) mod unseen_presence;

#[cfg(test)]
mod completion_tests;
#[cfg(test)]
mod shape_links_tests;
#[cfg(test)]
mod rest_within_tests;
#[cfg(test)]
mod tabular_live_text_tests;
#[cfg(test)]
mod transition_opacity_motion_tests;
