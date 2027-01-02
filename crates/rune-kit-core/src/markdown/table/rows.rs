//! The same row, including its memo key and selection wiring, in either a whole table or a window.
use super::*;
use crate::markdown::render::fmt_prefixed_usize;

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
        let live = geom.live_cols(renderer);
        let font = renderer.head_font();
        let pad = renderer.head_pad();
        let card = s.table_body.is_some();
        let round = geom.ring.is_some();
        let radius = if card && !round { 0.0 } else { (s.table_radius - geom.inset).max(0.0) };
        let bottom = if t.rows.is_empty() { radius } else { 0.0 };
        let clip = round && if card { geom.fixed.is_none() } else { !outline_clipped };
        renderer.memoized_table_row(
            true,
            || {
                let wire_extra = renderer.table_header_digest_extra()?;
                let opt_d = geom.row_memo_digest()?;
                let extra = if card {
                    hash_of((1u8, clip, radius.to_bits(), live, wire_extra, opt_d))
                } else {
                    hash_of((3u8, clip, radius.to_bits(), bottom.to_bits(), live, wire_extra, opt_d))
                };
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
            || renderer.table_row(&t.head, head_maps, &t.align, geom, font, s.table_head_text, pad, "columnheader", true).key("th").row_index(1),
        )
    }

    pub(super) fn body(self, renderer: &Renderer<'_>, geom: &Geometry, i: usize, outline_clipped: bool) -> El {
        self.body_with_font(renderer, geom, i, renderer.body_font(), outline_clipped)
    }

    pub(super) fn body_with_font(
        self,
        renderer: &Renderer<'_>,
        geom: &Geometry,
        i: usize,
        font: TextStyle,
        outline_clipped: bool,
    ) -> El {
        let Self { t, pre, row_maps, .. } = self;
        renderer.body_row_el_with_font(
            i,
            t.rows.len(),
            t.open,
            &t.align,
            &t.rows[i],
            row_maps.get(i).map_or(&[][..], Vec::as_slice),
            pre.and_then(|p| p.rows.get(i)),
            geom,
            font,
            false,
            outline_clipped,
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
        self.body_row_el_with_font(
            i,
            row_count,
            open,
            align,
            cells,
            maps,
            pre,
            geom,
            self.body_font(),
            top_card_rule,
            outline_clipped,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn body_row_el_with_font(
        &self,
        i: usize,
        row_count: usize,
        open: bool,
        align: &[Align],
        cells: &[Inline],
        maps: &[SpanMap],
        pre: Option<&memo::PreRow>,
        geom: &Geometry,
        font: TextStyle,
        top_card_rule: bool,
        outline_clipped: bool,
    ) -> El {
        let s = self.s;
        let mut key_buf = [0u8; 24];
        let key = fmt_prefixed_usize(&mut key_buf, b'r', i);
        let live = geom.live_cols(self);
        let last = i + 1 == row_count;
        let card = s.table_body.is_some();
        let card_rule = if top_card_rule { i > 0 } else { !last };
        let rounded = last && geom.ring.is_some() && s.table_row_hover.is_some() && !outline_clipped;
        let radius = (s.table_radius - geom.inset).max(0.0);
        self.memoized_table_row(
            !self.streaming || !open || !last,
            || {
                let opt_d = geom.row_memo_digest()?;
                let extra = if card {
                    hash_of((2u8, card_rule, top_card_rule, live, opt_d))
                } else if rounded {
                    hash_of((4u8, true, radius.to_bits(), live, opt_d))
                } else {
                    hash_of((4u8, false, live, opt_d))
                };
                self.settled_table_row_digest(
                    cells,
                    pre,
                    maps,
                    align,
                    geom.dir,
                    &geom.cols.natural,
                    &geom.cols.min,
                    geom.widths(),
                    font,
                    s.text,
                    s.table_pad,
                    "cell",
                    key,
                    extra,
                )
            },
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
                    .table_row(cells, maps, align, geom, font, s.text, s.table_pad, "cell", keep_trailing)
                    .key(key)
                    .row_index(i + 2);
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
        let rule = el().key(key).w_full().h(0.5).fill(color).a11y_hidden();
        let live = self.has_streaming_motion();
        if self.s.table_shrink == TableShrink::Optimal && self.scroll_wide && self.s.text_width.is_some() {
            outer_motion(rule, live)
        } else {
            col_motion(rule, live)
        }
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
        let is_opt = geom.optimal.is_some();
        let mv = |e: El| if is_opt { outer_motion(e, live_cols) } else { col_motion(e, live_cols) };
        let with_leading_rule = |e: El| match self.s.table_col_rule {
            Some(c) => e.child(mv(el().key("rule").pin(Some(0.0), Some(0.0), None, Some(0.0)).w(0.5).fill(c).a11y_hidden())),
            None => e,
        };
        if let Some(ws) = geom.widths().filter(|ws| ws.len() >= col_count) {
            let tail_w: f32 = ws[rendered_len..col_count].iter().sum();
            let spacer = mv(el().key("ct").w(tail_w).min_w(tail_w).max_w(tail_w).a11y_hidden());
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
