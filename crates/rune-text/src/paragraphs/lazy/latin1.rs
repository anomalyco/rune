//! Deferred exact-advance measurement, UTF-8-aware line breaking, and horizontal query helpers
//! for LTR rows combining safe printable ASCII with precomposed Latin-1 letters (`U+00C0..=U+00FF`
//! excluding `×` and `÷`).

#![forbid(unsafe_code)]

use rune_core::Affinity;
use rune_unicode::{LineBreakOptions, line_break_boundaries};

use crate::engine::ascii_table::{
    ASCII_COUNT, ASCII_START, LATIN1_COUNT, Latin1Table, has_byte, latin1_slot,
};
use crate::engine::break_table::chromium_break_override;

use super::ascii::AsciiShapePlan;
use super::fixed_wrap::{FixedVisualLine, PROP_WRAP_MAX_BYTES};
use super::{AsciiLine, FixedWrapCfg, FixedWrapMetrics, advance_waiting_y};

#[derive(Clone, Copy)]
enum L1Char {
    Ascii(u8),
    Latin1(u8),
}

#[inline]
const fn decode_at(bytes: &[u8], i: usize) -> Option<(L1Char, usize)> {
    if i >= bytes.len() {
        return None;
    }
    let b0 = bytes[i];
    if b0 >= 0x20 && b0 < 0x7f {
        Some((L1Char::Ascii(b0), 1))
    } else if i + 1 < bytes.len() {
        match latin1_slot(b0, bytes[i + 1]) {
            Some(s) => Some((L1Char::Latin1(s as u8), 2)),
            None => None,
        }
    } else {
        None
    }
}

#[inline]
const fn l1_to_char(c: L1Char) -> char {
    match c {
        L1Char::Ascii(b) => b as char,
        L1Char::Latin1(s) => match char::from_u32(0xC0 + s as u32) {
            Some(ch) => ch,
            None => '\0',
        },
    }
}

#[inline]
fn advance_pair(plan: &AsciiShapePlan, l1: &Latin1Table, cur: L1Char, next: Option<L1Char>) -> f32 {
    match cur {
        L1Char::Ascii(b) => match next {
            None => plan.char_advance(b, None),
            Some(L1Char::Ascii(nb)) => plan.char_advance(b, Some(nb)),
            Some(L1Char::Latin1(ls)) => {
                let d =
                    i32::from(l1.kern_al[usize::from(b - 0x20) * LATIN1_COUNT + usize::from(ls)]);
                let x = plan.table.base_x_advance(b) + d;
                (x as f32) * plan.px_scale + plan.extra_for(b)
            }
        },
        L1Char::Latin1(ls) => {
            let d = match next {
                None => 0,
                Some(L1Char::Ascii(nb)) => {
                    i32::from(l1.kern_la[usize::from(ls) * ASCII_COUNT + usize::from(nb - 0x20)])
                }
                Some(L1Char::Latin1(ls2)) => {
                    i32::from(l1.kern_ll[usize::from(ls) * LATIN1_COUNT + usize::from(ls2)])
                }
            };
            let x = l1.base_x_advance[usize::from(ls)] + d;
            (x as f32) * plan.px_scale + plan.extra_for(b'a')
        }
    }
}

