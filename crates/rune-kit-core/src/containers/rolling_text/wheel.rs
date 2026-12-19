//! rolling-number's motion, for Rune: its critically damped spring, the wheel target in the
//! number's direction, the outward cascade of new glyphs, where new and leaving columns slide
//! from and to, and the entrance that holds a new digit below its slot while room opens.

use std::f32::consts::TAU;
use std::sync::LazyLock;

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::BuildHasherDefault;

use rune::{Beat, Easing, Spring};

/// rolling-number's spring over `duration` seconds: `x(t) = target + (d + (v + 10d)·t)·e^(−10t)`
/// with `t` in durations, critically damped at `ω = 10 / duration`.
pub(crate) fn spring(duration: f32) -> Spring {
    let d = if duration.is_finite() { duration.clamp(1e-3, 10.0) } else { super::RollingText::DURATION };
    Spring::new(d * TAU / 10.0, 0.0)
}

/// The duration a spring of this period stands for (the inverse of [`spring`]).
pub(crate) fn duration_of(spring: Spring) -> f32 {
    spring.duration * 10.0 / TAU
}

/// The nearest wheel position showing `index` from `position`, rolling only the way `trend`
/// points (up for `1`, down for `-1`, the short way for `0`).
pub(crate) fn roll_target(position: i64, index: i64, trend: i32) -> i64 {
    let pos = i128::from(position);
    let mut target = pos.div_euclid(10) * 10 + i128::from(index);
    if trend > 0 && target < pos {
        target += 10;
    } else if trend < 0 && target > pos {
        target -= 10;
    } else if trend == 0 {
        let d = pos - target;
        target += (d as f64 / 10.0).round() as i128 * 10;
    }
    target.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

/// Nominal speed of a continuously retargeted wheel, in faces per second.
pub(crate) fn cruise(spring: Spring) -> f32 {
    36.0_f32.max(1.8 * spring.omega())
}

const FACE_STRS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];

/// The face a wheel shows at `position`.
#[cfg(test)]
pub(crate) fn face(position: i64) -> char {
    char::from(b'0' + position.rem_euclid(10) as u8)
}

/// The static single-digit face string a wheel shows at `position`.
pub(crate) fn face_str(position: i64) -> &'static str {
    FACE_STRS[position.rem_euclid(10) as usize]
}

/// The order new glyphs cascade in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Cascade {
    /// From the digits already on screen outward, so a growing number grows from them; left to
    /// right when nothing stays. Digits rolling in place roll together. The default.
    #[default]
    Outward,
    /// Left to right across every changing glyph, rolling ones included, like a departure board.
    Start,
    /// Right to left across every changing glyph.
    End,
    /// Every new glyph at once.
    None,
}

/// rolling-number's `entryRanks`: 0 for tokens that stay, then 1, 2, ... in cascade order.
pub(crate) fn entry_ranks(retained: &[bool], cascade: Cascade) -> Vec<usize> {
    match cascade {
        Cascade::None => return retained.iter().map(|&kept| usize::from(!kept)).collect(),
        Cascade::Start => {
            let mut next = 0usize;
            return retained
                .iter()
                .map(|&kept| {
                    if kept {
                        0
                    } else {
                        next += 1;
                        next
                    }
                })
                .collect();
        }
        Cascade::End => {
            let mut ranks = vec![0; retained.len()];
            let mut next = 0usize;
            for (i, &kept) in retained.iter().enumerate().rev() {
                if !kept {
                    next += 1;
                    ranks[i] = next;
                }
            }
            return ranks;
        }
        Cascade::Outward => {}
    }
    let mut ranks: Vec<usize> = (0..retained.len()).map(|i| if retained[i] { 0 } else { i + 1 }).collect();
    if !retained.contains(&true) {
        return ranks;
    }
    let mut last: Option<usize> = None;
    for i in 0..retained.len() {
        if retained[i] {
            last = Some(i);
        } else {
            ranks[i] = last.map_or(usize::MAX, |l| i - l);
        }
    }
    let mut last: Option<usize> = None;
    for i in (0..retained.len()).rev() {
        if retained[i] {
            last = Some(i);
        } else if let Some(l) = last {
            ranks[i] = ranks[i].min(l - i);
        }
    }
    ranks
}

/// rolling-number's `collapsePositions`: each key missing from `positions` takes the x of the
/// next key that has one, or the end of the last one when none follows (`edge` when there are
/// none at all). New columns slide out from there, leaving ones into it.
pub(crate) fn collapse(keys: &[&str], positions: &dyn Fn(&str) -> Option<(f32, f32)>, edge: f32) -> Vec<Option<f32>> {
    let mut out = vec![None; keys.len()];
    let mut pending = Vec::new();
    let mut end = edge;
    for (i, k) in keys.iter().enumerate() {
        match positions(k) {
            Some((x, w)) => {
                for p in pending.drain(..) {
                    out[p] = Some(x);
                }
                end = x + w;
            }
            None => pending.push(i),
        }
    }
    for p in pending {
        out[p] = Some(end);
    }
    out
}

