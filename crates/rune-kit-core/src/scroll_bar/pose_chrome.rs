//! Declarative `PoseOnly` scroll-chrome adapter for certified vertical `ScrollBarStyle`s.
//!
//! Certifies vertical, arrow-free, trough-free native and `ScrollView` overlay pill bars
//! (`ScrollBarStyle::native(...)` and `ScrollBarStyle::scroll_view(...)`, including `.inside()`,
//! `.gutter()`, `.always_visible()`, `.device_pixels(scale)`, `.thumb_only()`,
//! `.track_offset(...)`, `.webkit_parts(...)`, and `.hover_target()`). Styles with end arrows,
//! trough fills/borders, widening hover widths (`from_kit`), `scroll_only` (`menu_scroll`),
//! horizontal/2-axis bars, and user `on_scroll_offset` compositions stay on the normal full-frame
//! observer lane fail-closed.

use std::rc::Rc;

use rune::present::{ScrollChromeDriver, VerticalNativeBarSnapshot, VerticalNativeChromeSpec};

use super::bar::{Bar, track_len_with};
use super::style::{ScrollBarStyle, ShowMode, is_instant_anim};
use super::visibility::{BarState, Glide, Phase};

impl ScrollBarStyle {
    /// Returns `true` when this style belongs to the certified declarative vertical subset
    /// eligible for `PoseOnly` GPU scroll-chrome patching once its opacity/width/tint animations
    /// have settled.
    pub(super) fn is_certified_vertical_native(&self) -> bool {
        let instant_native = self.track.effective_hold().is_zero()
            && is_instant_anim(self.track.enter)
            && is_instant_anim(self.track.leave)
            && self.track.tint == rune::Spring::NONE;
        let scroll_view_pill = matches!(self.track.show, ShowMode::Overlay | ShowMode::Always)
            && self.track.thumb_only
            && (self.width - self.hover_width).abs() <= 1e-4
            && (self.track.area_reveals || self.track.effective_hold().is_zero());
        !self.track.x
            && !self.track.start_edge
            && self.arrows.is_none()
            && self.track.arrow == 0.0
            && self.track_fill.is_none()
            && self.track_hover.is_none()
            && self.track_border.is_none()
            && !self.track.scroll_only
            && (instant_native || scroll_view_pill)
    }
}

struct NativeBarChromeDriver {
    bar: Rc<Bar>,
    overlay: bool,
    horizontal: Option<(Rc<Bar>, bool)>,
}

pub(super) fn driver(bar: Rc<Bar>, overlay: bool) -> Rc<dyn ScrollChromeDriver> {
    Rc::new(NativeBarChromeDriver { bar, overlay, horizontal: None })
}

pub(super) fn paired(bar: Rc<Bar>, overlay: bool, x: Rc<Bar>, x_overlay: bool) -> Rc<dyn ScrollChromeDriver> {
    Rc::new(NativeBarChromeDriver { bar, overlay, horizontal: Some((x, x_overlay)) })
}

impl Bar {
    /// When the pointer catches a moving edge, drag both edges by the
    /// viewport's travel. Returning to the proportional size waits for release.
    pub(super) fn held_pill(&self, prev: rune::ScrollPos, at: rune::ScrollPos, len: f32) -> Option<(f32, f32)> {
        if !self.returning.get() || !self.thumb_pressed() || at.max[1] <= 0.0 { return None; }
        let [_, y, _, h] = self.slot.get();
        let travel = len - self.pill_at(at, len, true).1;
        let moved = (at.offset[1] - prev.offset[1]) * travel / at.max[1];
        Some(((y - self.style().track.arrow + moved).clamp(0.0, (len - h).max(0.0)), h.min(len)))
    }

    /// The viewport is already on a spring. Spend the same fraction of the
    /// remaining track as it spent of the remaining scroll. An anchor correction
    /// can move the viewport back: keep the last edges until it advances again.
    pub(super) fn returning_pill(&self, prev: rune::ScrollPos, mut at: rune::ScrollPos, len: f32, [y, h]: [f32; 2]) -> Option<(f32, f32)> {
        let track = self.style().track;
        if track.x || h <= 0.0 || prev.max[1] <= 0.0 { return None; }
        let remaining = at.max[1] - prev.offset[1];
        let u = if at.offset[1] >= at.max[1] {
            1.0
        } else if remaining > 0.0 {
            ((at.offset[1] - prev.offset[1]) / remaining).clamp(0.0, 1.0)
        } else {
            0.0
        };
        at.offset[1] = at.max[1];
        let (end, height) = self.pill_at(at, len, true);
        // A shorter track may leave no room for the old thumb.
        let size = (h + (height - h) * u).min(len);
        let start = y - track.arrow;
        Some(((start + (end - start) * u).clamp(0.0, (len - size).max(0.0)), size))
    }
}

