//! Bounded LRU cache of local laid-out accessibility [`Line`] slices for plain shaped
//! `TextLayout` nodes (`n.input.is_none()`, non-positioned, non-long-field).
//!
//! Avoids re-running Parley BiDi/glyph extraction and word segmentation when the same local
//! text layout is queried repeatedly across caret browsing, actions, sticky scroll updates, or
//! non-text attribute rebuilds while keeping retained heap strictly bounded (`<= 256` entries
//! and `<= 256 KiB`).

#![cfg_attr(not(feature = "text-edit"), allow(dead_code))]

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use rune_a11y::{Affine, Node as AkNode};
use rune_core::fx::FxHasher;

use super::runs::Line;
use crate::a11y::tree::{Walk, WalkFlags, rect, round};
use crate::el::TextSpec;
use crate::runtime::semantic::SemanticView;
use crate::runtime::{HashMap, Node};
use crate::text::TextLayout;

#[doc(hidden)] pub const MAX_ENTRIES: usize = 256;
#[doc(hidden)] pub const MAX_HEAP_BYTES: usize = 256 * 1024;

/// Fingerprint of a shaped `TextLayout`'s wrap dimensions and line-break geometry so in-place
/// `Rc::make_mut` rebreaks on resize invalidate cached `Line` geometry even when `tl.address()`,
/// `text_epoch`, and local origin stay unchanged.
fn layout_break_sig(tl: &TextLayout) -> u64 {
    let mut h = FxHasher::default();
    let flow = tl.view();
    (
        flow.width().to_bits(),
        flow.full_width().to_bits(),
        flow.height().to_bits(),
    )
        .hash(&mut h);
    match tl {
        TextLayout::Single(l) => {
            (0u8, l.len()).hash(&mut h);
            for line in l.lines() {
                let r = line.text_range();
                let m = line.metrics();
                (
                    r.start,
                    r.end,
                    m.offset.to_bits(),
                    m.inline_min_coord.to_bits(),
                    m.block_min_coord.to_bits(),
                    m.block_max_coord.to_bits(),
                )
                    .hash(&mut h);
            }
        }
        TextLayout::Columns(c) => {
            (
                1u8,
                c.columns.len(),
                c.col_width.to_bits(),
                c.gap_px.to_bits(),
                c.layout.len(),
            )
                .hash(&mut h);
            for line in c.layout.lines() {
                let r = line.text_range();
                let m = line.metrics();
                (
                    r.start,
                    r.end,
                    m.offset.to_bits(),
                    m.inline_min_coord.to_bits(),
                    m.block_min_coord.to_bits(),
                    m.block_max_coord.to_bits(),
                )
                    .hash(&mut h);
            }
        }
        TextLayout::Paragraphs(p) => {
            (2u8, p.id().get(), p.paragraphs.len(), p.waiting()).hash(&mut h);
        }
        TextLayout::Custom(c) => {
            (3u8, c.scale.to_bits(), c.measured.lines.len()).hash(&mut h);
            for l in &c.measured.lines {
                (
                    l.bytes.start,
                    l.bytes.end,
                    l.advance.to_bits(),
                    l.full_advance.to_bits(),
                    l.height.to_bits(),
                )
                    .hash(&mut h);
            }
        }
    }
    h.finish()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub struct LineCacheKey {
    tl_addr: usize,
    layout_break_sig: u64,
    node_id: u64,
    node_epoch: u32,
    text_epoch: u64,
    content_len: usize,
    drawn_size_bits: [u32; 2],
    origin_bits: [u32; 2],
    px_bits: u32,
    spec_extras_hash: u64,
}

impl LineCacheKey {
    #[inline]
    #[doc(hidden)] pub fn new(
        n: &Node,
        spec: &TextSpec,
        tl: &TextLayout,
        content_len: usize,
        drawn_size: [f32; 2],
        origin: [f32; 2],
        px: f32,
    ) -> Self {
        let spec_extras_hash = if !spec.by_line
            && spec.cold.pills.is_empty()
            && spec.cold.uncopied.is_empty()
            && spec.cold.a11y_replacements.is_empty()
            && spec.cold.links.is_empty()
            && !super::lang::has_span_lang(&spec.cold.span_styles)
            && (spec.redacted || !super::lang::has_marked_highlight(&spec.cold.highlights))
        {
            0
        } else {
            let mut h = FxHasher::default();
            spec.by_line.hash(&mut h);
            for p in &spec.cold.pills {
                if let Some(b) = p.bare.as_deref() {
                    (p.start, p.end, b.replace.is_some(), &b.label).hash(&mut h);
                }
            }
            spec.cold.uncopied.hash(&mut h);
            spec.cold.a11y_replacements.hash(&mut h);
            if !spec.cold.links.is_empty() {
                (spec.redacted, spec.cold.blocks.iter().any(|b| b.is_heading())).hash(&mut h);
                for l in &spec.cold.links {
                    (l.start, l.end, l.label.is_none(), l.role == "link" || l.role.is_empty()).hash(&mut h);
                }
            }
            for s in &spec.cold.span_styles { if let Some(l) = s.span_lang() { (s.start(), s.end(), l).hash(&mut h); } }
            if !spec.redacted { super::lang::hash_marked_highlights(&spec.cold.highlights, &mut h); }
            h.finish()
        };
        Self {
            tl_addr: tl.address(),
            layout_break_sig: layout_break_sig(tl),
            node_id: n.id.0,
            node_epoch: n.epoch(),
            text_epoch: n.text_epoch(),
            content_len,
            drawn_size_bits: [drawn_size[0].to_bits(), drawn_size[1].to_bits()],
            origin_bits: [origin[0].to_bits(), origin[1].to_bits()],
            px_bits: px.to_bits(),
            spec_extras_hash,
        }
    }
}

