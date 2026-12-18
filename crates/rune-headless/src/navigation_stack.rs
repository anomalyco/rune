//! Headless cross-platform navigation stack state machine and geometry helpers.
//!
//! Models a non-empty stack of page identifiers (`Id`) together with an explicit gesture and
//! transition phase ([`NavigationPhase`]), stepped deterministically via
//! [`NavigationStackState::step`] with zero wall-clock calls (`Tx::clock` seconds are supplied
//! by the caller) and zero visual chrome or design tokens.

use rune::machine::{Attempt, Effects, Seq};
use rune::{Key, KeyEvent};

#[cfg(test)]
#[path = "navigation_stack_tests.rs"]
mod tests;

/// Default leading-edge interactive back-swipe band width in logical points (added to window
/// safe-area insets by `El::on_edge_drag`).
pub const DEFAULT_EDGE_WIDTH: f32 = 24.0;
/// Default normalized swipe progress (`0.0..=1.0`) required to commit a pop on a slow release.
pub const DEFAULT_COMMIT_PROGRESS: f32 = 0.35;
/// Default horizontal release velocity (points/second, positive toward dismissal) that commits a
/// fast-flick pop before reaching [`DEFAULT_COMMIT_PROGRESS`].
pub const DEFAULT_COMMIT_VELOCITY: f32 = 300.0;
/// Default minimum normalized swipe progress before a fast flick can commit.
pub const DEFAULT_MIN_FLICK_PROGRESS: f32 = 0.05;
/// Default parallax offset fraction (`0.0..=1.0`) for the page revealed underneath the top page.
pub const DEFAULT_UNDERLAY_PARALLAX: f32 = 0.30;
/// Default peak darkening scrim opacity painted over the underlying page at `progress == 0.0`.
pub const DEFAULT_MAX_SCRIM_OPACITY: f32 = 0.14;
/// Default logical transition settle duration in seconds when Reduce Motion is off.
pub const DEFAULT_TRANSITION_SECS: f64 = 0.35;

const MIN_VELOCITY_DT: f64 = 1e-4;
const STALE_VELOCITY_DT: f64 = 0.12;
const VELOCITY_EMA_ALPHA: f32 = 0.65;
const MIN_SETTLE_FRACTION: f64 = 0.15;

fn finite_nonneg_f32(v: f32, fallback: f32) -> f32 { if v.is_finite() { v.max(0.0) } else { fallback } }
fn finite_unit_f32(v: f32, fallback: f32) -> f32 { if v.is_finite() { v.clamp(0.0, 1.0) } else { fallback } }
fn finite_width(w: f32) -> f32 { if w.is_finite() && w > 0.0 { w } else { 1.0 } }
fn finite_time(now: f64) -> f64 { if now.is_finite() { now } else { 0.0 } }
fn finite_duration(s: f64) -> f64 { if s.is_finite() { s.max(0.0) } else { DEFAULT_TRANSITION_SECS } }

/// Commit thresholds and parallax parameters for interactive edge-swipe back navigation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NavigationSwipeConfig {
    /// Width of the active swipe band in logical points (in addition to safe-area insets).
    pub edge_width: f32,
    /// Minimum normalized progress (`0.0..=1.0`) that commits a pop on a slow release.
    pub commit_progress: f32,
    /// Minimum release velocity (points/second, positive toward dismissal) that commits a fast
    /// flick; symmetric negative velocity (`<= -commit_velocity`) cancels a flick back.
    pub commit_velocity: f32,
    /// Minimum normalized progress (`0.0..=1.0`) required before a fast flick commits.
    pub min_flick_progress: f32,
    /// Parallax fraction (`0.0..=1.0`) applied to the page revealed beneath the active page.
    pub underlay_parallax: f32,
    /// Peak scrim opacity (`0.0..=1.0`) painted over the underlying page when `progress == 0.0`.
    pub max_scrim_opacity: f32,
}

