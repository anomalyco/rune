//! Bounded-chunk and HarfRust-verified zero-shape streaming line measurement.
//!
//! Streams bit-identical [`MeasuredLineMetrics`] (and `(range, line_height)` pairs via
//! [`measure_line_heights_with`]) to [`super::measure_line_metrics_with`] without populating
//! `TextSystem`'s layout cache or `LayoutPool`, and without growing `EngineScratch` past
//! `OVERSIZED_SCRATCH_TEXT_BYTES`.
//!
//! When `style` resolves to a HarfRust-audited unkerned fixed-pitch [`AsciiLine`], eligible
//! printable-ASCII / `\t` lines are measured and soft-wrapped directly via [`FixedWrapCfg`] with
//! zero shaping calls. Ineligible lines are
//! coalesced into contiguous `<= 16 KiB` / `<= 512`-line chunks and shaped through a single scoped
//! ephemeral `BrokenParagraph`, re-anchored onto the stream's running unrounded `y: f64` cursor.

#![forbid(unsafe_code)]

use std::ops::{ControlFlow, Range};
use std::rc::Rc;

use rune_core::tok::TextStyle;

use super::widths::{MeasuredLineMetrics, custom_width_wrap, strip_trailing_line_break};
use super::with_text;
use crate::layout::cache::Keep;
use crate::paragraphs::{
    AsciiFastBreak, AsciiLine, FixedWrapCfg, scan_printable_or_tab, scan_printable_or_tab_mask,
};
use crate::{BrokenParagraph, Flow, LineHeightMode, RichLayoutOptions, TextDir, TextInput, TextSystem};

/// Maximum byte length of a single streaming measurement chunk (matches
/// `OVERSIZED_SCRATCH_TEXT_BYTES` so `engine_scratch` stays warm).
const MAX_STREAM_CHUNK_BYTES: usize = crate::layout::shaper_gauge::OVERSIZED_SCRATCH_TEXT_BYTES;
/// Maximum logical lines per streaming measurement chunk so `BrokenParagraph` scratch stays
/// bounded even on newline-dense documents (`"\n".repeat(N)`).
const MAX_STREAM_CHUNK_LINES: usize = 512;
/// Maximum byte length eligible for the `O(1)` single-line fast-fit bound (`n * 2^-24 <= 2^-4`).
const FAST_FIT_MAX_BYTES: usize = 1 << 20;
/// Conservative Higham relative rounding-error factor (`2^-22`) for `n` sequential `f32` additions
/// (`gamma_n = n * 2^-24 / (1 - n * 2^-24) < n * 2^-23` for `n <= FAST_FIT_MAX_BYTES`), ensuring
/// the `O(1)` shortcut never disagrees with exact left-to-right `f32` accumulation.
const F32_SUM_ERR_FACTOR: f64 = 1.0 / 4_194_304.0;

#[inline]
fn strip_cr(bytes: &[u8], start: usize, nl: usize) -> usize {
    if nl > start && bytes[nl - 1] == b'\r' {
        nl - 1
    } else {
        nl
    }
}

/// Finds the next `b'\n'` in `bytes[start..]` using carry-free 8-byte SWAR.
#[inline]
fn find_lf(bytes: &[u8], start: usize) -> Option<usize> {
    let (chunks, rem) = bytes[start..].as_chunks::<8>();
    let mut at = 0usize;
    for &c in chunks {
        let x = u64::from_le_bytes(c) ^ 0x0a0a_0a0a_0a0a_0a0a;
        let eq = !((x & 0x7f7f_7f7f_7f7f_7f7f).wrapping_add(0x7f7f_7f7f_7f7f_7f7f)
            | x
            | 0x7f7f_7f7f_7f7f_7f7f);
        if eq != 0 {
            return Some(start + at + (eq.trailing_zeros() / 8) as usize);
        }
        at += 8;
    }
    rem.iter().position(|&b| b == b'\n').map(|i| start + at + i)
}

#[inline]
fn ascii_printable_or_tab_sample(bytes: &[u8], out: &mut [u8; 96]) -> Option<usize> {
    let mut mask = 0u128;
    for &b in bytes {
        if (0x20..=0x7E).contains(&b) {
            mask |= 1u128 << b;
        } else if b == b'\t' {
            mask |= 1u128 << b' ';
        } else {
            return None;
        }
    }
    let mut n = 0usize;
    for b in 0x20u8..=0x7Eu8 {
        if (mask & (1u128 << b)) != 0 {
            out[n] = b;
            n += 1;
        }
    }
    (n > 0).then_some(n)
}

