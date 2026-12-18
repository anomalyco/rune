use std::borrow::Cow;
#[cfg(not(target_os = "linux"))]
use std::sync::atomic::AtomicUsize;
use std::sync::{
    Arc, Mutex, OnceLock, Weak,
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
};

use rune_core::fx::FxHashMap;

use super::delivery::{Delivery, Handler, queue_synthetic_release};
use super::machine::Attachment;
use super::{Control, Stamp};
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use crate::shortcuts::ShortcutModifier;
use crate::shortcuts::{Shortcut, ShortcutDetails, ShortcutError, ShortcutId, ShortcutPhase, Trigger};

#[doc(hidden)] pub use crate::app::shell_hooks::ShortcutsCore as HubCore;

type Pending = (Result<Trigger, ShortcutError>, ShortcutDetails, Handler);

#[cfg(not(target_os = "linux"))]
static NEXT_OWNER: AtomicUsize = AtomicUsize::new(1);
static NEXT_ID: AtomicU32 = AtomicU32::new(1);

#[doc(hidden)] pub struct HubCoreInner {
    #[doc(hidden)] pub control: Arc<Control>,
    errors: Mutex<Vec<ShortcutError>>,
    #[doc(hidden)] pub title: OnceLock<Cow<'static, str>>,
    unmodified: AtomicBool,
}

impl Default for HubCoreInner {
    fn default() -> Self {
        Self {
            control: Arc::new(Control {
                #[cfg(not(target_os = "linux"))]
                key: NEXT_OWNER.fetch_add(1, Ordering::Relaxed),
                attachment: Mutex::new(Attachment::Detached),
                #[cfg(target_os = "linux")]
                engine: Mutex::default(),
                hosts: AtomicU64::new(0),
                generation: AtomicU64::new(0),
            }),
            errors: Mutex::default(),
            title: OnceLock::new(),
            unmodified: AtomicBool::new(false),
        }
    }
}

impl crate::app::shell_hooks::ShortcutsCoreHost for HubCoreInner {
    fn as_any(&self) -> &dyn std::any::Any { self }
    fn fire(&self, shortcut: &Shortcut) -> Result<(), ShortcutError> { Self::fire(self, shortcut) }
    fn fire_phase(&self, shortcut: &Shortcut, phase: ShortcutPhase) -> Result<(), ShortcutError> { Self::fire_phase(self, shortcut, phase) }
    #[cfg(any(test, feature = "test-hooks"))]
    fn fire_double_press(&self, modifier: ShortcutModifier, phase: ShortcutPhase) -> Result<(), ShortcutError> { Self::fire_double_press(self, modifier, phase) }
    fn named(&self, title: Cow<'static, str>) { Self::named(self, title); }
}

#[doc(hidden)] pub trait ShortcutsCoreExt {
    fn inner(&self) -> &HubCoreInner;
}

impl ShortcutsCoreExt for HubCore {
    fn inner(&self) -> &HubCoreInner {
        self.as_any().downcast_ref::<HubCoreInner>().expect("ShortcutsCore backing type")
    }
}

#[doc(hidden)] pub struct Hub {
    #[doc(hidden)] pub core: Arc<HubCore>,
    pending: Mutex<Vec<Pending>>,
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub handlers: Arc<Mutex<FxHashMap<ShortcutId, (Stamp, Handler)>>>,
    #[doc(hidden)] pub active_delivery: Arc<Mutex<Option<Weak<Delivery>>>>,
}

impl Hub {
    #[doc(hidden)] pub fn from_core(core: Arc<HubCore>) -> Self {
        Self {
            core,
            pending: Mutex::default(),
            handlers: Arc::default(),
            active_delivery: Arc::default(),
        }
    }
}

impl std::ops::Deref for Hub {
    type Target = HubCoreInner;
    fn deref(&self) -> &HubCoreInner { self.core.inner() }
}

#[cfg_attr(not(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub trait ShortcutsHubExt {
    fn hub(&self) -> &Hub;
}

impl<S: 'static> ShortcutsHubExt for crate::app::shell_hooks::ShortcutsHub<S> {
    fn hub(&self) -> &Hub {
        self.get_or_init_hub(HubCoreInner::new_erased, Hub::from_core)
    }
}

