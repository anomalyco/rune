//! Fast ASCII-advance cell tokenization, exact-width calibration, and greedy wrap simulation.
//!
//! Break opportunities faithfully mirror `rune-text`'s `chromium_break_override` table: spaces,
//! tabs, explicit newlines, CJK characters, and eligible ASCII hyphens (`'-'`). Slashes (`/`),
//! backslashes (`\`), `::`, and `_` are NOT treated as free soft breaks because `rune-text` does
//! not break after them without `wrap_anywhere` emergency breaking.

use rune::TextStyle;

use super::classify::{is_cjk, is_pad_char, is_short_ident_code, is_short_metric_code};
use super::profile::{Tok, WrapRes};
use crate::markdown::{Inline, MarkdownStyle, Style};

#[inline]
pub(super) fn code_font_for(s: &MarkdownStyle, base: TextStyle) -> TextStyle {
    TextStyle {
        size: base.size * s.inline_code_scale,
        weight: s.inline_code_weight,
        family: s.code_block.family,
        features: s.code_block.features,
        ..base
    }
}

struct FontAdv {
    style: TextStyle,
    ascii: Option<[f32; 95]>,
    space_w: f32,
}

impl FontAdv {
    fn new(style: TextStyle) -> Self {
        let ascii = rune::text::ascii_metrics(style).map(|(adv, _, _)| adv);
        let space_w = match &ascii {
            Some(adv) => finite_pos(adv[0]),
            None => finite_pos(rune::text::measure(" ", &[], style, None).0),
        };
        Self { style, ascii, space_w }
    }

    #[inline]
    fn width(&self, s: &str) -> f32 {
        if s.is_empty() {
            return 0.0;
        }
        if let Some(adv) = &self.ascii
            && s.bytes().all(|b| (0x20..0x7f).contains(&b))
        {
            let mut sum = 0.0f32;
            for b in s.bytes() {
                sum += adv[(b - 0x20) as usize];
            }
            return finite_pos(sum);
        }
        finite_pos(rune::text::measure(s, &[], self.style, None).0)
    }
}

#[inline]
fn finite_pos(x: f32) -> f32 {
    if x.is_finite() { x.max(0.0) } else { 0.0 }
}

pub(super) struct CellFonts {
    head: FontAdv,
    body: FontAdv,
    strong: FontAdv,
    strong_head: FontAdv,
    code_head: FontAdv,
    code_body: FontAdv,
    code_head_bold: FontAdv,
    code_body_bold: FontAdv,
    code_pad: f32,
}

impl CellFonts {
    pub(super) fn new(s: &MarkdownStyle, head: TextStyle, body: TextStyle) -> Self {
        let strong = TextStyle { weight: s.strong_weight, ..body };
        let strong_head = TextStyle { weight: s.strong_weight.max(head.weight), ..head };
        let ch = code_font_for(s, head);
        let cb = code_font_for(s, body);
        Self {
            head: FontAdv::new(head),
            body: FontAdv::new(body),
            strong: FontAdv::new(strong),
            strong_head: FontAdv::new(strong_head),
            code_head: FontAdv::new(ch),
            code_body: FontAdv::new(cb),
            code_head_bold: FontAdv::new(TextStyle { weight: 700.0, ..ch }),
            code_body_bold: FontAdv::new(TextStyle { weight: 700.0, ..cb }),
            code_pad: s.inline_code_pad,
        }
    }
}

/// Returns `true` when `rune-text`'s `chromium_break_override` allows a soft break immediately
/// after `b[i] == b'-'`, excluding `digit-digit` numeric ranges (protected by `no_wrap_ranges`).
#[inline]
fn can_break_after_hyphen(b: &[u8], i: usize) -> bool {
    if i + 1 >= b.len() {
        return false;
    }
    let after = b[i + 1];
    if !(0x21..=0x7e).contains(&after) {
        return false;
    }
    if matches!(after, b'$' | b'!' | b')' | b',' | b'.' | b'/' | b':' | b';' | b'?' | b']' | b'}') {
        return false;
    }
    if after.is_ascii_digit() {
        // `digit-digit` is glued by `no_wrap_ranges`; `letter-digit` breaks in Chromium.
        return i > 0 && b[i - 1].is_ascii_alphabetic();
    }
    true
}

