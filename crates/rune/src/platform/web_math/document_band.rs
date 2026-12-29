//! Occlusion and band-sync decisions for `App::web_document` canvases whose `translate3d` band
//! can lag behind a same-frame browser scroll jump (for example `history.back()` followed by
//! `window.scrollTo` before the queued `scroll` event runs).
#![cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]

/// Whether a canvas has a non-empty layout box that sits wholly outside its own window's vertical
/// viewport `[0, view_h]`.
///
/// Distinguishes a stale band offset after a scroll jump from a collapsed (`display: none` / `0x0`)
/// canvas, a hidden or frozen tab, or an offscreen `<iframe>` (where the canvas still overlaps the
/// iframe's own viewport).
#[inline]
pub(crate) fn canvas_outside_own_viewport(rect_top: f64, rect_bottom: f64, view_h: f64) -> bool {
    rect_top.is_finite()
        && rect_bottom.is_finite()
        && view_h.is_finite()
        && view_h > 0.0
        && rect_bottom > rect_top
        && (rect_bottom <= 0.0 || rect_top >= view_h)
}

/// Snapshot inspected when `WindowEvent::Occluded(true)` arrives for a web canvas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DocumentOcclusionInput {
    pub(crate) document: bool,
    pub(crate) presented: bool,
    pub(crate) doc_hidden: bool,
    pub(crate) suspended: bool,
    pub(crate) already_occluded: bool,
    pub(crate) rect_top: f64,
    pub(crate) rect_bottom: f64,
    pub(crate) view_h: f64,
}

/// Whether `WindowEvent::Occluded(true)` may be a stale-band `IntersectionObserver` report on a
/// live, visible `App::web_document` page and should sample `window.scrollY` before tearing down
/// the surface and caches.
#[inline]
pub(crate) fn should_probe_document_scroll(input: DocumentOcclusionInput) -> bool {
    input.document
        && input.presented
        && !input.doc_hidden
        && !input.suspended
        && !input.already_occluded
        && canvas_outside_own_viewport(input.rect_top, input.rect_bottom, input.view_h)
}

/// Whether `WindowEvent::Occluded(true)` should be deferred in favor of a catch-up redraw after
/// applying the live `window.scrollY`.
///
/// Returns `true` only when the band actually needs to move (`scroll_moved` or the DOM canvas's
/// last `applied_band` differs from `target_band`). When the canvas is already at the clamped band
/// offset for `scrollY` (for example scrolled past the end of the Rune document or during extreme
/// overscroll), returns `false` so genuine occlusion is still honored.
#[inline]
pub(crate) fn should_defer_document_occlusion(
    scroll_moved: bool,
    applied_band: Option<f32>,
    target_band: f32,
) -> bool {
    scroll_moved || applied_band != Some(target_band)
}

/// Whether an already-occluded `App::web_document` canvas should immediately reposition its DOM
/// `transform` to `target_band` without waiting for a frame.
///
/// While occluded, no frame can acquire the unconfigured surface to call `sync_band`, so leaving a
/// stale `transform` in place would prevent `IntersectionObserver` from ever reporting the canvas
/// back in view after a scroll jump (for example while a tab was hidden).
#[inline]
pub(crate) fn should_sync_occluded_band(
    document: bool,
    presented: bool,
    occluded: bool,
    applied_band: Option<f32>,
    target_band: f32,
) -> bool {
    document && presented && occluded && applied_band != Some(target_band)
}

#[cfg(test)]
#[path = "document_band_tests.rs"]
mod tests;
