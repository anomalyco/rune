//! Pure hosted native-view identity, placement, draw-list, and keyboard focus handoff state
//! machine PODs shared between `rune-el` and `rune`.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::RefCell;
use std::fmt;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};

use rune_motion::NodeId;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Where a hosted `NativeView` composites relative to Rune's canvas.
///
/// - [`Self::Above`] (the default, used by `El::native_view`) stacks the hosted container above
///   Rune's canvas.
/// - [`Self::Under`] (used by `El::native_view_under` on targets where
///   `NativeView::under_supported` is `true`) stacks the hosted container beneath Rune's canvas
///   and punches a transparent hole at the element's paint position so Rune's UI, overlays, and
///   glass composite cleanly over it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NativeViewPlacement {
    /// Hosted above Rune's canvas (default).
    #[default]
    Above,
    /// Hosted beneath Rune's canvas so Rune's UI and glass draw over it.
    Under,
}

/// Stable process-unique identifier for a `NativeView` slot.
///
/// Every clone of a `NativeView` shares the same [`NativeViewId`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NativeViewId(u64);

impl NativeViewId {
    /// Allocates the next non-zero process-unique native-view identifier.
    #[doc(hidden)]
    #[inline]
    pub fn next() -> Self {
        Self(NEXT_ID.fetch_add(1, Ordering::Relaxed))
    }

    #[inline]
    pub(crate) const fn from_u64(raw: u64) -> Self {
        Self(raw)
    }

    /// Raw numeric identifier (always non-zero).
    #[inline]
    pub const fn get(self) -> u64 {
        self.0
    }

    #[doc(hidden)]
    #[inline]
    pub const fn from_raw(raw: u64) -> Option<Self> {
        if raw == 0 { None } else { Some(Self(raw)) }
    }
}

/// Direction of keyboard traversal when entering or leaving a hosted `NativeView`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FocusDir {
    /// Forward traversal (`Tab` or programmatic `Tx::focus`): focus the first valid key view.
    #[default]
    Forward,
    /// Backward traversal (`Shift+Tab`): focus the last valid key view.
    Backward,
}

impl FocusDir {
    #[inline]
    pub const fn from_back(back: bool) -> Self {
        if back { Self::Backward } else { Self::Forward }
    }

    #[inline]
    pub const fn is_backward(self) -> bool {
        matches!(self, Self::Backward)
    }
}

/// Logical owner of the window's platform first responder across Rune and hosted native views.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyboardOwner {
    /// Rune's main content view (`WinitView` on macOS, `RuneView` on iOS) holds the keyboard.
    #[default]
    Rune,
    /// A hosted `NativeView` slot has been requested to take the platform keyboard
    /// (`confirmed: false`) or has confirmed it holds first responder (`confirmed: true`).
    Hosted { view: NativeViewId, confirmed: bool },
}

/// Deferred platform first-responder command emitted by Rune and executed on the next run-loop
/// turn after the frame unwinds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResponderCommand {
    /// Give platform first responder to `view`'s first (`Forward`) or last (`Backward`) valid key
    /// view inside its host container.
    Enter {
        view: NativeViewId,
        dir: FocusDir,
        seq: u64,
    },
    /// Restore platform first responder to Rune's main content view when it currently resides in
    /// `view` (or any hosted container when `view` is `None`) or fell back to the window after a
    /// hide/detach.
    Reclaim { view: Option<NativeViewId> },
}

/// Inbound focus notification sent from a hosted platform view back to Rune's runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlatformFocusEvent {
    /// The hosted view accepted first responder for `Enter { view, seq, .. }`.
    Entered { view: NativeViewId, seq: u64 },
    /// The hosted view declined first responder for `Enter { view, seq, .. }` (no focusable
    /// subviews, hidden, or detached); platform restored first responder to Rune.
    Refused { view: NativeViewId, seq: u64 },
    /// The user clicked (or app code moved first responder) directly into a subview of `view`
    /// without Rune initiating `Enter`.
    ClickedIn { view: NativeViewId },
    /// The user tabbed past the last key view (`Forward`) or Shift+Tabbed before the first key
    /// view (`Backward`) inside `view`.
    TabbedOut { view: NativeViewId, dir: FocusDir },
}

