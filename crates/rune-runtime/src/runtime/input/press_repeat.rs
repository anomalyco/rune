//! A held press whose drag handler asked to hear it again ([`Tx::drag_repeat_after`]): a frame
//! at or after the delay sends the handler the pointer as a `Phase::Move` its `Tx` marks
//! as the repeat.
use crate::machine::{Attempt, Effects, Seq};

use super::*;

/// The held press's repeat: armed for an element at a clock time, as one attempt, so a wake an
/// earlier arm asked for changes nothing.
#[derive(Debug, Default)]
#[doc(hidden)] pub struct PressRepeat {
    #[doc(hidden)] pub seq: Seq,
    #[doc(hidden)] pub state: Repeat,
}

/// Where the repeat stands.
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum Repeat {
    /// No repeat waits.
    #[default]
    Idle,
    /// `path`'s drag hears the pointer again at `due` (clock seconds), as attempt `attempt`.
    Armed { attempt: Attempt, path: types::NodePath, due: f64 },
}

impl Repeat {
    #[doc(hidden)] pub fn attempt(&self) -> Option<Attempt> {
        match self {
            Repeat::Armed { attempt, .. } => Some(*attempt),
            Repeat::Idle => None,
        }
    }
}

#[doc(hidden)] pub enum Event<'a> {
    /// `path`'s drag handler asked for a repeat due at this clock time.
    Arm { path: &'a types::NodePath, due: f64 },
    /// The release or a cancel ends the repeat.
    End,
    /// A frame at `now`, carrying the `attempt` its wake was asked for: the repeat fires only
    /// if that is still the armed one.
    Due { attempt: Attempt, now: f64 },
}

#[derive(Debug, PartialEq)]
#[doc(hidden)] pub enum Effect {
    /// `path`'s drag hears the pointer again.
    Fire(types::NodePath),
    /// Wake at this clock time, when the repeat is due.
    WakeAt(f64),
}

#[doc(hidden)] pub fn step(seq: &mut Seq, state: &mut Repeat, event: Event) -> Effects<Effect> {
    match event {
        Event::Arm { path, due } => {
            let attempt = seq.next();
            *state = Repeat::Armed { attempt, path: path.clone(), due };
            Effects::one(Effect::WakeAt(due))
        }
        Event::End => {
            *state = Repeat::Idle;
            Effects::none()
        }
        Event::Due { attempt, now } => match state {
            Repeat::Armed { attempt: armed, path, due } if *armed == attempt && *due <= now + 1e-6 => {
                let path = std::mem::take(path);
                *state = Repeat::Idle;
                Effects::one(Effect::Fire(path))
            }
            _ => Effects::none(),
        },
    }
}

impl PressRepeat {
    #[doc(hidden)] pub fn step(&mut self, event: Event) -> Effects<Effect> {
        step(&mut self.seq, &mut self.state, event)
    }

    /// The attempt a frame's wake for the repeat would carry, while one is armed.
    #[doc(hidden)] pub fn attempt(&self) -> Option<Attempt> { self.state.attempt() }

    /// The clock time an armed repeat or next-frame recheck is due at, if any.
    fn deadline(&self) -> Option<f64> {
        match self.state {
            Repeat::Armed { due, .. } => Some(due),
            Repeat::Idle => None,
        }
    }

    /// Whether an armed repeat or next-frame recheck is due by `now`.
    #[doc(hidden)] pub fn due(&self, now: f64) -> bool {
        matches!(self.state, Repeat::Armed { due, .. } if due <= now + 1e-6)
    }

    /// Whether any repeat or next-frame recheck is armed and waiting to fire.
    fn waiting(&self) -> bool {
        matches!(self.state, Repeat::Armed { .. })
    }

    /// Follows a held press whose path shifted across a sibling change.
    #[doc(hidden)] pub fn rebind(&mut self, old: &str, new: &str) {
        if let Repeat::Armed { path, .. } = &mut self.state && path.as_str() == old {
            *path = types::NodePath::from(new);
        }
    }
}

