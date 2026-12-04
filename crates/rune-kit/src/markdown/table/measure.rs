//! Table column width solving, row-width caching, and header row height measurement.

use super::*;

/// Estimated bytes of column widths kept beyond the tables on screen.
const WIDTHS_BYTES: usize = 1 << 20;
const ROW_WIDTHS_BYTES: usize = 512 << 10;

/// Per column: the content's width on one line and its longest word (capped, then whole),
/// padding included.
#[derive(Debug)]
pub(super) struct Columns {
    pub(super) natural: Vec<f32>,
    pub(super) min: Vec<f32>,
    pub(super) fit: Vec<f32>,
}

/// One row's unpadded `natural` and `fit` widths per column, cached so adding or editing a row
/// measures only that row rather than every settled row in the table.
struct RowWidths {
    natural: Box<[f32]>,
    fit: Box<[f32]>,
}

/// Water-filling widths for [`TableShrink::WidestFirst`]: finds the common cap `t` so each column
/// gets `t.clamp(lo, hi)` summing to `avail` (CSS Flexbox §9.7 freeze loop).
pub(in crate::markdown) fn widest_first_widths(natural: &[f32], fit: &[f32], avail: f32) -> Vec<f32> {
    let n = natural.len();
    let mut out = vec![0.0; n];
    let mut frozen = vec![false; n];
    let mut rem_avail = avail;
    let mut rem_count = n;
    while rem_count > 0 {
        let share = rem_avail / rem_count as f32;
        let (mut min_excess, mut max_excess) = (0.0f32, 0.0f32);
        for j in 0..n {
            if frozen[j] { continue; }
            let (lo, hi) = (fit[j].min(natural[j]), natural[j]);
            if share < lo {
                min_excess += lo - share;
            } else if share > hi {
                max_excess += share - hi;
            }
        }
        let net = min_excess - max_excess;
        let mut changed = false;
        for j in 0..n {
            if frozen[j] { continue; }
            let (lo, hi) = (fit[j].min(natural[j]), natural[j]);
            let freeze = if net > 0.0 {
                (share < lo).then_some(lo)
            } else if net < 0.0 {
                (share > hi).then_some(hi)
            } else {
                (share <= lo || share >= hi).then(|| share.clamp(lo, hi))
            };
            if let Some(w) = freeze {
                out[j] = w;
                frozen[j] = true;
                rem_avail -= w;
                rem_count -= 1;
                changed = true;
            }
        }
        if !changed {
            for j in 0..n {
                if !frozen[j] {
                    out[j] = share.clamp(fit[j].min(natural[j]), natural[j]);
                }
            }
            break;
        }
    }
    out
}

/// A browser's automatic table layout (`table-layout: auto`) in `avail` points: columns in
/// proportion to their widest content when it all fits (`full`, a `width: 100%` table) or at
/// it (an auto-width one); between their narrowest and widest, by `shrink`, when only the
/// narrowest fits; and at their narrowest otherwise, overflowing.
pub(in crate::markdown) fn auto_layout(natural: &[f32], fit: &[f32], avail: f32, full: bool, shrink: TableShrink) -> Vec<f32> {
    let (widest, narrowest): (f32, f32) = (natural.iter().sum(), fit.iter().sum());
    if widest <= avail {
        let k = if full && widest > 0.0 { avail / widest } else { 1.0 };
        return natural.iter().map(|w| w * k).collect();
    }
    if narrowest >= avail || widest <= narrowest {
        return fit.to_vec();
    }
    match shrink {
        TableShrink::Proportional => {
            let k = (avail - narrowest) / (widest - narrowest);
            natural.iter().zip(fit).map(|(w, f)| f + (w - f).max(0.0) * k).collect()
        }
        TableShrink::WidestFirst => widest_first_widths(natural, fit, avail),
    }
}

fn rest_table_caches() {
    WIDTHS.try_with(|c| {
        if let Ok(mut c) = c.try_borrow_mut() { c.rest(); }
    }).ok();
    ROW_WIDTHS.try_with(|c| {
        if let Ok(mut c) = c.try_borrow_mut() { c.rest(); }
    }).ok();
}

