//! `NSStatusBar` / `NSStatusItem` on macOS. By default primary clicks send
//! `TrayEvent::Activate` and secondary clicks / Control-clicks send `TrayEvent::MenuOpened`
//! before opening the flat `NSMenu`, whose picks send `TrayEvent::Menu`. With
//! `TraySpec::menu_on_primary_click` a long-lived `NSMenu` is attached to `NSStatusItem` while
//! the menu has items so AppKit opens it on mouse-down (`menuNeedsUpdate:` emits
//! `TrayEvent::MenuOpened` before refilling).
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
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, NSObjectProtocol, ProtocolObject},
    sel,
};
use objc2_app_kit::{
    NSAccessibility, NSApplication, NSBitmapFormat, NSBitmapImageRep, NSCellImagePosition,
    NSColorSpace, NSDeviceRGBColorSpace, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType,
    NSFont, NSFontWeightRegular, NSImage, NSImageScaling, NSMenu, NSMenuDelegate, NSMenuItem,
    NSScreen, NSStatusBar, NSStatusBarButton, NSStatusItem, NSVariableStatusItemLength,
};
use objc2_foundation::{NSObject, NSSize, NSString};

use super::{
    Handler, MacClickAction, TrayBitmapRef, TrayError, TrayEvent, TrayIcon, TrayItem, TraySpec,
    classify_mac_click, macos_resolved_point_size, macos_screen_rect_to_physical,
    premultiply_rgba, primary_click_opens_menu,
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
    rect: Option<[i32; 4]>,
    highlighted: bool,
}

/// Thin platform seam around `NSStatusBar` / `NSStatusItem` / `NSStatusBarButton`, so headless
/// tests can drive image construction, menu building, click routing, updates and teardown without
/// creating a visible item in the live macOS menu bar.
trait StatusItemHost: 'static {
    fn set_image(&self, image: &NSImage);
    fn set_title(&self, title: &str);
    fn set_tooltip(&self, tooltip: Option<&str>);
    fn set_accessibility(&self, identifier: Option<&str>, label: Option<&str>);
    fn set_highlighted(&self, highlighted: bool);
    fn screen_rect(&self, mtm: MainThreadMarker) -> Option<[i32; 4]>;
    fn set_menu(&self, menu: Option<&NSMenu>);
    fn pop_up_menu(&self, menu: &NSMenu);
    fn on_main(&self, work: Box<dyn FnOnce() + Send>) {
        crate::platform::main_queue::on_main(work);
    }
    fn remove(&self);
}

struct SystemStatusItem {
    bar: Retained<NSStatusBar>,
    item: Retained<NSStatusItem>,
    button: Retained<NSStatusBarButton>,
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
        Ok(Self { bar, item, button, removed: Cell::new(false) })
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