#[inline]
fn definitely_fits_one_line(len: usize, widest: f32, max_width: f32) -> bool {
    if len > FAST_FIT_MAX_BYTES {
        return false;
    }
    let n = len as f64;
    let bound = n * f64::from(widest);
    bound * (1.0 + n * F32_SUM_ERR_FACTOR) <= f64::from(max_width)
}

#[inline]
fn make_stream_input<'a>(
    content: &'a str,
    style: TextStyle,
    options: RichLayoutOptions,
) -> TextInput<'a> {
    TextInput {
        mono_tab_columns: options.mono_tab_columns_value(),
        line_height_mode: options.line_height_mode_value(),
        word_break: options.word_break_value(),
        text_box_trim: options.text_box_trim_value(),
        text_box_edge: options.text_box_edge_value(), word_spacing: options.word_spacing_value(), font_width: options.font_width_value(), font_synthesis: options.font_synthesis_value(),
        wrap_anywhere: options.is_wrap_anywhere(),
        wrap_trailing_spaces: options.is_wrap_trailing_spaces(),
        dir: options.text_dir_value(),
        language: options.language_value(),
        ..TextInput::plain(content, &[], style)
    }
}

struct StreamState<'a, 'f> {
    t: &'a mut TextSystem,
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
    secure: bool,
    ephemeral_primed: bool,
    empty_metrics: Option<(f32, f32, bool)>,
    y: f64,
    on_line: &'f mut dyn FnMut(MeasuredLineMetrics),
}

impl Drop for StreamState<'_, '_> {
    fn drop(&mut self) {
        self.t.layouts.clear_ephemeral();
    }
}

impl StreamState<'_, '_> {
    #[inline]
    fn emit_anchored(&mut self, range: Range<usize>, over: f32, lh: f32, quantize: bool) {
        // Matches `engine::breaker` line emission (`top`, `baseline`, `bottom`, `line_y += lh`).
        let top = if quantize { self.y.round() as f32 } else { self.y as f32 };
        let baseline = top + over;
        let bottom = if quantize {
            (baseline + (lh - over)).round()
        } else {
            baseline + (lh - over)
        };
        self.y += f64::from(lh);
        (self.on_line)(MeasuredLineMetrics {
            range,
            baseline,
            block_min: top,
            block_max: bottom,
            line_height: lh,
        });
    }

    fn shape_chunk(&mut self, chunk: &str, keep: Keep) -> Rc<BrokenParagraph> {
        if keep == Keep::Owned && !self.ephemeral_primed {
            self.t.layouts.put_ephemeral(Rc::new(BrokenParagraph::default()));
            self.ephemeral_primed = true;
        }
        let input = make_stream_input(chunk, self.style, self.options);
        self.t.layout_input_mode(
            &input,
            1.0,
            self.max_width,
            self.options.alignment(),
            keep,
            false,
            false,
            true,
        )
    }

    fn emit_layout(&mut self, layout: &BrokenParagraph, chunk_bytes: &[u8], base_offset: usize) {
        let quantize = layout.shaped.quantize;
        for line in layout.lines() {
            let range = strip_trailing_line_break(line.text_range(), chunk_bytes);
            let m = line.metrics();
            let over = m.baseline - m.block_min_coord;
            self.emit_anchored(
                (base_offset + range.start)..(base_offset + range.end),
                over,
                m.line_height,
                quantize,
            );
        }
    }

    fn emit_chunk(&mut self, chunk: &str, base_offset: usize, keep: Keep) {
        let layout = self.shape_chunk(chunk, keep);
        self.emit_layout(&layout, chunk.as_bytes(), base_offset);
        if !self.secure && keep == Keep::Owned {
            self.t.layouts.put_ephemeral(layout);
        }
    }

    fn emit_empty_line(&mut self, at: usize) {
        let (over, lh, quantize) = if let Some(cached) = self.empty_metrics {
            cached
        } else {
            let keep = if self.secure { Keep::Secret } else { Keep::Owned };
            let layout = self.shape_chunk("\n", keep);
            let (over, lh) = layout.get(0).map_or_else(
                || (0.0, self.style.line_px()),
                |line| {
                    let m = line.metrics();
                    (m.baseline - m.block_min_coord, m.line_height)
                },
            );
            let quantize = layout.shaped.quantize;
            if !self.secure {
                self.t.layouts.put_ephemeral(layout);
            }
            self.empty_metrics = Some((over, lh, quantize));
            (over, lh, quantize)
        };
        self.emit_anchored(at..at, over, lh, quantize);
    }

