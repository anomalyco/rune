//! Main-thread AppKit application & view hook registries, `NSApp` probe, and direct-commit rules.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ops::Range;

use rune_objc::app_kit::{
    NSApplication, NSCursor, NSEvent, NSEventModifierFlags, NSMenu, NSMenuItem, NSView, NSWindow,
};
use rune_objc::foundation::NSArray;
use rune_objc::{AnyObject, Block, NSPoint, NSString, Retained, Sel, msg_send, sel};

use super::MainThreadMarker;
use super::app::RuneApplicationDelegate;
use super::objc::{is_kind_of, obj_responds_to};
use super::window_delegate::RuneWindowDelegate;
use crate::keyboard::SmolStr;
use crate::platform::macos::OptionAsAlt;

#[link(name = "AppKit", kind = "framework")]
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    static NSApp: *mut AnyObject;
}

/// Returns `true` when called on the main thread and AppKit's global `NSApp` singleton has
/// already been initialized.
pub(crate) fn has_shared_application() -> bool {
    if MainThreadMarker::new().is_none() {
        return false;
    }
    // SAFETY: `MainThreadMarker::new()` proved AppKit main-thread execution; `NSApp` is AppKit's
    // global pointer, null until `+[NSApplication sharedApplication]` initializes it. Reading the
    // pointer itself does not instantiate `NSApplication`.
    let raw: *mut AnyObject = unsafe { (&raw const NSApp).read() };
    !raw.is_null()
}

pub(crate) type DockMenuProvider = Box<dyn Fn() -> Option<Retained<NSMenu>>>;
pub(crate) type ReopenHandler = Box<dyn Fn(bool) -> bool>;
pub(crate) type ShouldTerminateHandler = fn() -> usize;
pub(crate) type WillTerminateDeferHandler = fn() -> bool;
pub(crate) type DidFinishLaunchingHandler = fn();
pub(crate) type ContinueUserActivityHandler = fn(&AnyObject) -> bool;
pub(crate) type RemoteNotificationHandler = fn(Option<&AnyObject>);
pub(crate) type StandardMenuActionHandler = fn(&NSView, Sel);
pub(crate) type StandardMenuValidator = fn(&NSView, &NSMenuItem) -> bool;

thread_local! {
    static STANDARD_MENU_HANDLER: Cell<Option<StandardMenuActionHandler>> = const { Cell::new(None) };
    static STANDARD_MENU_VALIDATOR: Cell<Option<StandardMenuValidator>> = const { Cell::new(None) };
    static DOCK_MENU_PROVIDER: RefCell<Option<DockMenuProvider>> = const { RefCell::new(None) };
    static REOPEN_HANDLER: RefCell<Option<ReopenHandler>> = const { RefCell::new(None) };
    static SHOULD_TERMINATE_HANDLER: Cell<Option<ShouldTerminateHandler>> = const { Cell::new(None) };
    static WILL_TERMINATE_DEFER_HANDLER: Cell<Option<WillTerminateDeferHandler>> =
        const { Cell::new(None) };
    static DID_FINISH_LAUNCHING_HANDLER: Cell<Option<DidFinishLaunchingHandler>> =
        const { Cell::new(None) };
    static CONTINUE_USER_ACTIVITY_HANDLER: Cell<Option<ContinueUserActivityHandler>> =
        const { Cell::new(None) };
    static DID_REGISTER_REMOTE_NOTIFICATIONS: Cell<Option<RemoteNotificationHandler>> =
        const { Cell::new(None) };
    static DID_FAIL_REMOTE_NOTIFICATIONS: Cell<Option<RemoteNotificationHandler>> =
        const { Cell::new(None) };
    static DID_RECEIVE_REMOTE_NOTIFICATION: Cell<Option<RemoteNotificationHandler>> =
        const { Cell::new(None) };
}

/// Returns `true` when `NSApp` exists and has a non-Rune `NSApplicationDelegate` installed.
fn has_foreign_delegate(_mtm: MainThreadMarker) -> bool {
    if !has_shared_application() {
        return false;
    }
    // SAFETY: `_mtm` proves main-thread execution and `NSApp` is already initialized.
    let app = unsafe { NSApplication::shared_application() };
    app.delegate().is_some_and(|delegate| !is_kind_of(&delegate, RuneApplicationDelegate::class()))
}

