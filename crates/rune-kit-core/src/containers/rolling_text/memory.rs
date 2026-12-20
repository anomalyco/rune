//! What a label remembers between builds, and the plan for this build: which columns stay,
//! roll, enter or leave, where each new one slides out from and when it rises.
//!
//! Keys must survive between builds, so each label remembers its last columns by its
//! [`RollingText::new`](crate::RollingText::new) key (per thread, per runtime, per key, bounded). Every
//! build in one commit plans against the same previous label (`rune::memo::snapshot`), so a
//! discarded layout pass never consumes a change.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use rune::TextStyle;
use rune_core::FxHashMap;

use super::tokens::{self, Kind, Magnitude, RoleIdentity, RoleKey, Token};
use super::wheel::{self, Cascade};

/// Labels remembered per thread; the least recently built go first. A label that was evicted
/// and comes back starts over, without a roll.
pub(crate) const MAX_LABELS: usize = 512;
/// Bytes of remembered columns per thread.
pub(crate) const MAX_BYTES: usize = 256 * 1024;
/// LCS only runs while `old × new` middle graphemes fit this budget; longer middles just cross.
const LCS_BUDGET: usize = 48 * 48;
/// Maximum face index span (`hi - lo`) emitted for a single wheel reel so builds stay O(1).
const MAX_WHEEL_SPAN: i64 = 64;
/// Labels at or below this column count use stack buffers and linear scans instead of heap maps.
const SMALL_LABEL_COLS: usize = 32;

type LiteralSeg = Rc<[(String, u64)]>;

/// A wheel keeps one offset track for its entire lifetime. Rune owns
/// velocity. Read its last painted travel, never a list of inputs:
/// with a fast producer none of the last few targets need be visible.
#[derive(Clone, Debug)]
pub(crate) struct Wheel {
    pub base: i64,
    pub target: i64,
    /// Signed change of digit (at most nine), before discarding unseen laps.
    pub moved: i32,
    /// Distance to the previous target at retarget time, in faces.
    lag: f32,
    pub rolls: u64,
    pub delay: f32,
    /// Last painted position, in lines relative to base. Survives hidden builds.
    painted: f32,
    /// Last painted movement while in flight, shared by retargets in the same frame.
    advance: f32,
    /// Extrema requested since the last painted advance, including delayed departures.
    pending: (i64, i64),
    pub track: Option<Track>,
}

/// Subtract the two screen positions so scrolling or moving the label doesn't
/// turn the wheel. Both are measured inside the column's entrance transform.
#[derive(Clone, Debug)]
pub(crate) struct Track {
    pub slot: rune::Live<[f32; 4]>,
    pub reel: rune::Live<[f32; 4]>,
}

pub(super) fn position_of(top: f32, y: f32, h: f32, height: f32) -> Option<f32> {
    (top.is_finite() && y.is_finite() && h.is_finite() && height.is_finite() && h >= 0.5 && height >= 0.5)
        .then(|| (top - y) / h)
        .filter(|pos| pos.is_finite())
}

impl Track {
    pub(super) fn position(&self) -> Option<f32> {
        let [_, top, _, h] = self.slot.get();
        let [_, y, _, height] = self.reel.get();
        position_of(top, y, h, height)
    }
}

impl Wheel {
    pub(super) fn new(digit: u8) -> Self {
        let base = i64::from(digit);
        Self { base, target: base, moved: 0, lag: 0.0, rolls: 0, delay: 0.0, painted: 0.0, advance: 0.0, pending: (base, base), track: None }
    }

    #[cfg(test)]
    pub(super) fn with_test_state(mut self, painted: f32, pending: (i64, i64)) -> Self {
        self.painted = painted;
        self.pending = pending;
        self
    }

    #[cfg(test)]
    pub(super) fn painted(&self) -> f32 {
        self.painted
    }

