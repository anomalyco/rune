//! Pure share-sheet runtime state machine and callback coordinator shared between `rune-el` and
//! `rune`.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::rc::Rc;

use rune_core::Waker;
use rune_core::machine::Effects;

use crate::popup_menu::PopupAnchor;
use crate::share::{DoneFn, Request, Share, ShareError, ShareResult};

/// A share the runtime holds, from the request until it is answered.
#[derive(Clone, Debug, PartialEq)]
pub struct Pending {
    pub id: u64,
    pub share: Share,
    pub anchor: PopupAnchor,
}

/// The runtime's one share sheet.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Idle,
    /// Asked for; a host shows it next.
    Requested(Pending),
    /// A host has it on screen.
    Showing(Pending),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Asked(Pending),
    /// A host has put the requested sheet on screen.
    Shown,
    Answered(u64, ShareResult),
    /// The host can't show a share sheet.
    Refused(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// Share `id`'s callback runs with this result.
    Answer(u64, ShareResult),
}

pub fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match (std::mem::take(state), event) {
        (State::Idle, Event::Asked(p)) if p.share.is_empty() => {
            Effects::one(Effect::Answer(p.id, Err(ShareError::Empty)))
        }
        (State::Idle, Event::Asked(p)) => {
            *state = State::Requested(p);
            Effects::none()
        }
        (busy, Event::Asked(p)) => {
            *state = busy;
            Effects::one(Effect::Answer(p.id, Err(ShareError::Busy)))
        }
        (State::Requested(p), Event::Shown) => {
            *state = State::Showing(p);
            Effects::none()
        }
        (State::Requested(p) | State::Showing(p), Event::Refused(why)) => {
            Effects::one(Effect::Answer(p.id, Err(ShareError::Unsupported(why))))
        }
        (State::Showing(p), Event::Answered(id, result)) if p.id == id => {
            Effects::one(Effect::Answer(id, result))
        }
        (other, _) => {
            *state = other;
            Effects::none()
        }
    }
}

/// Where a host sends what its sheet answered, on the main thread, any time later. The answer
/// waits for the runtime's next frame, which `wake` asks for.
#[derive(Clone)]
pub struct Reply {
    id: u64,
    answered: Rc<RefCell<Vec<(u64, ShareResult)>>>,
    wake: Waker,
}

impl Reply {
    pub fn send(&self, result: ShareResult) {
        self.answered.borrow_mut().push((self.id, result));
        (self.wake)();
    }

    /// Returns `true` when this reply routes back into `sharing`'s answer queue.
    #[inline]
    pub fn ptr_eq(&self, sharing: &Sharing) -> bool {
        Rc::ptr_eq(&self.answered, &sharing.answered)
    }
}

/// What a host shows: the share, where its anchor is in window points (none when its element is
/// gone), and where its answer goes.
pub struct Shown {
    pub share: Share,
    pub anchor: Option<[f32; 4]>,
    pub reply: Reply,
}

/// The runtime's share sheet and the callbacks waiting on it.
#[derive(Default)]
pub struct Sharing {
    state: State,
    next: u64,
    callbacks: Vec<(u64, DoneFn)>,
    answered: Rc<RefCell<Vec<(u64, ShareResult)>>>,
}

impl Sharing {
    pub fn request(
        &mut self,
        request: Request,
        native_overlay: bool,
        mut on_answer: impl FnMut(DoneFn, ShareResult),
    ) {
        self.next += 1;
        let id = self.next;
        self.callbacks.push((id, request.on_done));
        self.step_with(
            Event::Asked(Pending {
                id,
                share: request.share,
                anchor: request.anchor,
            }),
            &mut on_answer,
        );
        if native_overlay {
            self.refuse("overlays cannot show a share sheet", on_answer);
        }
    }

    #[inline]
    pub fn is_requested(&self) -> bool {
        matches!(self.state, State::Requested(_))
    }

    /// Whether a host has queued a share answer that hasn't been drained into `frame.queue` yet.
    #[inline]
    pub fn has_answers(&self) -> bool {
        !self.answered.borrow().is_empty()
    }

    #[inline]
    pub fn requested_anchor(&self) -> Option<&PopupAnchor> {
        let State::Requested(p) = &self.state else {
            return None;
        };
        Some(&p.anchor)
    }

    /// The share for the host to show, marked shown, with its answer's way back.
    pub fn take(
        &mut self,
        wake: Waker,
        anchor: Option<[f32; 4]>,
        on_answer: impl FnMut(DoneFn, ShareResult),
    ) -> Option<Shown> {
        let State::Requested(p) = &self.state else {
            return None;
        };
        let (id, share) = (p.id, p.share.clone());
        self.step_with(Event::Shown, on_answer);
        Some(Shown {
            share,
            anchor,
            reply: Reply {
                id,
                answered: self.answered.clone(),
                wake,
            },
        })
    }

    /// Answers a share this host can't show.
    pub fn refuse(&mut self, why: &str, on_answer: impl FnMut(DoneFn, ShareResult)) {
        if !matches!(self.state, State::Idle) {
            self.step_with(Event::Refused(why.into()), on_answer);
        }
    }

    pub fn dismiss(&mut self, on_answer: impl FnMut(DoneFn, ShareResult)) {
        self.answer(Ok(None), on_answer);
    }

    pub fn drop_all(&mut self) {
        self.state = State::Idle;
        self.callbacks.clear();
    }

    /// Drains what the hosts' sheets answered since the last frame. Returns `true` when at least
    /// one active share answer was delivered to `on_answer`.
    pub fn take_answers(&mut self, mut on_answer: impl FnMut(DoneFn, ShareResult)) -> bool {
        if !crate::el::used::share_used() {
            return false;
        }
        let answered = std::mem::take(&mut *self.answered.borrow_mut());
        let mut any = false;
        for (id, result) in answered {
            any |= self.step_with(Event::Answered(id, result), &mut on_answer);
        }
        any
    }

    #[cfg(any(
        feature = "json",
        target_arch = "wasm32",
        any(test, feature = "test-helpers")
    ))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn to_json(&self) -> Option<serde_json::Value> {
        match &self.state {
            State::Idle => None,
            State::Requested(p) | State::Showing(p) => Some(p.share.to_json()),
        }
    }

    pub fn resolve(
        &mut self,
        result: ShareResult,
        on_answer: impl FnMut(DoneFn, ShareResult),
    ) -> Result<(), ShareError> {
        if self.answer(result, on_answer) {
            Ok(())
        } else {
            Err(ShareError::Failed("no share sheet is open".into()))
        }
    }

    fn answer(
        &mut self,
        result: ShareResult,
        mut on_answer: impl FnMut(DoneFn, ShareResult),
    ) -> bool {
        let id = match &self.state {
            State::Idle => return false,
            State::Requested(p) | State::Showing(p) => p.id,
        };
        if matches!(self.state, State::Requested(_)) {
            self.step_with(Event::Shown, &mut on_answer);
        }
        self.step_with(Event::Answered(id, result), &mut on_answer);
        true
    }

    fn step_with(&mut self, event: Event, mut on_answer: impl FnMut(DoneFn, ShareResult)) -> bool {
        let mut queued = false;
        for Effect::Answer(id, result) in step(&mut self.state, event) {
            if let Some(i) = self.callbacks.iter().position(|(c, _)| *c == id) {
                let (_, f) = self.callbacks.swap_remove(i);
                on_answer(f, result);
                queued = true;
            }
        }
        queued
    }
}