struct Entry {
    lines: Arc<[Line]>,
    bytes: usize,
    tick: u64,
}

#[derive(Default)]
#[doc(hidden)] pub struct LineCache {
    entries: HashMap<LineCacheKey, Entry>,
    heap_bytes: usize,
    tick: u64,
}

impl LineCache {
    #[inline]
    #[doc(hidden)] pub fn get(&mut self, key: &LineCacheKey) -> Option<Arc<[Line]>> {
        let entry = self.entries.get_mut(key)?;
        self.tick = self.tick.wrapping_add(1);
        entry.tick = self.tick;
        Some(Arc::clone(&entry.lines))
    }

    #[doc(hidden)] pub fn insert(&mut self, key: LineCacheKey, lines: Arc<[Line]>) {
        let bytes = entry_heap_bytes(&lines);
        if bytes > MAX_HEAP_BYTES {
            return;
        }
        if let Some(existing) = self.entries.get_mut(&key) {
            self.tick = self.tick.wrapping_add(1);
            self.heap_bytes = self.heap_bytes - existing.bytes + bytes;
            existing.lines = lines;
            existing.bytes = bytes;
            existing.tick = self.tick;
            while self.heap_bytes > MAX_HEAP_BYTES {
                if !self.evict_oldest() {
                    break;
                }
            }
            return;
        }
        while self.entries.len() >= MAX_ENTRIES
            || self.heap_bytes.saturating_add(bytes) > MAX_HEAP_BYTES
        {
            if !self.evict_oldest() {
                break;
            }
        }
        self.tick = self.tick.wrapping_add(1);
        self.heap_bytes += bytes;
        self.entries.insert(
            key,
            Entry {
                lines,
                bytes,
                tick: self.tick,
            },
        );
    }

    fn evict_oldest(&mut self) -> bool {
        let Some((&victim, _)) = self.entries.iter().min_by_key(|(_, e)| e.tick) else {
            return false;
        };
        if let Some(removed) = self.entries.remove(&victim) {
            self.heap_bytes = self.heap_bytes.saturating_sub(removed.bytes);
            true
        } else {
            false
        }
    }

    #[doc(hidden)] pub fn clear_and_shrink(&mut self) {
        self.entries.clear();
        self.entries.shrink_to(0);
        self.heap_bytes = 0;
    }

    #[inline]
    #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
        self.entries
            .capacity()
            .saturating_mul(std::mem::size_of::<(LineCacheKey, Entry)>())
            .saturating_add(self.heap_bytes)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn entry_bytes(&self) -> usize {
        self.heap_bytes
    }
}

#[inline]
fn line_heap_bytes(l: &Line) -> usize {
    l.text.as_ref().map_or(0, String::capacity)
        + l.raw_offsets
            .as_ref()
            .map_or(0, |v| v.capacity().saturating_mul(std::mem::size_of::<usize>()))
        + l.lengths.capacity()
        + l.positions.capacity().saturating_mul(std::mem::size_of::<f32>())
        + l.widths.capacity().saturating_mul(std::mem::size_of::<f32>())
        + l.word_starts.capacity()
}

#[inline]
fn entry_heap_bytes(lines: &[Line]) -> usize {
    lines
        .len()
        .saturating_mul(std::mem::size_of::<Line>())
        .saturating_add(lines.iter().map(line_heap_bytes).sum::<usize>())
}

