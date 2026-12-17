//! The `NSStatusItem` seam: `StatusItemHost` and the system-backed `SystemStatusItem`.

use std::cell::{Cell, RefCell};
use std::ptr;

use rune_objc::app_kit::{
    NSCellImagePosition, NSEventMask, NSFont, NSFontWeightRegular, NSImage, NSImageScaling, NSMenu,
    NSScreen, NSStatusBar, NSStatusBarButton, NSStatusItem, NSVariableStatusItemLength, NSView,
};
use rune_objc::{AnyObject, NSString, Retained, msg_send, objc_bool, sel};

use super::super::{
    Handler, TrayError, file_drop::TrayDropRegistration, macos_screen_rect_to_physical,
};
use super::ButtonTarget;

/// Thin platform seam around `NSStatusBar` / `NSStatusItem` / `NSStatusBarButton`, so headless
/// tests can drive image construction, menu building, click routing, updates and teardown without
/// creating a visible item in the live macOS menu bar.
#[doc(hidden)] pub trait StatusItemHost: 'static {
    fn set_image(&self, image: &NSImage);
    fn set_title(&self, title: &str);
    fn set_tooltip(&self, tooltip: Option<&str>);
    fn set_accessibility(&self, identifier: Option<&str>, label: Option<&str>);
    fn set_highlighted(&self, highlighted: bool);
    fn screen_rect(&self) -> Option<[i32; 4]>;
    fn set_menu(&self, menu: Option<&NSMenu>);
    fn pop_up_menu(&self, menu: &NSMenu);
    fn set_accept_file_drops(&self, _on_event: Option<Handler>) {}
    fn on_main(&self, work: Box<dyn FnOnce() + Send>) {
        crate::platform::main_queue::on_main(work);
    }
    fn remove(&self);
}

#[doc(hidden)] pub struct SystemStatusItem {
    bar: Retained<NSStatusBar>,
    item: Retained<NSStatusItem>,
    button: Retained<NSStatusBarButton>,
    drop_target: RefCell<Option<TrayDropRegistration>>,
    removed: Cell<bool>,
}

impl SystemStatusItem {
    #[doc(hidden)] pub fn new(
        bar: Retained<NSStatusBar>,
        target: &ButtonTarget,
    ) -> Result<Self, TrayError> {
        let item = bar.status_item_with_length(NSVariableStatusItemLength);
        let Some(button) = item.button() else {
            bar.remove_status_item(&item);
            return Err(TrayError::Backend("NSStatusItem has no button".into()));
        };
        button.set_image_scaling(NSImageScaling::ScaleProportionallyDown);
        // Monospaced digits in the menu-bar font so live counters keep steady width.
        let bar_font_size = NSFont::menu_bar_font_of_size(0.0).point_size();
        // SAFETY: `NSFontWeightRegular` is an immutable AppKit font-weight constant.
        let font = NSFont::monospaced_digit_system_font_of_size_weight(bar_font_size, unsafe {
            NSFontWeightRegular
        });
        button.set_font(Some(&font));
        // SAFETY: main-thread AppKit button; `target` is retained in `ITEMS` until `remove`
        // clears both target and action.
        unsafe {
            button.set_target(Some(target.as_any_object()));
            button.set_action(Some(sel!(runeTrayClick:)));
        }
        let _ = button.send_action_on(NSEventMask::LeftMouseUp | NSEventMask::RightMouseUp);
        Ok(Self { bar, item, button, drop_target: RefCell::new(None), removed: Cell::new(false) })
    }
}

impl StatusItemHost for SystemStatusItem {
    fn set_image(&self, image: &NSImage) {
        self.button.set_image(Some(image));
    }

    fn set_title(&self, title: &str) {
        if title.is_empty() {
            self.button.set_title(&NSString::from_str(""));
            self.button.set_image_position(NSCellImagePosition::ImageOnly);
        } else {
            self.button.set_image_position(NSCellImagePosition::ImageLeading);
            self.button.set_title(&NSString::from_str(title));
        }
    }

    fn set_tooltip(&self, tooltip: Option<&str>) {
        let tip = tooltip.filter(|s| !s.is_empty()).map(NSString::from_str);
        self.button.set_tool_tip(tip.as_ref());
    }

    fn set_accessibility(&self, identifier: Option<&str>, label: Option<&str>) {
        if self.removed.get() {
            return;
        }
        let identifier = identifier.filter(|s| !s.is_empty()).map(NSString::from_str);
        let label = label.filter(|s| !s.is_empty()).map(NSString::from_str);
        self.button.set_accessibility_identifier(identifier.as_ref());
        self.button.set_accessibility_label(label.as_ref());
        // SAFETY: `self.button` is a live `NSStatusBarButton`; `-image` returns a nullable `+0` `NSImage *`.
        let raw_image: *mut NSImage = unsafe { msg_send![&self.button, image] };
        // SAFETY: `raw_image` is null or a live `NSImage *`.
        if let Some(image) = unsafe { Retained::retain_raw(raw_image) } {
            let desc_ptr = label.as_ref().map_or(ptr::null(), NSString::as_objc_ptr);
            // SAFETY: `image` is a live `NSImage`; `-setAccessibilityDescription:` takes nullable `NSString *`.
            unsafe {
                let (): () = msg_send![&image, setAccessibilityDescription: desc_ptr];
            }
        }
    }

    fn set_highlighted(&self, highlighted: bool) {
        if !self.removed.get() {
            // SAFETY: `self.button` is a live `NSStatusBarButton`; `-highlight:` takes `BOOL`.
            unsafe {
                let (): () = msg_send![&self.button, highlight: objc_bool(highlighted)];
            }
        }
    }

    fn screen_rect(&self) -> Option<[i32; 4]> {
        if self.removed.get() {
            return None;
        }
        let window = self.button.window()?;
        let in_window = self.button.convert_rect_to_view(self.button.bounds(), None);
        let rect = window.convert_rect_to_screen(in_window);
        // SAFETY: `SystemStatusItem` is only accessed on the macOS main thread.
        let screens = unsafe { NSScreen::screens() };
        let first = screens.object_at_index(0)?;
        // SAFETY: `+[NSScreen screens]` contains `NSScreen` instances.
        let primary: Retained<NSScreen> = unsafe { first.cast::<NSScreen>() };
        let primary_height = primary.frame().size.height;
        let scale = window.backing_scale_factor();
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
            self.item.set_menu(menu);
        }
    }

    fn pop_up_menu(&self, menu: &NSMenu) {
        if self.removed.get() {
            return;
        }
        self.item.set_menu(Some(menu));
        // SAFETY: main-thread status bar button; with `item.menu` set, `performClick:` opens
        // and tracks the status item's menu synchronously with native highlight and placement.
        unsafe {
            let (): () = msg_send![&self.button, performClick: ptr::null::<AnyObject>()];
        }
        self.item.set_menu(None);
    }

    fn set_accept_file_drops(&self, on_event: Option<Handler>) {
        let previous = self.drop_target.borrow_mut().take();
        drop(previous);
        if self.removed.get() {
            return;
        }
        if let Some(on_event) = on_event {
            let button_view: &NSView = &self.button;
            *self.drop_target.borrow_mut() =
                Some(TrayDropRegistration::install(button_view, on_event));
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
            self.button.set_target(None);
            self.button.set_action(None);
        }
        self.item.set_menu(None);
        self.bar.remove_status_item(&self.item);
    }
}