/// Returns `true` when `NSApp` exists and has a non-Rune delegate responding to `selector`.
fn foreign_delegate_responds(_mtm: MainThreadMarker, selector: Sel) -> bool {
    if !has_shared_application() {
        return false;
    }
    // SAFETY: `_mtm` proves main-thread execution and `NSApp` is already initialized.
    let app = unsafe { NSApplication::shared_application() };
    let Some(delegate) = app.delegate() else {
        return false;
    };
    !is_kind_of(&delegate, RuneApplicationDelegate::class())
        && obj_responds_to(&delegate, selector)
}

pub(crate) fn set_standard_menu_action_handler(handler: Option<StandardMenuActionHandler>) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    STANDARD_MENU_HANDLER.set(handler);
}

#[inline]
pub(crate) fn has_standard_menu_handler() -> bool {
    STANDARD_MENU_HANDLER.get().is_some()
}

pub(crate) fn invoke_standard_menu_handler(view: &NSView, selector: Sel) {
    if let Some(handler) = STANDARD_MENU_HANDLER.get() {
        handler(view, selector);
    }
}

pub(crate) fn set_standard_menu_validator(validator: Option<StandardMenuValidator>) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    STANDARD_MENU_VALIDATOR.set(validator);
}

/// `-[RuneView validateMenuItem:]` (`NSMenuItemValidation`).
///
/// # Safety
/// Called by AppKit on the main thread with a live `RuneView` receiver and `NSMenuItem` argument.
pub(crate) unsafe extern "C-unwind" fn imp_validate_menu_item(
    this: *mut AnyObject,
    _cmd: Sel,
    item: *const AnyObject,
) -> rune_objc::BOOL {
    let Some(validator) = STANDARD_MENU_VALIDATOR.get() else {
        return rune_objc::YES;
    };
    // SAFETY: AppKit passes a live `RuneView` (`NSView` subclass) and `NSMenuItem` on the main thread.
    let (view, item) = unsafe { (this.cast::<NSView>().as_ref(), item.cast::<NSMenuItem>().as_ref()) };
    match (view, item) {
        (Some(v), Some(i)) => rune_objc::objc_bool(validator(v, i)),
        _ => rune_objc::YES,
    }
}

pub(crate) fn is_standard_menu_selector(selector: Sel) -> bool {
    selector == sel!(undo:)
        || selector == sel!(redo:)
        || selector == sel!(cut:)
        || selector == sel!(copy:)
        || selector == sel!(paste:)
        || selector == sel!(selectAll:)
        || selector == sel!(performMiniaturize:)
        || selector == sel!(performClose:)
}

pub(crate) fn set_dock_menu_provider(
    provider: Option<DockMenuProvider>,
) -> Result<(), &'static str> {
    if MainThreadMarker::new().is_none() {
        return Err("menus require the main thread");
    }
    if provider.is_some() {
        // SAFETY: `MainThreadMarker::new()` confirmed main-thread execution above.
        let app = unsafe { NSApplication::shared_application() };
        let Some(delegate) = app.delegate() else {
            return Err("missing application delegate");
        };
        if !is_kind_of(&delegate, RuneApplicationDelegate::class()) {
            if obj_responds_to(&delegate, sel!(applicationDockMenu:)) {
                return Err("application delegate already supplies a Dock menu");
            }
            return Err("could not install Dock menu hook");
        }
    }
    DOCK_MENU_PROVIDER.with(|slot| *slot.borrow_mut() = provider);
    Ok(())
}

pub(crate) fn invoke_dock_menu_provider() -> Option<Retained<NSMenu>> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        DOCK_MENU_PROVIDER
            .try_with(|slot| slot.try_borrow().ok().and_then(|p| p.as_ref().map(|f| f())))
            .ok()
            .flatten()
            .flatten()
    }))
    .unwrap_or(None)
}

pub(crate) fn set_reopen_handler(handler: Option<ReopenHandler>) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    if handler.is_some() && has_foreign_delegate(mtm) {
        return false;
    }
    REOPEN_HANDLER.with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut() {
            *guard = handler;
        }
    });
    true
}

