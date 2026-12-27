//! Leaf content painting inside a box: vector shapes, images, icons and rich text.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
#[doc(hidden)] pub mod clip;
mod glyph_run;
#[doc(hidden)] pub mod icon;
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod live_fill;
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod live_text;
#[doc(hidden)] pub mod shader;
#[doc(hidden)] pub mod shape;
#[doc(hidden)] pub mod shape_patch;
#[doc(hidden)] pub mod text;
#[cfg(feature = "media")]
#[doc(hidden)] pub mod video;

#[doc(hidden)] pub use text::GradientGlyphCache;
#[doc(hidden)] pub use super::state::{LeafBox, TextLeaf};

use super::*;

/// Crate-internal selection lookup view: proven-sorted slices take `O(log S)` `partition_point`,
/// while raw slices arriving through preserved `pub` entry points stay on linear `range_in`.
#[derive(Clone, Copy)]
pub(crate) enum SelRanges<'a> {
    Unsorted(&'a [(usize, usize, usize)]),
    Sorted(crate::runtime::selectable::SortedSelectionRanges<'a>),
}

impl<'a> SelRanges<'a> {
    #[inline]
    pub(crate) fn is_empty(self) -> bool {
        match self { Self::Unsorted(r) => r.is_empty(), Self::Sorted(r) => r.is_empty() }
    }

    #[inline]
    pub(crate) fn range_in(self, i: usize) -> Option<(usize, usize)> {
        match self { Self::Unsorted(r) => selectable::range_in(r, i), Self::Sorted(r) => r.range_in(i) }
    }

    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    #[inline]
    pub(crate) fn same_slice(self, raw: &[(usize, usize, usize)]) -> bool {
        let s = match self { Self::Unsorted(r) => r, Self::Sorted(r) => r.as_slice() };
        s.len() == raw.len() && (s.is_empty() || std::ptr::eq(s.as_ptr(), raw.as_ptr()))
    }
}


/// `v` (device px) on the device grid against rigid translation `c` (paint containment, scroll,
/// sticky and growth offsets): the rigid origin and the offset from it each round half up,
/// matching `pixel_snap::snap` so scrolled shapes and icons move by the same whole-pixel shift
/// as their boxes. Quantising `v - c` onto the 1/64 px grid keeps half-pixel edges stable
/// against floating-point drift at non-power-of-two scales.
#[doc(hidden)] pub fn on_grid(v: f32, c: f32, shift: f32) -> f32 {
    let round = |x: f32| (x + 0.5).floor();
    let grid = |x: f32| (x * 64.0).round() / 64.0;
    round(grid(v - c)) + shift
}

#[doc(hidden)] pub fn text_tint(n: &Node, c: Color, group: f32, press_to: Option<Color>, pressed: f32) -> Color {
    paint_tracks::press_tint(paint_tracks::group_tint(n, c, group), press_to, pressed)
}

impl PaintContentCoreExt for RuntimeCore {
    fn paint_content(
        &mut self,
        i: usize,
        b: LeafBox,
        sel_ranges: &[(usize, usize, usize)],
        mark_ranges: &[(usize, usize, usize)],
        glyph_count: &mut usize,
    ) -> Option<usize> {
        self.paint_content_inner(i, b, SelRanges::Unsorted(sel_ranges), mark_ranges, glyph_count)
    }

    fn push_icon(&mut self, inst: Instance) {
        if self.paint.paint_rank.is_some() && inst.uv[2] > 0.0 { self.paint.icon_aprons.push(apron_key(&inst)); }
        self.instances.push(inst);
    }
}

#[inline]
pub(crate) fn paint_content_with(
    core: &mut RuntimeCore,
    i: usize,
    b: LeafBox,
    sel_ranges: SelRanges<'_>,
    mark_ranges: &[(usize, usize, usize)],
    glyph_count: &mut usize,
) -> Option<usize> {
    core.paint_content_inner(i, b, sel_ranges, mark_ranges, glyph_count)
}

