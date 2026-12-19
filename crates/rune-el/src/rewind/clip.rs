//! A frozen copy of the recording, for scrubbing: any frame's elements, what changed in it, how
//! much moved, and where one element went over time.

#![forbid(unsafe_code)]

use std::fmt::Write as _;

use super::tape::{FIELDS, MASK_BITS, MAX_ID, Q, StableKey, Tape, TapeName};

/// Checkpoints every this many frames, so rebuilding a frame replays at most this many.
const STRIDE: usize = 64;

/// One element as a frame presented it: `[x, y, w, h]` in points and opacity.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct Shot {
    pub rect: [f32; 4],
    pub opacity: f32,
}

impl Shot {
    #[doc(hidden)] pub fn of(q: &Q) -> Shot {
        Shot { rect: [q[0], q[1], q[2], q[3]].map(|v| v as f32 / 100.0), opacity: q[4] as f32 / 1000.0 }
    }

    /// The largest change of an edge or side from `other`, in points.
    pub fn distance(&self, other: &Shot) -> f32 {
        let (a, b) = (self.rect, other.rect);
        let edges = |r: [f32; 4]| [r[0], r[1], r[0] + r[2], r[1] + r[3]];
        edges(a).iter().zip(edges(b)).map(|(x, y)| (x - y).abs()).fold(0.0, f32::max)
    }
}

/// An element whose rect or opacity changed in a frame.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Change {
    /// The element's id in this clip (stable for its whole run).
    pub id: u32,
    pub name: String,
    /// None: it appeared in this frame.
    pub before: Option<Shot>,
    /// None: it went away in this frame.
    pub after: Option<Shot>,
    /// It moved much further in this frame than in the frames either side: a likely glitch.
    pub jump: bool,
}

impl Change {
    /// Points it moved (its largest edge change); 0 when it appeared or went.
    pub fn distance(&self) -> f32 {
        match (self.before, self.after) {
            (Some(a), Some(b)) => a.distance(&b),
            _ => 0.0,
        }
    }

    /// A short label: `title ↓7.9 pt`, `card w +12 pt`, `toast 0.40→1.00`, `row appears`.
    pub fn label(&self) -> String {
        let (Some(a), Some(b)) = (self.before, self.after) else {
            let verb = if self.after.is_some() { " appears" } else { " goes" };
            let mut label = String::with_capacity(self.name.len() + verb.len());
            label.push_str(&self.name);
            label.push_str(verb);
            return label;
        };
        let mut label = String::with_capacity(self.name.len() + 36);
        label.push_str(&self.name);
        let mut has_geom = false;
        let mut push_delta = |prefix: &str, v: f32| {
            let abs = v.abs();
            if abs >= 0.05 {
                has_geom = true;
                label.push(' ');
                label.push_str(prefix);
                if abs >= 10.0 {
                    write!(label, "{abs:.0}").ok();
                } else {
                    write!(label, "{abs:.1}").ok();
                }
            }
        };
        let (dx, dy) = (b.rect[0] - a.rect[0], b.rect[1] - a.rect[1]);
        let (dw, dh) = (b.rect[2] - a.rect[2], b.rect[3] - a.rect[3]);
        push_delta(if dy > 0.0 { "↓" } else { "↑" }, dy);
        push_delta(if dx > 0.0 { "→" } else { "←" }, dx);
        push_delta(if dw > 0.0 { "w +" } else { "w −" }, dw);
        push_delta(if dh > 0.0 { "h +" } else { "h −" }, dh);
        if has_geom {
            label.push_str(" pt");
        }
        if (b.opacity - a.opacity).abs() >= 0.005 {
            write!(label, " {:.2}→{:.2}", a.opacity, b.opacity).ok();
        }
        label
    }
}

/// The last stretch of a window's frames, frozen by [`Rewind::freeze`](super::Rewind::freeze).
pub struct Clip {
    #[doc(hidden)] pub element_keys: Vec<StableKey>,
    pub names: Vec<TapeName>,
    #[doc(hidden)] pub static_names: Vec<bool>,
    pub evicted_frames: u64,
    #[doc(hidden)] pub omitted_dynamic_names: u64,
    pub viewport: (f32, f32),
    times: Vec<f64>,
    starts: Vec<usize>,
    words: Vec<u32>,
    checkpoints: Vec<Vec<(u32, Q)>>,
    activity: Vec<f32>,
    jumps: Vec<Vec<u32>>,
}