    pub fn span(&self) -> (i64, i64) {
        if self.track.is_none() {
            return (self.target, self.target);
        }
        // Include both ends of a delayed departure, plus room to brake or overshoot.
        let painted = if self.painted.is_finite() {
            self.painted.clamp(i64::MIN as f32, i64::MAX as f32).round() as i64
        } else {
            self.target.saturating_sub(self.base)
        };
        let from = self.base.saturating_add(painted);
        let lo = from.min(self.pending.0).min(self.target).saturating_sub(2);
        let hi = from.max(self.pending.1).max(self.target).saturating_add(2);
        if hi.saturating_sub(lo) > MAX_WHEEL_SPAN {
            let half = MAX_WHEEL_SPAN / 2;
            (self.target.saturating_sub(half), self.target.saturating_add(half))
        } else {
            (lo, hi)
        }
    }

    pub(super) fn retarget(&self, digit: u8, trend: i32, delay: f32, reduced: bool) -> Self {
        if reduced {
            // A face's layout position is relative to the same base for its
            // lifetime. Changing the base would animate the face inside a
            // reel whose offset just snapped to rest.
            let painted = i64::from(digit).saturating_sub(self.base) as f32;
            return Self { base: self.base, painted, ..Self::new(digit) };
        }
        let mut next = self.clone();
        let prev_painted = if self.painted.is_finite() {
            self.painted
        } else {
            self.target.saturating_sub(self.base) as f32
        };
        if !next.advance.is_finite() {
            next.advance = 0.0;
        }
        let mut target = wheel::roll_target(self.target, i64::from(digit), trend);
        if target == self.target {
            next.painted = prev_painted;
            return next;
        }
        let min_painted = self.pending.0.min(self.target).saturating_sub(self.base) as f32 - 20.0;
        let max_painted = self.pending.1.max(self.target).saturating_sub(self.base) as f32 + 20.0;
        let raw_painted = self.track.as_ref().and_then(Track::position).unwrap_or(prev_painted);
        next.painted = raw_painted.clamp(min_painted, max_painted);
        let advance = next.painted - prev_painted;
        let advanced = advance.is_finite() && advance.abs() > 1e-4;
        if advanced { next.advance = advance; }
        next.lag = self.target.saturating_sub(self.base) as f32 - next.painted;
        if next.lag.abs() <= 0.01 { next.advance = 0.0; }
        next.moved = target.saturating_sub(self.target).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        let from = self.base.saturating_add(next.painted.round() as i64);
        let ahead = target.saturating_sub(from);
        // On reversal the old runway can put the requested face almost
        // a lap ahead. Brake toward its nearer copy instead of racing on.
        let remaining = target.saturating_sub(self.base) as f32 - next.painted;
        if next.advance * (next.moved as f32) < 0.0 && remaining * next.advance.signum() > 5.0 {
            target = target.saturating_sub(10 * ahead.signum());
        } else if ahead.saturating_abs() > 14 {
            // Keep enough runway to coast through repeated pulls.
            target = from.saturating_add(ahead.signum() * (5 + (ahead.saturating_abs() - 5) % 10));
        }
        // Multiple commits can arrive before the first paint, or while waiting
        // out a cascade delay. Retire old bounds only once the reel actually moves.
        let (lo, hi) = if advanced { (self.target, self.target) } else { self.pending };
        next.pending = (lo.min(target), hi.max(target));
        next.target = target;
        next.rolls += 1;
        // A delay lets the old curve keep accelerating after we solve the new
        // one from the painted pose. Stagger departures, never retargets.
        let delay = if delay.is_finite() { delay.max(0.0) } else { 0.0 };
        next.delay = if next.advance == 0.0 { delay } else { 0.0 };
        next.track.get_or_insert_with(|| Track {
            slot: rune::Live::new([0.0; 4]),
            reel: rune::Live::new([0.0; 4]),
        });
        next
    }

    pub fn travel(&self) -> f32 {
        self.target.saturating_sub(self.base) as f32 - self.painted
    }

