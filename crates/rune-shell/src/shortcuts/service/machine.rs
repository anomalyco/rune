//! The service's state: whether an App has a host, and what its engine holds. These are two
//! enums because they live in different places. The attachment is read from any thread, while
//! a macOS or Windows engine never leaves its own, and a Linux engine sits in its own slot, whose
//! lock a closing backend holds so that nothing reaches the next engine until its chords are free.

use super::super::{Shortcut, ShortcutError, ShortcutId, Trigger};
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use super::super::ShortcutModifier;
use crate::{machine::Effects, runtime::Waker};
use rune_core::fx::FxHashMap;
use std::{mem, thread::ThreadId};

#[doc(hidden)] pub type Registrations = FxHashMap<ShortcutId, Trigger>;

/// Whether an App has a host. `J` is a call waiting for the owner thread.
#[doc(hidden)] pub enum Attachment<J> {
    /// No host has attached yet.
    Detached,
    /// `host` is the routed host's generation: the wake is its, and only it takes `jobs`.
    Attached { owner: ThreadId, wake: Waker, host: u64, jobs: Vec<J> },
    /// The host closed. Calls are refused, and a later host can still attach.
    Closed,
}

// Linux calls reach the engine directly, so nothing posts or drains there.
#[cfg_attr(target_os = "linux", allow(dead_code))]
#[doc(hidden)] pub enum AttachEvent<J> {
    Attach { owner: ThreadId, wake: Waker, host: u64 },
    /// A call from `from`. When `shared`, any thread can reach the engine, so none waits.
    Call { from: ThreadId, shared: bool },
    /// The job of a call told to `Wait`, sent under the same lock.
    Post(J),
    /// The host of generation `host` asks for the waiting calls. Only the routed host gets them.
    Drain { host: u64 },
    Close,
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
#[doc(hidden)] pub enum AttachEffect<J> {
    /// Nothing is attached: the call fails with `NotRunning`.
    Refuse,
    /// Run the call on this thread.
    Run { wake: Waker },
    /// Post a job and wait for the owner to run it.
    Wait,
    Wake(Waker),
    /// Run these on the owner thread.
    Jobs(Vec<J>),
    /// The host closed: release its waiting callers.
    Release(Vec<J>),
}

#[doc(hidden)] pub fn step_attachment<J>(state: &mut Attachment<J>, event: AttachEvent<J>) -> Effects<AttachEffect<J>> {
    match event {
        AttachEvent::Attach { owner, wake, host } => {
            // Callers already waiting stay queued for the new host, which only its own wake
            // brings to them: the old host's wake now drains nothing.
            let jobs = match state { Attachment::Attached { jobs, .. } => mem::take(jobs), _ => Vec::new() };
            let effects = if jobs.is_empty() { Effects::none() } else { Effects::one(AttachEffect::Wake(wake.clone())) };
            *state = Attachment::Attached { owner, wake, host, jobs };
            effects
        }
        AttachEvent::Call { from, shared } => match state {
            Attachment::Attached { owner, wake, .. } if shared || *owner == from => Effects::one(AttachEffect::Run { wake: wake.clone() }),
            Attachment::Attached { .. } => Effects::one(AttachEffect::Wait),
            _ => Effects::one(AttachEffect::Refuse),
        },
        AttachEvent::Post(job) => match state {
            Attachment::Attached { wake, jobs, .. } => {
                jobs.push(job);
                Effects::one(AttachEffect::Wake(wake.clone()))
            }
            _ => Effects::none(),
        },
        AttachEvent::Drain { host: asking } => match state {
            Attachment::Attached { host, jobs, .. } if *host == asking && !jobs.is_empty() => Effects::one(AttachEffect::Jobs(mem::take(jobs))),
            _ => Effects::none(),
        },
        AttachEvent::Close => match mem::replace(state, Attachment::Closed) {
            Attachment::Attached { jobs, .. } => Effects::one(AttachEffect::Release(jobs)),
            _ => Effects::none(),
        },
    }
}

/// What an engine holds. `N` is the native backend.
#[doc(hidden)] pub enum Bindings<N> {
    /// Headless: registrations are virtual and no backend ever connects.
    Virtual(Registrations),
    /// No backend. Nothing is registered, and nothing connects until something is.
    Disconnected,
    /// A backend and what it holds, which is nothing only until a first registration settles.
    Connected { native: N, registrations: Registrations },
}

impl<N> Bindings<N> {
    /// The registration of `shortcut`, if this engine holds one.
    #[doc(hidden)] pub fn find(&self, shortcut: &Shortcut) -> Option<ShortcutId> {
        let (Self::Virtual(registrations) | Self::Connected { registrations, .. }) = self else { return None };
        registrations.iter().find(|(_, trigger)| matches!(trigger, Trigger::Chord(s) if s == shortcut)).map(|(id, _)| *id)
    }

    /// The double-press registration matching `modifier`, if this engine holds one.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn find_double_press(&self, modifier: ShortcutModifier) -> Option<ShortcutId> {
        let (Self::Virtual(registrations) | Self::Connected { registrations, .. }) = self else { return None };
        registrations.iter().find(|(_, trigger)| {
            matches!(trigger, Trigger::DoublePress(d) if d.modifier().matches_key(modifier))
        }).map(|(id, _)| *id)
    }

    /// True if any registration in this engine conflicts with `trigger`.
    #[doc(hidden)] pub fn has_conflict(&self, trigger: &Trigger) -> bool {
        let (Self::Virtual(registrations) | Self::Connected { registrations, .. }) = self else { return false };
        has_conflict(registrations, trigger)
    }
}