fn push_hyphen_split(
    part: &str,
    f: &FontAdv,
    lead_pad: f32,
    trail_pad: f32,
    lines: &mut [Vec<Tok>],
    cur_tok: &mut f32,
    pending_sp: &mut f32,
    cur_seg: &mut bool,
) {
    let b = part.as_bytes();
    let mut seg_start = 0usize;
    let mut first = true;
    for i in 0..b.len() {
        if b[i] == b'-' && can_break_after_hyphen(b, i) {
            let after = i + 1;
            let sw = f.width(&part[seg_start..after]) + if first { lead_pad } else { 0.0 };
            *cur_tok += sw;
            let cur = lines.last_mut().expect("at least one line");
            let sp = if cur.is_empty() { 0.0 } else { *pending_sp };
            cur.push(Tok { w: *cur_tok, sp, seg: true });
            *cur_tok = 0.0;
            *pending_sp = 0.0;
            *cur_seg = false;
            seg_start = after;
            first = false;
        }
    }
    let pad = (if first { lead_pad } else { 0.0 }) + trail_pad;
    *cur_tok += f.width(&part[seg_start..]) + pad;
}

/// Tokenizes one cell into hard lines (`'\n'`) of [`Tok`], plus whether the cell contains CJK.
pub(super) fn tokenize_inline(inl: &Inline, is_head: bool, fonts: &CellFonts) -> (Vec<Vec<Tok>>, bool) {
    let base = if is_head { &fonts.head } else { &fonts.body };
    let code_pad = fonts.code_pad;

    let mut lines: Vec<Vec<Tok>> = vec![Vec::new()];
    let mut pending_sp = 0.0f32;
    let mut cur_tok = 0.0f32;
    let mut cur_seg = false;
    let mut has_cjk = false;

    let push_tok = |lines: &mut Vec<Vec<Tok>>, cur_tok: &mut f32, pending_sp: &mut f32, cur_seg: &mut bool| {
        if *cur_tok > 0.0 {
            let cur = lines.last_mut().expect("at least one line");
            let sp = if cur.is_empty() { 0.0 } else { *pending_sp };
            cur.push(Tok { w: *cur_tok, sp, seg: *cur_seg });
            *cur_tok = 0.0;
            *pending_sp = 0.0;
            *cur_seg = false;
        }
    };

    let text = inl.text.as_str();
    if text.is_empty() {
        return (lines, false);
    }

    let mut pos = 0usize;
    let len = text.len();
    while pos < len {
        let mut next = len;
        let mut in_pad = false;
        let mut in_code = false;
        let mut in_strong = false;
        for &(a32, b32, st) in &inl.spans {
            let (a, b) = (a32 as usize, b32 as usize);
            if a <= pos && pos < b {
                match st {
                    Style::CodePad => {
                        in_pad = true;
                        next = next.min(b);
                    }
                    Style::Code => {
                        in_code = true;
                        next = next.min(b);
                    }
                    Style::Strong => {
                        in_strong = true;
                        next = next.min(b);
                    }
                    _ => {}
                }
            } else if a > pos && matches!(st, Style::CodePad | Style::Code | Style::Strong) {
                next = next.min(a);
            }
        }
        let Some(slice) = text.get(pos..next) else {
            break;
        };
        pos = next;
        if in_pad {
            continue;
        }
        if in_code {
            let code_f = match (is_head, in_strong) {
                (true, true) => &fonts.code_head_bold,
                (true, false) => &fonts.code_head,
                (false, true) => &fonts.code_body_bold,
                (false, false) => &fonts.code_body,
            };
            let tr = slice.trim();
            if is_short_metric_code(tr) {
                cur_tok += code_f.width(slice) + code_pad * 2.0;
                continue;
            }
            let keep_ident = is_short_ident_code(tr);
            let has_ws = slice.bytes().any(|b| matches!(b, b' ' | b'\t' | b'\n'));
            let (lead_p, trail_p) = if has_ws { (code_pad * 0.75, code_pad * 0.75) } else { (code_pad, code_pad) };
            for (li, hline) in slice.split('\n').enumerate() {
                if li > 0 {
                    push_tok(&mut lines, &mut cur_tok, &mut pending_sp, &mut cur_seg);
                    lines.push(Vec::new());
                    pending_sp = 0.0;
                }
                let mut i = 0;
                let hb = hline.as_bytes();
                while i < hb.len() {
                    if matches!(hb[i], b' ' | b'\t') {
                        let start = i;
                        while i < hb.len() && matches!(hb[i], b' ' | b'\t') {
                            i += 1;
                        }
                        push_tok(&mut lines, &mut cur_tok, &mut pending_sp, &mut cur_seg);
                        pending_sp = pending_sp.max(code_f.width(&hline[start..i]));
                        continue;
                    }
                    let start = i;
                    while i < hb.len() && !matches!(hb[i], b' ' | b'\t') {
                        i += 1;
                    }
                    let part = &hline[start..i];
                    if !is_head && !keep_ident && part.contains('-') {
                        push_hyphen_split(
                            part, code_f, lead_p, trail_p, &mut lines, &mut cur_tok, &mut pending_sp, &mut cur_seg,
                        );
                    } else {
                        cur_tok += code_f.width(part) + lead_p + trail_p;
                    }
                }
            }
            continue;
        }

        let f = if in_strong {
            if is_head { &fonts.strong_head } else { &fonts.strong }
        } else {
            base
        };
        for (li, hline) in slice.split('\n').enumerate() {
            if li > 0 {
                push_tok(&mut lines, &mut cur_tok, &mut pending_sp, &mut cur_seg);
                lines.push(Vec::new());
                pending_sp = 0.0;
            }
            if hline.is_ascii() {
                let hb = hline.as_bytes();
                let mut i = 0;
                while i < hb.len() {
                    if matches!(hb[i], b' ' | b'\t') {
                        while i < hb.len() && matches!(hb[i], b' ' | b'\t') {
                            i += 1;
                        }
                        push_tok(&mut lines, &mut cur_tok, &mut pending_sp, &mut cur_seg);
                        pending_sp = pending_sp.max(base.space_w);
                    } else {
                        let start = i;
                        while i < hb.len() && !matches!(hb[i], b' ' | b'\t') {
                            i += 1;
                        }
                        let part = &hline[start..i];
                        if part.contains('-') {
                            push_hyphen_split(
                                part, f, 0.0, 0.0, &mut lines, &mut cur_tok, &mut pending_sp, &mut cur_seg,
                            );
                        } else {
                            cur_tok += f.width(part);
                        }
                    }
                }
            } else {
                let flush_run = |part: &str, lines: &mut Vec<Vec<Tok>>, cur_tok: &mut f32, pending_sp: &mut f32, cur_seg: &mut bool| {
                    if part.contains('-') {
                        push_hyphen_split(part, f, 0.0, 0.0, lines, cur_tok, pending_sp, cur_seg);
                    } else {
                        *cur_tok += f.width(part);
                    }
                };
                let mut run_start: Option<usize> = None;
                for (ci, ch) in hline.char_indices() {
                    if is_pad_char(ch) {
                        if let Some(rs) = run_start.take() {
                            flush_run(&hline[rs..ci], &mut lines, &mut cur_tok, &mut pending_sp, &mut cur_seg);
                        }
                        continue;
                    }
                    if matches!(ch, ' ' | '\t') {
                        if let Some(rs) = run_start.take() {
                            flush_run(&hline[rs..ci], &mut lines, &mut cur_tok, &mut pending_sp, &mut cur_seg);
                        }
                        push_tok(&mut lines, &mut cur_tok, &mut pending_sp, &mut cur_seg);
                        pending_sp = pending_sp.max(base.space_w);
                    } else if is_cjk(ch) {
                        has_cjk = true;
                        if let Some(rs) = run_start.take() {
                            flush_run(&hline[rs..ci], &mut lines, &mut cur_tok, &mut pending_sp, &mut cur_seg);
                        }
                        push_tok(&mut lines, &mut cur_tok, &mut pending_sp, &mut cur_seg);
                        cur_tok = f.width(&hline[ci..ci + ch.len_utf8()]);
                        push_tok(&mut lines, &mut cur_tok, &mut pending_sp, &mut cur_seg);
                    } else if run_start.is_none() {
                        run_start = Some(ci);
                    }
                }
                if let Some(rs) = run_start {
                    flush_run(&hline[rs..], &mut lines, &mut cur_tok, &mut pending_sp, &mut cur_seg);
                }
            }
        }
    }
    push_tok(&mut lines, &mut cur_tok, &mut pending_sp, &mut cur_seg);
    (lines, has_cjk)
}

