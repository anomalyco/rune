//! A text field's visual lines in window points (`Runtime::text_line`, `Tx::text_line`), so an
//! app can align a gutter, per-line notes or rules with the field's own lines.
use super::*;

/// One visual line of a `text_input`, as [`Runtime::text_line`] and
/// [`Tx::text_line`](crate::Tx::text_line) read it from the last layout. Bytes index the
/// field's [`TextEdit`](crate::TextEdit) text.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct TextLine {
    /// The line's box `[x, y, w, h]` in window points at its laid-out place, after scrolling:
    /// `y` and `h` are the line's, `x` and `w` span the field's laid-out text.
    pub rect: [f32; 4],
    /// The line's first byte.
    pub start: usize,
    /// The previous visual line's first byte; `None` on the first line.
    pub prev: Option<usize>,
    /// The next visual line's first byte; `None` on the last line.
    pub next: Option<usize>,
}

/// Where an IME preedit sits in the drawn text: the model range it replaces and its length.
fn splice(e: &crate::edit::TextEdit) -> Option<(usize, usize, usize)> {
    let (p, _) = e.preedit()?;
    let (a, b) = e.range();
    Some((a, b, p.len()))
}

/// Model byte `byte` in the drawn (display) text: a byte the preedit replaces, and the byte it
/// sits at, land where the preedit starts.
fn to_display(e: &crate::edit::TextEdit, byte: usize) -> usize {
    let byte = byte.min(e.text.len());
    match splice(e) {
        Some((a, _, _)) if byte <= a => byte,
        Some((a, b, _)) if byte < b => a,
        Some((a, b, len)) => byte - (b - a) + len,
        None => byte,
    }
}

/// Drawn (display) byte `byte` in the model text: a byte inside the preedit lands where it starts.
fn to_model(e: &crate::edit::TextEdit, byte: usize) -> usize {
    match splice(e) {
        Some((a, b, len)) if byte >= a + len => (byte - len + (b - a)).min(e.text.len()),
        Some((a, _, _)) if byte > a => a,
        _ => byte.min(e.text.len()),
    }
}

/// Whether the visual line starting at display byte `start` begins a model line. A line that
/// starts inside the preedit or just past it continues the one above, so the visual lines a
/// composition covers read as one line and model line starts strictly increase.
fn heads(e: &crate::edit::TextEdit, start: usize) -> bool {
    splice(e).is_none_or(|(a, _, len)| !(a < start && start <= a + len))
}

/// The first display byte of the visual line above (`!down`) or below (`down`) the one
/// starting at display byte `start`.
fn step(flow: TextFlow<'_>, len: usize, start: usize, down: bool) -> Option<usize> {
    if !down && start == 0 { return None; }
    let (b, _) = flow.move_line(start, down, None)?;
    let b = flow.line_edge(b.min(len), false).min(len);
    (if down { b > start } else { b < start }).then_some(b)
}

