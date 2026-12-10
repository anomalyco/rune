//! Declarative `PoseOnly` scroll-chrome adapter for certified vertical native `ScrollBarStyle`s.
//!
//! Certifies only vertical, arrow-free, trough-free, zero-hold, instant-fade, spring-free native
//! bars (`ScrollBarStyle::native(...)`, including `.inside()`, `.gutter()`, `.always_visible()`,
//! `.device_pixels(scale)`, `.thumb_only()`, `.track_offset(...)`, and `.webkit_parts(...)`).
//! All other styles (arrows, springs, timed holds, animated fades, horizontal or 2-axis bars,
//! hover-targeted bars, and user `on_scroll_offset` compositions) stay on the normal full-frame
//! observer lane fail-closed.

use std::rc::Rc;

use rune::present::{ScrollChromeDriver, VerticalNativeBarSnapshot, VerticalNativeChromeSpec};

use super::bar::{Bar, HitGate, track_len_with};
use super::style::ScrollBarStyle;
use super::visibility::{BarState, Glide, Phase};

impl ScrollBarStyle {
    /// Returns `true` when this style belongs to the certified declarative vertical native subset
    /// eligible for `PoseOnly` GPU scroll-chrome patching.
    pub(super) fn is_certified_vertical_native(&self) -> bool {
        !self.track.x
            && self.arrows.is_none()
            && self.track.arrow == 0.0
            && self.track_fill.is_none()
            && self.track_hover.is_none()
            && self.track_border.is_none()
            && self.track.hold.is_zero()
            && self.track.enter == rune::Anim::INSTANT
            && self.track.leave == rune::Anim::INSTANT
            && self.track.tint == rune::Spring::NONE
            && !self.track.targeted
            && !self.track.scroll_only
    }
}

struct NativeBarChromeDriver {
    bar: Rc<Bar>,
    overlay: bool,
}

pub(super) fn driver(bar: Rc<Bar>, overlay: bool) -> Rc<dyn ScrollChromeDriver> {
    Rc::new(NativeBarChromeDriver { bar, overlay })
}

impl ScrollChromeDriver for NativeBarChromeDriver {
    fn on_normal_scroll(&self, at: rune::ScrollPos, _scrolled: bool, _instant: bool, _now: f64) {
        self.bar.follow_with_corner(at, self.overlay, 0.0);
    }

    fn snapshot_vertical_native(&self, now: f64) -> Option<VerticalNativeBarSnapshot> {
        let style = self.bar.style.get()?;
        if !style.is_certified_vertical_native() {
            return None;
        }
        if self.bar.corner.get().abs() > 1e-4 || self.bar.pressed() {
            return None;
        }
        let state = self.bar.state.get();
        if state.gliding(now) {
            return None;
        }
        let at = self.bar.pos.get();
        let (_, shows) = track_len_with(at, &style.track, 0.0);
        let visible = match state {
            BarState::NoOverflow if !shows => false,
            BarState::Always { glide: Glide::Idle } if shows && !self.overlay => true,
            BarState::Overlay { phase: Phase::Held | Phase::HeldScrolled { .. }, glide: Glide::Idle }
                if shows && self.overlay && self.bar.revealed() =>
            {
                if !style.track.gutter && self.bar.hit_gate.get() != HitGate::Ready {
                    return None;
                }
                true
            }
            _ => return None,
        };
        let thumb_width = if self.bar.wide() { style.hover_width } else { style.width };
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
                min_thumb: style.track.min_thumb,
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

    fn commit_pose_scroll(
        &self,
        mut at: rune::ScrollPos,
        slot_local_rect: [f32; 4],
        thumb_local_rect: [f32; 4],
        overlay: bool,
        now: f64,
    ) {
        at.viewport = at.drawn;
        self.bar.pos.set(at);
        self.bar.note_now(now);
        if overlay && self.bar.revealed() && matches!(self.bar.state.get(), BarState::Overlay { .. }) {
            self.bar
                .state
                .set(BarState::Overlay { phase: Phase::HeldScrolled { hold_until: now }, glide: Glide::Idle });
        }
        self.bar.slot.store_quiet(slot_local_rect);
        self.bar.slot_hit.store_quiet([0.0, 0.0, slot_local_rect[2], slot_local_rect[3]]);
        self.bar.thumb.store_quiet(thumb_local_rect);
    }
}
