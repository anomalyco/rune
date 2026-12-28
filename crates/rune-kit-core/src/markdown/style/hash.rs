//! [`std::hash::Hash`] implementation for [`MarkdownStyle`].

use crate::markdown::memo::{HashFmt, PairHasher};

use super::*;

const HASH_BUF_LEN: usize = 128;

#[inline]
pub(in crate::markdown) fn f32_bits(x: f32) -> u32 {
    if x == 0.0 { 0 } else { x.to_bits() }
}

/// Stack-buffered adapter over [`PairHasher`].
///
/// `PairHasher` forwards every integer write as its native-endian bytes into two independent
/// SipHash-1-3 lanes, so coalescing writes through a 128-byte scratch buffer produces the exact
/// same 128-bit digest while avoiding repeated per-field SipHash dispatch and `dyn Hasher` calls.
struct BufPairHasher {
    buf: [u8; HASH_BUF_LEN],
    len: usize,
    inner: PairHasher,
}

impl BufPairHasher {
    #[inline]
    fn new() -> Self {
        Self { buf: [0; HASH_BUF_LEN], len: 0, inner: PairHasher::new() }
    }

    #[inline(never)]
    fn flush(&mut self) {
        if self.len > 0 {
            self.inner.write(&self.buf[..self.len]);
            self.len = 0;
        }
    }

    #[inline]
    fn finish128(mut self) -> (u64, u64) {
        self.flush();
        self.inner.finish128()
    }
}

impl std::hash::Hasher for BufPairHasher {
    #[inline]
    fn finish(&self) -> u64 {
        assert_eq!(self.len, 0, "BufPairHasher::finish called with buffered bytes; use finish128");
        self.inner.finish()
    }

    #[inline(never)]
    fn write(&mut self, bytes: &[u8]) {
        let avail = self.buf.len() - self.len;
        if bytes.len() <= avail {
            let end = self.len + bytes.len();
            self.buf[self.len..end].copy_from_slice(bytes);
            self.len = end;
            return;
        }
        self.flush();
        if bytes.len() >= self.buf.len() {
            self.inner.write(bytes);
        } else {
            self.buf[..bytes.len()].copy_from_slice(bytes);
            self.len = bytes.len();
        }
    }

    #[inline(never)]
    fn write_u8(&mut self, i: u8) {
        if self.len == self.buf.len() {
            self.flush();
        }
        self.buf[self.len] = i;
        self.len += 1;
    }

    #[inline(never)]
    fn write_u16(&mut self, i: u16) {
        self.write(&i.to_ne_bytes());
    }

    #[inline(never)]
    fn write_u32(&mut self, i: u32) {
        if self.len > self.buf.len() - 4 {
            self.flush();
        }
        let end = self.len + 4;
        self.buf[self.len..end].copy_from_slice(&i.to_ne_bytes());
        self.len = end;
    }

    #[inline(never)]
    fn write_u64(&mut self, i: u64) {
        self.write(&i.to_ne_bytes());
    }

    #[inline(never)]
    fn write_usize(&mut self, i: usize) {
        self.write(&i.to_ne_bytes());
    }
}

#[inline(never)]
fn hash_color(c: &Color, state: &mut BufPairHasher) {
    c.hash(state);
}

#[inline(never)]
fn hash_opt_color(c: &Option<Color>, state: &mut BufPairHasher) {
    match c {
        None => state.write_u8(0),
        Some(c) => {
            state.write_u8(1);
            hash_color(c, state);
        }
    }
}

#[inline(never)]
fn hash_opt_color_f32(v: &Option<(Color, f32)>, state: &mut BufPairHasher) {
    match v {
        None => state.write_u8(0),
        Some((c, x)) => {
            state.write_u8(1);
            hash_color(c, state);
            state.write_u32(f32_bits(*x));
        }
    }
}

#[inline(never)]
fn hash_f32s(vals: &[f32], state: &mut BufPairHasher) {
    for &x in vals {
        state.write_u32(f32_bits(x));
    }
}

#[inline(never)]
fn hash_f32_pairs(pairs: &[[f32; 2]], state: &mut BufPairHasher) {
    for pair in pairs {
        hash_f32s(pair, state);
    }
}

