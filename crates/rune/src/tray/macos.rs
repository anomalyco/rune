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
    collections::HashMap,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, NSObjectProtocol, ProtocolObject},
    sel,
};
use objc2_app_kit::{
    NSAccessibility, NSApplication, NSCellImagePosition, NSEvent, NSEventMask,
    NSEventModifierFlags, NSEventType, NSFont, NSFontWeightRegular, NSImage, NSImageScaling,
    NSMenu, NSMenuDelegate, NSScreen, NSStatusBar, NSStatusBarButton, NSStatusItem,
    NSVariableStatusItemLength, NSView,
};
use objc2_foundation::{NSObject, NSString};

#[path = "macos_menu.rs"]
mod menu;
use menu::{
    MenuTarget, build_menu, clear_menu_targets, make_image, populate_menu, validate_icon_layout,
};

use super::{
    Handler, MacClickAction, TrayError, TrayEvent, TrayIcon, TrayItem, TraySpec,
    classify_mac_click, file_drop::TrayDropRegistration, macos_screen_rect_to_physical,
    primary_click_opens_menu,
};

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

/// Thin platform seam around `NSStatusBar` / `NSStatusItem` / `NSStatusBarButton`, so headless
/// tests can drive image construction, menu building, click routing, updates and teardown without
/// creating a visible item in the live macOS menu bar.
pub(super) trait StatusItemHost: 'static {
    fn set_image(&self, image: &NSImage);
    fn set_title(&self, title: &str);
    fn set_tooltip(&self, tooltip: Option<&str>);
    fn set_accessibility(&self, identifier: Option<&str>, label: Option<&str>);
    fn set_highlighted(&self, highlighted: bool);
    fn screen_rect(&self, mtm: MainThreadMarker) -> Option<[i32; 4]>;
    fn set_menu(&self, menu: Option<&NSMenu>);
    fn pop_up_menu(&self, menu: &NSMenu);
    fn set_accept_file_drops(&self, _mtm: MainThreadMarker, _on_event: Option<Handler>) {}
    fn on_main(&self, work: Box<dyn FnOnce() + Send>) {
        crate::platform::main_queue::on_main(work);
    }
    fn remove(&self);
}

struct SystemStatusItem {
    bar: Retained<NSStatusBar>,
    item: Retained<NSStatusItem>,
    button: Retained<NSStatusBarButton>,
    drop_target: RefCell<Option<TrayDropRegistration>>,
    removed: Cell<bool>,
}

impl SystemStatusItem {
    fn new(
        mtm: MainThreadMarker,
        bar: Retained<NSStatusBar>,
        target: &ButtonTarget,
    ) -> Result<Self, TrayError> {
        let item = bar.statusItemWithLength(NSVariableStatusItemLength);
        let Some(button) = item.button(mtm) else {
            bar.removeStatusItem(&item);
            return Err(TrayError::Backend("NSStatusItem has no button".into()));
        };
        button.setImageScaling(NSImageScaling::ScaleProportionallyDown);
        // Monospaced digits in the menu-bar font so live counters keep steady width.
        let bar_font_size = NSFont::menuBarFontOfSize(0.0).pointSize();
        // SAFETY: `NSFontWeightRegular` is an immutable AppKit font-weight constant.
        let font = NSFont::monospacedDigitSystemFontOfSize_weight(bar_font_size, unsafe { NSFontWeightRegular });
        button.setFont(Some(&font));
        // SAFETY: main-thread AppKit button; `target` is retained in `ITEMS` until `remove`
        // clears both target and action.
        unsafe {
            button.setTarget(Some(target));
            button.setAction(Some(sel!(runeTrayClick:)));
        }
        let _ = button.sendActionOn(NSEventMask::LeftMouseUp | NSEventMask::RightMouseUp);
        Ok(Self { bar, item, button, drop_target: RefCell::new(None), removed: Cell::new(false) })
    }
}

impl StatusItemHost for SystemStatusItem {
    fn set_image(&self, image: &NSImage) {
        self.button.setImage(Some(image));
    }

    fn set_title(&self, title: &str) {
        if title.is_empty() {
            self.button.setTitle(&NSString::from_str(""));
            self.button.setImagePosition(NSCellImagePosition::ImageOnly);
        } else {
            self.button.setImagePosition(NSCellImagePosition::ImageLeading);
            self.button.setTitle(&NSString::from_str(title));
        }
    }

