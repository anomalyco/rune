//! Declarative scroll-chrome driver adapter connecting native `ScrollBar` instances to
//! `RuntimeCore` without opaque `Fn(ScrollPos)` callbacks.

use std::rc::Rc;

use rune::present::ScrollChromeDriver;

use super::bar::{Bar, track_len_with};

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

    fn vertical_thumb_metrics(&self, _now: f64) -> Option<(f32, f32, f32)> {
        let style = self.bar.style.get()?;
        let (track_len, _) = track_len_with(self.bar.pos.get(), &style.track, self.bar.corner.get());
        Some((style.track.min_thumb_for(track_len), style.track.pixels, style.track.border))
    }

}