#[inline(never)]
fn hash_opt_f32(v: Option<f32>, state: &mut BufPairHasher) {
    match v {
        None => state.write_u8(0),
        Some(x) => {
            state.write_u8(1);
            state.write_u32(f32_bits(x));
        }
    }
}

#[inline(never)]
fn hash_opt_f32x2(v: Option<[f32; 2]>, state: &mut BufPairHasher) {
    match v {
        None => state.write_u8(0),
        Some(pair) => {
            state.write_u8(1);
            hash_f32s(&pair, state);
        }
    }
}

#[inline(never)]
fn hash_text_style(t: &TextStyle, state: &mut BufPairHasher) {
    t.hash(state);
}

#[inline(never)]
fn hash_opt_anim_pair(pair: &Option<(Anim, Anim)>, state: &mut BufPairHasher) {
    crate::tokens::kit::hash_anim_pair(*pair, state);
}

#[cold]
#[inline(never)]
fn hash_table_body(body: &TableBody, state: &mut BufPairHasher) {
    let TableBody { fill, radius, shadows } = body;
    state.write_u8(1);
    hash_color(fill, state);
    state.write_u32(f32_bits(*radius));
    state.write_usize(shadows.len());
    for rune::Shadow { x, y, blur, spread, color, inset } in shadows {
        hash_f32s(&[*x, *y, *blur, *spread], state);
        hash_color(color, state);
        state.write_u8(u8::from(*inset));
    }
}

/// `ScrollBarStyle`'s fields are `pub(super)` to `crate::scroll_bar` and do not implement `Hash`,
/// so hash its `Debug` representation through the already-monomorphized `HashFmt<'_, PairHasher>`
/// adapter after flushing buffered bytes.
#[cold]
#[inline(never)]
fn hash_code_bar(bar: &crate::ScrollBarStyle, state: &mut BufPairHasher) {
    state.flush();
    std::fmt::write(&mut HashFmt(&mut state.inner), format_args!("{bar:?}")).ok();
}

#[inline]
pub(in crate::markdown) fn cached_digest(s: &MarkdownStyle) -> (u64, u64) {
    *s.cached_digest.get_or_init(|| hash_style_pair(s))
}

#[inline]
pub(in crate::markdown) fn hash_style(s: &MarkdownStyle, include_text_width: bool, state: &mut impl std::hash::Hasher) {
    let (d0, d1) = cached_digest(s);
    state.write_u64(d0);
    state.write_u64(d1);
    if include_text_width {
        s.text_width.map(f32_bits).hash(state);
    }
}

