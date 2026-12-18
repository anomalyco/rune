//! macOS `RuneWindowDelegate` (`NSWindowDelegate`), KVO appearance observer, and chrome/cursor ops.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, Mutex, OnceLock};

use rune_objc::app_kit::{
    NSAppearance, NSApplication, NSApplicationPresentationOptions, NSRequestUserAttentionType,
    NSResponder, NSView, NSWindow, NSWindowButton, NSWindowOcclusionState, NSWindowSharingType,
    NSWindowStyleMask,
};
use rune_objc::foundation::{
    NSDictionary, NSKeyValueChangeNewKey, NSKeyValueChangeOldKey, NSKeyValueObservingOptions,
    NSNotification, NSNumber, NSObject,
};
use rune_objc::{
    AnyObject, BOOL, CGFloat, Class, NO, NSPoint, NSRect, NSSize, NSString, Retained, Sel,
    autoreleasepool, class, from_objc_bool, ivar_offset, msg_send, msg_send_super, register_once,
    sel,
};

use super::MainThreadMarker;
use super::app::RuneApplicationDelegate;
use super::event_loop::RunLoop;
use super::fullscreen::{
    FullscreenHideAction, FullscreenHideEvent, FullscreenHideState, appearance_to_theme,
    restore_and_release_display, theme_to_appearance, window_level_to_ns,
};
use super::monitor::flip_window_screen_coordinates;
use super::objc::{
    ENC_BOOL_OBJ, ENC_USIZE_OBJ_USIZE, ENC_VOID_0, ENC_VOID_1, ENC_VOID_4_KVO, IVAR_NAME,
    add_ivars_slot, add_m, add_protocol, down_ref, drop_ivars_on_main, impl_objc_subclass,
    read_ivars, retain_obj, set_style_flag, take_ivars, write_ivars,
};
use super::view::RuneView;
use super::window::{RuneWindow, new_ns_window};
use crate::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize, Position, Size};
use crate::event::{InnerSizeWriter, WindowEvent};
use crate::event_loop::{NotSupportedError, OsError};
use crate::window::{
    Fullscreen, Theme, UserAttentionType, WindowAttributes, WindowButtons, WindowId, WindowLevel,
};

#[derive(Debug)]
pub(crate) struct AdoptedPanel {
    pub(crate) panel: Retained<NSWindow>,
    pub(crate) ordinary: bool,
}

#[derive(Debug)]
pub(crate) struct DelegateState {
    pub(crate) app_delegate: Retained<RuneApplicationDelegate>,
    pub(crate) window: Retained<RuneWindow>,
    pub(crate) view: Retained<RuneView>,
    pub(crate) adopted_panel: RefCell<Option<AdoptedPanel>>,
    pub(crate) content_aspect_ratio: Cell<Option<NSSize>>,
    pub(crate) previous_position: Cell<NSPoint>,
    pub(crate) previous_scale_factor: Cell<f64>,
    pub(crate) resize_increments: Cell<NSSize>,
    pub(crate) decorations: Cell<bool>,
    pub(crate) resizable: Cell<bool>,
    pub(crate) maximized: Cell<bool>,
    pub(crate) deferred_maximized: Cell<Option<bool>>,
    pub(crate) save_presentation_opts: Cell<Option<NSApplicationPresentationOptions>>,
    pub(crate) initial_fullscreen: Cell<bool>,
    pub(crate) fullscreen: RefCell<Option<Fullscreen>>,
    pub(crate) pending_fullscreen: RefCell<Option<Fullscreen>>,
    pub(crate) target_fullscreen: RefCell<Option<Option<Fullscreen>>>,
    pub(crate) in_fullscreen_transition: Cell<bool>,
    pub(crate) fullscreen_hide: Cell<FullscreenHideState>,
    pub(crate) standard_frame: Cell<Option<NSRect>>,
    pub(crate) is_simple_fullscreen: Cell<bool>,
    pub(crate) saved_style: Cell<Option<NSWindowStyleMask>>,
    pub(crate) is_borderless_game: Cell<bool>,
    pub(crate) initial_active: Cell<bool>,
    pub(crate) last_appearance: Cell<Option<Theme>>,
    pub(crate) closing: Cell<bool>,
    pub(crate) fullscreen_retry_gen: Cell<u64>,
    pub(crate) pending_fullscreen_retry_gen: Cell<Option<u64>>,
    pub(crate) window_level: Cell<WindowLevel>,
    observing_appearance: Cell<bool>,
}

impl_objc_subclass!(RuneWindowDelegate => NSObject);