    fn remove(&self) {
        if self.removed.replace(true) {
            return;
        }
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

struct MenuEntry {
    id: String,
    enabled: bool,
}

struct MenuIvars {
    entries: Vec<MenuEntry>,
    on_event: Handler,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RuneTrayMenuTarget"]
    #[ivars = MenuIvars]
    struct MenuTarget;

    impl MenuTarget {
        #[unsafe(method(runeTrayMenuPick:))]
        fn pick(&self, sender: &NSMenuItem) {
            // AppKit's item target doesn't retain this; `ButtonTarget::last_menu` does, and a
            // callback that drops the tray releases it, so keep it alive until the pick returns.
            let _keep = self.retain();
            let tag = sender.tag();
            let picked = usize::try_from(tag)
                .ok()
                .and_then(|i| self.ivars().entries.get(i))
                .filter(|entry| entry.enabled)
                .map(|entry| entry.id.clone());
            if let Some(id) = picked {
                let on_event = self.ivars().on_event.clone();
                dispatch_event(&on_event, TrayEvent::Menu(id));
            }
        }
    }
);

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
        let menu_target = populate_menu(mtm, menu, &items, on_event);
        if let Some((_, target_slot)) = ivars.attached_menu.borrow_mut().as_mut() {
            *target_slot = Some(menu_target);
        }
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

#[derive(Clone, Copy)]
struct BitmapLayout {
    w: isize,
    h: isize,
    row_bytes: isize,
}

fn validate_icon_layout(
    icon: &TrayIcon,
    thickness: f64,
) -> Result<(f64, f64, Vec<BitmapLayout>), TrayError> {
    if let Some(size) = icon.point_size {
        let (w, h) = size.as_f64();
        if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
            return Err(TrayError::Backend(
                "tray icon point size must be finite and positive".into(),
            ));
        }
    }
    let Some((pt_w, pt_h)) = macos_resolved_point_size(icon, thickness) else {
        return Err(TrayError::Backend("tray icon dimensions must be non-zero".into()));
    };
    let mut layouts = Vec::with_capacity(icon.bitmap_count());
    for bitmap in icon.bitmaps() {
        if bitmap.width == 0 || bitmap.height == 0 {
            return Err(TrayError::Backend("tray icon dimensions must be non-zero".into()));
        }
        let w = isize::try_from(bitmap.width)
            .map_err(|_| TrayError::Backend("tray icon width overflow".into()))?;
        let h = isize::try_from(bitmap.height)
            .map_err(|_| TrayError::Backend("tray icon height overflow".into()))?;
        let row_bytes = w
            .checked_mul(4)
            .ok_or_else(|| TrayError::Backend("tray icon row size overflow".into()))?;
        let expected = usize::try_from(h)
            .ok()
            .and_then(|rows| usize::try_from(row_bytes).ok()?.checked_mul(rows));
        if expected != Some(bitmap.rgba.len()) {
            return Err(TrayError::Backend("tray icon size doesn't match its pixels".into()));
        }
        layouts.push(BitmapLayout { w, h, row_bytes });
    }
    Ok((pt_w, pt_h, layouts))
}

fn make_bitmap_rep(
    bitmap: TrayBitmapRef<'_>,
    layout: BitmapLayout,
    point_size: NSSize,
) -> Result<Retained<NSBitmapImageRep>, TrayError> {
    // SAFETY: null planes asks NSBitmapImageRep to allocate its own width × height × 4 buffer;
    // NSDeviceRGBColorSpace is an immutable AppKit constant.
    let rep = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bitmapFormat_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            layout.w,
            layout.h,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            NSBitmapFormat::empty(),
            layout.row_bytes,
            32,
        )
    }
    .ok_or_else(|| TrayError::Backend("could not allocate tray bitmap".into()))?;
    let data = rep.bitmapData();
    let stride = rep.bytesPerRow();
    if data.is_null() || stride < layout.row_bytes {
        return Err(TrayError::Backend("tray bitmap has no pixel buffer".into()));
    }
    let src_row_bytes = bitmap.width as usize * 4;
    for (y, row) in bitmap.rgba.chunks_exact(src_row_bytes).enumerate() {
        // SAFETY: `rep` owns `layout.h` rows of `stride >= src_row_bytes` bytes starting at `data`.
        let dst = unsafe {
            std::slice::from_raw_parts_mut(data.offset(y as isize * stride), src_row_bytes)
        };
        premultiply_rgba(row, dst);
    }
    let rep = rep
        .bitmapImageRepByRetaggingWithColorSpace(&NSColorSpace::sRGBColorSpace())
        .unwrap_or(rep);
    rep.setSize(point_size);
    Ok(rep)
}

/// Builds a premultiplied sRGB `NSImage` with one `NSBitmapImageRep` per bitmap on `icon`, all
/// sized in points to `icon.point_size` (if set) or `thickness` high preserving the primary
/// bitmap's aspect ratio. AppKit picks the matching representation for each display's scale.
fn make_image(icon: &TrayIcon, thickness: f64, description: &str) -> Result<Retained<NSImage>, TrayError> {
    let (pt_w, pt_h, layouts) = validate_icon_layout(icon, thickness)?;
    objc2::rc::autoreleasepool(|_| {
        let point_size = NSSize::new(pt_w, pt_h);
        let image = NSImage::initWithSize(NSImage::alloc(), point_size);
        for (bitmap, layout) in icon.bitmaps().zip(layouts) {
            let rep = make_bitmap_rep(bitmap, layout, point_size)?;
            image.addRepresentation(&rep);
        }
        image.setTemplate(icon.template);
        if !description.is_empty() {
            image.setAccessibilityDescription(Some(&NSString::from_str(description)));
        }
        Ok(image)
    })
}

