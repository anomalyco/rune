//! `NSStatusBar` / `NSStatusItem` on macOS. By default primary clicks send
//! `TrayEvent::Activate` and secondary clicks / Control-clicks send `TrayEvent::MenuOpened`
//! before opening the `NSMenu` (with optional nested submenus and key equivalents), whose picks
//! send `TrayEvent::Menu`. With
//! `TraySpec::menu_on_primary_click` a long-lived `NSMenu` is attached to `NSStatusItem` while
//! the menu has items so AppKit opens it on mouse-down (`menuNeedsUpdate:` emits
//! `TrayEvent::MenuOpened` before refilling). With `TraySpec::accept_file_drops` the status
//! item's button registers for `NSPasteboardTypeFileURL` drops and emits one
//! `TrayEvent::FilesDropped` per accepted local file drop without activating the app.
//! `Tray::new` must run on the main thread; `set_menu`, `set_tooltip`, `set_accessibility_label`,
//! `set_icon`, `set_icon_name`, `set_title`, `set_highlighted`, `rect` and `Drop` may be
//! called from any thread (AppKit calls dispatch to the main queue when off the main thread).

#![allow(unsafe_code)]

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{Arc, Mutex, atomic::AtomicU64},
};
#[cfg(test)]
use std::sync::atomic::Ordering;

use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, NSObjectProtocol},
};
use objc2_app_kit::{
    NSApplication, NSEvent, NSEventModifierFlags, NSEventType, NSImage, NSMenu, NSMenuDelegate,
};
use objc2_foundation::NSObject;

#[path = "macos_menu.rs"]
mod menu;
#[path = "macos/native_handle.rs"]
mod native_handle;
#[path = "macos/registry.rs"]
mod registry;
#[path = "macos/status_item.rs"]
mod status_item;
#[cfg(test)]
use menu::make_image;
use menu::{MenuTarget, build_menu, clear_menu_targets, populate_menu};
pub(super) use native_handle::Native;
pub(super) use registry::remove_all;
#[cfg(test)]
use registry::{remove_all_on_main, remove_item};
use registry::{ITEMS, LiveItem, apply_menu, live_entry, reapply_highlight, refresh_rect};
pub(super) use status_item::StatusItemHost;

#[cfg(test)]
use super::TrayError;
use super::{Handler, MacClickAction, TrayEvent, TrayIcon, TrayItem, TraySpec, classify_mac_click};

const DEFAULT_BAR_THICKNESS: f64 = 22.0;

struct Model {
    id: String,
    accessibility_label: String,
    title: String,
    tooltip: String,
    icon: TrayIcon,
    thickness: f64,
    menu: Vec<TrayItem>,
    menu_on_primary_click: bool,
    accept_file_drops: bool,
    rect: Option<[i32; 4]>,
    highlighted: bool,
}

impl Model {
    fn from_spec(spec: TraySpec, thickness: f64, accessibility_label: String) -> Self {
        Self {
            id: spec.id,
            accessibility_label,
            title: String::new(),
            tooltip: spec.tooltip,
            icon: spec.icon,
            thickness,
            menu: spec.menu,
            menu_on_primary_click: spec.menu_on_primary_click,
            accept_file_drops: spec.accept_file_drops,
            rect: None,
            highlighted: false,
        }
    }
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

struct ButtonIvars {
    id: u64,
    model: Arc<Mutex<Model>>,
    on_event: Handler,
    showing_menu: Cell<bool>,
    last_menu: RefCell<Option<(Retained<NSMenu>, Retained<MenuTarget>)>>,
    attached_menu: RefCell<Option<(Retained<NSMenu>, Option<Retained<MenuTarget>>)>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RuneTrayButtonTarget"]
    #[ivars = ButtonIvars]
    struct ButtonTarget;

    // SAFETY: `ButtonTarget` inherits from `NSObject`, which implements `NSObjectProtocol`.
    unsafe impl NSObjectProtocol for ButtonTarget {}

    // SAFETY: `ButtonTarget` is `MainThreadOnly` and each method matches AppKit's
    // `NSMenuDelegate` selector ABI.
    unsafe impl NSMenuDelegate for ButtonTarget {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            let Some(mtm) = MainThreadMarker::new() else { return };
            self.refill_attached_menu(mtm, menu);
        }

        #[unsafe(method(menuDidClose:))]
        fn menu_did_close(&self, _menu: &NSMenu) {
            self.handle_menu_did_close();
        }
    }

    impl ButtonTarget {
        #[unsafe(method(runeTrayClick:))]
        fn click(&self, _sender: Option<&AnyObject>) {
            let Some(mtm) = MainThreadMarker::new() else { return };
            let event = NSApplication::sharedApplication(mtm).currentEvent();
            self.handle_click(mtm, event_action(event.as_deref()));
        }
    }
);

struct ShowingMenuGuard<'a>(&'a Cell<bool>);
impl Drop for ShowingMenuGuard<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

