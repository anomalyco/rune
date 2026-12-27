//! Main-thread browser text measurement helpers and bounds-checked guest linear-memory byte I/O
//! shared between the off-thread `RW01` Worker bridge (`bridge.rs`) and the main-thread Wasm
//! fallback host (`wasm_host.rs`).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use js_sys::{Uint8Array, WebAssembly};
use rune::tok::{Family, OpticalSize};
use rune::{Span, TextStyle};

use crate::wire::worker::{
    MEASURE_ROLE_BALANCED, MEASURE_ROLE_LINES, MEASURE_ROLE_PLAIN, MEASURE_ROLE_WRAP,
    MeasureAnswer, MeasureQuery, SpanKey, SuppliedMeasure,
};
use crate::wire::{MAX_CODE_RANGES, MAX_MEASURED_LINES, MAX_STR_BYTES};

rune_core::tls::thread_local! {
    static ACTIVE_FONT: Cell<Option<TextStyle>> = const { Cell::new(None) };
}

pub(crate) struct FontGuard(Option<TextStyle>);

impl FontGuard {
    pub(crate) fn enter(font: TextStyle) -> Self {
        Self(ACTIVE_FONT.replace(Some(font)))
    }
}

impl Drop for FontGuard {
    fn drop(&mut self) {
        ACTIVE_FONT.set(self.0);
    }
}

pub(crate) fn read_guest_bytes(
    memory: &WebAssembly::Memory,
    ptr: u32,
    len: u32,
) -> Result<Vec<u8>, ()> {
    if len == 0 {
        return Ok(Vec::new());
    }
    let end = ptr.checked_add(len).ok_or(())?;
    let buf = memory.buffer();
    let view = Uint8Array::new(&buf);
    if end > view.length() {
        return Err(());
    }
    let mut out = vec![0u8; len as usize];
    view.subarray(ptr, end).copy_to(&mut out);
    Ok(out)
}

pub(crate) fn write_guest_bytes(
    memory: &WebAssembly::Memory,
    ptr: u32,
    src: &[u8],
) -> Result<(), ()> {
    if src.is_empty() {
        return Ok(());
    }
    let len = u32::try_from(src.len()).map_err(|_| ())?;
    let end = ptr.checked_add(len).ok_or(())?;
    let buf = memory.buffer();
    let view = Uint8Array::new(&buf);
    if end > view.length() {
        return Err(());
    }
    view.subarray(ptr, end).copy_from(src);
    Ok(())
}

