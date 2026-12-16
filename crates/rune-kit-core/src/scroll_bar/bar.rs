//! One scroll bar's kept state, the geometry of its track and thumb, and how the pointer, its
//! viewport and its style move them.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use rune::{Color, Live, PointerEvent, ScrollPos};

#[cfg(doc)]
use super::ScrollBar;
use super::press::BarPress;
use super::reach::{self, Reach, ReachEffect, ReachEvent};
#[cfg(test)]
use super::style::MIN_THUMB;
use super::style::{KEPT, REVEAL, ScrollBarStyle, Track};
use super::visibility::{self, BarState, Event as BarEvent, Follow, Opacity, Phase};
use crate::grip::Grip;

/// Opacity used on armed, unpainted overlay hit strips: well above Rune's `0.001` hit-test
/// threshold (even inside semi-transparent ancestors) while staying at or below `motion_gate`'s
/// `0.02` ink floor so instant hit-gate toggles never register as visible fade snaps.
const HIT_ON: f32 = 0.019;

/// Which end arrow button (if any) the pointer currently hovers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ArrowHit {
    #[default]
    None,
    Start,
    End,
}

/// Whether an overlay bar's pointer press strip is currently interactive, waiting on the
/// hover-reveal dwell delay, or gated off so clicks pass through to underlying controls.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum HitGate {
    #[default]
    Off,
    Pending {
        since: f64,
    },
    Ready,
}

impl HitGate {
    pub(super) fn is_ready(self, delay: f64, now: f64) -> bool {
        match self {
            Self::Off => false,
            Self::Pending { since } => now >= since + delay,
            Self::Ready => true,
        }
    }
}

/// What one scroll bar keeps across rebuilds: where its viewport stands, its visibility state,
/// where the pointer is, and the live rects and opacity that follow them. Kept per
/// `(runtime_id, area_path)` (the wrapper's full tree path) so a rebuild hands the same live
/// sources to the new view without disturbing in-flight pulses, while two panes whose viewports
/// share a local key keep independent bars.
pub(super) struct Bar {
    pub(super) pos: Cell<ScrollPos>,
    /// During a return the visible slot can differ from the proportional thumb.
    pub(super) returning: Cell<bool>,
    pub(super) state: Cell<BarState>,
    /// A press on the thumb, the track or an arrow button, until its release.
    pub(super) press: Cell<Grip<BarPress>>,
    /// Where the pointer stands against the edge, where it reveals an overlay bar, and the thumb.
    pub(super) reach: Cell<Reach>,
    /// Which end arrow button (if any) the pointer hovers while the bar is shown.
    pub(super) arrow_hover: Cell<ArrowHit>,
    /// The pointer is over the track strip while the bar is shown.
    pub(super) over_track: Cell<bool>,
    /// The pointer is over the bar's own area (kept while content fits, so an area-revealed bar
    /// shows as soon as the content overflows, as CSS `:hover::-webkit-scrollbar-thumb` does).
    pub(super) inside: Cell<bool>,
    /// The pointer is over the element marked [`ScrollBar::scroll_bar_hover`].
    pub(super) target: Cell<bool>,
    /// Room reserved at the far end of the track when a perpendicular bar shows on the same
    /// [`El::scroll_xy`] viewport so the two tracks leave the bottom-end corner clear.
    pub(super) corner: Cell<f32>,
    /// The style the last view built the bar with; `None` until the first.
    pub(super) style: Cell<Option<ScrollBarStyle>>,
    pub(super) last_now: Cell<f64>,
    /// Interactivity state mirrored to `hit` (immediate/pulsed) and `hover_hit` (delayed).
    pub(super) hit_gate: Cell<HitGate>,
    pub(super) track: Live<[f32; 4]>,
    /// Local `[0, 0, w, h]` matching `track` for gated overlay press-strip hit elements.
    pub(super) hit_rect: Live<[f32; 4]>,
    /// Where the thumb runs on the track, as wide as it gets. It glides with the thumb's length,
    /// on the same spring, so the thumb stays in it.
    pub(super) slot: Live<[f32; 4]>,
    /// Local `[0, 0, w, h]` matching `slot` for gated `thumb_only` overlay hit elements.
    pub(super) slot_hit: Live<[f32; 4]>,
    /// The thumb drawn in its slot, against the slot's right edge (or centred in it).
    pub(super) thumb: Live<[f32; 4]>,
    pub(super) fill: Live<Color>,
    pub(super) track_fill: Live<Color>,
    pub(super) track_border: Live<Color>,
    pub(super) opacity: Live<f32>,
    /// Live opacity gate for immediate/scroll-pulsed overlay hits (snaps off as fade-out starts).
    pub(super) hit: Live<f32>,
    /// Live opacity gate for hover-revealed overlay hits (arms after `reveal_hit_delay`).
    pub(super) hover_hit: Live<f32>,
    pub(super) arrow_start: Live<[f32; 4]>,
    pub(super) arrow_end: Live<[f32; 4]>,
    pub(super) arrow_start_fill: Live<Color>,
    pub(super) arrow_end_fill: Live<Color>,
    pub(super) arrow_start_ink: Live<Color>,
    pub(super) arrow_end_ink: Live<Color>,
}