    /// A cubic with zero end velocity brakes monotonically for v·duration ≤ 3·distance.
    /// At duration = 1.5·distance/cruise that allows an incoming speed of 2·cruise.
    /// A nine-face critical spring peaks at 9ω/e, so faster springs need a higher floor.
    pub fn curve(&self, spring: rune::Spring) -> rune::Curve {
        let delta = self.travel();
        let cruise = wheel::cruise(spring);
        // A single roll, a reversal or an almost-settled wheel keeps the
        // caller's exact spring. Only govern sustained, same-direction pulls.
        if spring.bounce == 0.0 && spring != rune::Spring::NONE
            && self.advance * delta > 0.0 && self.moved as f32 * delta > 0.0
            && self.lag * delta > 0.0 && self.lag.abs() >= 1.5 && delta.abs() * spring.omega() > 2.0 * cruise
        {
            rune::Curve::Hermite { duration: 1.5 * delta.abs() / cruise, end_velocity: 0.0 }
        } else {
            spring.into()
        }
    }
}

/// One column of the plan.
#[derive(Clone, Debug)]
pub(crate) struct Col {
    /// The token's key within the label (`n0d1`, `l7`).
    pub token: String,
    /// Compact role key matching `token` for zero-alloc lookup and replacement matching.
    pub role: RoleKey,
    /// The element key's suffix: new for each column that mounts, so a leaving column is never
    /// revived by one that comes back.
    pub id: u64,
    pub text: String,
    pub kind: Kind,
    pub at: usize,
    /// Its x and advance, from the label's leading edge (from its trailing edge for a trailing
    /// label, so negative).
    pub x: f32,
    pub w: f32,
    /// Mounts in this build with an entrance.
    pub enters: bool,
    /// The entrance's horizontal offset: where it slides out from, minus where it lands.
    pub dx: f32,
    /// Its place in the cascade.
    pub delay: f32,
    /// Crossfades in for a symbol in the same role.
    pub replaces: bool,
    pub wheel: Option<Wheel>,
}

/// What this build draws.
pub(crate) struct Plan {
    pub cols: Rc<[Col]>,
    /// Symbols are replaced and no digit leaves: what leaves crossfades with a small kiss.
    pub kiss: bool,
}

/// How the label rolls.
#[derive(Clone, Copy)]
pub(crate) struct Opts {
    pub duration: f32,
    pub stagger: Option<f32>,
    pub cascade: Cascade,
    pub trailing: bool,
    pub flip: bool,
    pub reduced: bool,
}

#[derive(Clone)]
struct Memory {
    text: String,
    font: Option<TextStyle>,
    cols: Rc<[Col]>,
    steady_plan: Rc<Plan>,
    literals: Rc<[LiteralSeg]>,
    numbers: Vec<Magnitude>,
    total: f32,
    next: u64,
    seen: bool,
}

impl Default for Memory {
    fn default() -> Self {
        let cols: Rc<[Col]> = Rc::from([]);
        let steady_plan = Rc::new(Plan { cols: Rc::clone(&cols), kiss: false });
        Self {
            text: String::new(),
            font: None,
            cols,
            steady_plan,
            literals: Rc::from([]),
            numbers: Vec::new(),
            total: 0.0,
            next: 0,
            seen: false,
        }
    }
}

impl Memory {
    fn bytes(&self, key: &str) -> usize {
        key.len() + self.text.len() + self.cols.iter().map(|c| {
            let sensors = if c.wheel.as_ref().is_some_and(|w| w.track.is_some()) {
                2 * (size_of::<rune::live::Source>() + 2 * size_of::<usize>())
            } else {
                0
            };
            c.token.len() + c.text.len() + size_of::<Col>() + sensors
        }).sum::<usize>()
    }
}

struct StoredLabel {
    mem: Rc<Memory>,
    used: u64,
    bytes: usize,
}

impl Default for StoredLabel {
    fn default() -> Self {
        Self { mem: Rc::new(Memory::default()), used: 0, bytes: 0 }
    }
}

