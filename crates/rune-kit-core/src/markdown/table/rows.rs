//! The same row, including its memo key and selection wiring, in either a whole table or a window.
use super::*;

#[derive(Clone, Copy)]
pub(super) struct Rows<'a> {
    pub(super) t: &'a Table,
    pub(super) pre_block: Option<&'a memo::PreBlock>,
    pub(super) pre: Option<&'a memo::PreTable>,
    pub(super) head_maps: &'a [SpanMap],
    pub(super) row_maps: &'a [Vec<SpanMap>],
    pub(super) pending: Option<(usize, u32)>,
}

impl<'a> Rows<'a> {
    pub(super) fn new(t: &'a Table, pre_block: Option<&'a memo::PreBlock>, map: Option<&'a BlockMap>) -> Self {
        let (head_maps, row_maps, pending) = match map {
            Some(BlockMap::Table(m)) => (m.head.as_slice(), m.rows.as_slice(), m.pending),
            _ => (&[][..], &[][..], None),
        };
        Self { t, pre_block, pre: pre_block.and_then(memo::PreBlock::table), head_maps, row_maps, pending }
    }

    pub(super) fn head(self, renderer: &Renderer<'_>, geom: &Geometry) -> El {
        let Self { t, pre, head_maps, .. } = self;
        let s = renderer.s;
        let live = renderer.has_streaming_motion();
        let font = renderer.head_font();
        let pad = renderer.head_pad();
        let card = s.table_body.is_some();
        let round = geom.ring.is_some();
        let radius = if card && !round { 0.0 } else { (s.table_radius - geom.inset).max(0.0) };
        let bottom = if t.rows.is_empty() { radius } else { 0.0 };
        let clip = round && !(card && geom.fixed.is_some());
        let extra = if card {
            hash_of((1u8, clip, radius.to_bits(), live))
        } else {
            hash_of((3u8, round, radius.to_bits(), bottom.to_bits(), live))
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
                    if round { row.clip_corners([radius, radius, bottom, bottom]) } else { row }
                }
            },
            || renderer.table_row(&t.head, head_maps, &t.align, geom, font, s.table_head_text, pad, "columnheader").key("th"),
        )
    }

    pub(super) fn body(self, renderer: &Renderer<'_>, geom: &Geometry, i: usize) -> El {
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
    ) -> El {
        let s = self.s;
        let font = self.body_font();
        let mut key_buf = [0u8; 24];
        let key = fmt_prefixed_usize(&mut key_buf, b'r', i);
        let live = self.has_streaming_motion();
        let last = i + 1 == row_count;
        let card = s.table_body.is_some();
        let card_rule = if top_card_rule { i > 0 } else { !last };
        let rounded = last && geom.ring.is_some() && s.table_row_hover.is_some();
        let radius = (s.table_radius - geom.inset).max(0.0);
        let extra = if card {
            hash_of((2u8, card_rule, top_card_rule, live))
        } else if rounded {
            hash_of((4u8, true, radius.to_bits(), live))
        } else {
            hash_of((4u8, false, live))
        };
        self.memoized_table_row(
            !self.streaming || !open || !last,
            || {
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
                let row = self.table_row(cells, maps, align, geom, font, s.text, s.table_pad, "cell").key(key);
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

#[inline]
fn fmt_prefixed_usize(buf: &mut [u8; 24], prefix: u8, mut n: usize) -> &str {
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    i -= 1;
    buf[i] = prefix;
    std::str::from_utf8(&buf[i..]).expect("ASCII row key")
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
}