/// Per-window main-thread inbox of [`PlatformFocusEvent`]s produced by AppKit/UIKit callbacks
/// (or `NativeView::tabbed_out`), paired with an optional host wake callback so the event loop
/// drains events promptly.
#[derive(Default)]
pub struct FocusInbox {
    events: RefCell<Vec<PlatformFocusEvent>>,
    wake: RefCell<Option<Rc<dyn Fn()>>>,
}

impl FocusInbox {
    /// Installs or replaces the callback invoked whenever a new event enters the inbox.
    pub fn set_wake(&self, wake: Option<Rc<dyn Fn()>>) {
        *self.wake.borrow_mut() = wake;
    }

    /// Appends `event` and notifies the host wake callback (after releasing the `events` borrow).
    pub fn push(&self, event: PlatformFocusEvent) {
        self.events.borrow_mut().push(event);
        let wake = self.wake.borrow().clone();
        if let Some(wake) = wake {
            wake();
        }
    }

    /// Whether the inbox has no queued events.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.events.borrow().is_empty()
    }

    /// Drains all queued events in FIFO order.
    pub fn take_all(&self) -> Vec<PlatformFocusEvent> {
        let mut events = self.events.borrow_mut();
        if events.is_empty() {
            return Vec::new();
        }
        std::mem::take(&mut *events)
    }
}

/// Per-window keyboard focus handoff state machine stored inside `KeyboardState`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NativeViewFocus {
    owner: KeyboardOwner,
    seq: u64,
    next_entry_dir: FocusDir,
    syncing_from_platform: bool,
    pending: Option<ResponderCommand>,
}

impl NativeViewFocus {
    /// Current keyboard owner.
    #[inline]
    pub const fn owner(&self) -> KeyboardOwner {
        self.owner
    }

    /// Sets the traversal direction for the very next focus entry into a hosted native view.
    #[inline]
    pub fn set_next_entry_dir(&mut self, dir: FocusDir) {
        self.next_entry_dir = dir;
    }

    /// Consumes and resets `next_entry_dir` back to [`FocusDir::Forward`].
    #[inline]
    fn take_next_entry_dir(&mut self) -> FocusDir {
        std::mem::replace(&mut self.next_entry_dir, FocusDir::Forward)
    }

    /// Whether `default_ring_owner` should suppress Rune's default outline ring on `view` because
    /// the hosted platform view has confirmed ownership of the platform keyboard.
    #[inline]
    pub fn suppresses_default_ring(&self, view: NativeViewId) -> bool {
        matches!(self.owner, KeyboardOwner::Hosted { view: cur, confirmed: true } if cur == view)
    }

    /// Takes the latest pending deferred [`ResponderCommand`], leaving `None`.
    #[inline]
    pub fn take_command(&mut self) -> Option<ResponderCommand> {
        self.pending.take()
    }

    /// Marks whether the surrounding `set_focus` call was triggered by an inbound platform
    /// click-in (`ClickedIn`) so `reconcile` does not echo a redundant `Enter` that would
    /// override whichever child subview the user clicked.
    #[inline]
    pub fn set_syncing_from_platform(&mut self, active: bool) {
        self.syncing_from_platform = active;
    }

    #[inline]
    fn next_seq(&mut self) -> u64 {
        self.seq = self.seq.wrapping_add(1);
        self.seq
    }

