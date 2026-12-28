//! Batched table-row width measurement with plain-cell and single inline-code fast paths.

use super::*;
use crate::markdown::parser::{CLOSE, OPEN, PAD};
use crate::markdown::shortcuts::parse_shortcut_strokes;

const OPEN_LEN: usize = OPEN.len();
const CLOSE_LEN: usize = CLOSE.len();
const PAD_LEN: usize = PAD.len();

struct CodeCellTpl {
    pad_size: Option<f32>,
    pad_ls: Option<f32>,
    code_span: Span,
    code_features: Option<rune::SpanStyle>,
}

#[derive(Default)]
struct CodeCellTplSlots {
    slots: [Option<(TextStyle, crate::MetricsKey, Rc<CodeCellTpl>)>; 2],
    next: u8,
}

/// 2-slot per-[`Renderer`] cache of settled [`CodeCellTpl`] templates keyed by
/// `(font, MetricsKey)` (typically table header and body fonts).
#[derive(Default)]
pub(in crate::markdown) struct CodeCellTplCache(RefCell<CodeCellTplSlots>);

impl CodeCellTplCache {
    fn get(&self, font: TextStyle, key: crate::MetricsKey) -> Option<Rc<CodeCellTpl>> {
        let inner = self.0.borrow();
        for slot in &inner.slots {
            if let Some((f, mk, tpl)) = slot && *mk == key && *f == font {
                return Some(Rc::clone(tpl));
            }
        }
        None
    }

    fn insert(&self, font: TextStyle, key: crate::MetricsKey, tpl: Rc<CodeCellTpl>) {
        let mut inner = self.0.borrow_mut();
        let pos = inner.slots.iter().position(|s| s.as_ref().is_none_or(|(_, mk, _)| *mk != key));
        let idx = pos.unwrap_or_else(|| {
            let i = usize::from(inner.next) & 1;
            inner.next = (i as u8 + 1) & 1;
            i
        });
        inner.slots[idx] = Some((font, key, tpl));
    }
}

pub(in crate::markdown::table) struct RowReq<'a> {
    pub(in crate::markdown::table) rkey: (u64, u64),
    pub(in crate::markdown::table) cells: &'a [Inline],
    pub(in crate::markdown::table) maps: &'a [SpanMap],
    pub(in crate::markdown::table) font: TextStyle,
    pub(in crate::markdown::table) kind: InlineBlockKind,
    pub(in crate::markdown::table) color: Color,
    pub(in crate::markdown::table) store: bool,
}

#[inline]
fn single_padded_code_inner(inl: &Inline) -> Option<&str> {
    let &[(0, s, Style::CodePad), (s2, e, Style::Code), (e2, len, Style::CodePad)] = inl.spans.as_slice() else {
        return None;
    };
    let (s, e, len) = (s as usize, e as usize, len as usize);
    if s != s2 as usize
        || e != e2 as usize
        || len != inl.text.len()
        || s != OPEN_LEN
        || len.saturating_sub(e) != CLOSE_LEN
        || !inl.links.is_empty()
        || e <= s
        || !inl.text.starts_with(OPEN)
        || !inl.text.ends_with(CLOSE)
    {
        return None;
    }
    inl.text.get(s..e)
}