#[derive(Default)]
pub(super) struct BarMap(pub(super) HashMap<String, Rc<Bar>>);

pub(super) fn bar_map() -> Rc<RefCell<BarMap>> {
    rune::runtime_slot(BarMap::default, None)
}

pub(super) fn kept(area_path: &str) -> Rc<Bar> {
    let slot = bar_map();
    let mut guard = slot.borrow_mut();
    let bars = &mut guard.0;
    // Every build and pointer move looks its bar up: a hit borrows `area_path` and never
    // allocates a key.
    if let Some(hit) = bars.get(area_path) {
        return Rc::clone(hit);
    }
    if bars.len() >= KEPT {
        bars.retain(|_, bar| Rc::strong_count(bar) > 1);
        if bars.len() >= KEPT {
            bars.clear();
        }
    }
    let created = Rc::new(Bar {
        pos: Cell::new(ScrollPos::default()),
        returning: Cell::new(false),
        state: Cell::new(BarState::Uninit),
        press: Cell::new(Grip::Idle),
        reach: Cell::new(Reach::Away),
        arrow_hover: Cell::new(ArrowHit::None),
        over_track: Cell::new(false),
        inside: Cell::new(false),
        target: Cell::new(false),
        corner: Cell::new(0.0),
        style: Cell::new(None),
        last_now: Cell::new(0.0),
        hit_gate: Cell::new(HitGate::Off),
        track: Live::new([0.0; 4]),
        hit_rect: Live::new([0.0; 4]),
        slot: Live::new([0.0; 4]),
        slot_hit: Live::new([0.0; 4]),
        thumb: Live::new([0.0; 4]),
        fill: Live::new(Color::TRANSPARENT),
        track_fill: Live::new(Color::TRANSPARENT),
        track_border: Live::new(Color::TRANSPARENT),
        opacity: Live::new(1.0),
        hit: Live::new(0.0),
        hover_hit: Live::new(0.0),
        arrow_start: Live::new([0.0; 4]),
        arrow_end: Live::new([0.0; 4]),
        arrow_start_fill: Live::new(Color::TRANSPARENT),
        arrow_end_fill: Live::new(Color::TRANSPARENT),
        arrow_start_ink: Live::new(Color::TRANSPARENT),
        arrow_end_ink: Live::new(Color::TRANSPARENT),
    });
    bars.insert(area_path.to_owned(), Rc::clone(&created));
    created
}

/// The thumb's top and length on a track `track` points long, for a viewport scrolled to `at`.
#[cfg(test)]
pub(super) fn thumb(at: ScrollPos, track: f32) -> (f32, f32) {
    thumb_on(at, track, MIN_THUMB)
}

/// [`thumb`] never shorter than `min`.
#[cfg(test)]
pub(super) fn thumb_on(at: ScrollPos, track: f32, min: f32) -> (f32, f32) {
    thumb_along(at, track, min, 1, 0.0)
}

/// [`thumb_on`] along axis `a` (0 sideways, 1 down), in whole device pixels at `px` of them per
/// point ([`ScrollBarStyle::device_pixels`]) when `px` isn't 0.
pub(super) fn thumb_along(at: ScrollPos, track: f32, min: f32, a: usize, px: f32) -> (f32, f32) {
    let g = rune_headless::scroll_bar::thumb_along(at, track, min, a, px);
    (g.offset, g.length)
}

/// The content offset that puts the thumb's top at `top` on the track, clamped to the ends.
#[cfg(test)]
pub(super) fn offset_at(at: ScrollPos, track: f32, top: f32) -> f32 {
    offset_on(at, track, top, MIN_THUMB)
}

/// [`offset_at`] for a thumb never shorter than `min`.
#[cfg(test)]
pub(super) fn offset_on(at: ScrollPos, track: f32, top: f32, min: f32) -> f32 {
    offset_along(at, track, top, min, 1, 0.0)
}

