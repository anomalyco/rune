//! Objective-C wrappers for [`NSMenu`], [`NSMenuItem`], [`NSStatusBar`], and
//! [`NSStatusItem`].

use crate::cf::NSString;
#[cfg(feature = "foundation")]
use crate::foundation::{NSArray, NSAttributedString};
use crate::macros::{opt_ns_str, opt_ptr};
use crate::retained::Retained;
use crate::runtime::{
    AnyObject, BOOL, CGFloat, NSInteger, NSPoint, Sel, from_objc_bool, objc_bool,
};
use crate::{class, msg_send};

use super::flags::NSEventModifierFlags;
use super::sys::{
    NSEvent, NSImage, NSMenu, NSMenuItem, NSStatusBar, NSStatusBarButton, NSStatusItem, NSView,
};
use super::types::NSControlStateValue;

impl NSMenu {
    /// Allocates and initializes an empty `NSMenu` (`+[NSMenu new]`).
    ///
    /// # Safety
    ///
    /// Must be called on the macOS main thread (AppKit requirement).
    #[inline]
    pub unsafe fn new() -> Retained<Self> {
        let cls = class!(NSMenu);
        // SAFETY: Caller guarantees the macOS main thread; `+new` returns a `+1` instance.
        let raw: *mut Self = unsafe { msg_send![cls, new] };
        // SAFETY: `raw` is `+1` retained per the `new` method family.
        unsafe { Retained::from_retained(raw) }.expect("+[NSMenu new] returned NULL")
    }

    /// Creates a menu with `title` (`initWithTitle:`).
    ///
    /// # Safety
    ///
    /// Must be called on the macOS main thread (AppKit requirement).
    #[inline]
    pub unsafe fn with_title(title: &NSString) -> Retained<Self> {
        let cls = class!(NSMenu);
        // SAFETY: `alloc` + `initWithTitle:` returns a `+1` instance.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithTitle: title.as_objc_ptr()]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }.expect("NSMenu.initWithTitle: failed")
    }

    /// Returns the menu's title string.
    #[inline]
    pub fn title(&self) -> NSString {
        // SAFETY: `self` is a valid `NSMenu`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), title] };
        // SAFETY: Retains the toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }.expect("NSMenu.title returned NULL")
    }