impl Default for NavigationSwipeConfig {
    fn default() -> Self {
        Self {
            edge_width: DEFAULT_EDGE_WIDTH,
            commit_progress: DEFAULT_COMMIT_PROGRESS,
            commit_velocity: DEFAULT_COMMIT_VELOCITY,
            min_flick_progress: DEFAULT_MIN_FLICK_PROGRESS,
            underlay_parallax: DEFAULT_UNDERLAY_PARALLAX,
            max_scrim_opacity: DEFAULT_MAX_SCRIM_OPACITY,
        }
    }
}

impl NavigationSwipeConfig {
    /// Sets [`Self::edge_width`] in points (negative or non-finite values clamp to `0.0`).
    pub fn edge_width(mut self, points: f32) -> Self { self.edge_width = finite_nonneg_f32(points, 0.0); self }
    /// Sets [`Self::commit_progress`] clamped to `0.0..=1.0`.
    pub fn commit_progress(mut self, progress: f32) -> Self { self.commit_progress = finite_unit_f32(progress, DEFAULT_COMMIT_PROGRESS); self }
    /// Sets [`Self::commit_velocity`] in points per second (`>= 0.0`).
    pub fn commit_velocity(mut self, velocity: f32) -> Self { self.commit_velocity = finite_nonneg_f32(velocity, DEFAULT_COMMIT_VELOCITY); self }
    /// Sets [`Self::min_flick_progress`] clamped to `0.0..=1.0`.
    pub fn min_flick_progress(mut self, progress: f32) -> Self { self.min_flick_progress = finite_unit_f32(progress, DEFAULT_MIN_FLICK_PROGRESS); self }
    /// Sets [`Self::underlay_parallax`] clamped to `0.0..=1.0`.
    pub fn underlay_parallax(mut self, fraction: f32) -> Self { self.underlay_parallax = finite_unit_f32(fraction, DEFAULT_UNDERLAY_PARALLAX); self }
    /// Sets [`Self::max_scrim_opacity`] clamped to `0.0..=1.0`.
    pub fn max_scrim_opacity(mut self, opacity: f32) -> Self { self.max_scrim_opacity = finite_unit_f32(opacity, DEFAULT_MAX_SCRIM_OPACITY); self }

    /// Returns a copy with every field clamped to a finite valid range.
    pub fn sanitized(self) -> Self {
        Self {
            edge_width: finite_nonneg_f32(self.edge_width, DEFAULT_EDGE_WIDTH),
            commit_progress: finite_unit_f32(self.commit_progress, DEFAULT_COMMIT_PROGRESS),
            commit_velocity: finite_nonneg_f32(self.commit_velocity, DEFAULT_COMMIT_VELOCITY),
            min_flick_progress: finite_unit_f32(self.min_flick_progress, DEFAULT_MIN_FLICK_PROGRESS),
            underlay_parallax: finite_unit_f32(self.underlay_parallax, DEFAULT_UNDERLAY_PARALLAX),
            max_scrim_opacity: finite_unit_f32(self.max_scrim_opacity, DEFAULT_MAX_SCRIM_OPACITY),
        }
    }

    /// Evaluates whether releasing a swipe at normalized `progress` (`0.0..=1.0`) and horizontal
    /// `velocity` (points/second, positive toward pop) commits a pop. A strong flick back
    /// (`velocity <= -commit_velocity`) cancels even if `progress >= commit_progress`.
    pub fn should_commit(self, progress: f32, velocity: f32) -> bool {
        let cfg = self.sanitized();
        let p = finite_unit_f32(progress, 0.0);
        let v = if velocity.is_finite() { velocity } else { 0.0 };
        if cfg.commit_velocity > 0.0 && v <= -cfg.commit_velocity {
            return false;
        }
        p >= cfg.commit_progress
            || (cfg.commit_velocity > 0.0 && p >= cfg.min_flick_progress && v >= cfg.commit_velocity)
    }
}

