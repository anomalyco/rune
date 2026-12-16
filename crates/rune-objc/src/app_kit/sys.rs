//! Opaque `AppKit` Objective-C class wrappers, inheritance chains, and foreign
//! C function declarations.

use crate::runtime::AnyObject;

#[cfg(feature = "foundation")]
use crate::foundation::{NSMutableAttributedString, NSObject};

define_objc_type! {
    /// Opaque `NSResponder` instance.
    pub struct NSResponder;
}
define_objc_type! {
    /// Opaque `NSApplication` singleton instance (subclass of [`NSResponder`]).
    pub struct NSApplication;
}
define_objc_type! {
    /// Opaque `NSWindow` instance (subclass of [`NSResponder`]).
    pub struct NSWindow;
}
define_objc_type! {
    /// Opaque `NSPanel` instance (subclass of [`NSWindow`]).
    pub struct NSPanel;
}
define_objc_type! {
    /// Opaque `NSSavePanel` instance (subclass of [`NSPanel`]).
    pub struct NSSavePanel;
}
define_objc_type! {
    /// Opaque `NSOpenPanel` instance (subclass of [`NSSavePanel`]).
    pub struct NSOpenPanel;
}
define_objc_type! {
    /// Opaque `NSView` instance (subclass of [`NSResponder`]).
    pub struct NSView;
}
define_objc_type! {
    /// Opaque `NSControl` instance (subclass of [`NSView`]).
    pub struct NSControl;
}
define_objc_type! {
    /// Opaque `NSButton` instance (subclass of [`NSControl`]).
    pub struct NSButton;
}
define_objc_type! {
    /// Opaque `NSPopUpButton` instance (subclass of [`NSButton`]).
    pub struct NSPopUpButton;
}
define_objc_type! {
    /// Opaque `NSStatusBarButton` instance (subclass of [`NSButton`]).
    pub struct NSStatusBarButton;
}
define_objc_type! {
    /// Opaque `NSScroller` instance (subclass of [`NSControl`]).
    pub struct NSScroller;
}
define_objc_type! {
    /// Opaque `NSTextField` instance (subclass of [`NSControl`]).
    pub struct NSTextField;
}
define_objc_type! {
    /// Opaque `NSImageView` instance (subclass of [`NSControl`]).
    pub struct NSImageView;
}
define_objc_type! {
    /// Opaque `NSStackView` instance (subclass of [`NSView`]).
    pub struct NSStackView;
}
define_objc_type! {
    /// Opaque `NSText` instance (subclass of [`NSView`]).
    pub struct NSText;
}
define_objc_type! {
    /// Opaque `NSTextView` instance (subclass of [`NSText`]).
    pub struct NSTextView;
}
define_objc_type! {
    /// Opaque `NSEvent` instance.
    pub struct NSEvent;
}
define_objc_type! {
    /// Opaque `NSScreen` instance.
    pub struct NSScreen;
}
define_objc_type! {
    /// Opaque `NSAppearance` instance.
    pub struct NSAppearance;
}
define_objc_type! {
    /// Opaque `NSCursor` instance.
    pub struct NSCursor;
}
define_objc_type! {
    /// Opaque `NSTrackingArea` instance.
    pub struct NSTrackingArea;
}
define_objc_type! {
    /// Opaque `NSAnimationContext` instance.
    pub struct NSAnimationContext;
}
define_objc_type! {
    /// Opaque `NSMenu` instance.
    pub struct NSMenu;
}
define_objc_type! {
    /// Opaque `NSMenuItem` instance.
    pub struct NSMenuItem;
}
define_objc_type! {
    /// Opaque `NSStatusBar` instance.
    pub struct NSStatusBar;
}
define_objc_type! {
    /// Opaque `NSStatusItem` instance.
    pub struct NSStatusItem;
}
define_objc_type! {
    /// Opaque `NSDockTile` instance.
    pub struct NSDockTile;
}
define_objc_type! {
    /// Opaque `NSAlert` instance.
    pub struct NSAlert;
}
define_objc_type! {
    /// Opaque `NSTextInputContext` instance.
    pub struct NSTextInputContext;
}
define_objc_type! {
    /// Opaque `NSTextStorage` instance (subclass of `NSMutableAttributedString`).
    pub struct NSTextStorage;
}
define_objc_type! {
    /// Opaque `NSFont` instance.
    pub struct NSFont;
}
define_objc_type! {
    /// Opaque `NSColor` instance.
    pub struct NSColor;
}
define_objc_type! {
    /// Opaque `NSColorSpace` instance.
    pub struct NSColorSpace;
}
define_objc_type! {
    /// Opaque `NSImage` instance.
    pub struct NSImage;
}
define_objc_type! {
    /// Opaque `NSImageRep` instance.
    pub struct NSImageRep;
}
define_objc_type! {
    /// Opaque `NSBitmapImageRep` instance (subclass of [`NSImageRep`]).
    pub struct NSBitmapImageRep;
}
define_objc_type! {
    /// Opaque `NSGraphicsContext` instance.
    pub struct NSGraphicsContext;
}
define_objc_type! {
    /// Opaque `NSPasteboard` instance.
    pub struct NSPasteboard;
}
define_objc_type! {
    /// Opaque `NSPasteboardItem` instance.
    pub struct NSPasteboardItem;
}
define_objc_type! {
    /// Opaque `NSDraggingItem` instance.
    pub struct NSDraggingItem;
}
define_objc_type! {
    /// Opaque `NSDraggingSession` instance.
    pub struct NSDraggingSession;
}
define_objc_type! {
    /// Opaque `NSFilePromiseProvider` instance.
    pub struct NSFilePromiseProvider;
}
define_objc_type! {
    /// Opaque `NSSharingService` instance.
    pub struct NSSharingService;
}
define_objc_type! {
    /// Opaque `NSSharingServicePicker` instance.
    pub struct NSSharingServicePicker;
}
define_objc_type! {
    /// Opaque `NSHapticFeedbackManager` class namespace.
    pub struct NSHapticFeedbackManager;
}
define_objc_type! {
    /// Opaque `NSPrintInfo` instance.
    pub struct NSPrintInfo;
}
define_objc_type! {
    /// Opaque `NSPrintOperation` instance.
    pub struct NSPrintOperation;
}
define_objc_type! {
    /// Opaque `NSRunningApplication` instance.
    pub struct NSRunningApplication;
}
define_objc_type! {
    /// Opaque `NSWorkspace` instance.
    pub struct NSWorkspace;
}
define_objc_type! {
    /// Opaque `NSWorkspaceOpenConfiguration` instance.
    pub struct NSWorkspaceOpenConfiguration;
}
define_objc_type! {
    /// Opaque `NSSpellChecker` instance.
    pub struct NSSpellChecker;
}
define_objc_type! {
    /// Opaque `NSAccessibilityCustomAction` instance.
    pub struct NSAccessibilityCustomAction;
}
define_objc_type! {
    /// Opaque `NSAccessibilityElement` instance.
    pub struct NSAccessibilityElement;
}