/// Scales tokenized advances upward so single-line cells never surprise-wrap by 1 pt relative to
/// Rune's exact shaped `ContentWidthsBatch` width.
pub(super) fn calibrate_tokens(lines: &mut [Vec<Tok>], exact_nat: f32) {
    if !exact_nat.is_finite() {
        return;
    }
    let mut max_s = 0.0f32;
    for toks in lines.iter() {
        let s: f32 = toks.iter().map(|t| t.sp + t.w).sum();
        if s.is_finite() && s > max_s {
            max_s = s;
        }
    }
    if max_s > 1.0 && exact_nat > max_s {
        let k = (exact_nat / max_s).clamp(1.0, 1.15);
        for toks in lines.iter_mut() {
            for t in toks.iter_mut() {
                t.w *= k;
                t.sp *= k;
            }
        }
    }
}

/// Greedy line-wrap simulator over pre-measured tokens.
pub(super) fn wrap_lines_count(lines: &[Vec<Tok>], inner_w: f32) -> WrapRes {
    let w = if inner_w.is_finite() { (inner_w - 1.5).max(16.0) } else { 16.0 };
    let mut total = 0u32;
    let mut hard_breaks = 0u32;
    let mut orphans = 0u32;
    let mut ragged2 = 0u32;
    let mut word_count = 0u32;
    for toks in lines {
        if toks.is_empty() {
            total = total.saturating_add(1);
            continue;
        }
        let mut line_w = 0.0f32;
        let mut first_w = 0.0f32;
        let mut lc = 1u32;
        for t in toks {
            let tw = finite_pos(t.w);
            let tsp = finite_pos(t.sp);
            if !t.seg {
                word_count = word_count.saturating_add(1);
            }
            if line_w == 0.0 {
                if tw > w + 0.5 {
                    let extra = ((tw / w).ceil().min(65_535.0) as u32).saturating_sub(1);
                    lc = lc.saturating_add(extra);
                    hard_breaks = hard_breaks.saturating_add(extra);
                    line_w = (tw - extra as f32 * w).max(0.0);
                } else {
                    line_w = tw;
                }
                if lc == 1 {
                    first_w = line_w;
                }
            } else if line_w + tsp + tw <= w + 0.5 {
                line_w += tsp + tw;
                if lc == 1 {
                    first_w = line_w;
                }
            } else {
                lc = lc.saturating_add(1);
                if tw > w + 0.5 {
                    let extra = ((tw / w).ceil().min(65_535.0) as u32).saturating_sub(1);
                    lc = lc.saturating_add(extra);
                    hard_breaks = hard_breaks.saturating_add(extra);
                    line_w = (tw - extra as f32 * w).max(0.0);
                } else {
                    line_w = tw;
                }
            }
        }
        if lc >= 2 && first_w > 65.0 && line_w < 34.0f32.min(w * 0.24) {
            orphans = orphans.saturating_add(1);
        }
        if lc == 2 && first_w > 140.0 && line_w < 0.22 * first_w {
            ragged2 = ragged2.saturating_add(1);
        }
        total = total.saturating_add(lc);
    }
    WrapRes {
        lines: total.min(u32::from(u16::MAX)) as u16,
        hard_breaks: hard_breaks.min(u32::from(u16::MAX)) as u16,
        orphans: orphans.min(u32::from(u16::MAX)) as u16,
        ragged2: ragged2.min(u32::from(u16::MAX)) as u16,
        word_count: word_count.min(u32::from(u16::MAX)) as u16,
    }
}

