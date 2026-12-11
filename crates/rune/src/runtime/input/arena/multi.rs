//! Multi-touch pan / pinch / rotate recognizer with configurable dominance arbitration and
//! unrestricted (`> 2`) simultaneous contact tracking.

mod channels;

use super::types::sanitize_non_neg_f32;
use super::{
    ArenaContact, ArenaDecision, ArenaEvent, ArenaMember, ArenaPointerKind, ArenaResolution,
    ContactTracker, DEFAULT_MIN_SPAN, DEFAULT_PAN_SLOP, DEFAULT_ROTATE_SLOP_DEG,
    DEFAULT_SPAN_SLOP, RecognizerOutput,
};

/// Channel participating in multi-touch arbitration inside [`PinchRotateRecognizer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GestureChannel {
    /// Two-or-more-finger midpoint translation.
    Pan,
    /// Two-finger span magnification / shrink.
    Pinch,
    /// Two-finger angular rotation.
    Rotate,
}

/// Dominance arbitration policy between [`GestureChannel::Pan`], [`GestureChannel::Pinch`], and
/// [`GestureChannel::Rotate`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GestureDominance {
    /// All enabled channels may activate and stream concurrently (Rune's default, preserving
    /// world-point pinning in zoomable canvases and `image_zoom`).
    #[default]
    Simultaneous,
    /// The first channel to cross its activation slop locks out the remaining two until the
    /// multi-touch gesture ends.
    DominantLock,
    /// Pinch and rotate are mutually exclusive (first to activate locks out the other), while pan
    /// remains allowed concurrently with whichever wins.
    PinchRotateExclusive,
    /// Explicit symmetric pairwise allow flags.
    Custom {
        /// Whether pan and pinch may run simultaneously.
        pan_pinch: bool,
        /// Whether pan and rotate may run simultaneously.
        pan_rotate: bool,
        /// Whether pinch and rotate may run simultaneously.
        pinch_rotate: bool,
    },
}