#[derive(Default)]
struct Store {
    labels: HashMap<String, StoredLabel>,
    tick: u64,
    bytes: usize,
}

impl Store {
    /// Drops the least recently built labels until both bounds hold. A label
    /// that can't fit on its own renders once without displacing other labels.
    fn evict(&mut self, keep_key: &str) {
        if self.labels.len() <= MAX_LABELS && self.bytes <= MAX_BYTES {
            return;
        }
        if self.labels.get(keep_key).is_some_and(|m| m.bytes > MAX_BYTES)
            && let Some(oversized) = self.labels.remove(keep_key)
        {
            self.bytes -= oversized.bytes;
            return;
        }
        let mut order: Vec<(u64, String)> = self
            .labels
            .iter()
            .filter(|(k, _)| k.as_str() != keep_key)
            .map(|(k, m)| (m.used, k.clone()))
            .collect();
        rune_core::sort::small_sort_unstable_by(&mut order, |a, b| a < b);
        // Down to three quarters, so the sort isn't paid on every new label.
        let (labels, bytes) = (MAX_LABELS * 3 / 4, MAX_BYTES * 3 / 4);
        for (_, k) in order {
            if self.labels.len() <= labels && self.bytes <= bytes {
                break;
            }
            if let Some(m) = self.labels.remove(&k) {
                self.bytes -= m.bytes;
            }
        }
    }
}

fn memory_slot() -> Rc<RefCell<Store>> {
    rune::runtime_slot(Store::default, None)
}

#[cfg(test)]
pub(crate) fn stored() -> (usize, usize) {
    let slot = memory_slot();
    let m = slot.borrow();
    (m.labels.len(), m.bytes)
}

fn plan_for_entry(
    entry: &mut StoredLabel,
    key: &str,
    text: &str,
    font: TextStyle,
    o: Opts,
    tick: u64,
    bytes: &mut usize,
) -> Rc<Plan> {
    entry.used = tick;
    let previous = rune::memo::snapshot(key, &entry.mem);
    let prev_mem: &Memory = &previous;
    if prev_mem.seen && prev_mem.text == text && prev_mem.font == Some(font) {
        entry.mem = Rc::clone(&*previous);
        entry.bytes = entry.mem.bytes(key);
        *bytes += entry.bytes;
        return Rc::clone(&prev_mem.steady_plan);
    }
    let mut next = Memory {
        text: text.to_owned(),
        font: Some(font),
        cols: Rc::clone(&prev_mem.cols),
        steady_plan: Rc::clone(&prev_mem.steady_plan),
        literals: Rc::clone(&prev_mem.literals),
        numbers: Vec::new(),
        total: prev_mem.total,
        next: prev_mem.next,
        seen: true,
    };
    let plan = Rc::new(change(prev_mem, &mut next, text, font, o));
    // The last roll stays (a smear keeps playing through rebuilds); entrances are spent.
    let has_entrance = plan.cols.iter().any(|c| c.enters || c.dx.to_bits() != 0 || c.delay.to_bits() != 0 || c.replaces);
    let steady_cols: Rc<[Col]> = if has_entrance {
        Rc::from_iter(plan.cols.iter().map(|c| Col { enters: false, dx: 0.0, delay: 0.0, replaces: false, ..c.clone() }))
    } else {
        Rc::clone(&plan.cols)
    };
    next.steady_plan = if !has_entrance && !plan.kiss { Rc::clone(&plan) } else { Rc::new(Plan { cols: Rc::clone(&steady_cols), kiss: false }) };
    next.cols = steady_cols;
    entry.bytes = next.bytes(key);
    entry.mem = Rc::new(next);
    *bytes += entry.bytes;
    plan
}

