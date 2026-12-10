//! Pure-Rust web canvas click-through hit-region normalization, deduplication, and diffing for
//! `App::click_through_empty(true)`.
//!
//! Lives under `platform/web_math` so unit tests run on native `cargo test` against real
//! `Runtime<S>` trees and `InCanvasManager` windows/overlays.

use crate::runtime::RuntimeCore;

use super::in_canvas::InCanvasManager;

/// Maximum number of existing rects scanned for containment pruning so normalization stays
/// strictly bounded even on scenes with hundreds of hit targets.
const PRUNE_SCAN_LIMIT: usize = 64;

/// Resolves whether empty-region click-through is active for a web canvas: disabled in
/// `App::web_document` mode because the canvas IS the scrollable page itself.
#[inline]
pub(crate) const fn resolve_click_through_empty(enabled: bool, document: bool) -> bool {
    enabled && !document
}

/// Clips raw `[x0, y0, x1, y1, ...]` logical CSS-point rectangles to `viewport`, discards
/// empty/non-finite rects, and prunes duplicates or rectangles fully contained inside another
/// rectangle (up to `PRUNE_SCAN_LIMIT` rects).
pub(crate) fn normalize_rects(raw: &[f32], viewport: (f32, f32), out: &mut Vec<f32>) {
    out.clear();
    let clip = viewport.0.is_finite() && viewport.1.is_finite() && viewport.0 > 0.0 && viewport.1 > 0.0;
    for chunk in raw.chunks_exact(4) {
        let [mut x0, mut y0, mut x1, mut y1] = [chunk[0], chunk[1], chunk[2], chunk[3]];
        if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
            continue;
        }
        if clip {
            x0 = x0.max(0.0);
            y0 = y0.max(0.0);
            x1 = x1.min(viewport.0);
            y1 = y1.min(viewport.1);
        }
        if !(x0 < x1 && y0 < y1) {
            continue;
        }
        let count = out.len() / 4;
        if count <= PRUNE_SCAN_LIMIT {
            let mut covered = false;
            let mut i = 0;
            while i < out.len() {
                let [ex0, ey0, ex1, ey1] = [out[i], out[i + 1], out[i + 2], out[i + 3]];
                if ex0 <= x0 && ey0 <= y0 && ex1 >= x1 && ey1 >= y1 {
                    covered = true;
                    break;
                }
                if x0 <= ex0 && y0 <= ey0 && x1 >= ex1 && y1 >= ey1 {
                    let last = out.len() - 4;
                    if i != last {
                        out[i] = out[last];
                        out[i + 1] = out[last + 1];
                        out[i + 2] = out[last + 2];
                        out[i + 3] = out[last + 3];
                    }
                    out.truncate(last);
                    continue;
                }
                i += 4;
            }
            if covered {
                continue;
            }
        }
        out.extend_from_slice(&[x0, y0, x1, y1]);
    }
}

/// Evaluates whether canvas-local CSS point `(x, y)` hits any normalized rectangle in `rects`,
/// matching `bridge.js::clickThroughPointHits` half-open `[x0, x1) x [y0, y1)` bounds.
pub(crate) fn hit_test_rects(rects: &[f32], viewport: (f32, f32), x: f32, y: f32) -> bool {
    if !x.is_finite() || !y.is_finite() || !(viewport.0 > 0.0 && viewport.1 > 0.0) {
        return false;
    }
    if x < 0.0 || y < 0.0 || x >= viewport.0 || y >= viewport.1 {
        return false;
    }
    rects.chunks_exact(4).any(|r| x >= r[0] && y >= r[1] && x < r[2] && y < r[3])
}

/// Tracks the last click-through snapshot sent to `bridge.js::syncClickThrough` so unchanged
/// frames perform zero WASM-to-JS crossings and zero per-frame allocations.
#[derive(Default)]
pub(crate) struct ClickThroughSync {
    enabled: bool,
    sent: bool,
    capture: bool,
    rects: Vec<f32>,
    scratch: Vec<f32>,
    next: Vec<f32>,
}

impl ClickThroughSync {
    pub(crate) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            ..Self::default()
        }
    }

    #[inline]
    pub(crate) fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Recomputes `(capture, rects)` from `rt` and `in_canvas`, returning `Some((capture, rects))`
    /// only when the snapshot changed since the last sync (or on the first sync).
    pub(crate) fn sync(&mut self, rt: &RuntimeCore, in_canvas: &InCanvasManager) -> Option<(bool, &[f32])> {
        if !self.enabled {
            return None;
        }
        self.scratch.clear();
        let capture = rt.collect_web_click_through(&mut self.scratch)
            | in_canvas.collect_click_through(&mut self.scratch);
        normalize_rects(&self.scratch, rt.window_viewport(), &mut self.next);
        if self.sent && self.capture == capture && self.rects == self.next {
            return None;
        }
        self.sent = true;
        self.capture = capture;
        std::mem::swap(&mut self.rects, &mut self.next);
        Some((self.capture, &self.rects))
    }
}

#[cfg(test)]
#[path = "click_through_tests.rs"]
mod tests;