/// Direction of the most recent stack mutation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NavigationDirection {
    Push,
    Pop,
    Replace,
}

/// Computed layer offsets (logical points) and underlay scrim opacity for a normalized pop
/// `progress` in `0.0..=1.0`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NavigationOffsets {
    pub top_x: f32,
    pub underlay_x: f32,
    pub scrim_opacity: f32,
}

/// Computes horizontal slide offsets and scrim opacity for a normalized pop `progress`
/// (`0.0` = covering, `1.0` = dismissed off-screen) across `width` points. Mirrors when `rtl`.
pub fn page_offsets(progress: f32, width: f32, config: NavigationSwipeConfig, rtl: bool) -> NavigationOffsets {
    let cfg = config.sanitized();
    let p = finite_unit_f32(progress, 0.0);
    let w = if width.is_finite() && width > 0.0 { width } else { 0.0 };
    let sign = if rtl { -1.0 } else { 1.0 };
    NavigationOffsets {
        top_x: sign * w * p + 0.0,
        underlay_x: -sign * w * cfg.underlay_parallax * (1.0 - p) + 0.0,
        scrim_opacity: cfg.max_scrim_opacity * (1.0 - p) + 0.0,
    }
}

/// Keyboard navigation action decoded by [`decode_navigation_key`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NavigationKeyAction {
    /// Navigate back one page (pop).
    Back,
}

/// Decodes unmodified hardware/browser back keys for a navigation stack.
/// `Escape` dismissal is wired separately through `El::on_escape`.
pub fn decode_navigation_key(ev: &KeyEvent) -> Option<NavigationKeyAction> {
    let m = ev.mods;
    if m.shift || m.cmd || m.alt || m.ctrl || m.logo {
        return None;
    }
    matches!(ev.key, Key::BrowserBack).then_some(NavigationKeyAction::Back)
}

/// Explicit transition and gesture phase of a [`NavigationStackState`] machine.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum NavigationPhase<Id> {
    /// Resting on the active top page with no animation or drag in flight.
    #[default]
    Idle,
    /// A push transition animating the newly pushed top page in over `from`.
    Pushing { from: Id, attempt: Attempt, due: f64 },
    /// A pop transition sliding the departing `removed` page off-screen to reveal the new top.
    Popping { removed: Id, start_progress: f32, velocity: f32, attempt: Attempt, due: f64 },
    /// An active interactive edge-swipe back gesture (only reachable while `depth() > 1`).
    Swiping {
        offset: f32,
        width: f32,
        progress: f32,
        velocity: f32,
        last_move_time: f64,
        last_time: f64,
        has_velocity: bool,
    },
    /// A cancelled or sub-threshold edge swipe snapping back from `from_progress` to `0.0`.
    CancellingSwipe { from_progress: f32, velocity: f32, attempt: Attempt, due: f64 },
}

impl<Id> NavigationPhase<Id> {
    /// Returns `true` when the stack is in [`Self::Idle`].
    pub const fn is_idle(&self) -> bool { matches!(self, Self::Idle) }
    /// Returns `true` when an interactive edge swipe is actively held.
    pub const fn is_swiping(&self) -> bool { matches!(self, Self::Swiping { .. }) }
    /// Returns the active timed transition's `(attempt, due)` when waiting to settle.
    pub const fn due(&self) -> Option<(Attempt, f64)> {
        match *self {
            Self::Pushing { attempt, due, .. }
            | Self::Popping { attempt, due, .. }
            | Self::CancellingSwipe { attempt, due, .. } => Some((attempt, due)),
            Self::Idle | Self::Swiping { .. } => None,
        }
    }
}

