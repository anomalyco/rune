//! UIKit `UIAccessibility` host, notification posting, observers, and `RuneView` action dispatch
//! (VoiceOver, Switch Control, and Voice Control).

#![allow(unsafe_code)]

use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::time::Duration;

use accesskit::NodeId;
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, ClassBuilder, ProtocolObject, Sel};
use objc2::{MainThreadMarker, sel};
use objc2_foundation::{
    NSMutableArray, NSNotification, NSNotificationCenter, NSObjectProtocol, NSString,
};
use rustc_hash::FxHashSet;

use crate::a11y::ios::{IosAdapter, IosNotification, IosTraits};
use crate::machine::Attempt;
use crate::platform::main_queue;
use crate::runtime::{HashMap, RuntimeCore, Waker};
use crate::time::Instant;

use super::display_link::WakeSlot;
use super::lifecycle::{ObserverDispatch, classify_observer_dispatch};
use super::machine::Event;
use super::view::{retain_live_view, step_view_retained, with_inner_mut};

mod element;

#[link(name = "UIKit", kind = "framework")]
unsafe extern "C" {
    static UIAccessibilityTraitNone: u64;
    static UIAccessibilityTraitButton: u64;
    static UIAccessibilityTraitLink: u64;
    static UIAccessibilityTraitImage: u64;
    static UIAccessibilityTraitSelected: u64;
    static UIAccessibilityTraitStaticText: u64;
    static UIAccessibilityTraitNotEnabled: u64;
    static UIAccessibilityTraitUpdatesFrequently: u64;
    static UIAccessibilityTraitSearchField: u64;
    static UIAccessibilityTraitAdjustable: u64;
    static UIAccessibilityTraitHeader: u64;
    static UIAccessibilityTraitTabBar: u64;
    static UIAccessibilityTraitAllowsDirectInteraction: u64;

    static UIAccessibilityScreenChangedNotification: u32;
    static UIAccessibilityLayoutChangedNotification: u32;
    static UIAccessibilityAnnouncementNotification: u32;
    static UIAccessibilityPageScrolledNotification: u32;

    fn UIAccessibilityPostNotification(notification: u32, argument: *const AnyObject);
    static UIAccessibilityDarkerSystemColorsStatusDidChangeNotification: &'static NSString;
    static UIAccessibilityReduceTransparencyStatusDidChangeNotification: &'static NSString;
    static UIAccessibilityBoldTextStatusDidChangeNotification: &'static NSString;
    static UIAccessibilityButtonShapesEnabledStatusDidChangeNotification: &'static NSString;
    static UIAccessibilityShouldDifferentiateWithoutColorDidChangeNotification: &'static NSString;
    static UIAccessibilityInvertColorsStatusDidChangeNotification: &'static NSString;

    fn UIAccessibilityIsVoiceOverRunning() -> Bool;
    fn UIAccessibilityIsSwitchControlRunning() -> Bool;
}

/// Registers UIKit `UIAccessibilityContainer` / `UIAccessibilityAction` overrides on `RuneView`.
pub(super) unsafe fn register_view_methods(builder: &mut ClassBuilder) {
    // SAFETY: all selector signatures match UIKit's `UIAccessibility` Objective-C ABI contracts.
    unsafe {
        builder.add_method(
            sel!(isAccessibilityElement),
            is_accessibility_element as extern "C" fn(*mut AnyObject, Sel) -> Bool,
        );
        builder.add_method(
            sel!(accessibilityElements),
            accessibility_elements as extern "C" fn(*mut AnyObject, Sel) -> *mut AnyObject,
        );
        builder.add_method(
            sel!(accessibilityScroll:),
            view_accessibility_scroll as extern "C" fn(*mut AnyObject, Sel, isize) -> Bool,
        );
        builder.add_method(
            sel!(accessibilityPerformEscape),
            view_accessibility_escape as extern "C" fn(*mut AnyObject, Sel) -> Bool,
        );
        builder.add_method(
            sel!(accessibilityPerformMagicTap),
            view_accessibility_magic_tap as extern "C" fn(*mut AnyObject, Sel) -> Bool,
        );
    }
}