pub(super) fn build_verified_latin1(plan: &AsciiShapePlan) -> Option<Latin1Table> {
    let face = plan.face.as_deref()?;
    let mut l1 = face.build_latin1(plan)?;
    let ex_l = plan.extra_for(b'a');
    for ls in 0..LATIN1_COUNT {
        if (l1.eligible_mask & (1_u64 << ls)) == 0 {
            continue;
        }
        let base_l = l1.base_x_advance[ls];
        let mut ok = {
            let a = (base_l as f32) * plan.px_scale + ex_l;
            a.is_finite() && a > 0.0
        };
        if ok {
            for a in 0..ASCII_COUNT {
                let b = ASCII_START + a as u8;
                if !has_byte(l1.safe_ascii_mask, b) {
                    continue;
                }
                let d_al = i32::from(l1.kern_al[a * LATIN1_COUNT + ls]);
                if d_al != 0 {
                    let v = ((plan.table.base_x_advance(b) + d_al) as f32) * plan.px_scale
                        + plan.extra_for(b);
                    if !(v.is_finite() && v > 0.0) {
                        ok = false;
                        break;
                    }
                }
                let d_la = i32::from(l1.kern_la[ls * ASCII_COUNT + a]);
                if d_la != 0 {
                    let v = ((base_l + d_la) as f32) * plan.px_scale + ex_l;
                    if !(v.is_finite() && v > 0.0) {
                        ok = false;
                        break;
                    }
                }
            }
        }
        if ok {
            for ls2 in 0..LATIN1_COUNT {
                if (l1.eligible_mask & (1_u64 << ls2)) == 0 {
                    continue;
                }
                let d_ll = i32::from(l1.kern_ll[ls * LATIN1_COUNT + ls2]);
                if d_ll != 0 {
                    let v = ((base_l + d_ll) as f32) * plan.px_scale + ex_l;
                    if !(v.is_finite() && v > 0.0) {
                        ok = false;
                        break;
                    }
                }
            }
        }
        if !ok {
            l1.eligible_mask &= !(1_u64 << ls);
        }
    }
    (l1.eligible_mask != 0).then_some(l1)
}

fn validate_plan<'a>(
    ascii: &'a AsciiLine,
    bytes: &[u8],
) -> Option<(&'a AsciiShapePlan, &'a Latin1Table)> {
    if bytes.is_empty() || bytes.len() > PROP_WRAP_MAX_BYTES || bytes.is_ascii() {
        return None;
    }
    let mut i = 0;
    let mut asc_mask = 0_u128;
    let mut lat_mask = 0_u64;
    while i < bytes.len() {
        let (ch, len) = decode_at(bytes, i)?;
        match ch {
            L1Char::Ascii(b) => asc_mask |= 1_u128 << b,
            L1Char::Latin1(s) => lat_mask |= 1_u64 << s,
        }
        i += len;
    }
    if lat_mask == 0 {
        return None;
    }
    let plan = ascii.shape_plan.as_ref()?;
    let l1 = plan.latin1()?;
    ((asc_mask & !l1.safe_ascii_mask) == 0
        && (lat_mask & !l1.eligible_mask) == 0
        && !l1.matches_context(bytes, asc_mask, lat_mask))
    .then_some((plan, l1))
}

fn resolve_any_plan<'a>(
    ascii: &'a AsciiLine,
    bytes: &[u8],
    after: Option<&[u8]>,
) -> Option<(&'a AsciiShapePlan, &'a Latin1Table)> {
    let plan = ascii.shape_plan.as_ref()?;
    let l1 = plan.latin1()?;
    if bytes.is_ascii() && after.is_none_or(<[u8]>::is_ascii) {
        return None;
    }
    Some((plan, l1))
}

/// Streams `(byte_start, byte_len, advance_px)` for each character of `bytes` (followed by optional
/// `after` across a soft wrap boundary).
pub(in crate::paragraphs) fn for_each_char_advance(
    ascii: &AsciiLine,
    bytes: &[u8],
    after: Option<&[u8]>,
    mut f: impl FnMut(usize, usize, f32) -> bool,
) -> bool {
    let Some((plan, l1)) = resolve_any_plan(ascii, bytes, after) else {
        return false;
    };
    let tail_next = after.and_then(|a| decode_at(a, 0)).map(|(c, _)| c);
    let mut i = 0;
    while i < bytes.len() {
        let Some((cur, len)) = decode_at(bytes, i) else {
            return false;
        };
        let next = if i + len < bytes.len() {
            decode_at(bytes, i + len).map(|(c, _)| c)
        } else {
            tail_next
        };
        let adv = advance_pair(plan, l1, cur, next);
        if !f(i, len, adv) {
            return false;
        }
        i += len;
    }
    true
}

pub(in crate::paragraphs) fn latin1_advance_sum(
    ascii: &AsciiLine,
    bytes: &[u8],
    after: Option<&[u8]>,
) -> f32 {
    let mut sum = 0.0_f32;
    let _ = for_each_char_advance(ascii, bytes, after, |_, _, adv| {
        sum += adv;
        true
    });
    sum
}

