//! Per-canvas web (`wasm32`) coordinator synchronizing [`NativeViewDraw`]s and focus transitions
//! with `platform/web/bridge.js`.

use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};

use wasm_bindgen::{JsValue, prelude::*};

use super::super::focus::{FocusInbox, PlatformFocusEvent, ResponderCommand};
use super::super::{NativeViewDraw, NativeViewId, NativeViewInner};
use super::plan::{WebSlotPlan, build_frame_plan, responder_command_json, to_json};

#[wasm_bindgen(module = "/src/platform/web/bridge.js")]
extern "C" {
    #[wasm_bindgen(js_name = attachNativeView)]
    fn attach_native_view_js(
        handle: &JsValue,
        id: &str,
        clip_el: &web_sys::HtmlElement,
        container_el: &web_sys::HtmlElement,
    );
    #[wasm_bindgen(js_name = syncNativeViews)]
    fn sync_native_views_js(handle: &JsValue, json: &str);
    #[wasm_bindgen(js_name = focusNativeView)]
    fn focus_native_view_js(handle: &JsValue, json: &str);
    #[wasm_bindgen(js_name = hasNativeViewFocus)]
    fn has_native_view_focus_js(handle: &JsValue) -> bool;
    #[wasm_bindgen(js_name = detachNativeViews)]
    fn detach_native_views_js(handle: &JsValue);
}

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

/// Per-canvas coordinator managing hosted [`El::native_view`](crate::El::native_view) DOM overlay
/// wrappers and focus handoff for one Rune web bridge instance.
pub(crate) struct NativeViews {
    host_id: u64,
    handle: JsValue,
    tracked: Vec<Tracked>,
    last_plans: Vec<WebSlotPlan>,
    inbox: Rc<FocusInbox>,
}

impl NativeViews {
    pub(crate) fn new(handle: JsValue) -> Self {
        Self {
            host_id: next_host_id(),
            handle,
            tracked: Vec::new(),
            last_plans: Vec::new(),
            inbox: Rc::new(FocusInbox::default()),
        }
    }

    /// Installs the event-loop wake callback triggered when `NativeView::tabbed_out` pushes a
    /// focus transition into this canvas's inbox.
    pub(crate) fn set_wake(&self, wake: Rc<dyn Fn()>) {
        self.inbox.set_wake(Some(wake));
    }

    /// Schedules a deferred DOM focus transition (`Enter` or `Reclaim`) through `bridge.js`.
    pub(crate) fn schedule_focus(&self, cmd: ResponderCommand) {
        let json = responder_command_json(cmd);
        focus_native_view_js(&self.handle, &json);
    }

    /// Whether any focus transitions are queued in this canvas's [`FocusInbox`].
    #[inline]
    pub(crate) fn has_pending_focus_events(&self) -> bool {
        !self.inbox.is_empty()
    }

    /// Drains all focus transitions queued in this canvas's [`FocusInbox`].
    pub(crate) fn take_focus_events(&self) -> Vec<PlatformFocusEvent> {
        self.inbox.take_all()
    }

    /// Whether browser keyboard focus currently resides inside any hosted native view on this
    /// canvas.
    pub(crate) fn has_hosted_first_responder(&self) -> bool {
        has_native_view_focus_js(&self.handle)
    }

    /// Schedules reclaiming DOM focus back to Rune's canvas after a pointer press lands outside
    /// every hosted native view.
    pub(crate) fn schedule_reclaim_on_rune_press(&self) {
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
                .and_then(NativeViewDraw::upgrade_inner)
                .is_some_and(|inner| {
                    inner.backend.is_backed() && !inner.backend.is_attached_to(self.host_id)
                })
        })
    }

    /// Synchronizes hosted DOM overlay containers with `draws` (physical pixels), converting to
    /// CSS pixels via `scale` and shifting by `doc_y_offset` in `App::web_document` mode.
    pub(crate) fn sync(&mut self, draws: &[NativeViewDraw], scale: f32, doc_y_offset: f64) {
        let pruned_dead = self.tracked.iter().any(|t| t.weak.strong_count() == 0);
        if pruned_dead {
            self.tracked.retain(|t| t.weak.strong_count() > 0);
        }
        let plans = build_frame_plan(draws, scale, doc_y_offset);
        if plans.is_empty() && self.last_plans.is_empty() && !pruned_dead {
            return;
        }
        if !pruned_dead
            && plans == self.last_plans
            && !self.needs_attach_or_prune(draws, &plans)
        {
            return;
        }

        let mut effective = Vec::with_capacity(plans.len());
        for mut plan in plans {
            let Some(draw) = draws.iter().rev().find(|d| d.view_id == plan.view_id) else {
                continue;
            };
            let Some(inner) = draw.upgrade_inner() else {
                continue;
            };
            let Some((clip_el, container_el)) = inner.backend.dom_pair() else {
                continue;
            };
            *inner.inbox.borrow_mut() = Some(Rc::downgrade(&self.inbox));
            if !inner.backend.is_attached_to(self.host_id) {
                let id_str = plan.view_id.get().to_string();
                attach_native_view_js(&self.handle, &id_str, clip_el, container_el);
                inner.backend.set_attached_host(self.host_id);
            }
            if !self.tracked.iter().any(|t| t.id == plan.view_id) {
                self.tracked.push(Tracked {
                    id: plan.view_id,
                    weak: draw.weak.clone(),
                });
            }
            plan.z_index = u32::try_from(effective.len() + 1).unwrap_or(u32::MAX);
            effective.push(plan);
        }

        let json = to_json(&effective);
        sync_native_views_js(&self.handle, &json);
        self.last_plans = effective;
    }

    /// Detaches every tracked DOM slot wrapper from this canvas's overlay layer (preserving live
    /// [`NativeView`](super::super::NativeView) containers and their app-owned children) and
    /// removes the `[data-rune-native-views]` layer.
    pub(crate) fn detach_all(&mut self) {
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
        if had_any {
            detach_native_views_js(&self.handle);
        }
    }
}

impl Drop for NativeViews {
    fn drop(&mut self) {
        self.detach_all();
    }
}