/// A UIKit accessibility notification queued during a `RuneView` borrow and posted only after
/// the borrow ends so synchronous UIKit re-queries (`accessibilityElements`) never re-enter
/// `RefCell::borrow_mut`.
pub(super) enum PendingNotification {
    Announcement(String),
    Element {
        notification: u32,
        element: Option<Retained<AnyObject>>,
    },
}

impl PendingNotification {
    fn page_scrolled() -> Self {
        // SAFETY: `UIAccessibilityPageScrolledNotification` is an immutable UIKit framework global.
        let notification = unsafe { UIAccessibilityPageScrolledNotification };
        Self::Element {
            notification,
            element: None,
        }
    }

    unsafe fn post(self) {
        match self {
            Self::Announcement(text) => {
                if text.is_empty() {
                    return;
                }
                let ns = NSString::from_str(&text);
                // SAFETY: UIKit main-thread announcement with a live `NSString` argument.
                unsafe {
                    UIAccessibilityPostNotification(
                        UIAccessibilityAnnouncementNotification,
                        (&*ns as *const NSString).cast::<AnyObject>(),
                    );
                }
            }
            Self::Element {
                notification,
                element,
            } => {
                let arg = element
                    .as_ref()
                    .map_or(ptr::null(), |obj| Retained::as_ptr(obj));
                // SAFETY: UIKit main-thread notification with nil or a live retained element.
                unsafe { UIAccessibilityPostNotification(notification, arg) };
            }
        }
    }
}

/// Posts a batch of queued UIKit notifications on the main thread (must be called after dropping
/// all borrows of `RuneView`'s `ViewCell`).
pub(super) unsafe fn post_notifications(notifications: Vec<PendingNotification>) {
    for n in notifications {
        // SAFETY: caller guarantees main thread and no active `ViewCell` borrow.
        unsafe { n.post() };
    }
}

/// True when VoiceOver or Switch Control is currently active on the device.
pub(super) fn is_assistive_running() -> bool {
    // SAFETY: UIKit main-thread read-only queries.
    unsafe {
        UIAccessibilityIsVoiceOverRunning().as_bool()
            || UIAccessibilityIsSwitchControlRunning().as_bool()
    }
}

unsafe fn uikit_traits(traits: IosTraits) -> u64 {
    // SAFETY: immutable UIKit `UIAccessibilityTraits` global constant.
    let mut out = unsafe { UIAccessibilityTraitNone };
    if traits.contains(IosTraits::BUTTON) {
        // SAFETY: immutable UIKit `UIAccessibilityTraits` global constant.
        out |= unsafe { UIAccessibilityTraitButton };
    }
    if traits.contains(IosTraits::LINK) {
        // SAFETY: immutable UIKit `UIAccessibilityTraits` global constant.
        out |= unsafe { UIAccessibilityTraitLink };
    }
    if traits.contains(IosTraits::IMAGE) {
        // SAFETY: immutable UIKit `UIAccessibilityTraits` global constant.
        out |= unsafe { UIAccessibilityTraitImage };
    }
    if traits.contains(IosTraits::SELECTED) {
        // SAFETY: immutable UIKit `UIAccessibilityTraits` global constant.
        out |= unsafe { UIAccessibilityTraitSelected };
    }
    if traits.contains(IosTraits::STATIC_TEXT) {
        // SAFETY: immutable UIKit `UIAccessibilityTraits` global constant.
        out |= unsafe { UIAccessibilityTraitStaticText };
    }
    if traits.contains(IosTraits::NOT_ENABLED) {
        // SAFETY: immutable UIKit `UIAccessibilityTraits` global constant.
        out |= unsafe { UIAccessibilityTraitNotEnabled };
    }
    if traits.contains(IosTraits::UPDATES_FREQUENTLY) {
        // SAFETY: immutable UIKit `UIAccessibilityTraits` global constant.
        out |= unsafe { UIAccessibilityTraitUpdatesFrequently };
    }
    if traits.contains(IosTraits::SEARCH_FIELD) {
        // SAFETY: immutable UIKit `UIAccessibilityTraits` global constant.
        out |= unsafe { UIAccessibilityTraitSearchField };
    }
    if traits.contains(IosTraits::ADJUSTABLE) {
        // SAFETY: immutable UIKit `UIAccessibilityTraits` global constant.
        out |= unsafe { UIAccessibilityTraitAdjustable };
    }
    if traits.contains(IosTraits::HEADER) {
        // SAFETY: immutable UIKit `UIAccessibilityTraits` global constant.
        out |= unsafe { UIAccessibilityTraitHeader };
    }
    if traits.contains(IosTraits::TAB_BAR) {
        // SAFETY: immutable UIKit `UIAccessibilityTraits` global constant.
        out |= unsafe { UIAccessibilityTraitTabBar };
    }
    if traits.contains(IosTraits::ALLOWS_DIRECT_INTERACTION) {
        // SAFETY: immutable UIKit `UIAccessibilityTraits` global constant.
        out |= unsafe { UIAccessibilityTraitAllowsDirectInteraction };
    }
    out
}