    /// Reconciles platform keyboard ownership with Rune's newly settled focused element.
    ///
    /// - `focused_view`: the occupied, reachable [`NativeViewId`] on the currently focused node,
    ///   or `None` when focus sits on a normal Rune element, an empty/blocked host, or nowhere.
    /// - `moved`: whether Rune's focus path changed during this transition.
    /// - `keep_entry`: `true` on passive commit re-syncs where focus remained on the same path
    ///   without an explicit `Tx::focus*` request.
    pub fn reconcile(&mut self, focused_view: Option<NativeViewId>, moved: bool, keep_entry: bool) {
        let dir = self.take_next_entry_dir();
        if self.syncing_from_platform {
            return;
        }
        match (self.owner, focused_view) {
            (KeyboardOwner::Hosted { view: cur, .. }, Some(next)) if cur == next => {
                // Same slot kept focus on a passive commit: leave internal subview focus alone.
                let _ = (moved, keep_entry);
            }
            (KeyboardOwner::Rune, Some(next)) => {
                // Enter when focus arrived on this host, or an explicit `Tx::focus` re-targeted
                // it (e.g. after a previous `Refused` once the app populated a focusable child).
                if moved || !keep_entry {
                    let seq = self.next_seq();
                    self.owner = KeyboardOwner::Hosted {
                        view: next,
                        confirmed: false,
                    };
                    self.pending = Some(ResponderCommand::Enter {
                        view: next,
                        dir,
                        seq,
                    });
                }
            }
            (KeyboardOwner::Hosted { .. }, Some(next)) => {
                // Focus moved directly from one hosted slot to another (including slot swap on
                // the same element key/path).
                let seq = self.next_seq();
                self.owner = KeyboardOwner::Hosted {
                    view: next,
                    confirmed: false,
                };
                self.pending = Some(ResponderCommand::Enter {
                    view: next,
                    dir,
                    seq,
                });
            }
            (KeyboardOwner::Hosted { view: old, .. }, None) => {
                let _ = self.next_seq();
                self.owner = KeyboardOwner::Rune;
                self.pending = Some(ResponderCommand::Reclaim { view: Some(old) });
            }
            (KeyboardOwner::Rune, None) => {}
        }
    }

    /// Applies [`PlatformFocusEvent::Entered`]. Returns `true` when confirmation flipped from
    /// unconfirmed to confirmed (so callers repaint if the default focus ring was visible).
    pub fn on_entered(&mut self, view: NativeViewId, seq: u64) -> bool {
        if seq != self.seq {
            return false;
        }
        if let KeyboardOwner::Hosted {
            view: cur,
            confirmed,
        } = &mut self.owner
            && *cur == view
            && !*confirmed
        {
            *confirmed = true;
            return true;
        }
        false
    }

    /// Applies [`PlatformFocusEvent::Refused`]. Returns `true` when the active pending handoff
    /// rolled back to [`KeyboardOwner::Rune`].
    pub fn on_refused(&mut self, view: NativeViewId, seq: u64) -> bool {
        if seq != self.seq {
            return false;
        }
        if matches!(self.owner, KeyboardOwner::Hosted { view: cur, .. } if cur == view) {
            self.owner = KeyboardOwner::Rune;
            return true;
        }
        false
    }

    /// Records an accepted direct click-in into `view`, invalidating any stale in-flight command.
    pub fn on_clicked_in(&mut self, view: NativeViewId) {
        let _ = self.next_seq();
        self.owner = KeyboardOwner::Hosted {
            view,
            confirmed: true,
        };
        self.pending = None;
    }

    /// Whether a `TabbedOut` exit reported by `view` is still current (guards against duplicate
    /// exit notifications or exits racing behind a Rune-side `Tx::focus` / modal open).
    #[inline]
    pub fn accepts_tab_out(&self, view: NativeViewId, focused_view: Option<NativeViewId>) -> bool {
        matches!(self.owner, KeyboardOwner::Hosted { view: cur, .. } if cur == view)
            || focused_view == Some(view)
    }

    /// Re-enters `view` from its start (`Forward`) or end (`Backward`) when it is the sole Tab
    /// stop in the active window or modal scope.
    pub fn request_wrap_self(&mut self, view: NativeViewId, dir: FocusDir) {
        let seq = self.next_seq();
        self.owner = KeyboardOwner::Hosted {
            view,
            confirmed: false,
        };
        self.pending = Some(ResponderCommand::Enter { view, dir, seq });
    }

    /// Requests reclaiming platform first responder back to Rune's main content view.
    pub fn request_reclaim(&mut self, view: Option<NativeViewId>) {
        let _ = self.next_seq();
        self.owner = KeyboardOwner::Rune;
        self.pending = Some(ResponderCommand::Reclaim { view });
    }
}

