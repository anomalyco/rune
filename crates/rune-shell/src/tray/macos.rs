//! `NSStatusBar` / `NSStatusItem` on macOS. By default primary clicks send
//! `TrayEvent::Activate` and secondary clicks / Control-clicks send `TrayEvent::MenuOpened`
//! before opening the `NSMenu` (with optional nested submenus and key equivalents), whose picks
//! send `TrayEvent::Menu`. With
//! `TraySpec::menu_on_primary_click` a long-lived `NSMenu` is attached to `NSStatusItem` while
//! the menu has items so AppKit opens it on mouse-down (`menuNeedsUpdate:` emits
//! `TrayEvent::MenuOpened` before refilling, and `menuWillOpen:` / `menuDidClose:` bracket live
//! tracking). Calling `set_menu` while either an attached or pop-up menu is open patches matching
//! items' title, check state, enabled flag, and key equivalent in place without closing the menu.
//! With `TraySpec::accept_file_drops` the status item's button registers for
//! `NSPasteboardTypeFileURL` drops and emits one `TrayEvent::FilesDropped` per accepted local
//! file drop without activating the app.
//! `Tray::new` must run on the main thread; `set_menu`, `set_tooltip`, `set_accessibility_label`,
//! `set_icon`, `set_icon_name`, `set_title`, `set_highlighted`, `rect` and `Drop` may be
//! called from any thread (AppKit calls dispatch to the main queue when off the main thread).

#![allow(unsafe_code)]

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::marker::{PhantomData, PhantomPinned};
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use std::sync::atomic::Ordering;
use std::{
    cell::{Cell, RefCell},
    mem, ptr,
    rc::Rc,
    sync::{Arc, Mutex, OnceLock, atomic::AtomicU64},
};

use rune_objc::app_kit::{
    NSApplication, NSEvent, NSEventModifierFlags, NSEventType, NSImage, NSMenu,
};
use rune_objc::foundation::NSThread;
use rune_objc::runtime::objc_getProtocol;
use rune_objc::{
    AnyObject, Class, Imp, ObjcObject, RefType, Retained, Sel, class, ivar_ptr_mut, msg_send,
    msg_send_super, register_once, sel,
};

#[path = "macos_menu.rs"]
#[doc(hidden)] pub mod menu;
#[path = "macos/native_handle.rs"]
#[doc(hidden)] pub mod native_handle;
#[path = "macos/registry.rs"]
#[doc(hidden)] pub mod registry;
#[path = "macos/status_item.rs"]
#[doc(hidden)] pub mod status_item;
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use menu::make_image;
use menu::{MenuTarget, build_menu, clear_menu_targets, populate_menu};
#[doc(hidden)] pub use native_handle::Native;
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use registry::{remove_all_on_main, remove_item};
#[doc(hidden)] pub use registry::remove_all;
use registry::{ITEMS, LiveItem, apply_menu, live_entry, reapply_highlight, refresh_rect};
#[doc(hidden)] pub use status_item::StatusItemHost;

use super::macos_state::MacMenuPhase;
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use super::TrayError;
use super::{Handler, MacClickAction, TrayEvent, TrayIcon, TrayItem, TraySpec, classify_mac_click};

#[doc(hidden)] pub const DEFAULT_BAR_THICKNESS: f64 = 22.0;

#[doc(hidden)] pub struct Model {
    #[doc(hidden)] pub id: String,
    #[doc(hidden)] pub accessibility_label: String,
    #[doc(hidden)] pub title: String,
    #[doc(hidden)] pub tooltip: String,
    #[doc(hidden)] pub icon: TrayIcon,
    #[doc(hidden)] pub thickness: f64,
    #[doc(hidden)] pub menu: Vec<TrayItem>,
    #[doc(hidden)] pub menu_gen: u64,
    #[doc(hidden)] pub menu_open: bool,
    #[doc(hidden)] pub menu_sync_queued: bool,
    #[doc(hidden)] pub menu_on_primary_click: bool,
    #[doc(hidden)] pub accept_file_drops: bool,
    #[doc(hidden)] pub rect: Option<[i32; 4]>,
    #[doc(hidden)] pub highlighted: bool,
}