fn new_mutable_array(capacity: usize) -> Option<Retained<AnyObject>> {
    let arr = NSMutableArray::<AnyObject>::arrayWithCapacity(capacity);
    Some(Retained::into_super(Retained::into_super(
        Retained::into_super(arr),
    )))
}

/// Schedules a delayed main-queue flush for scroll-throttled accessibility updates.
pub(super) fn schedule_a11y_wake_after(slot: Arc<WakeSlot>, attempt: Attempt, delay: Duration) {
    if !slot.is_alive() {
        return;
    }
    main_queue::on_main_after(delay, move || {
        if let Some(view) = slot.upgrade() {
            // SAFETY: running on main queue with a strongly retained live `RuneView`.
            unsafe { dispatch_a11y_wake(Retained::as_ptr(&view).cast_mut(), attempt) };
        }
    });
}

/// Per-`RuneView` UIKit accessibility host owning [`IosAdapter`] and retained
/// `RuneAccessibilityElement` instances keyed by AccessKit [`NodeId`] so VoiceOver focus stays
/// stable across frame updates.
pub(super) struct IosAccessibilityHost {
    pub(super) adapter: IosAdapter,
    elements_by_node: HashMap<u64, Retained<AnyObject>>,
    live_ids: FxHashSet<u64>,
    cached_array: Option<Retained<AnyObject>>,
    /// AccessKit node currently holding UIKit VoiceOver focus in this `RuneView`, if any.
    /// Used by `RuneView`'s `accessibilityPerformMagicTap` so direct view delivery still
    /// targets VoiceOver-focused non-keyboard-focusable elements (e.g. static labels).
    voiceover_focus: Option<NodeId>,
    /// Suppresses duplicate container-chain dispatch when `RuneAccessibilityElement`'s
    /// `accessibilityPerformMagicTap` just declined and UIKit walks up to `RuneView`.
    magic_tap_declined_by_element: bool,
}

impl IosAccessibilityHost {
    pub(super) fn new(waker: Waker) -> Self {
        Self {
            adapter: IosAdapter::new(waker),
            elements_by_node: HashMap::default(),
            live_ids: FxHashSet::default(),
            cached_array: None,
            voiceover_focus: None,
            magic_tap_declined_by_element: false,
        }
    }

    pub(super) fn activate(&mut self) {
        self.adapter.activate();
    }

    pub(super) fn deactivate(&mut self) {
        self.adapter.deactivate();
        self.elements_by_node = HashMap::default();
        self.live_ids = FxHashSet::default();
        self.cached_array = None;
        self.voiceover_focus = None;
        self.magic_tap_declined_by_element = false;
    }

