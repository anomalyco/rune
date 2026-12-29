//! `El::hover_delays`: an `on_hover_change` element that hears the pointer enter only after it
//! rests inside for the enter delay, and leave only after it stays out for the exit delay. Each
//! such element's report is one [`Delayed`], stepped by [`step`].
use crate::machine::Effects;

use super::*;

/// Where a delayed element's report stands. An element with none heard no enter and waits for
/// none.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum Delayed {
    /// The pointer is inside; the enter is reported at `due` (clock seconds).
    EnterDue { due: f64 },
    /// It heard the enter.
    Shown,
    /// It heard the enter and the pointer left; the leave is reported at `due`.
    LeaveDue { due: f64 },
}

#[derive(Debug, PartialEq)]
#[doc(hidden)] pub enum Event {
    /// Whether the pointer is inside it now; `may_enter` is false while a held press that
    /// blocks hover, or a press or blur the pointer hasn't moved since, blocks an enter wait.
    /// `delay` is its [enter, exit] delay in seconds.
    Settle {
        inside: bool,
        may_enter: bool,
        delay: [f32; 2],
        now: f64,
    },
    /// A frame at `now`: a wait due by then reports.
    Due { now: f64 },
    /// Re-arms an enter wait from a `hover_delays` element's `on_hover_change(true)` handler.
    DeferEnter { delay: f64, now: f64 },
    /// A press: a wait to report an enter stops; the pointer's next move starts it again.
    Pressed,
    /// It left the tree, or the window lost focus: a shown hover hears its leave now and a
    /// wait stops.
    Ended,
}

#[derive(Debug, PartialEq)]
#[doc(hidden)] pub enum Effect {
    /// Its `on_hover_change` hears this.
    Report(bool),
    /// Wake at this clock time, when the wait ends.
    WakeAt(f64),
}

#[doc(hidden)] pub fn step(state: &mut Option<Delayed>, event: Event) -> Effects<Effect> {
    use Delayed::*;
    let shown = matches!(state, Some(Shown | LeaveDue { .. }));
    match event {
        Event::Settle {
            inside,
            may_enter,
            delay,
            now,
        } => {
            let want = inside && (shown || may_enter);
            if want == shown {
                *state = shown.then_some(Shown);
                return Effects::none();
            }
            // Already waiting to report `want`.
            if matches!(state, Some(EnterDue { .. } | LeaveDue { .. })) {
                return Effects::none();
            }
            let d = f64::from(delay[if want { 0 } else { 1 }]);
            if d <= 0.0 {
                *state = want.then_some(Shown);
                return Effects::one(Effect::Report(want));
            }
            let due = now + d;
            *state = Some(if want {
                EnterDue { due }
            } else {
                LeaveDue { due }
            });
            Effects::one(Effect::WakeAt(due))
        }
        Event::Due { now } => match *state {
            Some(EnterDue { due }) if due <= now => {
                *state = Some(Shown);
                Effects::one(Effect::Report(true))
            }
            Some(LeaveDue { due }) if due <= now => {
                *state = None;
                Effects::one(Effect::Report(false))
            }
            _ => Effects::none(),
        },
        Event::DeferEnter { delay, now } => {
            let due = now + delay.max(0.0);
            *state = Some(EnterDue { due });
            Effects::one(Effect::WakeAt(due))
        }
        Event::Pressed => {
            if matches!(state, Some(EnterDue { .. })) {
                *state = None;
            }
            Effects::none()
        }
        Event::Ended => {
            *state = None;
            if shown {
                Effects::one(Effect::Report(false))
            } else {
                Effects::none()
            }
        }
    }
}

/// The delayed elements' reports by path. A state entered again goes to the end, so waits that
/// come due together report in the order they started, and shown hovers in the order they
/// were shown.
#[derive(Default)]
#[doc(hidden)] pub struct HoverDelays(#[doc(hidden)] pub Vec<(types::NodePath, Delayed)>);

impl HoverDelays {
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[doc(hidden)] pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|(p, _)| p.as_str())
    }

    /// Some wait is running.
    #[doc(hidden)] pub fn waiting(&self) -> bool {
        self.0
            .iter()
            .any(|(_, d)| matches!(d, Delayed::EnterDue { .. } | Delayed::LeaveDue { .. }))
    }

    #[doc(hidden)] pub fn clear(&mut self) {
        self.0.clear();
    }

    /// Drops `path`'s report unheard. Returns whether it had heard the enter.
    #[doc(hidden)] pub fn forget(&mut self, path: &str) -> bool {
        let Some(i) = self.0.iter().position(|(p, _)| p == path) else {
            return false;
        };
        matches!(
            self.0.remove(i).1,
            Delayed::Shown | Delayed::LeaveDue { .. }
        )
    }

    /// Steps `path`'s report.
    #[doc(hidden)] pub fn step(&mut self, path: &types::NodePath, event: Event) -> Effects<Effect> {
        let at = self.0.iter().position(|(p, _)| p == path);
        let mut state = at.map(|i| self.0[i].1);
        let effects = step(&mut state, event);
        match (at, state) {
            (Some(i), Some(s)) if self.0[i].1 == s => {}
            (Some(i), s) => {
                let (path, _) = self.0.remove(i);
                if let Some(s) = s {
                    self.0.push((path, s));
                }
            }
            (None, Some(s)) => self.0.push((path.clone(), s)),
            (None, None) => {}
        }
        effects
    }
}

