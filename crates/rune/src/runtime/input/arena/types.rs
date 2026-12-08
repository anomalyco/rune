//! Core types, constants, contact tracking, and the [`ArenaMember`] trait for
//! [`super::GestureArena`].

use super::RecognizerOutput;

/// Default touch tap travel tolerance in logical points (`8.0 pt`, matching `touch_machine.rs`).
pub const DEFAULT_TAP_SLOP: f32 = super::super::touch_machine::TOUCH_SLOP;
/// Default mouse click travel tolerance in logical points (`4.0 pt`, matching `pointer/mod.rs`).
pub const DEFAULT_CLICK_SLOP: f32 = super::super::pointer::CLICK_SLOP;
/// Default pan activation travel tolerance in logical points (`8.0 pt`).
pub const DEFAULT_PAN_SLOP: f32 = super::super::touch_machine::PAN_SLOP;
/// Default pinch span change tolerance in logical points (`16.0 pt`).
pub const DEFAULT_SPAN_SLOP: f32 = super::super::touch_machine::SPAN_SLOP;
/// Safety floor in logical points for pinch span ratio and rotation angle stability (`16.0 pt`).
pub const DEFAULT_MIN_SPAN: f32 = super::super::touch_machine::MIN_SPAN;
/// Default two-finger rotation activation tolerance in degrees (`8.0 deg`).
pub const DEFAULT_ROTATE_SLOP_DEG: f32 = super::super::touch_machine::ROTATE_SLOP_DEG;
/// Default spatial tolerance in logical points between consecutive taps (`40.0 pt`).
pub const DEFAULT_MULTI_TAP_SLOP: f32 = super::super::pointer::TOUCH_MULTI_TAP_SLOP;
/// Default double-tap hold window in seconds (`0.35 s`, matching `DEFAULT_DOUBLE_PRESS_INTERVAL`).
pub const DEFAULT_DOUBLE_TAP_INTERVAL: f64 = 0.35;
/// Default long-press hold delay in seconds (`0.5 s`, matching `touch.rs`).
pub const DEFAULT_LONG_PRESS_DELAY: f64 = 0.5;

#[inline]
pub(super) fn sanitize_pos(pos: (f32, f32)) -> Option<(f32, f32)> {
    (pos.0.is_finite() && pos.1.is_finite()).then_some(pos)
}

#[inline]
pub(super) fn sanitize_non_neg_f32(value: f32, fallback: f32) -> f32 {
    if value.is_finite() && value >= 0.0 {
        value
    } else {
        fallback
    }
}

#[inline]
pub(super) fn sanitize_pos_f64(value: f64, fallback: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        fallback
    }
}

#[inline]
pub(super) fn dist(a: (f32, f32), b: (f32, f32)) -> f32 {
    (b.0 - a.0).hypot(b.1 - a.1)
}

/// One live pointer or touch contact tracked by [`ContactTracker`].
///
/// No artificial two-finger ceiling is imposed: 3rd, 4th, and Nth simultaneous contacts stay live
/// in deterministic arrival order until lifted or cancelled.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArenaContact {
    /// Platform or synthetic pointer/finger identifier.
    pub id: u64,
    /// Position in logical points where this contact first touched down.
    pub origin: (f32, f32),
    /// Latest position in logical points.
    pub pos: (f32, f32),
    /// Virtual-clock timestamp (seconds) when this contact landed.
    pub down_time: f64,
    /// Virtual-clock timestamp (seconds) of the latest update for this contact.
    pub last_time: f64,
}

/// Ordered set of all simultaneous active contacts with no two-finger cap.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContactTracker {
    contacts: Vec<ArenaContact>,
}

impl ContactTracker {
    /// Creates an empty tracker.
    #[inline]
    pub fn new() -> Self {
        Self { contacts: Vec::new() }
    }

    /// Inserts a new active contact or updates an existing contact with the same `id`.
    /// Returns `true` if a new contact was inserted, `false` if updated or rejected (non-finite).
    pub fn down(&mut self, id: u64, pos: (f32, f32), time: f64) -> bool {
        let Some(pos) = sanitize_pos(pos) else {
            return false;
        };
        if !time.is_finite() {
            return false;
        }
        if let Some(existing) = self.contacts.iter_mut().find(|c| c.id == id) {
            existing.pos = pos;
            existing.last_time = time;
            return false;
        }
        self.contacts.push(ArenaContact {
            id,
            origin: pos,
            pos,
            down_time: time,
            last_time: time,
        });
        true
    }