trait PaintContentInner {
    fn paint_content_inner(&mut self, i: usize, b: LeafBox, sel_ranges: SelRanges<'_>, mark_ranges: &[(usize, usize, usize)], glyph_count: &mut usize) -> Option<usize>;
}

impl PaintContentInner for RuntimeCore {
    fn paint_content_inner(
        &mut self,
        i: usize,
        b: LeafBox,
        sel_ranges: SelRanges<'_>,
        mark_ranges: &[(usize, usize, usize)],
        glyph_count: &mut usize,
    ) -> Option<usize> {
        self.ensure_text_layout(i);
        let s = self.env.scale;
        let link_fx = self.tree.node(i).text().is_some().then(|| self.link_fx(i));
        let node_id = self.tree.node(i).id;
        let text_color = self.tree.node(i).vis.icon.as_ref().map(|(_, c)| *c)
            .or_else(|| self.tree.node(i).text().map(|sp| sp.color))
            .map(|c| self.color(node_id, P_TEXT, c));
        // A terminal's cell grid paints its rows itself (`grid.rs`).
        if let Some(g) = self.tree.node(i).vis.grid.as_deref() {
            let grid_s = if b.sc == 1.0 { s } else { s * b.sc };
            let vis = &self.tree.node(i).vis;
            let grid_color = vis.grid_color.or(self.commit.defaults.foreground).unwrap_or(Color::WHITE);
            let caret_color = vis.grid_caret_color;
            crate::runtime::hooks::paint_grid(&mut self.paint, node_id, self.tree.node(i).flow(), grid_s, g, grid_color, caret_color, b.r, b.r_exact, b.clip, b.fade, b.o, glyph_count, &mut self.text, &mut self.images, &mut self.instances);
        }
        self.fill_visible_by_line(
            i,
            b.r,
            b.exact_off,
            b.sc,
            b.cover,
            b.scale_motion,
            b.rest,
            b.moving_to_one,
            (b.gliding || b.rigid_gliding[1]) && !b.rotated,
            b.shown,
        );
        let group = group_lit(&self.scene, self.tree.node(i), b.group);
        self.paint_box_shape_and_pixels(i, &b);
        if self.tree.node(i).vis.cold.rare_extra_get().is_some_and(|e| e.glyph_run.is_some()) {
            let run_s = if b.sc == 1.0 { s } else { s * b.sc };
            glyph_run::paint_glyph_run_cold(self, i, &b, run_s, glyph_count);
        }
        if let (Some((ic, _)), Some(tc)) = (self.tree.node(i).vis.icon.clone(), text_color) {
            crate::runtime::hooks::paint_leaf_icon(self, i, &b, &ic, group, tc);
            None
        } else if self.tree.node(i).text_spec().is_some_and(|t| t.positioned().is_some()) {
            let text_start = self.instances.len();
            match sel_ranges {
                SelRanges::Unsorted(r) => self.paint_positioned_text(i, &b, text_color, link_fx.as_ref(), r, mark_ranges),
                SelRanges::Sorted(r) => self.paint_positioned_text_sorted(i, &b, text_color, link_fx.as_ref(), r, mark_ranges),
            }
            Some(text_start)
        } else if self.tree.node(i).text().is_some() && self.tree.node(i).text_layout().is_some() {
            let (Some(tc), Some(lfx)) = (text_color, link_fx) else { return None };
            #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
            let live_text_probe = self.tree.node(i).text()
                .is_some_and(|t| t.cold.get().is_some_and(|c| c.live.is_some()))
                .then(|| (lfx.is_empty(), self.text.atlas.missed()));
            let ts = text::paint_leaf_text_with(self, i, &b, group, tc, lfx, sel_ranges, mark_ranges, glyph_count);
            #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
            if let Some((lfx_empty, missed_before)) = live_text_probe {
                live_text::maybe_record_pending_live_text(self, i, &b, group, ts, lfx_empty, missed_before, sel_ranges, mark_ranges);
            }
            ts
        } else {
            None
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintContentCoreExt {
    fn paint_content(&mut self, i: usize, b: LeafBox, sel_ranges: &[(usize, usize, usize)], mark_ranges: &[(usize, usize, usize)], glyph_count: &mut usize) -> Option<usize>;
    fn push_icon(&mut self, inst: Instance);
}