impl NativeBarChromeDriver {
    fn follow(&self, at: rune::ScrollPos, scrolled: bool, returning: Option<[f32; 2]>) {
        let suppress_glide = scrolled
            || matches!(at.source, rune::ScrollSource::Direct | rune::ScrollSource::Momentum);
        super::visibility::with_glide_suppressed(suppress_glide || returning.is_some(), || {
            if let Some((x, overlay)) = &self.horizontal {
                let mut drawn = at;
                drawn.viewport = at.drawn;
                let (cv, ch) = super::resolve_corners(drawn, &self.bar.style(), &x.style());
                self.bar.follow_with_corner(at, self.overlay, cv, returning);
                x.follow_with_corner(at, *overlay, ch, None);
            } else {
                self.bar.follow_with_corner(at, self.overlay, 0.0, returning);
            }
        });
    }
}

impl ScrollChromeDriver for NativeBarChromeDriver {
    fn on_normal_scroll(&self, at: rune::ScrollPos, scrolled: bool, _instant: bool, _now: f64) {
        self.follow(at, scrolled, None);
    }

    fn on_return_scroll(&self, at: rune::ScrollPos, _instant: bool, _now: f64, drawn: &dyn Fn() -> Option<[f32; 2]>) {
        let [_, y, _, h] = self.bar.slot.get();
        // The length spring may outlive its wall-clock estimate in slow motion.
        // After takeover, each return step snaps the slot to the viewport's pace.
        let start = if self.bar.returning.get() { [y, h] } else { drawn().unwrap_or([y, h]) };
        self.follow(at, false, Some(start));
    }

    fn project_kept_scroll(&self, at: rune::ScrollPos) -> bool {
        self.bar.project_slot(at);
        if let Some((x, _)) = &self.horizontal {
            x.project_slot(at);
        }
        true
    }

    fn snapshot_vertical_native(&self, now: f64) -> Option<VerticalNativeBarSnapshot> {
        let style = self.bar.style.get()?;
        if self.horizontal.is_some() || !style.is_certified_vertical_native() {
            return None;
        }
        if self.bar.corner.get().abs() > 1e-4 || self.bar.pressed() {
            return None;
        }
        let state = self.bar.state.get();
        if state.gliding(now) || self.bar.returning.get() {
            return None;
        }
        let at = self.bar.pos.get();
        let (track_len, shows) = track_len_with(at, &style.track, 0.0);
        let thumb_width = if self.bar.wide() { style.hover_width } else { style.width };
        let settled_thumb = || {
            (self.bar.thumb.get()[2] - thumb_width).abs() <= 1e-3
                && self.bar.fill.get() == self.bar.thumb_fill()
        };
        let settled_visuals = || (self.bar.opacity.get() - 1.0).abs() <= 1e-4 && settled_thumb();
        let visible = match state {
            BarState::NoOverflow if !shows => false,
            BarState::Always { glide: Glide::Idle } if shows && !self.overlay => {
                if !settled_visuals() {
                    return None;
                }
                true
            }
            BarState::Overlay { phase: Phase::Hidden, glide: Glide::Idle }
                if self.overlay && self.bar.opacity.get() <= 1e-4 =>
            {
                if shows && !settled_thumb() {
                    return None;
                }
                false
            }
            BarState::Overlay { phase: Phase::Pulsing { hold_until, .. }, glide: Glide::Idle }
                if shows && self.overlay && now < hold_until =>
            {
                // `Live::pulse(1.0, 0.0, hold)` stores rest `0.0` in `opacity.get()` while the
                // reveal ramp and hold plateau animate `prop::OPACITY`; `chrome.rs` verifies only
                // fade opacity is active and exact 128-byte `thumb` quad parity before arming.
                if !settled_thumb()
                    || (self.bar.opacity.get() > 1e-4 && (self.bar.opacity.get() - 1.0).abs() > 1e-4)
                {
                    return None;
                }
                true
            }
            BarState::Overlay { phase: Phase::Held | Phase::HeldScrolled { .. }, glide: Glide::Idle }
                if shows
                    && self.overlay
                    && (self.bar.revealed()
                        || matches!(state, BarState::Overlay { phase: Phase::HeldScrolled { hold_until }, .. } if now < hold_until)) =>
            {
                // Overlay fade opacity (`200 ms` `CSS_FADE`) and delayed `press-hover` hit gate
                // are handled on `PoseOnly` without blocking arming; only thumb geometry/fill must
                // be settled.
                if !settled_thumb() {
                    return None;
                }
                true
            }
            _ => return None,
        };
        Some(VerticalNativeBarSnapshot {
            spec: VerticalNativeChromeSpec {
                viewport_size: at.viewport,
                max_scroll: at.max,
                strip_width: style.strip(),
                thumb_width,
                widest_width: style.widest(),
                edge_gap: style.track.edge,
                top_offset: style.track.top,
                end_offset: style.track.end,
                inset: style.track.inset,
                min_thumb: style.track.min_thumb_for(track_len),
                clear_border: style.track.border,
                device_pixels: style.track.pixels,
                gutter: style.track.gutter,
                centered: style.track.centered,
                thumb_only: style.track.thumb_only,
                rtl: self.bar.rtl(),
            },
            visible,
            overlay: self.overlay,
        })
    }