    fn emit_oversized_line(&mut self, line_text: &str, base_offset: usize) {
        let line_end = base_offset + line_text.len();
        let mut sample_buf = [0u8; 96];
        if !self.secure
            && self.max_width.is_none()
            && let Some(sample_len) =
                ascii_printable_or_tab_sample(line_text.as_bytes(), &mut sample_buf)
            && let Ok(sample) = std::str::from_utf8(&sample_buf[..sample_len])
        {
            let layout = self.shape_chunk(sample, Keep::Owned);
            let (over, lh) = layout.get(0).map_or_else(
                || (0.0, self.style.line_px()),
                |line| {
                    let m = line.metrics();
                    (m.baseline - m.block_min_coord, m.line_height)
                },
            );
            let quantize = layout.shaped.quantize;
            self.t.layouts.put_ephemeral(layout);
            self.emit_anchored(base_offset..line_end, over, lh, quantize);
        } else {
            self.emit_chunk(line_text, base_offset, Keep::Secret);
        }
    }

    fn flush_pending(&mut self, text: &str, pending: &mut Option<(usize, usize, usize)>) {
        let Some((start, end, _)) = pending.take() else {
            return;
        };
        if start == end {
            self.emit_empty_line(start);
        } else {
            self.emit_chunk(&text[start..end], start, Keep::Owned);
        }
    }

    fn run_ascii_fast(
        &mut self,
        text: &str,
        ascii: &AsciiLine,
        fw_cfg: Option<FixedWrapCfg>,
    ) {
        let bytes = text.as_bytes();
        let len = bytes.len();
        let mut pos = 0usize;
        let mut trailing_nl = false;
        let mut pending: Option<(usize, usize, usize)> = None;
        // Wrapped tracked tabs follow a different `f32` addition order from `FixedWrapCfg`
        // (e.g. `39.5` vs `39.500004` on IBM Plex Mono 13 px, tracking `0.1`, 4-col tabs), so
        // route them through chunked shaping for 0-ULP wrap parity.
        let tracked_wrap = fw_cfg.is_some() && self.style.tracking != 0.0;

        while pos < len {
            let nl = find_lf(bytes, pos);
            let line_end = match nl {
                Some(i) => strip_cr(bytes, pos, i),
                None => len,
            };
            let line_bytes = &bytes[pos..line_end];

            if line_bytes.is_empty() {
                if let Some((fb_start, _, fb_lines)) = pending
                    && line_end - fb_start <= MAX_STREAM_CHUNK_BYTES
                    && fb_lines < MAX_STREAM_CHUNK_LINES
                {
                    pending = Some((fb_start, line_end, fb_lines + 1));
                } else {
                    self.flush_pending(text, &mut pending);
                    self.emit_anchored(pos..pos, ascii.over, ascii.empty_line_height, true);
                }
            } else {
                let fast_has_tab = match &ascii.fast_break {
                    AsciiFastBreak::Unconditional => scan_printable_or_tab(line_bytes),
                    // Verify `Guarded` tables even when unwrapped so lines carrying GSUB fallback
                    // or ligature pairs still shape through the oracle chunk path.
                    AsciiFastBreak::Guarded(table) => {
                        scan_printable_or_tab_mask(line_bytes).and_then(|(has_tab, used_mask)| {
                            let ok = ascii.can_fast_break(
                                line_bytes,
                                used_mask,
                                true,
                                !has_tab,
                            ) && (!has_tab
                                || (used_mask & table.fallback_first_mask) == 0
                                || (used_mask & table.fallback_second_mask) == 0
                                || line_bytes.windows(2).all(|p| {
                                    let b0 = if p[0] == b'\t' { b' ' } else { p[0] };
                                    let b1 = if p[1] == b'\t' { b' ' } else { p[1] };
                                    (table.fallback_next_mask[usize::from(b0 - 0x20)]
                                        & (1_u128 << b1))
                                        == 0
                                }));
                            ok.then_some(has_tab)
                        })
                    }
                    AsciiFastBreak::Ineligible => None,
                }
                .filter(|&has_tab| !(has_tab && tracked_wrap));

                if let Some(has_tab) = fast_has_tab {
                    self.flush_pending(text, &mut pending);
                    match fw_cfg {
                        None => {
                            self.emit_anchored(pos..line_end, ascii.over, ascii.line_height, true);
                        }
                        Some(cfg)
                            if !has_tab
                                && definitely_fits_one_line(
                                    line_bytes.len(),
                                    ascii.widest,
                                    cfg.max_width,
                                ) =>
                        {
                            self.emit_anchored(pos..line_end, ascii.over, ascii.line_height, true);
                        }
                        Some(cfg) => {
                            let base = pos;
                            let over = ascii.over;
                            let lh = ascii.line_height;
                            if let ControlFlow::Continue(()) = cfg.for_each_visual_line(
                                ascii,
                                line_bytes,
                                has_tab,
                                None,
                                |vl| {
                                    self.emit_anchored(
                                        (base + vl.start)..(base + vl.end),
                                        over,
                                        lh,
                                        true,
                                    );
                                    ControlFlow::<()>::Continue(())
                                },
                            ) {}
                        }
                    }
                } else if line_bytes.len() > MAX_STREAM_CHUNK_BYTES {
                    self.flush_pending(text, &mut pending);
                    self.emit_oversized_line(&text[pos..line_end], pos);
                } else {
                    if let Some((fb_start, _, fb_lines)) = pending
                        && (line_end - fb_start > MAX_STREAM_CHUNK_BYTES
                            || fb_lines >= MAX_STREAM_CHUNK_LINES)
                    {
                        self.flush_pending(text, &mut pending);
                    }
                    pending = match pending {
                        Some((fb_start, _, fb_lines)) => Some((fb_start, line_end, fb_lines + 1)),
                        None => Some((pos, line_end, 1)),
                    };
                }
            }

            match nl {
                Some(i) => {
                    if i + 1 == len {
                        trailing_nl = true;
                        break;
                    }
                    pos = i + 1;
                }
                None => break,
            }
        }

        self.flush_pending(text, &mut pending);
        if trailing_nl {
            self.emit_anchored(len..len, ascii.over, ascii.empty_line_height, true);
        }
    }

