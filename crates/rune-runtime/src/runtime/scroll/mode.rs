//! What moves a scroll viewport's vertical offset, and the hand latches around it, one frame
//! at a time. One `ScrollMode` carries the motion that is valid with the frame's hand data, and
//! one [`step`] folds a frame's facts into it, so a hand move, the step's derived `scrolling`,
//! the watcher's `by_hand`, a growth stack's `shrink_cut` and its layout end can't sit in
//! combinations that mean nothing.
use super::*;
use crate::machine::Effects;
use super::scroll_wheel::WheelEase;

/// What moves a viewport's vertical offset, one motion at a time, so it can't follow its
/// bottom while it glides, or coast while a glide carries it, with the hand latches that belong
/// to the frame.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum ScrollMode {
    /// At rest where a hand, an app or a glide left it.
    Rest(Hand),
    /// A stick-to-bottom viewport following its content's end.
    Pinned(Hand),
    /// Coasting from a fling, keys or wheel momentum at `v` points a second, decaying.
    Momentum { v: f32, hand: Hand },
    /// Gliding on a spring (`ScrollState::glide_spring`) at `v` points a second.
    /// `direct` is true for hand-driven glides (`Tx::scroll_to_with_hand`).
    Glide { v: f32, to: GlideTo, direct: bool, hand: Hand },
    /// Easing to where a notched mouse wheel sent it (`runtime/scroll/wheel.rs`).
    Wheel { curve: WheelEase, hand: Hand },
}

/// The hand latches a mode carries from frame to frame, whatever moves the offset.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct Hand {
    /// A hand (the wheel, keys, a drag, a touch) or an app's instant jump moved the offset
    /// since the last step. The step clears it.
    #[doc(hidden)] pub direct: bool,
    /// It moved in the last step: a hand, its momentum or a glide (derived there).
    #[doc(hidden)] pub scrolling: bool,
    /// A hand or an app's instant jump moved it since `El::on_scroll_offset` was last told,
    /// across the frame's steps; taken once at the frame's end.
    #[doc(hidden)] pub by_hand: bool,
    /// Highest-priority cause that moved this viewport since `El::on_scroll_offset` was last told,
    /// across the frame's steps; taken once at the frame's end.
    #[doc(hidden)] pub source: crate::ScrollSource,
    /// A hand scrolled while the growth stack moved: no shrink glide until it settles.
    #[doc(hidden)] pub shrink_cut: bool,
    /// The growth stack's layout end while its rows still move (see `ease_to_shrunk_end`).
    #[doc(hidden)] pub laid: Option<f64>,
}

/// Priority rank for combining multiple scroll causes in the same frame:
/// `Direct > Momentum > EdgeReturn > Programmatic > None`.
fn source_rank(source: crate::ScrollSource) -> u8 {
    match source {
        crate::ScrollSource::None => 0,
        crate::ScrollSource::Programmatic => 1,
        crate::ScrollSource::EdgeReturn => 2,
        crate::ScrollSource::Momentum => 3,
        crate::ScrollSource::Direct => 4,
        _ => 0,
    }
}

#[doc(hidden)] pub fn merge_source(current: crate::ScrollSource, next: crate::ScrollSource) -> crate::ScrollSource {
    if source_rank(next) > source_rank(current) { next } else { current }
}

impl Default for ScrollMode {
    fn default() -> Self { ScrollMode::Rest(Hand::default()) }
}

/// Test builds count the mode writes each transition makes, so a landing that changes nothing
/// can be told from one that writes the same mode over itself.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub mod writes {
    use std::cell::Cell;

    rune_core::tls::thread_local! { static COUNT: Cell<usize> = const { Cell::new(0) }; }

    #[doc(hidden)] pub fn note() { COUNT.with(|c| c.set(c.get() + 1)); }

    /// The writes since the last call.
    #[doc(hidden)] pub fn take() -> usize { COUNT.with(|c| c.replace(0)) }
}

#[cfg(any(test, feature = "test-helpers"))]
use writes::note as note_write;

