//! Per-canvas web (`wasm32`) coordinator synchronizing [`NativeViewDraw`]s and focus transitions
//! with `platform/web/bridge.js`.

use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};

use wasm_bindgen::JsValue;

use super::super::focus::{FocusInbox, PlatformFocusEvent, ResponderCommand};
use super::super::{NativeViewDraw, NativeViewId, NativeViewInner, upgrade_inner};
use super::plan::{
    WebSlotPlan, build_frame_plan_with_under, build_shield_clip_path, encode_slot_updates,
    responder_command_json,
};

static NEXT_WEB_HOST_ID: AtomicU64 = AtomicU64::new(1);

fn next_host_id() -> u64 {
    loop {
        let id = NEXT_WEB_HOST_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

struct Tracked {
    id: NativeViewId,
    weak: Weak<NativeViewInner>,
}

/// Concrete per-canvas coordinator stored behind [`NativeViews`]'s lazy hook shell.
struct NativeViewsInner {
    host_id: u64,
    handle: JsValue,
    tracked: Vec<Tracked>,
    last_plans: Vec<WebSlotPlan>,
    last_shield: Option<String>,
    last_allow_under: bool,
    last_scale: f32,
    sync_nums: Vec<f64>,
    sync_clips: String,
    newly_attached: Vec<NativeViewId>,
    inbox: Rc<FocusInbox>,
}

impl NativeViewsInner {
    #[doc(hidden)] pub fn new(handle: JsValue) -> Self {
        Self {
            host_id: next_host_id(),
            handle,
            tracked: Vec::new(),
            last_plans: Vec::new(),
            last_shield: None,
            last_allow_under: false,
            last_scale: 0.0,
            sync_nums: Vec::new(),
            sync_clips: String::new(),
            newly_attached: Vec::new(),
            inbox: Rc::new(FocusInbox::default()),
        }
    }

    /// Installs the event-loop wake callback triggered when `NativeView::tabbed_out` pushes a
    /// focus transition into this canvas's inbox.
    #[doc(hidden)] pub fn set_wake(&self, wake: Rc<dyn Fn()>) {
        self.inbox.set_wake(Some(wake));
    }

    /// Schedules a deferred DOM focus transition (`Enter` or `Reclaim`) through `bridge.js`.
    #[doc(hidden)] pub fn schedule_focus(&self, cmd: ResponderCommand) {
        let json = responder_command_json(cmd);
        rune_host::platform::target_hooks::web_focus_native_view(&self.handle, &json);
    }

    /// Whether any focus transitions are queued in this canvas's [`FocusInbox`].
    #[inline]
    #[doc(hidden)] pub fn has_pending_focus_events(&self) -> bool {
        !self.inbox.is_empty()
    }

    /// Drains all focus transitions queued in this canvas's [`FocusInbox`].
    #[doc(hidden)] pub fn take_focus_events(&self) -> Vec<PlatformFocusEvent> {
        self.inbox.take_all()
    }

    /// Whether browser keyboard focus currently resides inside any hosted native view on this
    /// canvas.
    #[doc(hidden)] pub fn has_hosted_first_responder(&self) -> bool {
        rune_host::platform::target_hooks::web_has_native_view_focus(&self.handle)
    }

    /// Schedules reclaiming DOM focus back to Rune's canvas after a pointer press lands outside
    /// every hosted native view.
    #[doc(hidden)] pub fn schedule_reclaim_on_rune_press(&self) {
        self.schedule_focus(ResponderCommand::Reclaim { view: None });
    }

    fn needs_attach_or_prune(&self, draws: &[NativeViewDraw], plans: &[WebSlotPlan]) -> bool {
        if self.tracked.iter().any(|t| t.weak.strong_count() == 0) {
            return true;
        }
        plans.iter().any(|plan| {
            draws
                .iter()
                .rev()
                .find(|d| d.view_id == plan.view_id)
                .and_then(upgrade_inner)
                .is_some_and(|inner| {
                    inner.backend.is_backed() && !inner.backend.is_attached_to(self.host_id)
                })
        })
    }

    /// Synchronizes hosted DOM overlay containers with `draws` (physical pixels), converting to
    /// CSS pixels via `scale` and shifting by `doc_y_offset` in `App::web_document` mode.
    #[doc(hidden)] pub fn sync(
        &mut self,
        draws: &[NativeViewDraw],
        scale: f32,
        doc_y_offset: f64,
        allow_under: bool,
        layer_size: [f64; 2],
    ) {
        let pruned_dead = self.tracked.iter().any(|t| t.weak.strong_count() == 0);
        if pruned_dead {
            self.tracked.retain(|t| t.weak.strong_count() > 0);
        }
        let scale_changed = scale.to_bits() != self.last_scale.to_bits();
        let plans = build_frame_plan_with_under(draws, scale, doc_y_offset, allow_under);
        let has_under = plans.iter().any(|p| p.under && !p.inert && !p.fully_occluded);
        let mut next_shield = if has_under {
            build_shield_clip_path(draws, &plans, scale, doc_y_offset, layer_size)
        } else {
            None
        };
        if plans.is_empty()
            && self.last_plans.is_empty()
            && !pruned_dead
            && self.last_shield.is_none()
        {
            self.last_scale = scale;
            self.last_allow_under = allow_under;
            return;
        }
        if !pruned_dead
            && !scale_changed
            && allow_under == self.last_allow_under
            && plans == self.last_plans
            && next_shield == self.last_shield
            && !self.needs_attach_or_prune(draws, &plans)
        {
            return;
        }
        let planned_len = plans.len();

        self.newly_attached.clear();
        let mut effective = Vec::with_capacity(plans.len());
        for mut plan in plans {
            let Some(draw) = draws.iter().rev().find(|d| d.view_id == plan.view_id) else {
                continue;
            };
            let Some(inner) = upgrade_inner(draw) else {
                continue;
            };
            let Some((clip_el, container_el)) = inner.backend.dom_pair() else {
                continue;
            };
            *inner.inbox.borrow_mut() = Some(Rc::downgrade(&self.inbox));
            if !inner.backend.is_attached_to(self.host_id) {
                let id_str = plan.view_id.get().to_string();
                rune_host::platform::target_hooks::web_attach_native_view(
                    &self.handle,
                    &id_str,
                    clip_el.as_ref(),
                    container_el.as_ref(),
                    plan.under,
                );
                inner.backend.set_attached_host(self.host_id);
                self.newly_attached.push(plan.view_id);
            }
            if !self.tracked.iter().any(|t| t.id == plan.view_id) {
                self.tracked.push(Tracked {
                    id: plan.view_id,
                    weak: Rc::downgrade(&inner),
                });
            }
            plan.z_index = u32::try_from(effective.len() + 1).unwrap_or(u32::MAX);
            effective.push(plan);
        }

        encode_slot_updates(
            &self.last_plans,
            &effective,
            &self.newly_attached,
            scale_changed,
            &mut self.sync_nums,
            &mut self.sync_clips,
        );
        self.newly_attached.clear();
        if effective.len() != planned_len {
            next_shield = if effective.iter().any(|p| p.under && !p.inert && !p.fully_occluded) {
                build_shield_clip_path(draws, &effective, scale, doc_y_offset, layer_size)
            } else {
                None
            };
        }
        let shield_changed = next_shield != self.last_shield;
        if !self.sync_nums.is_empty() || pruned_dead || shield_changed {
            rune_host::platform::target_hooks::web_sync_native_views(
                &self.handle,
                f64::from(scale),
                pruned_dead,
                &self.sync_nums,
                &self.sync_clips,
                shield_changed,
                next_shield.as_deref().unwrap_or(""),
            );
        }
        self.last_scale = scale;
        self.last_allow_under = allow_under;
        self.last_shield = next_shield;
        self.last_plans = effective;
    }

    /// Detaches every tracked DOM slot wrapper from this canvas's overlay layer (preserving live
    /// [`NativeView`](super::super::NativeView) containers and their app-owned children) and
    /// removes the `[data-rune-native-views]` layer.
    #[doc(hidden)] pub fn detach_all(&mut self) {
        let had_any = !self.tracked.is_empty() || !self.last_plans.is_empty();
        for entry in self.tracked.drain(..) {
            if let Some(inner) = entry.weak.upgrade() {
                inner.backend.detach_from_host(self.host_id);
                let mut inbox = inner.inbox.borrow_mut();
                if inbox
                    .as_ref()
                    .and_then(Weak::upgrade)
                    .is_some_and(|rc| Rc::ptr_eq(&rc, &self.inbox))
                {
                    *inbox = None;
                }
            }
        }
        self.last_plans.clear();
        self.last_shield = None;
        self.last_allow_under = false;
        self.last_scale = 0.0;
        self.sync_nums.clear();
        self.sync_clips.clear();
        self.newly_attached.clear();
        if had_any {
            rune_host::platform::target_hooks::web_detach_native_views(&self.handle);
        }
    }
}

