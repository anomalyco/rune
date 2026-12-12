//! The same row, including its memo key and selection wiring, in either a whole table or a window.
use super::*;

#[derive(Clone, Copy)]
pub(super) struct Rows<'a> {
    pub(super) t: &'a Table,
    pub(super) pre_block: Option<&'a memo::PreBlock>,
    pub(super) pre: Option<&'a memo::PreTable>,
    pub(super) head_maps: &'a [SpanMap],
    pub(super) row_maps: &'a [Vec<SpanMap>],
}

impl Rows<'_> {
    pub(super) fn head(self, renderer: &Renderer<'_>, geom: &Geometry) -> El {
        let Self { t, pre, head_maps, .. } = self;
        let s = renderer.s;
        let live = renderer.has_streaming_motion();
        let font = renderer.head_font();
        let pad = renderer.head_pad();
        let card = s.table_body.is_some();
        let round = geom.ring.is_some();
        let radius = if card && !round { 0.0 } else { (6.0 - geom.inset).max(0.0) };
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
            || renderer.table_row(&t.head, head_maps, t, geom, font, s.table_head_text, pad, "columnheader").key("th"),
        )
    }

    pub(super) fn body(self, renderer: &Renderer<'_>, geom: &Geometry, i: usize) -> El {
        let Self { t, pre, row_maps, .. } = self;
        let s = renderer.s;
        let cells = &t.rows[i];
        let maps = row_maps.get(i).map_or(&[][..], Vec::as_slice);
        let font = renderer.body_font();
        let key = format!("r{i}");
        let live = renderer.has_streaming_motion();
        let last = i + 1 == t.rows.len();
        let card = s.table_body.is_some();
        let rounded = last && geom.ring.is_some() && s.table_row_hover.is_some();
        let radius = (6.0 - geom.inset).max(0.0);
        let extra = if card {
            hash_of((2u8, !last, live))
        } else if rounded {
            hash_of((4u8, true, radius.to_bits(), live))
        } else {
            hash_of((4u8, false, live))
        };
        renderer.memoized_table_row(
            !renderer.streaming || !t.open || !last,
            || {
                renderer.settled_table_row_digest(
                    cells,
                    pre.and_then(|p| p.rows.get(i)),
                    maps,
                    &t.align,
                    geom.dir,
                    &geom.cols.natural,
                    &geom.cols.min,
                    geom.widths(),
                    font,
                    s.text,
                    s.table_pad,
                    "cell",
                    &key,
                    extra,
                )
            },
            |row| {
                if card && !last {
                    // The card's rule takes one snapped device pixel out of the row.
                    row.border_sides([0.0, 0.0, 0.5, 0.0], s.table_rule).border_layout()
                } else if !card && rounded {
                    row.clip_corners([0.0, 0.0, radius, radius])
                } else {
                    row
                }
            },
            || {
                let row = renderer.table_row(cells, maps, t, geom, font, s.text, s.table_pad, "cell").key(key.as_str());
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
        let key = before.map_or_else(|| "s-end".into(), |i| format!("s{i}"));
        col_motion(el().key(key).w_full().h(0.5).fill(color).a11y_hidden(), self.has_streaming_motion())
    }
}
