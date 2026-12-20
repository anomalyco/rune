//! Measured horizontal extents of unwrapped diff lines in points, cached per
//! `(TextStyle, font_epoch)` so horizontal scroll ranges match the active platform font metrics
//! (macOS, Windows, Linux, web), wide characters (CJK/emoji), tabs, tracking, and custom fonts.

use rune::{Family, TextStyle};

use super::DiffState;
use crate::diff::FileDiff;
use crate::diff::view::{MAX_SHAPED_LINE_BYTES, shaped_unwrapped_line};

/// Cap on exact fallback shaping calls per file for pathological inputs (e.g. thousands of lines
/// of zero-width characters whose conservative upper bound exceeds their laid-out width).
const MAX_EXACT_MEASURES: usize = 256;

pub(super) struct MeasuredWidths {
    font: TextStyle,
    metrics: crate::MetricsKey,
    widths: Vec<f32>,
}

/// The advance in points of one monospace column / digit in `font`, from the active text system,
/// falling back to `0.6 * font.size` when metrics are unavailable.
pub(crate) fn mono_advance(font: TextStyle) -> f32 {
    if let Some((advance, _, _)) = rune::text::ascii_metrics(font) {
        let digits = (b'0'..=b'9')
            .map(|b| advance[(b - 0x20) as usize])
            .fold(0.0f32, f32::max);
        if digits.is_finite() && digits > 0.0 {
            return digits;
        }
    }
    let w = rune::text::measure("0", &[], font, None).0;
    if w.is_finite() && w > 0.0 { w } else { 0.6 * font.size }
}

impl DiffState {
    /// Widest rendered unwrapped code line of `file` in points for `font`, cached on
    /// `(font, crate::MetricsKey)` so unchanged frames do an O(1) lookup.
    pub(crate) fn file_code_width(&self, file: usize, font: TextStyle) -> f32 {
        let pre_epoch = rune::text::font_epoch();
        let pre_metrics = crate::metrics_key();
        if let Some(mk) = pre_metrics
            && let Some(m) = self.file_widths.borrow().as_ref()
            && m.font == font
            && m.metrics == mk
        {
            return m.widths.get(file).copied().unwrap_or(0.0);
        }
        let ascii = rune::text::ascii_metrics(font);
        let widths: Vec<f32> = self
            .files
            .iter()
            .enumerate()
            .map(|(i, f)| file_max_width(f, font, ascii.as_ref(), self.editing() == Some(i)))
            .collect();
        let out = widths.get(file).copied().unwrap_or(0.0);
        if let Some(metrics) = pre_metrics.filter(|&mk| crate::settled_metrics_key(pre_epoch) == Some(mk)) {
            *self.file_widths.borrow_mut() = Some(MeasuredWidths { font, metrics, widths });
        }
        out
    }

    /// Re-measure `file` after an in-place edit. While `grow_only` is true, keeps the prior max
    /// width so the horizontal scroll range does not shrink and jitter while typing.
    pub(super) fn refresh_file_width(&self, file: usize, grow_only: bool) {
        let mut slot = self.file_widths.borrow_mut();
        let Some(m) = slot.as_mut() else { return };
        let pre_epoch = rune::text::font_epoch();
        if crate::metrics_key() != Some(m.metrics) || file >= m.widths.len() {
            *slot = None;
            return;
        }
        let ascii = rune::text::ascii_metrics(m.font);
        let measured = file_max_width(&self.files[file], m.font, ascii.as_ref(), self.editing() == Some(file));
        if crate::settled_metrics_key(pre_epoch) != Some(m.metrics) {
            *slot = None;
            return;
        }
        m.widths[file] = if grow_only { m.widths[file].max(measured) } else { measured };
    }
}

fn file_max_width(file: &FileDiff, font: TextStyle, ascii: Option<&([f32; 95], f32, bool)>, editing: bool) -> f32 {
    let mono_family = matches!(font.family, Family::Mono | Family::SystemMono);
    let mut best_ascii: Option<(u32, &str)> = None;
    let mut best_tabbed: Option<(u32, &str)> = None;
    let mut candidates: Vec<(f32, usize, &str)> = Vec::new();

    file.for_each_line(editing, |raw_line| {
        if raw_line.is_empty() {
            return;
        }
        let raw_limit = raw_line.floor_char_boundary(MAX_SHAPED_LINE_BYTES.min(raw_line.len()));
        let prefix = &raw_line[..raw_limit];
        let over = raw_limit < raw_line.len();
        let bytes = prefix.as_bytes();
        if let Some(&(ref advance, widest, true)) = ascii {
            if is_printable_ascii(bytes) {
                let cols = (bytes.len() + usize::from(over)) as u32;
                if best_ascii.is_none_or(|(c, _)| cols > c) {
                    best_ascii = Some((cols, raw_line));
                }
                return;
            }
            if is_printable_ascii_or_tab(bytes) {
                let cols = capped_tabbed_columns(bytes, over, mono_family);
                if best_tabbed.is_none_or(|(c, _)| cols > c) {
                    best_tabbed = Some((cols, raw_line));
                }
                return;
            }
            let ub = line_upper_bound(prefix, over, Some((advance, widest)), font.size, mono_family);
            let idx = candidates.len();
            candidates.push((ub, idx, raw_line));
        } else {
            let ub = line_upper_bound(prefix, over, ascii.map(|(a, w, _)| (a, *w)), font.size, mono_family);
            let idx = candidates.len();
            candidates.push((ub, idx, raw_line));
        }
    });

    let mut best_w = 0.0f32;
    if let Some((_, line)) = best_ascii {
        best_w = best_w.max(measure_line(line, font));
    }
    if let Some((_, line)) = best_tabbed {
        best_w = best_w.max(measure_line(line, font));
    }
    if !candidates.is_empty() {
        candidates.retain(|&(ub, _, _)| ub > best_w);
        rune_core::sort::small_sort_unstable_by(&mut candidates, |a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)).is_lt());
        for &(ub, _, line) in candidates.iter().take(MAX_EXACT_MEASURES) {
            if ub <= best_w {
                break;
            }
            best_w = best_w.max(measure_line(line, font));
        }
    }
    best_w
}