    fn set_tooltip(&self, tooltip: Option<&str>) {
        let tip = tooltip.filter(|s| !s.is_empty()).map(NSString::from_str);
        self.button.setToolTip(tip.as_deref());
    }

    fn set_accessibility(&self, identifier: Option<&str>, label: Option<&str>) {
        if self.removed.get() {
            return;
        }
        let identifier = identifier.filter(|s| !s.is_empty()).map(NSString::from_str);
        let label = label.filter(|s| !s.is_empty()).map(NSString::from_str);
        self.button.setAccessibilityIdentifier(identifier.as_deref());
        self.button.setAccessibilityLabel(label.as_deref());
        if let Some(image) = self.button.image() {
            image.setAccessibilityDescription(label.as_deref());
        }
    }

    fn set_highlighted(&self, highlighted: bool) {
        if !self.removed.get() {
            self.button.highlight(highlighted);
        }
    }

    fn screen_rect(&self, mtm: MainThreadMarker) -> Option<[i32; 4]> {
        if self.removed.get() {
            return None;
        }
        let window = self.button.window()?;
        let in_window = self.button.convertRect_toView(self.button.bounds(), None);
        let rect = window.convertRectToScreen(in_window);
        let primary_height = NSScreen::screens(mtm).iter().next()?.frame().size.height;
        let scale = window.backingScaleFactor();
        macos_screen_rect_to_physical(
            rect.origin.x,
            rect.origin.y,
            rect.size.width,
            rect.size.height,
            primary_height,
            scale,
        )
    }

    fn set_menu(&self, menu: Option<&NSMenu>) {
        if !self.removed.get() {
            self.item.setMenu(menu);
        }
    }

    fn pop_up_menu(&self, menu: &NSMenu) {
        if self.removed.get() {
            return;
        }
        self.item.setMenu(Some(menu));
        // SAFETY: main-thread status bar button; with `item.menu` set, `performClick:` opens
        // and tracks the status item's menu synchronously with native highlight and placement.
        unsafe { self.button.performClick(None) };
        self.item.setMenu(None);
    }

    fn set_accept_file_drops(&self, mtm: MainThreadMarker, on_event: Option<Handler>) {
        let previous = self.drop_target.borrow_mut().take();
        drop(previous);
        if self.removed.get() {
            return;
        }
        if let Some(on_event) = on_event {
            let button_view: &NSView = &self.button;
            *self.drop_target.borrow_mut() =
                Some(TrayDropRegistration::install(mtm, button_view, on_event));
        }
    }

    fn remove(&self) {
        if self.removed.replace(true) {
            return;
        }
        let previous = self.drop_target.borrow_mut().take();
        drop(previous);
        // SAFETY: main-thread button; clear the non-retaining target before dropping it.
        unsafe {
            self.button.setTarget(None);
            self.button.setAction(None);
        }
        self.item.setMenu(None);
        self.bar.removeStatusItem(&self.item);
    }
}

struct LiveItem {
    host: Rc<dyn StatusItemHost>,
    target: Retained<ButtonTarget>,
    model: Arc<Mutex<Model>>,
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static ITEMS: RefCell<HashMap<u64, LiveItem>> = RefCell::new(HashMap::new());
}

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

#[allow(clippy::type_complexity)]
fn live_entry(id: u64) -> Option<(Rc<dyn StatusItemHost>, Arc<Mutex<Model>>)> {
    ITEMS
        .try_with(|map| map.borrow().get(&id).map(|live| (live.host.clone(), live.model.clone())))
        .ok()
        .flatten()
}

#[allow(clippy::type_complexity)]
fn live_entry_with_target(
    id: u64,
) -> Option<(Rc<dyn StatusItemHost>, Retained<ButtonTarget>, Arc<Mutex<Model>>)> {
    ITEMS
        .try_with(|map| {
            map.borrow()
                .get(&id)
                .map(|live| (live.host.clone(), live.target.clone(), live.model.clone()))
        })
        .ok()
        .flatten()
}

fn detach_attached_menu(target: &ButtonTarget) {
    let detached = target.ivars().attached_menu.borrow_mut().take();
    if let Some((menu, _)) = detached {
        menu.setDelegate(None);
        clear_menu_targets(&menu);
    }
}

