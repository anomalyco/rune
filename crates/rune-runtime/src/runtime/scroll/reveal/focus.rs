//! Focus-reveal glide configuration and launch helpers ([`crate::FocusReveal`]).

use super::*;
use crate::runtime::types::XMotion;

/// Halves a spring curve's duration when retargeting an in-flight glide so held navigation keys
/// (such as a TV remote) keep up with repeated steps instead of trailing behind.
#[inline]
pub(crate) fn retarget_focus_curve(
    curve: scroll_offset::GlideCurve,
    retargeting: bool,
) -> scroll_offset::GlideCurve {
    if !retargeting {
        return curve;
    }
    match curve {
        scroll_offset::GlideCurve::Spring(s) => {
            let half = s.duration * 0.5;
            if half.is_finite() && half > 0.0 {
                scroll_offset::GlideCurve::Spring(s.with_duration(half))
            } else {
                scroll_offset::GlideCurve::Spring(s)
            }
        }
        other => other,
    }
}

/// Resting vertical offset for `st`: the active glide's clamped target, else `st.offset`.
#[inline]
pub(crate) fn glide_base_y(st: &ScrollState, max: f64) -> f64 {
    match st.mode {
        ScrollMode::Glide { to, .. } => {
            scroll_offset::clamp_axis_offset(to.offset().unwrap_or(max), max)
        }
        _ => st.offset,
    }
}

/// Resting horizontal offset for `st`: the active glide's clamped target, else `st.x.offset`.
#[inline]
pub(crate) fn glide_base_x(st: &ScrollState, max: f64) -> f64 {
    match st.x.motion {
        XMotion::Glide { aim, .. } => scroll_offset::clamp_axis_offset(aim, max),
        _ => st.x.offset,
    }
}

/// Active horizontal glide velocity on `st`, if a horizontal glide is in flight.
#[inline]
pub(crate) fn glide_vel_x(st: &ScrollState) -> Option<f32> {
    match st.x.motion {
        XMotion::Glide { v, .. } => Some(v),
        _ => None,
    }
}

/// Launches or retargets a vertical focus-reveal glide from `start` toward `end`, preserving
/// in-flight velocity and halving spring duration when retargeting.
pub(crate) fn launch_focus_glide_y(
    st: &mut ScrollState,
    curve: scroll_offset::GlideCurve,
    start: f64,
    end: f64,
    viewport: f64,
    prev_glide_v: Option<f32>,
    detached: bool,
) {
    let end = scroll_offset::clamp_axis_offset(end, st.max);
    let curve = retarget_focus_curve(curve, prev_glide_v.is_some());
    st.drop_slack_away_from_end(end);
    let before = st.offset;
    let reach = scroll_bottom::GLIDE_REACH * viewport;
    st.offset = if !start.is_finite() {
        end
    } else if reach.is_finite() && reach > 0.0 {
        start.clamp(end - reach, end + reach)
    } else {
        start
    };
    let aim = if detached { GlideTo::OffsetDetached(end) } else { GlideTo::Offset(end) };
    scroll_offset::start_glide_y(st, curve, aim, end, prev_glide_v.unwrap_or(0.0), false);
    st.moved();
    if (st.offset - before).abs() > 1e-6 {
        st.note_source(crate::ScrollSource::Programmatic);
    }
}

/// Launches or retargets a horizontal focus-reveal glide from `start` toward `end`, preserving
/// in-flight velocity and halving spring duration when retargeting.
pub(crate) fn launch_focus_glide_x(
    st: &mut ScrollState,
    curve: scroll_offset::GlideCurve,
    start: f64,
    end: f64,
    viewport: f64,
    prev_glide_v: Option<f32>,
) {
    let end = scroll_offset::clamp_axis_offset(end, st.x.max);
    let curve = retarget_focus_curve(curve, prev_glide_v.is_some());
    let before = st.x.offset;
    let reach = scroll_bottom::GLIDE_REACH * viewport;
    st.x.offset = if !start.is_finite() {
        end
    } else if reach.is_finite() && reach > 0.0 {
        start.clamp(end - reach, end + reach)
    } else {
        start
    };
    scroll_offset::start_glide_x(st, curve, end, end, prev_glide_v.unwrap_or(0.0), false);
    st.moved();
    if (st.x.offset - before).abs() > 1e-6 {
        st.note_source(crate::ScrollSource::Programmatic);
    }
}

impl RuntimeCore {
    /// Default focus-reveal scrolling configuration for this runtime.
    #[inline]
    #[doc(hidden)]
    pub fn focus_reveal(&self) -> crate::FocusReveal {
        self.scroll.focus_reveal
    }