/// [`offset_on`] along axis `a`.
pub(super) fn offset_along(at: ScrollPos, track: f32, top: f32, min: f32, a: usize, px: f32) -> f32 {
    rune_headless::scroll_bar::offset_along(at, track, top, min, a, px)
}

/// The thumb track's length for a viewport at `at` leaving `|corner|` points clear at its far
/// (`corner > 0`) or start (`corner < 0`) end, and whether a bar shows on it at all.
pub(super) fn track_len_with(at: ScrollPos, t: &Track, corner: f32) -> (f32, bool) {
    let (a, c) = (t.along(), corner.abs());
    let len = at.viewport[a] - t.top - 2.0 * t.inset - c - 2.0 * t.arrow;
    rune_headless::scroll_bar::track_length(at.viewport[a], at.max[a], t.top, t.inset, c, t.arrow, t.min_thumb_for(len))
}

/// Signed corner clearance `(vertical, horizontal)` when both bars on an [`El::scroll_xy`]
/// viewport sit inside and overflow: positive shortens the far end; negative shortens the start
/// end when the perpendicular bar sits on its start edge.
pub(super) fn resolve_corners(at: ScrollPos, v: &ScrollBarStyle, h: &ScrollBarStyle) -> (f32, f32) {
    if v.track.gutter || h.track.gutter || !(track_len_with(at, &v.track, 0.0).1 && track_len_with(at, &h.track, 0.0).1) {
        return (0.0, 0.0);
    }
    let cv = (h.strip() + h.track.end - if h.track.start_edge { v.track.top } else { 0.0 }).max(0.0);
    let ch = (v.strip() + v.track.end).max(0.0);
    let (sv, sh) = (if h.track.start_edge { -cv } else { cv }, if v.track.start_edge { -ch } else { ch });
    match (track_len_with(at, &v.track, sv).1, track_len_with(at, &h.track, sh).1) {
        (true, true) => (sv, sh),
        (false, true) => (sv, 0.0),
        (true, false) | (false, false) => (0.0, sh),
    }
}

/// `[x, y, w, h]` for a rect laid out down a vertical bar (`across` from its left, `along` from
/// its top), turned to run sideways on a horizontal one.
pub(super) fn turned(t: &Track, [across, along, thick, long]: [f32; 4]) -> [f32; 4] {
    if t.x { [along, across, long, thick] } else { [across, along, thick, long] }
}

impl Bar {
    pub(super) fn track_len(&self, at: ScrollPos) -> (f32, bool) {
        track_len_with(at, &self.style().track, self.corner.get())
    }

    pub(super) fn wide(&self) -> bool {
        self.reach.get().on_thumb()
            || match self.press.get().get() {
                Some(BarPress::Thumb { .. }) => true,
                Some(BarPress::Pages { .. }) => self.style().track.arrow == 0.0,
                Some(BarPress::Arrow { .. }) | None => false,
            }
    }

    pub(super) fn style(&self) -> ScrollBarStyle {
        self.style.get().unwrap_or_else(|| ScrollBarStyle::neutral(true))
    }

    /// The thumb as wide as the pointer makes it, `h` long, against its slot's outer side (or
    /// centred across its slot for styles such as [`ScrollBarStyle::windows`]).
    pub(super) fn thumb_rect(&self, h: f32) -> [f32; 4] {
        let style = self.style();
        let w = if self.wide() { style.hover_width } else { style.width };
        let (slot, across) = if style.track.thumb_only {
            (style.strip(), if style.track.start_edge { style.track.edge } else { style.strip() - style.track.edge - w })
        } else if style.track.centered {
            (style.widest(), (style.widest() - w) * 0.5)
        } else if style.track.start_edge {
            (style.widest(), 0.0)
        } else {
            (style.widest(), style.widest() - w)
        };
        self.flowed(turned(&style.track, [across, 0.0, w, h]), if style.track.x { h } else { slot })
    }

    /// Whether the viewport runs right to left, which puts its bar on its left and starts a
    /// sideways bar's thumb at the right, as a browser lays out a `dir="rtl"` box's scroll bar
    /// (`scroll-view.css`'s `inset-inline-end`, `scroll-view.tsx`'s mirrored thumb start).
    pub(super) fn rtl(&self) -> bool {
        self.pos.get().direction == rune::Direction::Rtl
    }

