//! Cross-surface `Tx::scroll_*` forwarding for shared-state popups (#13869).
//!
//! Compiled only on non-`wasm32` targets.

use crate::el::{Commit, ScrollFling};
use crate::runtime::driver::AppDriver;
use crate::runtime::{RuntimeCore, ScrollKeyAnchor, ScrollRequest, ScrollReveal};
use crate::{ScrollSource, Tx};

/// Upper bound on queued unresolved scroll commands waiting for a peer surface or an unmapped
/// shared popup.
#[doc(hidden)]
pub const MAX_PENDING_SHARED_SCROLLS: usize = 128;

/// An explicit `Tx::scroll_*` request that did not match any target in the surface where it was
/// issued, forwarded to peer surfaces in the same shared-popup group without moving focus.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub enum UnresolvedScroll {
    Reveal {
        req: ScrollReveal,
        snaps: bool,
    },
    Bottom {
        key: String,
        animated: bool,
    },
    Page {
        key: String,
        pages: i32,
        source: ScrollSource,
        snaps: bool,
    },
    Offset(ScrollRequest),
    Fling {
        key: String,
        velocity: [f32; 2],
        options: ScrollFling,
        snaps: bool,
    },
    Shift {
        key: String,
        offset_delta: [f32; 2],
        target_delta: [f32; 2],
        defer_clamp: bool,
    },
    Stop(String),
    Release(String),
    Hold {
        viewport: String,
        op: Option<(String, f64)>,
    },
}

/// Appends `item` to `dst`, evicting the oldest entry once [`MAX_PENDING_SHARED_SCROLLS`] is hit.
#[doc(hidden)]
pub fn push_bounded_scroll(dst: &mut Vec<UnresolvedScroll>, item: UnresolvedScroll) {
    if dst.len() >= MAX_PENDING_SHARED_SCROLLS {
        dst.remove(0);
    }
    dst.push(item);
}

#[inline]
fn fling_axes(velocity: [f32; 2]) -> (bool, bool) {
    let vx = if velocity[0].is_finite() { velocity[0] } else { 0.0 };
    let vy = if velocity[1].is_finite() { velocity[1] } else { 0.0 };
    if vx != 0.0 || vy != 0.0 {
        (vx != 0.0, vy != 0.0)
    } else {
        (true, true)
    }
}

#[inline]
fn shift_axes(offset_delta: [f32; 2], target_delta: [f32; 2]) -> (bool, bool) {
    let clean = |v: f32| if v.is_finite() { v } else { 0.0 };
    let has_x = clean(offset_delta[0]) != 0.0 || clean(target_delta[0]) != 0.0;
    let has_y = clean(offset_delta[1]) != 0.0 || clean(target_delta[1]) != 0.0;
    (has_x, has_y)
}

impl RuntimeCore {
    #[inline]
    pub(crate) fn capture_unresolved_shared_scrolls(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        snaps: bool,
    ) {
        if self.kbd.shared_popup.is_some() && tx.cold().is_some_and(|cold| cold.scrolls()) {
            self.capture_unresolved_shared_scrolls_cold(app, tx, snaps);
        }
    }

    fn has_reveal_target(&mut self, r: &ScrollReveal) -> bool {
        self.materialize_deferred_for_reveal(
            r.scope.as_deref(),
            &r.key,
            r.highlight.as_deref(),
        );
        self.resolve_reveal_target(r.scope.as_deref(), &r.key, r.highlight.as_deref())
            .is_some()
            || self.resolve_virtual_row(r.scope.as_deref(), &r.key).is_some()
    }

    fn has_offset_target(&mut self, r: &ScrollRequest) -> bool {
        if r.anchor != ScrollKeyAnchor::None {
            let at = r.y.unwrap_or(0.0);
            if !at.is_finite() {
                return false;
            }
            self.materialize_deferred_for_reveal(None, &r.key, None);
            self.anchor_offset(&r.key, at, r.anchor).is_some()
        } else {
            let (rx, ry) = (r.x.filter(|v| !v.is_nan()), r.y.filter(|v| !v.is_nan()));
            (rx.is_some() || ry.is_some())
                && self.scroll_viewport_on(&r.key, rx.is_some(), ry.is_some()).is_some()
        }
    }