impl Clip {
    /// Decodes the live tape's segmented zigzag-LEB128 delta ring in a single pass into an
    /// indexed frozen [`Clip`] (reconstructing microsecond-precision `f64` timestamps, absolute
    /// `Q` frame words, checkpoints, activity, and jump detections).
    #[doc(hidden)] pub fn from_tape(tape: &Tape) -> Clip {
        let n = tape.frames.len();
        let times = tape.clock.reconstruct_times(&tape.frames);
        let mut starts = Vec::with_capacity(n + 1);
        let mut words = Vec::new();
        let mut checkpoints = Vec::with_capacity(n.div_ceil(STRIDE));
        let mut activity = Vec::with_capacity(n);
        // Per frame: each element that moved, how far, and where it was before and after.
        let mut moved: Vec<Vec<(u32, f32, Shot, Shot)>> = Vec::with_capacity(n);

        let mut state: Vec<Option<Q>> = tape.base.clone();
        state.resize(tape.names.len(), None);

        let mut cursor = tape.ring.cursor();

        for (k, mark) in tape.frames.iter().enumerate() {
            starts.push(words.len());

            if k % STRIDE == 0 {
                checkpoints.push(
                    state
                        .iter()
                        .enumerate()
                        .filter_map(|(i, q)| q.map(|q| (i as u32, q)))
                        .collect(),
                );
            }

            let mut frame = Vec::new();
            let mut most = 0.0f32;
            let mut faded = false;

            cursor.decode_frame(mark.byte_len as usize, |id, mask, deltas| {
                assert!(id <= MAX_ID, "clip element ID {id} exceeds 27-bit limit ({MAX_ID})");
                let i = id as usize;
                let mask_bits = mask & ((1 << MASK_BITS) - 1);
                words.push((id << MASK_BITS) | mask_bits);
                if mask_bits == 0 {
                    state[i] = None;
                    return;
                }
                let before = state[i];
                let mut q = before.unwrap_or([0; FIELDS]);
                for f in 0..FIELDS {
                    if mask_bits & (1 << f) != 0 {
                        q[f] = q[f].wrapping_add(deltas[f]);
                        words.push(q[f] as u32);
                    }
                }
                state[i] = Some(q);
                if let Some(b) = before {
                    let before_shot = Shot::of(&b);
                    let after_shot = Shot::of(&q);
                    let d = before_shot.distance(&after_shot);
                    if d > 0.0 {
                        frame.push((id, d, before_shot, after_shot));
                        most = most.max(d);
                    }
                    faded |= b[4] != q[4];
                }
            });

            // An opacity change alone still shows on the track, faintly.
            activity.push(if most == 0.0 && faded { 0.25 } else { most });
            moved.push(frame);
        }
        starts.push(words.len());
        words.shrink_to_fit();

        let find = |k: usize, id: u32| moved.get(k).and_then(|f| f.iter().find(|m| m.0 == id));
        let jumps = (0..n)
            .map(|k| {
                // Without a recorded following frame (`k + 1 < n`), the final frame's move cannot
                // be distinguished from the start or turnaround continuation of smooth motion, nor
                // checked for a one-frame blip back.
                if k + 1 >= n {
                    return Vec::new();
                }
                moved[k]
                    .iter()
                    .filter(|&&(id, d, was, _)| {
                        let next = find(k + 1, id);
                        // Comparing against either side also needs a recorded prior frame: at
                        // `k == 0` after eviction or a backwards clock fold, `base` stores the
                        // prior position without its preceding displacement.
                        let spike = k.checked_sub(1).is_some_and(|p| {
                            let near = find(p, id)
                                .map_or(0.0, |m| m.1)
                                .max(next.map_or(0.0, |m| m.1));
                            d > 2.5 * near
                        });
                        // A blip: out in this frame and straight back in the next.
                        let back = next.is_some_and(|m| m.3.distance(&was) < 0.5);
                        d >= 4.0 && (spike || back)
                    })
                    .map(|m| m.0)
                    .collect()
            })
            .collect();

