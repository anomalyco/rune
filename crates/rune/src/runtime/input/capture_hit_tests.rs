//! `Hit` walked against dev's `hit` (inside, outside, cancelled) and `second` fields, with
//! the window's `left` beside them, through `Held` and `PointerState` as the input routes
//! drive them.
use super::*;
use crate::Phase;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DevHit {
    Inside,
    Outside,
    Cancelled,
}

/// A held press's `hit`, `second` and `left` as dev kept and wrote them; calls nothing of
/// `Hit`'s.
#[derive(Clone, Copy, Debug)]
struct Dev {
    hit: DevHit,
    second: bool,
    left: bool,
}

impl Dev {
    fn new(second: bool) -> Dev { Dev { hit: DevHit::Inside, second, left: false } }
    /// `move_pointer`: only a press no scroll cancelled follows the pointer.
    fn moved(&mut self, inside: bool) {
        if self.hit != DevHit::Cancelled {
            self.hit = if inside { DevHit::Inside } else { DevHit::Outside };
        }
    }
    /// `scroll_cancels_press`.
    fn scroll_cancel(&mut self) {
        self.hit = DevHit::Cancelled;
        self.second = false;
    }
    /// `begin_touch_selection_drag` on a text input. Dev left `second` as it was here; it's read
    /// only with `inside()`, which a cancelled press never is, so folding it away changes nothing.
    fn touch_cancel(&mut self) { self.hit = DevHit::Cancelled; }
    fn inside(&self) -> bool { self.hit == DevHit::Inside && !self.left }
}

#[derive(Clone, Copy, Debug)]
enum Ev {
    MoveIn,
    MoveOut,
    ScrollCancel,
    TouchCancel,
    Leave,
    Return,
}

const ALPHABET: [Ev; 6] = [Ev::MoveIn, Ev::MoveOut, Ev::ScrollCancel, Ev::TouchCancel, Ev::Leave, Ev::Return];

fn drag() -> Drag {
    Drag { phase: Phase::Down, x: 0.0, y: 0.0, w: 10.0, h: 10.0, start_x: 0.0, start_y: 0.0, dx: 0.0, dy: 0.0, data: 0.0, data_xy: [0.0; 2], data_rect: [0.0; 4],
        clicks: 1, cancelled: false, escaped: false, rtl: false, touch: false, window: [0.0, 0.0], screen: None, edge: None,
        press_mods: crate::Mods::default(), velocity: [0.0; 2], time: 0.0, telemetry: Default::default() }
}

/// The press as the input routes write it: `move_pointer`'s guarded move, the two cancels,
/// `set_left` for the window.
fn apply(pointer: &mut PointerState, ev: Ev) {
    let moved = |pointer: &mut PointerState, inside: bool| {
        if pointer.press.held().is_some_and(|h| h.hit != Hit::Cancelled)
            && let Some(held) = pointer.press.held_mut()
        {
            held.hit = held.hit.step(HitEvent::Moved { inside });
        }
    };
    match ev {
        Ev::MoveIn => moved(pointer, true),
        Ev::MoveOut => moved(pointer, false),
        Ev::ScrollCancel | Ev::TouchCancel => {
            if let Some(held) = pointer.press.held_mut() { held.hit = held.hit.step(HitEvent::Cancel); }
        }
        Ev::Leave => pointer.set_left(true),
        Ev::Return => pointer.set_left(false),
    }
}

fn apply_dev(dev: &mut Dev, ev: Ev) {
    match ev {
        Ev::MoveIn => dev.moved(true),
        Ev::MoveOut => dev.moved(false),
        Ev::ScrollCancel => dev.scroll_cancel(),
        Ev::TouchCancel => dev.touch_cancel(),
        Ev::Leave => dev.left = true,
        Ev::Return => dev.left = false,
    }
}

/// Everything the routes read of the press: `inside()` (`:active`, the press on release),
/// whether a scroll cancelled it, whether its release pairs as a first click, and whether it is
/// a double press's second.
fn check(pointer: &PointerState, dev: &Dev, seq: &[Ev]) {
    let held = pointer.press_held().expect("still held");
    assert_eq!(held.inside(), dev.inside(), "inside after {seq:?} ({dev:?})");
    assert_eq!(pointer.press_inside(), dev.inside(), "press_inside after {seq:?}");
    assert_eq!(held.hit != Hit::Cancelled, dev.hit != DevHit::Cancelled, "cancelled after {seq:?}");
    assert_eq!(!held.hit.second() && held.inside(), !dev.second && dev.inside(), "pairs as a first click after {seq:?}");
    assert_eq!(held.hit.second() && held.inside(), dev.second && dev.inside(), "double press after {seq:?}");
    assert_eq!(held.left, dev.left, "left after {seq:?}");
}

#[test]
fn a_held_press_s_hit_steps_as_dev_s_hit_and_second_fields_did_on_every_sequence() {
    let mut cases = 0;
    for second in [false, true] {
        fn go(seq: &mut Vec<Ev>, second: bool, cases: &mut usize) {
            *cases += 1;
            let mut pointer = PointerState::new();
            pointer.hold_press(Held::new("p".into(), drag(), PointerButton::Primary, (0.0, 0.0), 0.0, second, None));
            let mut dev = Dev::new(second);
            check(&pointer, &dev, seq);
            for (i, &ev) in seq.iter().enumerate() {
                apply(&mut pointer, ev);
                apply_dev(&mut dev, ev);
                check(&pointer, &dev, &seq[..=i]);
            }
            if seq.len() == 6 { return; }
            for ev in ALPHABET {
                seq.push(ev);
                go(seq, second, cases);
                seq.pop();
            }
        }
        go(&mut Vec::new(), second, &mut cases);
    }
    assert_eq!(cases, 2 * (0..=6u32).map(|n| 6usize.pow(n)).sum::<usize>(), "every sequence walked");
}

#[test]
fn a_cancelled_press_stays_cancelled_and_never_pairs() {
    let hit = Hit::down(true).step(HitEvent::Moved { inside: false }).step(HitEvent::Cancel);
    assert_eq!(hit, Hit::Cancelled);
    assert_eq!(hit.step(HitEvent::Moved { inside: true }), Hit::Cancelled, "moving back on lets nothing through");
    assert!(!hit.inside() && !hit.second());
    assert_eq!(Hit::down(true).step(HitEvent::Moved { inside: false }).step(HitEvent::Moved { inside: true }), Hit::down(true),
        "off and back on keeps the double press");
}
