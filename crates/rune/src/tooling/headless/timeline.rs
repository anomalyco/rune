//! Headless frame timeline resolution (`--start`, `--frames`, `--at`, `--tree-at`, marks).

use crate::tooling::{Args, Ev, Kind, Length, TreeTime};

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
            let names: Vec<_> = script.iter().filter_map(|e| match &e.kind { Kind::Mark(n) => Some(n.as_str()), _ => None }).collect();
            let known = if names.is_empty() { "none".into() } else { names.join(", ") };
            // Only a complete numeric suffix is an offset. Starting at the first valid sign
            // keeps a scientific exponent's sign inside the number (end-1e-3).
            for (i, _) in spec.char_indices().skip(1).filter(|&(_, c)| c == '+' || c == '-') {
                if let Ok(offset) = spec[i..].parse::<f64>() && offset.is_finite() {
                    let name = &spec[..i];
                    return mark(name).map(|t| (t + offset).max(0.0))
                        .ok_or_else(|| format!("no mark {name:?} in the script (marks: {known})"));
                }
            }
            if spec.contains(['+', '-']) {
                Err(format!("invalid mark time {spec:?}: expected an exact mark name or NAME+SECONDS/NAME-SECONDS (marks: {known})"))
            } else {
                Err(format!("no mark {spec:?} in the script (marks: {known})"))
            }
        };
        let fps = if args.fps > 0.0 { args.fps } else { 1.0 };
        let dt = 1.0 / fps;
        let start = args.start_mark.as_ref().map_or(Ok(args.start), resolve)?;
        let at = args.at_mark.as_ref().map(resolve).transpose()?.or(args.at);
        let start_frame = (start * fps).round() as usize;
        let script_end = script.last().map_or(0.0, |e| e.t);
        // Output without a length runs to the `end` mark, or one second after the script.
        let until = |t: f64| ((t * fps).round() as usize).saturating_sub(start_frame) + 1;
        let auto = || until(mark("end").unwrap_or(script_end + 1.0));
        let mut frames = args.frames.unwrap_or_else(|| match (args.duration, args.video.is_some() || args.out.is_some() || args.strip.is_some() || args.clip_out.is_some()) {
            (Some(Length::Seconds(d)), _) => (d * fps).round().max(1.0) as usize,
            (Some(Length::Auto), _) | (None, true) => auto(),
            (None, false) => 0,
        });
        let cap = args.max_duration.or(args.until_idle.map(|_| 30.0));
        if let Some(cap) = cap && args.frames.is_none()
            && (args.duration.is_none() || args.until_idle.is_some() && args.duration == Some(Length::Auto)) {
            frames = until(cap);
        }
        let snap_t = at.unwrap_or(if frames > 0 {
            (start_frame + frames - 1) as f64 * dt
        } else if script.is_empty() {
            0.0
        } else {
            script_end + 1.0
        });
        let snap_frame = (snap_t * fps).round() as usize;
        let tree_frames: Vec<(usize, usize)> = args.tree_at.iter().enumerate().map(|(i, spec)| {
            let t = match spec { TreeTime::Seconds(s) => *s, TreeTime::Mark(m) => resolve(m)? };
            Ok(((t * fps).round() as usize, i))
        }).collect::<Result<Vec<_>, String>>()?;
        let max_tree = tree_frames.iter().map(|&(f, _)| f).max().unwrap_or(0);
        let mut last_frame = snap_frame.max(start_frame + frames.max(1) - 1).max(max_tree);
        if let Some(cap) = cap {
            last_frame = last_frame.min((cap * fps).floor() as usize);
            frames = frames.min((last_frame + 1).saturating_sub(start_frame));
        }
        Ok(Timeline { fps, dt, start_frame, frames, snap_frame, tree_frames, last_frame })
    }
}