impl capture::PointerState {
    /// Steps `path`'s delayed report, pushing any hover change to `queue` and returning a wake deadline.
    #[doc(hidden)] pub fn step_hover_delay(
        &mut self,
        path: &types::NodePath,
        event: Event,
        queue: &mut ActionQueue,
    ) -> Option<f64> {
        let mut wake = None;
        for effect in self.hover_delays.step(path, event) {
            match effect {
                Effect::Report(inside) => queue.push(Action::HoverChange(path.clone(), inside)),
                Effect::WakeAt(due) => wake = Some(due),
            }
        }
        wake
    }

    /// Reports the delayed hover changes due by `now`.
    #[doc(hidden)] pub fn fire_hover_delays(&mut self, now: f64, queue: &mut ActionQueue) {
        if !self.hover_delays.waiting() {
            return;
        }
        let paths: Vec<types::NodePath> = self.hover_delays.0.iter().map(|(p, _)| p.clone()).collect();
        for path in &paths {
            let _ = self.step_hover_delay(path, Event::Due { now }, queue);
        }
    }

    /// A press stops the waits to report an enter.
    #[inline]
    #[doc(hidden)] pub fn press_hover_delays(&mut self) {
        self.hover_delays.0.retain_mut(|(_, d)| {
            let mut state = Some(*d);
            let _ = step(&mut state, Event::Pressed);
            match state {
                Some(next) => {
                    *d = next;
                    true
                }
                None => false,
            }
        });
    }

    /// The window lost focus: every shown hover hears its leave, and the waits stop.
    #[doc(hidden)] pub fn end_hover_delays(&mut self, queue: &mut ActionQueue) {
        let paths: Vec<types::NodePath> = self.hover_delays.0.iter().map(|(p, _)| p.clone()).collect();
        for path in &paths {
            let _ = self.step_hover_delay(path, Event::Ended, queue);
        }
    }
}

impl RuntimeCore {
    /// Whether a `hover_delays` element may start or re-arm an enter wait.
    ///
    /// A press or blur pauses enters until the pointer next moves, and a held press that retains
    /// hover capture (or an `on_press_with` modified press) keeps blocking enters. Pure
    /// `El::press_on_down` triggers (such as menu bar titles) already fired on down and do not
    /// capture hover, so sliding from one onto a delayed-hover row starts its wait once the
    /// pointer moves.
    #[inline]
    fn hover_delay_may_enter(&self) -> bool {
        !self.pointer.hover_paused
            && !self.press_retains_hover_capture()
            && !self.pointer.press.held().is_some_and(|h| h.modified_press.is_some())
    }

    /// Starts or drops the waits of `hover_delays` elements whose inside changed.
    #[doc(hidden)] pub fn settle_hover_delays(&mut self) {
        let mut paths: Vec<types::NodePath> =
            Vec::with_capacity(self.pointer.hover_delays.0.len() + self.pointer.hover_within.len());
        paths.extend(self.pointer.hover_delays.0.iter().map(|(p, _)| p.clone()));
        paths.extend(self.pointer.hover_within.iter().filter_map(|p| {
            let n = self.node(p)?;
            (n.handlers.hover_delay != [0.0; 2]).then(|| n.path.clone())
        }));
        rune_core::sort::small_sort_unstable_by(&mut paths, |a, b| a < b);
        paths.dedup();
        let now = self.now_clock();
        let may_enter = self.hover_delay_may_enter();
        for path in paths {
            // Gone or on its way out: a shown hover hears its leave now, a pending enter just
            // stops waiting.
            let event = match self.node(&path).map(|n| n.handlers.hover_delay) {
                Some(delay) => Event::Settle {
                    inside: self.pointer.hover_within.iter().any(|p| p.as_str() == path.as_str()),
                    may_enter,
                    delay,
                    now,
                },
                None => Event::Ended,
            };
            if let Some(due) = self
                .pointer
                .step_hover_delay(&path, event, &mut self.frame.queue)
            {
                self.schedule_wakes_from(due, [std::time::Duration::ZERO]);
            }
        }
    }

    /// Reports the delayed hover changes due by this frame.
    #[inline]
    #[doc(hidden)] pub fn fire_hover_delays(&mut self) {
        self.pointer
            .fire_hover_delays(self.clock + 1e-6, &mut self.frame.queue);
    }

    /// Re-arms `path`'s delayed enter for `delay` from `self.clock` while the pointer remains
    /// inside `path` (`Tx::defer_hover_enter`).
    #[doc(hidden)] pub fn defer_hover_enter(&mut self, path: &types::NodePath, delay: std::time::Duration) {
        if !self.hover_delay_may_enter()
            || !self.pointer.hover_within.iter().any(|p| p.as_str() == path.as_str())
            || !self.node(path).is_some_and(|n| n.handlers.hover_delay != [0.0; 2])
        {
            return;
        }
        let now = self.clock;
        if let Some(due) = self.pointer.step_hover_delay(
            path,
            Event::DeferEnter { delay: delay.as_secs_f64(), now },
            &mut self.frame.queue,
        ) {
            self.schedule_wakes_from(due, [std::time::Duration::ZERO]);
        }
    }

    /// The window lost focus: every shown hover hears its leave, and the waits stop.
    #[inline]
    #[doc(hidden)] pub fn end_hover_delays(&mut self) {
        self.pointer.end_hover_delays(&mut self.frame.queue);
    }
}
