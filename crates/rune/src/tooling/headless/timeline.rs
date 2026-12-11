//! Headless frame timeline resolution (`--start`, `--frames`, `--at`, `--tree-at`, marks).

use std::fmt;

use crate::tooling::{Args, Ev, Kind, Length, TreeTime};

struct MarkList<'a>(&'a [Ev]);

impl fmt::Display for MarkList<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut any = false;
        for ev in self.0 {
            if let Kind::Mark(name) = &ev.kind {
                if any {
                    f.write_str(", ")?;
                }
                any = true;
                f.write_str(name)?;
            }
        }
        if !any {
            f.write_str("none")?;
        }
        Ok(())
    }
}

/// `no mark` rejection, formatted out of line: only a failed lookup pays for it.
#[cold]
#[inline(never)]
fn no_mark_err(name: &str, script: &[Ev]) -> String {
    format!("no mark {name:?} in the script (marks: {})", MarkList(script))
}

#[cold]
#[inline(never)]
fn bad_mark_err(spec: &str, script: &[Ev]) -> String {
    format!(
        "invalid mark time {spec:?}: expected an exact mark name or NAME+SECONDS/NAME-SECONDS (marks: {})",
        MarkList(script)
    )
}

/// Which frames a headless run renders and dumps.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Timeline {
    pub fps: f64,
    pub dt: f64,
    pub start_frame: usize,
    /// Frames dumped from `start_frame` (0 when nothing is dumped).
    pub frames: usize,
    pub snap_frame: usize,
    /// `(frame, index)` pairs from `--tree-at`, in argument order.
    pub tree_frames: Vec<(usize, usize)>,
    pub last_frame: usize,
}

impl Timeline {
    pub(crate) fn of(args: &Args, script: &[Ev]) -> Result<Timeline, String> {
        let mark = |name: &str| script.iter().find_map(|e| matches!(&e.kind, Kind::Mark(n) if n == name).then_some(e.t));
        let resolve = |spec: &String| {
            // Exact names win over offsets, including names such as "step-1" or "end+0.5".
            if let Some(t) = mark(spec) { return Ok(t); }
            // Only a complete numeric suffix is an offset. Starting at the first valid sign
            // keeps a scientific exponent's sign inside the number (end-1e-3).
            for (i, _) in spec.char_indices().skip(1).filter(|&(_, c)| c == '+' || c == '-') {
                if let Ok(offset) = spec[i..].parse::<f64>() && offset.is_finite() {
                    let name = &spec[..i];
                    return mark(name).map(|t| (t + offset).max(0.0))
                        .ok_or_else(|| no_mark_err(name, script));
                }
            }
            if spec.contains(['+', '-']) {
                Err(bad_mark_err(spec, script))
            } else {
                Err(no_mark_err(spec, script))
            }
        };
        let fps = if args.fps > 0.0 { args.fps } else { 1.0 };
        let dt = 1.0 / fps;
        let start = args.start_mark.as_ref().map_or(Ok(args.start), resolve)?;
        let at = args.at_mark.as_ref().map(resolve).transpose()?.or(args.at);
        let start_frame = (start * fps).round() as usize;
        let tree_times = args.tree_at.iter().map(|spec| match spec {
            TreeTime::Seconds(s) => Ok(*s),
            TreeTime::Mark(m) => resolve(m),
        }).collect::<Result<Vec<_>, String>>()?;
        let tree_frames: Vec<_> = tree_times.iter().enumerate()
            .map(|(i, t)| ((t * fps).round() as usize, i)).collect();
        let max_tree = tree_frames.iter().map(|&(f, _)| f).max().unwrap_or(0);
        let required = start_frame.max(at.map_or(0, |t| (t * fps).round() as usize)).max(max_tree);
        let cap_frame = if let Some(cap) = args.max_duration {
            let frame = (cap * fps).floor() as usize;
            if start > cap { return Err("--max-duration is earlier than --start".into()); }
            if at.is_some_and(|t| t > cap) { return Err("--max-duration is earlier than --at".into()); }
            if tree_times.iter().any(|t| *t > cap) { return Err("--max-duration is earlier than --tree-at".into()); }
            if required > frame { return Err("--max-duration excludes a requested capture frame at this --fps".into()); }
            Some(frame)
        } else {
            args.until_idle.map(|_| ((30.0 * fps).floor() as usize).max(required))
        };
        let script_end = script.last().map_or(0.0, |e| e.t);
        // Output without a length runs to the `end` mark, or one second after the script.
        let until = |t: f64| ((t * fps).round() as usize).saturating_sub(start_frame) + 1;
        let auto = || until(mark("end").unwrap_or(script_end + 1.0));
        let mut frames = args.frames.unwrap_or_else(|| match (args.duration, args.video.is_some() || args.out.is_some() || args.strip.is_some() || args.clip_out.is_some()) {
            (Some(Length::Seconds(d)), _) => (d * fps).round().max(1.0) as usize,
            (Some(Length::Auto), _) | (None, true) => auto(),
            (None, false) => 0,
        });
        if let Some(cap) = cap_frame && args.frames.is_none()
            && (args.duration.is_none() || args.until_idle.is_some() && args.duration == Some(Length::Auto)) {
            frames = cap.saturating_sub(start_frame) + 1;
        }
        let snap_t = at.unwrap_or(if frames > 0 {
            (start_frame + frames - 1) as f64 * dt
        } else if script.is_empty() {
            0.0
        } else {
            script_end + 1.0
        });
        let mut snap_frame = (snap_t * fps).round() as usize;
        let mut last_frame = snap_frame.max(start_frame + frames.max(1) - 1).max(max_tree);
        if let Some(cap) = cap_frame {
            last_frame = last_frame.min(cap);
            frames = frames.min((last_frame + 1).saturating_sub(start_frame));
        }
        if at.is_none() { snap_frame = snap_frame.min(last_frame); }
        if args.video.is_some() && frames == 0 {
            return Err("--video needs at least one frame in the capture range".into());
        }
        Ok(Timeline { fps, dt, start_frame, frames, snap_frame, tree_frames, last_frame })
    }
}
