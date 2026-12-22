//! What a drain asks of the window (`WakeWork`) and what a minimize asked for (`Minimize`),
//! each checked against a literal transcription of the fields and branches they replaced: every
//! combination of the facts for the first, every short sequence of events for the second.

use super::minimize::{HiddenPoll, MinimizeEffect, MinimizeEvent, shell_take, step};
use super::{Minimize, WakeFacts, WakeWork};
use crate::Cx;
use crate::el::Tx;
use crate::popup_menu::{PopupAnchor, PopupItem, PopupMenu, Presenter};
use crate::runtime::Runtime;

/// Every sequence of `alphabet` up to `len` long that `allowed` lets be extended, prefixes first.
fn walk<E: Copy>(alphabet: &[E], len: usize, mut allowed: impl FnMut(&[E], E) -> bool, mut run: impl FnMut(&[E])) {
    let mut seq = Vec::new();
    fn go<E: Copy>(alphabet: &[E], len: usize, seq: &mut Vec<E>, allowed: &mut impl FnMut(&[E], E) -> bool, run: &mut impl FnMut(&[E])) {
        run(seq);
        if seq.len() == len { return; }
        for &e in alphabet {
            if !allowed(seq, e) { continue; }
            seq.push(e);
            go(alphabet, len, seq, allowed, run);
            seq.pop();
        }
    }
    go(alphabet, len, &mut seq, &mut allowed, &mut run);
}

/// `drain_frame` and the `match` it filtered, as dev had them: a hidden launcher draws a change
/// into its cached frame, a shown window draws unless only a quiet turn woke it, and a window
/// that can't draw — covered, or minimised — runs its turn without one.
#[allow(clippy::too_many_arguments)]
fn dev_work(launcher: bool, visible: bool, was_shown: bool, changed: bool, quiet: bool, covered: bool, minimized: bool, window: bool) -> WakeWork {
    let framed = if launcher && !visible { changed } else { !quiet && if launcher { changed || was_shown && visible } else { visible } };
    if !window || !framed { return WakeWork::Nothing; }
    if launcher && !visible { return WakeWork::HiddenFrame; }
    if (!launcher && covered) || minimized { WakeWork::CoveredFrame } else { WakeWork::Paint }
}

#[test]
fn a_drain_asks_the_window_for_the_same_work_as_dev_for_every_fact() {
    let mut cases = 0;
    for bits in 0u32..256 {
        let fact = |n: u32| bits & (1 << n) != 0;
        let (launcher, visible, was_shown, changed, quiet, covered, minimized, window) =
            (fact(0), fact(1), fact(2), fact(3), fact(4), fact(5), fact(6), fact(7));
        let work = WakeWork::of(WakeFacts { window, launcher, visible, was_shown, changed, quiet, covered }, || minimized);
        assert_eq!(work, dev_work(launcher, visible, was_shown, changed, quiet, covered, minimized, window), "{bits:#010b}");
        cases += 1;
    }
    assert_eq!(cases, 256, "every combination of the facts");
}

/// Every event a minimize meets as the window's call sites send it.
#[derive(Clone, Copy, Debug)]
enum Op {
    /// `Tx::minimize`, `AppHandle::minimize`, or the standard key.
    Asked,
    /// `poll_hidden` in a turn that shows the window: `let minimize = shows && take(...)`.
    PollEnter,
    /// A shell's minimize step.
    Taken,
    /// The poll's shell is done: `minimize_request |= minimize`.
    PollReturn,
    /// `close` or `stop_showing`: `minimize_request = false`.
    Lost,
}

/// dev's minimize latch, `Runtime::minimize_request`, and the local `poll_hidden` kept across
/// its own shell, as dev's call sites left them.
#[derive(Default)]
struct DevMinimize {
    /// `minimize_request`.
    latch: bool,
    /// `let minimize = shows && std::mem::take(&mut self.rt.minimize_request);`, the local the
    /// whole shell ran under, callbacks included.
    saved: Option<bool>,
}

