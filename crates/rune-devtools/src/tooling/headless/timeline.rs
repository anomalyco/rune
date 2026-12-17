//! Headless frame timeline resolution (`--start`, `--frames`, `--at`, `--tree-at`, marks).

use std::fmt;

use crate::tooling::{Args, Ev, Kind, Length, TreeTime};

#[doc(hidden)] pub struct MarkList<'a>(&'a [Ev]);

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
#[doc(hidden)] pub struct Timeline {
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

/// Upper bound on frame indices produced by [`Timeline::of`] so extreme timestamps or `--fps`
/// values fail cleanly instead of saturating float casts or overflowing frame arithmetic.
const MAX_TIMELINE_FRAMES: usize = 100_000_000;

#[cold]
#[inline(never)]
fn bad_timestamp_err(label: &str, t: f64) -> String {
    format!("{label} must be finite and non-negative, got {t}")
}

#[cold]
#[inline(never)]
fn timeline_overflow_err(label: &str) -> String {
    format!("{label} exceeds the maximum timeline length of {MAX_TIMELINE_FRAMES} frames")
}

fn time_to_frame(t: f64, fps: f64, label: &str) -> Result<usize, String> {
    if !t.is_finite() || t < 0.0 {
        return Err(bad_timestamp_err(label, t));
    }
    let scaled = (t * fps).round();
    if !scaled.is_finite() || scaled < 0.0 || scaled > MAX_TIMELINE_FRAMES as f64 {
        return Err(timeline_overflow_err(label));
    }
    Ok(scaled as usize)
}

fn time_to_frame_floor(t: f64, fps: f64, label: &str) -> Result<usize, String> {
    if !t.is_finite() || t < 0.0 {
        return Err(bad_timestamp_err(label, t));
    }
    let scaled = (t * fps).floor();
    if !scaled.is_finite() || scaled < 0.0 || scaled > MAX_TIMELINE_FRAMES as f64 {
        return Err(timeline_overflow_err(label));
    }
    Ok(scaled as usize)
}