/// Nearest enclosing rounded clip (`El::clip_rounded` or `El::clip_corners`, inset inside any
/// active border) affecting a hosted [`NativeViewDraw`], in the window's physical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NativeViewRoundedClip {
    /// Clip box `[x, y, width, height]` from the window's top left, in physical pixels.
    pub rect: [f32; 4],
    /// Corner radii `[top_left, top_right, bottom_right, bottom_left]` in physical pixels.
    pub radii: [f32; 4],
}

/// Internal scaling bridge implemented by `rune::Occluder` so [`NativeViewDraw`] lives in
/// `rune-el` while `Occluder` remains in `rune::runtime::elements::occluders`.
#[doc(hidden)]
pub trait OccluderScale: Copy {
    /// Divides physical-pixel coordinates and radii by the clamped backing `scale`.
    fn div_scale(self, scale: f32) -> Self;
}

/// One visible `El::native_view` element as built this frame, in paint order and in the window's
/// physical pixels (divide by the window scale for points via [`Self::points`]).
///
/// Elements that are unmounted, zero-sized, dimmed out (`opacity <= 0.001`), wholly clipped by a
/// scroll view, clipping ancestor, or window edge, or covered by an active `El::modal` are omitted
/// so the platform host hides their container. Elements inside an `El::inert` subtree without a
/// modal remain listed with [`Self::inert`] set to `true` so the container stays visible while
/// ignoring hit tests.
#[derive(Clone)]
#[non_exhaustive]
pub struct NativeViewDraw<O> {
    /// The element's identity, stable across frames while it stays mounted.
    pub id: NodeId,
    /// The hosted `NativeView` slot's unique identity.
    pub view_id: NativeViewId,
    /// Full unclipped element frame `[x, y, width, height]` from the window's top left, in
    /// physical pixels.
    pub rect: [f32; 4],
    /// Visible rectangular clip `[x, y, width, height]` from the window's top left, in physical
    /// pixels, when enclosing clips or the window bounds cut into [`Self::rect`], or `None` when
    /// wholly visible.
    pub clip: Option<[f32; 4]>,
    /// Nearest enclosing rounded clip (`El::clip_rounded` or `El::clip_corners`, inset inside any
    /// active border) whose corner zones intersect this view's visible bounds, in physical pixels,
    /// or `None` when no enclosing rounded clip applies (or all radii are `0.0`).
    pub rounded_clip: Option<NativeViewRoundedClip>,
    /// Corner radius in physical pixels (largest corner), clamped to half the shorter side of
    /// [`Self::rect`].
    pub radius: f32,
    /// Continuous corners (`El::continuous_corners`).
    pub continuous: bool,
    /// Effective opacity in `0.0..=1.0`, ancestors included.
    pub opacity: f32,
    /// Whether this hosted container composites above or beneath Rune's canvas.
    pub placement: NativeViewPlacement,
    /// Inside an `El::inert` subtree or behind a modal when hosted under the canvas: container
    /// stays visible, hit-testing is disabled, and Tab skips it.
    pub inert: bool,
    /// Whether this hosted native view is exempted from system Smart Invert
    /// (`UIView.accessibilityIgnoresInvertColors` on iOS; `true` by default unless opted out via
    /// `El::ignores_invert_colors(false)`).
    pub ignores_invert_colors: bool,
    /// Visible Rune surfaces painted strictly above this hosted view that intersect its visible
    /// bounds (anchored popovers, popup menu fallbacks, `El::help` tooltips, toasts, drag
    /// previews, and higher `paint_order` overlays), in back-to-front paint order and physical
    /// pixels (matching [`Self::rect`] and [`Self::clip`]).
    ///
    /// Empty when nothing is drawn above this view. Platform hosts automatically cut these
    /// regions out of the hosted container's visible and hit-test area, and apps with custom
    /// child-view integration can read them directly via [`Self::occluders_points`].
    pub occluders: Vec<O>,
    /// Type-erased weak handle to the slot so the frame draw list never extends a dropped
    /// `NativeView`'s lifetime.
    #[doc(hidden)]
    pub weak: Weak<dyn Any>,
    /// Start index in `RuntimeCore::instances` of the 3-instance `BlendMode::DstOut` hole punch
    /// emitted for a root-pass [`NativeViewPlacement::Under`] draw, used to neutralize earlier
    /// duplicate punches when the same slot mounts again later in the same frame.
    #[doc(hidden)]
    pub punch_at: Option<usize>,
}