fn has_conflict(registrations: &Registrations, trigger: &Trigger) -> bool {
    registrations.values().any(|existing| existing.conflicts_with(trigger))
}

#[doc(hidden)] pub enum BindEvent<N> {
    /// `claimed`: another App in this process holds a conflicting trigger.
    Register { id: ShortcutId, trigger: Trigger, claimed: bool },
    /// The backend asked for by `Connect` opened.
    Opened { native: N, id: ShortcutId, trigger: Trigger },
    /// The backend accepted a `Bind`.
    Bound { id: ShortcutId, trigger: Trigger },
    /// The backend refused a `Bind`.
    Rejected(ShortcutError),
    Unregister(ShortcutId),
    /// The backend carried out an `Unbind`.
    Unbound(ShortcutId),
    Release,
}

#[doc(hidden)] pub enum BindEffect<N> {
    /// The operation fails with this error.
    Refuse(ShortcutError),
    /// Open a backend, then answer `Opened`.
    Connect { id: ShortcutId, trigger: Trigger },
    /// Register with the backend, then answer `Bound` or `Rejected`.
    Bind { id: ShortcutId, trigger: Trigger },
    /// Unregister from the backend, then answer `Unbound`.
    Unbind(ShortcutId),
    /// Record the trigger against this App for the whole process.
    Claim { id: ShortcutId, trigger: Trigger },
    Disclaim(ShortcutId),
    DisclaimAll(Registrations),
    /// Close this backend.
    Disconnect(N),
}

#[doc(hidden)] pub fn step_bindings<N>(state: &mut Bindings<N>, event: BindEvent<N>) -> Effects<BindEffect<N>> {
    match event {
        BindEvent::Register { id, trigger, claimed } => match state {
            Bindings::Virtual(registrations) => {
                if has_conflict(registrations, &trigger) { return Effects::one(BindEffect::Refuse(ShortcutError::Conflict)); }
                registrations.insert(id, trigger);
                Effects::none()
            }
            Bindings::Disconnected if claimed => Effects::one(BindEffect::Refuse(ShortcutError::Conflict)),
            Bindings::Disconnected => Effects::one(BindEffect::Connect { id, trigger }),
            Bindings::Connected { registrations, .. } => {
                if claimed || has_conflict(registrations, &trigger) { return Effects::one(BindEffect::Refuse(ShortcutError::Conflict)); }
                Effects::one(BindEffect::Bind { id, trigger })
            }
        },
        BindEvent::Opened { native, id, trigger } => {
            *state = Bindings::Connected { native, registrations: FxHashMap::default() };
            Effects::one(BindEffect::Bind { id, trigger })
        }
        BindEvent::Bound { id, trigger } => {
            let Bindings::Connected { registrations, .. } = state else { return Effects::none() };
            registrations.insert(id, trigger.clone());
            Effects::one(BindEffect::Claim { id, trigger })
        }
        BindEvent::Rejected(error) => {
            let mut effects = Effects::none();
            effects.extend(disconnect_if_empty(state));
            effects.push(BindEffect::Refuse(error));
            effects
        }
        BindEvent::Unregister(id) => match state {
            Bindings::Virtual(registrations) => match registrations.remove(&id) {
                Some(_) => Effects::none(),
                None => Effects::one(BindEffect::Refuse(ShortcutError::UnknownId)),
            },
            Bindings::Connected { registrations, .. } if registrations.contains_key(&id) => Effects::one(BindEffect::Unbind(id)),
            _ => Effects::one(BindEffect::Refuse(ShortcutError::UnknownId)),
        },
        BindEvent::Unbound(id) => {
            let Bindings::Connected { registrations, .. } = state else { return Effects::none() };
            registrations.remove(&id);
            // The backend retires before its claim goes, so no App can take the trigger while
            // this one's native grab is still live.
            let mut effects = Effects::none();
            effects.extend(disconnect_if_empty(state));
            effects.push(BindEffect::Disclaim(id));
            effects
        }
        BindEvent::Release => match state {
            Bindings::Virtual(registrations) => {
                registrations.clear();
                Effects::none()
            }
            Bindings::Disconnected => Effects::none(),
            Bindings::Connected { .. } => {
                let Bindings::Connected { native, registrations } = mem::replace(state, Bindings::Disconnected) else { return Effects::none() };
                Effects::two(BindEffect::Disconnect(native), BindEffect::DisclaimAll(registrations))
            }
        },
    }
}

/// Close the connection when nothing is left on it.
fn disconnect_if_empty<N>(state: &mut Bindings<N>) -> Option<BindEffect<N>> {
    if !matches!(state, Bindings::Connected { registrations, .. } if registrations.is_empty()) { return None; }
    match mem::replace(state, Bindings::Disconnected) {
        Bindings::Connected { native, .. } => Some(BindEffect::Disconnect(native)),
        _ => None,
    }
}