fn apply_menu(id: u64, mtm: MainThreadMarker) {
    let Some((host, target, model)) = live_entry_with_target(id) else { return };
    let should_attach = {
        let m = model.lock().unwrap_or_else(|e| e.into_inner());
        primary_click_opens_menu(m.menu_on_primary_click, !m.menu.is_empty())
    };
    let ivars = target.ivars();
    if should_attach {
        let mut slot = ivars.attached_menu.borrow_mut();
        if slot.is_none() {
            let menu = NSMenu::new(mtm);
            menu.setAutoenablesItems(false);
            crate::native_menu::set_layout_direction(&menu);
            menu.setDelegate(Some(ProtocolObject::from_ref(&*target)));
            *slot = Some((menu.clone(), None));
            drop(slot);
            host.set_menu(Some(&menu));
        }
    } else if ivars.attached_menu.borrow().is_some() {
        host.set_menu(None);
        detach_attached_menu(&target);
    }
}

fn apply_accessibility(id: u64) {
    let Some((host, model)) = live_entry(id) else { return };
    let (spec_id, label) = {
        let m = model.lock().unwrap_or_else(|e| e.into_inner());
        (m.id.clone(), m.accessibility_label.clone())
    };
    host.set_accessibility(non_empty(&spec_id), non_empty(&label));
}

fn apply_tooltip(id: u64) {
    let Some((host, model)) = live_entry(id) else { return };
    let tip = model.lock().unwrap_or_else(|e| e.into_inner()).tooltip.clone();
    host.set_tooltip(non_empty(&tip));
}

fn apply_highlighted(id: u64) {
    let Some((host, model)) = live_entry(id) else { return };
    let highlighted = model.lock().unwrap_or_else(|e| e.into_inner()).highlighted;
    host.set_highlighted(highlighted);
}

/// Image, title and click tracking can clear the button's highlight, so a highlight the app
/// still holds is set again after them.
fn reapply_highlight(id: u64) {
    let Some((host, model)) = live_entry(id) else { return };
    if model.lock().unwrap_or_else(|e| e.into_inner()).highlighted {
        host.set_highlighted(true);
    }
}

fn apply_title(id: u64, mtm: MainThreadMarker) {
    let Some((host, model)) = live_entry(id) else { return };
    let title = model.lock().unwrap_or_else(|e| e.into_inner()).title.clone();
    host.set_title(&title);
    reapply_highlight(id);
    model.lock().unwrap_or_else(|e| e.into_inner()).rect = host.screen_rect(mtm);
}

fn apply_icon(id: u64, mtm: MainThreadMarker) -> Result<(), TrayError> {
    let Some((host, model)) = live_entry(id) else { return Ok(()) };
    let (icon, thickness, label) = {
        let m = model.lock().unwrap_or_else(|e| e.into_inner());
        (m.icon.clone(), m.thickness, m.accessibility_label.clone())
    };
    let image = make_image(&icon, thickness, &label)?;
    host.set_image(&image);
    reapply_highlight(id);
    model.lock().unwrap_or_else(|e| e.into_inner()).rect = host.screen_rect(mtm);
    Ok(())
}

fn refresh_rect(id: u64, mtm: MainThreadMarker) -> Option<[i32; 4]> {
    let (host, model) = live_entry(id)?;
    let rect = host.screen_rect(mtm);
    model.lock().unwrap_or_else(|e| e.into_inner()).rect = rect;
    rect
}

fn remove_item(id: u64) {
    let Some(live) = ITEMS.try_with(|map| map.borrow_mut().remove(&id)).ok().flatten() else { return };
    detach_attached_menu(&live.target);
    let previous = live.target.ivars().last_menu.borrow_mut().take();
    if let Some((menu, _)) = previous {
        clear_menu_targets(&menu);
    }
    live.host.remove();
}

fn remove_all_on_main() {
    let ids: Vec<u64> = ITEMS.try_with(|map| map.borrow().keys().copied().collect()).unwrap_or_default();
    for id in ids {
        remove_item(id);
    }
}

pub(super) fn remove_all() {
    if MainThreadMarker::new().is_some() {
        remove_all_on_main();
    } else {
        crate::platform::main_queue::on_main(remove_all_on_main);
    }
}

pub(super) struct Native {
    id: u64,
    model: Arc<Mutex<Model>>,
}

