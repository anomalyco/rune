use std::{borrow::Cow, sync::Mutex};

use rune_core::fx::FxHashMap;

use super::{Connect, system_owner_via_hook};
use super::machine::{BindEffect, BindEvent, Bindings, step_bindings};
use crate::shortcuts::{
    DoublePress, NativeBackend, Shortcut, ShortcutDetails, ShortcutError, ShortcutId, Sink, Trigger,
};

/// Every App's native registrations in this process, with the App's title, so a conflict
/// between two Apps can name its owner. Headless registrations stay out of it.
#[doc(hidden)] pub static NATIVE: Mutex<Vec<(ShortcutId, Trigger, Cow<'static, str>)>> = Mutex::new(Vec::new());

#[doc(hidden)] pub struct Engine {
    #[doc(hidden)] pub title: Cow<'static, str>,
    #[doc(hidden)] pub wayland: bool,
    #[doc(hidden)] pub sink: Sink,
    #[doc(hidden)] pub connect: Connect,
    #[doc(hidden)] pub bindings: Bindings<NativeBackend>,
}

impl Engine {
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn register(&mut self, id: ShortcutId, shortcut: Shortcut) -> Result<(), ShortcutError> {
        self.register_trigger(id, Trigger::Chord(shortcut), ShortcutDetails::default())
    }

