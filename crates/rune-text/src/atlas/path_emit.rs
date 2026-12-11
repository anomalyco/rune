//! Single-line glyph emission with cluster midpoints for text-on-a-path (`El::text_path`).

use super::glyph_emit::Face;
use crate::*;

/// One shaped glyph emitted for text-on-a-path placement.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct PathGlyph {
    /// Rasterized atlas or colour glyph quad positioned relative to a pen at `[0.0, 0.0]`.
    pub quad: GlyphQuad,
    /// Horizontal advance midpoint of this glyph's visual cluster along line 0 (device px, scaled
    /// by `k`).
    pub cluster_mid: f32,
    /// Glyph pen offset relative to `(cluster_mid, baseline)` in device px (scaled by `k`).
    pub pen_offset: [f32; 2],
}

impl TextSystem {
    /// Emits line 0's shaped glyphs for text-on-a-path placement and returns line 0's total
    /// horizontal advance (device px, scaled by `k`).
    ///
    /// Multi-glyph clusters (such as a base glyph plus combining marks) share the same
    /// `cluster_mid` so diacritics stay locked to their base under rotation, while runs split by
    /// colour spans align 1:1 with `glyph_run.glyphs()`.
    #[doc(hidden)]
    pub fn path_glyphs_for_layout(
        &mut self,
        layout: &Layout<Ink>,
        k: f32,
        out: &mut Vec<PathGlyph>,
    ) -> f32 {
        out.clear();
        let Some(line) = layout.get(0) else {
            return 0.0;
        };
        let m = line.metrics();
        let line_start = m.inline_min_coord + m.offset;
        let total_advance = m.advance * k;

        let mut clusters: Vec<(u32, f32)> = Vec::new();
        let mut cx = 0.0f32;
        for run in line.runs() {
            if let Some(off) = run.visual_clusters().next().and_then(|c| c.visual_offset()) {
                cx = m.inline_min_coord + off - line_start;
            }
            for cl in run.visual_clusters() {
                let adv = cl.advance();
                let mid = cx + 0.5 * adv;
                let byte = cl.text_range().start as u32;
                let count = cl.glyphs().count();
                if count > 0 {
                    clusters.resize(clusters.len() + count, (byte, mid));
                }
                cx += adv;
            }
        }

        let mut coords = std::mem::take(&mut self.coords_scratch);
        let mut scratch: Vec<GlyphQuad> = Vec::with_capacity(4);
        let mut cursor = 0usize;
        let mut gi = 0usize;
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(glyph_run) = item else {
                continue;
            };
            if crate::is_hidden_size(glyph_run.run().font_size()) {
                gi += glyph_run.glyphs().count();
                continue;
            }
            let face = Face::of(&glyph_run, &mut coords);
            let shift_x =
                crate::layout::mono_cells::center_shift_px(glyph_run.style().brush.0, face.size);
            let mark_ys = crate::layout::symbol_spacing::run_mark_y_offsets(&glyph_run);
            let mut rel = glyph_run.offset() - line_start;
            for (run_gi, g) in glyph_run.glyphs().enumerate() {
                let (cluster_byte, cl_mid) = clusters
                    .get(gi)
                    .copied()
                    .unwrap_or((0, rel + 0.5 * g.advance));
                gi += 1;
                let ink = if self.ink_spans.is_empty() {
                    0
                } else {
                    self.ink_at(cluster_byte, &mut cursor)
                };
                let gy = mark_ys
                    .as_ref()
                    .and_then(|ys| ys.get(run_gi).copied())
                    .unwrap_or(g.y);
                let pen_x = rel + g.x + shift_x;
                let pen_offset = [(pen_x - cl_mid) * k, gy * k];
                scratch.clear();
                self.push_glyph(&face, &coords, g.id, [0.0, 0.0], k, ink, cluster_byte, &mut scratch);
                for quad in scratch.drain(..) {
                    out.push(PathGlyph {
                        quad,
                        cluster_mid: cl_mid * k,
                        pen_offset,
                    });
                }
                rel += g.advance;
            }
        }
        debug_assert_eq!(gi, clusters.len());
        self.coords_scratch = coords;
        total_advance
    }
}