impl ButtonTarget {
    fn handle_click(&self, mtm: MainThreadMarker, action: MacClickAction) {
        // The button's target doesn't retain this; `ITEMS` does, and a callback that drops the
        // tray removes it there, so keep it alive until the click returns.
        let _keep = self.retain();
        let ivars = self.ivars();
        if ivars.showing_menu.get() {
            return;
        }
        let (id, model, on_event) = (ivars.id, ivars.model.clone(), ivars.on_event.clone());
        match action {
            MacClickAction::Activate => {
                let _ = refresh_rect(id, mtm);
                dispatch_event(&on_event, TrayEvent::Activate { token: None });
            }
            MacClickAction::ShowMenu => {
                let _ = refresh_rect(id, mtm);
                ivars.showing_menu.set(true);
                let _guard = ShowingMenuGuard(&ivars.showing_menu);
                dispatch_event(&on_event, TrayEvent::MenuOpened);
                let items = model.lock().unwrap_or_else(|e| e.into_inner()).menu.clone();
                if !items.is_empty()
                    && let Some((host, _)) = live_entry(id)
                {
                    let (menu, menu_target) = build_menu(mtm, &items, on_event.clone());
                    let previous = ivars.last_menu.borrow_mut().replace((menu.clone(), menu_target));
                    if let Some((old_menu, _)) = previous {
                        clear_menu_targets(&old_menu);
                    }
                    host.pop_up_menu(&menu);
                    // `pop_up_menu` clears `NSStatusItem.menu` after tracking; restore any
                    // attached menu that `set_menu` installed during `MenuOpened` or a pick.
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

    fn refill_attached_menu(&self, mtm: MainThreadMarker, menu: &NSMenu) {
        let _keep = self.retain();
        let ivars = self.ivars();
        if ivars.showing_menu.get() {
            return;
        }
        let is_attached = || {
            ivars
                .attached_menu
                .borrow()
                .as_ref()
                .is_some_and(|(attached, _)| std::ptr::eq(&**attached, menu))
        };
        if !is_attached() {
            return;
        }
        let _ = refresh_rect(ivars.id, mtm);
        ivars.showing_menu.set(true);
        let _guard = ShowingMenuGuard(&ivars.showing_menu);
        let on_event = ivars.on_event.clone();
        dispatch_event(&on_event, TrayEvent::MenuOpened);
        clear_menu_targets(menu);
        menu.removeAllItems();
        if !is_attached() {
            return;
        }
        let items = ivars.model.lock().unwrap_or_else(|e| e.into_inner()).menu.clone();
        if items.is_empty() {
            return;
        }
        let mut menu_target = Some(populate_menu(mtm, menu, &items, on_event));
        {
            let mut slot = ivars.attached_menu.borrow_mut();
            if let Some((_, target_slot)) = slot.as_mut() {
                std::mem::swap(target_slot, &mut menu_target);
            }
        }
        drop(menu_target);
    }

    fn handle_menu_did_close(&self) {
        let _keep = self.retain();
        let ivars = self.ivars();
        let highlighted = ivars.model.lock().unwrap_or_else(|e| e.into_inner()).highlighted;
        let id = ivars.id;
        if highlighted && let Some((host, _)) = live_entry(id) {
            host.on_main(Box::new(move || reapply_highlight(id)));
        }
    }
}

fn dispatch_event(on_event: &Handler, event: TrayEvent) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| on_event(event))).is_err() {
        eprintln!("rune: tray callback panicked");
    }
}

fn event_action(event: Option<&NSEvent>) -> MacClickAction {
    let Some(event) = event else { return MacClickAction::Activate };
    let is_right = matches!(event.r#type(), NSEventType::RightMouseUp | NSEventType::RightMouseDown);
    let control = event.modifierFlags().contains(NSEventModifierFlags::Control);
    classify_mac_click(is_right, control)
}

fn valid_thickness(thickness: f64) -> f64 {
    if thickness.is_finite() && thickness > 0.0 { thickness } else { DEFAULT_BAR_THICKNESS }
}

fn accessibility_label(spec: &TraySpec) -> &str {
    if !spec.title.is_empty() { &spec.title } else { &spec.tooltip }
}

fn non_empty(text: &str) -> Option<&str> {
    (!text.is_empty()).then_some(text)
}

fn alloc_button_target(
    mtm: MainThreadMarker,
    id: u64,
    model: Arc<Mutex<Model>>,
    on_event: Handler,
) -> Retained<ButtonTarget> {
    let ivars = ButtonIvars {
        id,
        model,
        on_event,
        showing_menu: Cell::new(false),
        last_menu: RefCell::new(None),
        attached_menu: RefCell::new(None),
    };
    // SAFETY: main-thread NSObject initialization immediately following set_ivars.
    unsafe { msg_send![super(mtm.alloc().set_ivars(ivars)), init] }
}

fn install_native(
    mtm: MainThreadMarker,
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
        host.set_accept_file_drops(mtm, Some(target.ivars().on_event.clone()));
    }
    model.lock().unwrap_or_else(|e| e.into_inner()).rect = host.screen_rect(mtm);
    ITEMS.with(|map| {
        map.borrow_mut().insert(id, LiveItem { host, target, model: model.clone() });
    });
    apply_menu(id, mtm);
    Native { id, model }
}

#[cfg(test)]
pub(super) fn install_with_host_for_test(
    mtm: MainThreadMarker,
    spec: TraySpec,
    on_event: Handler,
    host: Rc<dyn StatusItemHost>,
) -> Result<(Native, Box<dyn Fn(MacClickAction)>), TrayError> {
    let label = accessibility_label(&spec).to_owned();
    let image = make_image(&spec.icon, DEFAULT_BAR_THICKNESS, &label)?;
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let model = Arc::new(Mutex::new(Model::from_spec(spec, DEFAULT_BAR_THICKNESS, label)));
    let target = alloc_button_target(mtm, id, model.clone(), on_event);
    let click_target = target.clone();
    let native = install_native(mtm, id, model, target, host, &image);
    Ok((native, Box::new(move |action| click_target.handle_click(mtm, action))))
}

#[cfg(test)]
#[path = "macos_tests.rs"]
mod tests;