impl Model {
    #[doc(hidden)] pub fn from_spec(spec: TraySpec, thickness: f64, accessibility_label: String) -> Self {
        Self {
            id: spec.id,
            accessibility_label,
            title: String::new(),
            tooltip: spec.tooltip,
            icon: spec.icon,
            thickness,
            menu: spec.menu,
            menu_gen: 0,
            menu_open: false,
            menu_sync_queued: false,
            menu_on_primary_click: spec.menu_on_primary_click,
            accept_file_drops: spec.accept_file_drops,
            rect: None,
            highlighted: false,
        }
    }
}

#[doc(hidden)] pub static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[doc(hidden)] pub struct ButtonIvars {
    #[doc(hidden)] pub id: u64,
    #[doc(hidden)] pub model: Arc<Mutex<Model>>,
    #[doc(hidden)] pub on_event: Handler,
    #[doc(hidden)] pub menu_phase: Cell<MacMenuPhase>,
    #[doc(hidden)] pub applied_gen: Cell<Option<u64>>,
    #[doc(hidden)] pub last_menu: RefCell<Option<(Retained<NSMenu>, Retained<MenuTarget>)>>,
    #[doc(hidden)] pub attached_menu: RefCell<Option<(Retained<NSMenu>, Option<Retained<MenuTarget>>)>>,
}

#[repr(C)]
#[doc(hidden)] pub struct ButtonTarget {
    #[doc(hidden)] pub _priv: [u8; 0],
    #[doc(hidden)] pub _opaque: UnsafeCell<PhantomData<(*const UnsafeCell<()>, PhantomPinned)>>,
}

// SAFETY: `ButtonTarget` is a `#[repr(C)]` align-1 zero-sized opaque Objective-C wrapper.
unsafe impl RefType for ButtonTarget {}
// SAFETY: `ButtonTarget` represents a live instance of `RuneTrayButtonTarget`.
unsafe impl ObjcObject for ButtonTarget {}

impl ButtonTarget {
    #[doc(hidden)] pub fn class() -> &'static Class {
        static CLS: OnceLock<&'static Class> = OnceLock::new();
        register_once(&CLS, class!(NSObject), c"RuneTrayButtonTarget", |builder| {
            // SAFETY: `_state` holds a `Box<ButtonIvars>` raw pointer (`^v`), zero-initialized by
            // `alloc` and reclaimed once in `dealloc`.
            assert!(unsafe { builder.add_ivar::<*mut c_void>(c"_state", c"^v") });
            // SAFETY: `objc_getProtocol` takes a NUL-terminated protocol name and returns null or
            // a process-global immutable `Protocol` descriptor.
            let proto = unsafe { objc_getProtocol(c"NSMenuDelegate".as_ptr()) };
            // SAFETY: `proto` is null or a valid process-global `Protocol`.
            if let Some(proto) = unsafe { proto.as_ref() } {
                let _ = builder.add_protocol(proto);
            }
            // SAFETY: function pointer signatures match their Objective-C selector encodings.
            unsafe {
                let needs_update = mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject),
                    Imp,
                >(button_menu_needs_update);
                let will_open = mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject),
                    Imp,
                >(button_menu_will_open);
                let did_close = mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject),
                    Imp,
                >(button_menu_did_close);
                let click = mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject),
                    Imp,
                >(button_click);
                let dealloc = mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel), Imp>(
                    button_dealloc,
                );
                assert!(builder.add_method(sel!(menuNeedsUpdate:), needs_update, c"v@:@"));
                assert!(builder.add_method(sel!(menuWillOpen:), will_open, c"v@:@"));
                assert!(builder.add_method(sel!(menuDidClose:), did_close, c"v@:@"));
                assert!(builder.add_method(sel!(runeTrayClick:), click, c"v@:@"));
                assert!(builder.add_method(sel!(dealloc), dealloc, c"v@:"));
            }
        })
    }

    #[doc(hidden)] pub fn new(ivars: ButtonIvars) -> Retained<Self> {
        let cls = Self::class();
        // SAFETY: `cls` is a registered `NSObject` subclass; `alloc`/`init` returns `+1` or null.
        let raw: *mut AnyObject = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, init]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        let target: Retained<Self> = unsafe { Retained::from_retained(raw.cast::<Self>()) }
            .expect("RuneTrayButtonTarget alloc/init returned NULL");
        let boxed = Box::into_raw(Box::new(ivars)).cast::<c_void>();
        // SAFETY: `_state` is a registered `*mut c_void` ivar, initially null; `dealloc` frees it once.
        unsafe {
            let slot = ivar_ptr_mut::<*mut c_void>(target.as_ptr().cast::<AnyObject>(), c"_state")
                .expect("missing _state ivar");
            ptr::write(slot, boxed);
        }
        target
    }

    #[doc(hidden)] pub fn retain(&self) -> Retained<Self> {
        // SAFETY: `self` is a valid live `RuneTrayButtonTarget` instance.
        unsafe { Retained::retain_raw(ptr::from_ref(self).cast_mut()) }
            .expect("objc_retain returned NULL for live ButtonTarget")
    }

    #[doc(hidden)] pub fn ivars(&self) -> &ButtonIvars {
        // SAFETY: `_state` is written once in `new` before `self` is exposed and remains immutable
        // until `dealloc` runs after the final release.
        unsafe {
            let slot = ivar_ptr_mut::<*mut c_void>(ptr::from_ref(self).cast_mut().cast(), c"_state")
                .expect("missing _state ivar");
            let raw = ptr::read(slot);
            assert!(!raw.is_null(), "RuneTrayButtonTarget _state was null");
            &*raw.cast::<ButtonIvars>()
        }
    }

    #[doc(hidden)] pub fn as_any_object(&self) -> &AnyObject {
        // SAFETY: `Self` and `AnyObject` are both align-1 zero-sized opaque Objective-C wrappers.
        unsafe { &*ptr::from_ref(self).cast::<AnyObject>() }
    }
}