    /// `r`, laid out from its parent's left, from its right instead when the viewport runs right
    /// to left: where it's drawn in a parent `within` points wide.
    pub(super) fn flowed(&self, [x, y, w, h]: [f32; 4], within: f32) -> [f32; 4] {
        if self.rtl() { [within - x - w, y, w, h] } else { [x, y, w, h] }
    }

    /// How long the thumb is now.
    pub(super) fn thumb_len(&self) -> f32 {
        self.thumb.get()[3 - usize::from(self.style().track.x)]
    }

    /// The strip's rect beside a viewport at `at`, `len` long.
    pub(super) fn track_rect(&self, at: ScrollPos, len: f32) -> [f32; 4] {
        let style = self.style();
        let t = style.track;
        let a = t.along();
        let from = if t.start_edge {
            if t.gutter { t.end - style.strip() } else { t.end }
        } else {
            let across = at.viewport[1 - a] - t.end;
            if t.gutter { across } else { across - style.strip() }
        };
        let along = t.top + t.inset + (-self.corner.get()).max(0.0);
        self.flowed(turned(&t, [from, along, style.strip(), len]), at.viewport[0])
    }

    pub(super) fn thumb_pressed(&self) -> bool {
        matches!(self.press.get().get(), Some(BarPress::Thumb { .. }))
    }

    pub(super) fn thumb_fill(&self) -> Color {
        let style = self.style();
        if self.thumb_pressed() {
            style.thumb_press.unwrap_or(style.thumb_hover)
        } else if self.wide() {
            style.thumb_hover
        } else {
            style.thumb
        }
    }

    pub(super) fn track_hovered(&self) -> bool {
        self.over_track.get() || self.pressed()
    }

    pub(super) fn track_fill_color(&self) -> Color {
        let style = self.style();
        if self.track_hovered() {
            style.track_hover.or(style.track_fill).unwrap_or(Color::TRANSPARENT)
        } else {
            style.track_fill.unwrap_or(Color::TRANSPARENT)
        }
    }

    pub(super) fn arrow_rects(&self, strip_len: f32, shows: bool) -> ([f32; 4], [f32; 4]) {
        let style = self.style();
        let t = style.track;
        if !shows || t.arrow <= 0.0 {
            return ([0.0; 4], [0.0; 4]);
        }
        let within = if t.x { strip_len } else { style.strip() };
        let start = self.flowed(turned(&t, [0.0, 0.0, style.strip(), t.arrow]), within);
        let end = self.flowed(turned(&t, [0.0, strip_len - t.arrow, style.strip(), t.arrow]), within);
        (start, end)
    }

    pub(super) fn arrow_colors(&self, which: ArrowHit) -> (Color, Color) {
        let Some(a) = self.style().arrows else {
            return (Color::TRANSPARENT, Color::TRANSPARENT);
        };
        let pressed = match (which, self.press.get().get()) {
            (ArrowHit::Start, Some(BarPress::Arrow { toward })) if *toward < 0 => true,
            (ArrowHit::End, Some(BarPress::Arrow { toward })) if *toward > 0 => true,
            _ => false,
        };
        let hovered = self.arrow_hover.get() == which;
        if pressed {
            (a.press, a.ink_press.unwrap_or(a.ink_hover))
        } else if hovered {
            (a.hover, a.ink_hover)
        } else {
            (Color::TRANSPARENT, a.ink)
        }
    }

    /// Widens or narrows the thumb, and changes thumb, track and arrow colours, after the pointer
    /// or a press changed.
    pub(super) fn widen(&self) {
        self.thumb.set(self.thumb_rect(self.thumb_len()));
        self.fill.set(self.thumb_fill());
        self.track_fill.set(self.track_fill_color());
        let (sf, si) = self.arrow_colors(ArrowHit::Start);
        let (ef, ei) = self.arrow_colors(ArrowHit::End);
        self.arrow_start_fill.set(sf);
        self.arrow_start_ink.set(si);
        self.arrow_end_fill.set(ef);
        self.arrow_end_ink.set(ei);
    }