impl_objc_deref!(NSApplication => NSResponder);
impl_objc_deref!(NSWindow => NSResponder);
impl_objc_deref!(NSPanel => NSWindow);
impl_objc_deref!(NSSavePanel => NSPanel);
impl_objc_deref!(NSOpenPanel => NSSavePanel);
impl_objc_deref!(NSView => NSResponder);
impl_objc_deref!(NSControl => NSView);
impl_objc_deref!(NSButton => NSControl);
impl_objc_deref!(NSPopUpButton => NSButton);
impl_objc_deref!(NSStatusBarButton => NSButton);
impl_objc_deref!(NSScroller => NSControl);
impl_objc_deref!(NSTextField => NSControl);
impl_objc_deref!(NSImageView => NSControl);
impl_objc_deref!(NSStackView => NSView);
impl_objc_deref!(NSText => NSView);
impl_objc_deref!(NSTextView => NSText);
impl_objc_deref!(NSBitmapImageRep => NSImageRep);

#[cfg(feature = "foundation")]
impl_objc_deref!(NSResponder => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSEvent => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSScreen => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSAppearance => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSCursor => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSTrackingArea => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSAnimationContext => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSMenu => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSMenuItem => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSStatusBar => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSStatusItem => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSDockTile => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSAlert => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSTextInputContext => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSTextStorage => NSMutableAttributedString);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSFont => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSColor => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSColorSpace => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSImage => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSImageRep => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSGraphicsContext => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSPasteboard => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSPasteboardItem => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSDraggingItem => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSDraggingSession => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSFilePromiseProvider => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSSharingService => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSSharingServicePicker => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSHapticFeedbackManager => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSPrintInfo => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSPrintOperation => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSRunningApplication => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSWorkspace => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSWorkspaceOpenConfiguration => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSSpellChecker => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSAccessibilityCustomAction => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(NSAccessibilityElement => NSObject);

impl_objc_new!(NSAccessibilityElement);
impl_objc_new!(NSPasteboardItem);

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C-unwind" {
    /// Posts an accessibility notification for `element` (`NSAccessibilityPostNotification`).
    ///
    /// Both `element` and `notification` must be non-null pointers to a valid
    /// accessibility element and an `NSAccessibilityNotificationName` string
    /// (`NSString *`).
    pub fn NSAccessibilityPostNotification(
        element: *const AnyObject,
        notification: *const AnyObject,
    );

    /// Posts an accessibility notification with an optional `user_info`
    /// dictionary (`NSAccessibilityPostNotificationWithUserInfo`).
    ///
    /// `element` and `notification` must be non-null; `user_info` must be null
    /// or a valid `NSDictionary<NSAccessibilityNotificationUserInfoKey, id> *`.
    pub fn NSAccessibilityPostNotificationWithUserInfo(
        element: *const AnyObject,
        notification: *const AnyObject,
        user_info: *const AnyObject,
    );
}