thread_local! {
    static WIDTHS: RefCell<Budget<(u64, u64), Rc<Columns>>> = {
        rune::register_thread_rest_hook(rest_table_caches);
        RefCell::new(Budget::new(WIDTHS_BYTES))
    };
    static ROW_WIDTHS: RefCell<Budget<(u64, u64), Rc<RowWidths>>> = {
        rune::register_thread_rest_hook(rest_table_caches);
        RefCell::new(Budget::new(ROW_WIDTHS_BYTES))
    };
}

fn font_key(f: TextStyle) -> (u32, u32, u32, u32, String) {
    (f.size.to_bits(), f.weight.to_bits(), f.line_height.to_bits(), f.tracking.to_bits(), format!("{:?}{}{}{}", f.family, f.variations, f.features, f.italic))
}

impl Renderer<'_> {
    /// Laid-out height in points of the header row `t.head` across fixed column `widths`, so a
    /// stationary body card behind a sideways-scrolling table starts cleanly at the header's
    /// bottom edge even when header cells wrap or carry inline code or link icons.
    pub(super) fn head_height(&self, t: &Table, widths: &[f32], font: TextStyle, [pad_x, pad_y]: [f32; 2]) -> f32 {
        let mut text_h = font.line_px();
        let mut boxes = Vec::new();
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        for (j, &col_w) in widths.iter().enumerate() {
            let Some(inl) = t.head.get(j).filter(|c| !c.text.is_empty()) else { continue };
            let avail_w = (col_w - self.pad_left(j, pad_x) - pad_x).max(0.0) + (1.0 / 256.0);
            let resolved = self.resolve_links(inl);
            let spans = self.spans_resolved(&resolved, font);
            let mut opts = rune::text::RichLayoutOptions::new();
            if self.wrap_anywhere {
                opts = opts.wrap_anywhere();
            }
            if let Some(dir) = super::bidi::inline_dir(inl) {
                opts = opts.direction(dir);
            }
            boxes.clear();
            ranges.clear();
            if let Some([size, gap]) = self.s.link_icon {
                for (a, b, url) in &resolved.links {
                    if link_icon::link_host(url).is_none()
                        || resolved.text.get(*a..*b).is_none_or(|s| s.trim().is_empty())
                        || *a >= resolved.text.len()
                        || !resolved.text.is_char_boundary(*a)
                    {
                        continue;
                    }
                    let word = resolved.text[*a..].find(char::is_whitespace).unwrap_or(resolved.text.len() - *a);
                    let end = *a + word;
                    if word == 0 || ranges.iter().any(|&(rs, re)| rs < end && *a < re) {
                        continue;
                    }
                    ranges.push((*a, end));
                    boxes.push((*a, rune::InlineBox::new(size + gap, 0.0)));
                }
            }
            let (_, h) = rune::text::measure_inline_with(&resolved.text, &spans, &boxes, font, Some(avail_w), opts);
            text_h = text_h.max(h);
        }
        text_h + 2.0 * pad_y
    }

    /// Column widths from the header and every finished row, cached by content and font. A last
    /// row without a newline is still arriving only while the text streams; otherwise the
    /// document is whole and it counts too.
    pub(super) fn columns(&self, t: &Table, pre: Option<&super::memo::PreTable>, n: usize) -> Rc<Columns> {
        let (head, body) = (self.head_font(), self.body_font());
        let settled = if t.open && self.streaming { t.rows.len().saturating_sub(1) } else { t.rows.len() };
        let rows = &t.rows[..settled];
        let cap = self.s.table_min_column;
        let epoch = rune::text::font_epoch();
        let inline_code_key = (
            self.s.inline_code_scale.to_bits(),
            self.s.inline_code_weight.to_bits(),
            self.s.inline_code_pad.to_bits(),
            self.s.strong_weight.to_bits(),
        );
        let head_fkey = font_key(head);
        let body_fkey = font_key(body);
        let head_rkey = self.table_row_width_key(&t.head, pre.map(|p| &p.head), n, &head_fkey, inline_code_key, epoch);
        let body_rkeys: Vec<(u64, u64)> = rows
            .iter()
            .enumerate()
            .map(|(i, c)| self.table_row_width_key(c, pre.and_then(|p| p.rows.get(i)), n, &body_fkey, inline_code_key, epoch))
            .collect();
        let mut kh = super::memo::PairHasher::new();
        (
            n,
            head_rkey,
            &body_rkeys,
            cap.to_bits(),
            self.s.table_pad.map(f32::to_bits),
            self.head_pad().map(f32::to_bits),
            self.s.table_flush_left,
        )
            .hash(&mut kh);
        let key = kh.finish128();
        if let Some(hit) = WIDTHS.with_borrow_mut(|c| c.get(&key).cloned()).filter(|h| h.natural.len() == n && h.min.len() == n && h.fit.len() == n) {
            return hit;
        }
        // Measure each row once per 128-bit `(cells, font)` key; adding or editing a row reuses
        // the cached widths of every unchanged row.
        let measure_row = |cells: &[Inline], rkey: (u64, u64), font: TextStyle| -> Rc<RowWidths> {
            if let Some(hit) = ROW_WIDTHS.with_borrow_mut(|c| c.get(&rkey).cloned()).filter(|h| h.natural.len() == n && h.fit.len() == n) {
                return hit;
            }
            let (mut natural, mut fit) = (vec![0.0f32; n], vec![0.0f32; n]);
            for (j, inl) in cells.iter().take(n).enumerate() {
                if inl.text.is_empty() {
                    continue;
                }
                let resolved = self.resolve_links(inl);
                let spans = self.spans_resolved(&resolved, font);
                // Unrounded, as a browser's table layout sums them; a hair over, so a cell at
                // its column's natural width never wraps its last word.
                let (min, max) = self.emoji_content_widths(inl, font, rune::text::content_widths(&inl.text, &spans, font));
                // Closed code spans keep their non-hanging `CLOSE` padding in `inl.text`, so
                // `content_widths` already counts it; only a streaming open code span whose
                // closing pad was dropped by `stream::drop_closing_pad` still needs it added.
                let in_link = |a: usize, b: usize| resolved.links.iter().any(|l| l.0 <= a && b <= l.1);
                let open_end = resolved.spans.iter().any(|c| c.2 == Style::Code && c.1 >= resolved.text.len() && !in_link(c.0, c.1));
                let pad = if open_end { self.s.inline_code_pad } else { 0.0 };
                natural[j] = max + pad + 0.01;
                fit[j] = min + pad + 0.01;
            }
            let rw = Rc::new(RowWidths { natural: natural.into_boxed_slice(), fit: fit.into_boxed_slice() });
            ROW_WIDTHS.with_borrow_mut(|c| c.insert(rkey, rw.clone(), 8 * n + 48));
            rw
        };
        let fold_rows = |lines: &[((u64, u64), &[Inline])], font: TextStyle| {
            let (mut natural, mut fit) = (vec![0.0f32; n], vec![0.0f32; n]);
            for &(rkey, cells) in lines {
                let rw = measure_row(cells, rkey, font);
                if rw.natural.len() == n && rw.fit.len() == n {
                    for j in 0..n {
                        natural[j] = natural[j].max(rw.natural[j]);
                        fit[j] = fit[j].max(rw.fit[j]);
                    }
                }
            }
            let min = fit.iter().map(|w| w.min(cap)).collect::<Vec<_>>();
            (natural, min, fit)
        };
        let (head_natural, head_min, head_fit) = fold_rows(&[(head_rkey, t.head.as_slice())], head);
        let body_pairs: Vec<((u64, u64), &[Inline])> = body_rkeys.into_iter().zip(rows.iter().map(Vec::as_slice)).collect();
        let (body_natural, body_min, body_fit) = fold_rows(&body_pairs, body);
        let [head_x, body_x] = [self.head_pad()[0], self.s.table_pad[0]];
        let has_body = !rows.is_empty();
        let padded = |h: &[f32], b: &[f32]| -> Vec<f32> {
            (0..n)
                .map(|j| {
                    let head = h[j] + self.pad_left(j, head_x) + head_x;
                    if has_body { head.max(b[j] + self.pad_left(j, body_x) + body_x) } else { head }
                })
                .collect()
        };
        let cols = Rc::new(Columns { natural: padded(&head_natural, &body_natural), min: padded(&head_min, &body_min), fit: padded(&head_fit, &body_fit) });
        WIDTHS.with_borrow_mut(|c| c.insert(key, cols.clone(), 12 * n + 64));
        cols
    }
}