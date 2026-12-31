//! Non-activating floating `NSPanel` and layer-backed `NSView` wrapper for macOS out-of-window
//! popups.

use rune_objc::app_kit::{
    NSAutoresizingMaskOptions, NSBackingStoreType, NSColor, NSEvent, NSPanel, NSScreen, NSView,
    NSWindow, NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowOrderingMode,
    NSWindowStyleMask,
};
use rune_objc::{AnyObject, NO, NSPoint, NSRect, NSSize, Retained, autoreleasepool, msg_send};

use super::geometry::{AppKitRect, MacScreenMetrics};
use crate::platform::macos::geometry::{primary_screen_height, rune_screens};
use crate::platform::macos::surface::apply_window_color_space;

const AUTORESIZE_WIDTH_HEIGHT: NSAutoresizingMaskOptions = NSAutoresizingMaskOptions(
    NSAutoresizingMaskOptions::ViewWidthSizable.0 | NSAutoresizingMaskOptions::ViewHeightSizable.0,
);

#[allow(unsafe_code)]
#[doc(hidden)] pub mod classes {
    use std::cell::{Cell, RefCell};
    use std::ffi::CStr;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::ptr;
    use std::rc::Rc;
    use std::sync::OnceLock;

    use rune_core::fx::FxHashMap;
    use rune_objc::foundation::{NSArray, NSObject, NSThread};
    use rune_objc::{
        AnyObject, BOOL, Class, Imp, NO, NSPoint, NSRect, Retained, Sel, YES, class,
        msg_send_super, objc_bool, register_once, sel,
    };
    use winit::platform::macos::{MacosA11yQuery, MacosA11yViewHandler, MacosDragDestination};

    use super::{NSEvent, NSScreen, NSView};

    #[cfg(target_arch = "aarch64")]
    const BOOL_RET: &CStr = c"B@:";
    #[cfg(not(target_arch = "aarch64"))]
    const BOOL_RET: &CStr = c"c@:";

    #[cfg(target_arch = "aarch64")]
    const BOOL_RET_OBJ: &CStr = c"B@:@";
    #[cfg(not(target_arch = "aarch64"))]
    const BOOL_RET_OBJ: &CStr = c"c@:@";

    const OBJ_RET: &CStr = c"@@:";
    const OBJ_RET_PT: &CStr = c"@@:{CGPoint=dd}";
    const USIZE_RET_OBJ: &CStr = c"Q@:@";
    const VOID_RET_OBJ: &CStr = c"v@:@";

    const CONSTRAIN_FRAME_ENC: &CStr =
        c"{CGRect={CGPoint=dd}{CGSize=dd}}@:{CGRect={CGPoint=dd}{CGSize=dd}}@";

    thread_local! {
        static VIEW_A11Y: RefCell<FxHashMap<usize, (u64, Rc<dyn MacosA11yViewHandler>)>> =
            RefCell::new(FxHashMap::default());
        static NEXT_A11Y_TOKEN: Cell<u64> = const { Cell::new(1) };
        static VIEW_DRAG: RefCell<FxHashMap<usize, Rc<dyn MacosDragDestination>>> =
            RefCell::new(FxHashMap::default());
    }

    pub(super) fn install_drag_handler(
        view: &Retained<NSView>,
        handler: Rc<dyn MacosDragDestination>,
    ) {
        if !NSThread::is_main_thread() {
            return;
        }
        let addr = view.as_ptr().addr();
        let prev = VIEW_DRAG.with(|map| map.borrow_mut().insert(addr, handler));
        drop(prev);
    }

    /// Removes the `NSDraggingDestination` handler registered for `addr`, returning `true` when
    /// one was present.
    pub(super) fn clear_drag_handler(addr: usize) -> bool {
        if !NSThread::is_main_thread() {
            return false;
        }
        let removed = VIEW_DRAG.with(|map| map.try_borrow_mut().ok()?.remove(&addr));
        let had = removed.is_some();
        drop(removed);
        had
    }

    fn cloned_drag_handler(this: *mut AnyObject) -> Option<Rc<dyn MacosDragDestination>> {
        if this.is_null() || !NSThread::is_main_thread() {
            return None;
        }
        let addr = this.addr();
        VIEW_DRAG.with(|map| map.try_borrow().ok()?.get(&addr).cloned())
    }

    unsafe extern "C-unwind" fn drag_entered(
        this: *mut AnyObject,
        _cmd: Sel,
        info: *const AnyObject,
    ) -> usize {
        if info.is_null() {
            return 0;
        }
        let Some(handler) = cloned_drag_handler(this) else {
            return 0;
        };
        // SAFETY: `this` is a live `RunePopupView` and `info` is a live `NSDraggingInfo` on main.
        let (view, info) = unsafe { (&*this.cast::<NSView>(), &*info) };
        catch_unwind(AssertUnwindSafe(|| handler.dragging_entered(view, info))).unwrap_or(0)
    }

    unsafe extern "C-unwind" fn drag_updated(
        this: *mut AnyObject,
        _cmd: Sel,
        info: *const AnyObject,
    ) -> usize {
        if info.is_null() {
            return 0;
        }
        let Some(handler) = cloned_drag_handler(this) else {
            return 0;
        };
        // SAFETY: `this` is a live `RunePopupView` and `info` is a live `NSDraggingInfo` on main.
        let (view, info) = unsafe { (&*this.cast::<NSView>(), &*info) };
        catch_unwind(AssertUnwindSafe(|| handler.dragging_updated(view, info))).unwrap_or(0)
    }

    unsafe extern "C-unwind" fn drag_exited(
        this: *mut AnyObject,
        _cmd: Sel,
        info: *const AnyObject,
    ) {
        let Some(handler) = cloned_drag_handler(this) else {
            return;
        };
        // SAFETY: `this` is a live `RunePopupView`; `info` may be null per `NSDraggingDestination`.
        let (view, info) = unsafe { (&*this.cast::<NSView>(), (!info.is_null()).then(|| &*info)) };
        drop(catch_unwind(AssertUnwindSafe(|| handler.dragging_exited(view, info))));
    }

    unsafe extern "C-unwind" fn drag_prepare(
        this: *mut AnyObject,
        _cmd: Sel,
        info: *const AnyObject,
    ) -> BOOL {
        if info.is_null() {
            return NO;
        }
        let Some(handler) = cloned_drag_handler(this) else {
            return NO;
        };
        // SAFETY: `this` is a live `RunePopupView` and `info` is a live `NSDraggingInfo` on main.
        let (view, info) = unsafe { (&*this.cast::<NSView>(), &*info) };
        objc_bool(
            catch_unwind(AssertUnwindSafe(|| handler.prepare_for_drag_operation(view, info)))
                .unwrap_or(false),
        )
    }

    unsafe extern "C-unwind" fn drag_perform(
        this: *mut AnyObject,
        _cmd: Sel,
        info: *const AnyObject,
    ) -> BOOL {
        if info.is_null() {
            return NO;
        }
        let Some(handler) = cloned_drag_handler(this) else {
            return NO;
        };
        // SAFETY: `this` is a live `RunePopupView` and `info` is a live `NSDraggingInfo` on main.
        let (view, info) = unsafe { (&*this.cast::<NSView>(), &*info) };
        objc_bool(
            catch_unwind(AssertUnwindSafe(|| handler.perform_drag_operation(view, info)))
                .unwrap_or(false),
        )
    }

    /// Installs `handler` for a live `RunePopupView` on the AppKit main thread and returns a
    /// token-checked detach callback so dropping an older adapter never clears a newer one.
    pub(super) fn install_a11y_handler(
        view: &Retained<NSView>,
        handler: Rc<dyn MacosA11yViewHandler>,
    ) -> Option<Box<dyn FnOnce()>> {
        if !NSThread::is_main_thread() {
            return None;
        }
        let addr = view.as_ptr().addr();
        let token = NEXT_A11Y_TOKEN.with(|slot| {
            let cur = slot.get();
            slot.set(cur.wrapping_add(1).max(1));
            cur
        });
        let prev = VIEW_A11Y.with(|map| map.borrow_mut().insert(addr, (token, handler)));
        drop(prev);
        Some(Box::new(move || clear_a11y_handler(addr, Some(token))))
    }

    /// Removes the `NSAccessibility` handler registered for `addr`, optionally requiring `token`
    /// to match.
    pub(super) fn clear_a11y_handler(addr: usize, token: Option<u64>) {
        if !NSThread::is_main_thread() {
            return;
        }
        let removed = VIEW_A11Y.with(|map| {
            let Ok(mut map) = map.try_borrow_mut() else {
                return None;
            };
            if let Some(expected) = token
                && map.get(&addr).is_none_or(|(cur, _)| *cur != expected)
            {
                return None;
            }
            map.remove(&addr)
        });
        drop(removed);
    }

    fn cloned_a11y_handler(this: *mut AnyObject) -> Option<Rc<dyn MacosA11yViewHandler>> {
        if this.is_null() || !NSThread::is_main_thread() {
            return None;
        }
        let addr = this.addr();
        VIEW_A11Y.with(|map| {
            map.try_borrow()
                .ok()?
                .get(&addr)
                .map(|(_, handler)| Rc::clone(handler))
        })
    }

    unsafe extern "C-unwind" fn a11y_is_element(this: *mut AnyObject, _cmd: Sel) -> BOOL {
        if let Some(handler) = cloned_a11y_handler(this) {
            // SAFETY: `this` is a live `RunePopupView` (`NSView` subclass) on the main thread.
            let view = unsafe { &*this.cast::<NSView>() };
            if let Ok(Some(is_elem)) =
                catch_unwind(AssertUnwindSafe(|| handler.is_accessibility_element(view)))
            {
                return objc_bool(is_elem);
            }
        }
        // SAFETY: Forwarding `isAccessibilityElement` to `NSView`'s superclass implementation.
        unsafe { msg_send_super![this, class!(NSView), isAccessibilityElement] }
    }

    unsafe extern "C-unwind" fn a11y_children(this: *mut AnyObject, _cmd: Sel) -> *mut NSArray {
        if let Some(handler) = cloned_a11y_handler(this) {
            // SAFETY: `this` is a live `RunePopupView` (`NSView` subclass) on the main thread.
            let view = unsafe { &*this.cast::<NSView>() };
            if let Ok(MacosA11yQuery::Handled(children)) =
                catch_unwind(AssertUnwindSafe(|| handler.accessibility_children(view)))
            {
                return children.map_or_else(ptr::null_mut, Retained::autorelease);
            }
        }
        // SAFETY: Forwarding `accessibilityChildren` to `NSView`'s superclass implementation.
        unsafe { msg_send_super![this, class!(NSView), accessibilityChildren] }
    }

    unsafe extern "C-unwind" fn a11y_focused_ui_element(
        this: *mut AnyObject,
        _cmd: Sel,
    ) -> *mut NSObject {
        if let Some(handler) = cloned_a11y_handler(this) {
            // SAFETY: `this` is a live `RunePopupView` (`NSView` subclass) on the main thread.
            let view = unsafe { &*this.cast::<NSView>() };
            if let Ok(MacosA11yQuery::Handled(focused)) =
                catch_unwind(AssertUnwindSafe(|| handler.accessibility_focused_ui_element(view)))
            {
                return focused.map_or_else(ptr::null_mut, Retained::autorelease);
            }
        }
        // SAFETY: Forwarding `accessibilityFocusedUIElement` to `NSView`'s superclass.
        unsafe { msg_send_super![this, class!(NSView), accessibilityFocusedUIElement] }
    }

    unsafe extern "C-unwind" fn a11y_hit_test(
        this: *mut AnyObject,
        _cmd: Sel,
        point: NSPoint,
    ) -> *mut NSObject {
        if let Some(handler) = cloned_a11y_handler(this) {
            // SAFETY: `this` is a live `RunePopupView` (`NSView` subclass) on the main thread.
            let view = unsafe { &*this.cast::<NSView>() };
            if let Ok(MacosA11yQuery::Handled(hit)) =
                catch_unwind(AssertUnwindSafe(|| handler.accessibility_hit_test(view, point)))
            {
                return hit.map_or_else(ptr::null_mut, Retained::autorelease);
            }
        }
        // SAFETY: Forwarding `accessibilityHitTest:` to `NSView`'s superclass implementation.
        unsafe { msg_send_super![this, class!(NSView), accessibilityHitTest: point] }
    }

    unsafe extern "C-unwind" fn return_no(_this: *mut AnyObject, _cmd: Sel) -> BOOL {
        NO
    }

    unsafe extern "C-unwind" fn accepts_first_mouse(
        _this: *mut AnyObject,
        _cmd: Sel,
        _event: *const NSEvent,
    ) -> BOOL {
        YES
    }

    unsafe extern "C-unwind" fn constrain_frame_rect(
        _this: *mut AnyObject,
        _cmd: Sel,
        frame: NSRect,
        _screen: *mut NSScreen,
    ) -> NSRect {
        // `geometry::resolve_macos_popup_frame` already solves flip/slide/resize inside
        // `NSScreen.visibleFrame`; preserve exact placement so AppKit never drifts the
        // panel away from `PopupHost`'s configured rect.
        frame
    }

    #[doc(hidden)] pub fn popup_panel_class() -> &'static Class {
        static CLASS: OnceLock<&'static Class> = OnceLock::new();
        register_once(&CLASS, class!(NSPanel), c"RunePopupPanel", |builder| {
            // SAFETY: `return_no` matches `-(BOOL)sel` (`BOOL_RET`).
            let no_imp: Imp = unsafe {
                std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL, Imp>(
                    return_no,
                )
            };
            // SAFETY: `constrain_frame_rect` matches `-(NSRect)constrainFrameRect:(NSRect)toScreen:(NSScreen *)`.
            let constrain_imp: Imp = unsafe {
                std::mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, NSRect, *mut NSScreen) -> NSRect,
                    Imp,
                >(constrain_frame_rect)
            };
            // SAFETY: Selectors, IMPs, and Objective-C type encodings match AppKit's `NSPanel` API.
            unsafe {
                builder.add_method(sel!(canBecomeKeyWindow), no_imp, BOOL_RET);
                builder.add_method(sel!(canBecomeMainWindow), no_imp, BOOL_RET);
                builder.add_method(
                    sel!(constrainFrameRect:toScreen:),
                    constrain_imp,
                    CONSTRAIN_FRAME_ENC,
                );
            }
        })
    }

    #[doc(hidden)] pub fn popup_view_class() -> &'static Class {
        static CLASS: OnceLock<&'static Class> = OnceLock::new();
        register_once(&CLASS, class!(NSView), c"RunePopupView", |builder| {
            // SAFETY: `accepts_first_mouse` matches `-(BOOL)acceptsFirstMouse:(NSEvent *)`.
            let first_mouse_imp: Imp = unsafe {
                std::mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *const NSEvent) -> BOOL,
                    Imp,
                >(accepts_first_mouse)
            };
            // SAFETY: `return_no` matches `-(BOOL)mouseDownCanMoveWindow`.
            let no_imp: Imp = unsafe {
                std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL, Imp>(
                    return_no,
                )
            };
            // SAFETY: `a11y_is_element` matches `-(BOOL)isAccessibilityElement`.
            let is_elem_imp: Imp = unsafe {
                std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL, Imp>(
                    a11y_is_element,
                )
            };
            // SAFETY: `a11y_children` matches `-(NSArray *)accessibilityChildren`.
            let children_imp: Imp = unsafe {
                std::mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut NSArray,
                    Imp,
                >(a11y_children)
            };
            // SAFETY: `a11y_focused_ui_element` matches `-(id)accessibilityFocusedUIElement`.
            let focused_imp: Imp = unsafe {
                std::mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut NSObject,
                    Imp,
                >(a11y_focused_ui_element)
            };
            // SAFETY: `a11y_hit_test` matches `-(id)accessibilityHitTest:(NSPoint)`.
            let hit_test_imp: Imp = unsafe {
                std::mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, NSPoint) -> *mut NSObject,
                    Imp,
                >(a11y_hit_test)
            };
            type DragOpFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *const AnyObject) -> usize;
            type DragVoidFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *const AnyObject);
            type DragBoolFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *const AnyObject) -> BOOL;
            // SAFETY: Each IMP matches its public `NSDraggingDestination` selector signature.
            let (entered_imp, updated_imp, exited_imp, prepare_imp, perform_imp) = unsafe {
                (
                    std::mem::transmute::<DragOpFn, Imp>(drag_entered),
                    std::mem::transmute::<DragOpFn, Imp>(drag_updated),
                    std::mem::transmute::<DragVoidFn, Imp>(drag_exited),
                    std::mem::transmute::<DragBoolFn, Imp>(drag_prepare),
                    std::mem::transmute::<DragBoolFn, Imp>(drag_perform),
                )
            };
            // SAFETY: Selectors, IMPs, and Objective-C type encodings match AppKit's `NSView`,
            // public `NSAccessibility`, and public `NSDraggingDestination` protocol APIs.
            unsafe {
                builder.add_method(sel!(acceptsFirstMouse:), first_mouse_imp, BOOL_RET_OBJ);
                builder.add_method(sel!(mouseDownCanMoveWindow), no_imp, BOOL_RET);
                builder.add_method(sel!(isAccessibilityElement), is_elem_imp, BOOL_RET);
                builder.add_method(sel!(accessibilityChildren), children_imp, OBJ_RET);
                builder.add_method(sel!(accessibilityFocusedUIElement), focused_imp, OBJ_RET);
                builder.add_method(sel!(accessibilityHitTest:), hit_test_imp, OBJ_RET_PT);
                builder.add_method(sel!(draggingEntered:), entered_imp, USIZE_RET_OBJ);
                builder.add_method(sel!(draggingUpdated:), updated_imp, USIZE_RET_OBJ);
                builder.add_method(sel!(draggingExited:), exited_imp, VOID_RET_OBJ);
                builder.add_method(sel!(prepareForDragOperation:), prepare_imp, BOOL_RET_OBJ);
                builder.add_method(sel!(performDragOperation:), perform_imp, BOOL_RET_OBJ);
            }
        })
    }
}