impl DevMinimize {
    /// The call site as dev wrote it, saying whether it called `minimize()`.
    fn apply(&mut self, op: Op) -> bool {
        match op {
            // `latch_requests`, `AppHandle::minimize`, the standard key: `latch = true`.
            Op::Asked => {
                self.latch = true;
                false
            }
            // `poll_hidden`, before its shell.
            Op::PollEnter => {
                self.saved = Some(std::mem::take(&mut self.latch));
                false
            }
            // `shell`: `let minimize = std::mem::take(&mut self.minimize_request);` then
            // `None if minimize => self.minimize()`.
            Op::Taken => std::mem::take(&mut self.latch),
            // `poll_hidden`, after its shell: `self.rt.minimize_request |= minimize;`.
            Op::PollReturn => {
                self.latch |= self.saved.take().unwrap_or(false);
                false
            }
            // `close` and `stop_showing`: `minimize_request = false`.
            Op::Lost => {
                self.latch = false;
                false
            }
        }
    }

    /// The ask waiting: in the field, or in the local this poll took out of it.
    fn latched(&self) -> bool { self.latch || self.saved.unwrap_or(false) }

    /// What a shell would take now.
    fn field(&self) -> bool { self.latch }
}

fn apply_event(state: &mut Minimize, event: MinimizeEvent) -> bool {
    step(state, event).into_iter().any(|effect| effect == MinimizeEffect::Minimize)
}

fn apply_minimize(state: &mut Minimize, op: Op) -> bool {
    let event = match op {
        Op::Asked => MinimizeEvent::Asked,
        Op::PollEnter => MinimizeEvent::HeldForShow,
        Op::Taken => MinimizeEvent::Taken,
        Op::PollReturn => MinimizeEvent::Returned,
        Op::Lost => MinimizeEvent::Lost,
    };
    apply_event(state, event)
}

#[test]
fn a_shell_minimizes_once_exactly_where_dev_did_for_every_sequence() {
    let alphabet = [Op::Asked, Op::PollEnter, Op::Taken, Op::PollReturn, Op::Lost];
    // A poll's shell can't re-enter `Host::poll_hidden`, so no poll starts inside another's
    // shell and none returns that never started. A sequence may end with a poll still open: the
    // shell after the show runs it later, which is the case r274 is about.
    let allowed = |seq: &[Op], op: Op| {
        let mut dev = DevMinimize::default();
        for &o in seq {
            dev.apply(o);
        }
        match op {
            Op::PollEnter => dev.saved.is_none(),
            Op::PollReturn => dev.saved.is_some(),
            _ => true,
        }
    };
    let mut cases = 0;
    walk(&alphabet, 6, allowed, |seq| {
        cases += 1;
        let (mut dev, mut state) = (DevMinimize::default(), Minimize::None);
        for (i, &op) in seq.iter().enumerate() {
            assert_eq!(apply_minimize(&mut state, op), dev.apply(op), "{seq:?} at {i}");
            assert_eq!(state.latched(), dev.latched(), "{seq:?} at {i}");
            assert_eq!(state.field(), dev.field(), "{seq:?} at {i}");
        }
    });
    // Both a closed and an open poll allow four of the five ops to come next.
    assert_eq!(cases, (0..=6).map(|k| 4usize.pow(k)).sum::<usize>());
}

#[test]
fn a_poll_that_holds_a_minimize_lets_the_shell_after_the_show_take_it() {
    // The turn's own order: the poll saves its ask, its shell leaves it, then the show's shell
    // takes it, and the window is minimized once — after it is shown.
    let mut rt = Runtime::new(0u32, |_: &u32, _: &mut Cx<u32>| crate::el(), (100.0, 100.0), crate::Env::default());
    rt.update(|_, tx| tx.minimize());
    assert!(!rt.minimize_step(MinimizeEvent::HeldForShow), "the poll's shell doesn't take it");
    assert!(!rt.minimize_step(MinimizeEvent::Taken));
    assert!(!rt.minimize_step(MinimizeEvent::Returned), "nothing to carry out at the return");
    assert!(rt.minimize_step(MinimizeEvent::Taken), "the shell after the show takes it");
    assert_eq!(rt.host.minimize, Minimize::None);
}

