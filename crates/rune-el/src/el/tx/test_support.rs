//! Read-only inspection of what a handler or `poll` asked of a [`Tx`], and [`Tx::at`] for
//! building a `Tx` at a chosen logical clock in standalone unit tests.
//!
//! Enabled via Rune's `test-support` Cargo feature (add it under `[dev-dependencies]` only).

use std::time::Duration;

use super::{FocusAsk, KeyedWakeOp, Shell, Tx, TxCold, WakeKey};
use crate::LiveRegion;

#[inline]
fn cold_slice<'a, T>(tx: &'a Tx, f: impl FnOnce(&'a TxCold) -> &'a [T]) -> &'a [T] {
    tx.cold().map_or(&[], f)
}

impl Tx {
    /// A `Tx` as `poll` gets one at `clock` seconds, for calling an app's `poll` or handlers
    /// directly in a test: [`Tx::clock`] reads `clock`, and [`Tx::wake_at`] / [`Tx::wake_at_key`]
    /// measure from it.
    ///
    /// ```
    /// use std::time::Duration;
    /// use rune::Tx;
    ///
    /// let mut tx = Tx::at(10.0);
    /// tx.wake_at(10.25);
    /// assert_eq!(tx.clock(), 10.0);
    /// assert_eq!(tx.requested().next_wake(), Some(Duration::from_millis(250)));
    /// ```
    pub fn at(clock: f64) -> Tx {
        Tx { clock, ..Tx::default() }
    }

    /// Read-only view of what this handler or `poll` has asked of the runtime so far.
    ///
    /// Calling `requested()` never allocates a cold request buffer on `self`.
    pub fn requested(&self) -> Requested<'_> {
        Requested(self)
    }
}

/// Read-only view of what a handler or `poll` asked of the runtime through its [`Tx`]
/// ([`Tx::requested`]).
///
/// Each accessor reflects how the runtime applies the transaction: the last of [`Tx::instant`],
/// [`Tx::animated`], and [`Tx::settle`] wins for snapping (while `settle` keeps landing running
/// tracks), keyed wakes coalesce last-write-wins per [`WakeKey`], [`Tx::return_focus`] yields to
/// explicit focus or blur, shell actions keep their highest precedence, and empty or
/// [`LiveRegion::Off`] announcements are omitted.
///
/// ```
/// use rune::{FocusKind, LiveRegion, Tx};
///
/// let mut tx = Tx::default();
/// tx.animated();
/// tx.instant();
/// tx.focus("search", true);
/// tx.focus_when_shown("menu", false);
/// tx.announce("Moved", LiveRegion::Polite);
/// let asked = tx.requested();
/// assert!(asked.instant() && !asked.animated());
/// let focus = asked.focus().unwrap();
/// assert_eq!((focus.key, focus.ring, focus.kind), ("menu", false, FocusKind::WhenShown));
/// assert_eq!(asked.announcement(), Some(("Moved", LiveRegion::Polite)));
///
/// let mut tx = Tx::default();
/// tx.settle();
/// tx.animated();
/// assert!(tx.requested().settle() && tx.requested().animated() && !tx.requested().instant());
/// ```
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct Requested<'a>(&'a Tx);

/// A request to scroll a keyed row into view ([`Tx::scroll_into_view`],
/// [`Tx::scroll_into_view_in`], [`Tx::scroll_center`], and kin).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RevealRequest<'a> {
    /// The element keyed `scope` the reveal is confined to, if any.
    pub scope: Option<&'a str>,
    /// The row to reveal.
    pub key: &'a str,
    /// Optional `TextHighlight` key resolved inside `key`'s subtree, if any.
    pub highlight: Option<&'a str>,
    /// Centre the row vertically rather than scroll it just into view.
    pub center: bool,
    /// Skip vertical scrolling when the target is already fully visible inside the viewport.
    pub unless_visible: bool,
    /// Whether this request asked to glide there rather than jump (the runtime still snaps under
    /// [`Tx::instant`] or reduced motion).
    pub animated: bool,
}

/// Which call moved focus ([`Requested::focus`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FocusKind {
    /// [`Tx::focus`].
    Focus,
    /// [`Tx::focus_and_reveal`].
    FocusAndReveal,
    /// [`Tx::focus_when_shown`].
    WhenShown,
    /// [`Tx::focus_when_shown_and_reveal`].
    WhenShownAndReveal,
    /// [`Tx::return_focus`].
    Return,
    /// [`Tx::focus_next_in`].
    NextIn,
    /// [`Tx::focus_previous_in`].
    PreviousIn,
}