impl Drop for NativeViewsInner {
    fn drop(&mut self) {
        self.detach_all();
    }
}

#[allow(clippy::type_complexity)]
struct NativeViewWebHooks {
    create: fn(JsValue, Option<Rc<dyn Fn()>>) -> Box<dyn std::any::Any>,
    set_wake: fn(&dyn std::any::Any, Rc<dyn Fn()>),
    schedule_focus: fn(&dyn std::any::Any, ResponderCommand),
    has_pending_focus_events: fn(&dyn std::any::Any) -> bool,
    take_focus_events: fn(&dyn std::any::Any) -> Vec<PlatformFocusEvent>,
    has_hosted_first_responder: fn(&dyn std::any::Any) -> bool,
    schedule_reclaim_on_rune_press: fn(&dyn std::any::Any),
    sync: fn(&mut dyn std::any::Any, &[NativeViewDraw], f32, f64, bool, [f64; 2]),
    detach_all: fn(&mut dyn std::any::Any),
    drop_inner: fn(Box<dyn std::any::Any>),
}

static WEB_NATIVE_VIEW_HOOK: crate::runtime::hooks::HookSlot<NativeViewWebHooks> =
    crate::runtime::hooks::HookSlot::new();

fn create_impl(handle: JsValue, wake: Option<Rc<dyn Fn()>>) -> Box<dyn std::any::Any> {
    let inner = NativeViewsInner::new(handle);
    if let Some(wake) = wake {
        inner.set_wake(wake);
    }
    Box::new(inner)
}