#[doc(hidden)] pub fn appkit_rect_to_ns(rect: AppKitRect) -> NSRect {
    NSRect::new(
        NSPoint::new(rect.x, rect.y),
        NSSize::new(rect.width, rect.height),
    )
}

#[doc(hidden)] pub fn ns_rect_to_appkit(rect: NSRect) -> AppKitRect {
    AppKitRect::new(
        rect.origin.x,
        rect.origin.y,
        rect.size.width,
        rect.size.height,
    )
}

/// Snapshots all connected `NSScreen` frames, `visibleFrame`s, and `backingScaleFactor`s into
/// pure [`MacScreenMetrics`] structs.
#[doc(hidden)] pub fn query_screen_metrics() -> Vec<MacScreenMetrics> {
    autoreleasepool(|| {
        let screens = rune_screens();
        let Some(primary_height) = screens.first().map(|s| s.frame().size.height) else {
            return Vec::new();
        };
        screens
            .iter()
            .map(|s| MacScreenMetrics {
                primary_height,
                frame: ns_rect_to_appkit(s.frame()),
                visible_frame: ns_rect_to_appkit(s.visible_frame()),
                backing_scale: s.backing_scale_factor() as f32,
            })
            .collect()
    })
}

/// Computes `window`'s content-rect top-left origin in Rune top-down global desktop points.
#[doc(hidden)] pub fn window_content_origin_top_left(window: &NSWindow) -> Option<(f32, f32)> {
    let primary_height = primary_screen_height()?;
    let content = window.content_rect_for_frame_rect(window.frame());
    Some((
        content.origin.x as f32,
        (primary_height - content.origin.y - content.size.height) as f32,
    ))
}

