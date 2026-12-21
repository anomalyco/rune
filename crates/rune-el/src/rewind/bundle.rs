//! A stretch of a clip as a folder someone else can read: `trace.jsonl` (motion-lint's format),
//! `contact.png` (a contact sheet drawn from the recorded rects) and `summary.md`.

use std::fmt::Write as _;
use std::io::Write as _;
use std::ops::Range;
use std::path::{Path, PathBuf};

use super::clip::{Change, Clip, Shot};

/// What [`Clip::write_bundle`] wrote.
#[derive(Clone, Debug)]
pub struct Bundle {
    dir: PathBuf,
    summary: String,
    frames: Range<usize>,
}

impl Bundle {
    /// The folder.
    pub fn dir(&self) -> &Path { &self.dir }
    /// `summary.md`'s text: the note, the stretch, the jumps and what moved most.
    pub fn summary(&self) -> &str { &self.summary }
    /// The frames it holds.
    pub fn frames(&self) -> Range<usize> { self.frames.clone() }
    /// The files in it.
    pub fn files(&self) -> [PathBuf; 3] {
        ["summary.md", "trace.jsonl", "contact.png"].map(|f| self.dir.join(f))
    }
}

const TILE_W: u32 = 320;
const MAX_TILE_H: u32 = 4096;
const TILES: usize = 12;
const COLS: usize = 4;

impl Clip {
    /// Writes frames `range` (clamped to the clip) into `dir`, created if missing, with `note`
    /// at the top of the summary.
    pub fn write_bundle(&self, dir: &Path, range: Range<usize>, note: &str) -> std::io::Result<Bundle> {
        let range = if self.is_empty() {
            0..0
        } else {
            let end = range.end.min(self.len());
            range.start.min(end.saturating_sub(1))..end.max(1).min(self.len())
        };
        std::fs::create_dir_all(dir)?;
        let mut change_data = Vec::new();
        let mut change_offs = Vec::with_capacity(range.len() + 1);
        for k in range.clone() {
            change_offs.push(change_data.len());
            self.push_changes_into(k, &mut change_data);
        }
        change_offs.push(change_data.len());
        self.write_trace(&dir.join("trace.jsonl"), range.clone(), &change_data, &change_offs)?;
        let tiles = self.pick_tiles(range.clone());
        self.write_contact(&dir.join("contact.png"), &tiles)?;
        let summary = self.summary_text(range.clone(), note, &change_data, &change_offs, &tiles);
        std::fs::write(dir.join("summary.md"), &summary)?;
        Ok(Bundle { dir: dir.to_owned(), summary, frames: range })
    }