/// Narrow fingerprint of every input read by [`super::text_nodes`] for element `i`, allowing
/// [`crate::a11y::tree::walk::build`] to reuse existing non-`lines_box` sub-node children and
/// `text_selection` when only non-text attributes on the parent element changed.
///
/// Returns `0` when `i` cannot reuse sub-nodes (secure nodes, list markers, `long_field`
/// containers, or non-selectable text with no links or named inline icons).
/// Hashes a terminal grid's visual sub-node inputs for incremental accessibility reuse.
#[doc(hidden)] pub fn grid_sub_print(
    view: SemanticView<'_>,
    i: usize,
    g: &crate::el::grid::Grid,
    w: &Walk,
) -> u64 {
    let mut h = FxHasher::default();
    1u8.hash(&mut h);
    let d = view.drawn_at(i);
    let base = [
        round(f64::from(d[0]) + w.shift[0]),
        round(f64::from(d[1]) + w.shift[1]),
    ];
    (
        base.map(f64::to_bits),
        d[3].to_bits(),
        g.cell.map(f32::to_bits),
        g.cols,
        g.rows.len(),
        g.caret,
    )
        .hash(&mut h);
    for row in &g.rows {
        (std::rc::Rc::as_ptr(row) as usize).hash(&mut h);
    }
    w.hash_clip(&mut h);
    let out = h.finish();
    if out == 0 { 1 } else { out }
}

#[doc(hidden)] pub fn hash_input_line_cache_impl(
    view: SemanticView<'_>,
    i: usize,
    input: &crate::el::InputSpec,
    h: &mut FxHasher,
) {
    let n = view.node(i);
    let e = &input.edit;
    let read_only = view.is_node_read_only(i);
    let effective_secure = view.node_is_secure(i);
    (
        e.anchor,
        e.focus,
        e.preedit().map(|p| (p.0.len(), p.1)),
        input.single_line,
        view.input_scroll(&n.path).map(f32::to_bits),
        input.geometry.as_deref().map(|g| (g.as_ptr().addr(), g.len())),
        input.spellcheck,
        read_only,
        effective_secure,
    )
        .hash(h);
    if e.has_concealed() {
        e.concealed().hash(h);
    }
    if e.has_replacements() {
        e.replacements().hash(h);
    }
    if input.spellcheck && !read_only && !effective_secure {
        input.spellcheck_skip.hash(h);
        crate::runtime::hooks::spell_revision().hash(h);
        if e.focused {
            view.spell_pause_caret(&n.path, e.range()).hash(h);
        }
        if !e.is_plain() {
            for (r, _) in e.pills() {
                (r.start, r.end).hash(h);
            }
        }
    }
}

/// Whether text element `i` emits its owned sub-nodes (`Role::TextRun`, heading blocks, inline
/// links, and named inline icons) around local origin `[0.0, 0.0]` while placing its rounded
/// parent-space origin on `Node::transform`, keeping `text_sub_print` invariant to rigid moves.
#[inline]
#[doc(hidden)] pub fn text_uses_local_origin(
    view: SemanticView<'_>,
    i: usize,
    w: &Walk,
    long_field: bool,
) -> bool {
    if w.clip.is_some()
        || w.flags.has(WalkFlags::IN_STICKY)
        || w.flags.has(WalkFlags::IN_LEAF_CONTROL)
        || w.flags.has(WalkFlags::GONE)
        || w.flags.has(WalkFlags::MODAL_GONE)
        || long_field
    {
        return false;
    }
    let n = view.node(i);
    if n.is_secure()
        || n.role() == "list-marker"
        || n.vis.grid.is_some()
        || (n.scroll.is_some() && view.has_scroll(n.id))
        || n.a11y
            .more
            .as_deref()
            .is_some_and(|m| m.proxy.omit_bounds || m.proxy.scroll_y.is_some())
        || crate::a11y::has_present_child(view, i)
    {
        return false;
    }
    super::emits_text_runs(view, i)
}

/// Re-roots a [`text_uses_local_origin`] parent `node` at `(0, 0)` with
/// `Affine::translate((base[0], base[1]))` and returns the [`Walk`] to pass into
/// `super::text_nodes` so owned sub-nodes are emitted directly around `[0.0, 0.0]`.
#[inline]
#[doc(hidden)] pub fn localize_text_node(
    view: SemanticView<'_>,
    i: usize,
    w: &Walk,
    has_sub_print: bool,
    node: &mut AkNode,
) -> Walk {
    if !has_sub_print || !text_uses_local_origin(view, i, w, false) {
        return *w;
    }
    let d = view.drawn_at(i);
    let base = [
        round(f64::from(d[0]) + w.shift[0]),
        round(f64::from(d[1]) + w.shift[1]),
    ];
    if base[0] != 0.0 || base[1] != 0.0 {
        node.set_transform(Affine::translate((base[0], base[1])));
    }
    let local_shift = [-f64::from(d[0]), -f64::from(d[1])];
    if node.bounds().is_some() {
        node.set_bounds(rect(d, local_shift));
    }
    Walk {
        shift: local_shift,
        ..*w
    }
}

