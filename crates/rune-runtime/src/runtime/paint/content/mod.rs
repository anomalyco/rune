//! Leaf content painting inside a box: vector shapes, images, icons and rich text.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
#[doc(hidden)] pub mod clip;
#[doc(hidden)] pub mod icon;
#[doc(hidden)] pub mod shader;
#[doc(hidden)] pub mod shape;
#[doc(hidden)] pub mod shape_patch;
#[doc(hidden)] pub mod text;
#[cfg(feature = "media")]
#[doc(hidden)] pub mod video;

#[doc(hidden)] pub use text::GradientGlyphCache;
#[doc(hidden)] pub use text::TextLeaf;

use super::*;

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct LeafBox {
    pub r: [f32; 4],
    pub r_exact: [f32; 4],
    /// Where its exact box rests against where its snapped box rests (device px), its paint
    /// containment's rounding in: Blink's text lays out from the exact place.
    pub exact_off: [f32; 2],
    pub raw_size: [f32; 2],
    /// Exact window-point top-left of this element (with scroll/transforms applied), for snapping
    /// `Shape::rect` / `Shape::rounded_rect` edges identically to child boxes.
    pub origin_pt: [f32; 2],
    /// Laid-out `[width, height]` in points (with growth-row height), passed to `El::shape_with`.
    pub shape_size: [f32; 2],
    /// Direct clockwise rotation `(angle, pivot)` in device px for a pure shape leaf that bypassed
    /// `open_turned_layer`.
    pub direct_turn: Option<(f32, [f32; 2])>,
    /// True when this leaf sits inside a non-axis-aligned turned/affine/perspective layer
    /// (`El::rotate`, `El::rotate_y`, `El::skew_xy`, `El::transform_matrix`, excluding upright GPU
    /// presence-scale layers whose `axis_aligned_scale` is `true`).
    pub rotated: bool,
    /// Inherited rigid translation in device px (scrolls, sticky shifts, growth rows, containment).
    pub rigid: [f32; 2],
    /// Effective rigid shift (device px): `rigid + rigid_corr` while gliding, `round(rigid)` at rest.
    pub rigid_shift: [f32; 2],
    /// Per-axis flag: true while an enclosing scroll viewport or growth stack is actively
    /// rigid-gliding along that axis.
    pub rigid_gliding: [bool; 2],
    /// Whether pixel snapping is active for this node.
    pub snaps: bool,
    pub radii: [f32; 4],
    pub sc: f32,
    /// Scale factor for vector shape stroke widths (`sc` normally, or the target DPI ratio
    /// `scale_ratio` under `El::non_scaling_strokes` so strokes stay in screen units).
    pub stroke_sc: f32,
    pub o: f32,
    pub draw: f32,
    pub clip: [f32; 4],
    pub fade: [f32; 4],
    pub group: f32,
    /// The nearest `El::press_color` (here or above) and how far a press on it is held.
    pub pressed: f32,
    pub press_to: Option<Color>,
    pub loop_value: Option<f32>,
    pub cover: Option<(f32, [f32; 2])>,
    pub scale_motion: ScaleMotion,
    /// The scale of the nearest still ancestor, which moving text rasterizes at.
    pub rest: f32,
    /// Resting exact box in device px where a `moving_to_one` leaf lands at scale `1.0`,
    /// shared by text, icons and shapes so resting grid alignment scales continuously to `Still`.
    pub still_exact: Option<[f32; 4]>,
    /// Resting text box in device px where a `moving_to_one` text lands at scale `1.0`, so
    /// moving glyphs rasterize at their resting baseline and subpixel phase and meet the
    /// `ScaleMotion::Still` frame without a jump.
    pub still_r: Option<[f32; 4]>,
    /// True while a `ScaleMotion::Moving` animation settles back to scale `1.0`.
    pub moving_to_one: bool,
    pub gliding: bool,
    /// True while position/size tracks are gliding (excluding pure `!unscaled` scale motion).
    pub pos_gliding: bool,
    /// Refused for rotation slot recording because the icon isolates itself or sits in a cached/turned layer.
    pub rot_in_layer: bool,
    /// Eligible to record a `LoopKind::Rotation` leaf slot for `Runtime::loop_step`.
    pub rot_eligible: bool,
    /// True during live window painting when the node is visible (`false` in `paint_at_scale` and
    /// `drag_preview` so off-window passes never mutate live `CyclePaint` slots).
    pub loop_vis: bool,
    pub caret: Option<[f32; 4]>,
    /// The rows of the screen, in pixels, where what it draws can show: its clip's, cut to the
    /// window's unless it draws into a layer turned or cached first. A long text draws its
    /// lines there and no others.
    pub shown: [f32; 2],
    /// The horizontal columns of the screen, in pixels, matching `shown`.
    pub shown_x: [f32; 2],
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
        let s = self.env.scale;
        let link_fx = self.tree.nodes[i].text().is_some().then(|| self.link_fx(i));
        let node_id = self.tree.nodes[i].id;
        let text_color = self.tree.nodes[i].vis.icon.as_ref().map(|(_, c)| *c)
            .or_else(|| self.tree.nodes[i].text().map(|sp| sp.color))
            .map(|c| self.color(node_id, P_TEXT, c));
        // A terminal's cell grid paints its rows itself (`grid.rs`).
        if let Some(g) = self.tree.nodes[i].vis.grid.as_deref() {
            let grid_s = if b.sc == 1.0 { s } else { s * b.sc };
            crate::runtime::hooks::paint_grid(&mut self.paint, node_id, self.tree.nodes[i].flow(), grid_s, g, b.r, b.r_exact, b.clip, b.fade, b.o, glyph_count, &mut self.text, &mut self.images, &mut self.instances);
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
        let group = group_lit(&self.scene, &self.tree.nodes[i], b.group);
        self.paint_box_shape_and_pixels(i, &b);
        if let (Some((ic, _)), Some(tc)) = (self.tree.nodes[i].vis.icon.clone(), text_color) {
            crate::runtime::hooks::paint_leaf_icon(self, i, &b, &ic, group, tc);
            None
        } else if self.tree.nodes[i].text_spec().is_some_and(|t| t.positioned().is_some()) {
            let text_start = self.instances.len();
            self.paint_positioned_text(i, &b, text_color, link_fx.as_ref(), sel_ranges, mark_ranges);
            Some(text_start)
        } else if self.tree.nodes[i].text().is_some() && self.tree.nodes[i].text_layout().is_some() {
            let (Some(tc), Some(lfx)) = (text_color, link_fx) else { return None };
            self.paint_leaf_text(i, &b, group, tc, lfx, sel_ranges, mark_ranges, glyph_count)
        } else {
            None
        }
    }

    fn push_icon(&mut self, inst: Instance) {
        if self.paint.paint_rank.is_some() && inst.uv[2] > 0.0 { self.paint.icon_aprons.push(apron_key(&inst)); }
        self.instances.push(inst);
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait PaintContentCoreExt {
    fn paint_content(&mut self, i: usize, b: LeafBox, sel_ranges: &[(usize, usize, usize)], mark_ranges: &[(usize, usize, usize)], glyph_count: &mut usize) -> Option<usize>;
    fn push_icon(&mut self, inst: Instance);
}