#[doc(hidden)] pub unsafe extern "C-unwind" fn button_menu_needs_update(
    this: *mut AnyObject,
    _cmd: Sel,
    menu: *mut AnyObject,
) {
    if this.is_null() || menu.is_null() || !NSThread::is_main_thread() {
        return;
    }
    // SAFETY: AppKit invokes `menuNeedsUpdate:` on a live `RuneTrayButtonTarget` and `NSMenu` on main.
    let (target, menu) = unsafe { (&*this.cast::<ButtonTarget>(), &*menu.cast::<NSMenu>()) };
    target.refill_attached_menu(menu);
}

#[doc(hidden)] pub unsafe extern "C-unwind" fn button_menu_will_open(
    this: *mut AnyObject,
    _cmd: Sel,
    menu: *mut AnyObject,
) {
    if this.is_null() || menu.is_null() || !NSThread::is_main_thread() {
        return;
    }
    // SAFETY: AppKit invokes `menuWillOpen:` on a live `RuneTrayButtonTarget` and `NSMenu` on main.
    let (target, menu) = unsafe { (&*this.cast::<ButtonTarget>(), &*menu.cast::<NSMenu>()) };
    target.handle_menu_will_open(menu);
}

#[doc(hidden)] pub unsafe extern "C-unwind" fn button_menu_did_close(
    this: *mut AnyObject,
    _cmd: Sel,
    menu: *mut AnyObject,
) {
    if this.is_null() || !NSThread::is_main_thread() {
        return;
    }
    // SAFETY: AppKit invokes `menuDidClose:` on a live `RuneTrayButtonTarget` on main.
    let target = unsafe { &*this.cast::<ButtonTarget>() };
    // SAFETY: `menu` is null or a live `NSMenu` passed by AppKit.
    let menu = unsafe { menu.cast::<NSMenu>().as_ref() };
    target.handle_menu_did_close(menu);
}