/// Deterministic 64-bit FNV-1a fingerprint over all base-font styling attributes not carried in
/// `size`/`weight`/`line_height`/`italic` (family, tracking, variations, features, optical size)
/// so switching faces or font settings at the same `font_epoch` never collides in the guest
/// `MeasureCache`.
pub(crate) fn base_font_fingerprint(font: TextStyle) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    let norm = |v: f32| -> u32 {
        if !v.is_finite() || v == 0.0 {
            0
        } else {
            v.to_bits()
        }
    };
    match font.family {
        Family::Sans => mix(&[0]),
        Family::Mono => mix(&[1]),
        Family::SystemMono => mix(&[2]),
        Family::Named(name) => {
            mix(&[3]);
            mix(&(name.len() as u32).to_le_bytes());
            mix(name.as_bytes());
        }
    }
    mix(&norm(font.tracking).to_le_bytes());
    mix(&(font.variations.len() as u32).to_le_bytes());
    mix(font.variations.as_bytes());
    mix(&(font.features.len() as u32).to_le_bytes());
    mix(font.features.as_bytes());
    match font.optical_size {
        OpticalSize::Auto => mix(&[0]),
        OpticalSize::FontDefault => mix(&[1]),
        OpticalSize::Fixed(sz) => {
            mix(&[2]);
            mix(&norm(sz).to_le_bytes());
        }
    }
    h
}
/// Computes bit-exact text measurements on the browser main thread using `rune::text::{measure,
/// measure_lines}`, matching `canvas/builder.rs` (`measure_wrap`, `measure_balanced`) and
/// `canvas/svg.rs` (`measure_lines`) identically.
pub(crate) fn measure_queries_on_main_thread(
    base_font: TextStyle,
    queries: &[MeasureQuery],
) -> Vec<SuppliedMeasure> {
    let mut out = Vec::with_capacity(queries.len());
    for q in queries {
        let font = crate::canvas::model::sanitize_font(TextStyle {
            size: f32::from_bits(q.font.size),
            weight: f32::from_bits(q.font.weight),
            line_height: f32::from_bits(q.font.line_height).max(0.0),
            italic: q.font.italic,
            ..base_font
        });
        let answer = match q.role {
            MEASURE_ROLE_PLAIN => {
                let spans = decode_spans(&q.text, &q.spans);
                let (w, h) = rune::text::measure(&q.text, &spans, font, q.max_w());
                MeasureAnswer::Size {
                    w: sanitize_nonneg(w),
                    h: sanitize_nonneg(h),
                    wrap: false,
                }
            }
            MEASURE_ROLE_WRAP => {
                let spans = decode_spans(&q.text, &q.spans);
                let max_w = q.max_w().unwrap_or(200.0);
                let (w, h) = rune::text::measure(&q.text, &spans, font, None);
                if w <= max_w {
                    MeasureAnswer::Size {
                        w: sanitize_nonneg(w),
                        h: sanitize_nonneg(h),
                        wrap: false,
                    }
                } else {
                    let (w2, h2) = rune::text::measure(&q.text, &spans, font, Some(max_w));
                    MeasureAnswer::Size {
                        w: sanitize_nonneg(w2),
                        h: sanitize_nonneg(h2),
                        wrap: true,
                    }
                }
            }
            MEASURE_ROLE_BALANCED => {
                let spans = decode_spans(&q.text, &q.spans);
                let max_w = q.max_w().unwrap_or(200.0);
                let (w, h) = rune::text::measure(&q.text, &spans, font, None);
                if w <= max_w {
                    MeasureAnswer::Size {
                        w: sanitize_nonneg(w),
                        h: sanitize_nonneg(h),
                        wrap: false,
                    }
                } else {
                    let (mut bw, bh) = rune::text::measure(&q.text, &spans, font, Some(max_w));
                    let (mut lo, mut hi) = (0.0f32, bw);
                    if hi.is_finite() {
                        let mut iters = 0u8;
                        while hi - lo > 1.0 && iters < 32 {
                            iters += 1;
                            let mid = lo + (hi - lo) * 0.5;
                            let (mw, mh) = rune::text::measure(&q.text, &spans, font, Some(mid));
                            if mh > bh + 0.5 {
                                lo = mid;
                            } else {
                                hi = mid;
                                bw = mw;
                            }
                        }
                    }
                    MeasureAnswer::Size {
                        w: sanitize_nonneg(bw),
                        h: sanitize_nonneg(bh),
                        wrap: true,
                    }
                }
            }
            MEASURE_ROLE_LINES => {
                MeasureAnswer::Lines(rune::text::measure_lines(&q.text, font, q.max_w()))
            }
            _ => continue,
        };
        out.push(SuppliedMeasure {
            query: q.clone(),
            answer,
        });
    }
    out
}

#[inline]
fn sanitize_nonneg(v: f32) -> f32 {
    if v.is_finite() && v >= 0.0 { v } else { 0.0 }
}

fn decode_spans(text: &str, raw: &[SpanKey]) -> Vec<Span> {
    let mut spans = Vec::with_capacity(raw.len());
    for s in raw {
        let start = s.start as usize;
        let end = s.end as usize;
        let sz = f32::from_bits(s.size);
        if start <= end
            && end <= text.len()
            && text.is_char_boundary(start)
            && text.is_char_boundary(end)
            && sz.is_finite()
            && sz > 0.0
        {
            spans.push(Span::new(start, end).mono().size(sz));
        }
    }
    spans
}

fn decode_legacy_style(bytes: &[u8]) -> Option<(TextStyle, Option<f32>)> {
    if bytes.len() != 24 {
        return None;
    }
    let f = |i: usize| f32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
    let u = |i: usize| u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
    let (size, weight, line_height) = (f(0), f(4), f(8));
    let italic = u(12) != 0;
    let has_max_w = u(16) != 0;
    let max_w_val = f(20);
    if !size.is_finite()
        || size <= 0.0
        || !weight.is_finite()
        || weight < 0.0
        || !line_height.is_finite()
    {
        return None;
    }
    let max_w = if has_max_w {
        if !max_w_val.is_finite() {
            return None;
        }
        Some(max_w_val)
    } else {
        None
    };
    let base = ACTIVE_FONT
        .get()
        .unwrap_or_else(|| TextStyle::new(13.0, 400.0).lh(18.0));
    Some((
        TextStyle {
            size,
            weight,
            line_height: line_height.max(0.0),
            italic,
            ..base
        },
        max_w,
    ))
}

