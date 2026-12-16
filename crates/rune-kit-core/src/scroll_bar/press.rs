//! A press on a scroll bar: the thumb dragged, the track paged toward the pointer, or an end
//! arrow stepped line by line, held from the press to its release, or until the release is found
//! lost.

use rune::{Phase, PointerEvent, ScrollPos};

use super::{ARROW_STEP, Bar, PAGE_DELAY, PAGE_EVERY, Track, offset_along, thumb_along};
use crate::grip::Grip;

/// How long the thumb rests before the next move counts as a fine nudge (100 ms).
#[cfg(test)]
pub(super) const NUDGE_REST: f64 = rune_headless::scroll_bar::NUDGE_REST_SECS;

/// What a press on the bar holds: the thumb, caught `grab` points below its top, the track,
/// paging toward the pointer (-1 up/start, 1 down/end), or an end arrow stepping one line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum BarPress {
    Thumb {
        grab: f32,
        /// Raw linear thumb target and clock from the prior timestamp (base for fine nudges).
        prev_to: f32,
        prev_at: f64,
        /// Raw linear thumb target and clock from the latest move along the scroll axis.
        cur_to: f32,
        cur_at: f64,
    },
    Pages { toward: i32 },
    Arrow { toward: i32 },
}

/// Quarter-row steered offset for a continuous thumb drag or fine nudge.
///
/// - When `pitch <= 0.0`, or at exact ends (`0.0` or `max`), returns `to`.
/// - After resting `dt >= 100 ms`, moves by the exact raw delta `to - last_to` from `shown`,
///   preserving any sub-row offset the prior drag left so fine 1 px nudges don't trigger a
///   catch-up jump.
/// - During continuous dragging, steps under `0.5 * pitch` move to `to` linearly; larger steps
///   move `(round(|to - shown| / pitch - 0.25) + 0.25) * pitch` in the drag direction so every
///   step reads as a quarter row forward while staying within half a row of `to`.
pub(super) fn steer_drag(shown: f32, to: f32, last_to: f32, dt: f64, max: f32, pitch: f32) -> f32 {
    rune_headless::scroll_bar::steer_drag(shown, to, last_to, dt, max, pitch)
}

/// Quarter-row steered page step when `0.9 * visible` holds at least one row of `pitch`;
/// `None` falls back to the linear `0.9 * visible` page step.
pub(super) fn page_step(visible: f32, pitch: f32) -> Option<f32> {
    rune_headless::scroll_bar::page_step(visible, pitch)
}

fn scroll_page(target: &str, at: ScrollPos, t: Track, toward: i32, tx: &mut rune::Tx) {
    let a = t.along();
    // Rows under `track_offset(top, ..)` (such as a sticky header) are not in view; page by the
    // visible span below `top` so a page does not jump past unseen rows.
    let visible = (at.viewport[a] - t.top).max(0.0);
    let step = page_step(visible, t.row_pitch)
        .or_else(|| (t.x || t.top > 0.0).then(|| (visible * 0.9).max(1.0)));
    if let Some(step) = step {
        let to = (at.offset[a] + step * toward as f32).clamp(0.0, at.max[a]);
        if t.x {
            tx.scroll_bar_to(target, to, at.offset[1]);
        } else {
            tx.scroll_bar_to(target, at.offset[0], to);
        }
    } else {
        tx.scroll_bar_page(target, toward);
    }
}

fn scroll_step(target: &str, at: ScrollPos, x: bool, toward: i32, tx: &mut rune::Tx) {
    let delta = ARROW_STEP * toward as f32;
    if x {
        let to = (at.offset[0] + delta).clamp(0.0, at.max[0]);
        tx.scroll_bar_to(target, to, at.offset[1]);
    } else {
        let to = (at.offset[1] + delta).clamp(0.0, at.max[1]);
        tx.scroll_bar_to(target, at.offset[0], to);
    }
}

impl Bar {
    /// Whether the thumb or the track is pressed: the thumb is wide and an overlay bar holds.
    pub(super) fn pressed(&self) -> bool {
        self.press.get().is_held()
    }