#[doc(hidden)] pub unsafe extern "C-unwind" fn button_click(
    this: *mut AnyObject,
    _cmd: Sel,
    _sender: *mut AnyObject,
) {
    if this.is_null() || !NSThread::is_main_thread() {
        return;
    }
    // SAFETY: AppKit invokes `runeTrayClick:` on a live `RuneTrayButtonTarget` on main.
    let target = unsafe { &*this.cast::<ButtonTarget>() };
    // SAFETY: `NSThread::is_main_thread()` confirmed main-thread execution above.
    let event = unsafe { NSApplication::shared_application() }.current_event();
    target.handle_click(event_action(event.as_deref()));
}

#[doc(hidden)] pub unsafe extern "C-unwind" fn button_dealloc(this: *mut AnyObject, _cmd: Sel) {
    // SAFETY: `dealloc` runs once on a `RuneTrayButtonTarget` whose retain count reached zero;
    // null the ivar before dropping `ButtonIvars`, then forward to `-[NSObject dealloc]`.
    unsafe {
        if let Some(slot) = ivar_ptr_mut::<*mut c_void>(this, c"_state") {
            let raw = ptr::replace(slot, ptr::null_mut());
            if !raw.is_null() {
                drop(Box::from_raw(raw.cast::<ButtonIvars>()));
            }
        }
        let (): () = msg_send_super![this, class!(NSObject), dealloc];
    }
}

struct PopupMenuGuard<'a> {
    phase: &'a Cell<MacMenuPhase>,
    model: &'a Mutex<Model>,
}
impl Drop for PopupMenuGuard<'_> {
    fn drop(&mut self) {
        let mut phase = self.phase.get();
        phase.end_popup();
        self.phase.set(phase);
        self.model.lock().unwrap_or_else(|e| e.into_inner()).menu_open = phase.is_tracking();
    }
}

struct RefillAttachedGuard<'a> {
    target: &'a ButtonTarget,
}
impl Drop for RefillAttachedGuard<'_> {
    fn drop(&mut self) {
        let ivars = self.target.ivars();
        let still_attached = ivars.attached_menu.borrow().is_some();
        let mut phase = ivars.menu_phase.get();
        phase.end_refill_attached(still_attached);
        ivars.menu_phase.set(phase);
        ivars.model.lock().unwrap_or_else(|e| e.into_inner()).menu_open = phase.is_tracking();
    }
}