pub(crate) fn host_measure_text(
    mem_slot: &Rc<RefCell<Option<WebAssembly::Memory>>>,
    text_ptr: u32,
    text_len: u32,
    spans_ptr: u32,
    spans_count: u32,
    style_ptr: u32,
) -> u64 {
    if text_len as usize > MAX_STR_BYTES || spans_count as usize > MAX_CODE_RANGES {
        return 0;
    }
    let (text_bytes, span_bytes, style_bytes) = {
        let Ok(guard) = mem_slot.try_borrow() else {
            return 0;
        };
        let Some(memory) = guard.as_ref() else {
            return 0;
        };
        let Ok(style_bytes) = read_guest_bytes(memory, style_ptr, 24) else {
            return 0;
        };
        let Ok(text_bytes) = read_guest_bytes(memory, text_ptr, text_len) else {
            return 0;
        };
        let Some(span_byte_len) = spans_count.checked_mul(12) else {
            return 0;
        };
        let Ok(span_bytes) = read_guest_bytes(memory, spans_ptr, span_byte_len) else {
            return 0;
        };
        (text_bytes, span_bytes, style_bytes)
    };
    let Some((font, max_w)) = decode_legacy_style(&style_bytes) else {
        return 0;
    };
    let Ok(text) = std::str::from_utf8(&text_bytes) else {
        return 0;
    };
    let mut spans = Vec::with_capacity(spans_count as usize);
    for chunk in span_bytes.chunks_exact(12) {
        let start = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as usize;
        let end = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]) as usize;
        let span_size = f32::from_le_bytes([chunk[8], chunk[9], chunk[10], chunk[11]]);
        if start <= end
            && end <= text.len()
            && text.is_char_boundary(start)
            && text.is_char_boundary(end)
            && span_size.is_finite()
            && span_size > 0.0
        {
            spans.push(Span::new(start, end).mono().size(span_size));
        }
    }
    let (w, h) = rune::text::measure(text, &spans, font, max_w);
    u64::from(w.to_bits()) | (u64::from(h.to_bits()) << 32)
}

pub(crate) fn host_measure_lines(
    mem_slot: &Rc<RefCell<Option<WebAssembly::Memory>>>,
    text_ptr: u32,
    text_len: u32,
    style_ptr: u32,
    out_ptr: u32,
    out_cap: u32,
) -> u32 {
    if text_len as usize > MAX_STR_BYTES {
        return 0;
    }
    let (text_bytes, style_bytes) = {
        let Ok(guard) = mem_slot.try_borrow() else {
            return 0;
        };
        let Some(memory) = guard.as_ref() else {
            return 0;
        };
        let Ok(style_bytes) = read_guest_bytes(memory, style_ptr, 24) else {
            return 0;
        };
        let Ok(text_bytes) = read_guest_bytes(memory, text_ptr, text_len) else {
            return 0;
        };
        (text_bytes, style_bytes)
    };
    let Some((font, max_w)) = decode_legacy_style(&style_bytes) else {
        return 0;
    };
    let Ok(text) = std::str::from_utf8(&text_bytes) else {
        return 0;
    };
    let lines = rune::text::measure_lines(text, font, max_w);
    let total = lines.len().min(MAX_MEASURED_LINES);
    let write_n = total.min(out_cap as usize);
    if write_n > 0 {
        let mut packed = Vec::with_capacity(write_n * 12);
        for (range, baseline) in lines.iter().take(write_n) {
            packed.extend_from_slice(&(range.start as u32).to_le_bytes());
            packed.extend_from_slice(&(range.end as u32).to_le_bytes());
            packed.extend_from_slice(&baseline.to_le_bytes());
        }
        let Ok(guard) = mem_slot.try_borrow() else {
            return 0;
        };
        let Some(memory) = guard.as_ref() else {
            return 0;
        };
        if write_guest_bytes(memory, out_ptr, &packed).is_err() {
            return 0;
        }
    }
    total as u32
}