    /// Sets the menu's title string.
    #[inline]
    pub fn set_title(&self, title: &NSString) {
        // SAFETY: Both `self` and `title` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setTitle: title.as_objc_ptr()];
        }
    }

    /// Sets the menu's delegate (`setDelegate:`).
    ///
    /// # Safety
    ///
    /// `delegate`, if `Some`, must conform to `NSMenuDelegate` with ABI-matching
    /// selector implementations. `NSMenu` holds its delegate weakly/unretained.
    #[inline]
    pub unsafe fn set_delegate(&self, delegate: Option<&AnyObject>) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setDelegate: opt_ptr(delegate)];
        }
    }

    /// Sets whether the menu automatically enables/disables items.
    #[inline]
    pub fn set_autoenables_items(&self, autoenables: bool) {
        // SAFETY: `self` is a valid `NSMenu`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setAutoenablesItems: objc_bool(autoenables)];
        }
    }

    /// Returns the number of items in the menu (`numberOfItems`).
    #[inline]
    pub fn number_of_items(&self) -> NSInteger {
        // SAFETY: `self` is a valid `NSMenu`.
        unsafe { msg_send![self.as_objc_ptr(), numberOfItems] }
    }

    /// Returns the array of menu items (`NSArray<NSMenuItem>`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn item_array(&self) -> Retained<NSArray> {
        // SAFETY: `self` is a valid `NSMenu`.
        let raw: *mut NSArray = unsafe { msg_send![self.as_objc_ptr(), itemArray] };
        // SAFETY: Retains the returned array.
        unsafe { Retained::retain_raw(raw) }.expect("NSMenu.itemArray returned NULL")
    }

    /// Returns the item at `index`, or `None` if `index` is out of bounds.
    #[inline]
    pub fn item_at_index(&self, index: NSInteger) -> Option<Retained<NSMenuItem>> {
        if index < 0 || index >= self.number_of_items() {
            return None;
        }
        // SAFETY: `self` is valid and `0 <= index < number_of_items()`.
        let raw: *mut NSMenuItem = unsafe { msg_send![self.as_objc_ptr(), itemAtIndex: index] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Appends `item` to the end of the menu (`addItem:`).
    ///
    /// Returns `false` without modifying the menu if `item` already belongs to
    /// an `NSMenu` (avoiding AppKit's `NSInternalInconsistencyException`).
    #[inline]
    pub fn add_item(&self, item: &NSMenuItem) -> bool {
        // SAFETY: `item` is a valid `NSMenuItem`; `menu` returns a borrowed nullable `NSMenu *`.
        let existing: *mut NSMenu = unsafe { msg_send![item.as_objc_ptr(), menu] };
        if !existing.is_null() {
            return false;
        }
        // SAFETY: Both `self` and `item` are valid, and `item` is not attached to any `NSMenu`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), addItem: item.as_ptr()];
        }
        true
    }

    /// Inserts `item` at `index` (`insertItem:atIndex:`).
    ///
    /// # Safety
    ///
    /// `index` must satisfy `0 <= index <= self.number_of_items()`, and `item`
    /// must not already belong to another `NSMenu`; otherwise AppKit throws an
    /// Objective-C exception.
    #[inline]
    pub unsafe fn insert_item_at_index(&self, item: &NSMenuItem, index: NSInteger) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), insertItem: item.as_ptr(), atIndex: index];
        }
    }

    /// Removes `item` from the menu (`removeItem:`).
    #[inline]
    pub fn remove_item(&self, item: &NSMenuItem) {
        // SAFETY: Both `self` and `item` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), removeItem: item.as_ptr()];
        }
    }

    /// Removes all items from the menu (`removeAllItems`).
    #[inline]
    pub fn remove_all_items(&self) {
        // SAFETY: `self` is a valid `NSMenu`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), removeAllItems];
        }
    }

    /// Displays the menu as a context pop-up menu at `location` in `view`.
    #[inline]
    pub fn pop_up_menu(
        &self,
        item: Option<&NSMenuItem>,
        location: NSPoint,
        view: Option<&NSView>,
    ) -> bool {
        // SAFETY: `self` is valid; `item` and `view` are null or valid.
        let ok: BOOL = unsafe {
            msg_send![
                self.as_objc_ptr(),
                popUpMenuPositioningItem: opt_ptr(item),
                atLocation: location,
                inView: opt_ptr(view)
            ]
        };
        from_objc_bool(ok)
    }

    /// Displays the menu as a contextual menu for `event` over `view`
    /// (`+[NSMenu popUpContextMenu:withEvent:forView:]`).
    ///
    /// Unlike [`Self::pop_up_menu`], AppKit applies native contextual-menu placement:
    /// shifting upward near the bottom of the screen, flipping left near the right edge,
    /// and opening without pre-highlighting the first item.
    #[inline]
    pub fn pop_up_context_menu(&self, event: &NSEvent, view: &NSView) {
        let cls = class!(NSMenu);
        // SAFETY: `self`, `event`, and `view` are valid AppKit objects; matches
        // `+[NSMenu popUpContextMenu:withEvent:forView:]`.
        unsafe {
            let (): () = msg_send![
                cls,
                popUpContextMenu: self.as_objc_ptr(),
                withEvent: event.as_objc_ptr(),
                forView: view.as_objc_ptr()
            ];
        }
    }

    /// Dismisses the menu while tracking (`cancelTracking`).
    #[inline]
    pub fn cancel_tracking(&self) {
        // SAFETY: `self` is a valid `NSMenu`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), cancelTracking];
        }
    }

    /// Dismisses the menu immediately without animation.
    #[inline]
    pub fn cancel_tracking_without_animation(&self) {
        // SAFETY: `self` is a valid `NSMenu`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), cancelTrackingWithoutAnimation];
        }
    }

    /// Re-validates menu items (`update`).
    #[inline]
    pub fn update(&self) {
        // SAFETY: `self` is a valid `NSMenu`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), update];
        }
    }
}

impl NSMenuItem {
    /// Allocates and initializes an empty `NSMenuItem` (`+[NSMenuItem new]`).
    ///
    /// # Safety
    ///
    /// Must be called on the macOS main thread (AppKit requirement).
    #[inline]
    pub unsafe fn new() -> Retained<Self> {
        let cls = class!(NSMenuItem);
        // SAFETY: Caller guarantees the macOS main thread; `+new` returns a `+1` instance.
        let raw: *mut Self = unsafe { msg_send![cls, new] };
        // SAFETY: `raw` is `+1` retained per the `new` method family.
        unsafe { Retained::from_retained(raw) }.expect("+[NSMenuItem new] returned NULL")
    }

