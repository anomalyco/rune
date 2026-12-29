//! Zero-ULP ASCII and sentinel-verified padded inline-code fast paths for
//! [`TextSystem::content_widths_styled`].

use crate::engine::ascii_table::AsciiShapeTable;
use crate::engine::break_table::{chromium_break_override, unicode_line_breaks};
use crate::engine::shaped::{LogicalItem, ShapedParagraph};
use crate::engine::unicode::Whitespace;
use crate::measure::cache::{
    MeasureScope, PaddedCodeKeyRef, PaddedCodeMetrics, canon_f32_bits, padded_code_get,
    padded_code_insert, scope_of,
};
use crate::paragraphs::AsciiLine;
use crate::*;

const PADDED_CODE_OPEN: &str = "\u{202f}\u{202f}\u{2066}";
const PADDED_CODE_CLOSE: &str = "\u{2069}\u{202f}\u{202f}";
const PADDED_CODE_PAD_LEN: usize = "\u{202f}\u{202f}".len();
const PADDED_CODE_OPEN_LEN: usize = PADDED_CODE_OPEN.len();
const PADDED_CODE_CLOSE_LEN: usize = PADDED_CODE_CLOSE.len();

#[inline]
const fn is_hanging_ws(ws: Whitespace) -> bool {
    matches!(
        ws,
        Whitespace::Space
            | Whitespace::Tab
            | Whitespace::IdeographicSpace
            | Whitespace::OtherSpaceSeparator
            | Whitespace::Newline
    )
}

/// Scans `bytes` for printable ASCII (`0x20..0x7f`), returning its 128-bit presence mask.
#[inline]
pub(crate) fn scan_printable_ascii_mask(bytes: &[u8]) -> Option<u128> {
    let mut mask = 0_u128;
    for &b in bytes {
        if b.wrapping_sub(0x20) >= 95 {
            return None;
        }
        mask |= 1_u128 << b;
    }
    Some(mask)
}

/// Exact `f32` `(min-content, max-content)` accumulator matching `scan_min_content_range` (at
/// `max_width = Some(0.0)`) and Stage-2 line breaking (at `max_width = None`) for `preserve_ws`
/// printable-ASCII runs with strictly positive atom advances.
struct AsciiWidthAcc {
    x: f32,
    min_w: f32,
    max_x: f32,
    tail: [f32; 16],
    tail_len: usize,
    wrap_anywhere: bool,
}

impl AsciiWidthAcc {
    #[inline]
    const fn new(wrap_anywhere: bool) -> Self {
        Self {
            x: 0.0,
            min_w: 0.0,
            max_x: 0.0,
            tail: [0.0; 16],
            tail_len: 0,
            wrap_anywhere,
        }
    }

    #[inline]
    fn emit_line(&mut self, is_eof: bool) -> Option<()> {
        let mut raw_hang = 0.0_f32;
        for &sp in self.tail[..self.tail_len].iter().rev() {
            raw_hang += sp;
        }
        let hanging = if is_eof {
            raw_hang - (raw_hang - raw_hang.min(self.x).max(0.0))
        } else {
            raw_hang
        };
        let lw = self.x - hanging;
        if !lw.is_finite() {
            return None;
        }
        if lw > self.min_w {
            self.min_w = lw;
        }
        self.x = 0.0;
        self.tail_len = 0;
        Some(())
    }

    #[inline]
    fn push(&mut self, bytes: &[u8], start: usize, adv: f32) -> Option<()> {
        if !(adv.is_finite() && adv > 0.0) {
            return None;
        }
        let b = bytes[start];
        let is_space = b == b' ';
        if self.x != 0.0 && start > 0 && !is_space {
            let pp = (start >= 2).then(|| char::from(bytes[start - 2]));
            if unicode_line_breaks() { return None; }
            let is_sw = chromium_break_override(pp, char::from(bytes[start - 1]), char::from(b))?;
            if is_sw || self.wrap_anywhere {
                if !(self.x + adv).is_finite() {
                    return None;
                }
                self.emit_line(false)?;
            }
        }
        let next_x = self.x + adv;
        let next_max = self.max_x + adv;
        if !next_x.is_finite() || !next_max.is_finite() || next_max == f32::MAX {
            return None;
        }
        self.x = next_x;
        self.max_x = next_max;
        if is_space {
            if self.tail_len == self.tail.len() {
                return None;
            }
            self.tail[self.tail_len] = adv;
            self.tail_len += 1;
        } else {
            self.tail_len = 0;
        }
        Some(())
    }