    /// Takes the style and corner clearance a view built the bar with; a change lands at once.
    pub(super) fn restyle_with_corner(&self, style: ScrollBarStyle, corner: f32) {
        let style_same = self.style.replace(Some(style)) == Some(style);
        let corner_same = (self.corner.replace(corner) - corner).abs() < 0.01;
        if style_same && corner_same {
            return;
        }
        self.fill.snap(self.thumb_fill());
        self.track_fill.snap(self.track_fill_color());
        self.track_border.snap(style.track_border.map_or(Color::TRANSPARENT, |(_, c)| c));
        let (sf, si) = self.arrow_colors(ArrowHit::Start);
        let (ef, ei) = self.arrow_colors(ArrowHit::End);
        self.arrow_start_fill.snap(sf);
        self.arrow_start_ink.snap(si);
        self.arrow_end_fill.snap(ef);
        self.arrow_end_ink.snap(ei);
        let at = self.pos.get();
        let (len, shows) = self.track_len(at);
        let strip_len = if shows { len + 2.0 * style.track.arrow } else { 0.0 };
        let track_len = len.max(0.0);
        let (top, h) = style.track.pill(thumb_along(
            at,
            track_len,
            style.track.min_thumb_for(track_len),
            style.track.along(),
            style.track.pixels,
        ));
        let h = if shows { h } else { 0.0 };
        let (start_r, end_r) = self.arrow_rects(strip_len, shows);
        let track_r = self.track_rect(at, strip_len);
        self.track.snap(track_r);
        self.hit_rect.snap([0.0, 0.0, track_r[2], track_r[3]]);
        self.arrow_start.snap(start_r);
        self.arrow_end.snap(end_r);
        let slot_r = self.slot_rect(top, h);
        self.slot.snap(slot_r);
        self.slot_hit.snap([0.0, 0.0, slot_r[2], slot_r[3]]);
        self.thumb.snap(self.thumb_rect(h));
    }

    /// Where a thumb at `top`, `h` long, runs on the track.
    pub(super) fn slot_rect(&self, top: f32, h: f32) -> [f32; 4] {
        let style = self.style();
        let t = style.track;
        let track_len = self.track_len(self.pos.get()).0.max(0.0);
        let within = if t.x { track_len + 2.0 * t.arrow } else { style.strip() };
        let (start, width) = if t.thumb_only {
            (0.0, style.strip())
        } else if t.centered {
            ((style.strip() - style.widest()) * 0.5, style.widest())
        } else if t.start_edge {
            (t.edge, style.widest())
        } else {
            (style.strip() - t.edge - style.widest(), style.widest())
        };
        self.flowed(turned(&t, [start, t.arrow + top, width, h]), within)
    }

    /// An overlay bar stays up while the thumb is held or the pointer is at its edge.
    pub(super) fn hold(&self) {
        self.visibility(BarEvent::Hold);
    }

    /// Once neither holds it, an overlay bar fades out after [`HOLD`] (the look's own). One the
    /// whole area reveals fades as the pointer leaves, as a ScrollView's thumb does.
    pub(super) fn let_go(&self) {
        let t = self.style().track;
        self.visibility(BarEvent::LetGo {
            pressed: self.pressed(),
            revealed: self.revealed(),
            area_reveals: t.area_reveals,
            now: self.last_now.get(),
            hold: t.effective_hold(),
            fade_tail: t.fade_tail(),
        });
    }

    /// Steps what the bar shows, carrying out the step's effects: says whether the thumb glides
    /// to its new length, and whether a glide it was in was cut.
    pub(super) fn visibility(&self, event: BarEvent) -> (bool, bool) {
        let prev = self.state.get();
        let mut state = prev;
        let effects = visibility::step(&mut state, event);
        self.state.set(state);
        let (mut glides, mut cut) = (false, false);
        let mut opacity_change = None;
        for effect in effects {
            match effect {
                visibility::Effect::Glide { glides: g, cut: c } => (glides, cut) = (g, c),
                visibility::Effect::Opacity(change) => {
                    self.fade(change);
                    opacity_change = Some(change);
                }
            }
        }
        if let Some(change) = opacity_change {
            self.sync_hit(prev, state, event, change);
        }
        (glides, cut)
    }