impl Timeline {
    #[doc(hidden)] pub fn of(args: &Args, script: &[Ev]) -> Result<Timeline, String> {
        args.validate()?;
        let mark = |name: &str| script.iter().find_map(|e| matches!(&e.kind, Kind::Mark(n) if n == name).then_some(e.t));
        let resolve = |spec: &String| -> Result<f64, String> {
            // Exact names win over offsets, including names such as "step-1" or "end+0.5".
            if let Some(t) = mark(spec) {
                return if t.is_finite() && t >= 0.0 { Ok(t) } else { Err(bad_timestamp_err("mark time", t)) };
            }
            // Only a complete numeric suffix is an offset. Starting at the first valid sign
            // keeps a scientific exponent's sign inside the number (end-1e-3).
            for (i, _) in spec.char_indices().skip(1).filter(|&(_, c)| c == '+' || c == '-') {
                if let Ok(offset) = spec[i..].parse::<f64>() && offset.is_finite() {
                    let name = &spec[..i];
                    return mark(name)
                        .ok_or_else(|| no_mark_err(name, script))
                        .and_then(|t| {
                            if !t.is_finite() {
                                return Err(bad_timestamp_err("mark time", t));
                            }
                            let sum = t + offset;
                            if !sum.is_finite() {
                                return Err(bad_timestamp_err("mark time", sum));
                            }
                            Ok(sum.max(0.0))
                        });
                }
            }
            if spec.contains(['+', '-']) {
                Err(bad_mark_err(spec, script))
            } else {
                Err(no_mark_err(spec, script))
            }
        };
        let fps = args.fps;
        if !fps.is_finite() || !(1e-4..=100_000.0).contains(&fps) {
            return Err("--fps must be finite and in 1e-4..=100000".into());
        }
        let dt = 1.0 / fps;
        if !dt.is_finite() || dt <= 0.0 {
            return Err("--fps is too small to compute a finite frame step".into());
        }
        let start = args.start_mark.as_ref().map_or(Ok(args.start), resolve)?;
        let at = args.at_mark.as_ref().map(resolve).transpose()?.or(args.at);
        let start_frame = time_to_frame(start, fps, "--start")?;
        let at_frame = at.map(|t| time_to_frame(t, fps, "--at")).transpose()?;
        let tree_times = args.tree_at.iter().map(|spec| match spec {
            TreeTime::Seconds(s) => Ok(*s),
            TreeTime::Mark(m) => resolve(m),
        }).collect::<Result<Vec<_>, String>>()?;
        let tree_frames: Vec<_> = tree_times.iter().enumerate()
            .map(|(i, &t)| Ok((time_to_frame(t, fps, "--tree-at")?, i)))
            .collect::<Result<Vec<_>, String>>()?;
        let max_tree = tree_frames.iter().map(|&(f, _)| f).max().unwrap_or(0);
        let required = start_frame.max(at_frame.unwrap_or(0)).max(max_tree);
        let cap_frame = if let Some(cap) = args.max_duration {
            if start > cap { return Err("--max-duration is earlier than --start".into()); }
            if at.is_some_and(|t| t > cap) { return Err("--max-duration is earlier than --at".into()); }
            if tree_times.iter().any(|t| *t > cap) { return Err("--max-duration is earlier than --tree-at".into()); }
            let frame = time_to_frame_floor(cap, fps, "--max-duration")?;
            if required > frame { return Err("--max-duration excludes a requested capture frame at this --fps".into()); }
            Some(frame)
        } else if args.until_idle.is_some() {
            Some(time_to_frame_floor(30.0, fps, "--until-idle")?.max(required))
        } else {
            None
        };
        let script_end = script.last().map_or(0.0, |e| e.t);
        let script_tail = || -> Result<f64, String> {
            if !script_end.is_finite() || script_end < 0.0 {
                return Err(bad_timestamp_err("script end", script_end));
            }
            Ok(script_end + 1.0)
        };
        // Output without a length runs to the `end` mark, or one second after the script.
        let until = |t: f64, label: &str| -> Result<usize, String> {
            time_to_frame(t, fps, label)?
                .saturating_sub(start_frame)
                .checked_add(1)
                .ok_or_else(|| timeline_overflow_err(label))
        };
        let mut frames = match args.frames {
            Some(n) => {
                if n > MAX_TIMELINE_FRAMES {
                    return Err(timeline_overflow_err("--frames"));
                }
                n
            }
            None => match (
                args.duration,
                args.video.is_some() || args.out.is_some() || args.strip.is_some() || args.clip_out.is_some(),
            ) {
                (Some(Length::Seconds(d)), _) => time_to_frame(d, fps, "--duration")?.max(1),
                (Some(Length::Auto), _) | (None, true) => {
                    let (end_t, label) = match mark("end") {
                        Some(t) => (t, "mark \"end\""),
                        None => (script_tail()?, "script end"),
                    };
                    until(end_t, label)?
                }
                (None, false) => 0,
            },
        };
        if let Some(cap) = cap_frame && args.frames.is_none()
            && (args.duration.is_none() || args.until_idle.is_some() && args.duration == Some(Length::Auto))
        {
            frames = cap
                .saturating_sub(start_frame)
                .checked_add(1)
                .ok_or_else(|| timeline_overflow_err("--max-duration"))?;
        }
        let mut snap_frame = match at_frame {
            Some(f) => f,
            None if frames > 0 => frames
                .checked_sub(1)
                .and_then(|n| start_frame.checked_add(n))
                .ok_or_else(|| timeline_overflow_err("--frames"))?,
            None if script.is_empty() => 0,
            None => time_to_frame(script_tail()?, fps, "script end")?,
        };
        let range_end = frames
            .max(1)
            .checked_sub(1)
            .and_then(|n| start_frame.checked_add(n))
            .ok_or_else(|| timeline_overflow_err("--frames"))?;
        if range_end > MAX_TIMELINE_FRAMES {
            return Err(timeline_overflow_err("--frames"));
        }
        let mut last_frame = snap_frame.max(range_end).max(max_tree);
        if let Some(cap) = cap_frame {
            last_frame = last_frame.min(cap);
            let max_frames = last_frame
                .checked_add(1)
                .ok_or_else(|| timeline_overflow_err("--max-duration"))?
                .saturating_sub(start_frame);
            frames = frames.min(max_frames);
        }
        if at.is_none() { snap_frame = snap_frame.min(last_frame); }
        if args.video.is_some() && frames == 0 {
            return Err("--video needs at least one frame in the capture range".into());
        }
        if !((last_frame as f64) * dt).is_finite() {
            return Err(timeline_overflow_err("timeline"));
        }
        Ok(Timeline { fps, dt, start_frame, frames, snap_frame, tree_frames, last_frame })
    }
}