/// Events accepted by [`NavigationStackState::step`].
#[derive(Clone, Debug, PartialEq)]
pub enum NavigationEvent<Id> {
    Push { id: Id, now: f64 },
    Pop { now: f64 },
    PopToRoot { now: f64 },
    PopTo { target: Id, now: f64 },
    Replace { id: Id },
    SwipeStart { width: f32, now: f64 },
    SwipeMove { offset: f32, width: f32, now: f64 },
    SwipeEnd { velocity: Option<f32>, cancelled: bool, now: f64 },
    TransitionFinished { attempt: Attempt },
    SetReducedMotion(bool),
}

/// Side effects emitted by [`NavigationStackState::step`].
#[derive(Clone, Debug, PartialEq)]
pub enum NavigationEffect<Id> {
    Pushed(Id),
    Popped(Id),
    Replaced { from: Id, to: Id },
    SwipeLiveChanged { offset: f32, progress: f32 },
    SwipeCommitted { progress: f32, velocity: f32 },
    SwipeCancelled { from_progress: f32, velocity: f32 },
    WakeAt { attempt: Attempt, due: f64 },
    /// Move keyboard and assistive focus onto the newly active top page (leaving any inert
    /// underlay or departing page) and politely announce its title.
    FocusTop,
}

#[derive(Clone, Copy, Debug, Default)]
struct TxNavFocus(Option<(u64, bool)>);

impl PartialEq for TxNavFocus {
    fn eq(&self, _other: &Self) -> bool { true }
}

/// App-owned, pure navigation stack state machine holding at least one root page (`depth() >= 1`).
#[derive(Clone, Debug, PartialEq)]
pub struct NavigationStackState<Id> {
    entries: Vec<Id>,
    phase: NavigationPhase<Id>,
    last_direction: Option<NavigationDirection>,
    seq: Seq,
    focus_generation: u64,
    tx_nav_focus: TxNavFocus,
    swipe: NavigationSwipeConfig,
    transition_secs: f64,
    reduced_motion: bool,
}

impl<Id> NavigationStackState<Id> {
    /// Creates a new stack containing only `root` in [`NavigationPhase::Idle`].
    pub fn new(root: Id) -> Self {
        Self {
            entries: vec![root],
            phase: NavigationPhase::Idle,
            last_direction: None,
            seq: Seq::default(),
            focus_generation: 0,
            tx_nav_focus: TxNavFocus::default(),
            swipe: NavigationSwipeConfig::default(),
            transition_secs: DEFAULT_TRANSITION_SECS,
            reduced_motion: false,
        }
    }

    /// Creates a stack initialized with `entries` (root first, top last), or `None` if empty.
    pub fn with_entries(entries: Vec<Id>) -> Option<Self> {
        (!entries.is_empty()).then(|| Self {
            entries,
            phase: NavigationPhase::Idle,
            last_direction: None,
            seq: Seq::default(),
            focus_generation: 0,
            tx_nav_focus: TxNavFocus::default(),
            swipe: NavigationSwipeConfig::default(),
            transition_secs: DEFAULT_TRANSITION_SECS,
            reduced_motion: false,
        })
    }

    pub fn with_swipe_config(mut self, config: NavigationSwipeConfig) -> Self { self.swipe = config.sanitized(); self }
    pub fn with_transition_duration(mut self, seconds: f64) -> Self { self.transition_secs = finite_duration(seconds); self }
    pub fn with_reduced_motion(mut self, reduced: bool) -> Self { self.reduced_motion = reduced; self }

    pub fn swipe_config(&self) -> NavigationSwipeConfig { self.swipe }
    pub fn set_swipe_config(&mut self, config: NavigationSwipeConfig) { self.swipe = config.sanitized(); }
    pub fn transition_duration(&self) -> f64 { self.transition_secs }
    pub fn set_transition_duration(&mut self, seconds: f64) { self.transition_secs = finite_duration(seconds); }
    pub const fn reduced_motion(&self) -> bool { self.reduced_motion }