    pub(super) fn request_settings_refresh(&self) {
        self.adapter.request_settings_refresh();
    }

    pub(super) fn reset_throttle(&mut self) {
        self.adapter.reset_throttle();
    }

    pub(super) fn receive(&mut self, rt: &mut RuntimeCore, name: &str) -> bool {
        self.adapter.receive(rt, name)
    }

    pub(super) unsafe fn elements_array(
        &mut self,
        view: &AnyObject,
        slot: &Arc<WakeSlot>,
        rt: Option<(&mut RuntimeCore, &str)>,
    ) -> (Option<Retained<AnyObject>>, Vec<PendingNotification>) {
        let mut pending = Vec::new();
        if (!self.adapter.is_active() || self.cached_array.is_none())
            && let Some((rt, name)) = rt
        {
            let sync = self.adapter.sync_immediate(rt, name);
            if sync.changed || self.cached_array.is_none() {
                // SAFETY: main-thread UIKit query with a live `RuneView`.
                unsafe { self.rebuild_cached_elements(view, slot) };
            }
            pending = self.translate_notifications(&sync.notifications);
        } else if !self.adapter.is_active() {
            self.adapter.activate();
        }
        let arr = self.cached_array.clone();
        (arr, pending)
    }

    pub(super) unsafe fn sync_on_frame(
        &mut self,
        view: &AnyObject,
        slot: &Arc<WakeSlot>,
        rt: &mut RuntimeCore,
        now: Instant,
    ) -> (Vec<PendingNotification>, Option<(Attempt, Duration)>) {
        let was_empty = self.cached_array.is_none();
        let sync = self.adapter.sync_on_frame(rt, now);
        if sync.changed || (self.adapter.is_active() && self.cached_array.is_none()) {
            // SAFETY: main-thread frame sync with a live `RuneView`.
            unsafe { self.rebuild_cached_elements(view, slot) };
        }
        let mut notifications = self.translate_notifications(&sync.notifications);
        if was_empty
            && !self.adapter.elements().is_empty()
            && !sync.notifications.iter().any(|n| {
                matches!(
                    n,
                    IosNotification::LayoutChanged { .. } | IosNotification::ScreenChanged { .. }
                )
            })
        {
            // SAFETY: immutable UIKit global notification constant.
            let notification = unsafe { UIAccessibilityLayoutChangedNotification };
            notifications.push(PendingNotification::Element {
                notification,
                element: None,
            });
        }
        (notifications, sync.wake_after)
    }

    pub(super) unsafe fn sync_on_wake(
        &mut self,
        view: &AnyObject,
        slot: &Arc<WakeSlot>,
        rt: &mut RuntimeCore,
        attempt: Attempt,
        now: Instant,
    ) -> (Vec<PendingNotification>, Option<(Attempt, Duration)>) {
        let sync = self.adapter.sync_on_wake(rt, attempt, now);
        if sync.changed || (self.adapter.is_active() && self.cached_array.is_none()) {
            // SAFETY: main-thread wake sync with a live `RuneView`.
            unsafe { self.rebuild_cached_elements(view, slot) };
        }
        (self.translate_notifications(&sync.notifications), sync.wake_after)
    }