#[test]
fn a_hidden_polls_minimize_survives_its_popup_callback_asking_again() {
    // The turn a hidden window is woken by Show: its poll asks to minimize and opens a pop-up.
    // With no shown window the pop-up answers `None` at once and its callback asks again, so
    // the hidden shell's retry takes the callback's ask and the poll's own is still due after
    // the show. Drives the real poll, the real pop-up callback and the shell's take/return
    // wiring, so a shell that drops the return loses the final minimize here.
    let mut rt = Runtime::new(0u32, |_: &u32, _: &mut Cx<u32>| crate::el(), (100.0, 100.0), crate::Env::default());
    rt.poll = Some(|asked: &mut u32, _, tx: &mut Tx| {
        if *asked > 0 { return false; }
        *asked += 1;
        tx.minimize();
        tx.popup_menu(
            PopupMenu::new().item(PopupItem::new("ok", "OK")),
            PopupAnchor::Point(10.0, 20.0),
            |_: &mut u32, picked, tx: &mut Tx| {
                assert_eq!(picked, None, "a pop-up with no window answers None");
                tx.minimize();
            },
        );
        true
    });
    let poll = HiddenPoll::new(true);
    assert!(rt.poll_hidden(), "the hidden poll asked for a change");
    poll.enter(&mut rt);

    // The hidden shell: take, open the waiting pop-up (which asks again), retry.
    let mut popup = Presenter::default();
    let mut took = Vec::new();
    loop {
        took.push(shell_take(&mut rt));
        let opened = popup.open(&mut rt, None, false);
        if !opened && !rt.host.minimize.field() { break; }
    }
    // The show happens, and the shell after it takes what the poll held.
    poll.leave(&mut rt);
    took.push(shell_take(&mut rt));

    assert_eq!(took, [false, true, true], "the retry takes the callback's ask, the show's shell the poll's");
    assert_eq!(rt.host.minimize, Minimize::None);
}

#[test]
fn a_second_ask_during_a_hidden_poll_is_due_before_the_show() {
    let (mut state, mut took) = (Minimize::None, Vec::new());
    for event in [MinimizeEvent::Asked, MinimizeEvent::HeldForShow, MinimizeEvent::Asked, MinimizeEvent::Taken] {
        took.push(apply_event(&mut state, event));
    }
    assert_eq!(took, [false, false, false, true]);
    assert!(!state.field());
}

#[test]
fn hiding_and_closing_take_a_minimize_back_out_but_not_one_a_poll_holds() {
    let mut state = Minimize::Asked;
    assert!(!apply_event(&mut state, MinimizeEvent::Lost));
    assert_eq!(state, Minimize::None);
    // dev's local outlived a close inside the poll's shell, and was restored after it.
    let mut state = Minimize::None;
    assert!(!apply_event(&mut state, MinimizeEvent::Asked));
    assert!(!apply_event(&mut state, MinimizeEvent::HeldForShow));
    assert!(!apply_event(&mut state, MinimizeEvent::Lost));
    assert!(state.latched(), "the held ask is not the field's to take");
    assert!(!apply_event(&mut state, MinimizeEvent::Returned));
    assert_eq!(state, Minimize::Asked);
}