    /// Updates Reduce Motion. Enabling it settles any non-interactive transition immediately.
    pub fn set_reduced_motion(&mut self, reduced: bool) -> Effects<NavigationEffect<Id>> {
        self.reduced_motion = reduced;
        if reduced && !self.phase.is_idle() && !self.phase.is_swiping() {
            self.seq.next();
            self.phase = NavigationPhase::Idle;
        }
        Effects::none()
    }

    pub fn entries(&self) -> &[Id] { &self.entries }
    pub fn root(&self) -> &Id { &self.entries[0] }
    pub fn top(&self) -> &Id { &self.entries[self.entries.len() - 1] }
    pub fn previous(&self) -> Option<&Id> {
        (self.entries.len() >= 2).then(|| &self.entries[self.entries.len() - 2])
    }
    pub fn depth(&self) -> usize { self.entries.len() }
    pub fn can_pop(&self) -> bool { self.entries.len() > 1 }
    pub fn phase(&self) -> &NavigationPhase<Id> { &self.phase }
    pub const fn is_swiping(&self) -> bool { self.phase.is_swiping() }
    pub const fn is_transitioning(&self) -> bool { !self.phase.is_idle() }
    pub const fn last_direction(&self) -> Option<NavigationDirection> { self.last_direction }
    /// Monotonic counter incremented whenever the active top page changes (push, pop, or replace)
    /// and [`NavigationEffect::FocusTop`] applies.
    pub const fn focus_generation(&self) -> u64 { self.focus_generation }
    /// Records that the current [`Self::focus_generation`] ran through a `Tx`-aware navigation
    /// helper with focus-ring visibility `ring`.
    #[doc(hidden)]
    pub fn mark_tx_nav_focus(&mut self, ring: bool) {
        self.tx_nav_focus.0 = Some((self.focus_generation, ring));
    }
    /// Returns the captured focus-ring visibility when the current [`Self::focus_generation`] was
    /// marked via [`Self::mark_tx_nav_focus`].
    #[doc(hidden)]
    pub const fn tx_nav_focus(&self) -> Option<bool> {
        match self.tx_nav_focus.0 {
            Some((generation, ring)) if generation == self.focus_generation => Some(ring),
            _ => None,
        }
    }
    pub const fn due(&self) -> Option<(Attempt, f64)> { self.phase.due() }

    pub fn swipe_progress(&self) -> f32 {
        match self.phase { NavigationPhase::Swiping { progress, .. } => progress, _ => 0.0 }
    }
    pub fn swipe_offset(&self) -> f32 {
        match self.phase { NavigationPhase::Swiping { offset, .. } => offset, _ => 0.0 }
    }
    pub fn swipe_velocity(&self) -> f32 {
        match self.phase { NavigationPhase::Swiping { velocity, .. } => velocity, _ => 0.0 }
    }

    /// Page currently revealed beneath the front sliding layer, when a second layer should mount.
    pub fn underlay(&self) -> Option<&Id> {
        match &self.phase {
            NavigationPhase::Idle => None,
            NavigationPhase::Pushing { from, .. } => Some(from),
            NavigationPhase::Popping { .. } => Some(self.top()),
            NavigationPhase::Swiping { .. } | NavigationPhase::CancellingSwipe { .. } => self.previous(),
        }
    }

    /// Replaces the top page in place without changing stack depth and settles to `Idle`.
    pub fn replace(&mut self, id: Id) -> Id {
        let last = self.entries.len() - 1;
        let old = std::mem::replace(&mut self.entries[last], id);
        self.seq.next();
        self.phase = NavigationPhase::Idle;
        self.last_direction = Some(NavigationDirection::Replace);
        self.focus_generation = self.focus_generation.wrapping_add(1);
        old
    }

    /// Completes a timed transition if `attempt` matches the active phase.
    pub fn finish_transition(&mut self, attempt: Attempt) -> bool {
        if let Some((active, _)) = self.phase.due() && active == attempt {
            self.phase = NavigationPhase::Idle;
            return true;
        }
        false
    }

