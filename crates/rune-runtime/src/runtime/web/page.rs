//! A window onto a taller document (`App::web_document`): the root lays out at its natural
//! height, as a window that fits its content does, and the frame draws the band the browser
//! scrolls through. The host sets the offset; nothing in the runtime scrolls it.
//!
//! The canvas is not a viewport-sized window fixed to the screen: it is a *band* of the document,
//! taller than the viewport by a skirt of overscan at each end, that the browser's own compositor
//! scrolls with the page. Rune draws a new band only when the viewport comes near one of its
//! edges, so a phone pans static pixels at its display's rate instead of waiting for a frame.
use super::*;

/// How close the viewport may come to the band's edge before a frame draws a new band around it.
const MARGIN: f32 = 64.0;

/// The band of a taller document the window shows rather than the whole root, and where it
/// starts in the document, in points.
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)] pub struct Page {
    /// The browser's own scroll position, in points on the device-pixel grid: negative while it
    /// rubber-bands past the top.
    pub scroll: f32,
    /// Where the canvas's texture starts in the document, in points on the same grid.
    pub top: f32,
    /// The canvas's height in points: the band of the document it covers.
    pub band: f32,
    /// How much of the band the page shows at once (the layout viewport's height, from the
    /// largest viewport so a phone's toolbar doesn't change it).
    pub view: f32,
}