impl RuntimeCore {
    /// The visual line holding byte `byte` of the text field named `key` (a key or key path, as
    /// [`Runtime::find`] resolves it), focused or not, from the last layout. `None` when `key`
    /// is missing, exiting, not a text field, or secure. While an IME composes, the visual lines
    /// the composition covers read as one line.
    pub fn text_line(&self, key: &str, byte: usize) -> Option<TextLine> {
        let i = self.live_named(None, key)?;
        let n = &self.tree.nodes[i];
        if n.is_secure() { return None; }
        let (inp, spec, laid) = (n.input.as_deref()?, n.text.as_deref()?, n.text_layout.as_ref()?);
        let e = &inp.edit;
        let flow = laid.view();
        let s = self.env.scale;
        let len = spec.content.len();
        let at = spec.content.floor_char_boundary(to_display(e, byte).min(len));
        let mut start = flow.line_edge(at, false).min(len);
        while !heads(e, start) && let Some(up) = step(flow, len, start, false) {
            start = up;
        }
        let mut last = start;
        let next = loop {
            match step(flow, len, last, true) {
                Some(b) if heads(e, b) => break Some(b),
                Some(b) => last = b,
                None => break None,
            }
        };
        let mut prev = step(flow, len, start, false);
        while let Some(p) = prev.filter(|&p| !heads(e, p)) {
            prev = step(flow, len, p, false);
        }
        let [x, y] = self.field_text_origin(&self.tree.nodes, i, inp, spec, laid);
        let line_px = spec.style.line_px();
        let (top_y0, _) = flow.line_bounds(start, parley::Affinity::Downstream);
        let (bot_y0, bot_y1) = flow.line_bounds(last, parley::Affinity::Downstream);
        let y0 = top_y0 / s;
        let y1 = if bot_y1 > bot_y0 { bot_y1 / s } else { bot_y0 / s + line_px };
        Some(TextLine {
            rect: [x, y + y0, text_width(flow.full_width()) / s, (y1 - y0).max(0.0)],
            start: to_model(e, start),
            prev: prev.map(|b| to_model(e, b)),
            next: next.map(|b| to_model(e, b)),
        })
    }
}


/// One laid-out visual run of the currently focused non-secure `text_input`, with per-character
/// boxes in window points (after scroll and zoom). Used by iOS `UITextInput` geometry queries
/// (`firstRectForRange:`, `caretRectForPosition:`, `selectionRectsForRange:`,
/// `closestPositionToPoint:`, `characterRangeAtPoint:`).
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FieldLine {
    /// Byte range in the focused field's drawn text covered by this visual run.
    pub(crate) range: std::ops::Range<usize>,
    /// Visual run box `[x, y, w, h]` in window points.
    pub(crate) rect: [f32; 4],
    /// UTF-8 byte lengths of each cluster covering `range` in logical order.
    pub(crate) lengths: Vec<u8>,
    /// Visual left x-offset of each cluster relative to `rect[0]` in window points.
    pub(crate) positions: Vec<f32>,
    /// Visual width of each cluster in window points.
    pub(crate) widths: Vec<f32>,
    /// Whether this run flows right-to-left.
    pub(crate) rtl: bool,
    /// True when this run continues the same visual line as the previous `FieldLine`.
    pub(crate) continues_line: bool,
}

#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
fn field_line_from_run(run: crate::a11y::text::runs::Line, zoom: f32) -> FieldLine {
    let rect = [
        run.rect[0] * zoom,
        run.rect[1] * zoom,
        run.rect[2] * zoom,
        run.rect[3] * zoom,
    ];
    let to_vis_left = |pos: f32, w: f32| -> f32 {
        let local = if run.rtl {
            (run.rect[2] - pos - w).max(0.0)
        } else {
            pos
        };
        local * zoom
    };

    if let Some(raw_offsets) = run.raw_offsets {
        // Normalize replaced-label runs back to raw drawn-text byte spans so every entry's
        // length sums to `run.range.len()`.
        let mut lengths = Vec::new();
        let mut positions = Vec::new();
        let mut widths = Vec::new();
        let mut i = 0usize;
        while i < run.lengths.len() {
            let start_byte = raw_offsets.get(i).copied().unwrap_or(run.range.start);
            let mut j = i + 1;
            while j < run.lengths.len() && raw_offsets.get(j).copied() == Some(start_byte) {
                j += 1;
            }
            let end_byte = raw_offsets.get(j).copied().unwrap_or(run.range.end);
            let mut left = f32::INFINITY;
            let mut right = f32::NEG_INFINITY;
            for k in i..j {
                let vl = to_vis_left(run.positions[k], run.widths[k]);
                let vw = (run.widths[k] * zoom).max(0.0);
                left = left.min(vl);
                right = right.max(vl + vw);
            }
            if !left.is_finite() {
                left = 0.0;
                right = 0.0;
            }
            let mut cur = start_byte;
            let mut first = true;
            while cur < end_byte {
                let step = (end_byte - cur).min(255);
                lengths.push(step as u8);
                if first {
                    positions.push(left);
                    widths.push((right - left).max(0.0));
                    first = false;
                } else {
                    positions.push(right);
                    widths.push(0.0);
                }
                cur += step;
            }
            i = j;
        }
        return FieldLine {
            range: run.range,
            rect,
            lengths,
            positions,
            widths,
            rtl: run.rtl,
            continues_line: run.continues_line,
        };
    }

    let n = run.lengths.len().min(run.positions.len()).min(run.widths.len());
    let mut positions = Vec::with_capacity(n);
    let mut widths = Vec::with_capacity(n);
    for k in 0..n {
        positions.push(to_vis_left(run.positions[k], run.widths[k]));
        widths.push((run.widths[k] * zoom).max(0.0));
    }
    FieldLine {
        range: run.range,
        rect,
        lengths: run.lengths[..n].to_vec(),
        positions,
        widths,
        rtl: run.rtl,
        continues_line: run.continues_line,
    }
}