/// Plans this build of label `key` showing `text` and remembers it.
pub(crate) fn plan(key: &str, text: &str, font: TextStyle, o: Opts) -> Rc<Plan> {
    let slot = memory_slot();
    let mut store = slot.borrow_mut();
    store.tick += 1;
    let tick = store.tick;
    let Store { labels, bytes, .. } = &mut *store;
    let plan = if let Some(entry) = labels.get_mut(key) {
        *bytes -= entry.bytes;
        plan_for_entry(entry, key, text, font, o, tick, bytes)
    } else {
        let entry = labels.entry(key.to_owned()).or_default();
        plan_for_entry(entry, key, text, font, o, tick, bytes)
    };
    store.evict(key);
    plan
}

enum SmallBuf<T, const N: usize> {
    Stack { buf: [T; N], len: usize },
    Heap(Vec<T>),
}

impl<T: Copy, const N: usize> SmallBuf<T, N> {
    fn from_exact(iter: impl ExactSizeIterator<Item = T>, default: T) -> Self {
        let len = iter.len();
        if len > N {
            return Self::Heap(iter.collect());
        }
        let mut buf = [default; N];
        for (slot, item) in buf.iter_mut().zip(iter) {
            *slot = item;
        }
        Self::Stack { buf, len }
    }

    #[inline]
    fn as_slice(&self) -> &[T] {
        match self { Self::Stack { buf, len } => &buf[..*len], Self::Heap(vec) => vec }
    }
}

