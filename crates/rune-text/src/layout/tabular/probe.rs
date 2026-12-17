//! Parley single-line layout snapshot extraction for bit-exact tabular-digit verification.

use crate::{BrokenParagraph, LineMetrics, PositionedItem};

use super::*;

/// Snapshot of one shaped single-line layout extracted from Parley for bit-exact verification.
pub(super) struct ProbeSnapshot {
    pub(super) full_width_bits: u32,
    pub(super) width_bits: u32,
    pub(super) height_bits: u32,
    pub(super) line_metrics: [u32; 12],
    pub(super) block_min: f32,
    pub(super) block_max: f32,
    pub(super) runs: Vec<RunMeta>,
    pub(super) faces: Vec<TabularFace>,
    pub(super) glyphs: Vec<GlyphSnap>,
    pub(super) clusters: Vec<ClusterSnap>,
}

#[derive(PartialEq, Eq)]
pub(super) struct RunMeta {
    pub(super) text_start: usize,
    pub(super) text_end: usize,
    pub(super) font_id: u64,
    pub(super) font_index: u32,
    pub(super) font_size_bits: u32,
    pub(super) synthesis_skew_bits: Option<u32>,
    pub(super) synthesis_embolden: bool,
    pub(super) coords: Vec<i16>,
    pub(super) offset_bits: u32,
    pub(super) baseline_bits: u32,
    pub(super) brush: u32,
}

#[derive(Clone, Copy)]
pub(super) struct GlyphSnap {
    pub(super) face: u16,
    pub(super) id: u32,
    pub(super) rel: f32,
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) advance: f32,
    pub(super) byte: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ClusterSnap {
    pub(super) start: u32,
    pub(super) end: u32,
    pub(super) advance_bits: u32,
    pub(super) visual_offset_bits: Option<u32>,
    pub(super) word_boundary: bool,
    pub(super) space_or_nbsp: bool,
}

pub(super) fn line_metrics_bits(m: &LineMetrics) -> [u32; 12] {
    let LineMetrics {
        line_height,
        baseline,
        offset,
        indent,
        advance,
        hanging_advance,
        inline_min_coord,
        inline_max_coord,
        block_min_coord,
        block_max_coord,
        content_block_min_coord,
        content_block_max_coord,
        ..
    } = *m;
    [
        line_height,
        baseline,
        offset,
        indent,
        advance,
        hanging_advance,
        inline_min_coord,
        inline_max_coord,
        block_min_coord,
        block_max_coord,
        content_block_min_coord,
        content_block_max_coord,
    ]
    .map(f32::to_bits)
}

pub(super) fn extract_snapshot(layout: &BrokenParagraph, expected_len: usize) -> Option<ProbeSnapshot> {
    if layout.len() != 1 || layout.is_rtl() || layout.inline_boxes().next().is_some() {
        return None;
    }
    let line = layout.get(0)?;
    if line.text_range() != (0..expected_len) {
        return None;
    }
    let m = line.metrics();
    let line_metrics = line_metrics_bits(&m);
    let mut runs = Vec::new();
    let mut faces = Vec::new();
    let mut glyphs = Vec::with_capacity(expected_len);
    let mut clusters = Vec::with_capacity(expected_len);
    let mut expected_byte = 0usize;

    for item in line.items() {
        let PositionedItem::GlyphRun(gr) = item else { return None };
        let run = gr.run();
        if run.is_rtl() || crate::is_hidden_size(run.font_size()) {
            return None;
        }
        let mut coords = Vec::new();
        let face = crate::atlas::glyph_emit::face_of(&gr, &mut coords);
        let synthesis = run.synthesis();
        let meta = RunMeta {
            text_start: run.text_range().start,
            text_end: run.text_range().end,
            font_id: face.font.data.id(),
            font_index: face.font.index,
            font_size_bits: face.size.to_bits(),
            synthesis_skew_bits: synthesis.skew().map(f32::to_bits),
            synthesis_embolden: synthesis.embolden(),
            coords: coords.clone(),
            offset_bits: gr.offset().to_bits(),
            baseline_bits: gr.baseline().to_bits(),
            brush: gr.span_id(),
        };
        let face_idx = u16::try_from(faces.len()).ok()?;
        runs.push(meta);
        faces.push(TabularFace { face, coords });

        // Verify strict 1-to-1 LTR cluster-to-glyph correspondence for every byte in this run.
        let mut cluster_count = 0usize;
        let mut cl_x = gr.offset() - m.inline_min_coord;
        for cl in gr.visual_clusters() {
            if cl.is_rtl() || cl.is_hard_line_break() {
                return None;
            }
            let r = cl.text_range();
            if r.start != expected_byte || r.end != expected_byte + 1 {
                return None;
            }
            if cl.glyphs().count() != 1 {
                return None;
            }
            clusters.push(ClusterSnap {
                start: r.start as u32,
                end: r.end as u32,
                advance_bits: cl.advance().to_bits(),
                visual_offset_bits: Some(cl_x.to_bits()),
                word_boundary: cl.is_word_boundary(),
                space_or_nbsp: cl.is_space_or_nbsp(),
            });
            cl_x += cl.advance();
            expected_byte += 1;
            cluster_count += 1;
        }

        let mut rel = gr.offset();
        let mut glyph_count = 0usize;
        let run_start_byte = expected_byte - cluster_count;
        for g in gr.glyphs() {
            if glyph_count >= cluster_count {
                return None;
            }
            glyphs.push(GlyphSnap {
                face: face_idx,
                id: g.id,
                rel,
                x: g.x,
                y: g.y,
                advance: g.advance,
                byte: (run_start_byte + glyph_count) as u32,
            });
            rel += g.advance;
            glyph_count += 1;
        }
        if glyph_count != cluster_count {
            return None;
        }
    }

    if expected_byte != expected_len || glyphs.len() != expected_len || clusters.len() != expected_len {
        return None;
    }

    Some(ProbeSnapshot {
        full_width_bits: layout.full_width().to_bits(),
        width_bits: layout.width().to_bits(),
        height_bits: layout.height().to_bits(),
        line_metrics,
        block_min: m.block_min_coord,
        block_max: m.block_max_coord,
        runs,
        faces,
        glyphs,
        clusters,
    })
}
