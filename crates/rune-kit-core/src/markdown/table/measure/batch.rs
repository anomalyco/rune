//! Batched table-row width measurement with plain-cell and single inline-code fast paths.

use super::super::col_motion;
use super::*;
use crate::markdown::parser::{CLOSE, OPEN, PAD};
use crate::markdown::shortcuts::parse_shortcut_strokes;

const OPEN_LEN: usize = OPEN.len();
const CLOSE_LEN: usize = CLOSE.len();
const PAD_LEN: usize = PAD.len();

#[derive(Clone)]
pub(in crate::markdown::table) struct CodeCellTpl {
    pad_size: Option<f32>,
    pad_ls: Option<f32>,
    code_span: Span,
    code_features: Option<rune::SpanStyle>,
}

/// 2-slot per-[`Renderer`] cache of settled [`CodeCellTpl`] values (header + body fonts) keyed by
/// `(font, MetricsKey)`. Backed by `RefCell` (no `thread_local!`, `!Sync` matching [`Renderer`]).
#[derive(Default)]
pub(in crate::markdown) struct CodeTplCache {
    slots: RefCell<[Option<(TextStyle, crate::MetricsKey, Option<CodeCellTpl>)>; 2]>,
    next: Cell<u8>,
}

impl CodeTplCache {
    #[inline]
    fn get(&self, font: TextStyle, key: crate::MetricsKey) -> Option<Option<CodeCellTpl>> {
        let slots = self.slots.borrow();
        for slot in slots.iter() {
            if let Some((f, mk, tpl)) = slot
                && *mk == key
                && *f == font
            {
                return Some(tpl.clone());
            }
        }
        None
    }

    fn insert(&self, font: TextStyle, key: crate::MetricsKey, tpl: Option<CodeCellTpl>) {
        let mut slots = self.slots.borrow_mut();
        let idx = slots
            .iter()
            .position(|s| s.as_ref().is_none_or(|(_, mk, _)| *mk != key))
            .unwrap_or_else(|| {
                let i = usize::from(self.next.get()) & 1;
                self.next.set((i as u8 + 1) & 1);
                i
            });
        slots[idx] = Some((font, key, tpl));
    }
}

pub(super) struct RowReq<'a> {
    pub(super) rkey: (u64, u64),
    pub(super) cells: &'a [Inline],
    pub(super) maps: &'a [SpanMap],
    pub(super) font: TextStyle,
    pub(super) kind: InlineBlockKind,
    pub(super) color: Color,
    pub(super) store: bool,
}

