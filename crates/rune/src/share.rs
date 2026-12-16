//! The system's share sheet: [`Tx::share`]. iOS shows `UIActivityViewController`, macOS an
//! `NSSharingServicePicker` beside the element it is anchored to, and the web `navigator.share`
//! where the browser has it. Windows, Linux, Android, overlays and embedded views without host
//! support answer [`ShareError::Unsupported`]. Headless runs keep the request until a test or
//! driver answers it with [`Runtime::resolve_share`](crate::Runtime::resolve_share).

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use crate::Tx;
use crate::machine::Effects;
use crate::popup_menu::PopupAnchor;
use crate::runtime::Waker;

pub(crate) mod incoming;
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
pub(crate) mod macos;
#[cfg(all(not(feature = "desktop-shell"), target_os = "macos"))]
pub(crate) mod macos {
    #[inline(always)]
    pub(crate) fn forget(_sharing: &super::Sharing) {}
}
#[cfg(all(feature = "desktop-shell", target_arch = "wasm32"))]
pub(crate) mod web;
#[cfg(all(not(feature = "desktop-shell"), target_arch = "wasm32"))]
pub(crate) mod web {
    #[inline(always)]
    pub(crate) fn show(shown: super::Shown) {
        shown.reply.send(Err(super::ShareError::Unsupported(
            "share sheet requires the `desktop-shell` feature".into(),
        )));
    }
}

pub use incoming::SharedContent;

pub use rune_el::share::{Share, ShareError, ShareResult};
pub(crate) use rune_el::share::{Call, DoneFn, Request};

/// A share the runtime holds, from the request until it is answered.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Pending {
    pub(crate) id: u64,
    pub(crate) share: Share,
    #[cfg_attr(not(any(test, target_os = "ios", target_os = "macos", target_arch = "wasm32")), allow(dead_code))]
    pub(crate) anchor: PopupAnchor,
}

/// The runtime's one share sheet.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum State {
    #[default]
    Idle,
    /// Asked for; a host shows it next.
    Requested(Pending),
    /// A host has it on screen.
    Showing(Pending),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Event {
    Asked(Pending),
    /// A host has put the requested sheet on screen.
    Shown,
    Answered(u64, ShareResult),
    /// The host can't show a share sheet.
    Refused(String),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Effect {
    /// Share `id`'s callback runs with this result.
    Answer(u64, ShareResult),
}

pub(crate) fn step(state: &mut State, event: Event) -> Effects<Effect> {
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
#[cfg(any(test, target_os = "ios", target_os = "macos", target_arch = "wasm32"))]
#[derive(Clone)]
pub(crate) struct Reply {
    id: u64,
    answered: Rc<RefCell<Vec<(u64, ShareResult)>>>,
    wake: Waker,
}

#[cfg(any(test, target_os = "ios", target_os = "macos", target_arch = "wasm32"))]
impl Reply {
    pub(crate) fn send(&self, result: ShareResult) {
        self.answered.borrow_mut().push((self.id, result));
        (self.wake)();
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn of(&self, sharing: &Sharing) -> bool {
        Rc::ptr_eq(&self.answered, &sharing.answered)
    }
}

/// What a host shows: the share, where its anchor is in window points (none when its element is
/// gone), and where its answer goes.
#[cfg(any(test, target_os = "ios", target_os = "macos", target_arch = "wasm32"))]
pub(crate) struct Shown {
    pub(crate) share: Share,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) anchor: Option<[f32; 4]>,
    pub(crate) reply: Reply,
}

/// The runtime's share sheet and the callbacks waiting on it.
#[derive(Default)]
pub(crate) struct Sharing {
    state: State,
    next: u64,
    callbacks: Vec<(u64, DoneFn)>,
    answered: Rc<RefCell<Vec<(u64, ShareResult)>>>,
}

impl Sharing {
    pub(crate) fn request(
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
    pub(crate) fn is_requested(&self) -> bool {
        matches!(self.state, State::Requested(_))
    }

    /// Whether a host has queued a share answer that hasn't been drained into `frame.queue` yet.
    #[inline]
    pub(crate) fn has_answers(&self) -> bool {
        !self.answered.borrow().is_empty()
    }

    #[cfg(any(test, target_os = "ios", target_os = "macos", target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn requested_anchor(&self) -> Option<&PopupAnchor> {
        let State::Requested(p) = &self.state else {
            return None;
        };
        Some(&p.anchor)
    }

    /// The share for the host to show, marked shown, with its answer's way back.
    #[cfg(any(test, target_os = "ios", target_os = "macos", target_arch = "wasm32"))]
    pub(crate) fn take(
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
    pub(crate) fn refuse(&mut self, why: &str, on_answer: impl FnMut(DoneFn, ShareResult)) {
        if !matches!(self.state, State::Idle) {
            self.step_with(Event::Refused(why.into()), on_answer);
        }
    }

    /// Closes the native pickers showing this runtime's shares, which it answers itself.
    #[cfg(target_os = "macos")]
    pub(crate) fn forget_native(&self) {
        crate::runtime::hooks::share_forget_native(self);
    }

    pub(crate) fn dismiss(&mut self, on_answer: impl FnMut(DoneFn, ShareResult)) {
        self.answer(Ok(None), on_answer);
    }

    pub(crate) fn drop_all(&mut self) {
        self.state = State::Idle;
        self.callbacks.clear();
    }

    /// Drains what the hosts' sheets answered since the last frame. Returns `true` when at least
    /// one active share answer was delivered to `on_answer`.
    pub(crate) fn take_answers(&mut self, mut on_answer: impl FnMut(DoneFn, ShareResult)) -> bool {
        if !crate::runtime::hooks::share_registered() {
            return false;
        }
        let answered = std::mem::take(&mut *self.answered.borrow_mut());
        let mut any = false;
        for (id, result) in answered {
            any |= self.step_with(Event::Answered(id, result), &mut on_answer);
        }
        any
    }

    #[cfg(any(feature = "json", target_arch = "wasm32", test))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn to_json(&self) -> Option<serde_json::Value> {
        match &self.state {
            State::Idle => None,
            State::Requested(p) | State::Showing(p) => Some(p.share.to_json()),
        }
    }

    pub(crate) fn resolve(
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

    fn answer(&mut self, result: ShareResult, mut on_answer: impl FnMut(DoneFn, ShareResult)) -> bool {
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

/// Shows a window's requested share through `SHARE_HOOK`: no-op when no share API was used.
/// Returns `true` when an answer was queued immediately and the window should redraw to deliver it.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline]
pub(crate) fn show_in_window(
    rt: &mut crate::runtime::RuntimeCore,
    window: Option<&winit::window::Window>,
    wake: impl FnOnce() -> Waker,
) -> bool {
    crate::runtime::hooks::share_show_in_window(rt, window.map(|w| w as &dyn std::any::Any), wake)
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) fn show_in_window_impl(
    rt: &mut crate::runtime::RuntimeCore,
    window: Option<&winit::window::Window>,
    wake: Waker,
) -> bool {
    #[cfg(all(feature = "desktop-shell", target_os = "macos"))]
    {
        if let Some(window) = window
            && let Some(shown) = rt.take_share(wake)
        {
            macos::show(shown, window);
        }
        false
    }
    #[cfg(not(all(feature = "desktop-shell", target_os = "macos")))]
    {
        let _ = (window, wake);
        rt.refuse_share("this platform has no share sheet Rune can show");
        true
    }
}

#[cfg(test)]
mod tests;