    unsafe fn rebuild_cached_elements(&mut self, view: &AnyObject, slot: &Arc<WakeSlot>) {
        let descs = self.adapter.elements();
        let arr = NSMutableArray::<AnyObject>::arrayWithCapacity(descs.len());
        self.live_ids.clear();
        self.live_ids.reserve(descs.len());
        self.elements_by_node
            .reserve(descs.len().saturating_sub(self.elements_by_node.len()));
        for desc in descs {
            self.live_ids.insert(desc.node_id.0);
            if !self.elements_by_node.contains_key(&desc.node_id.0)
                // SAFETY: `view` is a live `RuneView` container on the main thread.
                && let Some(fresh) = unsafe { element::allocate_element(view, slot, desc.node_id) }
            {
                self.elements_by_node.insert(desc.node_id.0, fresh);
            }
            if let Some(el) = self.elements_by_node.get(&desc.node_id.0) {
                // SAFETY: `el` is a live `RuneAccessibilityElement` owned by `elements_by_node`.
                unsafe { element::configure_element(el, slot, desc) };
                arr.addObject(&**el);
            }
        }
        let live_ids = &self.live_ids;
        self.elements_by_node.retain(|id, _| live_ids.contains(id));
        if self
            .voiceover_focus
            .is_some_and(|id| !live_ids.contains(&id.0))
        {
            self.voiceover_focus = None;
        }
        self.cached_array = Some(Retained::into_super(Retained::into_super(
            Retained::into_super(arr),
        )));
    }

    fn translate_notifications(&self, items: &[IosNotification]) -> Vec<PendingNotification> {
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            match item {
                IosNotification::Announcement(text) => {
                    out.push(PendingNotification::Announcement(text.clone()));
                }
                IosNotification::LayoutChanged { focus } => {
                    let element = focus
                        .and_then(|id| self.elements_by_node.get(&id.0))
                        .cloned();
                    // SAFETY: immutable UIKit global notification constant.
                    let notification = unsafe { UIAccessibilityLayoutChangedNotification };
                    out.push(PendingNotification::Element {
                        notification,
                        element,
                    });
                }
                IosNotification::ScreenChanged { focus } => {
                    let element = focus
                        .and_then(|id| self.elements_by_node.get(&id.0))
                        .cloned();
                    // SAFETY: immutable UIKit global notification constant.
                    let notification = unsafe { UIAccessibilityScreenChangedNotification };
                    out.push(PendingNotification::Element {
                        notification,
                        element,
                    });
                }
            }
        }
        out
    }
}

extern "C" fn is_accessibility_element(_this: *mut AnyObject, _cmd: Sel) -> Bool {
    Bool::NO
}

extern "C" fn accessibility_elements(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    // SAFETY: UIKit calls `accessibilityElements` on a live `RuneView` on the main thread.
    let Some((array, pending)) = (unsafe {
        with_inner_mut(this, |view_ref, slot, inner| {
            let rt = inner.app.runtime_core_mut();
            inner.a11y.elements_array(view_ref, slot, rt)
        })
    }) else {
        return ptr::null_mut();
    };
    if !pending.is_empty() {
        // SAFETY: `ViewCell` borrow has ended on the main thread.
        unsafe { post_notifications(pending) };
    }
    array.map_or(ptr::null_mut(), Retained::autorelease_return)
}

extern "C" fn view_accessibility_scroll(
    this: *mut AnyObject,
    _cmd: Sel,
    direction: isize,
) -> Bool {
    if this.is_null() {
        return Bool::NO;
    }
    // SAFETY: UIKit invokes `accessibilityScroll:` on a live `RuneView` on the main thread.
    let ok = unsafe { dispatch_a11y_scroll(this, None, direction) };
    if ok { Bool::YES } else { Bool::NO }
}

extern "C" fn view_accessibility_escape(this: *mut AnyObject, _cmd: Sel) -> Bool {
    // SAFETY: UIKit invokes `accessibilityPerformEscape` on a `RuneView`; `retain_live_view`
    // checks `WakeSlot::can_retain` so calling this mid-`dealloc` never resurrects `this`.
    let Some(view) = (unsafe { retain_live_view(this) }) else {
        return Bool::NO;
    };
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let ok = unsafe { dispatch_a11y_escape(&view) };
    if ok { Bool::YES } else { Bool::NO }
}

extern "C" fn view_accessibility_magic_tap(this: *mut AnyObject, _cmd: Sel) -> Bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: UIKit invokes `accessibilityPerformMagicTap` on a `RuneView`;
        // `retain_live_view` checks `WakeSlot::can_retain` so calling this mid-`dealloc` never
        // resurrects `this`.
        let Some(view) = (unsafe { retain_live_view(this) }) else {
            return Bool::NO;
        };
        // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
        let ok = unsafe { dispatch_a11y_magic_tap(&view, None) };
        if ok { Bool::YES } else { Bool::NO }
    }))
    .unwrap_or(Bool::NO)
}