#[inline(never)]
fn hash_style_pair(s: &MarkdownStyle) -> (u64, u64) {
    let mut hasher = BufPairHasher::new();
    let state = &mut hasher;
    let MarkdownStyle {
        text,
        muted,
        accent,
        link_underline,
        code_bg,
        inline_code_text,
        code_block_fill,
        code_block_border,
        quote_rule,
        alert_colors,
        quote,
        rule,
        body,
        headings,
        heading_color,
        heading_level_colors,
        heading_rule,
        lead_heading_margin,
        list_item_line_height,
        linked_code_chip,
        code_block,
        code_text,
        plain_code_text,
        shell,
        link_hover,
        list_outside,
        list_marker_shapes,
        list_nested,
        list_nested_margin,
        table_align,
        inline_code_scale,
        inline_code_weight,
        inline_code_pad,
        inline_code_keep_hyphens,
        shortcut_keycaps,
        shortcut_border,
        code_block_pad,
        code_block_radius,
        list_indent,
        list_gap,
        strong_weight,
        strong_color,
        emphasis_color,
        list_bullet_color,
        list_number_color,
        table_outline,
        table_rule,
        table_col_rule,
        table_row_hover,
        hover_motion,
        table_shrink,
        table_bleed,
        table_head_fill,
        table_head_text,
        table_head_rule,
        table_head_weight,
        table_min_column,
        table_tabular,
        table_font,
        table_pad,
        table_flush_left,
        table_frame,
        table_body,
        table_head_pad,
        table_full_width,
        table_radius,
        paragraph_margin,
        heading_margin,
        image_margin,
        table_margin,
        code_margin,
        block_margin,
        table_bar,
        code_bar,
        text_width: _,
        prose_width,
        prose_center,
        prose_center_wide_blocks,
        prose_text_width,
        table_hang_text,
        wide_fade,
        table_fade,
        math_scale,
        link_icon,
        diff_add,
        diff_remove,
        diff_add_text,
        diff_remove_text,
        diff_hues,
        diff_hunk,
        text_floor,
        syntax,
        highlight,
        selection,
        highlight_bg,
        highlight_fg,
        highlight_ring,
        highlight_current_bg,
        highlight_current_fg,
        highlight_current_ring,
        task,
        diagram,
        #[cfg(feature = "mermaid")]
        diagram_flowchart,
        cached_digest: _,
    } = s;
    let QuoteLook { width: quote_width, pad: quote_pad, text: quote_text } = quote;
    let TaskPaint {
        fill_on,
        border_on,
        border_off,
        fill_off,
        hover: task_hover,
        focus_ring,
        mark,
        check,
        radius: task_radius,
        motion,
        hover_motion: task_hover_motion,
        size: task_size,
        left: task_left,
        top: task_top,
        active,
    } = task;
    let DiagramPaint {
        text: diag_text,
        muted: diag_muted,
        surface,
        surface_border,
        node_fill,
        node_border,
        line,
        cluster_fill,
        note_fill,
        note_border,
        font: diag_font,
        max_width,
        min_scale,
        max_items,
        hover: diag_hover,
        hover_neighbours,
    } = diagram;

    for c in [
        text, muted, accent, link_underline, code_bg, code_block_fill, code_block_border, quote_rule, rule,
        table_rule, table_head_fill, table_head_text, diff_add, diff_remove, diff_add_text, diff_remove_text,
        &diff_hues[0], &diff_hues[1], &alert_colors[0], &alert_colors[1], &alert_colors[2], &alert_colors[3], &alert_colors[4], diff_hunk, selection, highlight_bg, highlight_current_bg, fill_on, border_on,
        border_off, fill_off, task_hover, focus_ring, mark, diag_text, diag_muted, surface, surface_border, node_fill,
        node_border, line, cluster_fill, note_fill, note_border, diag_hover,
    ] {
        hash_color(c, state);
    }
    for c in [
        inline_code_text, quote_text, heading_color, code_text, plain_code_text, link_hover, shortcut_border,
        strong_color, emphasis_color, list_bullet_color, list_number_color, table_outline, table_col_rule,
        table_row_hover, table_head_rule, highlight_fg, highlight_current_fg,
    ] {
        hash_opt_color(c, state);
    }
    for c in heading_level_colors {
        hash_opt_color(c, state);
    }
    for r in heading_rule {
        hash_opt_color_f32(r, state);
    }
    hash_opt_color_f32(highlight_ring, state);
    hash_opt_color_f32(highlight_current_ring, state);

    hash_text_style(body, state);
    for h in headings {
        hash_text_style(h, state);
    }
    hash_text_style(code_block, state);
    match table_font {
        None => state.write_u8(0),
        Some(font) => {
            state.write_u8(1);
            hash_text_style(font, state);
        }
    }
    hash_text_style(diag_font, state);

    state.write(&[
        u8::from(*lead_heading_margin),
        u8::from(*list_outside),
        u8::from(*table_align),
        u8::from(*inline_code_keep_hyphens),
        u8::from(*shortcut_keycaps),
        u8::from(*table_tabular),
        u8::from(*table_flush_left),
        u8::from(*table_full_width),
        u8::from(*prose_center),
        u8::from(*prose_center_wide_blocks),
        u8::from(*table_hang_text),
        u8::from(*highlight),
        u8::from(*hover_neighbours),
    ]);
    list_marker_shapes.hash(state);
    table_shrink.hash(state);
    table_bleed.hash(state);
    shell.hash(state);
    syntax.hash(state);
    state.write_usize(std::ptr::from_ref(*check).addr());
    state.write_usize(*max_items);

    hash_f32s(
        &[
            *quote_width, *quote_pad, *inline_code_scale, *inline_code_weight, *inline_code_pad,
            code_block_pad[0], code_block_pad[1], *code_block_radius, *table_radius, *list_indent, *list_gap,
            *strong_weight, *table_min_column, table_pad[0], table_pad[1], *wide_fade, *table_fade, *math_scale,
            *text_floor, *task_radius, motion.duration, motion.bounce, *task_size, *max_width, *min_scale,
        ],
        state,
    );
    hash_f32_pairs(&[*paragraph_margin, *image_margin, *table_margin, *code_margin, *list_nested_margin], state);
    hash_f32_pairs(heading_margin, state);
    hash_f32_pairs(block_margin, state);

    for v in [*list_item_line_height, *table_head_weight, *prose_width, *prose_text_width, *task_left, *task_top] {
        hash_opt_f32(v, state);
    }
    for v in [*list_nested, *table_head_pad, *link_icon] {
        hash_opt_f32x2(v, state);
    }

    match linked_code_chip {
        None => state.write_u8(0),
        Some(LinkedCodeChip { fill, vpad, radius }) => {
            state.write_u8(1);
            hash_color(fill, state);
            hash_f32s(&[*vpad, *radius], state);
        }
    }
    match table_frame {
        None => state.write_u8(0),
        Some(TableFrame { fill, ring, pad }) => {
            state.write_u8(1);
            hash_color(fill, state);
            hash_color(ring, state);
            state.write_u32(f32_bits(*pad));
        }
    }
    match table_bar {
        None => state.write_u8(0),
        Some([a, b]) => {
            state.write_u8(1);
            hash_color(a, state);
            hash_color(b, state);
        }
    }
    match code_bar {
        None => state.write_u8(0),
        Some(bar) => {
            state.write_u8(1);
            hash_code_bar(bar, state);
        }
    }
    match table_body {
        None => state.write_u8(0),
        Some(tb) => hash_table_body(tb, state),
    }
    match active {
        None => state.write_u8(0),
        Some(a) => {
            state.write_u8(1);
            a.mark.hash(state);
            hash_color(&a.ink, state);
            hash_color(&a.fill, state);
            hash_color(&a.border, state);
        }
    }
    hash_opt_anim_pair(hover_motion, state);
    hash_opt_anim_pair(task_hover_motion, state);
    #[cfg(feature = "mermaid")]
    diagram_flowchart.hash(state);

    hasher.finish128()
}