/// Owned native macOS non-activating `NSPanel` and its layer-backed content `NSView`.
#[doc(hidden)] pub struct NativePopupPanel {
    panel: Retained<NSPanel>,
    view: Retained<NSView>,
    frame: AppKitRect,
    passive: bool,
    native_shadow: bool,
}

impl NativePopupPanel {
    /// Creates a hidden borderless non-activating `NSPanel` configured for crisp Retina GPU
    /// rendering with zero focus or app-activation steal.
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn new(frame: AppKitRect, passive: bool, native_shadow: bool) -> Option<Self> {
        let ns_frame = appkit_rect_to_ns(frame);
        let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
        // SAFETY: Caller verified AppKit main thread; `RunePopupPanel` inherits from `NSPanel`,
        // and `alloc` + `initWithContentRect:styleMask:backing:defer:` returns `+1` (or null).
        let panel_raw: *mut NSPanel = unsafe {
            let alloc: *mut AnyObject = msg_send![classes::popup_panel_class(), alloc];
            msg_send![
                alloc,
                initWithContentRect: ns_frame,
                styleMask: style,
                backing: NSBackingStoreType::Buffered,
                defer: NO
            ]
        };
        // SAFETY: `panel_raw` is `+1` retained per the `init` method family.
        let panel = unsafe { Retained::from_retained(panel_raw) }?;

        let bounds = NSRect::new(NSPoint::new(0.0, 0.0), ns_frame.size);
        // SAFETY: Caller verified main thread; `RunePopupView` inherits from `NSView`, and
        // `alloc` + `initWithFrame:` returns `+1` (or null).
        let view_raw: *mut NSView = unsafe {
            let alloc: *mut AnyObject = msg_send![classes::popup_view_class(), alloc];
            msg_send![alloc, initWithFrame: bounds]
        };
        // SAFETY: `view_raw` is `+1` retained per the `init` method family.
        let view = unsafe { Retained::from_retained(view_raw) }?;
        view.set_wants_layer(true);
        view.set_autoresizing_mask(AUTORESIZE_WIDTH_HEIGHT);

        // SAFETY: `panel` is a live retained `NSPanel` configured on the AppKit main thread.
        unsafe {
            panel.set_released_when_closed(false);
        }
        panel.set_floating_panel(true);
        panel.set_becomes_key_only_if_needed(true);
        panel.set_hides_on_deactivate(true);
        panel.set_has_shadow(native_shadow);
        panel.set_opaque(false);
        panel.set_background_color(Some(&NSColor::clear_color()));
        panel.set_ignores_mouse_events(passive);
        panel.set_accepts_mouse_moved_events(true);
        panel.set_animation_behavior(NSWindowAnimationBehavior::None);
        // SAFETY: `panel` is a live `NSPanel` on the main thread; both setters take `BOOL`.
        unsafe {
            let _: () = msg_send![&*panel, setMovable: NO];
            let _: () = msg_send![&*panel, setRestorable: NO];
        }
        panel.set_movable_by_window_background(false);
        panel.set_collection_behavior(
            NSWindowCollectionBehavior::MoveToActiveSpace
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Transient
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        apply_window_color_space(&panel, crate::MacColorSpace::Srgb, false);

        if panel.window_number() <= 0 {
            return None;
        }
        panel.set_content_view(Some(&view));

        Some(Self {
            panel,
            view,
            frame,
            passive,
            native_shadow,
        })
    }

    #[doc(hidden)] pub fn view(&self) -> &NSView {
        &self.view
    }