#[doc(hidden)] pub fn text_sub_print(
    view: SemanticView<'_>,
    i: usize,
    w: &Walk,
    long_field: bool,
    text_content_hash: u64,
) -> u64 {
    let n = view.node(i);
    if n.is_secure() || n.role() == "list-marker" {
        return 0;
    }
    if let Some(g) = n.vis.grid.as_deref() {
        return crate::runtime::hooks::a11y_grid_sub_print(view, i, g, w);
    }
    if long_field {
        return 0;
    }
    let Some(t) = n.text_spec() else {
        return 0;
    };
    let runs = super::emits_text_runs(view, i);
    let has_links = !t.redacted && !t.cold.links.is_empty();
    let has_icons = !t.redacted
        && t.cold.pills.iter().any(|p| {
            p.bare
                .as_deref()
                .is_some_and(|b| b.replace.is_none() && b.label.is_some())
        });
    if !runs && !has_links && !has_icons {
        return 0;
    }
    let local_origin = runs && text_uses_local_origin(view, i, w, long_field);
    let mut h = FxHasher::default();
    (2u8, n.input.is_some(), runs, t.redacted, local_origin, text_content_hash).hash(&mut h);
    let d = view.drawn_at(i);
    let base = if local_origin {
        [0.0, 0.0]
    } else {
        [
            round(f64::from(d[0]) + w.shift[0]),
            round(f64::from(d[1]) + w.shift[1]),
        ]
    };
    (
        base.map(f64::to_bits),
        d[2].to_bits(),
        d[3].to_bits(),
        view.scale().to_bits(),
        view.drawn_scale().get(i).copied().unwrap_or(1.0).to_bits(),
        view.node_inset(n).map(f32::to_bits),
        n.elided.map(|e| (e.head, e.tail, e.ellipsis_len)),
    )
        .hash(&mut h);
    w.hash_clip(&mut h);
    (
        t.align as u8,
        t.wrap,
        t.justify,
        t.exact_lines,
        t.by_line,
        t.max_lines,
        t.cold.align_y as u8,
        t.cold.line_height_mode,
        t.style,
    )
        .hash(&mut h);
    n.text_layout()
        .map(|tl| (tl.address(), layout_break_sig(tl)))
        .hash(&mut h);
    if let Some(pt) = t.positioned() {
        (
            pt.id(),
            pt.view_box_size().map(|[pw, ph]| [pw.to_bits(), ph.to_bits()]),
        )
            .hash(&mut h);
    }
    t.cold.uncopied.hash(&mut h);
    t.cold.source_uncopied.hash(&mut h);
    (&t.cold.a11y_replacements, &t.cold.source_a11y_replacements).hash(&mut h);
    t.cold.blocks.hash(&mut h);
    t.cold.soft_breaks.hash(&mut h);
    if !t.redacted {
        for s in &t.cold.span_styles { if let Some(l) = s.span_lang() { (s.start(), s.end(), l).hash(&mut h); } }
        super::lang::hash_marked_highlights(&t.cold.highlights, &mut h);
    }
    for p in &t.cold.pills {
        if let Some(b) = p.bare.as_deref() {
            (p.start, p.end, b.replace.is_some(), &b.label, &b.help).hash(&mut h);
        }
    }
    if let Some(input) = n.input.as_deref() {
        crate::runtime::hooks::a11y_hash_input_line_cache(view, i, input, &mut h);
    }
    if has_links || has_icons {
        let db = view.drawn_box(i);
        if local_origin {
            let box_rel = [
                round(f64::from(db[0]) - f64::from(d[0])),
                round(f64::from(db[1]) - f64::from(d[1])),
            ];
            let box_size = [db[2] - db[0], db[3] - db[1]];
            (box_rel.map(f64::to_bits), box_size.map(f32::to_bits)).hash(&mut h);
        } else {
            let box_base = [
                round(f64::from(db[0]) + w.shift[0]),
                round(f64::from(db[1]) + w.shift[1]),
            ];
            (db.map(f32::to_bits), box_base.map(f64::to_bits)).hash(&mut h);
        }
    }
    if has_links {
        (
            t.flags.has(crate::el::TextFlags::NO_LINK_MENU),
            t.cold.on_link.is_some(),
            t.cold.on_link_secondary.is_some(),
            view.ancestor_has_secondary_press(i),
            view.node_disabled(i) || n.inert(),
            view.allowed(i),
            view.can_focus(i),
            t.cold.links.len(),
        )
            .hash(&mut h);
        for l in &t.cold.links {
            (l.start, l.end, &l.id, &l.href, l.role, &l.label).hash(&mut h);
        }
    }
    let out = h.finish();
    if out == 0 { 1 } else { out }
}
