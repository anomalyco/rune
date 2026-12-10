//! Aspect-locked multi-mode media review viewer ([`MediaViewer`], [`MediaViewerState`]) with
//! side-by-side two-up and A/B split/wipe comparison, resolution-independent normalized
//! `[0.0, 1.0]` vector annotations, and `±N` frame ghosting (onion skin / hold).
//!
//! All coordinates in [`AnnotationStroke`] are stored in normalized `[0.0, 1.0]` source-media
//! space so annotations drawn at any letterboxed window size or zoom level align identically
//! across resizes, two-up comparison panes, and 4K export frames.

mod annotation;
mod interaction;
mod machine;
mod math;
mod paint;
mod state;
mod types;
mod view;

pub use annotation::aspect_distance;
pub use annotation::distance_to_segment_aspect;
pub use annotation::erase_annotations_along_segment;
pub use annotation::evaluate_ghost_visibility;
pub use annotation::slot_matches;
pub use annotation::visible_annotations_for_frame;
pub use machine::MediaViewerEffect;
pub use machine::MediaViewerEvent;
pub use machine::MediaViewerKeyAction;
pub use machine::MediaViewerPhase;
pub use machine::decode_media_viewer_key;
pub use machine::step_media_viewer_phase;
pub use math::clamp_camera;
pub use math::compute_viewer_layout;
pub use math::displayed_media_rect;
pub use math::export_px_to_media;
pub use math::fit_aspect_rect;
pub use math::hit_test_wipe_handle;
pub use math::letterbox_bars;
pub use math::max_camera_pan;
pub use math::media_to_export_px;
pub use math::media_to_screen;
pub use math::pan_camera_by;
pub use math::pane_at_point;
pub use math::screen_to_media;
pub use math::screen_to_media_clamped;
pub use math::screen_to_wipe_position;
pub use math::zoom_camera_at;
pub use state::MediaViewerState;
pub use types::AnnotationId;
pub use types::AnnotationKind;
pub use types::AnnotationStroke;
pub use types::AnnotationTool;
pub use types::AspectRatio;
pub use types::DEFAULT_ERASER_RADIUS;
pub use types::DEFAULT_GHOST_MAX_OPACITY;
pub use types::DEFAULT_GHOST_MIN_OPACITY;
pub use types::DEFAULT_MAX_ZOOM;
pub use types::DEFAULT_MIN_ZOOM;
pub use types::DEFAULT_STROKE_WIDTH;
pub use types::DEFAULT_TWO_UP_GAP;
pub use types::DEFAULT_WIPE_HIT_SLOP;
pub use types::DEFAULT_WIPE_POSITION;
pub use types::EraseMode;
pub use types::GhostConfig;
pub use types::GhostFrameLayer;
pub use types::GhostKind;
pub use types::GhostVisibility;
pub use types::MediaRect;
pub use types::MediaSlot;
pub use types::NormPoint;
pub use types::PaneLayout;
pub use types::ViewerCamera;
pub use types::ViewerLayout;
pub use types::ViewerMode;
pub use types::WipeOrientation;
pub use view::MediaViewer;

#[cfg(test)]
mod tests;