    /// Synchronises overlay hit-test gates with the visibility state machine so faded-out bars,
    /// fade-out tails past `hold`, and un-settled edge-hover reveals pass presses straight through
    /// to underlying controls while visible bars remain draggable and pageable.
    fn sync_hit(&self, prev: BarState, next: BarState, event: BarEvent, opacity: Opacity) {
        let now = self.last_now.get();
        let delay = f64::from(self.style().reveal_hit_delay());
        let from_scroll = matches!(event, BarEvent::Follow(f) if f.scrolled && !f.instant);
        let from_let_go = matches!(event, BarEvent::LetGo { .. });
        let ready = match prev {
            BarState::Always { .. } => true,
            BarState::Overlay { phase: Phase::Pulsing { hold_until, .. }, .. } => {
                self.hit_gate.get() == HitGate::Ready && now < hold_until
            }
            BarState::Overlay { phase: Phase::Held | Phase::HeldScrolled { .. }, .. } => {
                self.hit_gate.get().is_ready(delay, now)
            }
            BarState::Overlay { phase: Phase::Hidden, .. } | BarState::NoOverflow | BarState::Uninit => false,
        };
        match next {
            BarState::Uninit | BarState::NoOverflow | BarState::Overlay { phase: Phase::Hidden, .. } => {
                self.hit_gate.set(HitGate::Off);
                self.hit.snap(0.0);
                self.hover_hit.snap(0.0);
            }
            BarState::Always { .. } => {
                self.hit_gate.set(HitGate::Ready);
                self.hit.snap(HIT_ON);
                self.hover_hit.snap(0.0);
            }
            BarState::Overlay { phase: Phase::Pulsing { .. }, .. } => {
                self.hover_hit.snap(0.0);
                let Opacity::Pulse { hold } = opacity else {
                    self.hit_gate.set(HitGate::Off);
                    self.hit.snap(0.0);
                    return;
                };
                if (from_let_go && !ready) || hold.is_zero() {
                    self.hit_gate.set(HitGate::Off);
                    self.hit.snap(0.0);
                } else {
                    self.hit_gate.set(HitGate::Ready);
                    self.hit.pulse(HIT_ON, 0.0, hold);
                }
            }
            BarState::Overlay { phase: Phase::Held | Phase::HeldScrolled { .. }, .. } => {
                if from_scroll || ready || self.pressed() || delay <= 0.0 {
                    let was_hover = matches!(self.hit_gate.get(), HitGate::Pending { .. });
                    self.hit_gate.set(HitGate::Ready);
                    if was_hover && self.pressed() {
                        self.hover_hit.snap(HIT_ON);
                        self.hit.snap(0.0);
                    } else {
                        self.hover_hit.snap(0.0);
                        self.hit.snap(HIT_ON);
                    }
                } else {
                    if !matches!(self.hit_gate.get(), HitGate::Pending { .. }) {
                        self.hit_gate.set(HitGate::Pending { since: now });
                    }
                    self.hit.snap(0.0);
                    self.hover_hit.set(HIT_ON);
                }
            }
        }
    }

    /// Ends an expired unrevealed post-`PoseOnly` overlay scroll hold directly into `Phase::Hidden`
    /// and eases opacity to `0.0` via `style.track.leave` without starting a second hold pulse.
    pub(super) fn expire_pose_hold(&self, now: f64) {
        let BarState::Overlay { glide, .. } = self.state.get() else {
            return;
        };
        self.note_now(now);
        self.state.set(BarState::Overlay { phase: Phase::Hidden, glide });
        self.hit_gate.set(HitGate::Off);
        self.hit.snap(0.0);
        self.hover_hit.snap(0.0);
        self.fade(Opacity::Set(0.0));
    }

    /// Sets the bar's opacity at once, eases it, or pulses it up and back down after a hold.
    pub(super) fn fade(&self, change: Opacity) {
        match change {
            Opacity::Set(o) => {
                self.opacity.set(o);
            }
            Opacity::Snap(o) => {
                self.opacity.snap(o);
            }
            Opacity::Pulse { hold } => {
                self.opacity.pulse(1.0, 0.0, hold);
            }
        }
    }