pub(super) fn min_width_for_lines(lines: &[Vec<Tok>], target_k: u16, lo_start: f32, hi_start: f32) -> f32 {
    if wrap_lines_count(lines, hi_start).lines > target_k {
        return hi_start;
    }
    if wrap_lines_count(lines, lo_start).lines <= target_k {
        return lo_start;
    }
    let (mut lo, mut hi) = (lo_start, hi_start);
    for _ in 0..8 {
        let mid = (lo + hi) * 0.5;
        if wrap_lines_count(lines, mid).lines <= target_k {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    (hi + 2.0).ceil()
}

pub(super) fn push_cell_breakpoints(
    lines: &[Vec<Tok>],
    min_w: f32,
    max_w: f32,
    max_k: u16,
    exact_full: f32,
    out: &mut Vec<f32>,
) {
    let full = (exact_full + 2.0).ceil();
    if full <= min_w + 0.5 {
        out.push(min_w);
        return;
    }
    if full <= max_w + 0.5 {
        out.push(full);
    }
    let cap = max_w.min(full);
    let at_min = wrap_lines_count(lines, min_w).lines;
    let at_max = wrap_lines_count(lines, cap).lines;
    let hi_k = at_min.saturating_sub(1).min(at_max.saturating_add(max_k));
    for k in at_max..=hi_k {
        let w = min_width_for_lines(lines, k, min_w, cap);
        if w >= min_w && w <= max_w {
            out.push(w);
        }
    }
}