    /// Returns `true` when `req` matches a live scroll viewport or reveal target in this tree.
    #[doc(hidden)]
    pub fn can_resolve_shared_scroll(&mut self, req: &UnresolvedScroll) -> bool {
        match req {
            UnresolvedScroll::Reveal { req, .. } => self.has_reveal_target(req),
            UnresolvedScroll::Bottom { key, .. } | UnresolvedScroll::Page { key, .. } => {
                self.scroll_viewport(key).is_some()
            }
            UnresolvedScroll::Offset(r) => self.has_offset_target(r),
            UnresolvedScroll::Fling { key, velocity, .. } => {
                let (wx, wy) = fling_axes(*velocity);
                self.scroll_viewport_on(key, wx, wy).is_some()
            }
            UnresolvedScroll::Shift { key, offset_delta, target_delta, .. } => {
                let (hx, hy) = shift_axes(*offset_delta, *target_delta);
                (hx || hy) && self.scroll_viewport_on(key, hx, hy).is_some()
            }
            UnresolvedScroll::Stop(key) => self.scroll_viewport_on(key, true, true).is_some(),
            UnresolvedScroll::Release(key) => self.scroll_viewport_on(key, false, true).is_some(),
            UnresolvedScroll::Hold { viewport, .. } => {
                self.scroll_viewport_on(viewport, false, true).is_some()
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn capture_unresolved_shared_scrolls_cold(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        snaps: bool,
    ) {
        let suppressed = self
            .kbd
            .shared_popup
            .as_deref_mut()
            .is_some_and(|sp| std::mem::take(&mut sp.suppress_unresolved_scrolls));
        if suppressed {
            return;
        }
        let Some(cold) = tx.cold.as_deref_mut() else {
            return;
        };

        if self.has_unhydrated_virtual_prefix() {
            for r in &cold.scroll_to {
                if !r.focus_ring {
                    self.hydrate_virtual_prefixes_for_reveal(app, r);
                }
            }
            if !cold.scroll_offsets.is_empty() {
                self.hydrate_virtual_prefixes_for_offsets(app, &cold.scroll_offsets);
            }
        }

        let mut out = Vec::new();

        if !cold.scroll_stops.is_empty() {
            let mut kept = Vec::new();
            for key in std::mem::take(&mut cold.scroll_stops) {
                if self.scroll_viewport_on(&key, true, true).is_some() {
                    kept.push(key);
                } else {
                    out.push(UnresolvedScroll::Stop(key));
                }
            }
            cold.scroll_stops = kept;
        }

        if !cold.scroll_shifts.is_empty() {
            let mut kept = Vec::new();
            for (key, offset_delta, target_delta, defer_clamp) in
                std::mem::take(&mut cold.scroll_shifts)
            {
                let (hx, hy) = shift_axes(offset_delta, target_delta);
                if (!hx && !hy) || self.scroll_viewport_on(&key, hx, hy).is_some() {
                    kept.push((key, offset_delta, target_delta, defer_clamp));
                } else {
                    out.push(UnresolvedScroll::Shift {
                        key,
                        offset_delta,
                        target_delta,
                        defer_clamp,
                    });
                }
            }
            cold.scroll_shifts = kept;
        }

        if !cold.scroll_releases.is_empty() {
            let mut kept = Vec::new();
            for key in std::mem::take(&mut cold.scroll_releases) {
                if self.scroll_viewport_on(&key, false, true).is_some() {
                    kept.push(key);
                } else {
                    out.push(UnresolvedScroll::Release(key));
                }
            }
            cold.scroll_releases = kept;
        }

        if !cold.scroll_to.is_empty() {
            let mut kept = Vec::new();
            for req in std::mem::take(&mut cold.scroll_to) {
                if req.focus_ring || self.has_reveal_target(&req) {
                    kept.push(req);
                } else {
                    out.push(UnresolvedScroll::Reveal { req, snaps });
                }
            }
            cold.scroll_to = kept;
        }

        if !cold.scroll_bottom.is_empty() {
            let mut kept = Vec::new();
            for (key, animated) in std::mem::take(&mut cold.scroll_bottom) {
                if self.scroll_viewport(&key).is_some() {
                    kept.push((key, animated));
                } else {
                    out.push(UnresolvedScroll::Bottom {
                        key,
                        animated: animated && !snaps,
                    });
                }
            }
            cold.scroll_bottom = kept;
        }

        if !cold.scroll_pages.is_empty() {
            let mut kept = Vec::new();
            for (key, pages, source) in std::mem::take(&mut cold.scroll_pages) {
                if self.scroll_viewport(&key).is_some() {
                    kept.push((key, pages, source));
                } else {
                    out.push(UnresolvedScroll::Page { key, pages, source, snaps });
                }
            }
            cold.scroll_pages = kept;
        }

        if !cold.scroll_offsets.is_empty() {
            let mut kept = Vec::new();
            for mut r in std::mem::take(&mut cold.scroll_offsets) {
                let is_noop = if r.anchor != ScrollKeyAnchor::None {
                    !r.y.unwrap_or(0.0).is_finite()
                } else {
                    r.x.filter(|v| !v.is_nan()).is_none()
                        && r.y.filter(|v| !v.is_nan()).is_none()
                };
                if is_noop || self.has_offset_target(&r) {
                    kept.push(r);
                } else {
                    if snaps {
                        r.glide = None;
                    }
                    out.push(UnresolvedScroll::Offset(r));
                }
            }
            cold.scroll_offsets = kept;
        }

        if !cold.scroll_flings.is_empty() {
            let mut kept = Vec::new();
            for (key, velocity, options) in std::mem::take(&mut cold.scroll_flings) {
                let (wx, wy) = fling_axes(velocity);
                if self.scroll_viewport_on(&key, wx, wy).is_some() {
                    kept.push((key, velocity, options));
                } else {
                    out.push(UnresolvedScroll::Fling { key, velocity, options, snaps });
                }
            }
            cold.scroll_flings = kept;
        }

        if !cold.scroll_holds.is_empty() {
            let mut kept = Vec::new();
            for (viewport, op) in std::mem::take(&mut cold.scroll_holds) {
                if self.scroll_viewport_on(&viewport, false, true).is_some() {
                    kept.push((viewport, op));
                } else {
                    out.push(UnresolvedScroll::Hold { viewport, op });
                }
            }
            cold.scroll_holds = kept;
        }

        if !out.is_empty()
            && let Some(sp) = self.kbd.shared_popup.as_deref_mut()
        {
            for item in out {
                push_bounded_scroll(&mut sp.unresolved_scrolls, item);
            }
        }
    }

    /// Takes any unresolved `Tx::scroll_*` requests recorded since the last shared-popup sync.
    #[doc(hidden)]
    pub fn take_unresolved_shared_scrolls(&mut self) -> Vec<UnresolvedScroll> {
        let Some(sp) = self.kbd.shared_popup.as_deref_mut() else {
            return Vec::new();
        };
        std::mem::take(&mut sp.unresolved_scrolls)
    }

    /// Appends forwarded scroll requests into `tx` without bouncing them back to peer surfaces if
    /// their target disappears before `finish_scroll_requests` runs.
    pub(super) fn push_shared_scroll_requests_into(
        &mut self,
        tx: &mut Tx,
        reqs: Vec<UnresolvedScroll>,
    ) {
        if reqs.is_empty() {
            return;
        }
        if let Some(sp) = self.kbd.shared_popup.as_deref_mut() {
            sp.suppress_unresolved_scrolls = true;
        }
        push_scrolls_into_tx(tx, reqs);
    }

    /// Queues forwarded scroll requests onto this `RuntimeCore`'s next frame without bouncing them
    /// back to peer surfaces if they fail to resolve.
    #[doc(hidden)]
    pub fn queue_shared_scroll_requests(&mut self, reqs: Vec<UnresolvedScroll>) {
        if reqs.is_empty() {
            return;
        }
        if let Some(sp) = self.kbd.shared_popup.as_deref_mut() {
            sp.suppress_unresolved_scrolls = true;
        }
        push_scrolls_into_tx(&mut self.frame.pending, reqs);
    }
}

fn push_scrolls_into_tx(tx: &mut Tx, reqs: Vec<UnresolvedScroll>) {
    for item in reqs {
        match item {
            UnresolvedScroll::Reveal { mut req, snaps } => {
                if snaps {
                    req.animated = false;
                    req.glide = None;
                }
                tx.cold_mut().scroll_to.push(req);
            }
            UnresolvedScroll::Bottom { key, animated } => {
                tx.cold_mut().scroll_bottom.push((key, animated));
            }
            UnresolvedScroll::Page { key, pages, source, snaps } => {
                if snaps {
                    tx.commit = Commit::Instant;
                }
                tx.cold_mut().scroll_pages.push((key, pages, source));
            }
            UnresolvedScroll::Offset(req) => {
                tx.cold_mut().scroll_offsets.push(req);
            }
            UnresolvedScroll::Fling { key, velocity, options, snaps } => {
                if snaps {
                    tx.commit = Commit::Instant;
                }
                tx.cold_mut().scroll_flings.push((key, velocity, options));
            }
            UnresolvedScroll::Shift { key, offset_delta, target_delta, defer_clamp } => {
                tx.cold_mut()
                    .scroll_shifts
                    .push((key, offset_delta, target_delta, defer_clamp));
            }
            UnresolvedScroll::Stop(key) => {
                tx.cold_mut().scroll_stops.push(key);
            }
            UnresolvedScroll::Release(key) => {
                tx.cold_mut().scroll_releases.push(key);
            }
            UnresolvedScroll::Hold { viewport, op } => {
                tx.cold_mut().scroll_holds.push((viewport, op));
            }
        }
    }
}
