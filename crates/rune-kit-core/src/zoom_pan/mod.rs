//! Zooming and panning any content (a tree, a diagram, a chart) in a pane: [`ZoomPan`] holds
//! the view and [`Canvas`] draws the content in it with the gestures wired.
//!
//! The content lays out at its own size and draws scaled with [`El::scale`](rune::El::scale)
//! about its top-left. Until a hand touches it the view fits the content to the pane, and fits
//! again when the pane resizes; once the user pans or zooms, a resize keeps their view. A drag on
//! the background pans, Ctrl or ⌘ + wheel (or a pinch) zooms about the pointer, a plain wheel
//! pans content that overflows, a double-click fits, and with the pane focused `+`/`=` and `-`
//! step by √2 about the middle while `0` fits (bare or with ⌘/Ctrl).
//!
//! Hit testing inside the content follows the drawn rects, so a button in a zoomed tree takes
//! its press as it is drawn. Pointer coordinates the app gets in the pane's points (from a
//! handler on the pane, or from [`Drag`](rune::Drag) on it) map into the content's own layout
//! points with [`ZoomPan::to_content`], and back with [`ZoomPan::to_viewport`].
//!
//! Every change lands at once (`Tx::instant`). The pan draws as a live offset, so a drag or a
//! wheel that pans a held view moves it without building the view again (`Tx::live_only`): a
//! view that draws at [`ZoomPan::content_rect`] or [`ZoomPan::to_viewport`] outside the canvas
//! sees such a pan at its next build.
//!
//! Reusable headless state, transform geometry, bounded/unbounded bounds policy, gesture state
//! machine, and event wiring are defined in [`rune_headless::zoom_pan`] and re-exported here.

mod canvas;

pub use canvas::Canvas;
pub use rune_headless::zoom_pan::{
    CanvasBounds, DEFAULT_MAX_SCALE, DEFAULT_MIN_SCALE, DRAG_THRESHOLD, WheelMode, ZOOM_STEP,
    ZoomPan, ZoomPanEffect, ZoomPanEvent, ZoomPanGeom, ZoomPanGesture, ZoomPanKeyAction,
    ZoomPanView, bind_canvas, bind_canvas_with_wheel_mode, clamp_axis, decode_zoom_pan_key,
    magnify_zoom_factor, step_gesture, step_gesture_with_threshold, wheel_zoom_factor,
};

#[cfg(test)]
mod tests;