    /// The pointer at `p` in the bar's area, or gone from it.
    pub(super) fn point(&self, p: Option<PointerEvent>) {
        let at = self.pos.get();
        let style = self.style();
        let t = style.track;
        let (len, shows) = self.track_len(at);
        let strip_len = len + 2.0 * t.arrow;
        let a = t.along();
        // The pointer and viewport in a vertical bar's terms: `across` the bar, `along` it.
        let (w, h_all) = (at.viewport[1 - a], at.viewport[a]);
        let gutter = if t.gutter { style.strip() } else { 0.0 };
        let track = style.strip();
        let (strip_lo, strip_hi) = if t.start_edge {
            let lo_a = if t.gutter { t.end - track } else { t.end };
            (lo_a, lo_a + track)
        } else {
            let hi_a = w + gutter - t.end;
            (hi_a - track, hi_a)
        };
        // Where the strip starts down the viewport.
        let lo = t.top + t.inset + (-self.corner.get()).max(0.0);
        // Measured from the viewport's start edge, its right when it runs right to left.
        let p = p.map(|p| (if self.rtl() { at.viewport[0] - p.x } else { p.x }, p.y));
        let p = p.map(|(x, y)| if t.x { (y, x) } else { (x, y) });
        let track_len = len.max(0.0);
        let (top, h) = thumb_along(at, track_len, t.min_thumb_for(track_len), a, t.pixels);
        let in_strip = |across: f32, along: f32| {
            (strip_lo..=strip_hi).contains(&across) && (lo..=lo + strip_len).contains(&along)
        };
        let hit_arrow = |(across, along): (f32, f32)| -> ArrowHit {
            if t.arrow <= 0.0 || !shows || !in_strip(across, along) {
                return ArrowHit::None;
            }
            let local = along - lo;
            if local < t.arrow {
                ArrowHit::Start
            } else if local > strip_len - t.arrow {
                ArrowHit::End
            } else {
                ArrowHit::None
            }
        };
        let on_thumb = |(across, along): (f32, f32)| {
            in_strip(across, along)
                && hit_arrow((across, along)) == ArrowHit::None
                && (!(t.area_reveals || t.arrow > 0.0 || t.thumb_only || t.scroll_only)
                    || (lo + t.arrow + top..=lo + t.arrow + top + h).contains(&along))
        };
        // A bar its hover target reveals shows here only under the pointer on its thumb, which
        // belongs to the target as a ScrollView's thumb mounted in the target's track does.
        let seen = self.state.get().seen(self.last_now.get());
        let near = shows
            && p.is_some_and(|(across, along)| match (t.targeted || t.scroll_only, t.area_reveals) {
                // A scroll-only thumb holds while the pointer is on it as it shows.
                _ if t.scroll_only => on_thumb((across, along)) && (self.reach.get().near() || seen),
                (true, _) => on_thumb((across, along)),
                (false, true) => {
                    let (a_lo, a_hi) = if t.start_edge && t.gutter { (-gutter, w) } else { (0.0, w + gutter) };
                    (a_lo..=a_hi).contains(&across) && (0.0..=h_all).contains(&along)
                }
                (false, false) => {
                    let near_edge = if t.start_edge {
                        across >= strip_lo && across <= strip_lo + REVEAL.max(track)
                    } else {
                        across >= strip_hi - REVEAL.max(track) && across <= strip_hi
                    };
                    near_edge && (lo..=lo + strip_len).contains(&along)
                }
            });
        let arrow_hover = if near || seen { p.map_or(ArrowHit::None, hit_arrow) } else { ArrowHit::None };
        let on_thumb = p.is_some_and(on_thumb);
        let over_track = shows && (near || seen) && p.is_some_and(|(across, along)| in_strip(across, along));
        // The thumb's width and colours don't decide whether the bar is revealed, so they follow
        // the pointer inside the reveal.
        self.reveal(|| {
            let over_changed = self.step_reach(ReachEvent::Pointed { near, on_thumb });
            let track_changed = self.over_track.replace(over_track) != over_track;
            let arrow_changed = self.arrow_hover.replace(arrow_hover) != arrow_hover;
            if over_changed || track_changed || arrow_changed {
                self.widen();
            }
        });
    }

    /// Shown while the pointer is near its edge, over its hover target, or over an area-revealed
    /// bar's own area.
    pub(super) fn revealed(&self) -> bool {
        let t = self.style().track;
        self.reach.get().near()
            || self.target.get()
            || (self.inside.get() && t.area_reveals && !t.targeted && !t.scroll_only)
    }

    /// Runs `change`, then holds the bar up or lets it go if that showed or hid it.
    pub(super) fn reveal(&self, change: impl FnOnce()) {
        let was = self.revealed();
        change();
        match (was, self.revealed()) {
            (false, true) => self.hold(),
            (true, false) => self.let_go(),
            _ => {}
        }
    }

    /// Keeps `last_now` current on pointer, hover and drag events (not only scroll commits), so
    /// `let_go` checks remaining post-scroll hold against the actual leave time rather than a
    /// stale scroll timestamp.
    pub(super) fn note_now(&self, now: f64) {
        if now > self.last_now.get() {
            self.last_now.set(now);
        }
    }

    /// The pointer entered or left the bar's own area.
    pub(super) fn area_hover(&self, inside: bool) {
        self.reveal(|| {
            self.inside.set(inside);
            if !inside
                && (self.step_reach(ReachEvent::Left)
                    | self.over_track.replace(false)
                    | (self.arrow_hover.replace(ArrowHit::None) != ArrowHit::None))
            {
                self.widen();
            }
        });
    }

