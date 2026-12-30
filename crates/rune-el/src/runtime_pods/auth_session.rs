//! Pure authentication-session runtime state machine and callback coordinator shared between
//! `rune-el` and `rune`.

#![forbid(unsafe_code)]

use std::sync::{Arc, Mutex};

use rune_core::Waker;
use rune_core::machine::Effects;

use crate::auth_session::{AuthResult, AuthSessionOptions, DoneFn, Request};

/// An authentication session the runtime holds, from the request until it is answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub id: u64,
    pub options: AuthSessionOptions,
}

/// The runtime's single active authentication session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Idle,
    /// Asked for and validated; a host presents it next.
    Requested(Pending),
    /// A host has it on screen.
    Showing(Pending),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Asked(Pending),
    /// A host has started presenting the requested session.
    Shown,
    Answered(u64, AuthResult),
    /// The host cannot present an authentication session.
    Refused(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Session `id`'s callback runs with this result.
    Answer(u64, AuthResult),
}

pub fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match (std::mem::take(state), event) {
        (State::Idle, Event::Asked(mut p)) => match p.options.validate() {
            Ok((url, scheme)) => {
                p.options.url = url;
                p.options.callback_scheme = scheme;
                *state = State::Requested(p);
                Effects::none()
            }
            Err(why) => Effects::one(Effect::Answer(p.id, AuthResult::Failed(why))),
        },
        (busy, Event::Asked(p)) => {
            *state = busy;
            Effects::one(Effect::Answer(
                p.id,
                AuthResult::Failed("an authentication session is already open".into()),
            ))
        }
        (State::Requested(p), Event::Shown) => {
            *state = State::Showing(p);
            Effects::none()
        }
        (State::Requested(p) | State::Showing(p), Event::Refused(why)) => {
            Effects::one(Effect::Answer(p.id, AuthResult::Failed(why)))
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

/// Thread-safe channel where a host sends what its browser session answered. The answer waits for
/// the runtime's next frame, which `wake` asks for.
#[derive(Clone)]
pub struct Reply {
    id: u64,
    answered: Arc<Mutex<Vec<(u64, AuthResult)>>>,
    wake: Waker,
}

impl Reply {
    #[inline]
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn send(&self, result: AuthResult) {
        {
            let mut guard = self.answered.lock().unwrap_or_else(|e| e.into_inner());
            guard.push((self.id, result));
        }
        (self.wake)();
    }

    /// Returns `true` when this reply routes back into `sessions`'s answer queue.
    #[inline]
    pub fn ptr_eq(&self, sessions: &AuthSessions) -> bool {
        Arc::ptr_eq(&self.answered, &sessions.answered)
    }
}

/// What a host presents: the validated options and where its answer goes.
pub struct Shown {
    pub id: u64,
    pub options: AuthSessionOptions,
    pub reply: Reply,
}

/// The runtime's authentication session and the callbacks waiting on it.
#[derive(Default)]
pub struct AuthSessions {
    state: State,
    next: u64,
    callbacks: Vec<(u64, DoneFn)>,
    answered: Arc<Mutex<Vec<(u64, AuthResult)>>>,
}

impl AuthSessions {
    pub fn request(
        &mut self,
        request: Request,
        native_overlay: bool,
        mut on_answer: impl FnMut(DoneFn, AuthResult),
    ) {
        self.next += 1;
        let id = self.next;
        self.callbacks.push((id, request.on_done));
        self.step_with(
            Event::Asked(Pending {
                id,
                options: request.options,
            }),
            &mut on_answer,
        );
        if native_overlay {
            self.refuse("overlays cannot open an authentication session", on_answer);
        }
    }

    #[inline]
    pub fn is_requested(&self) -> bool {
        matches!(self.state, State::Requested(_))
    }

    #[inline]
    pub fn pending(&self) -> Option<&AuthSessionOptions> {
        match &self.state {
            State::Idle => None,
            State::Requested(p) | State::Showing(p) => Some(&p.options),
        }
    }

    /// Whether a host has queued an answer that hasn't been drained into `frame.queue` yet.
    #[inline]
    pub fn has_answers(&self) -> bool {
        if !crate::el::used::auth_session_used() {
            return false;
        }
        let guard = self.answered.lock().unwrap_or_else(|e| e.into_inner());
        !guard.is_empty()
    }

    /// The session for the host to present, marked shown, with its answer's way back.
    pub fn take(
        &mut self,
        wake: Waker,
        on_answer: impl FnMut(DoneFn, AuthResult),
    ) -> Option<Shown> {
        let State::Requested(p) = &self.state else {
            return None;
        };
        let (id, options) = (p.id, p.options.clone());
        self.step_with(Event::Shown, on_answer);
        Some(Shown {
            id,
            options,
            reply: Reply {
                id,
                answered: Arc::clone(&self.answered),
                wake,
            },
        })
    }

    /// Answers a session this host cannot present.
    pub fn refuse(&mut self, why: &str, on_answer: impl FnMut(DoneFn, AuthResult)) {
        if !matches!(self.state, State::Idle) {
            self.step_with(Event::Refused(why.into()), on_answer);
        }
    }

    /// Cancels any open or waiting session with [`AuthResult::Cancelled`].
    pub fn dismiss(&mut self, on_answer: impl FnMut(DoneFn, AuthResult)) {
        self.answer(AuthResult::Cancelled, on_answer);
    }

    pub fn drop_all(&mut self) {
        self.state = State::Idle;
        self.callbacks.clear();
        let mut guard = self.answered.lock().unwrap_or_else(|e| e.into_inner());
        guard.clear();
    }

    /// Drains what the host answered since the last frame. Returns `true` when at least one active
    /// answer was delivered to `on_answer`.
    pub fn take_answers(&mut self, mut on_answer: impl FnMut(DoneFn, AuthResult)) -> bool {
        if !crate::el::used::auth_session_used() {
            return false;
        }
        let answered = {
            let mut guard = self.answered.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_empty() {
                return false;
            }
            std::mem::take(&mut *guard)
        };
        let mut any = false;
        for (id, result) in answered {
            any |= self.step_with(Event::Answered(id, result), &mut on_answer);
        }
        any
    }

    pub fn resolve(
        &mut self,
        result: AuthResult,
        on_answer: impl FnMut(DoneFn, AuthResult),
    ) -> Result<(), String> {
        if self.answer(result, on_answer) {
            Ok(())
        } else {
            Err("no authentication session is open".into())
        }
    }

    fn answer(
        &mut self,
        result: AuthResult,
        mut on_answer: impl FnMut(DoneFn, AuthResult),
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

    fn step_with(&mut self, event: Event, mut on_answer: impl FnMut(DoneFn, AuthResult)) -> bool {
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