    fn run_chunked_fallback(&mut self, text: &str) {
        let bytes = text.as_bytes();
        let len = bytes.len();
        let normal_keep = if self.secure { Keep::Secret } else { Keep::Owned };
        let mut chunk_start = 0usize;

        while chunk_start < len {
            let limit = len.min(chunk_start.saturating_add(MAX_STREAM_CHUNK_BYTES));
            let mut last_nl: Option<usize> = None;
            let mut lines_in_chunk = 0usize;
            let mut hit_line_cap = false;
            let mut pos = chunk_start;
            while pos < limit {
                let Some(rel) = bytes[pos..limit].iter().position(|&b| b == b'\n') else {
                    break;
                };
                let nl = pos + rel;
                last_nl = Some(nl);
                lines_in_chunk += 1;
                pos = nl + 1;
                if lines_in_chunk >= MAX_STREAM_CHUNK_LINES {
                    hit_line_cap = true;
                    break;
                }
            }

            // Final chunk fits within both byte and line caps: `lines_in_chunk` newlines produce
            // `lines_in_chunk + 1` logical rows (including a trailing empty row), so only fold
            // the tail when `!hit_line_cap` (`<= MAX_STREAM_CHUNK_LINES` total logical rows).
            if limit == len && !hit_line_cap {
                self.emit_chunk(&text[chunk_start..len], chunk_start, normal_keep);
                break;
            }

            if let Some(nl) = last_nl {
                let chunk_end = strip_cr(bytes, chunk_start, nl);
                if chunk_end == chunk_start {
                    self.emit_empty_line(chunk_start);
                } else {
                    self.emit_chunk(&text[chunk_start..chunk_end], chunk_start, normal_keep);
                }
                if nl + 1 == len {
                    self.emit_empty_line(len);
                }
                chunk_start = nl + 1;
                continue;
            }

            // Oversized single line (`> MAX_STREAM_CHUNK_BYTES` without `\n`).
            let first_nl = find_lf(bytes, limit);
            let line_end = match first_nl {
                Some(nl) => strip_cr(bytes, chunk_start, nl),
                None => len,
            };
            self.emit_oversized_line(&text[chunk_start..line_end], chunk_start);

            match first_nl {
                Some(nl) => {
                    if nl + 1 == len {
                        self.emit_empty_line(len);
                    }
                    chunk_start = nl + 1;
                }
                None => break,
            }
        }
    }
}

/// Streams each visual line's geometry (matching [`super::measure_line_metrics_with`] bit-for-bit)
/// without populating `TextSystem`'s layout cache or `LayoutPool`, and without growing
/// `EngineScratch` past `OVERSIZED_SCRATCH_TEXT_BYTES`.
///
/// Emits nothing when `text` is empty. When `secure` is `true`, the `AsciiLine` fast path and
/// ephemeral reuse slot are bypassed and every chunk shapes in a throwaway `Keep::Secret` context.
#[doc(hidden)]
#[inline]
pub fn stream_line_metrics_with(
    text: &str,
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
    secure: bool,
    mut on_line: impl FnMut(MeasuredLineMetrics),
) {
    stream_line_metrics_inner(text, style, max_width, options, secure, &mut on_line);
}

