//! Per-run visual atom grouping and `parley::GlyphRun` cluster slicing for
//! `Runtime::frame_snapshot`.
//!
//! When Parley splits one shaped `parley::Run` across multiple
//! `parley::PositionedLayoutItem::GlyphRun` items (for example, a span changing brush/underline/
//! background without breaking shaping), each `GlyphRun` still points at the full underlying
//! `Run`. [`RunAtoms`] groups `run.visual_clusters()` into Parley's indivisible visual atoms
//! (preserving LTR and RTL ligature cluster groups) and slices strictly the clusters belonging to
//! each `GlyphRun` in lockstep with Parley's `GlyphRunIter`.

use std::ops::Range;

use crate::text::Ink;

pub(super) struct VisualAtom {
    clusters: Range<usize>,
    glyph_count: usize,
    style_index: u16,
    first_byte: usize,
}

impl VisualAtom {
    /// Start byte of the atom's leading logical cluster (the first byte of a ligature),
    /// matching GPU glyph-color resolution in `rune-text`.
    pub(super) fn first_byte(&self) -> usize {
        self.first_byte
    }

    /// Visual clusters belonging to this shaped atom.
    pub(super) fn clusters<'a, 'b>(
        &self,
        all: &'b [parley::Cluster<'a, Ink>],
    ) -> &'b [parley::Cluster<'a, Ink>] {
        &all[self.clusters.clone()]
    }
}

pub(super) struct RunAtoms<'a> {
    active_run: Option<usize>,
    clusters: Vec<parley::Cluster<'a, Ink>>,
    atoms: Vec<VisualAtom>,
    cursor: usize,
}

impl<'a> RunAtoms<'a> {
    pub(super) fn new() -> Self {
        Self {
            active_run: None,
            clusters: Vec::new(),
            atoms: Vec::new(),
            cursor: 0,
        }
    }

    pub(super) fn reset_line(&mut self) {
        self.active_run = None;
        self.clusters.clear();
        self.atoms.clear();
        self.cursor = 0;
    }

    fn load_run(&mut self, run: parley::Run<'a, Ink>) {
        self.active_run = Some(run.index());
        self.clusters.clear();
        self.atoms.clear();
        self.cursor = 0;
        self.clusters.extend(run.visual_clusters());
        let len = self.clusters.len();
        if len == 0 {
            return;
        }
        if run.is_rtl() {
            let mut start = 0usize;
            for (idx, cl) in self.clusters.iter().enumerate() {
                if !cl.is_ligature_continuation() {
                    self.atoms.push(VisualAtom {
                        clusters: start..idx + 1,
                        glyph_count: cl.glyphs().count(),
                        style_index: cl.style_index(),
                        first_byte: cl.text_range().start,
                    });
                    start = idx + 1;
                }
            }
            if start < len {
                let head = &self.clusters[start];
                self.atoms.push(VisualAtom {
                    clusters: start..len,
                    glyph_count: head.glyphs().count(),
                    style_index: head.style_index(),
                    first_byte: head.text_range().start,
                });
            }
        } else {
            let mut idx = 0usize;
            while idx < len {
                let start = idx;
                let head = &self.clusters[start];
                idx += 1;
                while idx < len && self.clusters[idx].is_ligature_continuation() {
                    idx += 1;
                }
                self.atoms.push(VisualAtom {
                    clusters: start..idx,
                    glyph_count: head.glyphs().count(),
                    style_index: head.style_index(),
                    first_byte: head.text_range().start,
                });
            }
        }
    }

    pub(super) fn slice_for(
        &mut self,
        run: parley::Run<'a, Ink>,
        gr_style_index: u16,
        gr_glyph_count: usize,
    ) -> (&[VisualAtom], &[parley::Cluster<'a, Ink>]) {
        if self.active_run != Some(run.index()) {
            self.load_run(run);
        }
        if gr_glyph_count == 0 {
            return (&[], &[]);
        }
        let mut atom_start = usize::MAX;
        let mut atom_end = 0usize;
        let mut seen_glyphs = 0usize;
        while self.cursor < self.atoms.len() {
            let atom = &self.atoms[self.cursor];
            if atom.glyph_count != 0 {
                if atom.style_index != gr_style_index {
                    break;
                }
                seen_glyphs += atom.glyph_count;
                atom_start = atom_start.min(self.cursor);
                atom_end = atom_end.max(self.cursor + 1);
                self.cursor += 1;
                if seen_glyphs >= gr_glyph_count {
                    while self.cursor < self.atoms.len()
                        && self.atoms[self.cursor].glyph_count == 0
                    {
                        self.cursor += 1;
                    }
                    break;
                }
            } else {
                self.cursor += 1;
            }
        }
        if atom_start < atom_end {
            (&self.atoms[atom_start..atom_end], &self.clusters)
        } else {
            (&[], &[])
        }
    }
}