impl ScrollMode {
    /// At rest, with no hand data: a viewport nobody has moved.
    #[doc(hidden)] pub fn rest() -> Self { ScrollMode::Rest(Hand::default()) }

    /// Following its content's end, with no hand data: a stick-to-bottom viewport that opens at
    /// the bottom.
    #[doc(hidden)] pub fn following() -> Self { ScrollMode::Pinned(Hand::default()) }

    /// The hand latches this mode carries.
    #[doc(hidden)] pub fn hand(self) -> Hand {
        match self {
            ScrollMode::Rest(hand) | ScrollMode::Pinned(hand) => hand,
            ScrollMode::Momentum { hand, .. } | ScrollMode::Glide { hand, .. } | ScrollMode::Wheel { hand, .. } => hand,
        }
    }

    fn hand_mut(&mut self) -> &mut Hand {
        match self {
            ScrollMode::Rest(hand) | ScrollMode::Pinned(hand) => hand,
            ScrollMode::Momentum { hand, .. } | ScrollMode::Glide { hand, .. } | ScrollMode::Wheel { hand, .. } => hand,
        }
    }

    /// The same mode at rest, keeping the hand's latches.
    #[doc(hidden)] pub fn to_rest(self) -> Self {
        #[cfg(any(test, feature = "test-helpers"))]
        note_write();
        ScrollMode::Rest(self.hand())
    }

    /// The same mode following its bottom, keeping the hand's latches.
    #[doc(hidden)] pub fn to_pinned(self) -> Self {
        #[cfg(any(test, feature = "test-helpers"))]
        note_write();
        ScrollMode::Pinned(self.hand())
    }

    /// The same mode coasting at `v`, keeping the hand's latches.
    #[doc(hidden)] pub fn to_momentum(self, v: f32) -> Self {
        #[cfg(any(test, feature = "test-helpers"))]
        note_write();
        ScrollMode::Momentum { v, hand: self.hand() }
    }

    /// The same mode gliding programmatically at `v` toward `to`, keeping the hand's latches.
    #[doc(hidden)] pub fn to_glide(self, v: f32, to: GlideTo) -> Self {
        self.to_glide_with(v, to, false)
    }

    /// The same mode gliding at `v` toward `to`, `direct` when driven as a hand scroll
    /// (`Tx::scroll_to_with_hand`), keeping the hand's latches.
    #[doc(hidden)] pub fn to_glide_with(self, v: f32, to: GlideTo, direct: bool) -> Self {
        #[cfg(any(test, feature = "test-helpers"))]
        note_write();
        ScrollMode::Glide { v, to, direct, hand: self.hand() }
    }

    /// The same mode easing on a wheel's `curve`, keeping the hand's latches.
    #[doc(hidden)] pub fn to_wheel(self, curve: WheelEase) -> Self {
        ScrollMode::Wheel { curve, hand: self.hand() }
    }

    /// The wheel's ease, while one runs.
    #[doc(hidden)] pub fn wheel(self) -> Option<WheelEase> {
        match self {
            ScrollMode::Wheel { curve, .. } => Some(curve),
            _ => None,
        }
    }

    /// Its momentum (points a second), 0 unless coasting.
    #[doc(hidden)] pub fn coast(self) -> f32 {
        match self {
            ScrollMode::Momentum { v, .. } => v,
            _ => 0.0,
        }
    }

    /// It follows its content's bottom.
    #[doc(hidden)] pub fn pinned(self) -> bool { matches!(self, ScrollMode::Pinned(_)) }

    /// A programmatic return follows the end as it moves. A wheel, a hand,
    /// a snap or a reveal with an explicitly detached target stays independent.
    #[doc(hidden)] pub fn returning_to_end(self, max: f64) -> bool {
        match self {
            ScrollMode::Glide { direct: false, to: GlideTo::Bottom, .. } => true,
            ScrollMode::Glide { direct: false, to: GlideTo::Offset(y), .. } => y >= max,
            _ => false,
        }
    }

    /// The running glide's speed (points a second), while one runs.
    #[doc(hidden)] pub fn glide(self) -> Option<f32> {
        match self {
            ScrollMode::Glide { v, .. } => Some(v),
            _ => None,
        }
    }
}