impl ButtonTarget {
    #[doc(hidden)] pub fn handle_click(&self, action: MacClickAction) {
        // The button's target doesn't retain this; `ITEMS` does, and a callback that drops the
        // tray removes it there, so keep it alive until the click returns.
        let _keep = self.retain();
        let ivars = self.ivars();
        if ivars.menu_phase.get().blocks_click() {
            return;
        }
        let (id, model, on_event) = (ivars.id, ivars.model.clone(), ivars.on_event.clone());
        match action {
            MacClickAction::Activate => {
                let _ = refresh_rect(id);
                dispatch_event(&on_event, TrayEvent::Activate { token: None });
            }
            MacClickAction::ShowMenu => {
                let _ = refresh_rect(id);
                let mut phase = ivars.menu_phase.get();
                if !phase.begin_prepare_popup() {
                    return;
                }
                ivars.menu_phase.set(phase);
                let mut did_pop_up = false;
                {
                    let _guard = PopupMenuGuard { phase: &ivars.menu_phase, model: &model };
                    dispatch_event(&on_event, TrayEvent::MenuOpened);
                    let (items, menu_gen) = {
                        let mut m = model.lock().unwrap_or_else(|e| e.into_inner());
                        let items = m.menu.clone();
                        // Publish `menu_open` before unlocking so any concurrent background
                        // `set_menu` after this snapshot posts a main-queue sync.
                        if !items.is_empty() {
                            m.menu_open = true;
                        }
                        (items, m.menu_gen)
                    };
                    if !items.is_empty()
                        && let Some((host, _)) = live_entry(id)
                    {
                        let (menu, menu_target) = build_menu(&items, on_event.clone());
                        let previous =
                            ivars.last_menu.borrow_mut().replace((menu.clone(), menu_target));
                        if let Some((old_menu, _)) = previous {
                            clear_menu_targets(&old_menu);
                        }
                        ivars.applied_gen.set(Some(menu_gen));
                        let mut phase = ivars.menu_phase.get();
                        phase.begin_tracking_popup();
                        ivars.menu_phase.set(phase);
                        // Catch any `set_menu` that raced between reading `items` and tracking.
                        apply_menu(id);
                        did_pop_up = true;
                        host.pop_up_menu(&menu);
                    }
                }
                if did_pop_up {
                    // Phase is now `Idle`: apply any attach/detach deferred while tracking, then
                    // restore any attached menu `pop_up_menu` cleared from `NSStatusItem`.
                    apply_menu(id);
                    let attached = ivars.attached_menu.borrow().as_ref().map(|(m, _)| m.clone());
                    if let Some(attached) = attached
                        && let Some((host, _)) = live_entry(id)
                    {
                        host.set_menu(Some(&attached));
                    }
                }
            }
        }
        // Button click and menu tracking clear the button's highlight when tracking ends, so
        // restore an app-held highlight on the next main-queue turn for every click action.
        let highlighted = model.lock().unwrap_or_else(|e| e.into_inner()).highlighted;
        if highlighted && let Some((host, _)) = live_entry(id) {
            host.on_main(Box::new(move || reapply_highlight(id)));
        }
    }

    #[doc(hidden)] pub fn refill_attached_menu(&self, menu: &NSMenu) {
        let _keep = self.retain();
        let ivars = self.ivars();
        let is_attached = || {
            ivars
                .attached_menu
                .borrow()
                .as_ref()
                .is_some_and(|(attached, _)| ptr::eq(attached.as_ptr(), menu.as_ptr()))
        };
        if !is_attached() {
            return;
        }
        let mut phase = ivars.menu_phase.get();
        if !phase.begin_refill_attached() {
            return;
        }
        ivars.menu_phase.set(phase);
        let _guard = RefillAttachedGuard { target: self };
        let _ = refresh_rect(ivars.id);
        let on_event = ivars.on_event.clone();
        dispatch_event(&on_event, TrayEvent::MenuOpened);
        clear_menu_targets(menu);
        menu.remove_all_items();
        let old_target = {
            let mut slot = ivars.attached_menu.borrow_mut();
            slot.as_mut().and_then(|(_, target_slot)| target_slot.take())
        };
        drop(old_target);
        ivars.applied_gen.set(None);
        if !is_attached() {
            return;
        }
        let (items, menu_gen) = {
            let m = ivars.model.lock().unwrap_or_else(|e| e.into_inner());
            (m.menu.clone(), m.menu_gen)
        };
        if items.is_empty() {
            return;
        }
        let mut menu_target = Some(populate_menu(menu, &items, on_event));
        {
            let mut slot = ivars.attached_menu.borrow_mut();
            if let Some((_, target_slot)) = slot.as_mut() {
                std::mem::swap(target_slot, &mut menu_target);
            }
        }
        ivars.applied_gen.set(Some(menu_gen));
        drop(menu_target);
    }

    #[doc(hidden)] pub fn handle_menu_will_open(&self, menu: &NSMenu) {
        let _keep = self.retain();
        let ivars = self.ivars();
        let is_attached = ivars
            .attached_menu
            .borrow()
            .as_ref()
            .is_some_and(|(attached, _)| ptr::eq(attached.as_ptr(), menu.as_ptr()));
        if !is_attached {
            return;
        }
        let mut phase = ivars.menu_phase.get();
        phase.attached_will_open();
        ivars.menu_phase.set(phase);
        let needs_sync = {
            let mut m = ivars.model.lock().unwrap_or_else(|e| e.into_inner());
            m.menu_open = phase.is_tracking();
            ivars.applied_gen.get() != Some(m.menu_gen)
        };
        if needs_sync {
            apply_menu(ivars.id);
        }
    }

    #[doc(hidden)] pub fn handle_menu_did_close(&self, menu: Option<&NSMenu>) {
        let _keep = self.retain();
        let ivars = self.ivars();
        let matches_attached = menu.is_none_or(|m| {
            ivars
                .attached_menu
                .borrow()
                .as_ref()
                .is_some_and(|(attached, _)| ptr::eq(attached.as_ptr(), m.as_ptr()))
        });
        if matches_attached {
            let mut phase = ivars.menu_phase.get();
            let was_tracking = phase.attached_did_close();
            ivars.menu_phase.set(phase);
            if was_tracking {
                ivars.model.lock().unwrap_or_else(|e| e.into_inner()).menu_open =
                    phase.is_tracking();
                // Flush any detach deferred while the menu was tracking.
                apply_menu(ivars.id);
            }
        }
        let highlighted = ivars.model.lock().unwrap_or_else(|e| e.into_inner()).highlighted;
        let id = ivars.id;
        if highlighted && let Some((host, _)) = live_entry(id) {
            host.on_main(Box::new(move || reapply_highlight(id)));
        }
    }
}