    /// Steps where the pointer stands, and says whether the thumb's width and colour follow.
    fn step_reach(&self, event: ReachEvent) -> bool {
        let mut reach = self.reach.get();
        let effects = reach::step(&mut reach, event);
        self.reach.set(reach);
        effects.into_iter().any(|effect| match effect {
            ReachEffect::Widen => true,
        })
    }

    /// The pointer entered or left the element marked [`ScrollBar::scroll_bar_hover`].
    pub(super) fn hover_target(&self, inside: bool) {
        self.reveal(|| self.target.set(inside));
    }

    // A keep moves the same viewport after observers ran. Update geometry without
    // restarting the overlay's hold, hover or visibility transitions.
    pub(super) fn project_slot(&self, mut at: ScrollPos) {
        at.viewport = at.drawn;
        self.pos.set(at);
        // Keeping a row in place changes the offset without any scroll travel.
        // Follow from that offset next frame, preserving both visible edges.
        if self.returning.get() && at.offset[1] < at.max[1] { return; }
        self.returning.set(false);
        let (len, shows) = self.track_len(at);
        let (top, h) = self.pill_at(at, len, shows);
        self.place_slot(top, h, false, false);
    }

    pub(super) fn pill_at(&self, at: ScrollPos, len: f32, shows: bool) -> (f32, f32) {
        let t = self.style().track;
        let track_len = len.max(0.0);
        let (top, h) = t.pill(thumb_along(at, track_len, t.min_thumb_for(track_len), t.along(), t.pixels));
        (top, if shows { h } else { 0.0 })
    }

    /// Follows the viewport to `at`, from its `on_scroll_offset`, at the size it's drawn at, so
    /// the track keeps to it every frame a layout spring resizes it.
    pub(super) fn follow_with_corner(&self, mut at: ScrollPos, overlay: bool, corner: f32, returning: Option<[f32; 2]>) {
        at.viewport = at.drawn;
        let prev_at = self.pos.replace(at);
        let prev_corner = self.corner.replace(corner);
        let (scrolled, instant, now) = rune::scroll_watch_state();
        self.last_now.set(now);
        let style = self.style();
        let t = style.track;
        let (len, shows) = self.track_len(at);
        let strip_len = if shows { len + 2.0 * t.arrow } else { 0.0 };
        let a = t.along();
        let scrolled = scrolled && (prev_at.offset[a] - at.offset[a]).abs() > 0.01;
        let (start_r, end_r) = self.arrow_rects(strip_len, shows);
        let track_r = self.track_rect(at, strip_len);
        self.track.set(track_r);
        self.hit_rect.set([0.0, 0.0, track_r[2], track_r[3]]);
        self.arrow_start.set(start_r);
        self.arrow_end.set(end_r);
        let (top, h) = self.pill_at(at, len, shows);
        let corner_changed = (prev_corner - corner).abs() > 0.5;
        let resized = (prev_at.viewport[a] - at.viewport[a]).abs() > 0.5 || corner_changed;
        let lengthened = !resized && (prev_at.max[a] - at.max[a]).abs() > 0.5;
        let extent_changed = (prev_at.max[a] - at.max[a]).abs() > 0.5 || resized;
        let (glides, cut) = self.visibility(BarEvent::Follow(Follow {
            shows,
            overlay,
            scrolled,
            instant,
            resized,
            lengthened,
            extent_changed,
            pressed: self.pressed(),
            revealed: self.revealed(),
            now,
            hold: t.effective_hold(),
            fade_tail: t.fade_tail(),
        }));
        let carried = returning.and_then(|from| self.returning_pill(prev_at, at, len, from))
            .or_else(|| self.held_pill(prev_at, at, len));
        self.returning.set(shows && carried.is_some());
        if shows && let Some((start, size)) = carried {
            self.place_slot(start, size, false, cut);
        } else {
            self.place_slot(top, h, glides, cut);
        }
    }

    pub(super) fn place_slot(&self, top: f32, h: f32, glides: bool, cut: bool) {
        let slot = self.slot_rect(top, h);
        let to = |live: &Live<[f32; 4]>, rect| if glides { live.set(rect) } else { live.snap(rect) };
        to(&self.slot, slot);
        to(&self.slot_hit, [0.0, 0.0, slot[2], slot[3]]);
        // A scroll leaves the thumb's width alone, so it doesn't cut a widening short.
        if cut || self.thumb_len() != h {
            to(&self.thumb, self.thumb_rect(h));
        }
    }
}