/// How long the entrance holds a new digit below its slot, in durations.
pub(crate) const HOLD: f32 = 0.14;

/// rolling-number's `entrance` as an easing for a presence offset that starts one line below:
/// 14 % of the duration holding while horizontal room opens, then a critically damped rise,
/// `h·(1 + 10p)·e^(−10p)`, sampled at the same 49 points.
pub(crate) static ENTRANCE: LazyLock<[[f32; 2]; 49]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let x = i as f32 / 48.0;
        if i == 48 {
            return [1.0, 1.0];
        }
        let p = ((x - HOLD) / (1.0 - HOLD)).clamp(0.0, 1.0);
        [x, 1.0 - (1.0 + 10.0 * p) * (-10.0 * p).exp()]
    })
});

/// The share of a 0.035-line vertical smear rolling-number blends in at each of 49 points of a
/// roll of `rows` faces from rest (`blurEnvelope`): none below 4 rows a second, all of it by
/// `full` rows a second (24 for a roll, 6 for an entrance).
pub(crate) fn blur_envelope(rows: f32, duration: f32, full: f32) -> [f32; 49] {
    let mut out = [0.0; 49];
    let position = |t: f32| rows * (1.0 - (1.0 + 10.0 * t) * (-10.0 * t).exp());
    let step = duration / 48.0;
    let onset = full / 6.0;
    for (i, o) in out.iter_mut().enumerate().take(48).skip(1) {
        let t = i as f32 / 48.0;
        let speed = ((position(t + 1.0 / 48.0) - position(t - 1.0 / 48.0)) / (2.0 * step)).abs();
        *o = ((speed - onset) / (full - onset)).clamp(0.0, 1.0);
    }
    out
}


#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub(crate) enum Roll {
    FromRest(u64),
    Cruise(u32),
}

/// Keyframes for a roll over `duration`: the sharp strip's opacity and the
/// smear's, or none when the roll never gets fast enough to smear. Built once per roll length
/// and duration (in 10 ms steps) and kept for the life of the thread, at most 256 of them.
pub(crate) fn blur_beats(roll: Roll, duration: f32) -> (Option<&'static [Beat]>, Option<&'static [Beat]>) {
    if !duration.is_finite() || duration <= 0.0 {
        return (None, None);
    }
    type Beats = (Option<&'static [Beat]>, Option<&'static [Beat]>);
    type BeatsCache = HashMap<(Roll, u32), Beats, BuildHasherDefault<rune_motion::Fx>>;
    rune_core::tls::thread_local! {
        // Pure font- and runtime-independent mathematical blur-beat table bounded at 256 entries.
        static CACHE: RefCell<BeatsCache> = RefCell::new(HashMap::default());
    }
    let roll = match roll {
        Roll::FromRest(0) => return (None, None),
        Roll::FromRest(rows) => Roll::FromRest(rows.min(12)),
        cruise => cruise,
    };
    let ms = (duration * 100.0).round() as u32;
    if ms == 0 {
        return (None, None);
    }
    CACHE.with_borrow_mut(|cache| {
        let at_cap = cache.len() >= 256;
        match cache.entry((roll, ms)) {
            std::collections::hash_map::Entry::Occupied(occ) => *occ.get(),
            std::collections::hash_map::Entry::Vacant(vac) => {
                if at_cap {
                    return (None, None);
                }
                let d = ms as f32 / 100.0;
                let env = match roll {
                    // The cubic enters at cruising speed and brakes as 1 − t².
                    // A retarget must not flash the sharp layer back on.
                    Roll::Cruise(speed) => std::array::from_fn(|i| {
                        let t = i as f32 / 48.0;
                        ((speed as f32 * (1.0 - t * t) - 4.0) / 20.0).clamp(0.0, 1.0)
                    }),
                    Roll::FromRest(rows) => blur_envelope(rows as f32, d, 24.0),
                };
                let beats = |f: &dyn Fn(f32) -> f32| -> &'static [Beat] {
                    Box::leak(Box::new(std::array::from_fn::<Beat, 49, _>(|i| {
                        Beat::new(f64::from(d) * i as f64 / 48.0).opacity(f(env[i])).easing(Easing::LINEAR)
                    })))
                    .as_slice()
                };
                let b = if env.iter().all(|a| *a == 0.0) { (None, None) } else { (Some(beats(&|a| 1.0 - a)), Some(beats(&|a| a))) };
                *vac.insert(b)
            }
        }
    })
}