    fn vertical_thumb_metrics(&self, _now: f64) -> Option<(f32, f32, f32)> {
        let style = self.bar.style.get()?;
        let (track_len, _) = track_len_with(self.bar.pos.get(), &style.track, self.bar.corner.get());
        Some((style.track.min_thumb_for(track_len), style.track.pixels, style.track.border))
    }

    fn commit_pose_scroll(
        &self,
        mut at: rune::ScrollPos,
        slot_local_rect: [f32; 4],
        thumb_local_rect: [f32; 4],
        overlay: bool,
        now: f64,
    ) {
        at.viewport = at.drawn;
        self.bar.returning.set(false);
        self.bar.pos.set(at);
        self.bar.note_now(now);
        if overlay
            && matches!(
                self.bar.state.get(),
                BarState::Overlay {
                    phase: Phase::Held | Phase::HeldScrolled { .. } | Phase::Pulsing { .. },
                    ..
                }
            )
        {
            let was_pulsing = matches!(
                self.bar.state.get(),
                BarState::Overlay { phase: Phase::Pulsing { .. }, .. }
            );
            let hold_until = now + self.bar.style().track.effective_hold().as_secs_f64();
            self.bar.state.set(BarState::Overlay {
                phase: Phase::HeldScrolled { hold_until },
                glide: Glide::Idle,
            });
            if was_pulsing {
                // Synchronize the underlying live opacity/hit slots with `HeldScrolled` without
                // waking `live_pending`, so subsequent `settled_visuals()` checks see `opacity == 1.0`
                // instead of `Live::pulse`'s rest value `0.0`.
                self.bar.opacity.store_quiet(1.0);
                self.bar.hit.store_quiet(0.019);
                self.bar.hit_gate.set(super::bar::HitGate::Ready);
            }
        }
        self.bar.slot.store_quiet(slot_local_rect);
        self.bar.slot_hit.store_quiet([0.0, 0.0, slot_local_rect[2], slot_local_rect[3]]);
        self.bar.thumb.store_quiet(thumb_local_rect);
    }

    fn post_pose_hold_wake_at(&self, now: f64) -> Option<f64> {
        if !self.overlay || self.bar.revealed() || self.bar.pressed() {
            return None;
        }
        let style = self.bar.style.get()?;
        if style.track.effective_hold().is_zero() {
            return None;
        }
        match self.bar.state.get() {
            BarState::Overlay { phase: Phase::HeldScrolled { hold_until }, .. }
                if hold_until.is_finite() && hold_until > now =>
            {
                Some(hold_until)
            }
            _ => None,
        }
    }

    fn poll_expired_pose_hold(&self, now: f64) -> bool {
        if !self.overlay || self.bar.revealed() || self.bar.pressed() {
            return false;
        }
        if let BarState::Overlay { phase: Phase::HeldScrolled { hold_until }, .. } = self.bar.state.get()
            && now >= hold_until
        {
            self.bar.expire_pose_hold(now);
            return true;
        }
        false
    }
}