unsafe fn dispatch_a11y_activate(view_ptr: *mut AnyObject, node_id: NodeId) -> bool {
    // SAFETY: caller guarantees `view_ptr` is a live `RuneView` on the main thread.
    unsafe {
        with_inner_mut(view_ptr, |_, _, inner| {
            let Some(req) = inner.a11y.adapter.activate_action(node_id) else {
                return false;
            };
            inner.a11y.adapter.queue_action(req);
            true
        })
    }
    .unwrap_or(false)
}

unsafe fn dispatch_a11y_increment(view_ptr: *mut AnyObject, node_id: NodeId) {
    // SAFETY: caller guarantees `view_ptr` is a live `RuneView` on the main thread.
    let _ = unsafe {
        with_inner_mut(view_ptr, |_, _, inner| {
            if let Some(req) = inner.a11y.adapter.increment_action(node_id) {
                inner.a11y.adapter.queue_action(req);
            }
        })
    };
}

unsafe fn dispatch_a11y_decrement(view_ptr: *mut AnyObject, node_id: NodeId) {
    // SAFETY: caller guarantees `view_ptr` is a live `RuneView` on the main thread.
    let _ = unsafe {
        with_inner_mut(view_ptr, |_, _, inner| {
            if let Some(req) = inner.a11y.adapter.decrement_action(node_id) {
                inner.a11y.adapter.queue_action(req);
            }
        })
    };
}

unsafe fn dispatch_a11y_custom_action(
    view_ptr: *mut AnyObject,
    node_id: NodeId,
    action_id: i32,
) -> bool {
    // SAFETY: caller guarantees `view_ptr` is a live `RuneView` on the main thread.
    unsafe {
        with_inner_mut(view_ptr, |_, _, inner| {
            let Some(req) = inner.a11y.adapter.custom_action(node_id, action_id) else {
                return false;
            };
            inner.a11y.adapter.queue_action(req);
            true
        })
    }
    .unwrap_or(false)
}

unsafe fn dispatch_a11y_element_focused(view_ptr: *mut AnyObject, node_id: NodeId) {
    // SAFETY: caller guarantees `view_ptr` is a live `RuneView` on the main thread.
    let _focused: Option<()> = unsafe {
        with_inner_mut(view_ptr, |_, _, inner| {
            inner.a11y.voiceover_focus = Some(node_id);
            for req in inner.a11y.adapter.focus_actions(node_id) {
                inner.a11y.adapter.queue_action(req);
            }
        })
    };
}

unsafe fn dispatch_a11y_element_lost_focus(view_ptr: *mut AnyObject, node_id: NodeId) {
    // SAFETY: caller guarantees `view_ptr` is a live `RuneView` on the main thread.
    let _unfocused: Option<()> = unsafe {
        with_inner_mut(view_ptr, |_, _, inner| {
            if inner.a11y.voiceover_focus == Some(node_id) {
                inner.a11y.voiceover_focus = None;
            }
        })
    };
}

unsafe fn dispatch_a11y_scroll(
    view_ptr: *mut AnyObject,
    target: Option<NodeId>,
    direction: isize,
) -> bool {
    // SAFETY: caller guarantees `view_ptr` is a live `RuneView` on the main thread.
    let scrolled = unsafe {
        with_inner_mut(view_ptr, |_, _, inner| {
            let Some(req) = inner.a11y.adapter.scroll_action(target, direction) else {
                return false;
            };
            inner.a11y.adapter.queue_action(req);
            true
        })
    }
    .unwrap_or(false);
    if scrolled {
        // SAFETY: `ViewCell` borrow has ended on the main thread.
        unsafe { post_notifications(vec![PendingNotification::page_scrolled()]) };
    }
    scrolled
}