    /// Updates an active contact's position and timestamp. Returns `false` if unknown or non-finite.
    pub fn move_to(&mut self, id: u64, pos: (f32, f32), time: f64) -> bool {
        let Some(pos) = sanitize_pos(pos) else {
            return false;
        };
        if !time.is_finite() {
            return false;
        }
        let Some(existing) = self.contacts.iter_mut().find(|c| c.id == id) else {
            return false;
        };
        existing.pos = pos;
        existing.last_time = time;
        true
    }

    /// Removes and returns the contact matching `id`, preserving arrival order of remaining contacts.
    pub fn up(&mut self, id: u64) -> Option<ArenaContact> {
        let idx = self.contacts.iter().position(|c| c.id == id)?;
        Some(self.contacts.remove(idx))
    }

    /// Clears all tracked contacts.
    #[inline]
    pub fn clear(&mut self) {
        self.contacts.clear();
    }

    /// All currently active contacts in deterministic arrival order.
    #[inline]
    pub fn contacts(&self) -> &[ArenaContact] {
        &self.contacts
    }

    /// Number of currently active contacts (may exceed 2).
    #[inline]
    pub fn len(&self) -> usize {
        self.contacts.len()
    }

    /// Whether zero contacts are currently active.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.contacts.is_empty()
    }

    /// Looks up a single active contact by `id`.
    #[inline]
    pub fn get(&self, id: u64) -> Option<&ArenaContact> {
        self.contacts.iter().find(|c| c.id == id)
    }

    /// First two contacts in arrival order, when at least two contacts are active.
    #[inline]
    pub fn primary_pair(&self) -> Option<(ArenaContact, ArenaContact)> {
        if self.contacts.len() >= 2 {
            Some((self.contacts[0], self.contacts[1]))
        } else {
            None
        }
    }

    /// Arithmetic centroid across all active contacts (including 3rd, 4th, and Nth fingers).
    pub fn centroid(&self) -> Option<(f32, f32)> {
        if self.contacts.is_empty() {
            return None;
        }
        let (mut sx, mut sy) = (0.0_f64, 0.0_f64);
        for c in &self.contacts {
            sx += f64::from(c.pos.0);
            sy += f64::from(c.pos.1);
        }
        let n = self.contacts.len() as f64;
        let cx = (sx / n) as f32;
        let cy = (sy / n) as f32;
        sanitize_pos((cx, cy))
    }

    /// Mean Euclidean distance from [`Self::centroid`] across all active contacts.
    pub fn mean_radius(&self) -> Option<f32> {
        let center = self.centroid()?;
        let mut sum = 0.0_f64;
        for c in &self.contacts {
            sum += f64::from(dist(center, c.pos));
        }
        let r = (sum / (self.contacts.len() as f64)) as f32;
        r.is_finite().then_some(r)
    }
}

/// Phase kind of a normalized pointer or touch contact event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ArenaPointerKind {
    /// Contact pressed down.
    Down,
    /// Active contact moved.
    Move,
    /// Contact lifted normally.
    Up,
    /// Contact cancelled by the host, palm rejection, or modality interruption.
    Cancel,
}

/// Normalized pointer or touch contact event stamped on a virtual runtime clock (`f64` seconds).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArenaPointerEvent {
    /// Platform or synthetic contact identifier.
    pub contact_id: u64,
    /// Phase of this contact transition.
    pub kind: ArenaPointerKind,
    /// Window- or element-local coordinates in logical points.
    pub pos: (f32, f32),
    /// Virtual-clock timestamp in seconds (zero `Instant::now`).
    pub time: f64,
    /// Whether this contact originates from a touchscreen (`true`) or mouse/pen (`false`).
    pub touch: bool,
}

impl ArenaPointerEvent {
    /// Creates a `Down` event (default `touch: true`).
    #[inline]
    pub fn down(contact_id: u64, pos: (f32, f32), time: f64) -> Self {
        Self { contact_id, kind: ArenaPointerKind::Down, pos, time, touch: true }
    }

    /// Creates a `Move` event (default `touch: true`).
    #[inline]
    pub fn move_to(contact_id: u64, pos: (f32, f32), time: f64) -> Self {
        Self { contact_id, kind: ArenaPointerKind::Move, pos, time, touch: true }
    }

    /// Creates an `Up` event (default `touch: true`).
    #[inline]
    pub fn up(contact_id: u64, pos: (f32, f32), time: f64) -> Self {
        Self { contact_id, kind: ArenaPointerKind::Up, pos, time, touch: true }
    }

    /// Creates a `Cancel` event (default `touch: true`).
    #[inline]
    pub fn cancel(contact_id: u64, pos: (f32, f32), time: f64) -> Self {
        Self { contact_id, kind: ArenaPointerKind::Cancel, pos, time, touch: true }
    }