#[test]
fn app_wake_during_inferred_wayland_stall_polls_without_timer_or_callback() {
    use std::time::Duration;

    use super::{Rest, RestEvent, rest};
    use crate::window::host::lifecycle::drain::is_wayland_stalled_wake;
    use crate::window::surface::pacing::TIMER_FRAME_STALL;
    use crate::window::surface::{Redraw, RedrawEvent, TimerFrame, timer_deadline_core};

    #[derive(Default)]
    struct Inbox {
        queued: u32,
        delivered: u32,
    }

    let t0 = crate::time::now();
    let mut rt = Runtime::new(Inbox::default(), |_: &Inbox, _: &mut Cx<Inbox>| crate::el(), (100.0, 100.0), crate::Env::default());
    rt.wall_start = Some(t0);
    rt.set_live_visible(true);
    rt.poll = Some(|inbox: &mut Inbox, _, _| {
        if inbox.queued == 0 {
            return false;
        }
        inbox.delivered += inbox.queued;
        inbox.queued = 0;
        true
    });
    rt.frame(0.0);
    rt.motion.set_loop_wake((0.0, 0.0));

    let mut rest_state = Rest::Rested;
    let _ = rest::step_with_delay(&mut rest_state, RestEvent::Drew { now: t0, low: false }, rest::REST_AFTER);
    let mut timer_frame = TimerFrame::default();
    timer_frame.asked_quiet(t0);
    let (redraw, _) = Redraw::Idle.step(RedrawEvent::Ask(t0));
    let redraw_asked = matches!(redraw, Redraw::Asked { .. });

    // A normal visible window waiting `< 250 ms` on its frame callback stays on the paint path.
    let t_before = t0 + Duration::from_millis(100);
    assert!(!timer_frame.stalled(t_before));
    assert!(!is_wayland_stalled_wake(true, false, rt.live_visible(), rest_state, redraw_asked, timer_frame.asked().is_some()));

    // At `TIMER_FRAME_STALL`, `Host::new_events_in_turn` enters unseen rest and advances `asked`.
    let t_stall = t0 + TIMER_FRAME_STALL;
    assert!(timer_frame.stalled(t_stall));
    timer_frame.stalled_again(t_stall);
    rt.set_live_visible(false);
    let _ = rest::step_with_delay(&mut rest_state, RestEvent::Unseen, rest::REST_AFTER);
    assert_eq!(rest_state, Rest::Rested);
    let _ = rt.covered_wake();
    assert!(!rt.live_visible());
    assert_eq!(rt.core().motion_wake_deadline(), None);
    assert_eq!(timer_deadline_core(rt.core()), None);
    assert_eq!(timer_frame.wait(None, t_stall), None);

    // Every single gating condition of `is_wayland_stalled_wake` is required.
    assert!(is_wayland_stalled_wake(true, false, false, Rest::Rested, true, true));
    assert!(!is_wayland_stalled_wake(false, false, false, Rest::Rested, true, true));
    assert!(!is_wayland_stalled_wake(true, true, false, Rest::Rested, true, true));
    assert!(!is_wayland_stalled_wake(true, false, true, Rest::Rested, true, true));
    assert!(!is_wayland_stalled_wake(true, false, false, Rest::Idle, true, true));
    assert!(!is_wayland_stalled_wake(true, false, false, Rest::Rested, false, true));
    assert!(!is_wayland_stalled_wake(true, false, false, Rest::Rested, true, false));

    // A `WakeEvent::App` arrives 10 ms after `stalled_again` with no timer and no callback
    // (`!timer_frame.stalled(t_wake)` yet): `Host::drain` still runs `covered_wake()` immediately.
    let t_wake = t_stall + Duration::from_millis(10);
    assert!(!timer_frame.stalled(t_wake));
    rt.state.queued += 1;
    timer_frame.no_longer_quiet();
    let work = WakeWork::of(
        WakeFacts { window: true, visible: true, was_shown: true, quiet: false, covered: false, ..WakeFacts::default() },
        || false,
    );
    assert_eq!(work, WakeWork::Paint);
    assert!(is_wayland_stalled_wake(true, false, rt.live_visible(), rest_state, redraw_asked, timer_frame.asked().is_some()));
    assert!(rt.covered_wake(), "poll-driven notification delivered immediately");
    assert_eq!(rt.state.delivered, 1);
    assert!(!rt.live_visible(), "live_visible stays paused after covered wake");
    assert_eq!(rt.core().motion_wake_deadline(), None);
    assert_eq!(timer_deadline_core(rt.core()), None);
    assert_eq!(timer_frame.wait(None, t_wake), None);
    assert_eq!(timer_frame.asked(), Some(t_stall), "TimerFrame ask stays latched");
    assert!(matches!(redraw, Redraw::Asked { at } if at == t0), "Redraw::Asked stays latched");

    // A later `WakeEvent::App` past `TIMER_FRAME_STALL` refreshes `asked` so a `Duration::ZERO`
    // continuation timer stays bounded instead of spinning, while `None` still sleeps at 0 Hz.
    let t_wake2 = t_stall + TIMER_FRAME_STALL + Duration::from_secs(2);
    assert!(timer_frame.stalled(t_wake2));
    rt.state.queued += 1;
    timer_frame.no_longer_quiet();
    assert!(is_wayland_stalled_wake(true, false, rt.live_visible(), rest_state, redraw_asked, timer_frame.asked().is_some()));
    timer_frame.stalled_again(t_wake2);
    assert!(rt.covered_wake());
    assert_eq!(rt.state.delivered, 2);
    assert_eq!(timer_frame.wait(Some(t_wake2), t_wake2), Some(t_wake2 + TIMER_FRAME_STALL));
    assert_eq!(timer_frame.wait(None, t_wake2), None);

    // Uncover (`wl_callback.done` -> `Host::paint`) clears `TimerFrame` and restores live visibility.
    timer_frame.drawn();
    rt.set_live_visible(true);
    assert_eq!(timer_frame.asked(), None);
    assert!(!is_wayland_stalled_wake(true, false, rt.live_visible(), rest_state, false, timer_frame.asked().is_some()));
}