    #[doc(hidden)] pub fn register_trigger(&mut self, id: ShortcutId, trigger: Trigger, details: ShortcutDetails) -> Result<(), ShortcutError> {
        // Another App in this process holds a conflicting trigger; some backends (the portal) wouldn't refuse.
        let claimed = !matches!(self.bindings, Bindings::Virtual(_))
            && NATIVE.lock().unwrap().iter().any(|(_, existing, _)| existing.conflicts_with(&trigger));
        self.apply(BindEvent::Register { id, trigger, claimed }, &details)
    }

    #[doc(hidden)] pub fn register_batch(&mut self, items: Vec<(ShortcutId, Trigger, ShortcutDetails)>) -> Vec<Result<(), ShortcutError>> {
        if items.is_empty() { return Vec::new(); }
        if items.len() == 1 {
            let (id, trigger, details) = items.into_iter().next().unwrap();
            return vec![self.register_trigger(id, trigger, details)];
        }
        if matches!(self.bindings, Bindings::Virtual(_)) {
            return items.into_iter().map(|(id, trigger, details)| self.register_trigger(id, trigger, details)).collect();
        }
        let mut results = vec![Ok(()); items.len()];
        let mut chords: Vec<(usize, ShortcutId, Shortcut, ShortcutDetails)> = Vec::new();
        let mut doubles: Vec<(usize, ShortcutId, DoublePress, ShortcutDetails)> = Vec::new();
        let mut accepted: Vec<Trigger> = Vec::new();
        {
            let native_claims = NATIVE.lock().unwrap();
            for (idx, (id, trigger, details)) in items.into_iter().enumerate() {
                let duplicate = native_claims.iter().any(|(_, t, _)| t.conflicts_with(&trigger))
                    || self.bindings.has_conflict(&trigger)
                    || accepted.iter().any(|t| t.conflicts_with(&trigger));
                if duplicate {
                    results[idx] = Err(ShortcutError::Conflict);
                } else {
                    accepted.push(trigger.clone());
                    match trigger {
                        Trigger::Chord(shortcut) => chords.push((idx, id, shortcut, details)),
                        Trigger::DoublePress(dp) => doubles.push((idx, id, dp, details)),
                    }
                }
            }
        }
        if chords.is_empty() && doubles.is_empty() { return results; }
        if matches!(self.bindings, Bindings::Disconnected) {
            match (self.connect)(self.wayland, self.sink.clone()) {
                Ok(native) => self.bindings = Bindings::Connected { native, registrations: FxHashMap::default() },
                Err(error) => {
                    for (idx, ..) in chords { results[idx] = Err(error.clone()); }
                    for (idx, ..) in doubles { results[idx] = Err(error.clone()); }
                    return results;
                }
            }
        }
        let empty = ShortcutDetails::default();
        if !chords.is_empty() {
            let batch_items: Vec<(ShortcutId, Shortcut, ShortcutDetails)> =
                chords.iter().map(|(_, id, s, d)| (*id, s.clone(), d.clone())).collect();
            let outcomes = self.native().register_batch(&batch_items);
            for ((idx, id, shortcut, _), outcome) in chords.into_iter().zip(outcomes) {
                match outcome {
                    Ok(()) => { self.apply(BindEvent::Bound { id, trigger: Trigger::Chord(shortcut) }, &empty).ok(); }
                    Err(error) => results[idx] = Err(error),
                }
            }
        }
        for (idx, id, dp, details) in doubles {
            match self.native().register_double_press(id, dp, details.wants_release) {
                Ok(()) => { self.apply(BindEvent::Bound { id, trigger: Trigger::DoublePress(dp) }, &empty).ok(); }
                Err(error) => results[idx] = Err(error),
            }
        }
        if matches!(&self.bindings, Bindings::Connected { registrations, .. } if registrations.is_empty()) {
            self.apply(BindEvent::Rejected(ShortcutError::Unsupported), &empty).ok();
        }
        results
    }

    #[doc(hidden)] pub fn unregister(&mut self, id: ShortcutId) -> Result<(), ShortcutError> {
        self.apply(BindEvent::Unregister(id), &ShortcutDetails::default())
    }

    /// Who holds `shortcut`: this App, another App in this process, or the platform.
    /// Headless engines answer only for their own virtual registrations.
    #[doc(hidden)] pub fn owner(&self, shortcut: &Shortcut) -> Option<String> {
        if self.bindings.find(shortcut).is_some() { return Some(self.title.as_ref().to_owned()); }
        if matches!(self.bindings, Bindings::Virtual(_)) { return None; }
        let other = NATIVE.lock().unwrap().iter()
            .find(|(_, trigger, _)| matches!(trigger, Trigger::Chord(s) if s == shortcut))
            .map(|(.., title)| title.as_ref().to_owned());
        other.or_else(|| system_owner_via_hook(shortcut))
    }

    #[doc(hidden)] pub fn release(&mut self) {
        self.apply(BindEvent::Release, &ShortcutDetails::default()).ok();
    }

    fn native(&mut self) -> &mut NativeBackend {
        let Bindings::Connected { native, .. } = &mut self.bindings else { unreachable!("the machine only asks a connected engine") };
        native
    }

    /// Steps the bindings and carries out what they ask for, answering with what came of it.
    fn apply(&mut self, event: BindEvent<NativeBackend>, details: &ShortcutDetails) -> Result<(), ShortcutError> {
        let mut answer = Ok(());
        for effect in step_bindings(&mut self.bindings, event) {
            match effect {
                BindEffect::Refuse(error) => answer = Err(error),
                BindEffect::Connect { id, trigger } => answer = match (self.connect)(self.wayland, self.sink.clone()) {
                    Ok(native) => self.apply(BindEvent::Opened { native, id, trigger }, details),
                    Err(error) => Err(error),
                },
                BindEffect::Bind { id, trigger } => {
                    let result = match &trigger {
                        Trigger::Chord(shortcut) => self.native().register_with(id, shortcut, details),
                        Trigger::DoublePress(dp) => self.native().register_double_press(id, *dp, details.wants_release),
                    };
                    answer = match result {
                        Ok(()) => self.apply(BindEvent::Bound { id, trigger }, details),
                        Err(error) => self.apply(BindEvent::Rejected(error), details),
                    };
                }
                BindEffect::Unbind(id) => answer = match self.native().unregister(id) {
                    Ok(()) => self.apply(BindEvent::Unbound(id), details),
                    Err(error) => Err(error),
                },
                BindEffect::Claim { id, trigger } => NATIVE.lock().unwrap().push((id, trigger, self.title.clone())),
                BindEffect::Disclaim(id) => NATIVE.lock().unwrap().retain(|(native, ..)| *native != id),
                BindEffect::DisclaimAll(registrations) => NATIVE.lock().unwrap().retain(|(id, ..)| !registrations.contains_key(id)),
                // Drop the connection/listener when the last registration goes away.
                BindEffect::Disconnect(native) => drop(native),
            }
        }
        answer
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // No native shortcut can be registered unless `SHORTCUTS_HOOK` was installed; gating here
        // lets Thin LTO dead-strip `Engine::release` and the platform shortcut backends when an app
        // registers zero global shortcuts.
        if let Some(h) = super::SHORTCUTS_HOOK.get() {
            (h.release)(self);
        } else {
            #[cfg(any(test, feature = "test-hooks"))]
            self.release();
        }
    }
}