pub(crate) fn invoke_reopen_handler(has_visible_windows: bool) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        REOPEN_HANDLER
            .try_with(|slot| {
                slot.try_borrow()
                    .ok()
                    .and_then(|h| h.as_ref().map(|f| f(has_visible_windows)))
            })
            .ok()
            .flatten()
            .unwrap_or(true)
    }))
    .unwrap_or(true)
}

pub(crate) fn set_should_terminate_handler(handler: Option<ShouldTerminateHandler>) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    if handler.is_some() && has_foreign_delegate(mtm) {
        return false;
    }
    SHOULD_TERMINATE_HANDLER.set(handler);
    true
}

pub(crate) fn invoke_should_terminate_handler() -> usize {
    const NSTERMINATE_NOW: usize = 1;
    std::panic::catch_unwind(|| {
        SHOULD_TERMINATE_HANDLER
            .get()
            .map_or(NSTERMINATE_NOW, |handler| handler())
    })
    .unwrap_or(NSTERMINATE_NOW)
}

pub(crate) fn set_will_terminate_defer_handler(handler: Option<WillTerminateDeferHandler>) {
    if MainThreadMarker::new().is_some() {
        WILL_TERMINATE_DEFER_HANDLER.set(handler);
    }
}

pub(crate) fn set_did_finish_launching_handler(handler: Option<DidFinishLaunchingHandler>) {
    if MainThreadMarker::new().is_some() {
        DID_FINISH_LAUNCHING_HANDLER.set(handler);
    }
}

pub(crate) fn invoke_did_finish_launching_handler() {
    std::panic::catch_unwind(|| {
        if let Some(handler) = DID_FINISH_LAUNCHING_HANDLER.get() {
            handler();
        }
    })
    .ok();
}

pub(crate) fn should_defer_will_terminate() -> bool {
    std::panic::catch_unwind(|| {
        WILL_TERMINATE_DEFER_HANDLER.get().is_some_and(|handler| handler())
    })
    .unwrap_or(false)
}

pub(crate) fn trigger_internal_exit() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    if let Some(delegate) = RuneApplicationDelegate::get(mtm) {
        delegate.internal_exit();
    }
}

pub(crate) fn has_foreign_continue_user_activity_delegate() -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    foreign_delegate_responds(
        mtm,
        sel!(application:continueUserActivity:restorationHandler:),
    )
}

pub(crate) fn set_continue_user_activity_handler(
    handler: Option<ContinueUserActivityHandler>,
) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    if handler.is_some() && has_foreign_delegate(mtm) {
        return false;
    }
    CONTINUE_USER_ACTIVITY_HANDLER.set(handler);
    true
}

pub(crate) fn invoke_continue_user_activity_handler(activity: &AnyObject) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        CONTINUE_USER_ACTIVITY_HANDLER
            .get()
            .is_some_and(|handler| handler(activity))
    }))
    .unwrap_or(false)
}

pub(crate) fn set_remote_notification_handlers(
    did_register: Option<RemoteNotificationHandler>,
    did_fail: Option<RemoteNotificationHandler>,
    did_receive: Option<RemoteNotificationHandler>,
) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    if (did_register.is_some() || did_fail.is_some() || did_receive.is_some())
        && has_foreign_delegate(mtm)
    {
        return false;
    }
    DID_REGISTER_REMOTE_NOTIFICATIONS.set(did_register);
    DID_FAIL_REMOTE_NOTIFICATIONS.set(did_fail);
    DID_RECEIVE_REMOTE_NOTIFICATION.set(did_receive);
    true
}

fn invoke_remote_notification(
    slot: &'static std::thread::LocalKey<Cell<Option<RemoteNotificationHandler>>>,
    arg: Option<&AnyObject>,
) {
    if let Some(handler) = slot.try_with(Cell::get).ok().flatten()
        && let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handler(arg)))
        && let Err(nested) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload)))
    {
        // A panicking `Drop` on a caught `panic_any` payload must never unwind into AppKit.
        std::mem::forget(nested);
    }
}