#[test]
fn wayland_stalled_input_deadline_bounds_batched_close_without_spinning() {
    use std::time::Duration;

    use crate::frame::clock::FrameClock;
    use crate::titlebar::Caption;
    use crate::titlebar::linux::{ButtonLayout, Sides, WindowState};
    use crate::window::host::any_host::wayland_stalled_input_deadline;
    use crate::window::host::lifecycle::{ShellCloseAction, take_shell_action};
    use crate::window::step_immediate_input_core;
    use crate::window::surface::pacing::TIMER_FRAME_STALL;
    use crate::window::surface::{Redraw, RedrawEvent, timer_deadline_core};

    let t0 = crate::time::now();
    let asked = Redraw::Asked { at: t0 };
    assert_eq!(
        wayland_stalled_input_deadline(true, true, true, true, asked),
        Some(t0 + TIMER_FRAME_STALL),
    );
    // Every gating condition is required.
    assert_eq!(wayland_stalled_input_deadline(false, true, true, true, asked), None);
    assert_eq!(wayland_stalled_input_deadline(true, false, true, true, asked), None);
    assert_eq!(wayland_stalled_input_deadline(true, true, false, true, asked), None);
    assert_eq!(wayland_stalled_input_deadline(true, true, true, false, asked), None);
    for other in [
        Redraw::Idle,
        Redraw::Satisfied,
        Redraw::Painting,
        Redraw::PaintingAgain,
        Redraw::Wants,
    ] {
        assert_eq!(wayland_stalled_input_deadline(true, true, true, true, other), None);
    }

    // Batched mouse click on Linux caption close with no timer armed (`timer_deadline_core == None`)
    // and Wayland withholding `wl_surface.frame` (`Redraw::Asked` never transitions to `Paint`).
    let floating = WindowState {
        maximized: false,
        full_screen: false,
        resizable: true,
        minimizable: true,
        maximizable: true,
        tiled: Sides::NONE,
    };
    let mut rt = Runtime::new((), |_, _| crate::el().key("root"), (400.0, 240.0), crate::Env::default());
    rt.set_caption(Some(Caption::own_frame(44.0, ButtonLayout::parse("appmenu:close"), floating)));
    rt.frame(0.0);
    let close_slot = rt
        .tree
        .find_slot(|n| n.key.as_deref() == Some("rune-caption-close"))
        .expect("close button mounted");
    let [x0, y0, x1, y1] = rt.drawn_box(close_slot);
    let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    assert_eq!(timer_deadline_core(rt.core()), None);
    assert!(rt.core().has_input_waiting());

    let (redraw, _) = Redraw::Idle.step(RedrawEvent::Ask(t0));
    let due = wayland_stalled_input_deadline(true, true, true, rt.core().has_input_waiting(), redraw)
        .expect("stalled Wayland input must arm a bounded deadline");
    assert_eq!(due, t0 + TIMER_FRAME_STALL);
    assert!(due > t0 + Duration::from_millis(16), "must not preempt normal 60 Hz frame pacing");

    // Once `due` arrives, immediate dispatch drains the click and requests user close without a redraw.
    let mut clock = FrameClock::new(t0);
    let (core, mut app) = rt.split_mut();
    assert!(step_immediate_input_core(true, core, &mut app, &mut clock, due, false));
    assert_eq!(take_shell_action(core), ShellCloseAction::UserCloseRequest);
    assert!(!core.has_input_waiting());
    assert_eq!(
        wayland_stalled_input_deadline(true, true, true, core.has_input_waiting(), redraw),
        None,
        "clearing input must drop the deadline so the loop does not spin",
    );
}