#[inline]
pub(in crate::markdown::table) fn single_padded_code_inner(inl: &Inline) -> Option<&str> {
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
        let [lead, trail, code_span]: [Span; 3] = spans.try_into().ok()?;
        if lead.start != 0
            || lead.end as usize != OPEN_LEN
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

    /// Returns the cached [`CodeCellTpl`] for `font` under the active settled [`MetricsKey`],
    /// computing and storing it once per draw so subsequent tables skip the sentinel build.
    pub(in crate::markdown::table) fn cached_code_cell_template(&self, font: TextStyle) -> Option<CodeCellTpl> {
        let pre = crate::metrics_key();
        if let Some(mk) = pre
            && let Some(hit) = self.code_tpl_cache.get(font, mk)
        {
            return hit;
        }
        let tpl = self.code_cell_template(font);
        if let Some(mk) = pre.filter(|&mk| crate::settled_metrics_key(mk.0) == Some(mk)) {
            self.code_tpl_cache.insert(font, mk, tpl.clone());
        }
        tpl
    }

    /// Builds the text element for a single padded inline-code table cell from `tpl`, matching the
    /// slow path's span order (`[lead, trail, code]`), `span_styles`, `isolate`, reveal, motion,
    /// selection, and `CodePad` `uncopied` ranges.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::markdown::table) fn single_padded_code_cell(
        &self,
        text: &str,
        inner_len: usize,
        tpl: &CodeCellTpl,
        font: TextStyle,
        color: Color,
        align: Align,
        live_cols: bool,
    ) -> El {
        let end = OPEN_LEN + inner_len;
        let total = end + CLOSE_LEN;
        let mut lead = Span::new(0, OPEN_LEN);
        lead.size = tpl.pad_size;
        let mut trail = Span::new(end, total);
        trail.size = tpl.pad_size;
        let mut code = tpl.code_span.clone();
        code.start = OPEN_LEN as u32;
        code.end = end as u32;
        let mut cell_text = rich(text.to_owned(), vec![lead, trail, code])
            .font(font)
            .color(color)
            .align(align)
            .wrap_greedy();
        if tpl.pad_ls.is_some() || tpl.code_features.is_some() {
            let mut styles = Vec::with_capacity(
                usize::from(tpl.pad_ls.is_some()) * 2 + usize::from(tpl.code_features.is_some()),
            );
            if let Some(ls) = tpl.pad_ls {
                styles.push(rune::SpanStyle::new(0, PAD_LEN).letter_spacing(ls));
            }
            if let Some(cf) = &tpl.code_features {
                styles.push(cf.with_range(OPEN_LEN as u32, end as u32));
            }
            if let Some(ls) = tpl.pad_ls {
                styles.push(rune::SpanStyle::new(total - PAD_LEN, total).letter_spacing(ls));
            }
            cell_text = cell_text.span_styles(styles);
        }
        if self.wrap_anywhere {
            cell_text = cell_text.wrap_anywhere();
        }
        // `single_padded_code_inner` covers `0..total` exclusively with `CodePad`/`Code`, so
        // `inline_dir_and_units` always produces `dir = None` and `runs = [0..total]`.
        let content = self.with_reveal(cell_text).w_full().isolate(0..total, rune::Direction::Ltr);
        let content = col_motion(content, live_cols);
        let content = self.select(content);
        if self.selectable {
            content.uncopied(0..OPEN_LEN).uncopied(end..total)
        } else {
            content
        }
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
        } else if span_styles.is_empty() {
            rune::text::content_widths(&inl.text, &spans, font)
        } else {
            rune::text::content_widths_styled(
                &inl.text,
                &spans,
                &span_styles,
                font,
                rune::text::RichLayoutOptions::default(),
            )
        };
        let (min, max) = self.emoji_content_widths(inl, font, raw_widths);
        let (min, max) = self.shortcut_content_widths(&resolved, &spans, &shortcuts, font, (min, max));
        let (min, max) = self.inline_decorations_content_widths(&resolved, &spans, decor.as_ref(), font, (min, max));
        let (min, max) = self.link_pill_content_widths(&resolved, &spans, &link_pills, font, (min, max));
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
    pub(super) fn measure_rows_batched(
        &self,
        reqs: &[RowReq<'_>],
        n: usize,
        head_font: TextStyle,
        body_font: TextStyle,
        has_metrics: bool,
        caches: &RefCell<TableMetricCaches>,
        is_settled: &mut impl FnMut() -> bool,
    ) -> Vec<RowWidths> {
        let mut out: Vec<Option<RowWidths>> = vec![None; reqs.len()];
        let mut misses: Vec<usize> = Vec::new();
        if has_metrics {
            let mut guard = caches.borrow_mut();
            for (idx, req) in reqs.iter().enumerate() {
                if let Some(hit) = guard.row_widths.get(&req.rkey).cloned().filter(|h| h.cols() == n) {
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
            let stride = n * 2;
            let mut pending = vec![0.0f32; misses.len() * stride];
            let mut slow: Vec<(usize, usize)> = Vec::new();
            let opts = rune::text::RichLayoutOptions::default();
            if can_fast_plain {
                rune::text::with_content_widths(|batch| {
                    let mut ss_buf: Vec<rune::SpanStyle> = Vec::new();
                    for (mp, &req_idx) in misses.iter().enumerate() {
                        let base = mp * stride;
                        let (natural, fit) = pending[base..base + stride].split_at_mut(n);
                        let req = &reqs[req_idx];
                        let tpl = if req.kind == InlineBlockKind::TableHeader {
                            head_tpl.as_ref()
                        } else {
                            body_tpl.as_ref()
                        };
                        for (j, inl) in req.cells.iter().take(n).enumerate() {
                            if inl.text.is_empty() {
                                continue;
                            }
                            if inl.spans.is_empty() && inl.links.is_empty() {
                                let (min, max) = batch.content_widths(&inl.text, &[], &[], req.font, opts);
                                natural[j] = max + 0.01;
                                fit[j] = min + 0.01;
                            } else if let Some(tpl) = tpl
                                && let Some(inner) = single_padded_code_inner(inl)
                                && (!self.s.shortcut_keycaps || parse_shortcut_strokes(inner).is_none())
                            {
                                let feats = tpl.code_features.as_ref().map_or(&[][..], |ss| ss.span_features());
                                let (min, max) = batch
                                    .content_widths_padded_ascii_code(
                                        &inl.text,
                                        req.font,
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
                                        let spans = [lead, trail, code];
                                        ss_buf.clear();
                                        if let Some(ls) = tpl.pad_ls {
                                            ss_buf.push(rune::SpanStyle::new(0, PAD_LEN).letter_spacing(ls));
                                        }
                                        if let Some(cf) = &tpl.code_features {
                                            ss_buf.push(cf.with_range(OPEN_LEN as u32, end as u32));
                                        }
                                        if let Some(ls) = tpl.pad_ls {
                                            ss_buf
                                                .push(rune::SpanStyle::new(total - PAD_LEN, total).letter_spacing(ls));
                                        }
                                        batch.content_widths(&inl.text, &spans, &ss_buf, req.font, opts)
                                    });
                                natural[j] = max + 0.01;
                                fit[j] = min + 0.01;
                            } else {
                                slow.push((mp, j));
                            }
                        }
                    }
                });
            } else {
                for (mp, &req_idx) in misses.iter().enumerate() {
                    for (j, inl) in reqs[req_idx].cells.iter().take(n).enumerate() {
                        if !inl.text.is_empty() || self.inline_text.is_some() {
                            slow.push((mp, j));
                        }
                    }
                }
            }
            for (mp, j) in slow {
                let req = &reqs[misses[mp]];
                let images = req.maps.get(j).map_or(&[][..], |m| &*m.1);
                let (nat, f) = self.measure_cell_slow(&req.cells[j], images, req.font, req.kind, req.color);
                let base = mp * stride;
                pending[base + j] = nat;
                pending[base + n + j] = f;
            }
            let any_store = has_metrics && misses.iter().any(|&idx| reqs[idx].store);
            let do_store = any_store && is_settled();
            let mut guard = do_store.then(|| caches.borrow_mut());
            for (mp, &req_idx) in misses.iter().enumerate() {
                let base = mp * stride;
                let rw = RowWidths::from_slice(&pending[base..base + stride]);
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
}