    #[inline]
    fn finish(mut self) -> Option<(f32, f32)> {
        if self.x != 0.0 {
            self.emit_line(true)?;
        }
        Some((self.min_w, self.max_x))
    }
}

/// Parameters describing a single Markdown `OPEN + ascii + CLOSE` inline-code span.
#[derive(Clone, Copy)]
pub(crate) struct PaddedCodeParams<'a> {
    pub(crate) style: TextStyle,
    pub(crate) pad_size: Option<f32>,
    pub(crate) pad_letter_spacing: Option<f32>,
    pub(crate) code_weight: Option<f32>,
    pub(crate) code_size: Option<f32>,
    pub(crate) code_features: &'a [([u8; 4], u16)],
    pub(crate) options: RichLayoutOptions,
}

impl<'a> PaddedCodeParams<'a> {
    #[inline]
    fn finite_ok(&self) -> bool {
        self.style.size.is_finite()
            && self.style.size > 0.0
            && self.pad_size.is_none_or(|s| s.is_finite() && s >= 0.0)
            && self.pad_letter_spacing.is_none_or(f32::is_finite)
            && self.code_weight.is_none_or(f32::is_finite)
            && self.code_size.is_none_or(|s| s.is_finite() && s > 0.0)
            && self.options.has_default_font_extras()
    }

    #[inline]
    pub(crate) fn key_ref(&self) -> PaddedCodeKeyRef<'a> {
        PaddedCodeKeyRef::new(
            self.style,
            self.pad_size.map(canon_f32_bits),
            self.pad_letter_spacing.map(canon_f32_bits),
            self.code_weight.map(canon_f32_bits),
            self.code_size.map(canon_f32_bits),
            self.code_features,
            self.options,
        )
    }
}

#[inline]
pub(crate) fn scan_padded_code_inner(text: &str) -> Option<(&[u8], u128)> {
    let inner = text
        .strip_prefix(PADDED_CODE_OPEN)?
        .strip_suffix(PADDED_CODE_CLOSE)?;
    let bytes = inner.as_bytes();
    if bytes.is_empty()
        || bytes.len() > (u32::MAX as usize) - PADDED_CODE_OPEN_LEN - PADDED_CODE_CLOSE_LEN
    {
        return None;
    }
    let edge_ok = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    if !edge_ok(bytes[0]) || !edge_ok(bytes[bytes.len() - 1]) {
        return None;
    }
    let mut mask = 0_u128;
    for (i, &b) in bytes.iter().enumerate() {
        if !(0x21..0x7f).contains(&b) {
            return None;
        }
        if i > 0 {
            let pp = if i >= 2 {
                Some(char::from(bytes[i - 2]))
            } else {
                Some('\u{2066}')
            };
            if unicode_line_breaks() || chromium_break_override(pp, char::from(bytes[i - 1]), char::from(b)) != Some(false) {
                return None;
            }
        }
        mask |= 1_u128 << b;
    }
    Some((bytes, mask))
}

/// Evaluates exact `(min-content, max-content)` widths for `OPEN + inner + CLOSE` against a
/// sentinel-verified [`PaddedCodeMetrics`] record.
pub(crate) fn eval_padded_ascii_code(
    text: &str,
    bytes: &[u8],
    mask: u128,
    m: &PaddedCodeMetrics,
) -> Option<(f32, f32)> {
    let range = PADDED_CODE_OPEN_LEN..PADDED_CODE_OPEN_LEN + bytes.len();
    if !m
        .table
        .can_shape_or_punct_in_context(text.as_bytes(), range, mask, false, true, false)
    {
        return None;
    }
    let mut acc = 0.0_f32;
    for a in m.open_advs {
        acc += a;
    }
    for (i, &b) in bytes.iter().enumerate() {
        let mut x_adv = m.table.base_x_advance(b);
        if m.has_kern
            && let Some(&nb) = bytes.get(i + 1)
        {
            x_adv += m.table.pair_delta(b, nb);
        }
        let adv = (x_adv as f32) * m.px_scale + m.letter_spacing;
        if !(adv.is_finite() && adv > 0.0) {
            return None;
        }
        acc += adv;
    }
    for a in m.close_advs {
        acc += a;
    }
    if !(acc.is_finite() && acc < f32::MAX) {
        return None;
    }
    let hanging = m.close_hang - (m.close_hang - m.close_hang.min(acc).max(0.0));
    let lw = acc - hanging;
    if !lw.is_finite() {
        return None;
    }
    Some((if lw <= 0.0 { 0.0 } else { lw }, acc))
}