/// A request to move focus to a keyed element ([`Requested::focus`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FocusRequest<'a> {
    /// Ancestor key scoping the target, if requested via [`Tx::focus_in`] or [`Tx::focus_when_shown_in`].
    pub scope: Option<&'a str>,
    /// The element focus moves to.
    pub key: &'a str,
    /// Whether its focus ring shows.
    pub ring: bool,
    /// Which call asked.
    pub kind: FocusKind,
}

/// Pending operation for a keyed wake ([`Requested::keyed_wakes`]).
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum KeyedWakeKind {
    /// [`Tx::wake_at_key`] with the normalized non-negative absolute deadline on [`Tx::clock`].
    At(f64),
    /// [`Tx::wake_after_key`] with the duration relative to [`Tx::clock`].
    After(Duration),
    /// [`Tx::wake_at_wall_time_key`] / [`Tx::wake_at_unix_key`] with the target wall-clock time.
    AtWall(crate::time::SystemTime),
    /// [`Tx::cancel_wake`] (or [`Tx::wake_at_key`] with a non-finite deadline).
    Cancel,
}

/// One coalesced keyed wake operation ([`Requested::keyed_wakes`]); the last call per [`WakeKey`]
/// in this transaction wins.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct KeyedWakeRequest {
    /// The wake key targeted by this operation.
    pub key: WakeKey,
    /// The coalesced operation the runtime will apply.
    pub kind: KeyedWakeKind,
}