/// What a frame did to a viewport.
#[doc(hidden)] pub enum Event {
    /// A hand or an app put the offset where it is.
    Moved,
    /// Record what moved the viewport's offset this frame, keeping the highest-priority source.
    Source(crate::ScrollSource),
    /// A touch holds the viewport (`El::scroll` under a finger).
    Hold,
    /// A touch's coast moved it (`moving`) or came to rest, with its motion `source`.
    Coast { moving: bool, source: crate::ScrollSource },
    /// The viewport was concealed: nothing moved it, whatever a hand had done before.
    Still,
    /// A scroll step began: the growth stack is `moving`, so a hand's scroll cuts the shrink
    /// glide until it settles.
    Growth { moving: bool },
    /// The step's motion is over: derive `scrolling` from `direct` and the coast speeds, grow
    /// the watcher's `by_hand`, and clear `direct`.
    Step { x_v: f32 },
    /// The growth stack's layout end this frame.
    Laid(Option<f64>),
    /// `El::on_scroll_offset` asks for the frame's hand move and scroll source to report.
    Take,
    /// The motion stops, unless the viewport follows its bottom.
    Halt,
    /// The motion comes to rest where it is.
    Rest,
    /// The viewport follows its content's end from here.
    Pin,
    /// The viewport stops following its content's end, where it stands.
    Unpin,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Effect {
    /// `El::on_scroll_offset`'s handler hears of this frame's scroll at the frame's end.
    Tell { by_hand: bool, source: crate::ScrollSource },
}

/// Folds `event` into `mode`, returning what the caller should carry out.
#[doc(hidden)] pub fn step(mode: &mut ScrollMode, event: Event) -> Effects<Effect> {
    match event {
        Event::Moved => mode.hand_mut().direct = true,
        Event::Source(source) => {
            let hand = mode.hand_mut();
            hand.source = merge_source(hand.source, source);
        }
        Event::Hold => {
            let hand = mode.hand_mut();
            hand.scrolling = true;
            hand.by_hand = true;
        }
        Event::Coast { moving, source } => {
            let hand = mode.hand_mut();
            hand.scrolling = moving;
            hand.by_hand |= moving;
            hand.source = merge_source(hand.source, source);
            hand.direct = false;
        }
        Event::Still => mode.hand_mut().scrolling = false,
        Event::Growth { moving } => {
            let coast = mode.coast();
            let hand = mode.hand_mut();
            hand.shrink_cut = moving && (hand.shrink_cut || hand.direct || coast.abs() > 1.0);
        }
        Event::Step { x_v } => {
            let coast = mode.coast();
            let hand = mode.hand_mut();
            hand.scrolling = hand.direct || coast.abs() > 1.0 || x_v.abs() > 1.0;
            hand.by_hand |= hand.scrolling;
            hand.direct = false;
        }
        Event::Laid(laid) => mode.hand_mut().laid = laid,
        Event::Take => {
            let hand = mode.hand_mut();
            let by_hand = std::mem::take(&mut hand.by_hand);
            let source = std::mem::take(&mut hand.source);
            return if by_hand || source != crate::ScrollSource::None {
                Effects::one(Effect::Tell { by_hand, source })
            } else {
                Effects::none()
            };
        }
        Event::Halt => {
            if !mode.pinned() {
                *mode = mode.to_rest();
            }
        }
        Event::Pin => {
            if !mode.pinned() {
                *mode = mode.to_pinned();
            }
        }
        Event::Unpin => {
            if mode.pinned() {
                *mode = mode.to_rest();
            }
        }
        Event::Rest => *mode = mode.to_rest(),
    }
    Effects::none()
}

/// What a frame's horizontal step reads besides the axis: the glide's spring
/// (`ScrollState::glide_spring`, `None` for the default), the frame's time, whether a wheel's
/// ease catches up or lands at once, and the device scale its offset rests on.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct XFrame {
    #[doc(hidden)] pub spring: Option<rune_motion::Spring>,
    #[doc(hidden)] pub dt: f32,
    #[doc(hidden)] pub catch_up: bool,
    #[doc(hidden)] pub scale: f64,
    #[doc(hidden)] pub land_wheel: bool,
    #[doc(hidden)] pub settled: bool,
}

