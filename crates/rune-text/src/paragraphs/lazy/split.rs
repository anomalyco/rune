//! Splitting packed waiting ASCII runs around the visible row band during lazy fill.

use std::hash::{Hash, Hasher};

use super::super::*;
use super::advance_waiting_y;

/// How many lines a fill takes out of a run at once, at least: those it shapes next and the rows
/// around them. The rest stay runs, so the frames after a long paste hold a few records, not one
/// per line.
const SPLIT_LINES: usize = 64;

/// Run `k` taken apart where `rows` meet it, or at its end nearest them: its lines there as
/// waiting paragraphs of their own, keyed as `key_paragraphs` keys a line, between the runs its
/// lines before and after them stay, each as wide as its widest line.
pub(super) fn split_run(
    lazy: &Lazy,
    max_width: Option<f32>,
    paragraphs: &[Paragraph],
    k: usize,
    sh: types::ShiftDelta,
    rows: (f32, f32),
) -> Vec<Paragraph> {
    let r = &paragraphs[k];
    let (r_start, r_end, r_y, mut line_offset) = r.resolved_coords(sh);
    let (n, h) = (r.lines as usize, lazy.ascii.height);
    let base_y = f64::from(r_y) + f64::from(r.y_frac);
    let pick = |y: f32| ((f64::from(y) - base_y) / f64::from(h)).floor().clamp(0.0, n as f64) as usize;
    let (top, bottom) = (pick(rows.0), (pick(rows.1) + 1).min(n));
    let room = SPLIT_LINES.saturating_sub(bottom.saturating_sub(top)).div_ceil(2);
    let a = top.saturating_sub(room).min(n.saturating_sub(SPLIT_LINES));
    let b = (bottom + room).max(a + SPLIT_LINES).min(n);
    let mut out = Vec::with_capacity(b - a + 2);
    let mut flow = k.checked_sub(1).map_or(lazy.start_flow, |i| paragraphs[i].flow());
    let mut y = base_y;
    // The run gathered before `a` or after `b`: its first byte, its lines and its widest line's width.
    let mut run: Option<(usize, u32, f32)> = None;
    let run_slice = lazy.content.slice(r_start..r_end);
    let run_str: &str = &run_slice;
    let mut at = r_start;
    for (j, raw) in run_str.split('\n').enumerate() {
        let raw_len = raw.len();
        let words = if at + raw_len < r_end { raw.strip_suffix('\r').unwrap_or(raw) } else { raw };
        let (s, e) = (at, at + words.len());
        at += raw_len + 1;
        // Printable ASCII, as every line of a run is: its letters are its strong characters.
        flow = lazy.forced.or_else(|| words.bytes().any(|c| c.is_ascii_alphabetic()).then_some(Flow::Ltr)).unwrap_or(flow);
        if j < a || j >= b {
            let floor = run.map_or(0.0, |g| g.2);
            let w = lazy.ascii.one_line(words, max_width, floor, true).map_or(floor, |(_, w)| w);
            let (start, lines, widest) = run.map_or((s, 1, w), |(start, lines, widest)| (start, lines + 1, widest.max(w)));
            run = Some((start, lines, widest));
            if j + 1 == a || j + 1 == n {
                run = None;
                let key = keying::run_key_words(&run_str[start - r_start..e - r_start], start, e, lazy.style_key, flow, lines, &lazy.spans, lazy.disjoint_spans);
                let height = (f64::from(lines) * f64::from(h)) as f32;
                out.push(Paragraph::waiting_record(start, e, y, height, widest, key, None, r.layout.clone(), lines, line_offset, flow, true));
                line_offset = line_offset.saturating_add(lines);
                y = advance_waiting_y(y, lines, h);
            }
            continue;
        }
        let mut hs = hash::KeyHasher::default();
        (words, lazy.style_key, flow == Flow::Rtl, Block::Paragraph).hash(&mut hs);
        keying::hash_layout_spans(&lazy.spans, s, e, &[], lazy.disjoint_spans, &mut hs);
        let (height, w) = lazy.ascii.one_line(words, max_width, 0.0, true).unwrap_or((h, 0.0));
        out.push(Paragraph::waiting_record(s, e, y, height, w, hs.finish(), None, r.layout.clone(), 1, line_offset, flow, false));
        line_offset = line_offset.saturating_add(1);
        y += f64::from(height);
    }
    out
}