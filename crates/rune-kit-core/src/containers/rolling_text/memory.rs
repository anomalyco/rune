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

use super::tokens::{self, Kind, Magnitude};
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
    /// The role a replacement shares (`n0s` for a sign).
    pub identity: String,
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
    literals: Vec<Vec<(String, u64)>>,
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
            literals: Vec::new(),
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
        cols: Rc::from([]),
        steady_plan: Rc::clone(&prev_mem.steady_plan),
        literals: Vec::new(),
        numbers: Vec::new(),
        total: prev_mem.total,
        next: prev_mem.next,
        seen: true,
    };
    let plan = Rc::new(change(prev_mem, &mut next, text, font, o));
    // The last roll stays (a smear keeps playing through rebuilds); entrances are spent.
    let steady_cols: Rc<[Col]> = Rc::from(
        plan.cols
            .iter()
            .map(|c| Col { enters: false, dx: 0.0, delay: 0.0, replaces: false, ..c.clone() })
            .collect::<Vec<_>>(),
    );
    next.steady_plan = Rc::new(Plan { cols: Rc::clone(&steady_cols), kiss: false });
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

fn change(previous: &Memory, next: &mut Memory, text: &str, font: TextStyle, o: Opts) -> Plan {
    let split = tokens::split(text);
    let mut toks = split.tokens;
    // Literal graphemes keep the ids they had in the same segment; a new one that takes a
    // removed one's place crossfades in for it.
    let mut paired: FxHashMap<usize, u64> = FxHashMap::default();
    let mut literals = Vec::with_capacity(split.segments.len());
    let lit_total: usize = split.segments.iter().map(Vec::len).sum();
    let mut lit_index: Vec<usize> = Vec::with_capacity(lit_total);
    for (i, t) in toks.iter().enumerate() {
        if matches!(t.kind, Kind::Literal { .. }) {
            lit_index.push(i);
        }
    }
    let mut o_str: Vec<&str> = Vec::new();
    let mut n_str: Vec<&str> = Vec::new();
    let mut cursor = 0;
    for (s, seg) in split.segments.iter().enumerate() {
        let old: &[(String, u64)] = previous.literals.get(s).map_or(&[], Vec::as_slice);
        o_str.clear();
        o_str.extend(old.iter().map(|(g, _)| g.as_str()));
        n_str.clear();
        n_str.extend(seg.iter().map(|(_, g)| g.as_str()));
        let matched = diff(&o_str, &n_str, o.trailing);
        let pairs = pair_runs(old.len(), &matched, o.trailing);
        let mut ids = Vec::with_capacity(seg.len());
        for (j, (_, g)) in seg.iter().enumerate() {
            let id = match matched[j] {
                Some(i) => old[i].1,
                None => {
                    next.next += 1;
                    next.next
                }
            };
            ids.push((g.clone(), id));
            let t = &mut toks[lit_index[cursor + j]];
            t.key = format!("l{id}");
            if let Some(oi) = pairs[j] {
                paired.insert(lit_index[cursor + j], old[oi].1);
            }
        }
        cursor += seg.len();
        literals.push(ids);
    }
    next.literals = literals;
    next.numbers = split.numbers;

    // Where each column lands, near enough to slide from: the columns themselves take their
    // slice of the whole label shaped once (`El::advance_in`), kerning included.
    let mut xs = Vec::with_capacity(toks.len());
    let mut total = 0.0;
    for t in &toks {
        xs.push(total);
        total += advance(&t.text, font);
    }
    let anchor = |x: f32, total: f32| if o.trailing { x - total } else { x };
    next.total = total;

    let prev: HashMap<&str, &Col> = previous.cols.iter().map(|c| (c.token.as_str(), c)).collect();
    let by_identity: HashMap<&str, &Col> = previous.cols.iter().filter(|c| c.kind == Kind::Symbol).map(|c| (c.identity.as_str(), c)).collect();
    let fresh_label = !previous.seen;
    let trends: Vec<i32> = next.numbers.iter().enumerate().map(|(n, m)| previous.numbers.get(n).map_or(0, |p| p.trend(m)) * if o.flip { -1 } else { 1 }).collect();
    let sweep = matches!(o.cascade, Cascade::Start | Cascade::End);
    let moving: Vec<bool> = toks.iter().map(|t| match prev.get(t.key.as_str()) {
        None => true,
        Some(c) => sweep && t.kind.digit().is_some() && c.text != t.text,
    }).collect();
    let anchors: Vec<bool> = toks.iter().zip(&moving).map(|(t, m)| t.kind.digit().is_some() && !m).collect();
    let ranks = wheel::entry_ranks(&anchors, o.cascade);
    let span = toks.iter().enumerate().filter(|(i, _)| moving[*i]).map(|(i, _)| ranks[i].saturating_sub(1)).max().unwrap_or(0);
    let d = o.duration;
    let step = if o.reduced { 0.0 } else { o.stagger.unwrap_or(d * 0.045).min(d * 0.3 / span.max(1) as f32) };
    let keys: Vec<&str> = toks.iter().map(|t| t.key.as_str()).collect();
    let edge = anchor(0.0, previous.total);
    let starts = wheel::collapse(&keys, &|k| prev.get(k).map(|c| (c.x, c.w)), edge);

    let mut cols = Vec::with_capacity(toks.len());
    let mut kiss = false;
    for (i, t) in toks.iter().enumerate() {
        let x = anchor(xs[i], total);
        let w = xs.get(i + 1).copied().unwrap_or(total) - xs[i];
        let delay = ranks[i].saturating_sub(1) as f32 * step;
        let trend = match t.key.strip_prefix('n').and_then(|k| k.split(|c: char| !c.is_ascii_digit()).next()) {
            Some(n) => n.parse::<usize>().ok().and_then(|n| trends.get(n).copied()).unwrap_or(0),
            None => 0,
        };
        let col = match prev.get(t.key.as_str()) {
            Some(c) => {
                let wheel = match (t.kind.digit(), &c.wheel) {
                    (Some(digit), Some(w)) => Some(w.retarget(digit, trend, if sweep { delay } else { 0.0 }, o.reduced)),
                    _ => None,
                };
                Col { x, w, text: t.text.clone(), at: t.at, enters: false, dx: 0.0, delay: 0.0, replaces: false, wheel, ..(*c).clone() }
            }
            None => {
                next.next += 1;
                let mut key_buf = [0u8; 24];
                let replaced = paired
                    .get(&i)
                    .and_then(|&old_id| prev.get(fmt_lit_key(old_id, &mut key_buf)).copied())
                    .or_else(|| (t.kind == Kind::Symbol).then(|| by_identity.get(t.identity.as_str()).copied()).flatten());
                kiss |= replaced.is_some();
                let from = replaced.map(|c| c.x).or(starts[i]).unwrap_or(x);
                let wheel = t.kind.digit().map(Wheel::new);
                Col {
                    token: t.key.clone(),
                    identity: t.identity.clone(),
                    id: next.next,
                    text: t.text.clone(),
                    kind: t.kind,
                    at: t.at,
                    x,
                    w,
                    enters: !fresh_label,
                    dx: if o.reduced { 0.0 } else { from - x },
                    delay,
                    replaces: replaced.is_some(),
                    wheel,
                }
            }
        };
        cols.push(col);
    }
    let leaving_digit = previous.cols.iter().any(|c| c.wheel.is_some() && !cols.iter().any(|n| n.token == c.token));
    Plan { cols: Rc::from(cols), kiss: kiss && !leaving_digit }
}

fn fmt_lit_key(id: u64, buf: &mut [u8; 24]) -> &str {
    let mut i = buf.len();
    let mut n = id;
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    i -= 1;
    buf[i] = b'l';
    std::str::from_utf8(&buf[i..]).expect("ASCII literal key")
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