impl Native {
    pub(super) fn new(spec: TraySpec, on_event: Handler) -> Result<Self, TrayError> {
        let mtm = MainThreadMarker::new().ok_or_else(|| {
            TrayError::Backend("macOS tray must be created on the main thread".into())
        })?;
        let bar = NSStatusBar::systemStatusBar();
        let thickness = valid_thickness(bar.thickness());
        let label = accessibility_label(&spec).to_owned();
        let image = make_image(&spec.icon, thickness, &label)?;
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let model = Arc::new(Mutex::new(Model::from_spec(spec, thickness, label)));
        let target = alloc_button_target(mtm, id, model.clone(), on_event);
        let host = Rc::new(SystemStatusItem::new(mtm, bar, &target)?);
        Ok(install_native(mtm, id, model, target, host, &image))
    }

    pub(super) fn set_menu(&self, menu: Vec<TrayItem>) {
        let should_sync = {
            let mut m = self.model.lock().unwrap_or_else(|e| e.into_inner());
            m.menu = menu;
            m.menu_on_primary_click
        };
        if !should_sync {
            return;
        }
        let id = self.id;
        if let Some(mtm) = MainThreadMarker::new() {
            apply_menu(id, mtm);
        } else {
            crate::platform::main_queue::on_main(move || {
                if let Some(mtm) = MainThreadMarker::new() {
                    apply_menu(id, mtm);
                }
            });
        }
    }

    pub(super) fn set_tooltip(&self, tooltip: String) {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).tooltip = tooltip;
        let id = self.id;
        if MainThreadMarker::new().is_some() {
            apply_tooltip(id);
        } else {
            crate::platform::main_queue::on_main(move || apply_tooltip(id));
        }
    }

    pub(super) fn set_accessibility_label(&self, label: String) {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).accessibility_label = label;
        let id = self.id;
        if MainThreadMarker::new().is_some() {
            apply_accessibility(id);
        } else {
            crate::platform::main_queue::on_main(move || apply_accessibility(id));
        }
    }

    pub(super) fn set_icon(&self, icon: TrayIcon) -> Result<(), TrayError> {
        let thickness = self.model.lock().unwrap_or_else(|e| e.into_inner()).thickness;
        validate_icon_layout(&icon, thickness)?;
        self.model.lock().unwrap_or_else(|e| e.into_inner()).icon = icon;
        let id = self.id;
        if let Some(mtm) = MainThreadMarker::new() {
            apply_icon(id, mtm)
        } else {
            crate::platform::main_queue::on_main(move || {
                if let Some(mtm) = MainThreadMarker::new() {
                    apply_icon(id, mtm).ok();
                }
            });
            Ok(())
        }
    }

    pub(super) fn set_icon_name(&self, _name: String) {}

    pub(super) fn set_title(&self, title: String) {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).title = title;
        let id = self.id;
        if let Some(mtm) = MainThreadMarker::new() {
            apply_title(id, mtm);
        } else {
            crate::platform::main_queue::on_main(move || {
                if let Some(mtm) = MainThreadMarker::new() {
                    apply_title(id, mtm);
                }
            });
        }
    }

    pub(super) fn set_highlighted(&self, highlighted: bool) {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).highlighted = highlighted;
        let id = self.id;
        // From a tray callback this runs inside the button's click tracking, which unhighlights
        // the button when it ends; applying the model's latest value on the next main-queue turn
        // lands after that.
        if MainThreadMarker::new().is_some() {
            apply_highlighted(id);
            if let Some((host, _)) = live_entry(id) {
                host.on_main(Box::new(move || apply_highlighted(id)));
            }
        } else {
            crate::platform::main_queue::on_main(move || apply_highlighted(id));
        }
    }

    pub(super) fn rect(&self) -> Option<[i32; 4]> {
        let id = self.id;
        if let Some(mtm) = MainThreadMarker::new() {
            refresh_rect(id, mtm)
        } else {
            let cached = self.model.lock().unwrap_or_else(|e| e.into_inner()).rect;
            crate::platform::main_queue::on_main(move || {
                if let Some(mtm) = MainThreadMarker::new() {
                    let _ = refresh_rect(id, mtm);
                }
            });
            cached
        }
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        let id = self.id;
        if MainThreadMarker::new().is_some() {
            remove_item(id);
        } else {
            crate::platform::main_queue::on_main(move || remove_item(id));
        }
    }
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
