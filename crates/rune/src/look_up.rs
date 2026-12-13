//! App-callable system Look Up ([`crate::Tx::look_up`]): native dictionary definition popovers on
//! macOS (`-[NSView showDefinitionForAttributedString:atPoint:]`) and iOS
//! (`UIReferenceLibraryViewController`), and recorded requests in headless runs and tests
//! ([`crate::Runtime::take_look_up_requests`]).

use crate::{PointerPress, PopupAnchor, SelectionMenuContext};

/// Maximum UTF-8 byte length sent across Foundation / UIKit IPC for a Look Up term.
pub(crate) const MAX_LOOK_UP_BYTES: usize = 1024;

/// Trims surrounding whitespace, rejects empty/whitespace-only terms, and caps the term to
/// [`MAX_LOOK_UP_BYTES`] on a valid UTF-8 character boundary.
pub(crate) fn sanitize_term(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let end = trimmed.floor_char_boundary(MAX_LOOK_UP_BYTES.min(trimmed.len()));
    let capped = trimmed[..end].trim_end();
    (!capped.is_empty()).then(|| capped.to_owned())
}

/// Converts a resolved Look Up anchor rectangle `[x, y, w, h]` (in logical window points) into
/// AppKit's `(baseline_origin_pt, font_size)` for `-[NSView showDefinitionForAttributedString:atPoint:]`.
///
/// For single-line boxes (`1.0 < h <= 72.0`), places the baseline at `[x, y + h * 0.8]` with
/// `font_size = h * 0.78`. For point anchors (`h <= 1.0`) or tall containers (`h > 72.0`),
/// uses `[x, y]` with `font_size = 0.0` (AppKit's default system font size).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn macos_placement(rect: [f32; 4]) -> ([f64; 2], f32) {
    let [x, y, _w, h] = rect;
    let x = if x.is_finite() { x } else { 0.0 };
    let y = if y.is_finite() { y } else { 0.0 };
    let h = if h.is_finite() && h > 0.0 { h } else { 0.0 };
    if h > 1.0 && h <= 72.0 {
        ([f64::from(x), f64::from(y + h * 0.8)], h * 0.78)
    } else {
        ([f64::from(x), f64::from(y)], 0.0)
    }
}

/// Where a system Look Up popover ([`crate::Tx::look_up`]) anchors: over an element (by key, or
/// a key path like `row-3/word`), at a point in view points, or against a rectangle `[x, y, w, h]`
/// in view points (such as [`SelectionMenuContext::anchor_rect`]).
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq)]
pub enum LookUpAnchor {
    Key(String),
    Point(f32, f32),
    Rect([f32; 4]),
}

impl From<&str> for LookUpAnchor {
    fn from(key: &str) -> Self {
        Self::Key(key.into())
    }
}

impl From<String> for LookUpAnchor {
    fn from(key: String) -> Self {
        Self::Key(key)
    }
}

impl From<&String> for LookUpAnchor {
    fn from(key: &String) -> Self {
        Self::Key(key.clone())
    }
}

impl From<(f32, f32)> for LookUpAnchor {
    fn from((x, y): (f32, f32)) -> Self {
        Self::Point(x, y)
    }
}

impl From<[f32; 2]> for LookUpAnchor {
    fn from([x, y]: [f32; 2]) -> Self {
        Self::Point(x, y)
    }
}

impl From<PointerPress> for LookUpAnchor {
    fn from(p: PointerPress) -> Self {
        Self::Point(p.x, p.y)
    }
}

impl From<[f32; 4]> for LookUpAnchor {
    fn from(rect: [f32; 4]) -> Self {
        Self::Rect(rect)
    }
}

impl From<PopupAnchor> for LookUpAnchor {
    fn from(anchor: PopupAnchor) -> Self {
        match anchor {
            PopupAnchor::Key(key) => Self::Key(key),
            PopupAnchor::Point(x, y) => Self::Point(x, y),
        }
    }
}