unsafe fn dispatch_a11y_escape(view: &Retained<AnyObject>) -> bool {
    let view_ptr = Retained::as_ptr(view).cast_mut();
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let (had_modal, sent) = unsafe {
        with_inner_mut(view_ptr, |_, _, inner| {
            let had_modal = inner.a11y.adapter.has_modal();
            let sent = inner.app.send_escape();
            (had_modal, sent)
        })
    }
    .unwrap_or((false, false));
    if sent {
        // SAFETY: `ViewCell` borrow has ended; wake `RuneView` to commit the escape turn.
        unsafe { step_view_retained(view, Event::Wake) };
    }
    had_modal || sent
}

unsafe fn mark_magic_tap_declined_by_element(view: &Retained<AnyObject>) {
    let view_ptr = Retained::as_ptr(view).cast_mut();
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let clear_slot = unsafe {
        with_inner_mut(view_ptr, |_, slot, inner| {
            inner.a11y.magic_tap_declined_by_element = true;
            Arc::clone(slot)
        })
    };
    if let Some(slot) = clear_slot {
        main_queue::on_main(move || {
            if let Some(live) = slot.upgrade() {
                let ptr = Retained::as_ptr(&live).cast_mut();
                // SAFETY: main-queue dispatch with a strongly retained live `RuneView`.
                let _cleared: Option<()> = unsafe {
                    with_inner_mut(ptr, |_, _, inner| {
                        inner.a11y.magic_tap_declined_by_element = false;
                    })
                };
            }
        });
    }
}

unsafe fn dispatch_a11y_magic_tap(
    view: &Retained<AnyObject>,
    target: Option<NodeId>,
) -> bool {
    let view_ptr = Retained::as_ptr(view).cast_mut();
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let handled = unsafe {
        with_inner_mut(view_ptr, |_, _, inner| {
            if target.is_none()
                && std::mem::take(&mut inner.a11y.magic_tap_declined_by_element)
            {
                return false;
            }
            inner.a11y.magic_tap_declined_by_element = false;
            let effective_target = target.or(inner.a11y.voiceover_focus);
            inner.app.perform_magic_tap(effective_target)
        })
    }
    .unwrap_or(false);
    if target.is_some() && !handled {
        // SAFETY: `ViewCell` borrow has ended; `view` is a strongly retained live `RuneView`.
        unsafe { mark_magic_tap_declined_by_element(view) };
    }
    if handled {
        // SAFETY: `ViewCell` borrow has ended; wake `RuneView` to commit the Magic Tap turn.
        unsafe { step_view_retained(view, Event::Wake) };
    }
    handled
}

unsafe fn dispatch_a11y_status_changed(view: &Retained<AnyObject>) {
    let running = is_assistive_running();
    let view_ptr = Retained::as_ptr(view).cast_mut();
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let _ = unsafe {
        with_inner_mut(view_ptr, |_, _, inner| {
            if running {
                inner.a11y.activate();
            } else {
                inner.a11y.deactivate();
            }
        })
    };
    if running {
        // SAFETY: `ViewCell` borrow has ended; wake `RuneView` to build the initial tree.
        unsafe { step_view_retained(view, Event::Wake) };
    }
}

unsafe fn dispatch_a11y_settings_changed(view: &Retained<AnyObject>) {
    let view_ptr = Retained::as_ptr(view).cast_mut();
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let _ = unsafe {
        with_inner_mut(view_ptr, |_, _, inner| {
            inner.a11y.request_settings_refresh();
        })
    };
}