fn downcast_ref(inner: &dyn std::any::Any) -> &NativeViewsInner {
    inner
        .downcast_ref::<NativeViewsInner>()
        .expect("web NativeViews hook state type mismatch")
}

fn downcast_mut(inner: &mut dyn std::any::Any) -> &mut NativeViewsInner {
    inner
        .downcast_mut::<NativeViewsInner>()
        .expect("web NativeViews hook state type mismatch")
}

fn set_wake_impl(inner: &dyn std::any::Any, wake: Rc<dyn Fn()>) {
    downcast_ref(inner).set_wake(wake);
}

fn schedule_focus_impl(inner: &dyn std::any::Any, cmd: ResponderCommand) {
    downcast_ref(inner).schedule_focus(cmd);
}

fn has_pending_focus_events_impl(inner: &dyn std::any::Any) -> bool {
    downcast_ref(inner).has_pending_focus_events()
}

fn take_focus_events_impl(inner: &dyn std::any::Any) -> Vec<PlatformFocusEvent> {
    downcast_ref(inner).take_focus_events()
}

fn has_hosted_first_responder_impl(inner: &dyn std::any::Any) -> bool {
    downcast_ref(inner).has_hosted_first_responder()
}

fn schedule_reclaim_on_rune_press_impl(inner: &dyn std::any::Any) {
    downcast_ref(inner).schedule_reclaim_on_rune_press();
}

fn sync_impl(
    inner: &mut dyn std::any::Any,
    draws: &[NativeViewDraw],
    scale: f32,
    doc_y: f64,
    allow_under: bool,
    layer_size: [f64; 2],
) {
    downcast_mut(inner).sync(draws, scale, doc_y, allow_under, layer_size);
}

fn detach_all_impl(inner: &mut dyn std::any::Any) {
    downcast_mut(inner).detach_all();
}

fn drop_inner_impl(boxed: Box<dyn std::any::Any>) {
    if let Ok(mut inner) = boxed.downcast::<NativeViewsInner>() {
        inner.detach_all();
    }
}

#[inline]
#[doc(hidden)] pub fn register_native_views() {
    if WEB_NATIVE_VIEW_HOOK.get().is_some() {
        return;
    }
    register_native_views_cold();
}

#[cold]
#[inline(never)]
fn register_native_views_cold() {
    WEB_NATIVE_VIEW_HOOK.register(NativeViewWebHooks {
        create: create_impl,
        set_wake: set_wake_impl,
        schedule_focus: schedule_focus_impl,
        has_pending_focus_events: has_pending_focus_events_impl,
        take_focus_events: take_focus_events_impl,
        has_hosted_first_responder: has_hosted_first_responder_impl,
        schedule_reclaim_on_rune_press: schedule_reclaim_on_rune_press_impl,
        sync: sync_impl,
        detach_all: detach_all_impl,
        drop_inner: drop_inner_impl,
    });
}