#[inline]
pub(in crate::paragraphs) fn latin1_line_x_at(
    ascii: &AsciiLine,
    bytes: &[u8],
    after: Option<&[u8]>,
    col: usize,
    x0_of: impl FnOnce(f32) -> f32,
) -> f32 {
    let line_adv = latin1_advance_sum(ascii, bytes, after);
    latin1_line_x_at_inner(ascii, bytes, after, col, x0_of(line_adv))
}

#[inline(never)]
fn latin1_line_x_at_inner(
    ascii: &AsciiLine,
    bytes: &[u8],
    after: Option<&[u8]>,
    col: usize,
    mut cx: f32,
) -> f32 {
    let _ = for_each_char_advance(ascii, bytes, after, |i, _, adv| {
        if i >= col {
            return false;
        }
        cx += adv;
        true
    });
    cx
}

#[inline]
pub(in crate::paragraphs) fn latin1_hit_on_line(
    ascii: &AsciiLine,
    bytes: &[u8],
    after: Option<&[u8]>,
    wl_start: usize,
    wl_end: usize,
    x: f32,
    x0_of: impl FnOnce(f32) -> f32,
) -> (usize, Affinity, Option<usize>) {
    let line_adv = latin1_advance_sum(ascii, bytes, after);
    latin1_hit_on_line_inner(ascii, bytes, after, wl_start, wl_end, x, x0_of(line_adv))
}

#[inline(never)]
fn latin1_hit_on_line_inner(
    ascii: &AsciiLine,
    bytes: &[u8],
    after: Option<&[u8]>,
    wl_start: usize,
    wl_end: usize,
    x: f32,
    x0: f32,
) -> (usize, Affinity, Option<usize>) {
    if bytes.is_empty() || x <= x0 {
        return (wl_start, Affinity::Downstream, None);
    }
    let mut cx = x0;
    let mut found = None;
    let mut last_start = None;
    let _ = for_each_char_advance(ascii, bytes, after, |i, len, adv| {
        last_start = Some(wl_start + i);
        if x <= cx + adv {
            found = Some(if x - cx <= adv * 0.5 {
                (wl_start + i, Affinity::Downstream, None)
            } else {
                (wl_start + i + len, Affinity::Upstream, Some(wl_start + i))
            });
            return false;
        }
        cx += adv;
        true
    });
    found.unwrap_or((wl_end, Affinity::Upstream, last_start))
}

#[inline]
pub(in crate::paragraphs) fn latin1_range_x(
    ascii: &AsciiLine,
    bytes: &[u8],
    after: Option<&[u8]>,
    ra: usize,
    rb: usize,
    x0_of: impl FnOnce(f32) -> f32,
) -> (f32, f32, f32, f32) {
    let line_adv = latin1_advance_sum(ascii, bytes, after);
    latin1_range_x_inner(ascii, bytes, after, ra, rb, line_adv, x0_of(line_adv))
}

#[inline(never)]
fn latin1_range_x_inner(
    ascii: &AsciiLine,
    bytes: &[u8],
    after: Option<&[u8]>,
    ra: usize,
    rb: usize,
    line_adv: f32,
    x0: f32,
) -> (f32, f32, f32, f32) {
    if ra == 0 && rb == bytes.len() {
        return (
            x0,
            line_adv,
            x0,
            (f64::from(x0) + f64::from(line_adv)) as f32,
        );
    }
    let mut cx = f64::from(x0);
    let mut xa = cx;
    let mut set_xa = false;
    let _ = for_each_char_advance(ascii, bytes, after, |i, _, adv| {
        if !set_xa && i >= ra {
            xa = cx;
            set_xa = true;
        }
        if i >= rb {
            return false;
        }
        cx += f64::from(adv);
        true
    });
    if !set_xa || ra == rb {
        xa = cx;
    }
    (x0, line_adv, xa as f32, cx as f32)
}

pub(in crate::paragraphs) fn latin1_span_x(
    ascii: &AsciiLine,
    bytes: &[u8],
    ra: usize,
    rb: usize,
    newline: f32,
    x0_of: impl FnOnce(f32) -> f32,
) -> (f32, f32) {
    let (x0, la, xa, xb) = latin1_range_x(ascii, bytes, None, ra.min(rb), rb, x0_of);
    if ra < rb {
        (xa, xb)
    } else {
        let end = f64::from(x0) + f64::from(la);
        (end as f32, (end + f64::from(newline)) as f32)
    }
}