    /// Returns a newly created separator menu item (`+[NSMenuItem separatorItem]`).
    ///
    /// # Safety
    ///
    /// Must be called on the macOS main thread (AppKit requirement).
    #[inline]
    pub unsafe fn separator_item() -> Retained<Self> {
        let cls = class!(NSMenuItem);
        // SAFETY: `+[NSMenuItem separatorItem]` returns a non-null autoreleased separator.
        let raw: *mut Self = unsafe { msg_send![cls, separatorItem] };
        // SAFETY: Retains the returned separator item.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSMenuItem separatorItem] returned NULL")
    }

    /// Creates a menu item with `title`, optional `action`, and `key_equivalent`.
    ///
    /// # Safety
    ///
    /// Must be called on the macOS main thread (AppKit requirement). `action`,
    /// if `Some`, must match the ABI (`void (id)`) of the receiver eventually
    /// configured via [`Self::set_target`] or the responder chain.
    #[inline]
    pub unsafe fn with_title_action_key_equivalent(
        title: &NSString,
        action: Option<Sel>,
        key_equivalent: &NSString,
    ) -> Retained<Self> {
        let cls = class!(NSMenuItem);
        // SAFETY: `alloc` + `initWithTitle:action:keyEquivalent:` returns a `+1` instance.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![
                alloc,
                initWithTitle: title.as_objc_ptr(),
                action: action,
                keyEquivalent: key_equivalent.as_objc_ptr()
            ]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }
            .expect("NSMenuItem.initWithTitle:action:keyEquivalent: failed")
    }

    /// Returns the item's title string.
    #[inline]
    pub fn title(&self) -> NSString {
        // SAFETY: `self` is a valid `NSMenuItem`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), title] };
        // SAFETY: Retains the toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }.expect("NSMenuItem.title returned NULL")
    }

    /// Sets the item's title string.
    #[inline]
    pub fn set_title(&self, title: &NSString) {
        // SAFETY: Both `self` and `title` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setTitle: title.as_objc_ptr()];
        }
    }

    /// Sets (or clears when `None`) the item's attributed title.
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn set_attributed_title(&self, title: Option<&NSAttributedString>) {
        // SAFETY: `self` is valid; `title` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setAttributedTitle: opt_ptr(title)];
        }
    }

    /// Returns the item's submenu, if any.
    #[inline]
    pub fn submenu(&self) -> Option<Retained<NSMenu>> {
        // SAFETY: `self` is a valid `NSMenuItem`.
        let raw: *mut NSMenu = unsafe { msg_send![self.as_objc_ptr(), submenu] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Sets (or clears when `None`) the item's submenu.
    #[inline]
    pub fn set_submenu(&self, submenu: Option<&NSMenu>) {
        // SAFETY: `self` is valid; `submenu` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setSubmenu: opt_ptr(submenu)];
        }
    }

    /// Sets whether the item is enabled.
    #[inline]
    pub fn set_enabled(&self, enabled: bool) {
        // SAFETY: `self` is a valid `NSMenuItem`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setEnabled: objc_bool(enabled)];
        }
    }

    /// Sets whether the item is hidden.
    #[inline]
    pub fn set_hidden(&self, hidden: bool) {
        // SAFETY: `self` is a valid `NSMenuItem`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setHidden: objc_bool(hidden)];
        }
    }

    /// Returns the item's state (`NSControlStateValueOff` / `On`).
    #[inline]
    pub fn state(&self) -> NSControlStateValue {
        // SAFETY: `self` is a valid `NSMenuItem`.
        unsafe { msg_send![self.as_objc_ptr(), state] }
    }

    /// Sets the item's state (`NSControlStateValueOff` / `On`).
    #[inline]
    pub fn set_state(&self, state: NSControlStateValue) {
        // SAFETY: `self` is a valid `NSMenuItem`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setState: state];
        }
    }

    /// Sets the item's action target (`setTarget:`).
    ///
    /// # Safety
    ///
    /// `target` is held weakly and must respond to any configured `action`
    /// selector with matching ABI.
    #[inline]
    pub unsafe fn set_target(&self, target: Option<&AnyObject>) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setTarget: opt_ptr(target)];
        }
    }

    /// Sets the item's action selector (`setAction:`).
    ///
    /// # Safety
    ///
    /// `action`, if `Some`, must match the ABI of the target's method.
    #[inline]
    pub unsafe fn set_action(&self, action: Option<Sel>) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setAction: action];
        }
    }

    /// Returns the item's integer tag.
    #[inline]
    pub fn tag(&self) -> NSInteger {
        // SAFETY: `self` is a valid `NSMenuItem`.
        unsafe { msg_send![self.as_objc_ptr(), tag] }
    }

    /// Sets the item's integer tag.
    #[inline]
    pub fn set_tag(&self, tag: NSInteger) {
        // SAFETY: `self` is a valid `NSMenuItem`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setTag: tag];
        }
    }

    /// Returns the item's key-equivalent string.
    #[inline]
    pub fn key_equivalent(&self) -> NSString {
        // SAFETY: `self` is a valid `NSMenuItem`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), keyEquivalent] };
        // SAFETY: Retains the toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }.expect("NSMenuItem.keyEquivalent returned NULL")
    }

    /// Sets the item's key-equivalent modifier mask.
    #[inline]
    pub fn set_key_equivalent_modifier_mask(&self, mask: NSEventModifierFlags) {
        // SAFETY: `self` is a valid `NSMenuItem`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setKeyEquivalentModifierMask: mask];
        }
    }

    /// Sets (or clears when `None`) the item's image.
    #[inline]
    pub fn set_image(&self, image: Option<&NSImage>) {
        // SAFETY: `self` is valid; `image` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setImage: opt_ptr(image)];
        }
    }

    /// Sets (or clears when `None`) the item's tooltip string.
    #[inline]
    pub fn set_tool_tip(&self, tip: Option<&NSString>) {
        // SAFETY: `self` is valid; `tip` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setToolTip: opt_ns_str(tip)];
        }
    }

    /// Returns the item's represented object, if set.
    #[inline]
    pub fn represented_object(&self) -> Option<Retained<AnyObject>> {
        // SAFETY: `self` is a valid `NSMenuItem`.
        let raw: *mut AnyObject = unsafe { msg_send![self.as_objc_ptr(), representedObject] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Sets (or clears when `None`) the item's represented object.
    ///
    /// # Safety
    ///
    /// `object` is retained by AppKit; callers reading it back must match its
    /// actual Objective-C class.
    #[inline]
    pub unsafe fn set_represented_object(&self, object: Option<&AnyObject>) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setRepresentedObject: opt_ptr(object)];
        }
    }

    /// Returns `true` if this item is a separator (`isSeparatorItem`).
    #[inline]
    pub fn is_separator_item(&self) -> bool {
        // SAFETY: `self` is a valid `NSMenuItem`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isSeparatorItem] };
        from_objc_bool(ok)
    }
}