impl RuntimeCore {
    /// Lay the root out at its natural height and draw the band of it the host scrolls to
    /// with [`Self::set_page_scroll`]. The viewport stays the band's size.
    #[doc(hidden)] pub fn page_mode(&mut self) {
        self.host.page.get_or_insert_default().view = self.viewport.1;
        self.host.set_fit_height(true);
        self.commit.relayout = true;
    }

    /// The document's height in points: the root's laid-out height.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[doc(hidden)] pub fn page_height(&self) -> f32 {
        self.tree.root_slot().map_or(self.viewport.1, |r| self.node_h(self.tree.node(r)).max(0.0))
    }

    /// The band's size in points: the canvas covers `band` points of the document, of which
    /// `view` are on screen at once. The host sets it from the canvas's own size. Returns whether
    /// the band moved (the next frame draws it).
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[doc(hidden)] pub fn set_band(&mut self, band: f32, view: f32) -> bool {
        let Some(mut page) = self.host.page else { return false };
        let (band, view) = (band.max(0.0), view.max(0.0));
        if page.band == band && page.view == view { return false; }
        let view_changed = page.view != view;
        page.band = band;
        page.view = view;
        let top = self.band_top_for(&page, page.scroll).unwrap_or(page.top);
        let moved = top != page.top;
        page.top = top;
        self.host.page = Some(page);
        if view_changed && self.commit.window_size_read().height {
            self.commit.relayout = true;
        }
        moved
    }

    /// Draw the band holding `y`, the browser's `scrollY` (rounded to device pixels, so text
    /// keeps its grid). `y` goes negative while a phone rubber-bands past the top: the band
    /// follows it, so the page bounces with the finger rather than stopping at the first pixel.
    /// Returns whether a frame must draw a new band; while the viewport stays inside the skirt the
    /// browser's compositor scrolls the canvas it already has and nothing is drawn.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[doc(hidden)] pub fn set_page_scroll(&mut self, y: f32) -> bool {
        let Some(page) = self.host.page else { return false };
        let y = if y.is_finite() { self.snap_band(y) } else { 0.0 };
        if y == page.scroll { return false; }
        let top = self.band_top_for(&page, y).unwrap_or(page.top);
        self.host.page = Some(Page { scroll: y, top, ..page });
        top != page.top
    }

    /// Where `page`'s band starts for a scroll position, or `None` while the viewport is
    /// comfortably inside the band already drawn. A band no taller than the viewport has no room
    /// to coast in: the canvas follows the page every frame, as a fixed viewport-sized one did.
    fn band_top_for(&self, page: &Page, scroll: f32) -> Option<f32> {
        let (view, band) = (page.view, page.band);
        if band <= view + 2.0 * MARGIN { return Some(self.snap_band(scroll)); }
        let top = page.top;
        if scroll >= top + MARGIN && scroll + view <= top + band - MARGIN { return None; }
        let want = scroll - (band - view) * 0.5;
        Some(self.snap_band(want.clamp(0.0, (self.page_height() - band).max(0.0))))
    }

    fn snap_band(&self, y: f32) -> f32 {
        let s = self.env.scale.max(1e-3);
        (y * s).round() / s
    }

    /// The browser's scroll position, in points.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[doc(hidden)] pub fn page_scroll_y(&self) -> f32 {
        self.host.page.map_or(0.0, |p| p.scroll)
    }

    /// The part of the band that is on screen: where it starts in the band's points, and how tall
    /// it is. `(0, viewport)` outside a page.
    #[doc(hidden)] pub fn page_window(&self) -> (f32, f32) {
        let Some(page) = self.host.page else { return (0.0, self.viewport.1) };
        let view = if page.view > 0.0 { page.view } else { self.viewport.1 };
        (page.scroll - page.top, view)
    }

    /// Draw a horizontal viewport at `path` scrolled `x` points from its content's left edge. A
    /// page's horizontal viewports are the browser's: it scrolls its own mirror's container and
    /// tells Rune where it went. Returns whether the content moved (the next frame draws it).
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[doc(hidden)] pub fn set_page_scroll_x(&mut self, path: &str, x: f32) -> bool {
        if self.host.page.is_none() || !x.is_finite() { return false; }
        let Some(i) = self.live(path) else { return false };
        let Some(st) = self.scroll.scrolls.get_mut(&self.tree.node(i).id) else { return false };
        let offset = f64::from(x.max(0.0)).min(st.x.max.max(0.0));
        if (st.x.offset - offset).abs() < 0.01 { return false; }
        st.x.offset = offset;
        st.x.motion = XMotion::Rest;
        st.note_source(crate::ScrollSource::Direct);
        true
    }

    /// Vertical offset (in view points, on the device-pixel grid) applied to the root subtree:
    /// `-page_offset()` in web document mode, or the resize-anchor alignment offset while a
    /// `fit_content_height` window's viewport differs from the root's fitted target height.
    #[inline]
    #[doc(hidden)] pub fn root_y_offset(&self) -> f32 {
        if self.host.page.is_some() {
            -self.page_offset()
        } else {
            self.fit_anchor_offset()
        }
    }

    /// Node `i`'s layout box `[x0, y0, x1, y1]` in window points (with [`Self::root_y_offset`]
    /// applied), for fallbacks before `paint.drawn` has populated `i`.
    #[inline]
    #[doc(hidden)] pub fn target_box_in_window(&self, i: usize) -> [f32; 4] {
        let t = self.node_target(i);
        let dy = self.root_y_offset();
        [t[0], t[1] + dy, t[2], t[3] + dy]
    }

    /// Node `i`'s layout rect `[x, y, w, h]` in window points (with [`Self::root_y_offset`]
    /// applied), for fallbacks before `paint.drawn` has populated `i`.
    #[inline]
    #[doc(hidden)] pub fn target_rect_in_window(&self, i: usize) -> [f32; 4] {
        let t = self.target_box_in_window(i);
        [t[0], t[1], t[2] - t[0], t[3] - t[1]]
    }

    /// What the root hands its subtree in the paint pass: the band's offset (in page mode) or
    /// the fitted-window anchor offset, as a rigid vertical translation.
    #[doc(hidden)] pub fn root_inh(&self) -> Inh {
        let mut inh = Inh::default();
        let dy = self.root_y_offset();
        inh.dy = dy;
        inh.scroll_rigid(1, dy);
        inh
    }

    /// The band's top down the document, in points (0 outside page mode). A mirror's document
    /// position is what a frame drew plus this.
    #[doc(hidden)] pub fn page_offset(&self) -> f32 {
        self.host.page.map_or(0.0, |p| p.top)
    }
}