impl GestureDominance {
    /// Returns `true` if channels `a` and `b` are allowed to be active at the same time.
    #[inline]
    pub fn allows(self, a: GestureChannel, b: GestureChannel) -> bool {
        if a == b {
            return true;
        }
        match self {
            Self::Simultaneous => true,
            Self::DominantLock => false,
            Self::PinchRotateExclusive => !matches!(
                (a, b),
                (GestureChannel::Pinch, GestureChannel::Rotate)
                    | (GestureChannel::Rotate, GestureChannel::Pinch)
            ),
            Self::Custom { pan_pinch, pan_rotate, pinch_rotate } => match (a, b) {
                (GestureChannel::Pan, GestureChannel::Pinch)
                | (GestureChannel::Pinch, GestureChannel::Pan) => pan_pinch,
                (GestureChannel::Pan, GestureChannel::Rotate)
                | (GestureChannel::Rotate, GestureChannel::Pan) => pan_rotate,
                (GestureChannel::Pinch, GestureChannel::Rotate)
                | (GestureChannel::Rotate, GestureChannel::Pinch) => pinch_rotate,
                _ => true,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum PanChan {
    Disabled,
    LockedOut,
    Armed { initial_mid: (f32, f32) },
    Active { prev_mid: (f32, f32), total: (f32, f32) },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum PinchChan {
    Disabled,
    LockedOut,
    Armed { initial_span: f32 },
    Active { prev_span: f32 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum RotateChan {
    Disabled,
    LockedOut,
    Armed { anchored: bool, prev_angle: f32, cumulative: f32 },
    Active { prev_angle: f32 },
}

/// Composable multi-touch pan / pinch / rotate recognizer supporting `>= 2` simultaneous contacts
/// without dropping 3rd, 4th, or Nth fingers.
///
/// When more than two fingers are down, every active contact remains tracked in
/// [`Self::tracked_contacts`]; pan/pinch/rotate measure the active primary pair and smoothly
/// re-anchor without jumps if one of the pair lifts while a 3rd+ finger remains down.
///
/// Can be used either as a single combined recognizer with [`GestureDominance`], or split into
/// independent [`Self::two_finger_pan_only`], [`Self::pinch_only`], and [`Self::rotate_only`]
/// arena members composed with [`super::GestureArena::allow_simultaneous`].
#[derive(Clone, Debug)]
pub struct PinchRotateRecognizer {
    enable_pan: bool,
    enable_pinch: bool,
    enable_rotate: bool,
    dominance: GestureDominance,
    force_pan_on_pinch: bool,
    pan_slop: f32,
    span_slop: f32,
    min_span: f32,
    rotate_slop_deg: f32,
    min_contacts: usize,
    priority: i32,

    arena_won: bool,
    pair: Option<(u64, u64)>,
    mid: (f32, f32),
    last_time: f64,
    dominant: Option<GestureChannel>,
    pan: PanChan,
    pinch: PinchChan,
    rotate: RotateChan,
    tracked: Vec<ArenaContact>,
    pending_out: Vec<RecognizerOutput>,
}

impl Default for PinchRotateRecognizer {
    fn default() -> Self {
        Self::new()
    }
}

impl PinchRotateRecognizer {
    /// Creates a combined pan + pinch + rotate recognizer matching Rune's default thresholds and
    /// [`GestureDominance::Simultaneous`] (`force_pan_on_pinch: true`, `min_contacts: 2`).
    pub fn new() -> Self {
        Self {
            enable_pan: true,
            enable_pinch: true,
            enable_rotate: true,
            dominance: GestureDominance::Simultaneous,
            force_pan_on_pinch: true,
            pan_slop: DEFAULT_PAN_SLOP,
            span_slop: DEFAULT_SPAN_SLOP,
            min_span: DEFAULT_MIN_SPAN,
            rotate_slop_deg: DEFAULT_ROTATE_SLOP_DEG,
            min_contacts: 2,
            priority: 0,
            arena_won: false,
            pair: None,
            mid: (0.0, 0.0),
            last_time: 0.0,
            dominant: None,
            pan: PanChan::Disabled,
            pinch: PinchChan::Disabled,
            rotate: RotateChan::Disabled,
            tracked: Vec::new(),
            pending_out: Vec::new(),
        }
    }

    /// Creates a pinch-only recognizer for separate arena composition.
    pub fn pinch_only() -> Self {
        Self::new()
            .with_pan(false)
            .with_pinch(true)
            .with_rotate(false)
            .with_force_pan_on_pinch(false)
    }

    /// Creates a rotate-only recognizer for separate arena composition.
    pub fn rotate_only() -> Self {
        Self::new()
            .with_pan(false)
            .with_pinch(false)
            .with_rotate(true)
            .with_force_pan_on_pinch(false)
    }

    /// Creates a two-finger pan-only recognizer for separate arena composition.
    pub fn two_finger_pan_only() -> Self {
        Self::new()
            .with_pan(true)
            .with_pinch(false)
            .with_rotate(false)
            .with_force_pan_on_pinch(false)
    }

    /// Enables or disables the multi-touch pan channel.
    pub fn with_pan(mut self, enabled: bool) -> Self {
        self.enable_pan = enabled;
        self
    }

    /// Enables or disables the pinch channel.
    pub fn with_pinch(mut self, enabled: bool) -> Self {
        self.enable_pinch = enabled;
        self
    }

    /// Enables or disables the rotate channel.
    pub fn with_rotate(mut self, enabled: bool) -> Self {
        self.enable_rotate = enabled;
        self
    }

    /// Sets the channel dominance arbitration policy.
    pub fn with_dominance(mut self, dominance: GestureDominance) -> Self {
        self.dominance = dominance;
        self
    }

    /// Whether activating pinch immediately begins an armed pan channel (when allowed by
    /// [`GestureDominance`]) to keep both fingers pinned to their world points.
    pub fn with_force_pan_on_pinch(mut self, enabled: bool) -> Self {
        self.force_pan_on_pinch = enabled;
        self
    }

    /// Sets the midpoint pan slop in logical points.
    pub fn with_pan_slop(mut self, slop: f32) -> Self {
        self.pan_slop = sanitize_non_neg_f32(slop, DEFAULT_PAN_SLOP);
        self
    }

    /// Sets the pinch span slop in logical points.
    pub fn with_span_slop(mut self, slop: f32) -> Self {
        self.span_slop = sanitize_non_neg_f32(slop, DEFAULT_SPAN_SLOP);
        self
    }

    /// Sets the minimum span floor in logical points.
    pub fn with_min_span(mut self, min_span: f32) -> Self {
        self.min_span = sanitize_non_neg_f32(min_span, DEFAULT_MIN_SPAN).max(1.0);
        self
    }

    /// Sets the rotation slop in degrees.
    pub fn with_rotate_slop_deg(mut self, degrees: f32) -> Self {
        self.rotate_slop_deg = sanitize_non_neg_f32(degrees, DEFAULT_ROTATE_SLOP_DEG);
        self
    }

    /// Minimum simultaneous contacts required before arming channels (clamped to `>= 2`).
    pub fn with_min_contacts(mut self, min_contacts: usize) -> Self {
        self.min_contacts = min_contacts.max(2);
        self
    }

    /// Sets the recognizer's arbitration priority.
    pub fn with_priority(mut self, priority: i32) -> Self {
        self.priority = priority;
        self
    }

    /// Snapshot of all simultaneous active contacts seen by this recognizer (including 3rd, 4th,
    /// and Nth fingers).
    #[inline]
    pub fn tracked_contacts(&self) -> &[ArenaContact] {
        &self.tracked
    }

    /// Number of currently tracked simultaneous contacts.
    #[inline]
    pub fn contact_count(&self) -> usize {
        self.tracked.len()
    }

    /// First channel that activated in the current multi-touch gesture, if any.
    #[inline]
    pub fn dominant_channel(&self) -> Option<GestureChannel> {
        self.dominant
    }

    /// Whether `channel` is currently active (`Began` emitted and not yet `Ended`).
    #[inline]
    pub fn is_channel_active(&self, channel: GestureChannel) -> bool {
        match channel {
            GestureChannel::Pan => matches!(self.pan, PanChan::Active { .. }),
            GestureChannel::Pinch => matches!(self.pinch, PinchChan::Active { .. }),
            GestureChannel::Rotate => matches!(self.rotate, RotateChan::Active { .. }),
        }
    }

    fn any_channel_active(&self) -> bool {
        self.is_channel_active(GestureChannel::Pan)
            || self.is_channel_active(GestureChannel::Pinch)
            || self.is_channel_active(GestureChannel::Rotate)
    }
}

impl ArenaMember for PinchRotateRecognizer {
    fn name(&self) -> &'static str {
        "pinch_rotate"
    }

    fn priority(&self) -> i32 {
        self.priority
    }

    fn on_event(
        &mut self,
        event: &ArenaEvent,
        contacts: &ContactTracker,
        out: &mut Vec<RecognizerOutput>,
    ) -> ArenaDecision {
        let ArenaEvent::Pointer(ev) = *event else {
            return ArenaDecision::Pending;
        };
        self.last_time = ev.time;
        self.tracked.clear();
        self.tracked.extend_from_slice(contacts.contacts());

        match ev.kind {
            ArenaPointerKind::Down => {
                if self.pair.is_none() && contacts.len() >= self.min_contacts {
                    if let Some((a, b)) = contacts.primary_pair() {
                        self.arm_from_pair(a, b);
                    }
                }
                ArenaDecision::Pending
            }
            ArenaPointerKind::Move => {
                let Some((id_a, id_b)) = self.pair else {
                    return ArenaDecision::Pending;
                };
                if ev.contact_id != id_a && ev.contact_id != id_b {
                    // 3rd/4th/Nth contact updated in `self.tracked`; primary pair unchanged.
                    return ArenaDecision::Pending;
                }
                let (Some(a), Some(b)) = (contacts.get(id_a).copied(), contacts.get(id_b).copied())
                else {
                    return ArenaDecision::Pending;
                };
                let was_active = self.any_channel_active();
                let activated = self.step_channels(a, b, contacts.len(), ev.time, out);
                if activated && !was_active && !self.arena_won {
                    ArenaDecision::Accept
                } else {
                    ArenaDecision::Pending
                }
            }
            ArenaPointerKind::Up | ArenaPointerKind::Cancel => {
                let cancelled = ev.kind == ArenaPointerKind::Cancel;
                if let Some((id_a, id_b)) = self.pair {
                    if contacts.len() < self.min_contacts {
                        self.end_active_channels(ev.time, cancelled, contacts.len(), out);
                    } else if ev.contact_id == id_a || ev.contact_id == id_b {
                        // Promote next surviving finger (e.g. 3rd/4th contact) without jumping.
                        if let Some((a, b)) = contacts.primary_pair() {
                            self.reanchor_pair(a, b);
                        }
                    }
                }
                if contacts.is_empty() && !self.arena_won && !self.any_channel_active() {
                    return ArenaDecision::Reject;
                }
                ArenaDecision::Pending
            }
        }
    }

    fn on_resolve(&mut self, resolution: ArenaResolution, out: &mut Vec<RecognizerOutput>) {
        match resolution {
            ArenaResolution::Accepted => {
                self.arena_won = true;
                out.append(&mut self.pending_out);
            }
            ArenaResolution::Rejected => {
                self.pending_out.clear();
                self.pair = None;
                self.dominant = None;
                self.pan = PanChan::Disabled;
                self.pinch = PinchChan::Disabled;
                self.rotate = RotateChan::Disabled;
            }
            ArenaResolution::Cancelled => {
                self.pending_out.clear();
                let last_time = self.last_time;
                if self.arena_won {
                    self.end_active_channels(last_time, true, 0, out);
                } else {
                    self.pair = None;
                    self.dominant = None;
                    self.pan = PanChan::Disabled;
                    self.pinch = PinchChan::Disabled;
                    self.rotate = RotateChan::Disabled;
                }
                self.tracked.clear();
            }
        }
    }

    fn reset(&mut self) {
        self.arena_won = false;
        self.pair = None;
        self.mid = (0.0, 0.0);
        self.last_time = 0.0;
        self.dominant = None;
        self.pan = PanChan::Disabled;
        self.pinch = PinchChan::Disabled;
        self.rotate = RotateChan::Disabled;
        self.tracked.clear();
        self.pending_out.clear();
    }
}