#[inline]
fn next_literal_index(toks: &[Token<'_>], cursor: &mut usize) -> usize {
    while !matches!(toks[*cursor].kind, Kind::Literal { .. }) {
        *cursor += 1;
    }
    let idx = *cursor;
    *cursor += 1;
    idx
}

#[inline]
fn segments_equal(old: &[(String, u64)], seg: &[(usize, &str)]) -> bool {
    old.len() == seg.len() && old.iter().zip(seg).all(|((og, _), (_, ng))| og.as_str() == *ng)
}

fn reuse_literal_ids(old: &[(String, u64)], toks: &mut [Token<'_>], cursor: &mut usize) {
    for (_, id) in old {
        let idx = next_literal_index(toks, cursor);
        toks[idx].role = RoleKey::Literal(*id);
    }
}

fn change(previous: &Memory, next: &mut Memory, text: &str, font: TextStyle, o: Opts) -> Plan {
    let split = tokens::split_borrowed(text);
    let mut toks = split.tokens;
    // Literal graphemes keep the ids they had in the same segment; a new one that takes a
    // removed one's place crossfades in for it.
    let mut paired: FxHashMap<usize, u64> = FxHashMap::default();
    let all_literals_same = previous.literals.len() == split.segments.len()
        && previous.literals.iter().zip(&split.segments).all(|(old, seg)| segments_equal(old, seg));
    let mut tok_cursor = 0;
    if all_literals_same {
        for old in previous.literals.iter() {
            reuse_literal_ids(old, &mut toks, &mut tok_cursor);
        }
        next.literals = Rc::clone(&previous.literals);
    } else {
        let (mut o_str, mut n_str, mut next_id) = (Vec::new(), Vec::new(), next.next);
        let literals: Rc<[LiteralSeg]> = Rc::from_iter(split.segments.iter().enumerate().map(|(s, seg)| {
            if let Some(old_rc) = previous.literals.get(s)
                && segments_equal(old_rc, seg)
            {
                reuse_literal_ids(old_rc, &mut toks, &mut tok_cursor);
                return Rc::clone(old_rc);
            }
            let old: &[(String, u64)] = previous.literals.get(s).map_or(&[], Rc::as_ref);
            o_str.clear();
            o_str.extend(old.iter().map(|(g, _)| g.as_str()));
            n_str.clear();
            n_str.extend(seg.iter().map(|&(_, g)| g));
            let matched = diff(&o_str, &n_str, o.trailing);
            let pairs = pair_runs(old.len(), &matched, o.trailing);
            Rc::<[(String, u64)]>::from_iter(seg.iter().enumerate().map(|(j, &(_, g))| {
                let id = match matched[j] {
                    Some(i) => old[i].1,
                    None => { next_id += 1; next_id }
                };
                let idx = next_literal_index(&toks, &mut tok_cursor);
                toks[idx].role = RoleKey::Literal(id);
                if let Some(oi) = pairs[j] {
                    paired.insert(idx, old[oi].1);
                }
                (g.to_owned(), id)
            }))
        }));
        next.literals = literals;
        next.next = next_id;
    }
    next.numbers = split.numbers;

    // Where each column lands, near enough to slide from: the columns themselves take their
    // slice of the whole label shaped once (`El::advance_in`), kerning included.
    let mut total = 0.0;
    let xs_buf = SmallBuf::<f32, SMALL_LABEL_COLS>::from_exact(toks.iter().map(|t| { let x = total; total += advance(t.text, font); x }), 0.0);
    let xs = xs_buf.as_slice();
    let anchor = |x: f32, total: f32| if o.trailing { x - total } else { x };
    next.total = total;

    let small_prev = previous.cols.len() <= SMALL_LABEL_COLS;
    let prev_map: Option<FxHashMap<RoleKey, &Col>> = (!small_prev).then(|| previous.cols.iter().map(|c| (c.role, c)).collect());
    let prev_get = |role: RoleKey| match &prev_map {
        Some(m) => m.get(&role).copied(),
        None => previous.cols.iter().rfind(|c| c.role == role),
    };
    let mut has_entering = false;
    let matched_buf = SmallBuf::<Option<&Col>, SMALL_LABEL_COLS>::from_exact(
        toks.iter().map(|t| { let hit = prev_get(t.role); has_entering |= hit.is_none(); hit }),
        None,
    );
    let matched_prev = matched_buf.as_slice();
    let flip = if o.flip { -1 } else { 1 };
    let trends_buf = SmallBuf::<i32, 8>::from_exact(
        next.numbers.iter().enumerate().map(|(n, m)| previous.numbers.get(n).map_or(0, |p| p.trend(m)) * flip),
        0,
    );
    let trends = trends_buf.as_slice();
    let sweep = matches!(o.cascade, Cascade::Start | Cascade::End);
    let (ranks, step) = if sweep || has_entering {
        let is_moving = |i: usize, t: &Token<'_>| match matched_prev[i] {
            None => true,
            Some(c) => sweep && t.kind.digit().is_some() && c.text != t.text,
        };
        let anchors = SmallBuf::<bool, SMALL_LABEL_COLS>::from_exact(
            toks.iter().enumerate().map(|(i, t)| t.kind.digit().is_some() && !is_moving(i, t)),
            false,
        );
        let ranks = wheel::entry_ranks(anchors.as_slice(), o.cascade);
        let span = toks.iter().enumerate().filter(|&(i, t)| is_moving(i, t)).map(|(i, _)| ranks[i].saturating_sub(1)).max().unwrap_or(0);
        let d = o.duration;
        let step = if o.reduced { 0.0 } else { o.stagger.unwrap_or(d * 0.045).min(d * 0.3 / span.max(1) as f32) };
        (Some(ranks), step)
    } else {
        (None, 0.0)
    };
    let starts: Option<Vec<Option<f32>>> = has_entering.then(|| {
        let keys: Vec<&str> = matched_prev.iter().map(|hit| hit.map_or("", |c| c.token.as_str())).collect();
        let edge = anchor(0.0, previous.total);
        if small_prev {
            wheel::collapse(&keys, &|k: &str| if k.is_empty() { None } else { previous.cols.iter().rfind(|c| c.token == k).map(|c| (c.x, c.w)) }, edge)
        } else {
            let by_token: FxHashMap<&str, &Col> = previous.cols.iter().map(|c| (c.token.as_str(), c)).collect();
            wheel::collapse(&keys, &|k: &str| by_token.get(k).map(|c| (c.x, c.w)), edge)
        }
    });

    let fresh_label = !previous.seen;
    let mut by_identity: Option<FxHashMap<RoleIdentity, &Col>> = None;
    let mut kiss = false;
    let cols: Rc<[Col]> = Rc::from_iter(toks.iter().enumerate().map(|(i, t)| {
        let x = anchor(xs[i], total);
        let w = xs.get(i + 1).copied().unwrap_or(total) - xs[i];
        let delay = ranks.as_ref().map_or(0.0, |r| r[i].saturating_sub(1) as f32 * step);
        let trend = t.role.number_index().and_then(|n| trends.get(n).copied()).unwrap_or(0);
        match matched_prev[i] {
            Some(c) => {
                let wheel = match (t.kind.digit(), &c.wheel) {
                    (Some(digit), Some(w)) => Some(w.retarget(digit, trend, if sweep { delay } else { 0.0 }, o.reduced)),
                    _ => None,
                };
                Col {
                    token: c.token.clone(), role: c.role, id: c.id, text: t.text.to_owned(), kind: c.kind, at: t.at,
                    x, w, enters: false, dx: 0.0, delay: 0.0, replaces: false, wheel,
                }
            }
            None => {
                next.next += 1;
                let replaced = paired.get(&i).and_then(|&old_id| prev_get(RoleKey::Literal(old_id))).or_else(|| {
                    let id = t.role.symbol_identity()?;
                    if small_prev {
                        previous.cols.iter().rfind(|c| c.role.symbol_identity() == Some(id))
                    } else {
                        by_identity
                            .get_or_insert_with(|| previous.cols.iter().filter_map(|c| c.role.symbol_identity().map(|k| (k, c))).collect())
                            .get(&id)
                            .copied()
                    }
                });
                kiss |= replaced.is_some();
                let from = replaced.map(|c| c.x).or_else(|| starts.as_ref().and_then(|s| s[i])).unwrap_or(x);
                Col {
                    token: t.role.to_string_key(), role: t.role, id: next.next, text: t.text.to_owned(), kind: t.kind, at: t.at,
                    x, w, enters: !fresh_label, dx: if o.reduced { 0.0 } else { from - x }, delay, replaces: replaced.is_some(),
                    wheel: t.kind.digit().map(Wheel::new),
                }
            }
        }
    }));
    let kiss = kiss && !previous.cols.iter().any(|c| c.wheel.is_some() && !cols.iter().any(|n| n.role == c.role));
    Plan { cols, kiss }
}

#[derive(Default)]
struct Advances(VecDeque<(TextStyle, crate::MetricsKey, HashMap<String, f32>)>);

fn rest_advances(a: &mut Advances, _commit_gen: u64) {
    a.0.clear();
    a.0.shrink_to_fit();
}

/// A grapheme's advance in `font`, remembered per runtime for the fonts in use.
fn advance(g: &str, font: TextStyle) -> f32 {
    let pre_epoch = rune::text::font_epoch();
    let Some(mk) = crate::metrics_key() else {
        return rune::text::advance(g, font);
    };
    let slot = rune::runtime_slot(Advances::default, Some(rest_advances));
    if let Some(a) = slot
        .borrow()
        .0
        .iter()
        .find(|(f, m, _)| *f == font && *m == mk)
        .and_then(|(_, _, map)| map.get(g).copied())
    {
        return a;
    }
    let a = rune::text::advance(g, font);
    if crate::settled_metrics_key(pre_epoch) == Some(mk) {
        let mut guard = slot.borrow_mut();
        let fonts = &mut guard.0;
        let i = match fonts.iter().position(|(f, m, _)| *f == font && *m == mk) {
            Some(i) => i,
            None => {
                if fonts.len() >= 16 {
                    fonts.pop_front();
                }
                fonts.push_back((font, mk, HashMap::new()));
                fonts.len() - 1
            }
        };
        let map = &mut fonts[i].2;
        if map.len() < 4096 {
            map.insert(g.to_owned(), a);
        }
    }
    a
}

/// For each grapheme of `new`, the index of the `old` grapheme it continues, if any. Matches
/// keep order: the common prefix and suffix, then an LCS of the middle when it is short. Middle
/// matches survive in runs of two or more, or alone when they hold their place (the ":" of
/// "1:00" → "0:59"); a lone letter that would slide among changing neighbours changes too, so
/// "Copy password" → "Copied, clears in" doesn't leave a stray "r" gliding across the label. A
/// place is counted from the edge the label is anchored to: the start, or the end of a
/// `trailing` label, which also matches from the right. Counting a leading label's places from
/// the end would hold the "a" and "s" of "Copy password" against "Copied, clears in " (both seven
/// and six graphemes from the end) and glide them across the label.
pub(crate) fn diff(old: &[&str], new: &[&str], trailing: bool) -> Vec<Option<usize>> {
    let mut out = vec![None; new.len()];
    let n = old.len().min(new.len());
    let mut suf = 0;
    let suffix = |out: &mut Vec<Option<usize>>, pre: usize, suf: &mut usize| {
        while *suf < n - pre && old[old.len() - 1 - *suf] == new[new.len() - 1 - *suf] {
            out[new.len() - 1 - *suf] = Some(old.len() - 1 - *suf);
            *suf += 1;
        }
    };
    if trailing {
        suffix(&mut out, 0, &mut suf);
    }
    let mut pre = 0;
    while pre < n - suf && old[pre] == new[pre] {
        out[pre] = Some(pre);
        pre += 1;
    }
    if !trailing {
        suffix(&mut out, pre, &mut suf);
    }
    let (a, b) = (&old[pre..old.len() - suf], &new[pre..new.len() - suf]);
    if a.is_empty() || b.is_empty() || a.len() * b.len() > LCS_BUDGET {
        return out;
    }
    let shift = |i: usize, j: usize| if trailing { (a.len() - i).abs_diff(b.len() - j) } else { i.abs_diff(j) };
    // A weighted LCS (suffix table): each match scores more the less it slides, so among
    // equally long subsequences the one that stays in place wins.
    let weight = |i: usize, j: usize| 8 - shift(i, j).min(7) as u32;
    let w = b.len() + 1;
    let mut t = vec![0u32; (a.len() + 1) * w];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            let skip = t[(i + 1) * w + j].max(t[i * w + j + 1]);
            t[i * w + j] = if a[i] == b[j] { skip.max(t[(i + 1) * w + j + 1] + weight(i, j)) } else { skip };
        }
    }
    let mut pairs = Vec::with_capacity(a.len().min(b.len()));
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i] == b[j] && t[i * w + j] == t[(i + 1) * w + j + 1] + weight(i, j) {
            pairs.push((i, j));
            i += 1;
            j += 1;
        } else if t[(i + 1) * w + j] >= t[i * w + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    for (k, &(i, j)) in pairs.iter().enumerate() {
        let run = (k > 0 && pairs[k - 1] == (i - 1, j - 1)) || pairs.get(k + 1) == Some(&(i + 1, j + 1));
        if run || shift(i, j) == 0 {
            out[pre + j] = Some(pre + i);
        }
    }
    out
}

/// For each unmatched new grapheme, the removed old one it takes the place of, pairing within
/// each changed run between matches (from the start, or from the end for a trailing label).
pub(crate) fn pair_runs(old_len: usize, matched: &[Option<usize>], trailing: bool) -> Vec<Option<usize>> {
    let mut out = vec![None; matched.len()];
    let mut gap = |o: std::ops::Range<usize>, n: std::ops::Range<usize>| {
        let k = o.len().min(n.len());
        for p in 0..k {
            let (oi, ni) = if trailing { (o.end - k + p, n.end - k + p) } else { (o.start + p, n.start + p) };
            out[ni] = Some(oi);
        }
    };
    let (mut po, mut pn) = (0, 0);
    for (ni, m) in matched.iter().enumerate() {
        if let Some(oi) = *m {
            gap(po..oi, pn..ni);
            po = oi + 1;
            pn = ni + 1;
        }
    }
    gap(po..old_len, pn..matched.len());
    out
}
