//! The same row, including its memo key and selection wiring, in either a whole table or a window.
use std::cell::OnceCell;

use super::measure::CodeCellTpl;
use super::*;
pub(super) use crate::markdown::render::fmt_prefixed_usize;

/// Table-constant state hoisted once per eager body-row loop in [`Renderer::table`].
pub(super) struct BodyRowCtx<'a> {
    pub(super) font: TextStyle,
    pub(super) prefix: Option<&'a memo::PairHasher>,
    pub(super) code_tpl: &'a OnceCell<Option<CodeCellTpl>>,
}

/// Packs a body row's styling discriminator bijectively into a single `u64` (zero collision risk
/// across all three arms and all `radius.to_bits()` values).
#[inline]
fn pack_body_row_extra(card: bool, card_rule: bool, top_card_rule: bool, rounded: bool, radius: f32, live: bool) -> u64 {
    let live_bit = u64::from(live) << 5;
    if card {
        2u64 | (u64::from(card_rule) << 3) | (u64::from(top_card_rule) << 4) | live_bit
    } else if rounded {
        4u64 | (1u64 << 3) | live_bit | (u64::from(radius.to_bits()) << 32)
    } else {
        4u64 | live_bit
    }
}

#[derive(Clone, Copy)]
pub(super) struct Rows<'a> {
    pub(super) t: &'a Table,
    pub(super) pre_block: Option<&'a memo::PreBlock>,
    pub(super) pre: Option<&'a memo::PreTable>,
    pub(super) head_maps: &'a [SpanMap],
    pub(super) row_maps: &'a [Vec<SpanMap>],
}

impl Rows<'_> {
    /// Builds the header row. When `outline_clipped` is `true`, the enclosing outlined frame already
    /// clips children to the snapped padding box inside its `border(0.5, ring)`, so `th` omits a
    /// redundant nested `clip_corners` mask that would otherwise allocate a `Kind::Layer` and spill
    /// an enclosing scrollport's `SpatialNode` at `< 2x` scale.
    pub(super) fn head(self, renderer: &Renderer<'_>, geom: &Geometry, outline_clipped: bool) -> El {
        let Self { t, pre, head_maps, .. } = self;
        let s = renderer.s;
        let live = renderer.has_streaming_motion();
        let font = renderer.head_font();
        let pad = renderer.head_pad();
        let card = s.table_body.is_some();
        let round = geom.ring.is_some();
        let radius = if card && !round { 0.0 } else { (s.table_radius - geom.inset).max(0.0) };
        let bottom = if t.rows.is_empty() { radius } else { 0.0 };
        let clip = round && if card { geom.fixed.is_none() } else { !outline_clipped };
        let extra = if card {
            hash_of((1u8, clip, radius.to_bits(), live))
        } else {
            hash_of((3u8, clip, radius.to_bits(), bottom.to_bits(), live))
        };
        renderer.memoized_table_row(
            true,
            || {
                renderer.settled_table_row_digest(
                    &t.head,
                    pre.map(|p| &p.head),
                    head_maps,
                    &t.align,
                    geom.dir,
                    &geom.cols.natural,
                    &geom.cols.min,
                    geom.widths(),
                    font,
                    s.table_head_text,
                    pad,
                    "columnheader",
                    "th",
                    extra,
                )
            },
            |row| {
                if card {
                    if clip { row.clip_corners([radius, radius, 0.0, 0.0]) } else { row.clip_soft(0.0) }
                } else {
                    let row = row.fill(s.table_head_fill);
                    if clip { row.clip_corners([radius, radius, bottom, bottom]) } else { row }
                }
            },
            || {
                let head_tpl = OnceCell::new();
                renderer
                    .table_row(&t.head, head_maps, &t.align, geom, font, s.table_head_text, pad, "columnheader", true, &head_tpl)
                    .key("th")
            },
        )
    }

    pub(super) fn body(self, renderer: &Renderer<'_>, geom: &Geometry, i: usize, outline_clipped: bool) -> El {
        let Self { t, pre, row_maps, .. } = self;
        renderer.body_row_el(
            i,
            t.rows.len(),
            t.open,
            &t.align,
            &t.rows[i],
            row_maps.get(i).map_or(&[][..], Vec::as_slice),
            pre.and_then(|p| p.rows.get(i)),
            geom,
            false,
            outline_clipped,
        )
    }

    pub(super) fn body_with(self, renderer: &Renderer<'_>, geom: &Geometry, i: usize, outline_clipped: bool, ctx: &BodyRowCtx<'_>) -> El {
        let Self { t, pre, row_maps, .. } = self;
        renderer.body_row_el_with(
            i,
            t.rows.len(),
            t.open,
            &t.align,
            &t.rows[i],
            row_maps.get(i).map_or(&[][..], Vec::as_slice),
            pre.and_then(|p| p.rows.get(i)),
            geom,
            false,
            outline_clipped,
            ctx,
        )
    }
}