unsafe fn dispatch_a11y_wake(view_ptr: *mut AnyObject, attempt: Attempt) {
    // SAFETY: caller guarantees `view_ptr` is a live `RuneView` on the main thread.
    let notifications = unsafe {
        with_inner_mut(view_ptr, |view_ref, slot, inner| {
            if let Some((rt, name)) = inner.app.runtime_core_mut() {
                let _ = inner.a11y.receive(rt, name);
            }
            if let Some((rt, _)) = inner.app.runtime_core_mut() {
                let (notes, wake_after) = inner
                    .a11y
                    .sync_on_wake(view_ref, slot, rt, attempt, crate::time::now());
                if let Some((next_attempt, delay)) = wake_after {
                    schedule_a11y_wake_after(Arc::clone(slot), next_attempt, delay);
                }
                notes
            } else {
                Vec::new()
            }
        })
    }
    .unwrap_or_default();
    if !notifications.is_empty() {
        // SAFETY: `ViewCell` borrow has ended on the main thread.
        unsafe { post_notifications(notifications) };
    }
}

unsafe fn add_a11y_observer(
    center: &NSNotificationCenter,
    ns_name: &NSString,
    slot: Arc<WakeSlot>,
    deliver: unsafe fn(&Retained<AnyObject>),
) -> Retained<ProtocolObject<dyn NSObjectProtocol>> {
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        match classify_observer_dispatch(MainThreadMarker::new().is_some(), slot.is_alive()) {
            ObserverDispatch::DeliverImmediate => {
                if let Some(view) = slot.upgrade() {
                    // SAFETY: verified main-thread notification delivery with a live `RuneView`.
                    unsafe { deliver(&view) };
                }
            }
            ObserverDispatch::HopToMainQueue => {
                let slot_main = Arc::clone(&slot);
                main_queue::on_main(move || {
                    if let Some(view) = slot_main.upgrade() {
                        // SAFETY: main-queue dispatch with a strongly retained live `RuneView`.
                        unsafe { deliver(&view) };
                    }
                });
            }
            ObserverDispatch::DropDead => {}
        }
    });
    // SAFETY: `block` captures only `Send + Sync` state (`Arc<WakeSlot>` and fn pointer) and hops
    // to the main queue when fired off-main; nil object/queue delivers synchronously and the
    // returned token is removed on `RuneView` teardown.
    unsafe { center.addObserverForName_object_queue_usingBlock(Some(ns_name), None, None, &block) }
}

/// Registers UIKit accessibility status and display-preference observers on `NSNotificationCenter`.
pub(super) unsafe fn register_a11y_observers(
    slot: Arc<WakeSlot>,
) -> Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>> {
    let center = NSNotificationCenter::defaultCenter();

    let status_names = [
        "UIAccessibilityVoiceOverStatusDidChangeNotification",
        "UIAccessibilitySwitchControlStatusDidChangeNotification",
    ];
    // SAFETY: immutable, non-null UIKit `NSNotificationName` globals (iOS 4..14; Rune targets 15+).
    let setting_names: [&NSString; 6] = unsafe { [
        UIAccessibilityDarkerSystemColorsStatusDidChangeNotification,
        UIAccessibilityReduceTransparencyStatusDidChangeNotification,
        UIAccessibilityBoldTextStatusDidChangeNotification,
        UIAccessibilityButtonShapesEnabledStatusDidChangeNotification,
        UIAccessibilityShouldDifferentiateWithoutColorDidChangeNotification,
        UIAccessibilityInvertColorsStatusDidChangeNotification,
    ] };

    let mut tokens = Vec::with_capacity(status_names.len() + setting_names.len());
    for name in status_names {
        let ns_name = NSString::from_str(name);
        // SAFETY: `center` is a valid `NSNotificationCenter` and `slot` outlives observer block.
        tokens.push(unsafe {
            add_a11y_observer(
                &center,
                &ns_name,
                Arc::clone(&slot),
                dispatch_a11y_status_changed,
            )
        });
    }
    for ns_name in setting_names {
        // SAFETY: `center` is a valid `NSNotificationCenter` and `slot` outlives observer block.
        tokens.push(unsafe {
            add_a11y_observer(
                &center,
                ns_name,
                Arc::clone(&slot),
                dispatch_a11y_settings_changed,
            )
        });
    }
    tokens
}