pub(crate) fn invoke_did_register_remote_notifications(device_token: Option<&AnyObject>) {
    invoke_remote_notification(&DID_REGISTER_REMOTE_NOTIFICATIONS, device_token);
}

pub(crate) fn invoke_did_fail_remote_notifications(error: Option<&AnyObject>) {
    invoke_remote_notification(&DID_FAIL_REMOTE_NOTIFICATIONS, error);
}

pub(crate) fn invoke_did_receive_remote_notification(user_info: Option<&AnyObject>) {
    invoke_remote_notification(&DID_RECEIVE_REMOTE_NOTIFICATION, user_info);
}

/// Detaches any adopted panel registered on `source`'s [`RuneWindowDelegate`].
pub(crate) fn detach_panel_for_source(source: &NSWindow) {
    if let Some(delegate) = source.delegate()
        && let Some(delegate) = RuneWindowDelegate::downcast_ref(&delegate)
    {
        delegate.detach_from_panel();
    }
}

/// Delivers a synthetic `effectiveAppearance` KVO change dictionary to `window`'s
/// [`RuneWindowDelegate`] appearance observer.
pub(crate) fn deliver_appearance_kvo_change(
    window: &NSWindow,
    change: &rune_objc::foundation::NSDictionary,
) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    if let Some(delegate) = window.delegate()
        && let Some(delegate) = RuneWindowDelegate::downcast_ref(&delegate)
    {
        delegate.deliver_appearance_change(change);
    }
}

// --- Direct IME commit rules (non-marked `insertText:` inside `keyDown:`) ---

/// IOKit device-dependent Option key masks (`NX_DEVICELALTKEYMASK`, `NX_DEVICERALTKEYMASK`).
pub(crate) const NX_DEVICELALTKEYMASK: usize = 0x0000_0020;
pub(crate) const NX_DEVICERALTKEYMASK: usize = 0x0000_0040;