impl capture::PointerState {
    /// Arms a drag repeat for `path` at `due`, while `path` holds the press; returns whether it
    /// was armed. `press_repeat_deadline` exposes `Repeat::Armed` directly to `poll_wake_deadline`,
    /// so re-arming or releasing leaves no stale frame wake behind.
    #[inline]
    #[doc(hidden)] pub fn arm_press_repeat(&mut self, path: &types::NodePath, due: f64) -> bool {
        if self.press.path() != Some(path.as_str()) { return false; }
        self.press_repeat.step(Event::Arm { path, due }).into_iter().any(|e| matches!(e, Effect::WakeAt(_)))
    }

    /// The release or a cancel ends the repeat.
    #[inline]
    #[doc(hidden)] pub fn end_press_repeat(&mut self) {
        let _ = self.press_repeat.step(Event::End);
    }

    #[inline]
    #[doc(hidden)] pub fn press_repeat_deadline(&self) -> Option<f64> {
        self.press_repeat.deadline()
    }

    #[inline]
    #[doc(hidden)] pub fn press_repeat_due(&self, now: f64) -> bool {
        self.press_repeat.due(now)
    }

    #[inline]
    #[doc(hidden)] pub fn press_repeat_waiting(&self) -> bool {
        self.press_repeat.waiting()
    }

    /// Consumes and returns the path of any press repeat due by `now`.
    #[doc(hidden)] pub fn take_due_press_repeat(&mut self, now: f64) -> Option<types::NodePath> {
        let attempt = self.press_repeat.attempt()?;
        self.press_repeat.step(Event::Due { attempt, now }).into_iter().find_map(|e| match e {
            Effect::Fire(path) => Some(path),
            Effect::WakeAt(_) => None,
        })
    }
}

impl RuntimeCore {
    /// After `path`'s drag handler asked for a repeat `after` from now: due then, while the
    /// press it heard is still held.
    #[doc(hidden)] pub fn arm_press_repeat(&mut self, path: &types::NodePath, after: std::time::Duration) {
        let due = self.clock + after.as_secs_f64();
        self.pointer.arm_press_repeat(path, due);
    }

    /// Arms a next-frame [`Action::DragRepeat`] recheck if the currently held pointer drag belongs
    /// to a live element matching any selector in `keys`. Returns `true` when armed.
    #[doc(hidden)] pub fn arm_recheck_held_drags(&mut self, keys: Vec<String>) -> bool {
        if keys.is_empty() { return false; }
        let Some(held) = self.pointer.press.held() else { return false };
        if held.drag_handler.is_none() { return false; }
        let Some(i) = self.live_index(&held.path).filter(|&i| self.allowed(i) && !self.node_disabled(i)) else { return false };
        if !self.drags_with(i, held.button) { return false; }
        let node = &self.tree.nodes[i];
        if !keys.iter().any(|k| node.named(k)) { return false; }
        let path = node.path.clone();
        self.pointer.arm_press_repeat(&path, self.clock)
    }

    #[inline]
    #[doc(hidden)] pub fn press_repeat_waiting(&self) -> bool { self.pointer.press_repeat_waiting() }

    /// Sends the repeat due by this frame to the drag still holding its press.
    #[doc(hidden)] pub fn fire_press_repeat(&mut self) {
        if let Some(path) = self.pointer.take_due_press_repeat(self.clock) {
            self.send_press_repeat(path);
        }
    }

    /// `path`'s drag, if it still holds the press, hears the pointer again.
    fn send_press_repeat(&mut self, path: types::NodePath) {
        let Some(held) = self.pointer.press.held().filter(|h| h.path == path) else { return };
        let (d, at, button, activation, velocity, time) = (held.drag, held.at, held.button, held.activation, self.sample_drag_velocity(&held.vel), self.sample_drag_time(&held.vel));
        let (x, y) = self.pointer.pos.unwrap_or(at);
        let (dx, dy) = (x - at.0, y - at.1);
        let (node_path, [lx, ly]) = if let Some(i) = self.live_index(&path) {
            if !self.allowed(i) || self.node_disabled(i) { return; }
            (self.tree.nodes[i].path.clone(), self.to_local(i, x, y))
        } else if held.drag_handler.is_some() && self.virtual_drag_alive(&path) {
            (path, [d.start_x + dx, d.start_y + dy])
        } else {
            return;
        };
        self.frame.queue.push_press(Action::DragRepeat(node_path, Drag { phase: Phase::Move, x: lx, y: ly, dx, dy, window: [x, y], screen: self.screen_at(x, y), velocity, time, frame_id: self.frame.active_frame_id(), ..d }, button), activation);
    }
}