/// Exact single-line measure for a verified precomposed Latin-1 row fitting within `max_width`.
pub(in crate::paragraphs) fn one_line_latin1(
    ascii: &AsciiLine,
    words: &str,
    max_width: Option<f32>,
) -> Option<(f32, f32)> {
    let bytes = words.as_bytes();
    let (plan, l1) = validate_plan(ascii, bytes)?;
    let w = sum_validated(plan, l1, bytes);
    AsciiLine::fits_one_line(w, max_width).then_some((ascii.height, w))
}

fn sum_validated(plan: &AsciiShapePlan, l1: &Latin1Table, bytes: &[u8]) -> f32 {
    let mut w = 0.0_f32;
    let mut i = 0;
    while i < bytes.len() {
        let Some((cur, len)) = decode_at(bytes, i) else {
            return f32::NAN;
        };
        let next = decode_at(bytes, i + len).map(|(c, _)| c);
        w += advance_pair(plan, l1, cur, next);
        i += len;
    }
    w
}

/// Measures a verified precomposed Latin-1 LTR row for `key_paragraphs`, returning either a
/// single-line (`wrapped = false`) or exact wrapped (`wrapped = true`) `FoundRun` summary.
pub(in crate::paragraphs) fn measure_latin1_row(
    ascii: &AsciiLine,
    words: &str,
    max_width: Option<f32>,
    fixed_wrap: Option<FixedWrapCfg>,
) -> Option<(f32, [f32; 2], u32, bool)> {
    let bytes = words.as_bytes();
    let (plan, l1) = validate_plan(ascii, bytes)?;
    let w = sum_validated(plan, l1, bytes);
    if AsciiLine::fits_one_line(w, max_width) {
        return Some((ascii.height, [w, w], 1, false));
    }
    let fw = fixed_wrap.filter(|f| f.proportional)?;
    let m = measure_with_plan(fw, ascii, plan, l1, bytes)?;
    Some((m.height, m.widths, m.lines, true))
}

/// Exact wrapped measure for a verified precomposed Latin-1 row (used by `split_fixed_wrap_run`).
pub(in crate::paragraphs) fn measure_latin1_line(
    cfg: FixedWrapCfg,
    ascii: &AsciiLine,
    words: &str,
) -> Option<FixedWrapMetrics> {
    if !cfg.proportional {
        return None;
    }
    let bytes = words.as_bytes();
    let (plan, l1) = validate_plan(ascii, bytes)?;
    measure_with_plan(cfg, ascii, plan, l1, bytes)
}

fn measure_with_plan(
    cfg: FixedWrapCfg,
    ascii: &AsciiLine,
    plan: &AsciiShapePlan,
    l1: &Latin1Table,
    bytes: &[u8],
) -> Option<FixedWrapMetrics> {
    let (mut width, mut full_width, mut lines) = (0.0_f32, 0.0_f32, 0_u32);
    if !for_each_visual_line_with_plan(cfg, plan, l1, bytes, &mut |vl| {
        width = width.max(vl.advance - vl.hanging);
        full_width = full_width.max(vl.advance);
        lines = lines.saturating_add(1);
        true
    }) {
        return None;
    }
    if lines == 0 {
        return None;
    }
    let height = advance_waiting_y(0.0, lines, ascii.height) as f32;
    Some(FixedWrapMetrics {
        height,
        widths: [width, full_width],
        lines,
        has_tab: false,
        w_lo: f32::INFINITY,
        w_hi: 0.0,
    })
}

/// Streams visual lines of a verified precomposed Latin-1 source line using exact UTF-8 byte
/// offsets and `chromium_break_override` + UAX #14 breaks (matching `engine::analyze`).
pub(in crate::paragraphs) fn for_each_visual_line_latin1(
    cfg: FixedWrapCfg,
    ascii: &AsciiLine,
    bytes: &[u8],
    f: &mut dyn FnMut(FixedVisualLine) -> bool,
) {
    let Some(plan) = ascii.shape_plan.as_ref() else {
        return;
    };
    let Some(l1) = plan.latin1() else {
        return;
    };
    let _ = for_each_visual_line_with_plan(cfg, plan, l1, bytes, f);
}