    fn write_trace(
        &self,
        path: &Path,
        range: Range<usize>,
        change_data: &[Change],
        change_offs: &[usize],
    ) -> std::io::Result<()> {
        let mut out = std::io::BufWriter::new(std::fs::File::create(path)?);
        let (vw, vh) = (finite_or_zero(self.viewport.0), finite_or_zero(self.viewport.1));
        let hz = sanitized_hz(self.frame_interval());
        writeln!(out, r#"{{"type":"header","launch":"rune-rewind","width":{vw},"height":{vh},"hz":{hz},"scale":1,"platform":"rune","units":"pt","clock":"wall"}}"#)?;
        let mut described = vec![false; self.names.len()];
        let start_t = self.time(range.start);
        let first = range.start;
        let mut last: Vec<Option<Shot>> = vec![None; self.names.len()];
        let mut state: Vec<Option<Shot>> = vec![None; self.names.len()];
        for (id, shot) in self.before(first) {
            state[id as usize] = Some(shot);
        }
        let (mut metas, mut elems, mut gone) = (String::new(), String::new(), String::new());
        for (k, w) in range.zip(change_offs.windows(2)) {
            for c in &change_data[w[0]..w[1]] { state[c.id as usize] = c.after; }
            metas.clear();
            elems.clear();
            gone.clear();
            for (i, now) in state.iter().enumerate() {
                if *now == last[i] { continue; }
                match now {
                    Some(s) => {
                        if !described[i] {
                            described[i] = true;
                            if !metas.is_empty() { metas.push(','); }
                            write!(metas, r#"{{"id":{},"cls":"rune","nm":"#, i + 1).ok();
                            write_json_str(&mut metas, &self.names[i]);
                            metas.push_str(r#","host":"rune"}"#);
                        }
                        let [x, y, w, h] = s.rect;
                        if !elems.is_empty() { elems.push(','); }
                        write!(elems, "[{},{x},{y},{w},{h},{},0,0]", i + 1, s.opacity).ok();
                    }
                    None => {
                        if !gone.is_empty() { gone.push(','); }
                        write!(gone, "{}", i + 1).ok();
                    }
                }
                last[i] = *now;
            }
            let raw_ms = (self.time(k) - start_t) * 1000.0;
            let ms = if raw_ms.is_finite() { raw_ms } else { 0.0 };
            write!(out, r#"{{"t":{ms:.3},"n":1"#)?;
            if !metas.is_empty() { write!(out, r#","m":[{metas}]"#)?; }
            if !elems.is_empty() { write!(out, r#","e":[{elems}]"#)?; }
            if !gone.is_empty() { write!(out, r#","g":[{gone}]"#)?; }
            writeln!(out, "}}")?;
        }
        out.flush()
    }

    /// Up to `TILES` frames: every jump first, then the busiest of the rest, in order.
    fn pick_tiles(&self, range: Range<usize>) -> Vec<usize> {
        if self.is_empty() || range.is_empty() {
            return Vec::new();
        }
        let mut picked: Vec<usize> = range.clone().filter(|&k| self.has_jump(k)).take(TILES).collect();
        let need = TILES.saturating_sub(picked.len());
        if need > 0 {
            let mut rest: Vec<usize> = range.clone().filter(|&k| !self.has_jump(k) && self.activity(k) > 0.0).collect();
            if rest.len() > need {
                rune_core::sort::small_sort_unstable_by(&mut rest, |a, b| {
                    self.activity(*b).total_cmp(&self.activity(*a)).then_with(|| a.cmp(b)).is_lt()
                });
                picked.extend_from_slice(&rest[..need]);
            } else {
                picked.extend(rest);
            }
        }
        if picked.is_empty() { picked.push(range.end.saturating_sub(1)); }
        rune_core::sort::sort_usize(&mut picked);
        picked
    }

    fn write_contact(&self, path: &Path, tiles: &[usize]) -> std::io::Result<()> {
        let (vw, vh) = (finite_or_zero(self.viewport.0).max(1.0), finite_or_zero(self.viewport.1).max(1.0));
        let scale = TILE_W as f32 / vw;
        let raw_h = f64::from(vh) * f64::from(scale);
        let tile_h = if raw_h.is_finite() {
            raw_h.round().clamp(1.0, f64::from(MAX_TILE_H)) as u32
        } else {
            MAX_TILE_H
        };
        let overflow = || std::io::Error::new(std::io::ErrorKind::InvalidInput, "contact sheet dimensions overflow");
        let cols = COLS.min(tiles.len()).max(1);
        let rows = tiles.len().div_ceil(cols);
        let gap = 8u32;
        let cols_u32 = u32::try_from(cols).map_err(|_| overflow())?;
        let rows_u32 = u32::try_from(rows).map_err(|_| overflow())?;
        let w = cols_u32.checked_mul(TILE_W + gap).and_then(|v| v.checked_add(gap)).ok_or_else(overflow)?;
        let h = rows_u32.checked_mul(tile_h + gap).and_then(|v| v.checked_add(gap)).ok_or_else(overflow)?;
        let mut px = vec![0u8; contact_buffer_len(w, h)?];
        for p in px.as_chunks_mut::<4>().0 { p.copy_from_slice(&[10, 10, 12, 255]); }
        let mut canvas = Canvas { px: &mut px, w, h };
        for (n, &k) in tiles.iter().enumerate() {
            let (ox, oy) = ((n % cols) as u32 * (TILE_W + gap) + gap, (n / cols) as u32 * (tile_h + gap) + gap);
            canvas.fill(ox, oy, TILE_W, tile_h, [24, 24, 28]);
            let at = |r: [f32; 4]| [ox as f32 + r[0] * scale, oy as f32 + r[1] * scale, r[2] * scale, r[3] * scale];
            let clip = [ox as f32, oy as f32, TILE_W as f32, tile_h as f32];
            for (_, s) in self.frame(k) {
                let grey = (40.0 + 80.0 * s.opacity.clamp(0.0, 1.0)) as u8;
                canvas.outline(at(s.rect), clip, [grey, grey, grey + 6]);
            }
            for c in self.changes(k).iter().rev() {
                let Some(s) = c.after.or(c.before) else { continue };
                let color = if c.jump { [255, 84, 84] } else { [255, 204, 64] };
                if let Some(b) = c.before.filter(|_| c.after.is_some()) { canvas.outline(at(b.rect), clip, [110, 90, 40]); }
                canvas.outline(at(s.rect), clip, color);
            }
        }
        crate::hooks::write_png(path, w, h, &px)
    }

    fn summary_text(
        &self,
        range: Range<usize>,
        note: &str,
        change_data: &[Change],
        change_offs: &[usize],
        tiles: &[usize],
    ) -> String {
        let mut s = String::with_capacity(512);
        s.push_str("# Rewind clip\n\n");
        if !note.trim().is_empty() { writeln!(s, "> {}\n", note.trim().replace('\n', "\n> ")).ok(); }
        let (vw, vh) = (finite_or_zero(self.viewport.0), finite_or_zero(self.viewport.1));
        let hz = sanitized_hz(self.frame_interval());
        writeln!(s, "Frames {}–{} of {} ({:.2} s to {:.2} s before the freeze, {} frames at {hz} Hz), window {vw}×{vh} pt.\n",
            range.start, range.end.saturating_sub(1), self.len(), self.time(range.start), self.time(range.end.saturating_sub(1)),
            range.len()).ok();
        let mut has_jumps = false;
        for (k, w) in range.clone().zip(change_offs.windows(2)) {
            for c in change_data[w[0]..w[1]].iter().filter(|c| c.jump) {
                if !has_jumps {
                    has_jumps = true;
                    s.push_str("## Jumps\n\nMoved much further in one frame than in the frames either side.\n\n");
                }
                writeln!(s, "- frame {k} ({:.2} s): {}", self.time(k), c.label()).ok();
            }
        }
        if has_jumps {
            s.push('\n');
        }
        // Per element: how many frames it changed in, and its largest single-frame move.
        let mut most: Vec<(u32, usize, f32, usize, String)> = Vec::new();
        for (k, w) in range.clone().zip(change_offs.windows(2)) {
            for c in &change_data[w[0]..w[1]] {
                let d = c.distance();
                match most.iter_mut().find(|m| m.0 == c.id) {
                    Some(m) => { m.1 += 1; if d > m.2 { (m.2, m.3, m.4) = (d, k, c.label()); } }
                    None => most.push((c.id, 1, d, k, c.label())),
                }
            }
        }
        for (i, m) in most.iter_mut().enumerate() {
            m.0 = i as u32;
        }
        rune_core::sort::small_sort_unstable_by(&mut most, |a, b| {
            b.2.total_cmp(&a.2).then_with(|| a.0.cmp(&b.0)).is_lt()
        });
        if !most.is_empty() {
            writeln!(s, "## Moved most\n").ok();
            for (_, n, _, k, label) in most.iter().take(12) {
                writeln!(s, "- {label} at frame {k} (changed in {n} frames)").ok();
            }
            writeln!(s).ok();
        }
        s.push_str("## Files\n\n- `trace.jsonl`: every element's rect and opacity per frame, motion-lint's format (`motion-lint analyze trace.jsonl`).\n- `contact.png`: frames ");
        for (i, k) in tiles.iter().enumerate() {
            if i > 0 { s.push_str(", "); }
            write!(s, "{k}").ok();
        }
        s.push_str(" drawn from the recorded rects, left to right. Grey: on screen. Yellow: changed in that frame, its old place dimmer. Red: jumped.\n");
        s
    }
}

struct Canvas<'a> {
    px: &'a mut [u8],
    w: u32,
    h: u32,
}

impl Canvas<'_> {
    fn put(&mut self, x: i64, y: i64, c: [u8; 3]) {
        if x < 0 || y < 0 || x >= i64::from(self.w) || y >= i64::from(self.h) {
            return;
        }
        let Some(i) = usize::try_from(y)
            .ok()
            .and_then(|yu| usize::try_from(self.w).ok()?.checked_mul(yu))
            .and_then(|row| row.checked_add(usize::try_from(x).ok()?))
            .and_then(|px| px.checked_mul(4))
        else {
            return;
        };
        if let Some(slot) = i.checked_add(3).and_then(|end| self.px.get_mut(i..end)) {
            slot.copy_from_slice(&c);
        }
    }

    fn fill(&mut self, x: u32, y: u32, w: u32, h: u32, c: [u8; 3]) {
        for yy in y..y.saturating_add(h).min(self.h) {
            for xx in x..x.saturating_add(w).min(self.w) {
                self.put(i64::from(xx), i64::from(yy), c);
            }
        }
    }

    /// A one-pixel outline of `r`, cut to `clip`.
    fn outline(&mut self, r: [f32; 4], clip: [f32; 4], c: [u8; 3]) {
        let (x0, y0) = (r[0].max(clip[0]), r[1].max(clip[1]));
        let (x1, y1) = ((r[0] + r[2]).min(clip[0] + clip[2] - 1.0), (r[1] + r[3]).min(clip[1] + clip[3] - 1.0));
        if x1 < x0 || y1 < y0 { return; }
        let (ax, ay, bx, by) = (x0.round() as i64, y0.round() as i64, x1.round() as i64, y1.round() as i64);
        for x in ax..=bx {
            if r[1] >= clip[1] { self.put(x, ay, c); }
            if r[1] + r[3] <= clip[1] + clip[3] { self.put(x, by, c); }
        }
        for y in ay..=by {
            if r[0] >= clip[0] { self.put(ax, y, c); }
            if r[0] + r[2] <= clip[0] + clip[2] { self.put(bx, y, c); }
        }
    }
}

fn write_json_str(out: &mut String, s: &str) {
    out.reserve(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => { write!(out, "\\u{:04x}", c as u32).ok(); }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[inline]
fn finite_or_zero(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

#[inline]
fn sanitized_hz(interval: f64) -> f64 {
    let hz = if interval.is_finite() && interval > 0.0 {
        (1.0 / interval).round()
    } else {
        60.0
    };
    if hz.is_finite() && hz > 0.0 { hz } else { 60.0 }
}

fn contact_buffer_len(w: u32, h: u32) -> std::io::Result<usize> {
    usize::try_from(w)
        .ok()
        .and_then(|wu| usize::try_from(h).ok()?.checked_mul(wu)?.checked_mul(4))
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "contact sheet dimensions overflow"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rewind::tape::{Tape, quantize};

    #[cfg(not(target_arch = "wasm32"))]
    fn temp_bundle_dir(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("rune-el-rewind-{tag}-{}-{n}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        dir
    }

    #[test]
    fn next_active_guards_zero_step_and_overflow() {
        let empty = Clip::from_tape(&Tape::new(60.0, 1024));
        assert_eq!(empty.next_active(0, 0), None);
        assert_eq!(empty.next_active(0, 1), None);
        assert_eq!(empty.next_active(0, -1), None);
        assert_eq!(empty.next_active(0, isize::MIN), None);

        let mut tape = Tape::new(60.0, 1 << 16);
        let still = quantize([0.0, 0.0, 10.0, 10.0], 1.0);
        let moved = quantize([50.0, 0.0, 10.0, 10.0], 1.0);
        for (t, q) in [(0.0, still), (0.1, still), (0.2, moved)] {
            tape.begin(t, (400.0, 300.0));
            tape.sample_tagged(1, q, false, Some("box"), String::new);
            tape.end();
        }
        let clip = Clip::from_tape(&tape);
        assert_eq!(clip.len(), 3);
        assert_eq!(clip.next_active(0, 0), None);
        assert_eq!(clip.next_active(2, 0), None);
        assert_eq!(clip.next_active(0, 1), Some(2));
        assert_eq!(clip.next_active(2, 1), None);
        assert_eq!(clip.next_active(3, -1), Some(2));
        assert_eq!(clip.next_active(2, -1), None);
        assert_eq!(clip.next_active(0, -1), None);
        assert_eq!(clip.next_active(0, isize::MIN), None);
        assert_eq!(clip.next_active(0, isize::MAX), None);
        assert_eq!(clip.next_active(usize::MAX, 1), None);
        assert_eq!(clip.next_active(usize::MAX, -1), None);
        assert_eq!(clip.next_active(isize::MAX as usize, 1), None);
    }

    #[test]
    fn empty_clip_pick_tiles_is_empty() {
        let clip = Clip::from_tape(&Tape::new(60.0, 1024));
        assert!(clip.is_empty());
        assert!(clip.pick_tiles(0..0).is_empty());
        assert!(clip.pick_tiles(0..5).is_empty());
    }

    #[test]
    fn hz_and_contact_buffer_len_guard_overflow_and_non_finite() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -1.0, 1e-320, f64::MAX] {
            assert_eq!(sanitized_hz(bad), 60.0, "interval={bad}");
        }
        assert_eq!(sanitized_hz(1.0 / 120.0), 120.0);
        assert!(contact_buffer_len(u32::MAX, u32::MAX).is_err());
        assert_eq!(contact_buffer_len(10, 20).unwrap(), 800);
    }

    #[test]
    fn canvas_put_and_fill_guard_overflow_and_short_buffer() {
        let mut short = [0u8; 2];
        let mut c = Canvas { px: &mut short, w: 4, h: 4 };
        c.put(0, 0, [1, 2, 3]);
        c.fill(0, 0, 4, 4, [1, 2, 3]);
        assert_eq!(short, [0, 0]);

        let mut buf = [0u8; 16];
        let mut huge = Canvas { px: &mut buf, w: u32::MAX, h: u32::MAX };
        huge.put(i64::from(u32::MAX) - 1, i64::from(u32::MAX) - 1, [9, 9, 9]);
        huge.put(-1, 0, [9, 9, 9]);
        huge.fill(u32::MAX - 1, u32::MAX - 1, 10, 10, [9, 9, 9]);
        assert_eq!(buf, [0; 16]);

        let mut px = [0u8; 16];
        let mut small = Canvas { px: &mut px, w: 2, h: 2 };
        small.fill(1, 1, u32::MAX, u32::MAX, [7, 8, 9]);
        assert_eq!(&px[12..15], &[7, 8, 9]);
        assert_eq!(&px[0..12], &[0; 12]);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn write_bundle_handles_empty_non_finite_and_extreme_aspect() {
        let empty = Clip::from_tape(&Tape::new(60.0, 1024));
        let dir_empty = temp_bundle_dir("empty");
        let bundle = empty.write_bundle(&dir_empty, 0..5, "empty").unwrap();
        assert_eq!(bundle.frames(), 0..0);
        let trace = std::fs::read_to_string(dir_empty.join("trace.jsonl")).unwrap();
        let lines: Vec<&str> = trace.lines().collect();
        assert_eq!(lines.len(), 1);
        let header = rune_json::parse_owned(lines[0]).unwrap();
        assert_eq!(header["width"].as_f64(), Some(0.0));
        assert_eq!(header["height"].as_f64(), Some(0.0));
        assert_eq!(header["hz"].as_f64(), Some(60.0));
        assert!(!bundle.summary().contains("frames 0"));
        assert!(!bundle.summary().contains("NaN") && !bundle.summary().contains("inf"));
        let png = std::fs::read(dir_empty.join("contact.png")).unwrap();
        assert_eq!(&png[0..4], b"\x89PNG");
        std::fs::remove_dir_all(&dir_empty).ok();

        let mut tape = Tape::new(60.0, 1 << 16);
        let q = quantize([0.0, 0.0, 10.0, 10.0], 1.0);
        tape.begin(0.0, (400.0, 300.0));
        tape.sample_tagged(1, q, false, Some("box"), String::new);
        tape.end();
        tape.begin(0.1, (400.0, 300.0));
        tape.sample_tagged(1, q, false, Some("box"), String::new);
        tape.end();
        let mut clip = Clip::from_tape(&tape);
        clip.viewport = (f32::NAN, f32::INFINITY);

        let dir_nan = temp_bundle_dir("nan");
        let b_nan = clip.write_bundle(&dir_nan, 0..clip.len(), "nan").unwrap();
        let trace_nan = std::fs::read_to_string(dir_nan.join("trace.jsonl")).unwrap();
        let hdr_nan = rune_json::parse_owned(trace_nan.lines().next().unwrap()).unwrap();
        assert_eq!(hdr_nan["width"].as_f64(), Some(0.0));
        assert_eq!(hdr_nan["height"].as_f64(), Some(0.0));
        assert!(!b_nan.summary().contains("NaN") && !b_nan.summary().contains("inf"));
        std::fs::remove_dir_all(&dir_nan).ok();

        clip.viewport = (1.0, 1e30);
        let dir_tall = temp_bundle_dir("tall");
        clip.write_bundle(&dir_tall, 0..clip.len(), "tall").unwrap();
        let png_tall = std::fs::read(dir_tall.join("contact.png")).unwrap();
        assert_eq!(&png_tall[0..4], b"\x89PNG");
        let h_px = u32::from_be_bytes([png_tall[20], png_tall[21], png_tall[22], png_tall[23]]);
        assert_eq!(h_px, MAX_TILE_H + 16);
        std::fs::remove_dir_all(&dir_tall).ok();

        let mut wide_tape = Tape::new(1e307, 1 << 16);
        for t in [0.0, 1e306] {
            wide_tape.begin(t, (400.0, 300.0));
            wide_tape.sample_tagged(1, q, false, Some("box"), String::new);
            wide_tape.end();
        }
        let wide_clip = Clip::from_tape(&wide_tape);
        assert_eq!(wide_clip.len(), 2);
        let dir_ts = temp_bundle_dir("ts-overflow");
        wide_clip.write_bundle(&dir_ts, 0..wide_clip.len(), "wide-ts").unwrap();
        let trace_ts = std::fs::read_to_string(dir_ts.join("trace.jsonl")).unwrap();
        let ts_lines: Vec<&str> = trace_ts.lines().collect();
        assert_eq!(ts_lines.len(), 3);
        for line in &ts_lines {
            assert!(!line.contains("inf") && !line.contains("NaN"), "{line}");
            rune_json::parse_owned(line).unwrap();
        }
        let frame1 = rune_json::parse_owned(ts_lines[2]).unwrap();
        assert_eq!(frame1["t"].as_f64(), Some(0.0));
        std::fs::remove_dir_all(&dir_ts).ok();
    }
}