impl<'a> Requested<'a> {
    /// Every unkeyed wake asked for ([`Tx::wake_after`], and [`Tx::wake_at`] as the time left from
    /// [`Tx::clock`]), in call order.
    pub fn wakes(&self) -> impl Iterator<Item = Duration> + use<'a> {
        self.0.wakes.iter().copied()
    }

    /// Coalesced keyed wake operations ([`Tx::wake_at_key`], [`Tx::wake_after_key`],
    /// [`Tx::cancel_wake`]), in first-seen key order with the last operation per key winning.
    pub fn keyed_wakes(&self) -> impl Iterator<Item = KeyedWakeRequest> + use<'a> {
        cold_slice(self.0, |c| &c.keyed_wakes).iter().map(|w| KeyedWakeRequest {
            key: w.key,
            kind: match w.op {
                KeyedWakeOp::At(due) => KeyedWakeKind::At(due),
                KeyedWakeOp::After(duration) => KeyedWakeKind::After(duration),
                KeyedWakeOp::AtWall(due_ns) => {
                    KeyedWakeKind::AtWall(crate::clock::unix_ns_to_system_time(due_ns))
                }
                KeyedWakeOp::Cancel => KeyedWakeKind::Cancel,
            },
        })
    }

    /// The soonest wake asked for across both unkeyed wakes and arming coalesced keyed wakes.
    /// Cancelled keyed wakes are excluded.
    pub fn next_wake(&self) -> Option<Duration> {
        let clock = self.0.clock;
        let now_wall_ns = self.0.wall_time_ns.unwrap_or_else(|| {
            crate::clock::system_time_to_unix_ns(crate::time::system_now())
        });
        let wall_delay = |due_ns: i128| {
            let rem = due_ns.saturating_sub(now_wall_ns);
            if rem <= 0 {
                Duration::ZERO
            } else {
                let secs = u64::try_from(rem / 1_000_000_000).unwrap_or(31_536_000);
                let sub_ns = (rem % 1_000_000_000) as u32;
                Duration::new(secs.min(31_536_000), if secs >= 31_536_000 { 0 } else { sub_ns })
            }
        };
        let wall_unkeyed = cold_slice(self.0, |c| &c.wall_wakes).iter().map(move |&due_ns| wall_delay(due_ns));
        let keyed = cold_slice(self.0, |c| &c.keyed_wakes).iter().filter_map(move |w| match w.op {
            KeyedWakeOp::After(duration) => Some(duration),
            KeyedWakeOp::At(due) => Tx::wake_delay(due, clock),
            KeyedWakeOp::AtWall(due_ns) => Some(wall_delay(due_ns)),
            KeyedWakeOp::Cancel => None,
        });
        self.wakes().chain(wall_unkeyed).chain(keyed).min()
    }

    /// [`Tx::request_poll`] was called.
    pub fn poll(&self) -> bool {
        self.0.request_poll
    }

    /// This change applies at once ([`Tx::instant`] or [`Tx::settle`], not cleared by a later
    /// [`Tx::animated`]).
    pub fn instant(&self) -> bool {
        self.0.commit.snaps()
    }

    /// This change lands every running track ([`Tx::settle`]).
    pub fn settle(&self) -> bool {
        self.0.commit.lands()
    }

    /// This change animates because [`Tx::animated`] asked, and no later [`Tx::instant`] or
    /// [`Tx::settle`] made it apply at once.
    pub fn animated(&self) -> bool {
        self.0.asked_motion && !self.0.commit.snaps()
    }

    /// [`Tx::live_only`] was called: the change touched nothing the view reads.
    pub fn live_only(&self) -> bool {
        self.0.live_only
    }

    /// [`Tx::local_only`] was called: the change stays local to the active window.
    pub fn local_only(&self) -> bool {
        self.0.local_only
    }

    /// Where focus moves: the last [`Tx::focus`] or [`Tx::focus_when_shown`], else the last
    /// [`Tx::return_focus`] (unless [`Tx::blur`] was called first).
    pub fn focus(&self) -> Option<FocusRequest<'a>> {
        self.0.cold().and_then(|c| c.focus_to.as_ref()).map(|(scope, key, ring, ask)| FocusRequest {
            scope: scope.as_deref(),
            key: key.as_str(),
            ring: *ring,
            kind: match ask {
                FocusAsk::Focus | FocusAsk::FocusPath => FocusKind::Focus,
                FocusAsk::FocusReveal => FocusKind::FocusAndReveal,
                FocusAsk::WhenShown => FocusKind::WhenShown,
                FocusAsk::WhenShownReveal => FocusKind::WhenShownAndReveal,
                FocusAsk::Return => FocusKind::Return,
                FocusAsk::NextIn => FocusKind::NextIn,
                FocusAsk::PreviousIn => FocusKind::PreviousIn,
            },
        })
    }

    /// [`Tx::blur`] was called.
    pub fn blur(&self) -> bool {
        self.0.blur
    }

    /// Rows to scroll into view, in call order.
    pub fn reveals(&self) -> impl Iterator<Item = RevealRequest<'a>> + use<'a> {
        cold_slice(self.0, |c| &c.scroll_to).iter().map(|r| RevealRequest {
            scope: r.scope.as_deref(),
            key: r.key.as_str(),
            highlight: r.highlight.as_deref(),
            center: r.center,
            unless_visible: r.unless_visible,
            animated: r.animated,
        })
    }

    /// Viewports sent to their bottom ([`Tx::scroll_to_bottom`] and
    /// [`Tx::scroll_to_bottom_instant`]), with whether each asked to glide there.
    pub fn scrolls_to_bottom(&self) -> impl Iterator<Item = (&'a str, bool)> + use<'a> {
        cold_slice(self.0, |c| &c.scroll_bottom)
            .iter()
            .map(|(key, animated)| (key.as_str(), *animated))
    }

    /// Highest-precedence window/app action requested ([`Tx::close_window`], [`Tx::quit`],
    /// [`Tx::relaunch`]).
    pub fn shell(&self) -> Option<Shell> {
        self.0.cold().and_then(|c| c.shell)
    }

    /// The window title set ([`Tx::set_title`]); the last call wins.
    pub fn title(&self) -> Option<&'a str> {
        self.0.cold().and_then(|c| c.title.as_deref())
    }

    /// Screen-reader announcements queued in call order ([`Tx::announce`]), excluding empty or
    /// [`LiveRegion::Off`] calls that the runtime discards.
    pub fn announcements(&self) -> impl Iterator<Item = (&'a str, LiveRegion)> + use<'a> {
        cold_slice(self.0, |c| &c.announcements)
            .iter()
            .map(|(text, how)| (text.as_str(), *how))
    }

    /// The most recent screen-reader announcement queued ([`Tx::announce`]), if any.
    pub fn announcement(&self) -> Option<(&'a str, LiveRegion)> {
        self.0
            .cold()
            .and_then(|c| c.announcements.last())
            .map(|(text, how)| (text.as_str(), *how))
    }
}

impl<'a> FocusRequest<'a> {
    #[doc(hidden)]
    pub const fn from_parts(scope: Option<&'a str>, key: &'a str, ring: bool, kind: FocusKind) -> Self {
        Self { scope, key, ring, kind }
    }
}
impl<'a> RevealRequest<'a> {
    #[doc(hidden)]
    pub const fn from_parts(scope: Option<&'a str>, key: &'a str, highlight: Option<&'a str>, center: bool, unless_visible: bool, animated: bool) -> Self {
        Self { scope, key, highlight, center, unless_visible, animated }
    }
}
impl KeyedWakeRequest {
    #[doc(hidden)]
    pub const fn from_parts(key: WakeKey, kind: KeyedWakeKind) -> Self {
        Self { key, kind }
    }
}