#[inline(never)]
fn stream_line_metrics_inner(
    text: &str,
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
    secure: bool,
    on_line: &mut dyn FnMut(MeasuredLineMetrics),
) {
    if text.is_empty() {
        return;
    }
    let bytes = text.as_bytes();
    with_text(|t| {
        if t.has_measurer() && options.language_value().is_none() && options.word_break_value() == crate::WordBreak::Normal && !options.is_wrap_trailing_spaces() && options.text_box_trim_value() == crate::TextBoxTrim::None && options.has_default_font_extras() && options.text_dir_value() != TextDir::Fixed(Flow::Rtl) {
            let (width, wrap) = custom_width_wrap(max_width, options.is_wrap_anywhere());
            if let Some(m) = t.try_measure_custom(
                text,
                style,
                width,
                wrap,
                options.alignment(),
                options.line_height_mode_value(),
                true,
                options.mono_tab_columns_value(),
                1.0,
            ) {
                for line in m.lines {
                    let range = strip_trailing_line_break(line.bytes, bytes);
                    let block_min = if line.top.is_finite() { line.top } else { 0.0 };
                    let height = if line.height.is_finite() && line.height > 0.0 {
                        line.height
                    } else {
                        0.0
                    };
                    on_line(MeasuredLineMetrics {
                        range,
                        baseline: line.baseline,
                        block_min,
                        block_max: block_min + height,
                        line_height: height,
                    });
                }
                return;
            }
        }

        let fast_plan = if !secure
            && !t.has_measurer()
            && options.line_height_mode_value() == LineHeightMode::Relative
            && options.language_value().is_none() && options.word_break_value() == crate::WordBreak::Normal && !options.is_wrap_trailing_spaces() && options.text_box_trim_value() == crate::TextBoxTrim::None && options.has_default_font_extras()
            && options.text_dir_value() != TextDir::Fixed(Flow::Rtl)
            && max_width.is_none_or(|w| w.is_finite() && w > 0.0)
            && style.size.is_finite()
            && style.size > 0.0
        {
            t.follow_global_epochs();
            if !t.font_state.script_fallbacks.contains_key(b"Latn") {
                t.ascii_line_with(style, 1.0, options.is_wrap_anywhere(), &[]).and_then(|ascii| {
                    if matches!(ascii.fast_break, AsciiFastBreak::Ineligible)
                        || !ascii.line_height.is_finite()
                        || !ascii.over.is_finite()
                        || !ascii.empty_line_height.is_finite()
                    {
                        return None;
                    }
                    let fw_cfg = if max_width.is_some() {
                        Some(FixedWrapCfg::from_ascii(
                            &ascii,
                            style.family,
                            1.0,
                            max_width,
                            options.mono_tab_columns_value(),
                            options.is_wrap_anywhere(),
                        )?)
                    } else {
                        None
                    };
                    Some((ascii, fw_cfg))
                })
            } else {
                None
            }
        } else {
            None
        };

        let mut state = StreamState {
            t,
            style,
            max_width,
            options,
            secure,
            ephemeral_primed: false,
            empty_metrics: None,
            y: 0.0,
            on_line,
        };
        if let Some((ascii, fw_cfg)) = fast_plan {
            state.run_ascii_fast(text, &ascii, fw_cfg);
        } else {
            state.run_chunked_fallback(text);
        }
    });
}

/// Streams each visual line's UTF-8 byte range (without trailing `\r` or `\n`) and exact unrounded
/// typographic line height in logical points without populating `TextSystem`'s layout cache or
/// growing `EngineScratch` past `OVERSIZED_SCRATCH_TEXT_BYTES`.
///
/// Produces bit-identical `(range, line_height)` pairs to [`super::measure_line_metrics_with`].
/// When `secure` is `true`, every chunk shapes in a throwaway `Keep::Secret` context.
#[doc(hidden)]
#[inline]
pub fn measure_line_heights_with(
    text: &str,
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
    secure: bool,
    mut on_line: impl FnMut(Range<usize>, f32),
) {
    stream_line_metrics_inner(text, style, max_width, options, secure, &mut |m| {
        on_line(m.range, m.line_height);
    });
}