/// Per-canvas coordinator managing hosted [`El::native_view`](crate::El::native_view) DOM overlay
/// wrappers and focus handoff, lazily initialized through [`WEB_NATIVE_VIEW_HOOK`].
#[doc(hidden)] pub struct NativeViews {
    handle: JsValue,
    wake: std::cell::RefCell<Option<Rc<dyn Fn()>>>,
    inner: std::cell::RefCell<Option<Box<dyn std::any::Any>>>,
}

impl NativeViews {
    #[doc(hidden)] pub fn new(handle: JsValue) -> Self {
        Self {
            handle,
            wake: std::cell::RefCell::new(None),
            inner: std::cell::RefCell::new(None),
        }
    }

    #[doc(hidden)] pub fn set_wake(&self, wake: Rc<dyn Fn()>) {
        *self.wake.borrow_mut() = Some(Rc::clone(&wake));
        if let Some(inner) = self.inner.borrow().as_deref()
            && let Some(h) = WEB_NATIVE_VIEW_HOOK.get()
        {
            (h.set_wake)(inner, wake);
        }
    }

    #[doc(hidden)] pub fn schedule_focus(&self, cmd: ResponderCommand) {
        let Some(h) = WEB_NATIVE_VIEW_HOOK.get() else {
            return;
        };
        let mut slot = self.inner.borrow_mut();
        let inner = slot
            .get_or_insert_with(|| (h.create)(self.handle.clone(), self.wake.borrow().clone()));
        (h.schedule_focus)(inner.as_ref(), cmd);
    }

    #[inline]
    #[doc(hidden)] pub fn has_pending_focus_events(&self) -> bool {
        let slot = self.inner.borrow();
        let (Some(inner), Some(h)) = (slot.as_deref(), WEB_NATIVE_VIEW_HOOK.get()) else {
            return false;
        };
        (h.has_pending_focus_events)(inner)
    }

    #[doc(hidden)] pub fn take_focus_events(&self) -> Vec<PlatformFocusEvent> {
        let slot = self.inner.borrow();
        let (Some(inner), Some(h)) = (slot.as_deref(), WEB_NATIVE_VIEW_HOOK.get()) else {
            return Vec::new();
        };
        (h.take_focus_events)(inner)
    }

    #[doc(hidden)] pub fn has_hosted_first_responder(&self) -> bool {
        let slot = self.inner.borrow();
        let (Some(inner), Some(h)) = (slot.as_deref(), WEB_NATIVE_VIEW_HOOK.get()) else {
            return false;
        };
        (h.has_hosted_first_responder)(inner)
    }

    #[doc(hidden)] pub fn schedule_reclaim_on_rune_press(&self) {
        let slot = self.inner.borrow();
        let (Some(inner), Some(h)) = (slot.as_deref(), WEB_NATIVE_VIEW_HOOK.get()) else {
            return;
        };
        (h.schedule_reclaim_on_rune_press)(inner);
    }

    #[doc(hidden)] pub fn sync(
        &mut self,
        draws: &[NativeViewDraw],
        scale: f32,
        doc_y_offset: f64,
        allow_under: bool,
        layer_size: [f64; 2],
    ) {
        let slot = self.inner.get_mut();
        if slot.is_none() && draws.is_empty() {
            return;
        }
        let Some(h) = WEB_NATIVE_VIEW_HOOK.get() else {
            debug_assert!(
                draws.is_empty(),
                "NativeViews::sync dispatched without native view hook registered"
            );
            return;
        };
        let inner = slot
            .get_or_insert_with(|| (h.create)(self.handle.clone(), self.wake.borrow().clone()));
        (h.sync)(inner.as_mut(), draws, scale, doc_y_offset, allow_under, layer_size);
    }

    #[doc(hidden)] pub fn detach_all(&mut self) {
        if let Some(inner) = self.inner.get_mut().as_deref_mut()
            && let Some(h) = WEB_NATIVE_VIEW_HOOK.get()
        {
            (h.detach_all)(inner);
        }
    }
}

impl Drop for NativeViews {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.get_mut().take()
            && let Some(h) = WEB_NATIVE_VIEW_HOOK.get()
        {
            (h.drop_inner)(inner);
        }
    }
}