    /// Advances timed transitions against clock timestamp `now` (seconds); returns `true` only
    /// when the phase changed.
    pub fn poll(&mut self, now: f64) -> bool {
        let now = finite_time(now);
        self.phase
            .due()
            .is_some_and(|(a, due)| (!due.is_finite() || now >= due) && self.finish_transition(a))
    }

    /// Immediately settles any active transition or swipe to [`NavigationPhase::Idle`].
    pub fn settle(&mut self) -> bool {
        if self.phase.is_idle() {
            return false;
        }
        self.seq.next();
        self.phase = NavigationPhase::Idle;
        true
    }

    /// Begins an interactive edge-swipe back gesture across `width` points (no-op at root).
    pub fn begin_swipe(&mut self, width: f32, now: f64) -> Effects<NavigationEffect<Id>> {
        if !self.can_pop() {
            return Effects::none();
        }
        let (width, now) = (finite_width(width), finite_time(now));
        self.seq.next();
        self.phase = NavigationPhase::Swiping {
            offset: 0.0, width, progress: 0.0, velocity: 0.0,
            last_move_time: now, last_time: now, has_velocity: false,
        };
        Effects::one(NavigationEffect::SwipeLiveChanged { offset: 0.0, progress: 0.0 })
    }

    /// Updates an active interactive edge swipe to horizontal travel `offset` (no-op unless swiping).
    pub fn update_swipe(&mut self, offset: f32, width: f32, now: f64) -> Effects<NavigationEffect<Id>> {
        let NavigationPhase::Swiping {
            offset: prev_offset, width: cur_width, progress: cur_progress,
            velocity: cur_velocity, last_move_time, last_time, has_velocity,
        } = &mut self.phase else {
            return Effects::none();
        };
        // Preserve the velocity baseline (`prev_offset` and `last_time`) on backward/non-finite
        // timestamps so stale out-of-order samples cannot spike velocity on the next update.
        let dt = if now.is_finite() { now - *last_time } else { f64::NAN };
        if dt >= 0.0 {
            let w = if width.is_finite() && width > 0.0 { width } else { *cur_width };
            let clamped = if offset.is_finite() { offset.clamp(0.0, w) } else { prev_offset.clamp(0.0, w) };
            let delta = clamped - *prev_offset;
            if delta.abs() >= 1e-4 {
                if dt >= MIN_VELOCITY_DT {
                    let instant = delta / (dt as f32);
                    *cur_velocity = if *has_velocity {
                        *cur_velocity * (1.0 - VELOCITY_EMA_ALPHA) + instant * VELOCITY_EMA_ALPHA
                    } else {
                        instant
                    };
                    *has_velocity = true;
                }
                *last_move_time = now;
            } else if now - *last_move_time > STALE_VELOCITY_DT {
                *cur_velocity = 0.0;
                *has_velocity = false;
            }
            *prev_offset = clamped;
            *cur_width = w;
            *cur_progress = (clamped / w).clamp(0.0, 1.0);
            *last_time = now;
        }
        Effects::one(NavigationEffect::SwipeLiveChanged { offset: *prev_offset, progress: *cur_progress })
    }

    fn effective_transition_secs(&self) -> f64 {
        if self.reduced_motion { 0.0 } else { self.transition_secs }
    }
}

impl<Id: Clone> NavigationStackState<Id> {
    /// Pushes `id` onto the stack at clock time `0.0`.
    pub fn push(&mut self, id: Id) -> Effects<NavigationEffect<Id>> { self.push_at(id, 0.0) }