    #[doc(hidden)] pub fn create_a11y_adapter(
        &self,
        wake: crate::Waker,
    ) -> Option<crate::a11y_host::Adapter> {
        let view = &self.view;
        crate::a11y_host::Adapter::for_macos_view(view, wake, |handler| {
            classes::install_a11y_handler(view, handler)
        })
    }

    /// Registers this popup panel's `RunePopupView` as a native AppKit drag destination.
    #[doc(hidden)] pub fn install_drag_destination(
        &self,
        on_step: Option<std::rc::Rc<dyn Fn()>>,
    ) -> Option<crate::platform::macos::drop::DropTarget> {
        if !rune_objc::foundation::NSThread::is_main_thread() {
            return None;
        }
        let (guard, handler) = crate::platform::macos::drop::install_for_view(&self.view, on_step);
        classes::install_drag_handler(&self.view, handler);
        Some(guard)
    }

    /// Unregisters this popup panel's `RunePopupView` as a drag destination if installed.
    #[doc(hidden)] pub fn clear_drag_destination(&self) {
        if classes::clear_drag_handler(self.view.as_ptr().addr()) {
            self.view.unregister_dragged_types();
        }
    }

    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn retained_ns_window(&self) -> Retained<NSWindow> {
        // SAFETY: `NSPanel` is an Objective-C subclass of `NSWindow`; `cast` preserves `+1` count.
        unsafe { self.panel.clone().cast::<NSWindow>() }
    }

    #[doc(hidden)] pub fn window_number(&self) -> isize {
        self.panel.window_number()
    }

    #[doc(hidden)] pub const fn is_passive(&self) -> bool {
        self.passive
    }

    /// Attaches this panel as a child window ordered strictly above `parent` and orders it on
    /// screen without activating the application or stealing key focus.
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn attach_and_show(&self, parent: &NSWindow) {
        // SAFETY: `parent` and `self.panel` are live retained `NSWindow`/`NSPanel` instances on
        // the AppKit main thread, and `PanelLifecycle` guarantees `removeChildWindow:` runs
        // before either window closes or tears down.
        unsafe {
            let _: () = msg_send![
                parent,
                addChildWindow: self.panel.as_ptr(),
                ordered: NSWindowOrderingMode::Above
            ];
        }
        self.panel.order_front(None);
        if self.native_shadow {
            self.panel.invalidate_shadow();
        }
    }

    /// Moves and/or resizes the panel atomically in AppKit screen coordinates and refreshes the
    /// WindowServer drop shadow to match the new bounds when `native_shadow` is enabled.
    #[doc(hidden)] pub fn set_frame(&mut self, frame: AppKitRect) {
        if self.frame == frame {
            return;
        }
        self.frame = frame;
        let ns_rect = appkit_rect_to_ns(frame);
        self.panel.set_frame(ns_rect, false);
        self.view
            .set_frame(NSRect::new(NSPoint::new(0.0, 0.0), ns_rect.size));
        if self.native_shadow {
            self.panel.invalidate_shadow();
        }
    }

    /// Detaches this panel from `parent` via `removeChildWindow:`.
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn detach_from_parent(&self, parent: &NSWindow) {
        // SAFETY: Both `parent` and `self.panel` are live on the main thread.
        unsafe {
            let _: () = msg_send![parent, removeChildWindow: self.panel.as_ptr()];
        }
    }

    /// Orders the panel out, closes it, and clears its content view. Must ONLY be called after
    /// the backing `wgpu::Surface` has already been dropped.
    #[doc(hidden)] pub fn order_out_and_close(&self) {
        classes::clear_a11y_handler(self.view.as_ptr().addr(), None);
        self.clear_drag_destination();
        self.panel.order_out(None);
        self.panel.close();
        self.panel.set_content_view(None);
    }
}