/// What a horizontal step did: whether it keeps moving, the cause to note when it moved the
/// offset, and whether a hand's motion (wheel ease or hand glide) stepped it.
#[doc(hidden)] pub struct XStepped {
    #[doc(hidden)] pub moving: bool,
    #[doc(hidden)] pub source: Option<crate::ScrollSource>,
    #[doc(hidden)] pub by_hand: bool,
}

impl XMotion {
    /// Steps the horizontal `offset` (limit `max`) one frame of this motion, leaving the motion
    /// that carries on.
    #[doc(hidden)] pub fn step(&mut self, offset: &mut f64, max: f64, frame: XFrame) -> XStepped {
        let XFrame { spring, dt, catch_up, scale, land_wheel, settled } = frame;
        let before = *offset;
        let (moving, source, by_hand) = match *self {
            XMotion::Glide { v, aim, direct, snap } => {
                let src = if direct { crate::ScrollSource::Direct } else if snap { crate::ScrollSource::Momentum } else { crate::ScrollSource::Programmatic };
                if settled && snap {
                    *offset = aim.clamp(0.0, max);
                    *self = XMotion::Rest;
                    (false, src, direct)
                } else {
                    let mut glide = Some(v);
                    let spring = spring.unwrap_or(crate::tok::motion::GLIDE);
                    let moving = scroll_offset::glide_axis(spring, offset, &mut glide, aim.min(max), dt);
                    *self = glide.map_or(XMotion::Rest, |v| XMotion::Glide { v, aim, direct, snap });
                    (moving, src, direct)
                }
            }
            XMotion::Momentum(v) if v.abs() > 1.0 => {
                let decay = (-SCROLL_DECAY * dt).exp();
                *offset += f64::from(v * (1.0 - decay) / SCROLL_DECAY);
                let edge = *offset <= 0.0 || *offset >= max;
                *self = if edge { XMotion::Rest } else { XMotion::Momentum(v * decay) };
                (true, crate::ScrollSource::Momentum, false)
            }
            XMotion::Momentum(_) => {
                *self = XMotion::Rest;
                return XStepped { moving: false, source: None, by_hand: false };
            }
            XMotion::Wheel(mut curve) => {
                curve.follow(*offset);
                if curve.target() > max { curve.retarget(max, scale); }
                if land_wheel { curve.advance(f64::INFINITY, false) } else { curve.advance(f64::from(dt), catch_up) }
                let done = curve.done();
                *offset = if done {
                    scroll_wheel::on_grid_or_end(curve.value(), max, scale)
                } else {
                    curve.value().clamp(0.0, max)
                };
                curve.applied(*offset);
                *self = if done { XMotion::Rest } else { XMotion::Wheel(curve) };
                (!done, crate::ScrollSource::Direct, true)
            }
            XMotion::Rest => return XStepped { moving: false, source: None, by_hand: false },
        };
        let source = ((*offset - before).abs() > 1e-6).then_some(source);
        XStepped { moving, source, by_hand }
    }

    /// Steps a `Tx::fling` horizontal coast with touch-parity `TOUCH_END_COAST_VEL` stop cutoff
    /// and elastic rubber-band rebound (`scroll_touch::rebound`).
    #[doc(hidden)] pub fn step_elastic(
        &mut self,
        offset: &mut f64,
        max: f64,
        dt: f32,
        allow_rubber: bool,
        instant: bool,
        brake: scroll_fling::CoastBrake,
    ) -> XStepped {
        let v0 = match *self {
            XMotion::Momentum(v) => v,
            _ => 0.0,
        };
        let (next_v, moving, source, _) =
            scroll_fling::step_elastic_coast(offset, v0, max, dt, allow_rubber, instant, brake);
        *self = if next_v != 0.0 {
            XMotion::Momentum(next_v)
        } else {
            XMotion::Rest
        };
        let source = (source != crate::ScrollSource::None).then_some(source);
        XStepped { moving, source, by_hand: false }
    }
}