#[derive(Clone, Copy)]
struct CharItem {
    byte: usize,
    adv: f32,
    is_space: bool,
    soft_wrap: bool,
}

#[inline(never)]
fn for_each_visual_line_with_plan(
    cfg: FixedWrapCfg,
    plan: &AsciiShapePlan,
    l1: &Latin1Table,
    bytes: &[u8],
    f: &mut dyn FnMut(FixedVisualLine) -> bool,
) -> bool {
    let Ok(text) = core::str::from_utf8(bytes) else {
        return true;
    };
    let mut ru = line_break_boundaries(text, LineBreakOptions::default()).peekable();
    let mut items = Vec::with_capacity(bytes.len());
    let (mut i, mut pp, mut prev) = (0_usize, None::<char>, None::<char>);
    while i < bytes.len() {
        let Some((cur, len)) = decode_at(bytes, i) else {
            return true;
        };
        let next = decode_at(bytes, i + len).map(|(c, _)| c);
        let ch = l1_to_char(cur);
        while ru.peek().is_some_and(|&p| p < i) {
            ru.next();
        }
        let rule_lb = ru.peek() == Some(&i);
        let soft_wrap = match prev {
            Some(p) if !crate::engine::break_table::unicode_line_breaks() => chromium_break_override(pp, p, ch).unwrap_or(rule_lb),
            Some(_) => rule_lb,
            None => false,
        };
        items.push(CharItem {
            byte: i,
            adv: advance_pair(plan, l1, cur, next),
            is_space: matches!(cur, L1Char::Ascii(b' ')),
            soft_wrap,
        });
        pp = prev;
        prev = Some(ch);
        i += len;
    }
    let avail = cfg.max_width;
    let sum_ws_rev = |ws_s: usize, end: usize| -> f32 {
        let mut s = 0.0_f32;
        let mut j = end;
        while j > ws_s {
            j -= 1;
            s += items[j].adv;
        }
        s
    };
    let (mut line_start, mut ci, mut cur_x, mut ws_start) = (0_usize, 0_usize, 0.0_f32, 0_usize);
    let (mut soft, mut emerg): (Option<(usize, f32, usize)>, Option<(usize, f32, usize)>) =
        (None, None);
    while ci < items.len() {
        let it = items[ci];
        if cur_x != 0.0 {
            if it.soft_wrap {
                soft = Some((ci, cur_x, ws_start));
            } else if cfg.wrap_anywhere {
                emerg = Some((ci, cur_x, ws_start));
            }
        }
        let next_x = cur_x + it.adv;
        if next_x <= avail || it.is_space {
            cur_x = next_x;
            if !it.is_space {
                ws_start = ci + 1;
            }
            ci += 1;
        } else if let Some((bi, bx, bws)) = soft.take().or_else(|| emerg.take()) {
            emerg = None;
            if !f(FixedVisualLine {
                start: items[line_start].byte,
                end: items[bi].byte,
                start_col: line_start as u32,
                advance: bx,
                hanging: sum_ws_rev(bws, bi),
                soft_wrap_end: true,
                indent: 0.0,
            }) {
                return false;
            }
            (line_start, ci, cur_x, ws_start) = (bi, bi, 0.0, bi);
        } else {
            cur_x = next_x;
            if !it.is_space {
                ws_start = ci + 1;
            }
            ci += 1;
        }
    }
    if line_start < items.len() {
        let raw_hang = (ws_start < items.len()).then(|| sum_ws_rev(ws_start, items.len()));
        let hanging = raw_hang.map_or(0.0, |ca| ca - (ca - ca.min(cur_x - avail).max(0.0)));
        return f(FixedVisualLine {
            start: items[line_start].byte,
            end: bytes.len(),
            start_col: line_start as u32,
            advance: cur_x,
            hanging,
            soft_wrap_end: false,
            indent: 0.0,
        });
    }
    true
}