        Clip {
            element_keys: tape.element_keys.clone(),
            names: tape.names.clone(),
            static_names: tape.static_names.clone(),
            evicted_frames: tape.evicted_frames,
            omitted_dynamic_names: tape.omitted_dynamic_names,
            viewport: tape.viewport,
            times,
            starts,
            words,
            checkpoints,
            activity,
            jumps,
        }
    }

    /// Frames in the clip.
    pub fn len(&self) -> usize { self.times.len() }

    pub fn is_empty(&self) -> bool { self.times.is_empty() }

    /// The window's size in points when the last frame was recorded.
    pub fn viewport(&self) -> (f32, f32) { self.viewport }

    /// Seconds from the last frame to frame `k` (0 for the last, negative before it).
    pub fn time(&self, k: usize) -> f64 {
        match (self.times.get(k), self.times.last()) {
            (Some(t), Some(last)) => t - last,
            _ => 0.0,
        }
    }

    /// Seconds the clip covers.
    pub fn duration(&self) -> f64 {
        let d = -self.time(0);
        if d.is_finite() && d > 0.0 { d } else { 0.0 }
    }

    /// The largest move of any element in frame `k`, in points (0.25 when only opacity changed).
    pub fn activity(&self, k: usize) -> f32 { self.activity.get(k).copied().unwrap_or(0.0) }

    /// Frame `k` has an element that jumped (see [`Change::jump`]).
    pub fn has_jump(&self, k: usize) -> bool { self.jumps.get(k).is_some_and(|j| !j.is_empty()) }

    /// An element's name: its trace name, key or path.
    pub fn name(&self, id: u32) -> &str { self.names.get(id as usize).map_or("", TapeName::as_str) }

    /// Collision-resistant stable identity associated with clip element `id`, for unifying
    /// `.runecap` semantic snapshots, historical semantic deltas, and timeline elements.
    #[doc(hidden)] pub fn stable_key(&self, id: u32) -> Option<StableKey> {
        self.element_keys.get(id as usize).copied()
    }

    /// Immutable 64-bit identifier associated with clip element `id`.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn node_id(&self, id: u32) -> Option<u64> {
        self.element_keys
            .get(id as usize)
            .map(|k| k.legacy_id())
    }

    /// Whether element `id`'s stored name came from a static `El::trace_name`.
    #[doc(hidden)] pub fn is_static_name(&self, id: u32) -> bool {
        self.static_names.get(id as usize).copied().unwrap_or(false)
    }

    /// Quantized state just before frame 0.
    #[doc(hidden)] pub fn initial_quantized(&self) -> &[(u32, Q)] {
        self.checkpoints.first().map_or(&[], Vec::as_slice)
    }

    /// Encoded delta words for frame `k`.
    #[doc(hidden)] pub fn frame_words(&self, k: usize) -> &[u32] {
        match (self.starts.get(k), self.starts.get(k + 1)) {
            (Some(&s), Some(&e)) => &self.words[s..e],
            _ => &[],
        }
    }

    /// Raw window-clock timestamps (seconds) for each retained frame.
    #[doc(hidden)] pub fn raw_times(&self) -> &[f64] {
        &self.times
    }

    /// Element ids flagged as single-frame jumps in frame `k`.
    #[doc(hidden)] pub fn frame_jumps(&self, k: usize) -> &[u32] {
        self.jumps.get(k).map_or(&[], Vec::as_slice)
    }

    /// Every element on screen after frame `k`.
    pub fn frame(&self, k: usize) -> Vec<(u32, Shot)> {
        self.state(k).iter().enumerate().filter_map(|(i, q)| q.map(|q| (i as u32, Shot::of(&q)))).collect()
    }

    /// Every element on screen just before frame `k`.
    #[doc(hidden)] pub fn before(&self, k: usize) -> Vec<(u32, Shot)> {
        let state = if k == 0 { self.checkpoint_state(0) } else { self.state(k - 1) };
        state.iter().enumerate().filter_map(|(i, q)| q.map(|q| (i as u32, Shot::of(&q)))).collect()
    }

    /// The elements whose rect or opacity changed in frame `k`, furthest moved first.
    pub fn changes(&self, k: usize) -> Vec<Change> {
        if k >= self.len() { return Vec::new(); }
        let before = if k == 0 { self.checkpoint_state(0) } else { self.state(k - 1) };
        let mut out = Vec::new();
        Tape::decode(&self.words[self.starts[k]..self.starts[k + 1]], |id, mask, values| {
            let b = before.get(id as usize).copied().flatten();
            let after = (mask != 0).then(|| {
                let mut q = b.unwrap_or([0; FIELDS]);
                for f in 0..FIELDS { if mask & (1 << f) != 0 { q[f] = values[f]; } }
                Shot::of(&q)
            });
            let jump = self.jumps[k].contains(&id);
            out.push(Change { id, name: self.name(id).to_owned(), before: b.map(|q| Shot::of(&q)), after, jump });
        });
        rune_core::sort::sort_by_u64_key_stable(&mut out, |c| {
            (u64::from(!c.jump) << 32) | u64::from(!rune_core::sort::f32_sort_key(c.distance()))
        });
        out
    }

    /// Where element `id` was in each frame of `range` it was on screen.
    pub fn path(&self, id: u32, range: std::ops::Range<usize>) -> Vec<(usize, Shot)> {
        let range = range.start.min(self.len())..range.end.min(self.len());
        let mut state = if range.start == 0 { self.checkpoint_state(0) } else { self.state(range.start - 1) };
        let mut out = Vec::new();
        for k in range {
            self.apply(k, &mut state);
            if let Some(q) = state.get(id as usize).copied().flatten() { out.push((k, Shot::of(&q))); }
        }
        out
    }

    /// The next frame from `k` in direction `step` (±1) where anything moved.
    pub fn next_active(&self, k: usize, step: isize) -> Option<usize> {
        if step == 0 {
            return None;
        }
        let advance = |i: usize| {
            if step > 0 {
                i.checked_add(step as usize)
            } else {
                i.checked_sub(step.unsigned_abs())
            }
        };
        let mut i = advance(k)?;
        while i < self.len() {
            if self.activity(i) > 0.0 {
                return Some(i);
            }
            i = advance(i)?;
        }
        None
    }

    fn checkpoint_state(&self, c: usize) -> Vec<Option<Q>> {
        let mut state = vec![None; self.names.len()];
        for &(id, q) in self.checkpoints.get(c).map_or(&[][..], Vec::as_slice) { state[id as usize] = Some(q); }
        state
    }

    fn apply(&self, k: usize, state: &mut [Option<Q>]) {
        Tape::decode(&self.words[self.starts[k]..self.starts[k + 1]], |id, mask, values| {
            let i = id as usize;
            if mask == 0 { state[i] = None; return; }
            let mut q = state[i].unwrap_or([0; FIELDS]);
            for f in 0..FIELDS { if mask & (1 << f) != 0 { q[f] = values[f]; } }
            state[i] = Some(q);
        });
    }

    /// Every element's state after frame `k`.
    #[doc(hidden)] pub fn state(&self, k: usize) -> Vec<Option<Q>> {
        let k = k.min(self.len().saturating_sub(1));
        let c = k / STRIDE;
        let mut state = self.checkpoint_state(c);
        if self.is_empty() { return state; }
        for f in c * STRIDE..=k { self.apply(f, &mut state); }
        state
    }

    /// Seconds between frames, the median.
    #[doc(hidden)] pub fn frame_interval(&self) -> f64 {
        let mut dts = Vec::with_capacity(self.times.len().saturating_sub(1));
        for w in self.times.windows(2) {
            let dt = w[1] - w[0];
            if dt > 0.0 {
                dts.push(dt);
            }
        }
        if dts.is_empty() { return 1.0 / 60.0; }
        let mid = dts.len() / 2;
        rune_core::sort::small_sort_unstable_by(&mut dts, |a, b| a.total_cmp(b).is_lt());
        dts[mid]
    }
}

#[cfg(test)]
#[path = "clip_tests.rs"]
mod tests;