impl Renderer<'_> {
    /// Builds body row `i` from borrowed cells/maps/pre-row digest.
    ///
    /// When `top_card_rule` is `true` (windowed card tables), the interior hairline sits on the
    /// top edge of every row `i > 0` instead of the bottom edge of `!last`, so appending row `N`
    /// never mutates row `N - 1`'s border, memo digest, measured height, or unmeasured estimate.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn body_row_el(
        &self,
        i: usize,
        row_count: usize,
        open: bool,
        align: &[Align],
        cells: &[Inline],
        maps: &[SpanMap],
        pre: Option<&memo::PreRow>,
        geom: &Geometry,
        top_card_rule: bool,
        outline_clipped: bool,
    ) -> El {
        let font = self.body_font();
        let settled = !self.streaming || !open || i + 1 != row_count;
        let prefix = settled
            .then(|| {
                self.table_row_digest_prefix(
                    align,
                    geom.dir,
                    &geom.cols.natural,
                    &geom.cols.min,
                    geom.widths(),
                    font,
                    self.s.text,
                    self.s.table_pad,
                    "cell",
                )
            })
            .flatten();
        let code_tpl = OnceCell::new();
        let ctx = BodyRowCtx { font, prefix: prefix.as_ref(), code_tpl: &code_tpl };
        self.body_row_el_with(i, row_count, open, align, cells, maps, pre, geom, top_card_rule, outline_clipped, &ctx)
    }

    #[allow(clippy::too_many_arguments)]
    fn body_row_el_with(
        &self,
        i: usize,
        row_count: usize,
        open: bool,
        align: &[Align],
        cells: &[Inline],
        maps: &[SpanMap],
        pre: Option<&memo::PreRow>,
        geom: &Geometry,
        top_card_rule: bool,
        outline_clipped: bool,
        ctx: &BodyRowCtx<'_>,
    ) -> El {
        let s = self.s;
        let font = ctx.font;
        let mut key_buf = [0u8; 24];
        let key = fmt_prefixed_usize(&mut key_buf, b'r', i);
        let live = self.has_streaming_motion();
        let last = i + 1 == row_count;
        let card = s.table_body.is_some();
        let card_rule = if top_card_rule { i > 0 } else { !last };
        let rounded = last && geom.ring.is_some() && s.table_row_hover.is_some() && !outline_clipped;
        let radius = (s.table_radius - geom.inset).max(0.0);
        let extra = pack_body_row_extra(card, card_rule, top_card_rule, rounded, radius, live);
        self.memoized_table_row(
            !self.streaming || !open || !last,
            || ctx.prefix.and_then(|prefix| self.finish_table_row_digest(prefix, cells, pre, maps, key, extra)),
            |row| {
                if card && card_rule {
                    // The card's rule takes one snapped device pixel out of the row.
                    let sides = if top_card_rule { [0.5, 0.0, 0.0, 0.0] } else { [0.0, 0.0, 0.5, 0.0] };
                    row.border_sides(sides, s.table_rule).border_layout()
                } else if !card && rounded {
                    row.clip_corners([0.0, 0.0, radius, radius])
                } else {
                    row
                }
            },
            || {
                // Keep all column cells mounted on the single open streaming row so newly arriving
                // trailing cell values animate smoothly from their existing key path.
                let keep_trailing = self.streaming && open && last;
                let row = self
                    .table_row(cells, maps, align, geom, font, s.text, s.table_pad, "cell", keep_trailing, ctx.code_tpl)
                    .key(key);
                let Some(color) = s.table_row_hover else { return row };
                let row = row.hover(color);
                match s.hover_motion {
                    Some((enter, exit)) => row.token_hover_motion(enter, exit),
                    None => row,
                }
            },
        )
    }
}