    /// Runs `step` on the press, keeping what it leaves.
    fn step<R>(&self, step: impl FnOnce(&mut Grip<BarPress>) -> R) -> R {
        let mut press = self.press.get();
        let out = step(&mut press);
        self.press.set(press);
        out
    }

    /// A press ended (or was lost): the thumb narrows and an overlay bar may fade.
    fn released(&self) {
        if self.returning.replace(false) {
            let at = self.pos.get();
            let (len, shows) = self.track_len(at);
            let (top, h) = self.pill_at(at, len, shows);
            self.place_slot(top, h, true, false);
        }
        self.widen();
        self.let_go();
    }

    /// The pointer moved to `p` in the bar's area. A press whose drag never hears the move lost
    /// its release (the bar unmounted, or a modal took the pointer): it ends here.
    pub(super) fn pointer(&self, p: PointerEvent) {
        if self.step(|g| g.pointer([p.window_x, p.window_y])).is_some() {
            self.released();
        }
        self.point(Some(p));
    }

    /// The thumb, track or arrow button pressed, dragged or released; `target` is the viewport's
    /// path, and `jumps` says a track press jumps to the spot rather than paging toward it.
    pub(super) fn drag(&self, target: &str, jumps: bool, d: &mut rune::Drag, tx: &mut rune::Tx) {
        tx.live_only();
        let at = self.pos.get();
        let style = self.style();
        let t = style.track;
        let (len, shows) = self.track_len(at);
        if !shows {
            if self.step(Grip::release).is_some() {
                self.widen();
            }
            return;
        }
        let strip_len = len + 2.0 * t.arrow;
        let a = t.along();
        let min_thumb = t.min_thumb_for(len);
        let (top, h) = thumb_along(at, len, min_thumb, a, t.pixels);
        // Down a vertical bar, or along a horizontal one from its start, its right edge right to
        // left.
        let along = match (t.thumb_only, t.x, self.rtl()) {
            // The hit element is the moving thumb, not the track. Use travel from the press
            // rather than its changing local coordinates. Don't move on down.
            (true, _, _) if d.phase == Phase::Down => { d.data = top; t.arrow + top }
            (true, false, _) => t.arrow + d.data + d.dy,
            (true, true, false) => t.arrow + d.data + d.dx,
            (true, true, true) => t.arrow + d.data - d.dx,
            (false, false, _) => d.y,
            (false, true, false) => d.x,
            (false, true, true) => strip_len - d.x,
        };
        let across = if t.x { d.y } else { d.x };
        let y = along - t.arrow;
        let on_arrow = |toward: i32| {
            t.arrow > 0.0
                && (0.0..=style.strip()).contains(&across)
                && if toward < 0 { (0.0..t.arrow).contains(&along) } else { (strip_len - t.arrow..=strip_len).contains(&along) }
        };
        let now = tx.clock();
        let scroll_to = |to: f32, tx: &mut rune::Tx| {
            if t.x {
                tx.scroll_bar_to(target, to, at.offset[1]);
            } else {
                tx.scroll_bar_to(target, at.offset[0], to);
            }
        };
        match d.phase {
            Phase::Down => {
                let mut jump_to = None;
                let press = if !t.thumb_only && t.arrow > 0.0 && along < t.arrow {
                    BarPress::Arrow { toward: -1 }
                } else if !t.thumb_only && t.arrow > 0.0 && along > strip_len - t.arrow {
                    BarPress::Arrow { toward: 1 }
                } else {
                    // Hit-test the visible slot. Keep the proportional origin for
                    // the drag below so the first point of travel stays one point.
                    let (hit_top, hit_h) = if self.returning.get() {
                        let [_, slot_y, _, slot_h] = self.slot.get();
                        (slot_y - t.arrow, slot_h)
                    } else {
                        (top, h)
                    };
                    let on_thumb = t.thumb_only || (hit_top..=hit_top + hit_h).contains(&y);
                    // Following Chromium (`Scrollbar::MouseDown`), a track press on either axis
                    // pages toward itself (90% of the visible viewport below `track_offset`'s top),
                    // or jumps there under
                    // `system_scroller_jumps` / the platform jump modifier (Shift on Windows and
                    // `ScrollBarStyle::windows`, Option/Alt elsewhere). A press on the thumb holds
                    // it where it was caught; a jump centres it there.
                    let jump_mod = if t.shift_jumps || cfg!(target_os = "windows") {
                        d.press_mods().shift
                    } else {
                        d.press_mods().alt
                    };
                    if !on_thumb && jumps == jump_mod {
                        BarPress::Pages { toward: if y < hit_top { -1 } else { 1 } }
                    } else {
                        let (grab, to) = if on_thumb {
                            let travel = len - h;
                            let exact_top = if at.max[a] > 0.0 && travel > 0.0 {
                                travel * (at.offset[a] / at.max[a]).clamp(0.0, 1.0)
                            } else {
                                top
                            };
                            (y - exact_top, at.offset[a])
                        } else {
                            let grab = h / 2.0;
                            let to = offset_along(at, len, y - grab, min_thumb, a, t.pixels);
                            jump_to = Some(to);
                            (grab, to)
                        };
                        BarPress::Thumb { grab, prev_to: to, prev_at: now, cur_to: to, cur_at: now }
                    }
                };
                self.step(|g| g.press(press, Some(d.window_point())));
                self.hold();
                self.widen();
                match press {
                    BarPress::Pages { toward } => {
                        scroll_page(target, at, t, toward, tx);
                        tx.drag_repeat_after(PAGE_DELAY);
                    }
                    BarPress::Arrow { toward } => {
                        scroll_step(target, at, t.x, toward, tx);
                        tx.drag_repeat_after(PAGE_DELAY);
                    }
                    BarPress::Thumb { .. } => {
                        if let Some(to) = jump_to {
                            scroll_to(to, tx);
                        } else if self.returning.get() {
                            // Stop the spring on down, even if the hand pauses.
                            scroll_to(at.offset[a], tx);
                        }
                    }
                }
            }
            Phase::Up => {
                if self.step(Grip::release).is_some() {
                    self.released();
                }
            }
            Phase::Move => {
                let mut target_offset = None;
                let press = self.step(|g| match g.moved(d.window_point()) {
                    Some(BarPress::Thumb { grab, prev_to, prev_at, cur_to, cur_at }) => {
                        let to = offset_along(at, len, y - *grab, min_thumb, a, t.pixels);
                        if t.row_pitch <= 0.0 {
                            *prev_to = to;
                            *prev_at = now;
                            *cur_to = to;
                            *cur_at = now;
                            target_offset = Some(to);
                        } else if (to - *cur_to).abs() > 1e-6 {
                            if now > *cur_at {
                                *prev_to = *cur_to;
                                *prev_at = *cur_at;
                                *cur_at = now;
                            }
                            *cur_to = to;
                            let dt = now - *prev_at;
                            target_offset = Some(steer_drag(at.offset[a], to, *prev_to, dt, at.max[a], t.row_pitch));
                        }
                        Some(BarPress::Thumb {
                            grab: *grab,
                            prev_to: *prev_to,
                            prev_at: *prev_at,
                            cur_to: *cur_to,
                            cur_at: *cur_at,
                        })
                    }
                    Some(other) => Some(*other),
                    None => None,
                });
                match press {
                    Some(BarPress::Thumb { .. }) => {
                        if let Some(to) = target_offset {
                            scroll_to(to, tx);
                        }
                    }
                    // Paging goes on while held, until the thumb reaches the pointer.
                    Some(BarPress::Pages { toward }) if tx.drag_repeat() => {
                        tx.drag_repeat_after(PAGE_EVERY);
                        if (toward < 0 && y < top) || (toward > 0 && y > top + h) {
                            scroll_page(target, at, t, toward, tx);
                        }
                    }
                    // Line stepping repeats while held over the arrow button.
                    Some(BarPress::Arrow { toward }) if tx.drag_repeat() => {
                        tx.drag_repeat_after(PAGE_EVERY);
                        if on_arrow(toward) {
                            scroll_step(target, at, t.x, toward, tx);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}