    /// Sets the default focus-reveal scrolling configuration for this runtime.
    #[inline]
    #[doc(hidden)]
    pub fn set_focus_reveal(&mut self, spec: crate::FocusReveal) {
        self.scroll.focus_reveal = spec;
    }

    /// Effective [`FocusReveal`](crate::FocusReveal) for scroll viewport node `i`.
    #[inline]
    pub(crate) fn focus_reveal_for(&self, i: usize) -> crate::FocusReveal {
        self.tree
            .node(i)
            .cold
            .get()
            .and_then(|c| c.rare.get())
            .and_then(|r| r.focus_reveal)
            .unwrap_or(self.scroll.focus_reveal)
    }

    /// Resolved non-instant glide curve for a focus reveal on viewport `i`, or `None` when the
    /// reveal should jump (instant config, `instant` / `Tx::instant`, reduced motion, or settled).
    #[inline]
    pub(crate) fn focus_reveal_curve(
        &self,
        i: usize,
        focus: bool,
        instant: bool,
    ) -> Option<scroll_offset::GlideCurve> {
        if !focus || instant || self.reduced_motion || self.settled {
            return None;
        }
        self.focus_reveal_for(i)
            .glide_curve()
            .and_then(scroll_offset::sanitize_glide_curve)
    }

    /// Resolves the innermost vertical viewport's focus-reveal glide curve for `r`, if any.
    pub(super) fn focus_reveal_y_curve(
        &mut self,
        r: &ScrollReveal,
        exact_virtual: Option<(&str, &str)>,
    ) -> Option<scroll_offset::GlideCurve> {
        self.materialize_deferred_for_reveal(r.scope.as_deref(), &r.key, r.highlight.as_deref());
        let g = self.resolve_reveal_geometry(r, exact_virtual)?;
        self.focus_reveal_curve(g.s_idx, true, false)
    }

    /// Launches the vertical glide after `reveal_row_once` placed the target offset.
    pub(super) fn finish_reveal_y_glide(
        &mut self,
        app: &mut dyn AppDriver,
        r: &ScrollReveal,
        was: Option<super::Was>,
        focus_curve: Option<scroll_offset::GlideCurve>,
        released: &[NodeId],
    ) {
        let Some(super::Was { id, offset: start, glide: v, viewport }) = was else {
            return;
        };
        let Some(st) = self.scroll.scrolls.get_mut(&id) else {
            return;
        };
        if (st.offset - start).abs() <= 0.5 {
            return;
        }
        let hand = if let Some(curve) = focus_curve {
            let end = st.offset;
            launch_focus_glide_y(st, curve, start, end, viewport, v, released.contains(&id));
            false
        } else {
            scroll_offset::launch_reveal_glide(
                st,
                r,
                start,
                viewport,
                v.unwrap_or(0.0),
                released.contains(&id),
            )
        };
        if hand {
            self.scroll_input_begins();
            self.scroll_cancels_press(id);
        }
        let needs_window = if self.has_unhydrated_virtual_prefix() {
            self.virtual_viewport_uncovered()
        } else {
            self.virtual_window_changed()
        };
        if needs_window {
            self.commit_virtual_scroll(app, &Tx { commit: Commit::Instant, ..Tx::default() });
        }
    }

    /// Remaining scroll translation (in window points) of every scroll viewport strictly between
    /// `node` and `stop` along `horizontal` (or vertical) moving from its current offset to its
    /// active glide's resting offset.
    pub(super) fn inner_glide_rest_delta(&self, node: usize, stop: usize, horizontal: bool) -> f64 {
        let next = |i| {
            if horizontal {
                self.scroll_viewport_x(i)
            } else {
                self.scroll_viewport_y(i)
            }
        };
        let mut delta = 0.0_f64;
        let mut cur = next(node);
        while let Some(iv) = cur.filter(|&iv| iv != stop) {
            let id = self.tree.node(iv).id;
            if let Some(st) = self.scroll.scrolls.get(&id) {
                let rem = if horizontal {
                    let max = super::super::snap::clamp_max(st.x.max);
                    let rest = glide_base_x(st, max);
                    let rest_shift = match st.x.flow {
                        crate::el::Flow::Ltr => rest,
                        crate::el::Flow::Rtl => -rest,
                    };
                    rest_shift - st.x.shift()
                } else {
                    let max = super::super::snap::clamp_max(st.max);
                    glide_base_y(st, max) - st.offset
                };
                if rem.is_finite() {
                    delta -= rem;
                }
            }
            cur = next(iv);
        }
        delta
    }
}
