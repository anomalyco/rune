//! Single-line glyph emission with ligature-atom midpoints for text-on-a-path (`El::text_path`).

use super::glyph_emit::Face;
use crate::*;

/// One shaped glyph emitted for text-on-a-path placement.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct PathGlyph {
    /// Rasterized atlas or colour glyph quad positioned relative to a pen at `[0.0, 0.0]`.
    pub quad: GlyphQuad,
    /// Horizontal advance midpoint of this glyph's visual ligature/cluster atom along line 0
    /// (device px, scaled by `k`).
    pub cluster_mid: f32,
    /// Glyph pen offset relative to `(cluster_mid, baseline)` in device px (scaled by `k`).
    pub pen_offset: [f32; 2],
}

#[derive(Clone, Copy, Debug)]
struct ClusterEntry {
    byte: u32,
    advance: f32,
    glyph_count: usize,
    is_ligature_continuation: bool,
}

/// Groups a run's visual clusters into complete shaped atoms (merging ligature continuations with
/// their head cluster in both LTR and RTL visual order) and appends `(head_byte, atom_midpoint)`
/// for every glyph in each atom. Returns the total advance covered by `run_clusters`.
fn group_run_atoms(
    is_rtl: bool,
    start_x: f32,
    run_clusters: &[ClusterEntry],
    out: &mut Vec<(u32, f32)>,
) -> f32 {
    let mut cx = start_x;
    if is_rtl {
        let mut start = 0usize;
        for (idx, cl) in run_clusters.iter().enumerate() {
            if !cl.is_ligature_continuation {
                let mut atom_adv = 0.0f32;
                let mut atom_glyphs = 0usize;
                for c in &run_clusters[start..=idx] {
                    atom_adv += c.advance;
                    atom_glyphs += c.glyph_count;
                }
                let mid = cx + 0.5 * atom_adv;
                if atom_glyphs > 0 {
                    out.resize(out.len() + atom_glyphs, (cl.byte, mid));
                }
                cx += atom_adv;
                start = idx + 1;
            }
        }
        if start < run_clusters.len() {
            let head = run_clusters[start];
            let mut atom_adv = 0.0f32;
            let mut atom_glyphs = 0usize;
            for c in &run_clusters[start..] {
                atom_adv += c.advance;
                atom_glyphs += c.glyph_count;
            }
            let mid = cx + 0.5 * atom_adv;
            if atom_glyphs > 0 {
                out.resize(out.len() + atom_glyphs, (head.byte, mid));
            }
            cx += atom_adv;
        }
    } else {
        let mut idx = 0usize;
        while idx < run_clusters.len() {
            let head = run_clusters[idx];
            let mut atom_adv = head.advance;
            let mut atom_glyphs = head.glyph_count;
            idx += 1;
            while idx < run_clusters.len() && run_clusters[idx].is_ligature_continuation {
                atom_adv += run_clusters[idx].advance;
                atom_glyphs += run_clusters[idx].glyph_count;
                idx += 1;
            }
            let mid = cx + 0.5 * atom_adv;
            if atom_glyphs > 0 {
                out.resize(out.len() + atom_glyphs, (head.byte, mid));
            }
            cx += atom_adv;
        }
    }
    cx - start_x
}