impl Renderer<'_> {
    /// Resolves the shared `CodePad` + `Code` span template once per font outside
    /// `with_content_widths` so `pad_style` never re-enters a lent `TextSystem` borrow.
    fn code_cell_template(&self, font: TextStyle) -> Option<CodeCellTpl> {
        let mut text = String::with_capacity(OPEN_LEN + 1 + CLOSE_LEN);
        text.push_str(OPEN);
        text.push('a');
        text.push_str(CLOSE);
        let sentinel = Inline {
            text,
            spans: vec![
                (0, OPEN_LEN as u32, Style::CodePad),
                (OPEN_LEN as u32, (OPEN_LEN + 1) as u32, Style::Code),
                ((OPEN_LEN + 1) as u32, (OPEN_LEN + 1 + CLOSE_LEN) as u32, Style::CodePad),
            ],
            links: Vec::new(),
        };
        let (spans, span_styles) = self.spans_resolved_with_shortcuts(&sentinel, &[], &[], &[], font);
        let [lead, code_span, trail]: [Span; 3] = spans.try_into().ok()?;
        if lead.start != 0
            || lead.end as usize != OPEN_LEN
            || code_span.start as usize != OPEN_LEN
            || code_span.end as usize != OPEN_LEN + 1
            || trail.start as usize != OPEN_LEN + 1
            || trail.end as usize != OPEN_LEN + 1 + CLOSE_LEN
            || lead.size.map(f32::to_bits) != trail.size.map(f32::to_bits)
            || !code_span.mono
        {
            return None;
        }
        let pad_ls = span_styles.iter().find(|ss| ss.start() == 0).and_then(|ss| ss.span_letter_spacing());
        let code_features =
            span_styles.into_iter().find(|ss| ss.start() as usize == OPEN_LEN && !ss.span_features().is_empty());
        Some(CodeCellTpl { pad_size: lead.size, pad_ls, code_span, code_features })
    }

    fn cached_code_cell_template(&self, font: TextStyle) -> Option<Rc<CodeCellTpl>> {
        let mk = crate::metrics_key();
        if let Some(mk) = mk && let Some(hit) = self.code_cell_tpl.get(font, mk) {
            return Some(hit);
        }
        let tpl = Rc::new(self.code_cell_template(font)?);
        if let Some(mk) = mk.filter(|mk| crate::settled_metrics_key(mk.0) == Some(*mk)) {
            self.code_cell_tpl.insert(font, mk, Rc::clone(&tpl));
        }
        Some(tpl)
    }

    #[inline]
    fn measure_cell_fast(
        &self,
        batch: &mut rune::text::ContentWidthsBatch<'_>,
        ss_buf: &mut Vec<rune::SpanStyle>,
        inl: &Inline,
        font: TextStyle,
        tpl: Option<&CodeCellTpl>,
        opts: rune::text::RichLayoutOptions,
    ) -> Option<(f32, f32)> {
        if inl.spans.is_empty() && inl.links.is_empty() {
            let (min, max) = batch.content_widths(&inl.text, &[], &[], font, opts);
            return Some((max + 0.01, min + 0.01));
        }
        let tpl = tpl?;
        let inner = single_padded_code_inner(inl)?;
        if self.s.shortcut_keycaps && parse_shortcut_strokes(inner).is_some() {
            return None;
        }
        let feats = tpl.code_features.as_ref().map_or(&[][..], |ss| ss.span_features());
        let (min, max) = batch
            .content_widths_padded_ascii_code(
                &inl.text,
                font,
                tpl.pad_size,
                tpl.pad_ls,
                tpl.code_span.weight,
                tpl.code_span.size,
                feats,
                opts,
            )
            .unwrap_or_else(|| {
                let end = OPEN_LEN + inner.len();
                let total = end + CLOSE_LEN;
                let mut lead = Span::new(0, OPEN_LEN);
                lead.size = tpl.pad_size;
                let mut trail = Span::new(end, total);
                trail.size = tpl.pad_size;
                let mut code = tpl.code_span.clone();
                code.start = OPEN_LEN as u32;
                code.end = end as u32;
                let spans = [lead, code, trail];
                ss_buf.clear();
                if let Some(ls) = tpl.pad_ls {
                    ss_buf.push(rune::SpanStyle::new(0, PAD_LEN).letter_spacing(ls));
                }
                if let Some(cf) = &tpl.code_features {
                    ss_buf.push(cf.with_range(OPEN_LEN as u32, end as u32));
                }
                if let Some(ls) = tpl.pad_ls {
                    ss_buf.push(rune::SpanStyle::new(total - PAD_LEN, total).letter_spacing(ls));
                }
                batch.content_widths(&inl.text, &spans, &ss_buf, font, opts)
            });
        Some((max + 0.01, min + 0.01))
    }

    fn measure_cell_slow(
        &self,
        inl: &Inline,
        images: &[(u32, u32)],
        font: TextStyle,
        kind: InlineBlockKind,
        color: Color,
    ) -> (f32, f32) {
        let (resolved, code_ranges) = self.resolve_links_with_code(inl);
        let shortcuts = self.shortcut_hits(&resolved);
        let link_pills = self.resolve_link_pills(&resolved);
        let (mut spans, span_styles) =
            self.spans_resolved_with_shortcuts(&resolved, &code_ranges, &shortcuts, &link_pills, font);
        let mut decor = self.inline_decorations(kind, &resolved, images, &shortcuts, font, color);
        if inl.text.is_empty() && decor.as_ref().is_none_or(|d| d.boxes.is_empty()) {
            return (0.0, 0.0);
        }
        if let Some(d) = &mut decor {
            spans.append(&mut d.spans);
        }
        // Unrounded, as a browser's table layout sums them; a hair over, so a cell at
        // its column's natural width never wraps its last word.
        let raw_widths = if inl.text.is_empty() {
            (0.0, 0.0)
        } else if span_styles.is_empty() && self.word_break == rune::WordBreak::Normal {
            rune::text::content_widths(&inl.text, &spans, font)
        } else {
            rune::text::content_widths_styled(
                &inl.text,
                &spans,
                &span_styles,
                font,
                rune::text::RichLayoutOptions::default().word_break(self.word_break),
            )
        };
        let (min, max) = self.emoji_content_widths(inl, font, raw_widths);
        let (min, max) = self.shortcut_content_widths(&resolved, &spans, &shortcuts, font, (min, max));
        let (min, max) = self.inline_decorations_content_widths(&resolved, &spans, decor.as_ref(), font, (min, max));
        let (min, max) = self.link_pill_content_widths(&resolved, &spans, &link_pills, font, (min, max));
        let (min, max) = self.link_icon_content_widths(&resolved, &spans, &link_pills, font, (min, max));
        // Closed code spans keep their non-hanging `CLOSE` padding in `inl.text`, so
        // `content_widths` already counts it; only a streaming open code span whose
        // closing pad was dropped by `stream::drop_closing_pad` still needs it added.
        let in_outer_or_code_link = |a: usize, b: usize| {
            (self.s.linked_code_chip.is_none() && code_ranges.binary_search(&(a, b)).is_ok()) || {
                let idx = resolved.links.partition_point(|l| l.0 <= a);
                idx > 0 && {
                    let l = &resolved.links[idx - 1];
                    b <= l.1 && (l.0 < a || b < l.1)
                }
            }
        };
        let open_end = resolved.spans.iter().any(|c| {
            let (a, b) = (c.0 as usize, c.1 as usize);
            c.2 == Style::Code
                && b >= resolved.text.len()
                && !in_outer_or_code_link(a, b)
                && !shortcuts.iter().any(|h| h.code_range == (a..b))
        });
        let pad = if open_end { self.s.inline_code_pad } else { 0.0 };
        (max + pad + 0.01, min + pad + 0.01)
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::markdown::table) fn measure_rows_batched(
        &self,
        reqs: &[RowReq<'_>],
        n: usize,
        head_font: TextStyle,
        body_font: TextStyle,
        has_metrics: bool,
        caches: &RefCell<TableMetricCaches>,
        is_settled: &mut impl FnMut() -> bool,
    ) -> Vec<Rc<RowWidths>> {
        let mut out: Vec<Option<Rc<RowWidths>>> = vec![None; reqs.len()];
        let mut misses: Vec<usize> = Vec::new();
        if has_metrics {
            let mut guard = caches.borrow_mut();
            for (idx, req) in reqs.iter().enumerate() {
                if let Some(hit) =
                    guard.row_widths.get(&req.rkey).cloned().filter(|h| h.natural.len() == n && h.fit.len() == n)
                {
                    out[idx] = Some(hit);
                } else {
                    misses.push(idx);
                }
            }
        } else {
            misses.extend(0..reqs.len());
        }
        if !misses.is_empty() {
            let can_fast_plain = self.inline_text.is_none() && self.emoji.is_none();
            let can_fast_code = can_fast_plain && self.code_link.is_none();
            let (mut need_head_tpl, mut need_body_tpl) = (false, false);
            if can_fast_code {
                'scan: for &req_idx in &misses {
                    let is_head = reqs[req_idx].kind == InlineBlockKind::TableHeader;
                    if (is_head && need_head_tpl) || (!is_head && need_body_tpl) {
                        continue;
                    }
                    if reqs[req_idx].cells.iter().take(n).any(|inl| single_padded_code_inner(inl).is_some()) {
                        if is_head {
                            need_head_tpl = true;
                        } else {
                            need_body_tpl = true;
                        }
                        if need_head_tpl && need_body_tpl {
                            break 'scan;
                        }
                    }
                }
            }
            let head_tpl = need_head_tpl.then(|| self.cached_code_cell_template(head_font)).flatten();
            let body_tpl = need_body_tpl.then(|| self.cached_code_cell_template(body_font)).flatten();
            let mut pending: Vec<(usize, Vec<f32>, Vec<f32>)> =
                misses.iter().map(|&idx| (idx, vec![0.0f32; n], vec![0.0f32; n])).collect();
            let mut slow: Vec<(usize, usize)> = Vec::new();
            let opts = rune::text::RichLayoutOptions::default().word_break(self.word_break);
            if can_fast_plain {
                rune::text::with_content_widths(|batch| {
                    let mut ss_buf: Vec<rune::SpanStyle> = Vec::new();
                    for (mp, (req_idx, natural, fit)) in pending.iter_mut().enumerate() {
                        let req = &reqs[*req_idx];
                        let tpl = if req.kind == InlineBlockKind::TableHeader {
                            head_tpl.as_deref()
                        } else {
                            body_tpl.as_deref()
                        };
                        for (j, inl) in req.cells.iter().take(n).enumerate() {
                            if inl.text.is_empty() {
                                continue;
                            }
                            if let Some((nat, f)) =
                                self.measure_cell_fast(batch, &mut ss_buf, inl, req.font, tpl, opts)
                            {
                                natural[j] = nat;
                                fit[j] = f;
                            } else {
                                slow.push((mp, j));
                            }
                        }
                    }
                });
            } else {
                for (mp, (req_idx, _, _)) in pending.iter().enumerate() {
                    for (j, inl) in reqs[*req_idx].cells.iter().take(n).enumerate() {
                        if !inl.text.is_empty() || self.inline_text.is_some() {
                            slow.push((mp, j));
                        }
                    }
                }
            }
            for (mp, j) in slow {
                let req = &reqs[pending[mp].0];
                let images = req.maps.get(j).map_or(&[][..], |m| &*m.1);
                let (nat, f) = self.measure_cell_slow(&req.cells[j], images, req.font, req.kind, req.color);
                pending[mp].1[j] = nat;
                pending[mp].2[j] = f;
            }
            let any_store = has_metrics && pending.iter().any(|(idx, _, _)| reqs[*idx].store);
            let do_store = any_store && is_settled();
            let mut guard = do_store.then(|| caches.borrow_mut());
            for (req_idx, natural, fit) in pending {
                let rw = Rc::new(RowWidths { natural: natural.into_boxed_slice(), fit: fit.into_boxed_slice() });
                if reqs[req_idx].store
                    && let Some(g) = guard.as_mut()
                {
                    g.row_widths.insert(reqs[req_idx].rkey, rw.clone(), 8 * n + 48);
                }
                out[req_idx] = Some(rw);
            }
        }
        out.into_iter().map(|rw| rw.expect("measured or cached")).collect()
    }

    /// Direct uncached column measurement for root-memoized static tables: accumulates header and
    /// body maxima into one scratch buffer without hashing rows or touching `TableMetricCaches`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn measure_columns_direct(
        &self,
        head_cells: &[Inline],
        head_maps: &[SpanMap],
        rows: &[Vec<Inline>],
        row_maps: &[Vec<SpanMap>],
        n: usize,
        head_font: TextStyle,
        body_font: TextStyle,
        cap: f32,
        head_x: f32,
    ) -> Rc<Columns> {
        let mut buf = vec![0.0f32; 4 * n];
        let (head_nat, rest) = buf.split_at_mut(n);
        let (head_fit, rest) = rest.split_at_mut(n);
        let (body_nat, body_fit) = rest.split_at_mut(n);
        let can_fast_plain = self.inline_text.is_none() && self.emoji.is_none();
        let can_fast_code = can_fast_plain && self.code_link.is_none();
        let need_head_tpl = can_fast_code && head_cells.iter().take(n).any(|inl| single_padded_code_inner(inl).is_some());
        let need_body_tpl =
            can_fast_code && rows.iter().any(|r| r.iter().take(n).any(|inl| single_padded_code_inner(inl).is_some()));
        let head_tpl = need_head_tpl.then(|| self.cached_code_cell_template(head_font)).flatten();
        let body_tpl = need_body_tpl.then(|| self.cached_code_cell_template(body_font)).flatten();
        if can_fast_plain {
            // `row_idx == 0` is the header; `row_idx >= 1` is body row `row_idx - 1`.
            let mut slow: Vec<(usize, usize)> = Vec::new();
            let opts = rune::text::RichLayoutOptions::default().word_break(self.word_break);
            rune::text::with_content_widths(|batch| {
                let mut ss_buf: Vec<rune::SpanStyle> = Vec::new();
                for (j, inl) in head_cells.iter().take(n).enumerate() {
                    if inl.text.is_empty() { continue; }
                    if let Some((nat, f)) =
                        self.measure_cell_fast(batch, &mut ss_buf, inl, head_font, head_tpl.as_deref(), opts)
                    {
                        head_nat[j] = nat;
                        head_fit[j] = f;
                    } else {
                        slow.push((0, j));
                    }
                }
                for (i, cells) in rows.iter().enumerate() {
                    for (j, inl) in cells.iter().take(n).enumerate() {
                        if inl.text.is_empty() { continue; }
                        if let Some((nat, f)) =
                            self.measure_cell_fast(batch, &mut ss_buf, inl, body_font, body_tpl.as_deref(), opts)
                        {
                            body_nat[j] = body_nat[j].max(nat);
                            body_fit[j] = body_fit[j].max(f);
                        } else {
                            slow.push((i + 1, j));
                        }
                    }
                }
            });
            for (row_idx, j) in slow {
                if row_idx == 0 {
                    let images = head_maps.get(j).map_or(&[][..], |m| &*m.1);
                    let (nat, f) = self.measure_cell_slow(
                        &head_cells[j],
                        images,
                        head_font,
                        InlineBlockKind::TableHeader,
                        self.s.table_head_text,
                    );
                    head_nat[j] = nat;
                    head_fit[j] = f;
                } else {
                    let i = row_idx - 1;
                    let images = row_maps.get(i).and_then(|rm| rm.get(j)).map_or(&[][..], |m| &*m.1);
                    let (nat, f) =
                        self.measure_cell_slow(&rows[i][j], images, body_font, InlineBlockKind::TableCell, self.s.text);
                    body_nat[j] = body_nat[j].max(nat);
                    body_fit[j] = body_fit[j].max(f);
                }
            }
        } else {
            let allow_empty = self.inline_text.is_some();
            for (j, inl) in head_cells.iter().take(n).enumerate() {
                if !inl.text.is_empty() || allow_empty {
                    let images = head_maps.get(j).map_or(&[][..], |m| &*m.1);
                    let (nat, f) =
                        self.measure_cell_slow(inl, images, head_font, InlineBlockKind::TableHeader, self.s.table_head_text);
                    head_nat[j] = nat;
                    head_fit[j] = f;
                }
            }
            for (i, cells) in rows.iter().enumerate() {
                let maps = row_maps.get(i).map_or(&[][..], Vec::as_slice);
                for (j, inl) in cells.iter().take(n).enumerate() {
                    if !inl.text.is_empty() || allow_empty {
                        let images = maps.get(j).map_or(&[][..], |m| &*m.1);
                        let (nat, f) =
                            self.measure_cell_slow(inl, images, body_font, InlineBlockKind::TableCell, self.s.text);
                        body_nat[j] = body_nat[j].max(nat);
                        body_fit[j] = body_fit[j].max(f);
                    }
                }
            }
        }
        let has_body = !rows.is_empty();
        let body_x = self.s.table_pad[0];
        let (mut natural, mut min, mut fit) = (Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n));
        for j in 0..n {
            let h_left = self.pad_left(j, head_x);
            let hn = head_nat[j] + h_left + head_x;
            let hm = head_fit[j].min(cap) + h_left + head_x;
            let hf = head_fit[j] + h_left + head_x;
            if has_body {
                let b_left = self.pad_left(j, body_x);
                natural.push(hn.max(body_nat[j] + b_left + body_x));
                min.push(hm.max(body_fit[j].min(cap) + b_left + body_x));
                fit.push(hf.max(body_fit[j] + b_left + body_x));
            } else {
                natural.push(hn);
                min.push(hm);
                fit.push(hf);
            }
        }
        Rc::new(Columns { natural, min, fit })
    }
}