impl NSStatusBar {
    /// Returns the system-wide menu-bar `NSStatusBar` singleton.
    ///
    /// # Safety
    ///
    /// Must be called on the macOS main thread (AppKit requirement).
    #[inline]
    pub unsafe fn system_status_bar() -> Retained<Self> {
        let cls = class!(NSStatusBar);
        // SAFETY: `+[NSStatusBar systemStatusBar]` returns a non-null singleton.
        let raw: *mut Self = unsafe { msg_send![cls, systemStatusBar] };
        // SAFETY: Retains the returned singleton.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSStatusBar systemStatusBar] returned NULL")
    }

    /// Creates a new status item of width `length` (e.g. `NSVariableStatusItemLength`).
    #[inline]
    pub fn status_item_with_length(&self, length: CGFloat) -> Retained<NSStatusItem> {
        // SAFETY: `self` is a valid `NSStatusBar`.
        let raw: *mut NSStatusItem =
            unsafe { msg_send![self.as_objc_ptr(), statusItemWithLength: length] };
        // SAFETY: Retains the returned status item.
        unsafe { Retained::retain_raw(raw) }
            .expect("NSStatusBar.statusItemWithLength: returned NULL")
    }

    /// Removes `item` from the status bar (`removeStatusItem:`).
    #[inline]
    pub fn remove_status_item(&self, item: &NSStatusItem) {
        // SAFETY: Both `self` and `item` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), removeStatusItem: item.as_ptr()];
        }
    }
}

impl NSStatusItem {
    /// Returns the status item's backing button, if available.
    #[inline]
    pub fn button(&self) -> Option<Retained<NSStatusBarButton>> {
        // SAFETY: `self` is a valid `NSStatusItem`.
        let raw: *mut NSStatusBarButton = unsafe { msg_send![self.as_objc_ptr(), button] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Sets (or clears when `None`) the pull-down menu attached to the status item.
    #[inline]
    pub fn set_menu(&self, menu: Option<&NSMenu>) {
        // SAFETY: `self` is valid; `menu` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setMenu: opt_ptr(menu)];
        }
    }

    /// Sets whether the status item is visible (`setVisible:`).
    #[inline]
    pub fn set_visible(&self, visible: bool) {
        // SAFETY: `self` is a valid `NSStatusItem`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setVisible: objc_bool(visible)];
        }
    }
}