fn populate_menu(
    mtm: MainThreadMarker,
    menu: &NSMenu,
    items: &[TrayItem],
    on_event: Handler,
) -> Retained<MenuTarget> {
    let entries: Vec<MenuEntry> = items
        .iter()
        .filter_map(|item| match item {
            TrayItem::Action { id, enabled, .. } | TrayItem::Check { id, enabled, .. } => {
                Some(MenuEntry { id: id.clone(), enabled: *enabled })
            }
            TrayItem::Separator => None,
        })
        .collect();
    // SAFETY: main-thread NSObject initialization immediately following set_ivars.
    let target: Retained<MenuTarget> =
        unsafe { msg_send![super(mtm.alloc().set_ivars(MenuIvars { entries, on_event })), init] };
    menu.setAutoenablesItems(false);
    crate::native_menu::set_layout_direction(menu);
    let target_obj: &AnyObject = &target;
    let mut tag = 0isize;
    for item in items {
        match item {
            TrayItem::Action { label, enabled, .. } => {
                let ns_item = make_menu_item(mtm, label, *enabled, None, target_obj, tag);
                tag += 1;
                menu.addItem(&ns_item);
            }
            TrayItem::Check { label, enabled, checked, .. } => {
                let ns_item = make_menu_item(mtm, label, *enabled, Some(*checked), target_obj, tag);
                tag += 1;
                menu.addItem(&ns_item);
            }
            TrayItem::Separator => {
                menu.addItem(&NSMenuItem::separatorItem(mtm));
            }
        }
    }
    target
}

fn build_menu(
    mtm: MainThreadMarker,
    items: &[TrayItem],
    on_event: Handler,
) -> (Retained<NSMenu>, Retained<MenuTarget>) {
    let menu = NSMenu::new(mtm);
    let target = populate_menu(mtm, &menu, items, on_event);
    (menu, target)
}

fn make_menu_item(
    mtm: MainThreadMarker,
    label: &str,
    enabled: bool,
    checked: Option<bool>,
    target_obj: &AnyObject,
    tag: isize,
) -> Retained<NSMenuItem> {
    // SAFETY: main-thread NSMenuItem; `target` is kept alive in `ButtonTarget::last_menu`
    // until replaced or removed, and `clear_menu_targets` clears it before release.
    let ns_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &NSString::from_str(label),
            Some(sel!(runeTrayMenuPick:)),
            &NSString::from_str(""),
        )
    };
    // SAFETY: `target_obj` responds to `runeTrayMenuPick:`.
    unsafe { ns_item.setTarget(Some(target_obj)) };
    ns_item.setTag(tag);
    ns_item.setEnabled(enabled);
    if let Some(is_checked) = checked {
        ns_item.setState(if is_checked { 1 } else { 0 });
    }
    ns_item
}

fn clear_menu_targets(menu: &NSMenu) {
    for i in 0..menu.numberOfItems() {
        let Some(item) = menu.itemAtIndex(i) else { continue };
        // SAFETY: main-thread menu item; clearing target/action prevents sends after release.
        unsafe {
            item.setTarget(None);
            item.setAction(None);
        }
    }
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
    let (spec_id, initial_label, initial_tip) = {
        let m = model.lock().unwrap_or_else(|e| e.into_inner());
        (m.id.clone(), m.accessibility_label.clone(), m.tooltip.clone())
    };
    host.set_accessibility(non_empty(&spec_id), non_empty(&initial_label));
    host.set_tooltip(non_empty(&initial_tip));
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
    if let Some((menu, _)) = target.ivars().attached_menu.borrow_mut().take() {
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
    if let Some((menu, _)) = live.target.ivars().last_menu.borrow_mut().take() {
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
        let model = Arc::new(Mutex::new(Model {
            id: spec.id,
            accessibility_label: label,
            title: String::new(),
            tooltip: spec.tooltip,
            icon: spec.icon,
            thickness,
            menu: spec.menu,
            menu_on_primary_click: spec.menu_on_primary_click,
            rect: None,
            highlighted: false,
        }));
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
#[path = "macos_tests.rs"]
mod tests;