impl<O> NativeViewDraw<O> {
    /// Internal constructor used by `rune` so `NativeViewDraw` can stay `#[non_exhaustive]` across
    /// the `rune-el` / `rune` crate boundary.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub fn from_parts(
        id: NodeId,
        view_id: NativeViewId,
        rect: [f32; 4],
        clip: Option<[f32; 4]>,
        radius: f32,
        continuous: bool,
        opacity: f32,
        placement: NativeViewPlacement,
        inert: bool,
        ignores_invert_colors: bool,
        occluders: Vec<O>,
        weak: Weak<dyn Any>,
        punch_at: Option<usize>,
    ) -> Self {
        Self {
            id,
            view_id,
            rect,
            clip,
            rounded_clip: None,
            radius,
            continuous,
            opacity,
            placement,
            inert,
            ignores_invert_colors,
            occluders,
            weak,
            punch_at,
        }
    }

    /// Attaches an optional enclosing rounded clip to this draw record.
    #[doc(hidden)]
    #[inline]
    pub fn with_rounded_clip(mut self, rounded_clip: Option<NativeViewRoundedClip>) -> Self {
        self.rounded_clip = rounded_clip;
        self
    }

    /// The element's full frame, optional visible clip rect, and corner radius in window points,
    /// given the window backing scale (`Runtime::window_scale`).
    pub fn points(&self, scale: f32) -> ([f64; 4], Option<[f64; 4]>, f64) {
        let s = f64::from(scale.max(1e-3));
        (
            self.rect.map(|v| f64::from(v) / s),
            self.clip.map(|c| c.map(|v| f64::from(v) / s)),
            f64::from(self.radius) / s,
        )
    }

    /// The nearest enclosing rounded clip's `(rect, radii)` in window points, given the window
    /// backing scale (`Runtime::window_scale`), matching [`Self::points`].
    #[inline]
    pub fn rounded_clip_points(&self, scale: f32) -> Option<([f64; 4], [f64; 4])> {
        let rc = self.rounded_clip?;
        let s = f64::from(scale.max(1e-3));
        Some((rc.rect.map(|v| f64::from(v) / s), rc.radii.map(|v| f64::from(v) / s)))
    }
}

impl<O: OccluderScale> NativeViewDraw<O> {
    /// Visible Rune surfaces drawn above this view converted to window points using the window
    /// backing scale (`Runtime::window_scale`).
    pub fn occluders_points(&self, scale: f32) -> Vec<O> {
        let s = scale.max(1e-3);
        self.occluders.iter().map(|occ| occ.div_scale(s)).collect()
    }
}

impl<O: PartialEq> PartialEq for NativeViewDraw<O> {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.view_id == other.view_id
            && self.rect == other.rect
            && self.clip == other.clip
            && self.rounded_clip == other.rounded_clip
            && self.radius == other.radius
            && self.continuous == other.continuous
            && self.opacity == other.opacity
            && self.placement == other.placement
            && self.inert == other.inert
            && self.ignores_invert_colors == other.ignores_invert_colors
            && self.occluders == other.occluders
    }
}

impl<O: fmt::Debug> fmt::Debug for NativeViewDraw<O> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeViewDraw")
            .field("id", &self.id)
            .field("view_id", &self.view_id)
            .field("rect", &self.rect)
            .field("clip", &self.clip)
            .field("rounded_clip", &self.rounded_clip)
            .field("radius", &self.radius)
            .field("continuous", &self.continuous)
            .field("opacity", &self.opacity)
            .field("placement", &self.placement)
            .field("inert", &self.inert)
            .field("ignores_invert_colors", &self.ignores_invert_colors)
            .field("occluders", &self.occluders)
            .finish()
    }
}