static RAW_CLASS: OnceLock<&'static Class> = OnceLock::new();
static CLASS_AND_OFFSET: OnceLock<(&'static Class, isize)> = OnceLock::new();

#[inline]
unsafe fn del_ref<'a>(this: *mut AnyObject) -> Option<&'a RuneWindowDelegate> {
    // SAFETY: Caller passes a live `RuneWindowDelegate` receiver from `objc_msgSend`.
    unsafe { this.cast::<RuneWindowDelegate>().as_ref() }
}

unsafe extern "C-unwind" fn imp_should_close(this: *mut AnyObject, _cmd: Sel, _: *mut NSWindow) -> BOOL {
    // SAFETY: Valid `RuneWindowDelegate` receiver on the main thread.
    let d = unsafe { del_ref(this) };
    if let Some(d) = d { d.queue_event(WindowEvent::CloseRequested); }
    NO
}

unsafe extern "C-unwind" fn imp_will_close(this: *mut AnyObject, _cmd: Sel, _: *mut NSNotification) {
    // SAFETY: Valid `RuneWindowDelegate` receiver on the main thread.
    let d = unsafe { del_ref(this) };
    if let Some(d) = d { d.on_will_close(); }
}

unsafe extern "C-unwind" fn imp_did_resize(this: *mut AnyObject, _cmd: Sel, _: *mut NSNotification) {
    // SAFETY: Valid `RuneWindowDelegate` receiver on the main thread.
    let d = unsafe { del_ref(this) };
    if let Some(d) = d { d.emit_move_event(); }
}

unsafe extern "C-unwind" fn imp_will_start_live(this: *mut AnyObject, _cmd: Sel, _: *mut NSNotification) {
    // SAFETY: Valid `RuneWindowDelegate` receiver on the main thread.
    let d = unsafe { del_ref(this) };
    if let Some(d) = d {
        let target = d.geometry_window();
        if let Some(ratio) = d.ivars().content_aspect_ratio.get() {
            // SAFETY: `target` is a live `NSWindow` on the main thread.
            unsafe { let (): () = msg_send![&*target, setContentAspectRatio: ratio]; }
        } else {
            let inc = d.ivars().resize_increments.get();
            // SAFETY: `target` is a live `NSWindow` on the main thread.
            unsafe { let (): () = msg_send![&*target, setContentResizeIncrements: inc]; }
        }
    }
}

unsafe extern "C-unwind" fn imp_did_end_live(this: *mut AnyObject, _cmd: Sel, _: *mut NSNotification) {
    // SAFETY: Valid `RuneWindowDelegate` receiver on the main thread.
    let d = unsafe { del_ref(this) };
    if let Some(d) = d {
        let target = d.geometry_window();
        if let Some(ratio) = d.ivars().content_aspect_ratio.get() {
            // SAFETY: `target` is a live `NSWindow` on the main thread.
            unsafe { let (): () = msg_send![&*target, setContentAspectRatio: ratio]; }
        } else {
            // SAFETY: `target` is a live `NSWindow` on the main thread.
            unsafe { let (): () = msg_send![&*target, setContentResizeIncrements: NSSize::new(1.0, 1.0)]; }
        }
    }
}

unsafe extern "C-unwind" fn imp_did_change_backing(this: *mut AnyObject, _cmd: Sel, _: *mut NSNotification) {
    // SAFETY: Valid `RuneWindowDelegate` receiver on the main thread.
    let d = unsafe { del_ref(this) };
    let Some(d) = d else { return };
    let scale_factor = d.scale_factor();
    d.queue_event(WindowEvent::ScreenChanged);
    if scale_factor == d.ivars().previous_scale_factor.get() { return; }
    d.ivars().previous_scale_factor.set(scale_factor);
    let mtm = d.mtm();
    let cloned = d.retain();
    RunLoop::main(mtm).queue_closure(move || cloned.handle_scale_factor_changed(scale_factor));
}

unsafe extern "C-unwind" fn imp_did_become_key(this: *mut AnyObject, _cmd: Sel, _: *mut NSNotification) {
    // SAFETY: Valid `RuneWindowDelegate` receiver on the main thread.
    let d = unsafe { del_ref(this) };
    if let Some(d) = d { d.queue_event(WindowEvent::Focused(true)); }
}

unsafe extern "C-unwind" fn imp_did_resign_key(this: *mut AnyObject, _cmd: Sel, _: *mut NSNotification) {
    // SAFETY: Valid `RuneWindowDelegate` receiver on the main thread.
    let d = unsafe { del_ref(this) };
    if let Some(d) = d {
        super::quit_key::on_window_resign_key(d.id());
        d.view().reset_modifiers();
        d.queue_event(WindowEvent::Focused(false));
    }
}

unsafe extern "C-unwind" fn imp_will_enter_fs(this: *mut AnyObject, _cmd: Sel, _: *mut NSNotification) {
    // SAFETY: Valid `RuneWindowDelegate` receiver on the main thread.
    let d = unsafe { del_ref(this) };
    if let Some(d) = d { d.on_will_enter_fullscreen(); }
}

unsafe extern "C-unwind" fn imp_will_use_fs_opts(
    this: *mut AnyObject,
    _cmd: Sel,
    _: *mut NSWindow,
    proposed: NSApplicationPresentationOptions,
) -> NSApplicationPresentationOptions {
    // SAFETY: Valid `RuneWindowDelegate` receiver on the main thread.
    let d = unsafe { del_ref(this) };
    if d.is_some_and(|d| matches!(*d.ivars().fullscreen.borrow(), Some(Fullscreen::Exclusive(_)))) {
        NSApplicationPresentationOptions::FullScreen
            | NSApplicationPresentationOptions::HideDock
            | NSApplicationPresentationOptions::HideMenuBar
    } else {
        proposed
    }
}

unsafe extern "C-unwind" fn imp_will_exit_fs(this: *mut AnyObject, _cmd: Sel, _: *mut NSNotification) {
    // SAFETY: Valid `RuneWindowDelegate` receiver on the main thread.
    let d = unsafe { del_ref(this) };
    if let Some(d) = d {
        d.ivars().in_fullscreen_transition.set(true);
        let action = d.step_fullscreen_hide(FullscreenHideEvent::WillExitFullScreen);
        d.apply_fullscreen_hide_action(action);
    }
}

unsafe extern "C-unwind" fn imp_did_enter_fs(this: *mut AnyObject, _cmd: Sel, _: *mut NSNotification) {
    // SAFETY: Valid `RuneWindowDelegate` receiver on the main thread.
    let d = unsafe { del_ref(this) };
    if let Some(d) = d { d.on_did_enter_fullscreen(); }
}

unsafe extern "C-unwind" fn imp_did_exit_fs(this: *mut AnyObject, _cmd: Sel, _: *mut NSNotification) {
    // SAFETY: Valid `RuneWindowDelegate` receiver on the main thread.
    let d = unsafe { del_ref(this) };
    if let Some(d) = d { d.on_did_exit_fullscreen(); }
}

unsafe extern "C-unwind" fn imp_did_fail_enter_fs(this: *mut AnyObject, _cmd: Sel, _: *mut NSWindow) {
    // SAFETY: Valid `RuneWindowDelegate` receiver on the main thread.
    let d = unsafe { del_ref(this) };
    if let Some(d) = d { d.on_did_fail_enter_fullscreen(); }
}

unsafe extern "C-unwind" fn imp_did_fail_exit_fs(this: *mut AnyObject, _cmd: Sel, _: *mut NSWindow) {
    // SAFETY: Valid `RuneWindowDelegate` receiver on the main thread.
    let d = unsafe { del_ref(this) };
    if let Some(d) = d { d.on_did_fail_exit_fullscreen(); }
}

unsafe extern "C-unwind" fn imp_did_change_occlusion(this: *mut AnyObject, _cmd: Sel, _: *mut NSNotification) {
    // SAFETY: Valid `RuneWindowDelegate` receiver on the main thread.
    let d = unsafe { del_ref(this) };
    if let Some(d) = d {
        let visible = d.effective_window().occlusion_state().contains(NSWindowOcclusionState::Visible);
        d.queue_event(WindowEvent::Occluded(!visible));
    }
}

unsafe extern "C-unwind" fn imp_did_miniaturize(this: *mut AnyObject, _cmd: Sel, _: *mut NSNotification) {
    // SAFETY: Valid `RuneWindowDelegate` receiver on the main thread.
    if let Some(d) = unsafe { del_ref(this) } { d.queue_event(WindowEvent::Occluded(true)); }
}

unsafe extern "C-unwind" fn imp_did_change_screen(this: *mut AnyObject, _cmd: Sel, _: *mut NSNotification) {
    // SAFETY: Valid `RuneWindowDelegate` receiver on the main thread.
    let d = unsafe { del_ref(this) };
    if let Some(d) = d {
        if d.ivars().is_simple_fullscreen.get()
            && let Some(screen) = d.window().screen()
        {
            d.window().set_frame(screen.frame(), true);
        }
        d.queue_event(WindowEvent::ScreenChanged);
    }
}

unsafe extern "C-unwind" fn imp_retry_initial_fs(this: *mut AnyObject, _cmd: Sel, token: *const AnyObject) {
    // SAFETY: Valid `RuneWindowDelegate` receiver and optional `NSNumber *` token from AppKit.
    let (d, tok) = unsafe { (del_ref(this), token.as_ref()) };
    if let (Some(d), Some(tok)) = (d, tok)
        && let Some(num) = down_ref::<NSNumber>(tok, class!(NSNumber))
    {
        d.retry_initial_fullscreen_if_current(num.unsigned_long_long_value());
    }
}

unsafe extern "C-unwind" fn imp_observe_value(
    this: *mut AnyObject,
    _cmd: Sel,
    key_path: *const AnyObject,
    _object: *const AnyObject,
    change: *const NSDictionary,
    _context: *mut c_void,
) {
    if this.is_null() || key_path.is_null() || change.is_null() {
        return;
    }
    // SAFETY: `key_path` is a non-null `NSString *` supplied by Foundation KVO.
    let path = unsafe { NSString::read_ptr(key_path) };
    if path != "effectiveAppearance" {
        return;
    }
    // SAFETY: `this` and `change` are non-null live Objective-C objects supplied by KVO.
    let (d, change) = unsafe { (&*this.cast::<RuneWindowDelegate>(), &*change) };
    d.on_appearance_change(change);
}

unsafe extern "C-unwind" fn imp_dealloc(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    let (_, offset) = RuneWindowDelegate::class_and_offset();
    // SAFETY: `_rune_ivars` holds null or `Box<DelegateState>`. Remove the registered KVO observer
    // while `self` and `window` are still live, swap the slot to null before `super dealloc`, and
    // drop `DelegateState` on the main queue if released off-thread.
    unsafe {
        let raw = take_ivars::<DelegateState>(this, offset);
        if !raw.is_null() {
            if (*raw).observing_appearance.replace(false) {
                let key = NSString::from_str("effectiveAppearance");
                let win_ptr = (*raw).window.as_objc_ptr();
                let (): () =
                    msg_send![win_ptr, removeObserver: this, forKeyPath: key.as_objc_ptr()];
            }
            drop_ivars_on_main(raw);
        }
        let (): () = msg_send_super![this, class!(NSObject), dealloc];
    }
}

type FnNotif = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSNotification);
type FnWin = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSWindow);