impl Renderer<'_> {
    pub(super) fn table_rule(&self, before: Option<usize>, empty: bool) -> El {
        let color = if before == Some(0) || empty {
            self.s.table_head_rule.unwrap_or(self.s.table_rule)
        } else {
            self.s.table_rule
        };
        let mut key_buf = [0u8; 24];
        let key = before.map_or("s-end", |i| fmt_prefixed_usize(&mut key_buf, b's', i));
        col_motion(el().key(key).w_full().h(0.5).fill(color).a11y_hidden(), self.has_streaming_motion())
    }

    /// Reserves the width of omitted trailing columns `rendered_len..col_count`: a single spacer
    /// when resolved pixel widths are known, or one bare flex spacer per unique `(min, natural)`
    /// column bucket otherwise so flex freeze ordering matches the header row under constrained
    /// widths (including `WidestFirst`). When `table_col_rule` is set, pins the leading vertical
    /// divider immediately after column `rendered_len - 1`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn append_trailing_cell_spacer(
        &self,
        mut r: El,
        geom: &Geometry,
        rendered_len: usize,
        col_count: usize,
        pad_x: f32,
        full: bool,
        widest_first: bool,
        live_cols: bool,
    ) -> El {
        let with_leading_rule = |e: El| match self.s.table_col_rule {
            Some(c) => e.child(col_motion(
                el().key("rule").pin(Some(0.0), Some(0.0), None, Some(0.0)).w(0.5).fill(c).a11y_hidden(),
                live_cols,
            )),
            None => e,
        };
        if let Some(ws) = geom.widths().filter(|ws| ws.len() >= col_count) {
            let tail_w: f32 = ws[rendered_len..col_count].iter().sum();
            let spacer = col_motion(el().key("ct").w(tail_w).min_w(tail_w).max_w(tail_w).a11y_hidden(), live_cols);
            return r.child(with_leading_rule(spacer));
        }
        let cols = &geom.cols;
        let mut buckets: Vec<(f32, f32, u32)> = Vec::new();
        let mut tail_nat = 0.0f32;
        for (&nat, &mn) in cols.natural[rendered_len..col_count].iter().zip(&cols.min[rendered_len..col_count]) {
            tail_nat += nat;
            let eff_min = if full && self.scroll_wide && !widest_first { nat } else { mn };
            if let Some(b) = buckets
                .iter_mut()
                .find(|(bm, bn, _)| bm.to_bits() == eff_min.to_bits() && bn.to_bits() == nat.to_bits())
            {
                b.2 += 1;
            } else {
                buckets.push((eff_min, nat, 1));
            }
        }
        for (bi, (mn, nat, count)) in buckets.into_iter().enumerate() {
            let k = count as f32;
            let b_nat = nat * k;
            let b_min = mn * k;
            let base = if bi == 0 { el().key("ct") } else { el().key(format!("ct{bi}")) }.a11y_hidden();
            let spacer = if widest_first {
                let b_max = nat.max(mn) * k;
                let grow = if full { k * WIDEST_FIRST_CELL_GROW } else { k };
                base.grow(grow).min_w(b_min).max_w(b_max)
            } else {
                // Match each omitted border-box cell's horizontal padding (`2 * pad_x` per column,
                // since `rendered_len >= 1`) so `inner_flex_basis = flex_basis - pb_main` and the
                // resulting CSS Flexbox scaled shrink factor equal the sum of the `k` real cells.
                let b_pad = pad_x * k;
                if full {
                    base.w_frac(b_nat / geom.total).shrink().min_w(b_min).pl(b_pad).pr(b_pad)
                } else {
                    base.w(b_nat).shrink().min_w(b_min).pl(b_pad).pr(b_pad)
                }
            };
            let spacer = col_motion(spacer, live_cols);
            r = r.child(if bi == 0 { with_leading_rule(spacer) } else { spacer });
        }
        if widest_first && full {
            r = r.child(col_motion(el().key("gt").grow(tail_nat / geom.total).a11y_hidden(), live_cols));
        }
        r
    }

    /// Subtle footer row indicating how many body rows were omitted by [`MAX_TABLE_RENDERED_CELLS`].
    pub(super) fn table_truncation_row(&self, omitted: usize, rounded: bool, radius: f32) -> El {
        let [pad_x, pad_y] = self.s.table_pad;
        let label = if omitted == 1 { "… 1 more row".to_owned() } else { format!("… {omitted} more rows") };
        let r = row()
            .key("trunc")
            .role("row")
            .w_full()
            .pl(self.pad_left(0, pad_x))
            .pr(pad_x)
            .py(pad_y)
            .child(
                col()
                    .key("c0")
                    .role("cell")
                    .w_full()
                    .child(rich(label, Vec::new()).font(self.body_font()).color(self.s.table_head_text)),
            );
        if rounded { r.clip_corners([0.0, 0.0, radius, radius]) } else { r }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::OnceCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    use super::{Rows, fmt_prefixed_usize, pack_body_row_extra};
    use crate::markdown::parser::parse_doc_with;
    use crate::markdown::{Block, BlockMap, Dialect, Markdown, MarkdownStyle, render};

    #[test]
    fn pack_body_row_extra_is_bijective_over_all_arms() {
        let mut by_code: HashMap<u64, (u8, bool, bool, bool, u32)> = HashMap::new();
        let mut by_key: HashMap<(u8, bool, bool, bool, u32), u64> = HashMap::new();
        for card in [false, true] {
            for card_rule in [false, true] {
                for top_card_rule in [false, true] {
                    for rounded in [false, true] {
                        for radius in [0.0f32, -0.0, 1.0, 4.5, f32::MAX] {
                            for live in [false, true] {
                                let code = pack_body_row_extra(card, card_rule, top_card_rule, rounded, radius, live);
                                let logical = if card {
                                    (0, card_rule, top_card_rule, live, 0)
                                } else if rounded {
                                    (1, true, false, live, radius.to_bits())
                                } else {
                                    (1, false, false, live, 0)
                                };
                                if let Some(&prev) = by_code.get(&code) {
                                    assert_eq!(prev, logical, "collision for {code:#x}");
                                } else {
                                    by_code.insert(code, logical);
                                }
                                if let Some(&prev) = by_key.get(&logical) {
                                    assert_eq!(prev, code, "non-deterministic packing for {logical:?}");
                                } else {
                                    by_key.insert(logical, code);
                                }
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(by_code.len(), by_key.len());
        assert_eq!(by_code.len(), 8 + 10 + 2);
    }

    #[test]
    fn fmt_prefixed_usize_matches_format_across_boundaries() {
        let mut buf = [0u8; 24];
        for prefix in [b'b', b'c', b'g', b'i', b'r', b's'] {
            for n in [0usize, 1, 9, 10, 63, 64, 999, 9999, usize::MAX] {
                assert_eq!(fmt_prefixed_usize(&mut buf, prefix, n), format!("{}{n}", prefix as char));
            }
        }
    }

    #[test]
    fn table_row_single_padded_code_fast_path_matches_slow_path() {
        let src = "| Code | Key | RTL | Plain |\n|:---|:---:|---:|---|\n| `key_1_0` | `Cmd+K` | `مرحبا` | ok |\n";
        let (blocks, sources, tasks, _, _, maps) = parse_doc_with(src, Dialect::default());
        let Block::Table(t) = &blocks[0] else { panic!("expected table") };
        let (head_maps, row_maps) = match maps.first() {
            Some(BlockMap::Table(tm)) => (tm.head.as_slice(), tm.rows.as_slice()),
            _ => (&[][..], &[][..]),
        };
        let (sources, tasks) = (Rc::new(sources), Rc::new(tasks));
        for selectable in [false, true] {
            for shortcut_keycaps in [false, true] {
                for features in ["", "'zero' 1"] {
                    for pad in [3.5f32, 12.0] {
                        let mut md = Markdown::new(src);
                        md.selectable = selectable;
                        let mut style = MarkdownStyle::neutral(true);
                        style.shortcut_keycaps = shortcut_keycaps;
                        style.code_block.features = features;
                        style.inline_code_pad = pad;
                        let r = render::test_renderer(&md, &style, sources.clone(), tasks.clone());
                        let data = Rows { t, pre_block: None, pre: None, head_maps, row_maps };
                        let geom = r.table_geometry(data, true);
                        let font = r.body_font();
                        let rmaps = row_maps.first().map_or(&[][..], Vec::as_slice);
                        let fast_tpl = OnceCell::new();
                        let slow_tpl = OnceCell::from(None);
                        let fast = r.table_row(&t.rows[0], rmaps, &t.align, &geom, font, style.text, style.table_pad, "cell", false, &fast_tpl);
                        let slow = r.table_row(&t.rows[0], rmaps, &t.align, &geom, font, style.text, style.table_pad, "cell", false, &slow_tpl);
                        assert!(fast_tpl.get().is_some_and(Option::is_some), "expected code cell template fast path");
                        assert_eq!(fast.children.len(), slow.children.len());
                        let mut compared = 0usize;
                        for j in 0..fast.children.len() {
                            if fast.children[j].children.is_empty() {
                                assert!(slow.children[j].children.is_empty());
                                continue;
                            }
                            compared += 1;
                            let ft = fast.children[j].children[0].text.as_deref().expect("fast cell text");
                            let st = slow.children[j].children[0].text.as_deref().expect("slow cell text");
                            let ctx = format!("col={j} selectable={selectable} shortcut={shortcut_keycaps} features={features:?} pad={pad}");
                            assert_eq!(ft.content.as_str(), st.content.as_str(), "{ctx}");
                            assert_eq!(&*ft.spans, &*st.spans, "{ctx}");
                            assert_eq!(ft.style, st.style, "{ctx}");
                            assert_eq!(ft.color, st.color, "{ctx}");
                            assert_eq!(ft.align, st.align, "{ctx}");
                            assert_eq!(ft.selectable, st.selectable, "{ctx}");
                            assert_eq!(ft.wrap, st.wrap, "{ctx}");
                            assert_eq!(ft.wrap_anywhere(), st.wrap_anywhere(), "{ctx}");
                            assert_eq!(ft.dir(), st.dir(), "{ctx}");
                            assert_eq!(ft.cold.selection, st.cold.selection, "{ctx}");
                            assert_eq!(ft.cold.span_styles, st.cold.span_styles, "{ctx}");
                            assert_eq!(ft.cold.isolates, st.cold.isolates, "{ctx}");
                            assert_eq!(ft.cold.uncopied, st.cold.uncopied, "{ctx}");
                            assert_eq!(ft.cold.inline_boxes.len(), st.cold.inline_boxes.len(), "{ctx}");
                            assert_eq!(ft.cold.highlights.len(), st.cold.highlights.len(), "{ctx}");
                            assert_eq!(ft.cold.links.len(), st.cold.links.len(), "{ctx}");
                            assert_eq!(ft.cold.pills.len(), st.cold.pills.len(), "{ctx}");
                        }
                        assert_eq!(compared, 4);
                    }
                }
            }
        }
    }
}