impl std::hash::Hash for MarkdownStyle {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        hash_style(self, true, state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digest_of(s: &MarkdownStyle, include_text_width: bool) -> (u64, u64) {
        let mut h = PairHasher::new();
        hash_style(s, include_text_width, &mut h);
        h.finish128()
    }

    fn assert_invalidates(
        base: &MarkdownStyle,
        base_digest: (u64, u64),
        label: &str,
        f: impl Fn(MarkdownStyle) -> MarkdownStyle,
    ) {
        let mutated = f(base.clone());
        assert!(mutated.cached_digest.get().is_none(), "{label} must clear cached_digest");
        let fresh = f(MarkdownStyle::neutral(true));
        let got = digest_of(&mutated, true);
        assert_eq!(got, digest_of(&fresh, true), "{label} must match freshly built digest");
        assert_ne!(got, base_digest, "{label} must change digest");
    }

    #[test]
    fn buf_pair_hasher_matches_pair_hasher_across_writes_and_boundaries() {
        fn feed<H: std::hash::Hasher>(h: &mut H) {
            h.write_u8(0x5a);
            h.write_u16(0x1234);
            h.write_u32(0x1234_5678);
            h.write_u64(0x0123_4567_89ab_cdef);
            h.write_usize(0x42);
            "ab".hash(h);
            "c".hash(h);
            h.write(&[0x11u8; 100]);
            h.write_u32(0xdead_beef);
            h.write(&[0x44u8; 122]);
            h.write_u32(0xcafe_babe);
            h.write(&[0x55u8; 124]);
            h.write_u8(0x7f);
            h.write(&[0x22u8; HASH_BUF_LEN]);
            h.write(&[0x33u8; HASH_BUF_LEN * 2 + 44]);
            h.write(&[]);
            h.write_u8(0xff);
        }
        let mut buffered = BufPairHasher::new();
        feed(&mut buffered);
        let mut direct = PairHasher::new();
        feed(&mut direct);
        assert_eq!(buffered.finish128(), direct.finish128());

        let mut split_a = BufPairHasher::new();
        "ab".hash(&mut split_a);
        "c".hash(&mut split_a);
        let mut split_b = BufPairHasher::new();
        "a".hash(&mut split_b);
        "bc".hash(&mut split_b);
        assert_ne!(split_a.finish128(), split_b.finish128());
    }

    #[test]
    fn cached_digest_populates_clones_and_invalidates_on_builders() {
        fn assert_traits<T: Clone + std::fmt::Debug + Send + Sync>() {}
        assert_traits::<MarkdownStyle>();

        let base = MarkdownStyle::neutral(true);
        assert!(base.cached_digest.get().is_none());
        let base_false = digest_of(&base, false);
        assert_eq!(base_false, digest_of(&base, false));
        let cached = base.cached_digest.get().copied();
        assert!(cached.is_some());

        let cloned = base.clone();
        assert_eq!(cloned.cached_digest.get().copied(), cached);
        let base_true = digest_of(&base, true);
        assert_eq!(base_true, digest_of(&cloned, true));

        let mut ha = std::collections::hash_map::DefaultHasher::new();
        let mut hb = std::collections::hash_map::DefaultHasher::new();
        base.hash(&mut ha);
        MarkdownStyle::neutral(true).hash(&mut hb);
        assert_eq!(ha.finish(), hb.finish());

        let c1 = Color { r: 0.9, g: 0.2, b: 0.1, a: 1.0 };
        let c2 = Color { r: 0.1, g: 0.5, b: 0.9, a: 1.0 };
        let body = base.body_text_style();
        let kit = Kit::neutral(true);

        // One builder per `style_setters!` arm.
        assert_invalidates(&base, base_true, "text", |s| s.text(c1));
        assert_invalidates(&base, base_true, "heading_color", |s| s.heading_color(c1));
        assert_invalidates(&base, base_true, "emphasis_color", |s| s.emphasis_color(c1));
        assert_invalidates(&base, base_true, "list_bullet_color", |s| s.list_bullet_color(c1));
        assert_invalidates(&base, base_true, "list_number_color", |s| s.list_number_color(c1));
        assert_invalidates(&base, base_true, "code_block_radius", |s| s.code_block_radius(2.0));
        assert_invalidates(&base, base_true, "prose_width", |s| s.prose_width(420.0));
        assert_invalidates(&base, base_true, "prose_center_wide_blocks", |s| s.prose_center_wide_blocks(true));
        assert_invalidates(&base, base_true, "prose_text_width", |s| s.prose_text_width(420.0));
        assert_invalidates(&base, base_true, "inline_code_keep_hyphens", |s| s.inline_code_keep_hyphens(true));
        assert_invalidates(&base, base_true, "paragraph_margin", |s| s.paragraph_margin(4.0, 18.0));
        assert_invalidates(&base, base_true, "diff", |s| s.diff(c1, c2));
        assert_invalidates(&base, base_true, "diagram", |s| s.diagram(c1, c2, c1));
        assert_invalidates(&base, base_true, "shell_code", |s| s.shell_code(c1, c2, c1));

        // Non-macro builders in `style/builders.rs`.
        assert_invalidates(&base, base_true, "link", |s| s.link(c1));
        assert_invalidates(&base, base_true, "list", |s| s.list(24.0, 6.0));
        assert_invalidates(&base, base_true, "inline_code_font", |s| s.inline_code_font(0.85, 500.0));
        assert_invalidates(&base, base_true, "strong_weight", |s| s.strong_weight(500.0));
        assert_invalidates(&base, base_true, "diagram_max_width", |s| s.diagram_max_width(400.0));
        assert_invalidates(&base, base_true, "diagram_min_scale", |s| s.diagram_min_scale(0.5));
        assert_invalidates(&base, base_true, "quote", |s| s.quote(c1, 3.0, 8.0, c2));
        assert_invalidates(&base, base_true, "heading_level_color", |s| s.heading_level_color(1, c1));
        assert_invalidates(&base, base_true, "heading_rule", |s| s.heading_rule(1, c1, 4.0));
        assert_invalidates(&base, base_true, "heading_font", |s| s.heading_font(1, body));
        assert_invalidates(&base, base_true, "heading_margin", |s| s.heading_margin(1, 10.0, 4.0));
        assert_invalidates(&base, base_true, "diff_text_tint", |s| s.diff_text_tint(0.5));
        assert_invalidates(&base, base_true, "syntax", |s| s.syntax(Syntax::Keyword, c1));
        let bar = crate::ScrollBarStyle::neutral(true).always_visible();
        assert_invalidates(&base, base_true, "code_scroll_bar", |s| s.code_scroll_bar(bar));
        assert_ne!(
            digest_of(&base.clone().code_scroll_bar(bar), true),
            digest_of(&base.clone().code_scroll_bar(bar.thumb(c1)), true),
            "code_scroll_bar thumb change must change digest",
        );
        #[cfg(feature = "mermaid")]
        {
            let geom = rune_mermaid::FlowchartGeometry::default().rect_min_size([140.0, 32.0]);
            assert_invalidates(&base, base_true, "diagram_flowchart_geometry", |s| {
                s.diagram_flowchart_geometry(geom)
            });
        }

        // Sibling-module builders (`link_icon`, `margin`, `table`, `task`).
        assert_invalidates(&base, base_true, "link_icons", |s| s.link_icons(14.0, 4.0));
        assert_invalidates(&base, base_true, "list_margin", |s| s.list_margin(10.0, 20.0));
        assert_invalidates(&base, base_true, "list_nested_margin", |s| s.list_nested_margin(2.0, 10.0));
        assert_invalidates(&base, base_true, "list_marker_shapes", |s| {
            use crate::markdown::ListMarker::{Circle, Disc, Square};
            s.list_marker_shapes([Disc, Circle, Square])
        });
        assert_invalidates(&base, base_true, "quote_margin", |s| s.quote_margin(10.0, 20.0));
        assert_invalidates(&base, base_true, "rule_margin", |s| s.rule_margin(10.0, 20.0));
        assert_invalidates(&base, base_true, "table_outline", |s| s.table_outline(None));
        assert_invalidates(&base, base_true, "table_rules", |s| s.table_rules(c1));
        assert_invalidates(&base, base_true, "table_full_width", |s| s.table_full_width(true));
        assert_invalidates(&base, base_true, "table_hang_text", |s| s.table_hang_text(true));
        assert_invalidates(&base, base_true, "table_bleed", |s| s.table_bleed(crate::markdown::TableBleed::EndFirst));
        assert_invalidates(&base, base_true, "table_shrink_optimal", |s| s.table_shrink(crate::markdown::TableShrink::Optimal));
        assert_invalidates(&base, base_true, "table_header_weight", |s| s.table_header_weight(500.0));
        assert_invalidates(&base, base_true, "table_body", |s| s.table_body(c1, 4.0, &[]));
        assert_invalidates(&base, base_true, "table_margin", |s| s.table_margin(2.0, 4.0));
        assert_invalidates(&base, base_true, "table_scroll_bar", |s| s.table_scroll_bar(c1, c2));
        assert_invalidates(&base, base_true, "table_card", |s| s.table_card(&kit));
        assert_invalidates(&base, base_true, "task_active", |s| {
            s.task_active(TaskActiveMark::Dash, c1, c2, c1)
        });
        assert_invalidates(&base, base_true, "task_checkbox", |s| {
            s.task_checkbox(14.0, 3.0, 4.0, Some(2.0), c1, c2, c2, c1)
        });

        // Guarded no-op inputs preserve the cached digest.
        assert_eq!(base.clone().inline_code_font(0.0, f32::NAN).cached_digest.get().copied(), cached);
        assert_eq!(base.clone().strong_weight(f32::NAN).cached_digest.get().copied(), cached);
        assert_eq!(base.clone().diagram_max_width(f32::NAN).cached_digest.get().copied(), cached);
        assert_eq!(base.clone().diagram_min_scale(f32::NAN).cached_digest.get().copied(), cached);
        assert_eq!(base.clone().diff_text_tint(f32::INFINITY).cached_digest.get().copied(), cached);

        // `include_text_width == false` ignores `text_width`; `true` includes it.
        let wide = base.clone().text_width(640.0);
        assert!(wide.cached_digest.get().is_none(), "text_width must clear cached_digest");
        let narrow = wide.clone().text_width(320.0);
        assert_eq!(digest_of(&wide, false), base_false);
        assert_eq!(digest_of(&narrow, false), base_false);
        assert_ne!(digest_of(&wide, true), base_true);
        assert_ne!(digest_of(&wide, true), digest_of(&narrow, true));
        assert_eq!(
            digest_of(&wide, true),
            digest_of(&MarkdownStyle::neutral(true).text_width(640.0), true)
        );
    }
}