impl RuneWindowDelegate {
    fn class_and_offset() -> (&'static Class, isize) {
        *CLASS_AND_OFFSET.get_or_init(|| {
            let cls = register_once(&RAW_CLASS, class!(NSObject), c"RuneWindowDelegate", |b| {
                add_ivars_slot(b);
                add_protocol(b, c"NSWindowDelegate");
                // SAFETY: Every IMP matches its `NSWindowDelegate` / KVO selector ABI and encoding.
                unsafe {
                    add_m!(b, sel!(windowShouldClose:), imp_should_close, unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSWindow) -> BOOL, ENC_BOOL_OBJ);
                    add_m!(b, sel!(windowWillClose:), imp_will_close, FnNotif, ENC_VOID_1);
                    add_m!(b, sel!(windowDidResize:), imp_did_resize, FnNotif, ENC_VOID_1);
                    add_m!(b, sel!(windowWillStartLiveResize:), imp_will_start_live, FnNotif, ENC_VOID_1);
                    add_m!(b, sel!(windowDidEndLiveResize:), imp_did_end_live, FnNotif, ENC_VOID_1);
                    add_m!(b, sel!(windowDidMove:), imp_did_resize, FnNotif, ENC_VOID_1);
                    add_m!(b, sel!(windowDidChangeBackingProperties:), imp_did_change_backing, FnNotif, ENC_VOID_1);
                    add_m!(b, sel!(windowDidBecomeKey:), imp_did_become_key, FnNotif, ENC_VOID_1);
                    add_m!(b, sel!(windowDidResignKey:), imp_did_resign_key, FnNotif, ENC_VOID_1);
                    add_m!(b, sel!(windowWillEnterFullScreen:), imp_will_enter_fs, FnNotif, ENC_VOID_1);
                    add_m!(b, sel!(window:willUseFullScreenPresentationOptions:), imp_will_use_fs_opts, unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSWindow, NSApplicationPresentationOptions) -> NSApplicationPresentationOptions, ENC_USIZE_OBJ_USIZE);
                    add_m!(b, sel!(windowWillExitFullScreen:), imp_will_exit_fs, FnNotif, ENC_VOID_1);
                    add_m!(b, sel!(windowDidEnterFullScreen:), imp_did_enter_fs, FnNotif, ENC_VOID_1);
                    add_m!(b, sel!(windowDidExitFullScreen:), imp_did_exit_fs, FnNotif, ENC_VOID_1);
                    add_m!(b, sel!(windowDidFailToEnterFullScreen:), imp_did_fail_enter_fs, FnWin, ENC_VOID_1);
                    add_m!(b, sel!(windowDidFailToExitFullScreen:), imp_did_fail_exit_fs, FnWin, ENC_VOID_1);
                    add_m!(b, sel!(windowDidChangeOcclusionState:), imp_did_change_occlusion, FnNotif, ENC_VOID_1);
                    add_m!(b, sel!(windowDidMiniaturize:), imp_did_miniaturize, FnNotif, ENC_VOID_1);
                    add_m!(b, sel!(windowDidDeminiaturize:), imp_did_change_occlusion, FnNotif, ENC_VOID_1);
                    add_m!(b, sel!(windowDidChangeScreen:), imp_did_change_screen, FnNotif, ENC_VOID_1);
                    add_m!(b, sel!(retryInitialFullScreen:), imp_retry_initial_fs, unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *const AnyObject), ENC_VOID_1);
                    add_m!(b, sel!(observeValueForKeyPath:ofObject:change:context:), imp_observe_value, unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *const AnyObject, *const AnyObject, *const NSDictionary, *mut c_void), ENC_VOID_4_KVO);
                    add_m!(b, sel!(dealloc), imp_dealloc, unsafe extern "C-unwind" fn(*mut AnyObject, Sel), ENC_VOID_0);
                }
            });
            let offset = ivar_offset(cls, IVAR_NAME).expect("RuneWindowDelegate _rune_ivars");
            (cls, offset)
        })
    }

    pub(crate) fn class() -> &'static Class {
        Self::class_and_offset().0
    }

    #[inline]
    fn ivars(&self) -> &DelegateState {
        let (_, offset) = Self::class_and_offset();
        // SAFETY: `RuneWindowDelegate` is initialized with `DelegateState` in `new`.
        unsafe { read_ivars::<DelegateState>(self.as_objc_ptr(), offset) }
            .expect("RuneWindowDelegate ivars missing")
    }

    #[inline]
    pub(crate) fn mtm(&self) -> MainThreadMarker {
        // SAFETY: `RuneWindowDelegate` methods execute exclusively on the AppKit main thread.
        unsafe { MainThreadMarker::new_unchecked() }
    }

    fn on_will_close(&self) {
        self.ivars().closing.set(true);
        self.ivars().initial_fullscreen.set(false);
        self.invalidate_fullscreen_retry();
        self.detach_from_panel();
        if let Some(Fullscreen::Exclusive(mode)) = self.ivars().fullscreen.replace(None) {
            restore_and_release_display(&mode.monitor());
        }
        self.ivars().pending_fullscreen.replace(None);
        self.ivars().deferred_maximized.set(None);
        self.ivars().fullscreen_hide.set(FullscreenHideState::Windowed);
        autoreleasepool(|| {
            // SAFETY: Clearing weak delegate reference on the main thread during close.
            unsafe { self.window().set_delegate(None) };
        });
        self.queue_event(WindowEvent::Destroyed);
    }

    fn on_will_enter_fullscreen(&self) {
        self.invalidate_fullscreen_retry();
        let maximized = self.ivars().deferred_maximized.take().unwrap_or_else(|| self.is_zoomed());
        self.ivars().maximized.set(maximized);
        if self.ivars().fullscreen.borrow().is_none() {
            let monitor = self.current_monitor();
            *self.ivars().fullscreen.borrow_mut() = Some(Fullscreen::Borderless(monitor));
        }
        self.ivars().in_fullscreen_transition.set(true);
        let action = self.step_fullscreen_hide(FullscreenHideEvent::WillEnterFullScreen);
        self.apply_fullscreen_hide_action(action);
    }

    fn on_did_enter_fullscreen(&self) {
        self.ivars().initial_fullscreen.set(false);
        self.invalidate_fullscreen_retry();
        self.ivars().in_fullscreen_transition.set(false);
        self.reassert_exclusive_fullscreen_level();
        let action = self.step_fullscreen_hide(FullscreenHideEvent::DidEnterFullScreen);
        if action != FullscreenHideAction::None {
            self.ivars().target_fullscreen.replace(None);
            self.apply_fullscreen_hide_action(action);
            return;
        }
        if let Some(target) = self.ivars().target_fullscreen.take() {
            self.set_fullscreen(target);
        }
    }

    fn on_did_exit_fullscreen(&self) {
        self.restore_state_from_fullscreen();
        self.ivars().in_fullscreen_transition.set(false);
        let action = self.step_fullscreen_hide(FullscreenHideEvent::DidExitFullScreen);
        if action != FullscreenHideAction::None {
            self.ivars().target_fullscreen.replace(None);
            self.apply_fullscreen_hide_action(action);
            return;
        }
        if let Some(target) = self.ivars().target_fullscreen.take() {
            self.set_fullscreen(target);
        }
    }

    fn on_did_fail_enter_fullscreen(&self) {
        self.ivars().in_fullscreen_transition.set(false);
        self.ivars().target_fullscreen.replace(None);
        let action = self.step_fullscreen_hide(FullscreenHideEvent::DidFailToEnterFullScreen);
        if action != FullscreenHideAction::None {
            self.ivars().initial_fullscreen.set(false);
            self.invalidate_fullscreen_retry();
            self.restore_state_from_fullscreen();
            self.apply_fullscreen_hide_action(action);
            return;
        }
        let retry_fs = self.ivars().fullscreen.borrow().clone();
        self.restore_state_from_fullscreen();
        if self.ivars().initial_fullscreen.get()
            && !self.ivars().closing.get()
            && self.window().is_visible()
            && retry_fs.is_some()
        {
            self.ivars().pending_fullscreen.replace(retry_fs);
            let token = NSNumber::new_u64(self.arm_fullscreen_retry());
            // SAFETY: Schedules `retryInitialFullScreen:` on `self` (retaining the delegate)
            // with a monotonic generation token checked before calling `toggleFullScreen:`.
            unsafe {
                self.perform_selector_with_object_after_delay(
                    sel!(retryInitialFullScreen:),
                    Some(token.as_any_object()),
                    0.5,
                );
            }
        }
    }

    fn on_did_fail_exit_fullscreen(&self) {
        self.ivars().in_fullscreen_transition.set(false);
        self.ivars().target_fullscreen.replace(None);
        if self.window().style_mask().contains(NSWindowStyleMask::FullScreen)
            && self.ivars().fullscreen.borrow().is_none()
        {
            let monitor = self.current_monitor();
            *self.ivars().fullscreen.borrow_mut() = Some(Fullscreen::Borderless(monitor));
        }
        let action = self.step_fullscreen_hide(FullscreenHideEvent::DidFailToExitFullScreen);
        self.apply_fullscreen_hide_action(action);
    }

    fn on_appearance_change(&self, change: &NSDictionary) {
        // SAFETY: `NSKeyValueChangeOldKey` and `NSKeyValueChangeNewKey` are Foundation constants.
        let (old_val, new_val) = unsafe {
            (change.object_for_key(NSKeyValueChangeOldKey), change.object_for_key(NSKeyValueChangeNewKey))
        };
        let app_cls = class!(NSAppearance);
        let old = old_val.and_then(|v| down_ref::<NSAppearance>(&v, app_cls).map(retain_obj));
        let new = new_val.and_then(|v| down_ref::<NSAppearance>(&v, app_cls).map(retain_obj));

        let Some(new_app) = new else {
            if let Some(old_app) = old {
                self.ivars().last_appearance.set(Some(appearance_to_theme(&old_app)));
            }
            return;
        };

        let new_theme = appearance_to_theme(&new_app);
        let old_theme = old
            .map(|o| appearance_to_theme(&o))
            .or_else(|| self.ivars().last_appearance.get());
        self.ivars().last_appearance.set(Some(new_theme));

        if self.window_appearance().is_some() || old_theme == Some(new_theme) {
            return;
        }
        self.queue_event(WindowEvent::ThemeChanged(new_theme));
    }

    fn window_appearance(&self) -> Option<Retained<NSAppearance>> {
        // SAFETY: `self.window()` is a live `RuneWindow`; `-appearance` returns `+0` or null.
        let raw: *mut NSAppearance = unsafe { msg_send![self.window(), appearance] };
        // SAFETY: Retains the `+0` `NSAppearance *` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    pub(crate) fn new(
        app_delegate: &RuneApplicationDelegate,
        attrs: WindowAttributes,
        mtm: MainThreadMarker,
    ) -> Result<Retained<Self>, OsError> {
        let (window, view) = new_ns_window(app_delegate, &attrs, mtm)
            .ok_or_else(|| OsError::new("failed to create NSWindow"))?;

        let scale_factor = window.backing_scale_factor();
        let resize_increments =
            match attrs.resize_increments.map(|i| i.to_logical::<f64>(scale_factor)) {
                Some(LogicalSize { width, height }) if width >= 1.0 && height >= 1.0 => {
                    NSSize::new(width, height)
                }
                _ => NSSize::new(1.0, 1.0),
            };

        if let Some(appearance) = theme_to_appearance(attrs.preferred_theme) {
            window.set_appearance(Some(&appearance));
        }

        let (cls, offset) = Self::class_and_offset();
        let state = DelegateState {
            app_delegate: app_delegate.retain(),
            window: window.retain(),
            view,
            adopted_panel: RefCell::new(None),
            content_aspect_ratio: Cell::new(None),
            previous_position: Cell::new(flip_window_screen_coordinates(window.frame())),
            previous_scale_factor: Cell::new(scale_factor),
            resize_increments: Cell::new(resize_increments),
            decorations: Cell::new(attrs.decorations),
            resizable: Cell::new(attrs.resizable),
            maximized: Cell::new(attrs.maximized),
            deferred_maximized: Cell::new(None),
            save_presentation_opts: Cell::new(None),
            initial_fullscreen: Cell::new(attrs.fullscreen.is_some()),
            fullscreen: RefCell::new(None),
            pending_fullscreen: RefCell::new(None),
            target_fullscreen: RefCell::new(None),
            in_fullscreen_transition: Cell::new(false),
            fullscreen_hide: Cell::new(FullscreenHideState::Windowed),
            standard_frame: Cell::new(None),
            is_simple_fullscreen: Cell::new(false),
            saved_style: Cell::new(None),
            is_borderless_game: Cell::new(attrs.macos.borderless_game),
            initial_active: Cell::new(attrs.active),
            last_appearance: Cell::new(None),
            closing: Cell::new(false),
            fullscreen_retry_gen: Cell::new(0),
            pending_fullscreen_retry_gen: Cell::new(None),
            window_level: Cell::new(attrs.window_level),
            observing_appearance: Cell::new(false),
        };
        // SAFETY: `alloc` + writing `_rune_ivars` + designated `-[NSObject init]` returns a `+1`
        // `RuneWindowDelegate` (or releases `raw` on failure, firing `imp_dealloc`).
        let inited: *mut Self = unsafe {
            let raw: *mut AnyObject = msg_send![cls, alloc];
            assert!(!raw.is_null(), "RuneWindowDelegate alloc returned NULL");
            write_ivars(raw, offset, state);
            let obj: *mut AnyObject = msg_send![raw, init];
            obj.cast::<Self>()
        };
        // SAFETY: `inited` is `+1` retained per the `init` method family.
        let delegate =
            unsafe { Retained::from_retained(inited) }.expect("RuneWindowDelegate init failed");

        if scale_factor != 1.0 {
            let d = delegate.clone();
            RunLoop::main(mtm).queue_closure(move || d.handle_scale_factor_changed(scale_factor));
        }
        // SAFETY: `delegate` conforms to `NSWindowDelegate` and is retained by `MacOsWindow`.
        unsafe { window.set_delegate(Some(delegate.as_any_object())) };

        let key = NSString::from_str("effectiveAppearance");
        // SAFETY: Removed unconditionally in `imp_dealloc` when `observing_appearance` is true.
        unsafe {
            window.add_observer_for_key_path(
                delegate.as_any_object(),
                &key,
                NSKeyValueObservingOptions::New | NSKeyValueObservingOptions::Old,
                ptr::null_mut(),
            );
        }
        delegate.ivars().observing_appearance.set(true);

        if attrs.blur { delegate.set_blur(true); }
        if let Some(min) = attrs.min_inner_size { delegate.set_min_inner_size(Some(min)); }
        if let Some(max) = attrs.max_inner_size { delegate.set_max_inner_size(Some(max)); }
        delegate.set_window_level(attrs.window_level);
        delegate.set_cursor(attrs.cursor);
        delegate.queue_event(WindowEvent::Focused(false));

        let maximize_first = attrs.maximized && attrs.fullscreen.is_none();
        if maximize_first { delegate.set_maximized(true); }
        delegate.set_fullscreen_inner(attrs.fullscreen, attrs.visible);

        if attrs.visible {
            if attrs.active {
                window.make_key_and_order_front(None);
            } else {
                window.order_front(None);
            }
        }
        if attrs.maximized && !maximize_first { delegate.set_maximized(true); }
        delegate.view().begin_frame_observations();

        Ok(delegate)
    }

    pub(crate) fn state(&self) -> &DelegateState { self.ivars() }
    pub(crate) fn view(&self) -> Retained<RuneView> { self.ivars().view.clone() }
    pub(crate) fn window(&self) -> &RuneWindow { &self.ivars().window }

    /// Returns the adopted panel when attached (overlay or ordinary), else the source `RuneWindow`.
    pub(crate) fn effective_window(&self) -> Retained<NSWindow> {
        if let Some(adopted) = self.ivars().adopted_panel.borrow().as_ref() {
            return adopted.panel.clone();
        }
        self.window().to_ns_window()
    }

    /// Returns the adopted panel when attached as an ordinary panel host, else the source `RuneWindow`.
    pub(crate) fn geometry_window(&self) -> Retained<NSWindow> {
        if let Some(adopted) = self.ivars().adopted_panel.borrow().as_ref()
            && adopted.ordinary
        {
            return adopted.panel.clone();
        }
        self.window().to_ns_window()
    }

    pub(crate) fn id(&self) -> WindowId { self.window().id() }
    pub(crate) fn wants_initial_activation(&self) -> bool { self.ivars().initial_active.get() }

    fn queue_event(&self, event: WindowEvent) {
        self.ivars().app_delegate.maybe_queue_window_event(self.id(), event);
    }

    fn handle_scale_factor_changed(&self, scale_factor: CGFloat) {
        let win_id = self.id();
        let target = self.geometry_window();
        let content_size = target.content_rect_for_frame_rect(target.frame()).size;
        let suggested =
            LogicalSize::new(content_size.width, content_size.height).to_physical::<u32>(scale_factor);
        let shared = Arc::new(Mutex::new(suggested));
        self.ivars().app_delegate.handle_window_event(
            win_id,
            WindowEvent::ScaleFactorChanged {
                scale_factor,
                inner_size_writer: InnerSizeWriter::new(Arc::downgrade(&shared)),
            },
        );
        let physical_size = *shared.lock().unwrap_or_else(|e| e.into_inner());
        drop(shared);

        if physical_size != suggested {
            let logical = physical_size.to_logical::<f64>(scale_factor);
            target.set_content_size(NSSize::new(logical.width, logical.height));
        }
        self.ivars().app_delegate.handle_window_event(win_id, WindowEvent::Resized(physical_size));
    }

    fn emit_move_event(&self) {
        let target = self.geometry_window();
        let pos = flip_window_screen_coordinates(target.frame());
        if self.ivars().previous_position.get() == pos { return; }
        self.ivars().previous_position.set(pos);
        let phys = LogicalPosition::new(pos.x, pos.y).to_physical(self.scale_factor());
        self.queue_event(WindowEvent::Moved(phys));
    }

    pub(crate) fn set_style_mask(&self, mask: NSWindowStyleMask) {
        let window = self.window();
        let prev = window.first_responder();
        window.set_style_mask(mask);

        let win_ns: &NSWindow = window;
        let win_resp: &NSResponder = win_ns;
        let is_attached_responder = |r: &NSResponder| {
            !ptr::eq(r, win_resp)
                && down_ref::<NSView>(r.as_any_object(), class!(NSView))
                    .is_none_or(|v| v.window().is_some_and(|w| ptr::eq(&*w, win_ns)))
        };

        let curr = window.first_responder();
        if curr.as_deref().is_some_and(is_attached_responder) {
            return;
        }
        let prev_attached = prev.as_deref().filter(|p| is_attached_responder(*p));
        if prev_attached.is_none_or(|p| !window.make_first_responder(Some(p))) {
            let view = self.view();
            let _ = window.make_first_responder(Some(&*view));
        }
    }

    pub(crate) fn scale_factor(&self) -> f64 { self.effective_window().backing_scale_factor() }
    pub(crate) fn request_redraw(&self) { self.ivars().app_delegate.queue_redraw(self.id()); }

    pub(crate) fn outer_position(&self) -> Result<PhysicalPosition<i32>, NotSupportedError> {
        let pos = flip_window_screen_coordinates(self.geometry_window().frame());
        Ok(LogicalPosition::new(pos.x, pos.y).to_physical(self.scale_factor()))
    }

    pub(crate) fn inner_position(&self) -> Result<PhysicalPosition<i32>, NotSupportedError> {
        let target = self.geometry_window();
        let rect = target.content_rect_for_frame_rect(target.frame());
        let pos = flip_window_screen_coordinates(rect);
        Ok(LogicalPosition::new(pos.x, pos.y).to_physical(self.scale_factor()))
    }

    pub(crate) fn set_outer_position(&self, position: Position) {
        let pos = position.to_logical::<f64>(self.scale_factor());
        let target = self.geometry_window();
        let point = flip_window_screen_coordinates(NSRect::new(
            NSPoint::new(pos.x, pos.y),
            target.frame().size,
        ));
        // SAFETY: `target` is a live `NSWindow` on the main thread.
        unsafe { let (): () = msg_send![&*target, setFrameOrigin: point]; }
    }

    pub(crate) fn inner_size(&self) -> PhysicalSize<u32> {
        let target = self.geometry_window();
        let rect = target.content_rect_for_frame_rect(target.frame());
        LogicalSize::new(rect.size.width, rect.size.height).to_physical(self.scale_factor())
    }

    pub(crate) fn outer_size(&self) -> PhysicalSize<u32> {
        let frame = self.geometry_window().frame();
        LogicalSize::new(frame.size.width, frame.size.height).to_physical(self.scale_factor())
    }

    pub(crate) fn request_inner_size(&self, size: Size) -> Option<PhysicalSize<u32>> {
        let logical = size.to_logical::<f64>(self.scale_factor());
        self.geometry_window().set_content_size(NSSize::new(logical.width, logical.height));
        None
    }

    pub(crate) fn resize_increments(&self) -> Option<PhysicalSize<u32>> {
        let inc = self.ivars().resize_increments.get();
        if inc.width > 1.0 || inc.height > 1.0 {
            Some(LogicalSize::new(inc.width, inc.height).to_physical(self.scale_factor()))
        } else {
            None
        }
    }

    pub(crate) fn set_resize_increments(&self, increments: Option<Size>) {
        let inc = increments
            .map(|s| {
                let logical = s.to_logical::<f64>(self.scale_factor());
                NSSize::new(logical.width.max(1.0), logical.height.max(1.0))
            })
            .unwrap_or_else(|| NSSize::new(1.0, 1.0));
        self.ivars().resize_increments.set(inc);
    }

    pub(crate) fn set_resizable(&self, resizable: bool) {
        self.ivars().resizable.set(resizable);
        if self.ivars().fullscreen.borrow().is_none() {
            let mut mask = self.window().style_mask();
            set_style_flag(&mut mask, NSWindowStyleMask::Resizable, resizable);
            self.set_style_mask(mask);
        }
    }

    pub(crate) fn is_resizable(&self) -> bool {
        // SAFETY: `self.window()` is a live `RuneWindow`; `isResizable` returns `BOOL`.
        let ok: BOOL = unsafe { msg_send![self.window(), isResizable] };
        from_objc_bool(ok)
    }

    pub(crate) fn set_enabled_buttons(&self, buttons: WindowButtons) {
        let mut mask = self.window().style_mask();
        set_style_flag(&mut mask, NSWindowStyleMask::Closable, buttons.contains(WindowButtons::CLOSE));
        set_style_flag(&mut mask, NSWindowStyleMask::Miniaturizable, buttons.contains(WindowButtons::MINIMIZE));
        self.set_style_mask(mask);
        if let Some(btn) = self.window().standard_window_button(NSWindowButton::ZoomButton) {
            btn.set_enabled(buttons.contains(WindowButtons::MAXIMIZE));
        }
    }

    pub(crate) fn enabled_buttons(&self) -> WindowButtons {
        let mut buttons = WindowButtons::empty();
        // SAFETY: `self.window()` is a live `RuneWindow`; `isMiniaturizable` returns `BOOL`.
        let mini: BOOL = unsafe { msg_send![self.window(), isMiniaturizable] };
        if from_objc_bool(mini) { buttons |= WindowButtons::MINIMIZE; }
        if self.window().standard_window_button(NSWindowButton::ZoomButton).is_none_or(|b| {
            // SAFETY: `b` is a live `NSButton`; `isEnabled` returns `BOOL`.
            let ok: BOOL = unsafe { msg_send![&*b, isEnabled] };
            from_objc_bool(ok)
        }) {
            buttons |= WindowButtons::MAXIMIZE;
        }
        // SAFETY: `self.window()` is a live `RuneWindow`; `hasCloseBox` returns `BOOL`.
        let close: BOOL = unsafe { msg_send![self.window(), hasCloseBox] };
        if from_objc_bool(close) { buttons |= WindowButtons::CLOSE; }
        buttons
    }

    pub(crate) fn is_minimized(&self) -> Option<bool> { Some(self.window().is_miniaturized()) }
    pub(crate) fn is_maximized(&self) -> bool { self.is_zoomed() }

    pub(crate) fn set_decorations(&self, decorations: bool) {
        if decorations == self.ivars().decorations.get() { return; }
        self.ivars().decorations.set(decorations);
        if self.ivars().fullscreen.borrow().is_some() { return; }
        let mut mask = if decorations {
            NSWindowStyleMask::Closable
                | NSWindowStyleMask::Miniaturizable
                | NSWindowStyleMask::Resizable
                | NSWindowStyleMask::Titled
        } else {
            NSWindowStyleMask::Borderless | NSWindowStyleMask::Resizable
        };
        if !self.ivars().resizable.get() { mask &= !NSWindowStyleMask::Resizable; }
        self.set_style_mask(mask);
    }

    pub(crate) fn is_decorated(&self) -> bool { self.ivars().decorations.get() }

    pub(crate) fn set_window_level(&self, level: WindowLevel) {
        self.ivars().window_level.set(level);
        if !matches!(*self.ivars().fullscreen.borrow(), Some(Fullscreen::Exclusive(_))) {
            self.geometry_window().set_level(window_level_to_ns(level));
        }
    }

    pub(crate) fn set_ime_cursor_area(&self, spot: Position, size: Size) {
        let scale = self.scale_factor();
        let pos = spot.to_logical::<f64>(scale);
        let sz = size.to_logical::<f64>(scale);
        self.view().ime_set_cursor_area(NSPoint::new(pos.x, pos.y), NSSize::new(sz.width, sz.height));
    }

    pub(crate) fn set_ime_allowed(&self, allowed: bool) { self.view().ime_set_allowed(allowed); }

    pub(crate) fn focus_window(&self) {
        let _mtm = self.mtm();
        if !self.window().is_miniaturized() && self.window().is_visible() {
            self.ivars().initial_active.set(true);
            // SAFETY: `_mtm` proves main-thread execution.
            let app = unsafe { NSApplication::shared_application() };
            app.activate_ignoring_other_apps(true);
            self.window().make_key_and_order_front(None);
        }
    }

    pub(crate) fn has_focus(&self) -> bool { self.geometry_window().is_key_window() }

    pub(crate) fn request_user_attention(&self, request_type: Option<UserAttentionType>) {
        let _mtm = self.mtm();
        if let Some(ty) = request_type {
            let ns_ty = match ty {
                UserAttentionType::Critical => NSRequestUserAttentionType::CriticalRequest,
                UserAttentionType::Informational => NSRequestUserAttentionType::InformationalRequest,
            };
            // SAFETY: `_mtm` proves main-thread execution.
            let app = unsafe { NSApplication::shared_application() };
            let _ = app.request_user_attention(ns_ty);
        }
    }

    pub(crate) fn theme(&self) -> Option<Theme> {
        let _mtm = self.mtm();
        self.window_appearance().map(|a| appearance_to_theme(&a)).or_else(|| {
            // SAFETY: `_mtm` proves main-thread execution.
            let app = unsafe { NSApplication::shared_application() };
            if app.responds_to_selector(sel!(effectiveAppearance)) {
                Some(appearance_to_theme(&app.effective_appearance()))
            } else {
                Some(Theme::Light)
            }
        })
    }

    pub(crate) fn set_theme(&self, theme: Option<Theme>) {
        self.window().set_appearance(theme_to_appearance(theme).as_deref());
    }

    pub(crate) fn set_content_protected(&self, protected: bool) {
        self.window().set_sharing_type(if protected {
            NSWindowSharingType::None
        } else {
            NSWindowSharingType::ReadOnly
        });
    }
}
