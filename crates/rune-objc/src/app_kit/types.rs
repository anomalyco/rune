//! Scalar, string-key, and Objective-C block type aliases for `AppKit`.

use core::ffi::c_double;
use core::ptr::NonNull;

use crate::block::Block;
use crate::cf::NSString;
use crate::runtime::{CGFloat, NSInteger};

#[cfg(feature = "foundation")]
use crate::foundation::{NSArray, NSError, NSOrthography};

use super::sys::NSEvent;
#[cfg(feature = "foundation")]
use super::sys::NSRunningApplication;

/// AppKit framework version number (`NSAppKitVersion`).
pub type NSAppKitVersion = c_double;

/// State value for `NSButton` / `NSControl` / `NSMenuItem` (`NSControlStateValue`).
pub type NSControlStateValue = NSInteger;

/// Font weight constant scalar (`NSFontWeight`).
pub type NSFontWeight = CGFloat;

/// Modal dialog return code (`NSModalResponse`).
pub type NSModalResponse = NSInteger;

/// Identifier for a view tracking rectangle (`NSTrackingRectTag`).
pub type NSTrackingRectTag = NSInteger;

/// Window level integer (`NSWindowLevel`).
pub type NSWindowLevel = NSInteger;

/// Key in the standard About panel options dictionary (`NSAboutPanelOptionKey`).
pub type NSAboutPanelOptionKey = NSString;

/// Accessibility notification name (`NSAccessibilityNotificationName`).
pub type NSAccessibilityNotificationName = NSString;

/// Accessibility notification user-info dictionary key (`NSAccessibilityNotificationUserInfoKey`).
pub type NSAccessibilityNotificationUserInfoKey = NSString;

/// Accessibility element role identifier (`NSAccessibilityRole`).
pub type NSAccessibilityRole = NSString;

/// Accessibility element subrole identifier (`NSAccessibilitySubrole`).
pub type NSAccessibilitySubrole = NSString;

/// Named appearance identifier (`NSAppearanceName`).
pub type NSAppearanceName = NSString;

/// Attributed string attribute key (`NSAttributedStringKey`).
pub type NSAttributedStringKey = NSString;

/// Attributed string document attribute key (`NSAttributedStringDocumentAttributeKey`).
pub type NSAttributedStringDocumentAttributeKey = NSString;

/// Attributed string document format identifier (`NSAttributedStringDocumentType`).
pub type NSAttributedStringDocumentType = NSString;

/// Named color space identifier (`NSColorSpaceName`).
pub type NSColorSpaceName = NSString;

/// Dynamic Type text style identifier (`NSFontTextStyle`).
pub type NSFontTextStyle = NSString;

/// Option key for `NSFont::preferredFontForTextStyle:options:` (`NSFontTextStyleOptionKey`).
pub type NSFontTextStyleOptionKey = NSString;

/// Notification name string alias (`NSNotificationName`).
pub type NSNotificationName = NSString;

/// Pasteboard UTI / type identifier (`NSPasteboardType`).
pub type NSPasteboardType = NSString;

/// Print-info dictionary attribute key (`NSPrintInfoAttributeKey`).
pub type NSPrintInfoAttributeKey = NSString;

/// Run-loop mode identifier (`NSRunLoopMode`).
pub type NSRunLoopMode = NSString;

/// Completion block passed to `NSAnimationContext` (`void (^)(void)`).
pub type NSAnimationContextCompletion = Block<dyn Fn() + 'static>;

/// Event-filter block passed to `NSEvent::add_local_monitor`.
pub type NSEventLocalMonitorHandler = Block<dyn Fn(NonNull<NSEvent>) -> *mut NSEvent + 'static>;

/// Event-observer block passed to `NSEvent::add_global_monitor`.
pub type NSEventGlobalMonitorHandler = Block<dyn Fn(NonNull<NSEvent>) + 'static>;

/// Completion block passed to `NSSavePanel` / `NSOpenPanel` asynchronous presentation.
pub type NSSavePanelCompletion = Block<dyn Fn(NSModalResponse) + 'static>;

/// Completion block passed to `NSWorkspace` asynchronous open methods.
#[cfg(feature = "foundation")]
pub type NSWorkspaceOpenCompletion =
    Block<dyn Fn(*mut NSRunningApplication, *mut NSError) + 'static>;

/// Completion block passed to `NSSpellChecker::request_checking_of_string`.
///
/// AppKit passes `nil` for `orthography` whenever `NSTextCheckingType::Orthography`
/// is not requested, and may pass `nil` for `results` on XPC failure or cancellation.
#[cfg(feature = "foundation")]
pub type NSSpellCheckerCompletion =
    Block<dyn Fn(NSInteger, *mut NSArray, *mut NSOrthography, NSInteger) + 'static>;