impl HubCoreInner {
    #[doc(hidden)] pub fn new_erased() -> Arc<HubCore> {
        Arc::new(HubCore::from_host(Box::new(Self::default())))
    }
    fn prepare_register(&self, trigger: &Trigger) -> Result<(ShortcutId, Stamp), ShortcutError> {
        match trigger {
            Trigger::Chord(shortcut) => {
                if !self.unmodified.load(Ordering::Relaxed) { shortcut.require_modifier()?; }
            }
            Trigger::DoublePress(dp) => dp.validate()?,
        }
        let id = NEXT_ID.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map(ShortcutId).map_err(|_| ShortcutError::Backend("shortcut id space exhausted".into()))?;
        Ok((id, Stamp::default()))
    }

    fn commit_register(&self, id: ShortcutId, trigger: Trigger, details: ShortcutDetails, stamp: Stamp) -> Result<(), ShortcutError> {
        self.control.call_stamped(Some(stamp), move |engine| engine.register_trigger(id, trigger, details))
    }

    fn commit_register_batch(
        &self,
        items: Vec<(ShortcutId, Trigger, ShortcutDetails)>,
        stamps: &[Stamp],
    ) -> Result<Vec<Result<(), ShortcutError>>, ShortcutError> {
        self.control.call_stamped_many(stamps, move |engine| Ok(engine.register_batch(items)))
    }

    fn unregister_engine(&self, id: ShortcutId, remove: Box<dyn FnOnce() + Send>) -> Result<(), ShortcutError> {
        self.control.call(move |engine| {
            engine.unregister(id)?;
            remove();
            Ok(())
        })
    }

    #[doc(hidden)] pub fn errors(&self) -> Vec<ShortcutError> { std::mem::take(&mut self.errors.lock().unwrap()) }

    fn record_error(&self, error: ShortcutError) {
        eprintln!("rune: {error}");
        self.errors.lock().unwrap().push(error);
    }

    #[doc(hidden)] pub fn named(&self, title: Cow<'static, str>) { self.title.set(title).ok(); }

    #[doc(hidden)] pub fn allow_unmodified(&self) { self.unmodified.store(true, Ordering::Relaxed); }

    #[doc(hidden)] pub fn owner(&self, shortcut: &Shortcut) -> Option<String> {
        let shortcut = shortcut.clone();
        self.control.call(move |engine| Ok(engine.owner(&shortcut))).ok().flatten()
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn fire(&self, shortcut: &Shortcut) -> Result<(), ShortcutError> {
        self.fire_phase(shortcut, ShortcutPhase::Pressed)
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn fire_phase(&self, shortcut: &Shortcut, phase: ShortcutPhase) -> Result<(), ShortcutError> {
        super::register_shortcuts();
        let shortcut = shortcut.clone();
        let (id, sink) = self.control.call(move |engine| {
            let id = engine.bindings.find(&shortcut).ok_or(ShortcutError::UnknownId)?;
            Ok((id, engine.sink.clone()))
        })?;
        // Pressed/released as a backend would, holding nothing, so the wake runs under no lock.
        sink(id, phase, None);
        Ok(())
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn fire_double_press(&self, modifier: ShortcutModifier, phase: ShortcutPhase) -> Result<(), ShortcutError> {
        super::register_shortcuts();
        let (id, sink) = self.control.call(move |engine| {
            let id = engine.bindings.find_double_press(modifier).ok_or(ShortcutError::UnknownId)?;
            Ok((id, engine.sink.clone()))
        })?;
        sink(id, phase, None);
        Ok(())
    }
}

impl Hub {
    #[doc(hidden)] pub fn pending(&self, trigger: Result<Trigger, ShortcutError>, details: ShortcutDetails, handler: Handler) {
        super::register_shortcuts();
        self.pending.lock().unwrap().push((trigger, details, handler));
    }

    #[doc(hidden)] pub fn register(&self, trigger: Trigger, details: ShortcutDetails, handler: Handler) -> Result<ShortcutId, ShortcutError> {
        super::register_shortcuts();
        let (id, stamp) = self.core.inner().prepare_register(&trigger)?;
        self.handlers.lock().unwrap().insert(id, (stamp.clone(), handler));
        if let Err(e) = self.core.inner().commit_register(id, trigger, details, stamp) {
            self.handlers.lock().unwrap().remove(&id);
            return Err(e);
        }
        Ok(id)
    }

    #[doc(hidden)] pub fn unregister(&self, id: ShortcutId) -> Result<(), ShortcutError> {
        let handlers = self.handlers.clone();
        let active_delivery = self.active_delivery.clone();
        self.core.inner().unregister_engine(id, Box::new(move || {
            let removed = handlers.lock().unwrap().remove(&id);
            if let Some((_, handler)) = removed
                && handler.wants_release()
                && let Some(delivery) = active_delivery.lock().unwrap().as_ref().and_then(Weak::upgrade)
                && delivery.held.lock().unwrap().cancel(id) == Some(ShortcutPhase::Released)
            {
                queue_synthetic_release(delivery, id, handler);
            }
        }))
    }

    #[cfg(target_os = "linux")]
    #[doc(hidden)] pub fn has_pending(&self) -> bool { !self.pending.lock().unwrap().is_empty() }

    #[doc(hidden)] pub fn register_pending(&self) {
        let pending = std::mem::take(&mut *self.pending.lock().unwrap());
        if pending.is_empty() { return; }
        let mut outcomes: Vec<Option<ShortcutError>> = vec![None; pending.len()];
        let mut ready_indices = Vec::new();
        let mut ready_ids = Vec::new();
        let mut ready_items = Vec::new();
        let mut ready_stamps = Vec::new();
        for (idx, (trigger, details, handler)) in pending.into_iter().enumerate() {
            match trigger.and_then(|t| self.core.inner().prepare_register(&t).map(|(id, stamp)| (id, stamp, t))) {
                Ok((id, stamp, t)) => {
                    self.handlers.lock().unwrap().insert(id, (stamp.clone(), handler));
                    ready_indices.push(idx);
                    ready_ids.push(id);
                    ready_items.push((id, t, details));
                    ready_stamps.push(stamp);
                }
                Err(error) => outcomes[idx] = Some(error),
            }
        }
        if !ready_items.is_empty() {
            match self.core.inner().commit_register_batch(ready_items, &ready_stamps) {
                Ok(results) => {
                    let mut handlers = self.handlers.lock().unwrap();
                    for ((idx, id), result) in ready_indices.into_iter().zip(ready_ids).zip(results) {
                        if let Err(error) = result {
                            handlers.remove(&id);
                            outcomes[idx] = Some(error);
                        }
                    }
                }
                Err(error) => {
                    let mut handlers = self.handlers.lock().unwrap();
                    for (idx, id) in ready_indices.into_iter().zip(ready_ids) {
                        handlers.remove(&id);
                        outcomes[idx] = Some(error.clone());
                    }
                }
            }
        }
        for error in outcomes.into_iter().flatten() {
            self.core.inner().record_error(error);
        }
    }
}