    /// Pushes `id` onto the stack at clock timestamp `now` (seconds).
    pub fn push_at(&mut self, id: Id, now: f64) -> Effects<NavigationEffect<Id>> {
        let from = self.top().clone();
        self.entries.push(id.clone());
        self.last_direction = Some(NavigationDirection::Push);
        self.focus_generation = self.focus_generation.wrapping_add(1);
        let mut effects = Effects::one(NavigationEffect::Pushed(id));
        let dur = self.effective_transition_secs();
        let due = finite_time(now) + dur;
        if dur > 0.0 && due.is_finite() {
            let attempt = self.seq.next();
            self.phase = NavigationPhase::Pushing { from, attempt, due };
            effects.push(NavigationEffect::WakeAt { attempt, due });
        } else {
            self.seq.next();
            self.phase = NavigationPhase::Idle;
        }
        effects.push(NavigationEffect::FocusTop);
        effects
    }

    /// Pops and returns the top page if `depth() > 1`, using clock time `0.0`.
    pub fn pop(&mut self) -> Option<Id> {
        self.pop_at(0.0).into_iter().find_map(|e| match e {
            NavigationEffect::Popped(id) => Some(id),
            _ => None,
        })
    }

    /// Pops the top page at clock timestamp `now` (seconds). No-op at root.
    pub fn pop_at(&mut self, now: f64) -> Effects<NavigationEffect<Id>> {
        if !self.can_pop() {
            return Effects::none();
        }
        let Some(removed) = self.entries.pop() else { return Effects::none() };
        self.finish_pop_effects(removed, 0.0, 0.0, now, false)
    }

    /// Pops every page above the root and returns them in bottom-to-top order.
    pub fn pop_to_root(&mut self) -> Vec<Id> {
        if !self.can_pop() {
            return Vec::new();
        }
        let removed: Vec<Id> = self.entries.drain(1..).collect();
        if let Some(top_removed) = removed.last().cloned() {
            drop(self.finish_pop_effects(top_removed, 0.0, 0.0, 0.0, false));
        }
        removed
    }

    /// Pops every page above the root at clock timestamp `now` (seconds).
    pub fn pop_to_root_at(&mut self, now: f64) -> Effects<NavigationEffect<Id>> {
        if !self.can_pop() {
            return Effects::none();
        }
        let removed: Vec<Id> = self.entries.drain(1..).collect();
        let Some(top_removed) = removed.into_iter().last() else { return Effects::none() };
        self.finish_pop_effects(top_removed, 0.0, 0.0, now, false)
    }

    /// Replaces the top page in place and emits `Replaced` plus `FocusTop`.
    pub fn replace_with_effects(&mut self, id: Id) -> Effects<NavigationEffect<Id>> {
        let to = id.clone();
        let from = self.replace(id);
        Effects::two(NavigationEffect::Replaced { from, to }, NavigationEffect::FocusTop)
    }

    /// Finishes an active edge swipe; commits a pop when `!cancelled` and thresholds are met.
    pub fn end_swipe(&mut self, velocity: Option<f32>, cancelled: bool, now: f64) -> Effects<NavigationEffect<Id>> {
        let NavigationPhase::Swiping { progress, velocity: tracked, last_move_time, .. } = self.phase else {
            return Effects::none();
        };
        let now = finite_time(now);
        let resolved_v = match velocity {
            Some(v) if v.is_finite() => v,
            Some(_) => 0.0,
            None if now - last_move_time > STALE_VELOCITY_DT => 0.0,
            None => tracked,
        };
        if !cancelled && self.can_pop() && self.swipe.should_commit(progress, resolved_v) {
            let Some(removed) = self.entries.pop() else {
                self.phase = NavigationPhase::Idle;
                return Effects::none();
            };
            return self.finish_pop_effects(removed, progress, resolved_v, now, true);
        }
        let mut effects = Effects::one(NavigationEffect::SwipeCancelled {
            from_progress: progress, velocity: resolved_v,
        });
        let dur = self.effective_transition_secs();
        let due = now + (progress as f64).clamp(MIN_SETTLE_FRACTION, 1.0) * dur;
        if dur > 0.0 && progress > 1e-4 && due.is_finite() {
            let attempt = self.seq.next();
            self.phase = NavigationPhase::CancellingSwipe {
                from_progress: progress, velocity: resolved_v, attempt, due,
            };
            effects.push(NavigationEffect::WakeAt { attempt, due });
        } else {
            self.seq.next();
            self.phase = NavigationPhase::Idle;
        }
        effects
    }