pub(crate) fn option_as_alt_matches(
    mode: OptionAsAlt,
    alt_pressed: bool,
    flags_bits: usize,
) -> bool {
    if !alt_pressed {
        return false;
    }
    match mode {
        OptionAsAlt::None => false,
        OptionAsAlt::OnlyLeft => flags_bits & NX_DEVICELALTKEYMASK != 0,
        OptionAsAlt::OnlyRight => flags_bits & NX_DEVICERALTKEYMASK != 0,
        OptionAsAlt::Both => true,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ActiveDirectKeyDown {
    pub(crate) chars: Option<SmolStr>,
    pub(crate) chars_ignoring_mods: Option<SmolStr>,
    pub(crate) ctrl: bool,
    pub(crate) cmd: bool,
    pub(crate) alt: bool,
    pub(crate) option_as_alt: bool,
    pub(crate) commit: Option<String>,
    pub(crate) replacement: Option<Range<usize>>,
    pub(crate) defer_dead_key_preedit: bool,
    pub(crate) deferred_preedit: Option<(String, Option<(usize, usize)>)>,
}

impl ActiveDirectKeyDown {
    /// Takes a buffered direct commit and its paired replacement range before a subsequent
    /// `setMarkedText:` opens a new preedit in the same `keyDown:`, canceling Option dead-key
    /// deferral because text has already been committed.
    pub(crate) fn take_commit_for_preedit(&mut self) -> Option<(String, Option<Range<usize>>)> {
        let commit = self.commit.take()?;
        self.defer_dead_key_preedit = false;
        Some((commit, self.replacement.take()))
    }
}

/// Decides whether an `insertText:replacementRange:` call without marked text during `keyDown:`
/// is text substituted by an input method (such as full-width CJK punctuation `，` for `,`) or
/// non-alphabetic, non-whitespace layout output produced under `Ctrl` that differs from
/// `charactersIgnoringModifiers` (such as `Ctrl+Option+,` / `Ctrl+Option+.` on the Russian
/// layout), which `KeyboardInput` would otherwise drop as a command chord.
pub(crate) fn should_direct_commit(
    key_down: &ActiveDirectKeyDown,
    has_marked_text: bool,
    inserted: &str,
    has_replacement_range: bool,
) -> bool {
    if has_marked_text || inserted.is_empty() || inserted.chars().any(char::is_control) {
        return false;
    }
    if key_down.cmd || (key_down.alt && key_down.option_as_alt) {
        return false;
    }
    if key_down.ctrl {
        return key_down.chars_ignoring_mods.as_deref().is_some_and(|ign| ign != inserted)
            && !inserted.chars().all(|c| c.is_alphabetic() || c.is_whitespace());
    }
    if has_replacement_range {
        return true;
    }
    if key_down.chars.as_deref() == Some(inserted) {
        return false;
    }
    if key_down.alt && key_down.chars_ignoring_mods.as_deref() == Some(inserted) {
        return false;
    }
    true
}

/// Objective-C block type for `application:continueUserActivity:restorationHandler:`, registered
/// as `@?` in the Objective-C runtime method signature (`B@:@@@?` on arm64, `c@:@@@?` on x86_64).
pub(crate) type RestorationHandlerBlock = Block<dyn Fn(*mut AnyObject)>;

/// Per-key-press metadata paired 1:1 with a dispatched or deferred `WindowEvent::KeyboardInput`.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct KeyEventMetadata {
    pub(crate) key_commands: Vec<String>,
    pub(crate) direct_commit: Option<String>,
    pub(crate) direct_commit_replacement: Option<Option<Range<usize>>>,
    pub(crate) dead_key_preedit: Option<(String, Option<(usize, usize)>)>,
}

/// FIFO queue + active dispatch slot ensuring reentrant deferred keyboard events never overwrite
/// earlier events' `doCommandBySelector:` commands or direct IME commits.
#[derive(Debug, Default)]
pub(crate) struct KeyMetadataQueue {
    deferred: VecDeque<KeyEventMetadata>,
    active: KeyEventMetadata,
}

impl KeyMetadataQueue {
    pub(crate) fn push_deferred(&mut self, meta: KeyEventMetadata) {
        self.deferred.push_back(meta);
    }

    pub(crate) fn activate_deferred(&mut self) -> KeyEventMetadata {
        let next = self.deferred.pop_front().unwrap_or_default();
        std::mem::replace(&mut self.active, next)
    }

    pub(crate) fn activate_immediate(&mut self, meta: KeyEventMetadata) -> KeyEventMetadata {
        std::mem::replace(&mut self.active, meta)
    }

    pub(crate) fn restore(&mut self, previous: KeyEventMetadata) {
        self.active = previous;
    }

    pub(crate) fn clear_active(&mut self) {
        self.active.key_commands.clear();
        self.active.direct_commit = None;
        self.active.direct_commit_replacement = None;
        self.active.dead_key_preedit = None;
    }

    pub(crate) fn take_key_commands(&mut self) -> Vec<String> {
        std::mem::take(&mut self.active.key_commands)
    }

    pub(crate) fn take_direct_commit(&mut self) -> Option<String> {
        self.active.direct_commit.take()
    }

    pub(crate) fn take_direct_commit_replacement(&mut self) -> Option<Option<Range<usize>>> {
        self.active.direct_commit_replacement.take()
    }

    pub(crate) fn take_dead_key_preedit(&mut self) -> Option<(String, Option<(usize, usize)>)> {
        self.active.dead_key_preedit.take()
    }
}

impl super::view::RuneView {
    pub(crate) fn mouse_down_can_move_window(&self) -> bool {
        self.view_state().mouse_down_can_move_window.get()
    }

    pub(crate) fn set_mouse_down_can_move_window(&self, can_move: bool) {
        self.view_state().mouse_down_can_move_window.set(can_move);
    }

    pub(crate) fn set_hit_test_filter(&self, filter: Option<super::view::HitTestFilter>) {
        *self.view_state().hit_test_filter.borrow_mut() = filter;
    }

    pub(crate) fn set_drag_destination(
        &self,
        dragged_types: &[&str],
        handler: Option<std::rc::Rc<dyn crate::platform::macos::MacosDragDestination>>,
    ) -> bool {
        let enabled = handler.is_some();
        *self.view_state().drag_destination.borrow_mut() = handler;
        if enabled {
            if !dragged_types.is_empty() {
                let ns_types: Vec<NSString> =
                    dragged_types.iter().map(|s| NSString::from_str(s)).collect();
                let ptrs: Vec<*const AnyObject> =
                    ns_types.iter().map(NSString::as_objc_ptr).collect();
                // SAFETY: `ns_types` keeps every `NSString` alive across `NSArray::from_ptrs`.
                let arr = unsafe { NSArray::from_ptrs(&ptrs) };
                // SAFETY: Main-thread AppKit `-[NSView registerForDraggedTypes:]` with `NSString`s.
                unsafe { self.register_for_dragged_types(&arr) };
            }
        } else {
            self.unregister_dragged_types();
        }
        true
    }

    pub(crate) fn dispatch_dragging_entered(&self, info: &AnyObject) -> usize {
        let Some(handler) = self.view_state().drag_destination.borrow().clone() else {
            return 0;
        };
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handler.dragging_entered(self, info)
        }))
        .unwrap_or(0)
    }

    pub(crate) fn dispatch_dragging_updated(&self, info: &AnyObject) -> usize {
        let Some(handler) = self.view_state().drag_destination.borrow().clone() else {
            return 0;
        };
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handler.dragging_updated(self, info)
        }))
        .unwrap_or(0)
    }

    pub(crate) fn dispatch_dragging_exited(&self, info: Option<&AnyObject>) {
        let Some(handler) = self.view_state().drag_destination.borrow().clone() else {
            return;
        };
        drop(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handler.dragging_exited(self, info);
        })));
    }

    pub(crate) fn dispatch_prepare_for_drag(&self, info: &AnyObject) -> bool {
        let Some(handler) = self.view_state().drag_destination.borrow().clone() else {
            return false;
        };
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handler.prepare_for_drag_operation(self, info)
        }))
        .unwrap_or(false)
    }

    pub(crate) fn dispatch_perform_drag(&self, info: &AnyObject) -> bool {
        let Some(handler) = self.view_state().drag_destination.borrow().clone() else {
            return false;
        };
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handler.perform_drag_operation(self, info)
        }))
        .unwrap_or(false)
    }

    pub(crate) fn take_quick_look(&self) -> Option<(f64, f64)> {
        self.view_state().pending_quick_look.take()
    }

    pub(crate) fn set_fn_key_tracking(&self, enabled: bool) {
        self.view_state().fn_tracking_enabled.set(enabled);
        if !enabled {
            self.view_state().fn_transitions.borrow_mut().clear();
        }
    }

    pub(crate) fn record_fn_flags_changed(&self, event: &NSEvent) {
        if self.view_state().fn_tracking_enabled.get() && event.key_code() == Some(0x3f) {
            let pressed = event.modifier_flags().contains(NSEventModifierFlags::Function);
            self.view_state().fn_transitions.borrow_mut().push(pressed);
        }
    }

    pub(crate) fn take_fn_key_transitions(&self) -> Vec<bool> {
        std::mem::take(&mut *self.view_state().fn_transitions.borrow_mut())
    }

    pub(crate) fn set_media_key_tracking(&self, handler: Option<super::view::MediaKeyHandler>) {
        *self.view_state().media_key_handler.borrow_mut() = handler;
    }

    pub(crate) fn handle_system_defined_event(&self, event: &NSEvent) -> bool {
        let Some(handler) = self.view_state().media_key_handler.borrow().clone() else {
            return false;
        };
        let subtype = event.subtype().0;
        // SAFETY: `event` is a live `NSEventType::SystemDefined` on the AppKit main thread.
        let data1: isize = unsafe { msg_send![event, data1] };
        let flags = event.modifier_flags().bits();
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handler(subtype, data1, flags)))
            .unwrap_or(false)
    }

    pub(crate) fn passes_hit_test_filter(&self, point: NSPoint) -> bool {
        let Some(filter) = self.view_state().hit_test_filter.borrow().clone() else {
            return true;
        };
        let superview = self.superview();
        let local = self.convert_point_from_view(point, superview.as_deref());
        let bounds = self.bounds();
        let y = if self.is_flipped() {
            local.y - bounds.origin.y
        } else {
            bounds.origin.y + bounds.size.height - local.y
        };
        filter((local.x - bounds.origin.x) as f32, y as f32)
    }

    pub(crate) fn cursor_icon(&self) -> Retained<NSCursor> {
        self.view_state().cursor_state.borrow().cursor.clone()
    }

    pub(crate) fn set_cursor_icon(&self, icon: Retained<NSCursor>) {
        self.view_state().cursor_state.borrow_mut().cursor = icon;
    }

    pub(crate) fn set_cursor_visible(&self, visible: bool) -> bool {
        let mut state = self.view_state().cursor_state.borrow_mut();
        if visible != state.visible {
            state.visible = visible;
            true
        } else {
            false
        }
    }

    pub(crate) fn reset_modifiers(&self) {
        if !self.view_state().modifiers.get().state().is_empty() {
            self.view_state().modifiers.set(crate::event::Modifiers::default());
            self.queue_event(crate::event::WindowEvent::ModifiersChanged(
                crate::event::Modifiers::default(),
            ));
        }
    }

    pub(crate) fn set_option_as_alt(&self, value: OptionAsAlt) {
        self.view_state().option_as_alt.set(value);
    }

    pub(crate) fn option_as_alt(&self) -> OptionAsAlt {
        self.view_state().option_as_alt.get()
    }

    pub(crate) fn update_modifiers(&self, ns_event: &NSEvent, is_flags_changed: bool) {
        let current = super::keyboard::event_mods(ns_event);
        let prev = self.view_state().modifiers.get();
        self.view_state().modifiers.set(current);
        if is_flags_changed {
            let events = super::keyboard::flags_changed_key_events(
                ns_event,
                current,
                &self.view_state().phys_modifiers,
            );
            for ev in events {
                self.queue_event(ev);
            }
        }
        if prev != current {
            self.queue_event(crate::event::WindowEvent::ModifiersChanged(current));
        }
    }

    pub(crate) fn mouse_click(&self, event: &NSEvent, state: crate::event::ElementState) {
        use crate::event::{MouseButton, WindowEvent};
        let Some(button_num) = event.button_number() else { return };
        let button = match button_num {
            0 => MouseButton::Left,
            1 => MouseButton::Right,
            2 => MouseButton::Middle,
            3 => MouseButton::Back,
            4 => MouseButton::Forward,
            n => MouseButton::Other(n as u16),
        };
        if button == MouseButton::Left {
            match state {
                crate::event::ElementState::Pressed => super::drag::note_left_mouse_down(event),
                crate::event::ElementState::Released => super::drag::note_left_mouse_up(),
            }
        }
        self.update_modifiers(event, false);
        self.queue_event(WindowEvent::MouseInput { device_id: super::DEVICE_ID, state, button, time: super::gestures::event_time(event) });
    }

    pub(crate) fn mouse_motion(&self, event: &NSEvent) {
        self.mouse_motion_inner(event, false);
    }

    pub(crate) fn mouse_motion_inner(&self, event: &NSEvent, dedup: bool) {
        if !dedup && super::drag::handle_window_drag_motion(self, event) {
            return;
        }
        let window_point = event.location_in_window();
        let view_point = self.convert_point_from_view(window_point, None);
        let frame = self.frame();

        if (view_point.x.is_sign_negative()
            || view_point.y.is_sign_negative()
            || view_point.x > frame.size.width
            || view_point.y > frame.size.height)
            && NSEvent::pressed_mouse_buttons() == 0
        {
            return;
        }

        let Some(scale) = self.scale_factor() else { return };
        let position = crate::dpi::LogicalPosition::new(view_point.x, view_point.y)
            .to_physical::<f64>(scale);
        if dedup
            && !super::gestures::should_emit_synthetic_mouse_motion(
                self.view_state().last_mouse_location.get(),
                position,
            )
        {
            return;
        }

        self.update_modifiers(event, false);
        self.view_state()
            .last_mouse_location
            .set(Some(super::gestures::physical_position_key(position)));
        self.queue_event(crate::event::WindowEvent::CursorMoved {
            device_id: super::DEVICE_ID,
            position,
            time: super::gestures::event_time(event),
        });
        super::cursor::retry_pending_cursor(self);
    }
}