impl TextSystem {
    /// Emits line 0's shaped glyphs for text-on-a-path placement and returns line 0's total
    /// horizontal advance (device px, scaled by `k`).
    ///
    /// Complete visual atoms (base glyphs plus combining marks, and ligature heads merged with
    /// their LTR or RTL continuation clusters) share one `cluster_mid` so multi-glyph clusters
    /// and ligatures stay locked to one tangent along the path, while runs split by colour spans
    /// align 1:1 with `glyph_run.glyphs()`.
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
        let mut run_clusters: Vec<ClusterEntry> = Vec::new();
        let mut cx = 0.0f32;
        for run in line.runs() {
            if let Some(off) = run.visual_clusters().next().and_then(|c| c.visual_offset()) {
                cx = m.inline_min_coord + off - line_start;
            }
            run_clusters.clear();
            for cl in run.visual_clusters() {
                run_clusters.push(ClusterEntry {
                    byte: cl.text_range().start as u32,
                    advance: cl.advance(),
                    glyph_count: cl.glyphs().count(),
                    is_ligature_continuation: cl.is_ligature_continuation(),
                });
            }
            cx += group_run_atoms(run.is_rtl(), cx, &run_clusters, &mut clusters);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ltr_and_rtl_ligature_atoms_share_full_atom_midpoint() {
        // LTR: 'a' (adv 10, 1 glyph), multi-glyph ligature (head adv 8, 2 glyphs + cont adv 8, 0 glyphs), 'b' (adv 10, 1 glyph).
        let ltr = [
            ClusterEntry { byte: 0, advance: 10.0, glyph_count: 1, is_ligature_continuation: false },
            ClusterEntry { byte: 1, advance: 8.0, glyph_count: 2, is_ligature_continuation: false },
            ClusterEntry { byte: 2, advance: 8.0, glyph_count: 0, is_ligature_continuation: true },
            ClusterEntry { byte: 3, advance: 10.0, glyph_count: 1, is_ligature_continuation: false },
        ];
        let mut out = Vec::new();
        let adv = group_run_atoms(false, 4.0, &ltr, &mut out);
        assert_eq!(adv, 36.0);
        // Full ligature spans [14.0, 30.0] -> exact midpoint is 22.0 for both glyphs.
        assert_eq!(out, vec![(0, 9.0), (1, 22.0), (1, 22.0), (3, 35.0)]);

        // RTL: visual order puts ligature continuations before their head cluster.
        // 3-part RTL ligature (6 + 6 + 6 = 18 px, 2 glyphs on head byte 5) followed by a normal cluster (adv 12).
        let rtl = [
            ClusterEntry { byte: 7, advance: 6.0, glyph_count: 0, is_ligature_continuation: true },
            ClusterEntry { byte: 6, advance: 6.0, glyph_count: 0, is_ligature_continuation: true },
            ClusterEntry { byte: 5, advance: 6.0, glyph_count: 2, is_ligature_continuation: false },
            ClusterEntry { byte: 4, advance: 12.0, glyph_count: 1, is_ligature_continuation: false },
        ];
        out.clear();
        let rtl_adv = group_run_atoms(true, 0.0, &rtl, &mut out);
        assert_eq!(rtl_adv, 30.0);
        // Full RTL ligature spans [0.0, 18.0] -> exact midpoint is 9.0 (head byte 5), next cluster midpoint is 24.0.
        assert_eq!(out, vec![(5, 9.0), (5, 9.0), (4, 24.0)]);
    }

    #[test]
    fn shaped_inter_arrow_ligature_centers_on_full_ligature_advance() {
        const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
        let mut ts = TextSystem::new(&[INTER], ("Inter", "Inter"));
        let style = TextStyle::new(20.0, 400.0);
        let layout = ts.layout_rich("a->b", &[], style, 1.0, None);
        let line = layout.get(0).expect("line 0");

        let mut has_lig_cont = false;
        let mut cluster_advs = Vec::new();
        for run in line.runs() {
            for cl in run.visual_clusters() {
                if cl.is_ligature_continuation() {
                    has_lig_cont = true;
                }
                cluster_advs.push((cl.advance(), cl.is_ligature_continuation()));
            }
        }
        assert!(has_lig_cont, "Inter must shape '->' with a ligature continuation cluster");

        let mut glyphs = Vec::new();
        let total = ts.path_glyphs_for_layout(&layout, 1.0, &mut glyphs);
        assert_eq!(glyphs.len(), 3, "expected 3 shaped glyphs for 'a', '->', 'b'");

        let a_adv = cluster_advs[0].0;
        let arrow_adv: f32 = cluster_advs[1..cluster_advs.len() - 1]
            .iter()
            .map(|(a, _)| *a)
            .sum();
        let expected_arrow_mid = a_adv + 0.5 * arrow_adv;
        assert!(
            (glyphs[1].cluster_mid - expected_arrow_mid).abs() < 1e-3,
            "ligature midpoint {} must center on full atom advance {} (total={total})",
            glyphs[1].cluster_mid,
            expected_arrow_mid,
        );
    }
}