impl RuntimeCore {
    /// Per-character visual lines of the currently focused non-secure `text_input`, in window
    /// points (after scrolling and zoom). Returns `None` when no field is focused or when the
    /// focused field is exiting, disabled, secure, or not yet laid out.
    #[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
    pub(crate) fn focused_field_lines(&self) -> Option<Vec<FieldLine>> {
        let i = self.focused_index()?;
        if self.subtree_exiting(i) || self.node_disabled(i) {
            return None;
        }
        let n = &self.tree.nodes[i];
        if n.is_secure() {
            return None;
        }
        let (inp, spec) = (n.input.as_deref()?, n.text.as_deref()?);
        if !inp.edit.focused || inp.edit.is_secure() {
            return None;
        }
        let valid = self.tree.built && self.paint.drawn.len() == self.tree.nodes.len();
        let rect = if valid { self.drawn_box(i) } else { n.target };
        let z = if valid {
            self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4)
        } else {
            1.0
        };
        let zoom = self.host.zoom.k;
        if let Some(g) = inp.geometry.as_deref() {
            let runs = crate::a11y::text::runs::geometry_lines(g, &spec.content, [rect[0], rect[1]], z);
            return Some(runs.into_iter().map(|r| field_line_from_run(r, zoom)).collect());
        }
        let laid = n.text_layout.as_ref()?;
        let flow = laid.view();
        let s = self.env.scale;
        let [mut ox, oy] = links::origin(n, spec, flow, rect, s, z);
        if inp.single_line {
            ox -= self.edit.single_line_scroll(&n.path) * z;
        }
        let runs = crate::a11y::text::runs::lines(flow, &spec.content, &spec.cold.pills, s / z, [ox, oy]);
        let mut out: Vec<FieldLine> = runs.into_iter().map(|r| field_line_from_run(r, zoom)).collect();
        // When text ends with a newline, append a trailing empty line at `content.len()` so
        // caret/hit queries on the blank line below the break land on the right row.
        if spec.content.ends_with('\n') && out.last().is_none_or(|l| !l.range.is_empty()) {
            let end = spec.content.len();
            let bb = flow.caret(end, parley::Affinity::Downstream, 0.0);
            let x = (ox + (bb.x0 as f32 / s) * z) * zoom;
            let y = (oy + (bb.y0 as f32 / s) * z) * zoom;
            let h = if bb.y1 > bb.y0 {
                ((bb.y1 - bb.y0) as f32 / s) * z * zoom
            } else {
                spec.style.line_px() * z * zoom
            };
            out.push(FieldLine {
                range: end..end,
                rect: [x, y, 0.0, h],
                lengths: Vec::new(),
                positions: Vec::new(),
                widths: Vec::new(),
                rtl: false,
                continues_line: false,
            });
        }
        Some(out)
    }
}
#[cfg(test)]
#[path = "field_lines_tests.rs"]
mod tests;