/// Measures one unwrapped line exactly as `View::code` lays it out (tabs expanded and capped at
/// `MAX_SHAPED_LINE_BYTES` via `shaped_unwrapped_line`, then shaped with `rune::text::measure`).
fn measure_line(line: &str, font: TextStyle) -> f32 {
    let shown = shaped_unwrapped_line(line);
    rune::text::measure(&shown, &[], font, None).0
}

/// Whether every byte of `s` is printable ASCII (`0x20..0x7f`), eight bytes at a time.
fn is_printable_ascii(s: &[u8]) -> bool {
    let (chunks, rem) = s.as_chunks::<8>();
    for &c in chunks {
        let w = u64::from_le_bytes(c);
        let low = w.wrapping_sub(0x2020_2020_2020_2020) & !w;
        let high = w.wrapping_add(0x0101_0101_0101_0101) | w;
        if (low | high) & 0x8080_8080_8080_8080 != 0 {
            return false;
        }
    }
    rem.iter().all(|b| (0x20..0x7f).contains(b))
}

fn is_printable_ascii_or_tab(s: &[u8]) -> bool {
    s.iter().all(|&b| (0x20..0x7f).contains(&b) || b == b'\t')
}

/// Rendered column count of a printable-ASCII-or-tab prefix in a fixed-pitch font after
/// `shaped_unwrapped_line`'s post-expansion `MAX_SHAPED_LINE_BYTES` cap (and `rune-text`'s
/// 4-column `mono_tab_stops` when `mono_family` is true).
fn capped_tabbed_columns(bytes: &[u8], raw_over: bool, mono_family: bool) -> u32 {
    let limit = MAX_SHAPED_LINE_BYTES as u32;
    let mut expanded = 0u32;
    let mut mcol = 0u32;
    let mut truncated = raw_over;
    for &b in bytes {
        if b == b'\t' {
            let pad = 3 - (expanded % 4);
            let step = 1 + pad;
            if expanded + step > limit {
                let rem = limit.saturating_sub(expanded);
                if rem > 0 {
                    let rem_pad = rem - 1;
                    mcol += if mono_family { (4 - (mcol % 4)) + rem_pad } else { rem };
                }
                truncated = true;
                break;
            }
            expanded += step;
            mcol += if mono_family { (4 - (mcol % 4)) + pad } else { step };
        } else {
            if expanded >= limit {
                truncated = true;
                break;
            }
            expanded += 1;
            mcol += 1;
        }
    }
    mcol + u32::from(truncated)
}

/// Conservative upper bound in points for a line's unwrapped rendered width, used to prune exact
/// `rune::text::measure` calls via branch-and-bound.
fn line_upper_bound(line: &str, raw_over: bool, ascii: Option<(&[f32; 95], f32)>, font_size: f32, mono_family: bool) -> f32 {
    let tab_mult = if mono_family { 7.0 } else { 4.0 };
    match ascii {
        Some((advance, widest)) => {
            let tab_w = tab_mult * widest.max(advance[0]);
            let non_ascii_ub = widest.max(font_size) * 3.0;
            let mut sum = 0.0f32;
            for ch in line.chars() {
                let u = ch as u32;
                if (0x20..0x7f).contains(&u) {
                    sum += advance[(u - 0x20) as usize];
                } else if ch == '\t' {
                    sum += tab_w;
                } else {
                    sum += non_ascii_ub;
                }
            }
            if raw_over {
                sum += non_ascii_ub;
            }
            sum * 1.05 + 2.0
        }
        None => {
            let char_ub = font_size.max(1.0);
            let mut sum = 0.0f32;
            for ch in line.chars() {
                if ch == '\t' {
                    sum += tab_mult * char_ub;
                } else if ch.is_ascii() {
                    sum += char_ub * 1.5;
                } else {
                    sum += char_ub * 3.0;
                }
            }
            if raw_over {
                sum += char_ub * 3.0;
            }
            sum + 2.0
        }
    }
}
