//! Windows-specific window host pieces: CPU first-frame rendering and GPU hand-over,
//! deferred post-frame chores, occlusion look, covered redraws, swap-chain
//! waitable slots and DirectComposition video layers.

#[doc(hidden)] pub mod compositor_pace;
#[doc(hidden)] pub mod covered_draw;
#[doc(hidden)] pub mod cpu_frame;
#[doc(hidden)] pub mod handover;
#[doc(hidden)] pub mod input_pane;
#[doc(hidden)] pub mod look;
#[doc(hidden)] pub mod modal_tick;
#[doc(hidden)] pub mod post_frame;
#[doc(hidden)] pub mod post_frame_machine;
#[doc(hidden)] pub mod present_time;
#[doc(hidden)] pub mod resize_sync;
#[doc(hidden)] pub mod slot;
#[doc(hidden)] pub mod alpha;
#[cfg(feature = "media")]
#[doc(hidden)] pub mod video_layer;