    /// Sets whether this event came from a touchscreen (`true`) or mouse/pen (`false`).
    #[inline]
    pub fn with_touch(mut self, touch: bool) -> Self {
        self.touch = touch;
        self
    }
}

/// Event delivered into [`GestureArena::dispatch`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ArenaEvent {
    /// A pointer or touch contact transition.
    Pointer(ArenaPointerEvent),
    /// Virtual clock reached `now` seconds (driven by [`GestureArena::next_deadline`]).
    Tick {
        /// Current virtual-clock time in seconds.
        now: f64,
    },
    /// Window lost focus or a modal took capture; cancels and sweeps all active members.
    Blur {
        /// Current virtual-clock time in seconds.
        now: f64,
    },
}

/// Opaque handle identifying a member registered inside a [`GestureArena`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ArenaMemberId(pub(super) u32);

impl ArenaMemberId {
    /// Returns the numeric registration index of this member within its arena.
    #[inline]
    pub fn raw(self) -> u32 {
        self.0
    }
}

/// Per-event arbitration vote returned by an [`ArenaMember`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ArenaDecision {
    /// Remain undecided in the arena and keep observing events.
    #[default]
    Pending,
    /// Claim victory in the arena, rejecting all non-simultaneous competitors.
    Accept,
    /// Withdraw from the arena; if only one contender survives with no hold, it wins.
    Reject,
}

/// Terminal disposition delivered to [`ArenaMember::on_resolve`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ArenaResolution {
    /// The member won arbitration (alone or alongside simultaneous-allowed partners).
    Accepted,
    /// The member lost arbitration or voluntarily withdrew.
    Rejected,
    /// The arena was cancelled (pointer cancel, window blur, or explicit [`GestureArena::cancel`]).
    Cancelled,
}

/// Current arbitration status of a registered arena member.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ArenaMemberStatus {
    /// Undecided and competing in the arena.
    Pending,
    /// Accepted winner; continues receiving pointer and tick updates for streaming gestures.
    Accepted,
    /// Rejected loser; receives no further events until [`GestureArena::reset`].
    Rejected,
    /// Cancelled; receives no further events until [`GestureArena::reset`].
    Cancelled,
}

/// Lifecycle phase of a [`GestureArena`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ArenaState {
    /// Open for competition while contacts are active or before the first gesture begins.
    #[default]
    Open,
    /// Explicitly closed to contention with undecided members remaining.
    Closed,
    /// Held open past contact release (e.g. awaiting double-tap window expiry).
    Held,
    /// Competition settled (all members resolved as accepted, rejected, or cancelled).
    Resolved,
}

/// A semantic [`RecognizerOutput`] tagged with the [`ArenaMemberId`] that produced it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArenaOutput {
    /// The member that emitted `output`.
    pub member: ArenaMemberId,
    /// The gesture output payload.
    pub output: RecognizerOutput,
}

/// A composable gesture recognizer participating in a [`GestureArena`].
pub trait ArenaMember {
    /// Human-readable label for debugging and diagnostics.
    fn name(&self) -> &'static str {
        "member"
    }

    /// Arbitration priority. Higher values win ties when two non-simultaneous members accept on
    /// the same step or during [`GestureArena::sweep`]; equal priorities break by earlier
    /// registration [`ArenaMemberId`].
    fn priority(&self) -> i32 {
        0
    }

    /// Optional virtual-clock deadline (in seconds) when this member requires an
    /// [`ArenaEvent::Tick`]. Implementations must never read `Instant::now`.
    fn next_deadline(&self) -> Option<f64> {
        None
    }

    /// Whether this member keeps the arena held open after all contacts release (for example,
    /// [`DoubleTapRecognizer`] awaiting a second tap until its virtual-clock timeout).
    fn wants_hold(&self) -> bool {
        false
    }

    /// Handles `event` with a snapshot of all live contacts (including 3rd+ fingers) and returns
    /// an [`ArenaDecision`]. Recognizers should defer emitting winning outputs until
    /// [`Self::on_resolve`] with [`ArenaResolution::Accepted`] so a priority-loser never emits a
    /// false gesture.
    fn on_event(
        &mut self,
        event: &ArenaEvent,
        contacts: &ContactTracker,
        out: &mut Vec<RecognizerOutput>,
    ) -> ArenaDecision;

    /// Called once when this member's arena disposition is settled.
    fn on_resolve(&mut self, _resolution: ArenaResolution, _out: &mut Vec<RecognizerOutput>) {}

    /// Resets internal recognizer state to idle for a fresh gesture sequence.
    fn reset(&mut self);
}