impl From<&SelectionMenuContext> for LookUpAnchor {
    fn from(ctx: &SelectionMenuContext) -> Self {
        Self::Rect(ctx.anchor_rect())
    }
}

/// Internal transaction entry queued by [`crate::Tx::look_up`] before anchor resolution.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PendingLookUp {
    pub(crate) term: String,
    pub(crate) anchor: LookUpAnchor,
}

/// A system Look Up request queued by [`crate::Tx::look_up`], presented natively on macOS and iOS
/// or recorded in headless runs and tests for [`crate::Runtime::take_look_up_requests`].
#[derive(Clone, Debug, PartialEq)]
pub struct LookUpRequest {
    term: String,
    anchor: LookUpAnchor,
    rect: Option<[f32; 4]>,
}

impl LookUpRequest {
    pub(crate) fn new(term: String, anchor: LookUpAnchor, rect: Option<[f32; 4]>) -> Self {
        Self { term, anchor, rect }
    }

    /// Trimmed, UTF-8-bounded term to look up (capped at 1024 bytes).
    pub fn term(&self) -> &str {
        &self.term
    }

    /// Original anchor passed to [`crate::Tx::look_up`].
    pub fn anchor(&self) -> &LookUpAnchor {
        &self.anchor
    }

    /// Resolved anchor rectangle `[x, y, w, h]` in window points (after zoom), or `None` when a
    /// [`LookUpAnchor::Key`] target was not mounted or coordinates were non-finite.
    pub fn rect(&self) -> Option<[f32; 4]> {
        self.rect
    }
}

impl crate::Tx {
    /// Opens the system Look Up dictionary popover for `term` anchored at `anchor` once this
    /// handler's frame finishes.
    ///
    /// - **macOS**: presents the native Look Up dictionary popover
    ///   (`-[NSView showDefinitionForAttributedString:atPoint:]`).
    /// - **iOS**: presents `UIReferenceLibraryViewController` (anchored as a popover on iPad).
    /// - **Other live hosts**: no-op.
    /// - **Headless runs and tests**: records the request for
    ///   [`crate::Runtime::take_look_up_requests`].
    ///
    /// Leading and trailing whitespace is trimmed, empty or whitespace-only terms are ignored, and
    /// terms longer than 1024 UTF-8 bytes are capped on a character boundary.
    pub fn look_up(&mut self, term: impl AsRef<str>, anchor: impl Into<LookUpAnchor>) {
        let Some(term) = sanitize_term(term.as_ref()) else {
            return;
        };
        self.cold_mut().look_ups.push(PendingLookUp {
            term,
            anchor: anchor.into(),
        });
    }
}

impl crate::runtime::RuntimeCore {
    pub(crate) fn resolve_look_up_anchor(&self, anchor: &LookUpAnchor) -> Option<[f32; 4]> {
        let view_rect = match anchor {
            LookUpAnchor::Key(key) => self.anchor_rect(key)?,
            &LookUpAnchor::Point(x, y) => {
                if !x.is_finite() || !y.is_finite() {
                    return None;
                }
                [x, y, 0.0, 0.0]
            }
            &LookUpAnchor::Rect([x, y, w, h]) => {
                if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() {
                    return None;
                }
                [x, y, w.max(0.0), h.max(0.0)]
            }
        };
        Some(self.to_window(view_rect))
    }

    pub(crate) fn queue_look_ups(&mut self, pending: Vec<PendingLookUp>) {
        if pending.is_empty() || crate::compose::offscreen_dialogs_suppressed() {
            return;
        }
        // Drain and discard on non-Apple live hosts so the queue never grows unboundedly.
        if self.host.open_urls_natively && !cfg!(any(target_os = "macos", target_os = "ios")) {
            return;
        }
        for item in pending {
            let rect = self.resolve_look_up_anchor(&item.anchor);
            self.host
                .push_look_up_request(LookUpRequest::new(item.term, item.anchor, rect));
        }
    }
}

#[cfg(test)]
#[path = "look_up_tests.rs"]
mod tests;