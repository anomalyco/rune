//! The `NSStatusItem` seam: `StatusItemHost` and the system-backed `SystemStatusItem`.

use std::cell::{Cell, RefCell};

use objc2::{MainThreadMarker, rc::Retained, sel};
use objc2_app_kit::{
    NSAccessibility, NSCellImagePosition, NSEventMask, NSFont, NSFontWeightRegular, NSImage,
    NSImageScaling, NSMenu, NSScreen, NSStatusBar, NSStatusBarButton, NSStatusItem,
    NSVariableStatusItemLength, NSView,
};
use objc2_foundation::NSString;

use super::super::{
    Handler, TrayError, file_drop::TrayDropRegistration, macos_screen_rect_to_physical,
};
use super::ButtonTarget;

/// Thin platform seam around `NSStatusBar` / `NSStatusItem` / `NSStatusBarButton`, so headless
/// tests can drive image construction, menu building, click routing, updates and teardown without
/// creating a visible item in the live macOS menu bar.
pub(in crate::tray) trait StatusItemHost: 'static {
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

pub(super) struct SystemStatusItem {
    bar: Retained<NSStatusBar>,
    item: Retained<NSStatusItem>,
    button: Retained<NSStatusBarButton>,
    drop_target: RefCell<Option<TrayDropRegistration>>,
    removed: Cell<bool>,
}

impl SystemStatusItem {
    pub(super) fn new(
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