#[doc(hidden)] pub fn dispatch_event(on_event: &Handler, event: TrayEvent) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| on_event(event))).is_err() {
        eprintln!("rune: tray callback panicked");
    }
}

#[doc(hidden)] pub fn event_action(event: Option<&NSEvent>) -> MacClickAction {
    let Some(event) = event else { return MacClickAction::Activate };
    let is_right = matches!(event.event_type(), NSEventType::RightMouseUp | NSEventType::RightMouseDown);
    let control = event.modifier_flags().contains(NSEventModifierFlags::Control);
    classify_mac_click(is_right, control)
}

#[doc(hidden)] pub fn valid_thickness(thickness: f64) -> f64 {
    if thickness.is_finite() && thickness > 0.0 { thickness } else { DEFAULT_BAR_THICKNESS }
}

#[doc(hidden)] pub fn accessibility_label(spec: &TraySpec) -> &str {
    if !spec.title.is_empty() { &spec.title } else { &spec.tooltip }
}

#[doc(hidden)] pub fn non_empty(text: &str) -> Option<&str> {
    (!text.is_empty()).then_some(text)
}

#[doc(hidden)] pub fn alloc_button_target(
    id: u64,
    model: Arc<Mutex<Model>>,
    on_event: Handler,
) -> Retained<ButtonTarget> {
    ButtonTarget::new(ButtonIvars {
        id,
        model,
        on_event,
        menu_phase: Cell::new(MacMenuPhase::Idle),
        applied_gen: Cell::new(None),
        last_menu: RefCell::new(None),
        attached_menu: RefCell::new(None),
    })
}

#[doc(hidden)] pub fn install_native(
    id: u64,
    model: Arc<Mutex<Model>>,
    target: Retained<ButtonTarget>,
    host: Rc<dyn StatusItemHost>,
    image: &NSImage,
) -> Native {
    host.set_image(image);
    let (spec_id, initial_label, initial_tip, accept_file_drops) = {
        let m = model.lock().unwrap_or_else(|e| e.into_inner());
        (m.id.clone(), m.accessibility_label.clone(), m.tooltip.clone(), m.accept_file_drops)
    };
    host.set_accessibility(non_empty(&spec_id), non_empty(&initial_label));
    host.set_tooltip(non_empty(&initial_tip));
    if accept_file_drops {
        host.set_accept_file_drops(Some(target.ivars().on_event.clone()));
    }
    model.lock().unwrap_or_else(|e| e.into_inner()).rect = host.screen_rect();
    ITEMS.with(|map| {
        map.borrow_mut().insert(id, LiveItem { host, target, model: model.clone() });
    });
    apply_menu(id);
    Native { id, model }
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn install_with_host_for_test(
    spec: TraySpec,
    on_event: Handler,
    host: Rc<dyn StatusItemHost>,
) -> Result<(Native, Box<dyn Fn(MacClickAction)>), TrayError> {
    let label = accessibility_label(&spec).to_owned();
    let image = make_image(&spec.icon, DEFAULT_BAR_THICKNESS, &label)?;
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let model = Arc::new(Mutex::new(Model::from_spec(spec, DEFAULT_BAR_THICKNESS, label)));
    let target = alloc_button_target(id, model.clone(), on_event);
    let click_target = target.clone();
    let native = install_native(id, model, target, host, &image);
    Ok((native, Box::new(move |action| click_target.handle_click(action))))
}