    fn finish_pop_effects(
        &mut self,
        removed: Id,
        start_progress: f32,
        velocity: f32,
        now: f64,
        from_swipe: bool,
    ) -> Effects<NavigationEffect<Id>> {
        self.last_direction = Some(NavigationDirection::Pop);
        self.focus_generation = self.focus_generation.wrapping_add(1);
        let mut effects = Effects::none();
        if from_swipe {
            effects.push(NavigationEffect::SwipeCommitted { progress: start_progress, velocity });
        }
        effects.push(NavigationEffect::Popped(removed.clone()));
        let dur = self.effective_transition_secs();
        let frac = if from_swipe { ((1.0 - start_progress) as f64).clamp(MIN_SETTLE_FRACTION, 1.0) } else { 1.0 };
        let due = finite_time(now) + frac * dur;
        if dur > 0.0 && due.is_finite() {
            let attempt = self.seq.next();
            self.phase = NavigationPhase::Popping { removed, start_progress, velocity, attempt, due };
            effects.push(NavigationEffect::WakeAt { attempt, due });
        } else {
            self.seq.next();
            self.phase = NavigationPhase::Idle;
        }
        effects.push(NavigationEffect::FocusTop);
        effects
    }
}

impl<Id: Clone + PartialEq> NavigationStackState<Id> {
    /// Pops all pages above the topmost occurrence of `target` (bottom-to-top order).
    pub fn pop_to(&mut self, target: &Id) -> Vec<Id> {
        let Some(idx) = self.entries.iter().rposition(|e| e == target) else { return Vec::new() };
        if idx + 1 >= self.entries.len() { return Vec::new(); }
        let removed: Vec<Id> = self.entries.drain((idx + 1)..).collect();
        if let Some(top_removed) = removed.last().cloned() {
            drop(self.finish_pop_effects(top_removed, 0.0, 0.0, 0.0, false));
        }
        removed
    }

    /// Pops all pages above the topmost occurrence of `target` at clock timestamp `now` (seconds).
    pub fn pop_to_at(&mut self, target: &Id, now: f64) -> Effects<NavigationEffect<Id>> {
        let Some(idx) = self.entries.iter().rposition(|e| e == target) else { return Effects::none() };
        if idx + 1 >= self.entries.len() { return Effects::none(); }
        let removed: Vec<Id> = self.entries.drain((idx + 1)..).collect();
        let Some(top_removed) = removed.into_iter().last() else { return Effects::none() };
        self.finish_pop_effects(top_removed, 0.0, 0.0, now, false)
    }

    /// Advances the navigation stack state machine by one [`NavigationEvent`].
    pub fn step(&mut self, event: NavigationEvent<Id>) -> Effects<NavigationEffect<Id>> {
        match event {
            NavigationEvent::Push { id, now } => self.push_at(id, now),
            NavigationEvent::Pop { now } => self.pop_at(now),
            NavigationEvent::PopToRoot { now } => self.pop_to_root_at(now),
            NavigationEvent::PopTo { target, now } => self.pop_to_at(&target, now),
            NavigationEvent::Replace { id } => self.replace_with_effects(id),
            NavigationEvent::SwipeStart { width, now } => self.begin_swipe(width, now),
            NavigationEvent::SwipeMove { offset, width, now } => self.update_swipe(offset, width, now),
            NavigationEvent::SwipeEnd { velocity, cancelled, now } => self.end_swipe(velocity, cancelled, now),
            NavigationEvent::TransitionFinished { attempt } => {
                let _changed = self.finish_transition(attempt);
                Effects::none()
            }
            NavigationEvent::SetReducedMotion(reduced) => self.set_reduced_motion(reduced),
        }
    }
}