fn build_padded_spans(inner_len: usize, p: &PaddedCodeParams<'_>) -> ([Span; 3], Vec<SpanStyle>) {
    let end = PADDED_CODE_OPEN_LEN + inner_len;
    let total = end + PADDED_CODE_CLOSE_LEN;
    let mut lead = Span::new(0, PADDED_CODE_OPEN_LEN);
    lead.size = p.pad_size;
    let mut trail = Span::new(end, total);
    trail.size = p.pad_size;
    let mut code = Span::new(PADDED_CODE_OPEN_LEN, end).mono();
    code.weight = p.code_weight;
    code.size = p.code_size;
    let mut ss = Vec::with_capacity(3);
    if let Some(ls) = p.pad_letter_spacing {
        ss.push(SpanStyle::new(0, PADDED_CODE_PAD_LEN).letter_spacing(ls));
    }
    if !p.code_features.is_empty() {
        ss.push(
            SpanStyle::new(PADDED_CODE_OPEN_LEN, end).features(p.code_features.iter().copied()),
        );
    }
    if let Some(ls) = p.pad_letter_spacing {
        ss.push(SpanStyle::new(total - PADDED_CODE_PAD_LEN, total).letter_spacing(ls));
    }
    ([lead, trail, code], ss)
}

#[inline]
const fn norm_zero(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

fn verify_sample_clusters(
    shaped: &ShapedParagraph,
    cluster_base: usize,
    byte_base: usize,
    sb: &[u8],
    table: &AsciiShapeTable,
    px_scale: f32,
    ls: f32,
    ws: f32,
    has_kern: bool,
) -> bool {
    for (i, &b) in sb.iter().enumerate() {
        let c = shaped.clusters[cluster_base + i];
        let mut x_adv = table.base_x_advance(b);
        if has_kern && let Some(&nb) = sb.get(i + 1) {
            x_adv += table.pair_delta(b, nb);
        }
        let extra = if ws != 0.0 && b == b' ' { ls + ws } else { ls };
        let expected = (x_adv as f32) * px_scale + extra;
        if c.byte_start as usize != byte_base + i
            || c.byte_len != 1
            || c.is_ligature_cont()
            || c.advance.to_bits() != expected.to_bits()
        {
            return false;
        }
    }
    true
}

fn run_matches_sample(
    shaped: &ShapedParagraph,
    ri: usize,
    s_shaped: &ShapedParagraph,
    ls_bits: u32,
    ws_bits: u32,
) -> bool {
    let (r, sr) = (&shaped.runs[ri], &s_shaped.runs[0]);
    let (Some(f), Some(sf)) = (
        shaped.faces.get(r.face_id as usize),
        s_shaped.faces.get(sr.face_id as usize),
    ) else {
        return false;
    };
    let si = shaped.run_style_indices.get(ri).copied().unwrap_or(0);
    let Some(sm) = shaped.span_metrics.get(si as usize) else {
        return false;
    };
    shaped.span_preserve_ws(si)
        && f.blob.id() == sf.blob.id()
        && f.index == sf.index
        && f.synthesis == sf.synthesis
        && r.synth_bold == sr.synth_bold
        && r.font_size.to_bits() == sr.font_size.to_bits()
        && shaped.run_coords(ri) == s_shaped.run_coords(0)
        && norm_zero(sm.letter_spacing).to_bits() == ls_bits
        && norm_zero(sm.word_spacing).to_bits() == ws_bits
}

fn extract_padded_edges(
    shaped: &ShapedParagraph,
    inner_len: usize,
) -> Option<(usize, [f32; 3], [f32; 3])> {
    if shaped.base_level.is_rtl()
        || !shaped.inline_boxes.is_empty()
        || !shaped.ligature_advances().is_empty()
        || shaped.logical_item_count() != shaped.runs.len()
        || shaped.clusters.len() != 3 + inner_len + 3
        || (!shaped.logical_items().is_empty()
            && !shaped
                .logical_items()
                .iter()
                .enumerate()
                .all(|(i, it)| *it == LogicalItem::TextRun(i as u32)))
        || shaped.runs.iter().any(|r| r.bidi_level.is_rtl())
    {
        return None;
    }
    let end = PADDED_CODE_OPEN_LEN + inner_len;
    let mid_ri = shaped.runs.iter().position(|r| {
        r.byte_start as usize == PADDED_CODE_OPEN_LEN && r.byte_end as usize == end
    })?;
    // Trailing `CLOSE` runs must stay at `base_level` so `compute_hanging_whitespace` scans them.
    if shaped.runs[(mid_ri + 1)..]
        .iter()
        .any(|r| r.bidi_level != shaped.base_level)
    {
        return None;
    }
    let mid = &shaped.runs[mid_ri];
    if mid.has_multi_span() || mid.cluster_start != 3 || mid.cluster_end as usize != 3 + inner_len {
        return None;
    }
    let mut open_advs = [0.0_f32; 3];
    for (k, slot) in open_advs.iter_mut().enumerate() {
        let c = shaped.clusters[k];
        if c.byte_start as usize != k * 3
            || c.byte_len != 3
            || c.is_ligature_cont()
            || !(c.advance.is_finite() && c.advance >= 0.0)
        {
            return None;
        }
        *slot = c.advance;
    }
    let close_ci = 3 + inner_len;
    let mut close_advs = [0.0_f32; 3];
    for (k, slot) in close_advs.iter_mut().enumerate() {
        let c = shaped.clusters[close_ci + k];
        if c.byte_start as usize != end + k * 3
            || c.byte_len != 3
            || c.is_ligature_cont()
            || !(c.advance.is_finite() && c.advance >= 0.0)
        {
            return None;
        }
        *slot = c.advance;
    }
    Some((mid_ri, open_advs, close_advs))
}
impl TextSystem {
    #[inline]
    pub(crate) fn can_fast_plain_ascii_widths(
        &self,
        style: TextStyle,
        options: RichLayoutOptions,
    ) -> bool {
        !self.has_measurer()
            && options.language.is_none()
            && self.font_state.language.is_none()
            && options.align == Alignment::Start
            && options.line_height_mode == LineHeightMode::Relative
            && !options.wrap_trailing_spaces
            && options.text_box_trim == crate::TextBoxTrim::None
            && matches!(
                options.text_dir(),
                TextDir::Auto | TextDir::Fixed(Flow::Ltr) | TextDir::ByteOrder
            )
            && self.font_state.script_fallbacks.is_empty()
            && style.size.is_finite()
            && style.size > 0.0
    }

    /// Computes exact 0-ULP `(min-content, max-content)` widths for unstyled printable ASCII via
    /// the cached `AsciiShapePlan` (or `AsciiFastBreak` on unkerned fixed-pitch faces), reusing
    /// `AsciiFallbackFace::shape_ltr_atoms` for guarded contextual/ligature dirty spans.
    pub(crate) fn try_content_widths_plain_ascii(
        &mut self,
        text: &str,
        style: TextStyle,
        options: RichLayoutOptions,
        ascii_hint: Option<&Rc<AsciiLine>>,
    ) -> Option<(f32, f32)> {
        let bytes = text.as_bytes();
        if bytes.is_empty() {
            return None;
        }
        if ascii_hint.is_none() {
            self.follow_global_epochs();
        }
        if !self.can_fast_plain_ascii_widths(style, options) {
            return None;
        }
        let used_mask = scan_printable_ascii_mask(bytes)?;
        let owned;
        let ascii = match ascii_hint {
            Some(a) => a.as_ref(),
            None => {
                owned = self.ascii_line(style, 1.0, options.wrap_anywhere)?;
                owned.as_ref()
            }
        };
        let mut acc = AsciiWidthAcc::new(options.wrap_anywhere);
        if let Some(plan) = ascii.shape_plan.as_ref() {
            if plan.table.can_shape(bytes, used_mask, true, true) {
                for (i, &b) in bytes.iter().enumerate() {
                    acc.push(bytes, i, plan.char_advance(b, bytes.get(i + 1).copied()))?;
                }
                return acc.finish();
            }
            if options.wrap_anywhere || (used_mask & !plan.table.eligible_mask) != 0 {
                return None;
            }
            let face = plan.face.as_deref()?;
            if let Some(seg) = plan.table.plan_segments(bytes, used_mask, true, true) {
                let mut cursor = 0_usize;
                for &(ds_u32, de_u32) in seg.dirty_spans() {
                    let (ds, de) = (ds_u32 as usize, de_u32 as usize);
                    if ds < cursor || de > bytes.len() {
                        return None;
                    }
                    for i in cursor..ds {
                        acc.push(
                            bytes,
                            i,
                            plan.char_advance(bytes[i], bytes.get(i + 1).copied()),
                        )?;
                    }
                    let atoms =
                        face.shape_ltr_atoms(&bytes[ds..de], &bytes[..ds], &bytes[de..], plan)?;
                    let mut rel = 0_usize;
                    for &(rel_end, adv) in atoms.iter() {
                        acc.push(bytes, ds + rel, adv)?;
                        rel = rel_end as usize;
                    }
                    cursor = de;
                }
                for i in cursor..bytes.len() {
                    acc.push(
                        bytes,
                        i,
                        plan.char_advance(bytes[i], bytes.get(i + 1).copied()),
                    )?;
                }
                return acc.finish();
            }
            if bytes.len() <= 64
                && let Some(atoms) = face.shape_ltr_atoms(bytes, &[], &[], plan)
            {
                let mut start = 0_usize;
                for &(end, adv) in atoms.iter() {
                    acc.push(bytes, start, adv)?;
                    start = end as usize;
                }
                return acc.finish();
            }
            return None;
        }
        if ascii.can_fast_break(bytes, used_mask, true, true) {
            for (i, &b) in bytes.iter().enumerate() {
                acc.push(bytes, i, ascii.advance[(b - 0x20) as usize])?;
            }
            return acc.finish();
        }
        None
    }

    /// Looks up or sentinel-probes [`PaddedCodeMetrics`] under `scope`, returning
    /// `(entry, cacheable, scope_changed)`.
    pub(crate) fn resolve_padded_ascii_code(
        &mut self,
        scope: &mut MeasureScope,
        params: &PaddedCodeParams<'_>,
    ) -> (Option<PaddedCodeMetrics>, bool, bool) {
        if !self.can_fast_plain_ascii_widths(params.style, params.options)
            || params.options.wrap_anywhere
            || !params.finite_ok()
        {
            return (None, false, false);
        }
        let key_ref = params.key_ref();
        let scope_before = *scope;
        if let Some(cached) = padded_code_get(scope_before, &key_ref) {
            return (cached, true, false);
        }
        let unresolved_before = self.font_state.has_unresolved_or_pending_fallback();
        let probed = self.probe_padded_ascii_code(params);
        let scope_after = scope_of(self);
        let changed = scope_after != scope_before;
        *scope = scope_after;
        let stable =
            !changed && self.font_state.has_unresolved_or_pending_fallback() == unresolved_before;
        if stable {
            padded_code_insert(scope_after, key_ref.to_owned(), probed.clone());
        }
        (probed, stable, changed)
    }

    /// Computes exact 0-ULP `(min-content, max-content)` widths for a single
    /// `OPEN + ascii + CLOSE` inline-code span via a sentinel-verified cached metric entry.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn content_widths_padded_ascii_code(
        &mut self,
        text: &str,
        params: PaddedCodeParams<'_>,
    ) -> Option<(f32, f32)> {
        let (bytes, mask) = scan_padded_code_inner(text)?;
        self.follow_global_epochs();
        let mut scope = scope_of(self);
        let (metrics, _, _) = self.resolve_padded_ascii_code(&mut scope, &params);
        eval_padded_ascii_code(text, bytes, mask, &metrics?)
    }

    #[inline]
    fn probe_layout(
        &mut self,
        input: &TextInput<'_>,
        max_width: Option<f32>,
        align: Alignment,
    ) -> Rc<BrokenParagraph> {
        self.layout_input_mode(
            input,
            1.0,
            max_width,
            align,
            Keep::Owned,
            false,
            false,
            true,
        )
    }

    fn probe_padded_ascii_code(&mut self, p: &PaddedCodeParams<'_>) -> Option<PaddedCodeMetrics> {
        let opts = p.options;
        // 1. Capture `AsciiShapeTable` and `px_scale` from a standalone 187-byte ASCII sample
        //    (`>= ASCII_WARMUP_BYTES = 64`, so it builds on run 1 even on a cold `TextSystem`)
        //    with no trailing `CLOSE` run to overwrite `last_ascii_table`.
        let mut sample = String::with_capacity(94 * 2 - 1);
        for b in 0x21u8..0x7f {
            if b > 0x21 {
                sample.push(' ');
            }
            sample.push(char::from(b));
        }
        let inner_len = sample.len();
        let mut code_span = Span::new(0, inner_len).mono();
        code_span.weight = p.code_weight;
        code_span.size = p.code_size;
        let sample_spans = [code_span];
        let sample_ss_buf;
        let sample_ss: &[SpanStyle] = if p.code_features.is_empty() {
            &[]
        } else {
            sample_ss_buf =
                [SpanStyle::new(0, inner_len).features(p.code_features.iter().copied())];
            &sample_ss_buf
        };
        let sample_input = TextInput {
            span_styles: sample_ss,
            mono_tab_columns: opts.mono_tab_columns,
            line_height_mode: opts.line_height_mode,
            wrap_anywhere: false,
            dir: opts.text_dir(),
            language: opts.language,
            ..TextInput::plain(&sample, &sample_spans, p.style)
        };
        self.engine_scratch.shaper.clear_last_ascii_table();
        let l_sample = self.probe_layout(&sample_input, None, opts.align);
        let (table, px_scale) = self
            .engine_scratch
            .shaper
            .take_last_ascii_table()
            .filter(|(_, s)| s.is_finite() && *s > 0.0)?;
        let s_shaped = &l_sample.shaped;
        if s_shaped.runs.len() != 1
            || s_shaped.base_level.is_rtl()
            || !s_shaped.inline_boxes.is_empty()
            || !s_shaped.ligature_advances().is_empty()
            || s_shaped.clusters.len() != inner_len
        {
            return None;
        }
        let s_run = &s_shaped.runs[0];
        if s_run.has_multi_span()
            || s_run.bidi_level.is_rtl()
            || s_run.byte_start != 0
            || s_run.byte_end as usize != inner_len
            || s_run.cluster_start != 0
            || s_run.cluster_end as usize != inner_len
        {
            return None;
        }
        let s_si = s_shaped.run_style_indices.first().copied().unwrap_or(0);
        let s_sm = s_shaped.span_metrics.get(s_si as usize)?;
        if !s_shaped.span_preserve_ws(s_si)
            || !s_sm.letter_spacing.is_finite()
            || !s_sm.word_spacing.is_finite()
        {
            return None;
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
        if crate::fonts::platform_face::is_blob(
            s_shaped.faces.get(s_run.face_id as usize)?.blob.id(),
        ) {
            return None;
        }
        let ls = norm_zero(s_sm.letter_spacing);
        let ws = norm_zero(s_sm.word_spacing);
        let has_kern = table.has_any_kerning();
        let sb = sample.as_bytes();
        if !verify_sample_clusters(s_shaped, 0, 0, sb, &table, px_scale, ls, ws, has_kern) {
            return None;
        }
        // 2. Probe `OPEN + "a" + CLOSE` at `Some(0.0)` (then rebreak to `None`) to verify edge
        //    clusters, trailing `U+202F` hanging whitespace, and exact `mid_run` identity.
        let mut sentinel = String::with_capacity(PADDED_CODE_OPEN_LEN + 1 + PADDED_CODE_CLOSE_LEN);
        sentinel.push_str(PADDED_CODE_OPEN);
        sentinel.push('a');
        sentinel.push_str(PADDED_CODE_CLOSE);
        let (spans, ss) = build_padded_spans(1, p);
        let input = TextInput {
            content: &sentinel,
            spans: &spans,
            span_styles: &ss,
            ..sample_input
        };
        let mut l_min = self.probe_layout(&input, Some(0.0), opts.align);
        if l_min.lines().count() != 1 {
            return None;
        }
        let min_w = l_min.width();
        let (open_advs, close_advs, close_hang, sent_acc) = {
            let shaped = &l_min.shaped;
            let (mid_ri, open_advs, close_advs) = extract_padded_edges(shaped, 1)?;
            if shaped.clusters[1..].iter().any(|c| c.is_soft_wrap_before())
                || is_hanging_ws(shaped.clusters[4].whitespace())
                || !run_matches_sample(shaped, mid_ri, s_shaped, ls.to_bits(), ws.to_bits())
            {
                return None;
            }
            let mut close_hang = 0.0_f32;
            for ci in [6_usize, 5_usize] {
                let c = shaped.clusters[ci];
                if !is_hanging_ws(c.whitespace()) {
                    break;
                }
                let ri = shaped.runs[(mid_ri + 1)..]
                    .iter()
                    .position(|r| ci >= r.cluster_start as usize && ci < r.cluster_end as usize)?
                    + mid_ri
                    + 1;
                if !shaped.span_preserve_ws(shaped.cluster_style_index(ri, ci)) {
                    return None;
                }
                close_hang += c.advance;
            }
            let a_adv = (table.base_x_advance(b'a') as f32) * px_scale + ls;
            if !(close_hang.is_finite() && close_hang >= 0.0)
                || !(a_adv.is_finite() && a_adv > 0.0)
                || a_adv.to_bits() != shaped.clusters[3].advance.to_bits()
            {
                return None;
            }
            let mut acc = 0.0_f32;
            for a in open_advs.into_iter().chain([a_adv]).chain(close_advs) {
                acc += a;
            }
            if !(acc.is_finite() && acc < f32::MAX) {
                return None;
            }
            let sent_hang = close_hang - (close_hang - close_hang.min(acc).max(0.0));
            let lw = acc - sent_hang;
            let sent_min = if lw <= 0.0 { 0.0 } else { lw };
            if sent_min.to_bits() != min_w.to_bits() {
                return None;
            }
            (open_advs, close_advs, close_hang, acc)
        };
        let layout = Rc::get_mut(&mut l_min)?;
        let shaped = std::sync::Arc::clone(&layout.shaped);
        let bp = crate::engine::BreakParams {
            max_width: None,
            alignment: opts.align,
            alignment_options: crate::AlignmentOptions::default(),
            ..crate::engine::BreakParams::default()
        };
        self.engine_scratch.rebreak_into(layout, shaped, &bp);
        if sent_acc.to_bits() != layout.width().to_bits() {
            return None;
        }
        // 3. Probe `OPEN + sample + CLOSE` so lazy `ensure_punct` populates `table.punct` for any
        //    context-unsafe ASCII byte (such as `i`/`j`) and confirm edges/clusters match 0-ULP.
        let mut padded =
            String::with_capacity(PADDED_CODE_OPEN_LEN + inner_len + PADDED_CODE_CLOSE_LEN);
        padded.push_str(PADDED_CODE_OPEN);
        padded.push_str(&sample);
        padded.push_str(PADDED_CODE_CLOSE);
        let (spans2, ss2) = build_padded_spans(inner_len, p);
        let input2 = TextInput {
            content: &padded,
            spans: &spans2,
            span_styles: &ss2,
            ..sample_input
        };
        let l2 = self.probe_layout(&input2, None, opts.align);
        let s2 = &l2.shaped;
        let (mid2_ri, open2, close2) = extract_padded_edges(s2, inner_len)?;
        if open2.map(f32::to_bits) != open_advs.map(f32::to_bits)
            || close2.map(f32::to_bits) != close_advs.map(f32::to_bits)
            || !run_matches_sample(s2, mid2_ri, s_shaped, ls.to_bits(), ws.to_bits())
            || !verify_sample_clusters(
                s2,
                3,
                PADDED_CODE_OPEN_LEN,
                sb,
                &table,
                px_scale,
                ls,
                ws,
                has_kern,
            )
        {
            return None;
        }
        Some(PaddedCodeMetrics {
            open_advs,
            close_advs,
            close_hang,
            table,
            px_scale,
            letter_spacing: ls,
            has_kern,
        })
    }
}
