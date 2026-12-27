//! Apple integration tests for [`rune_objc::Weak`], Foundation spell-checking
//! types, and macOS-only `AppKit` bindings in `rune-objc`.

#![cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
#![allow(unsafe_code)]

use core::mem::size_of;
use core::ptr;

use rune_objc::{AnyObject, ObjcObject, Retained, Weak, autoreleasepool, class, msg_send};

fn assert_objc_object<T: ObjcObject>() {}

#[test]
fn weak_empty_move_clone_and_zeroing() {
    assert_objc_object::<AnyObject>();
    assert_eq!(size_of::<Option<Weak<AnyObject>>>(), size_of::<*mut ()>());

    let empty: Weak<AnyObject> = Weak::default();
    assert!(empty.load().is_none());
    assert!(empty.clone().load().is_none());

    // Allocate a fresh `NSObject`, keep it alive across a `Weak` move (proving
    // the slot is heap-pinned and survives relocation), clone it, and verify
    // zeroing once the last strong reference drops.
    let (weak_moved, weak_cloned) = autoreleasepool(|| {
        let cls = class!(NSObject);
        // SAFETY: `+[NSObject new]` returns a `+1` retained `NSObject`.
        let raw: *mut AnyObject = unsafe { msg_send![cls, new] };
        // SAFETY: `raw` is `+1` retained per the `new` method family.
        let strong = unsafe { Retained::from_retained(raw) }.expect("+[NSObject new]");

        let weak = Weak::from_retained(&strong);
        let weak_ref = Weak::new(&*strong);
        let _weak_from_ref: Weak<AnyObject> = Weak::from(&*strong);
        let _weak_from_ret: Weak<AnyObject> = Weak::from(&strong);
        let weak_box = Box::new(weak);
        let weak_moved = *weak_box;

        let loaded = weak_moved.load().expect("live weak load");
        assert!(ptr::eq(loaded.as_ptr(), strong.as_ptr()));
        assert!(ptr::eq(
            weak_ref.load().expect("weak_ref load").as_ptr(),
            strong.as_ptr()
        ));

        let weak_cloned = weak_moved.clone();
        assert!(ptr::eq(
            weak_cloned.load().expect("cloned load").as_ptr(),
            strong.as_ptr()
        ));

        drop(loaded);
        drop(weak_ref);
        drop(strong);
        (weak_moved, weak_cloned)
    });

    assert!(weak_moved.load().is_none());
    assert!(weak_cloned.load().is_none());
    assert!(weak_moved.clone().load().is_none());
}

#[cfg(feature = "foundation")]
#[test]
fn foundation_spell_types_abi() {
    use rune_objc::RefType;
    use rune_objc::foundation::{
        NSOrthography, NSTextCheckingResult, NSTextCheckingType, NSTextCheckingTypes,
    };

    fn assert_ref_type<T: RefType>() {}
    assert_ref_type::<NSTextCheckingResult>();
    assert_ref_type::<NSOrthography>();
    assert_objc_object::<NSTextCheckingResult>();
    assert_objc_object::<NSOrthography>();

    assert_eq!(size_of::<NSTextCheckingType>(), size_of::<u64>());
    assert_eq!(size_of::<NSTextCheckingTypes>(), size_of::<u64>());
    assert_eq!(NSTextCheckingType::Orthography.bits(), 1 << 0);
    assert_eq!(NSTextCheckingType::Spelling.bits(), 1 << 1);
    assert_eq!(NSTextCheckingType::Grammar.bits(), 1 << 2);
    assert_eq!(NSTextCheckingType::TransitInformation.bits(), 1 << 12);
    let combined = NSTextCheckingType::Spelling | NSTextCheckingType::Grammar;
    assert!(combined.contains(NSTextCheckingType::Spelling));
    assert!(combined.contains(NSTextCheckingType::Grammar));
    assert!(!combined.contains(NSTextCheckingType::Link));
}

#[cfg(all(target_os = "macos", feature = "app-kit"))]
#[test]
fn app_kit_abi_constants_statics_and_headless_objects() {
    use core::ffi::{c_short, c_ulonglong};

    use rune_objc::app_kit::*;
    use rune_objc::{NSInteger, NSString, NSUInteger, RefType};

    fn assert_ref_type<T: RefType>() {}
    assert_objc_object::<NSApplication>();
    assert_objc_object::<NSWindow>();
    assert_objc_object::<NSView>();
    assert_ref_type::<NSAccessibilityCustomAction>();
    assert_ref_type::<NSAccessibilityElement>();
    assert_ref_type::<NSAlert>();
    assert_ref_type::<NSAnimationContext>();
    assert_ref_type::<NSAppearance>();
    assert_ref_type::<NSApplication>();
    assert_ref_type::<NSBitmapImageRep>();
    assert_ref_type::<NSButton>();
    assert_ref_type::<NSColor>();
    assert_ref_type::<NSColorSpace>();
    assert_ref_type::<NSControl>();
    assert_ref_type::<NSCursor>();
    assert_ref_type::<NSDockTile>();
    assert_ref_type::<NSDraggingItem>();
    assert_ref_type::<NSDraggingSession>();
    assert_ref_type::<NSEvent>();
    assert_ref_type::<NSFilePromiseProvider>();
    assert_ref_type::<NSFont>();
    assert_ref_type::<NSGraphicsContext>();
    assert_ref_type::<NSHapticFeedbackManager>();
    assert_ref_type::<NSImage>();
    assert_ref_type::<NSImageRep>();
    assert_ref_type::<NSImageView>();
    assert_ref_type::<NSMenu>();
    assert_ref_type::<NSMenuItem>();
    assert_ref_type::<NSOpenPanel>();
    assert_ref_type::<NSPanel>();
    assert_ref_type::<NSPasteboard>();
    assert_ref_type::<NSPasteboardItem>();
    assert_ref_type::<NSPopUpButton>();
    assert_ref_type::<NSPrintInfo>();
    assert_ref_type::<NSPrintOperation>();
    assert_ref_type::<NSResponder>();
    assert_ref_type::<NSRunningApplication>();
    assert_ref_type::<NSSavePanel>();
    assert_ref_type::<NSScreen>();
    assert_ref_type::<NSScroller>();
    assert_ref_type::<NSSharingService>();
    assert_ref_type::<NSSharingServicePicker>();
    assert_ref_type::<NSSpellChecker>();
    assert_ref_type::<NSStackView>();
    assert_ref_type::<NSStatusBar>();
    assert_ref_type::<NSStatusBarButton>();
    assert_ref_type::<NSStatusItem>();
    assert_ref_type::<NSText>();
    assert_ref_type::<NSTextField>();
    assert_ref_type::<NSTextInputContext>();
    assert_ref_type::<NSTextStorage>();
    assert_ref_type::<NSTextView>();
    assert_ref_type::<NSTrackingArea>();
    assert_ref_type::<NSView>();
    assert_ref_type::<NSWindow>();
    assert_ref_type::<NSWorkspace>();
    assert_ref_type::<NSWorkspaceOpenConfiguration>();

    // ABI layout and key enum/bitflag/constant values.
    assert_eq!(size_of::<NSColorType>(), size_of::<NSInteger>());
    assert_eq!(NSColorType::ComponentBased.0, 0);
    assert_eq!(NSColorType::Pattern.0, 1);
    assert_eq!(NSColorType::Catalog.0, 2);
    assert_eq!(size_of::<NSEventSubtype>(), size_of::<c_short>());
    assert_eq!(size_of::<NSEventMask>(), size_of::<c_ulonglong>());
    assert_eq!(size_of::<NSWindowStyleMask>(), size_of::<NSUInteger>());
    assert_eq!(size_of::<NSWindowLevel>(), size_of::<NSInteger>());
    assert_eq!(NSControlStateValueOff, 0);
    assert_eq!(NSControlStateValueOn, 1);
    assert_eq!(NSModalResponseCancel, 0);
    assert_eq!(NSModalResponseOK, 1);
    assert_eq!(NSVariableStatusItemLength, -1.0);
    assert_eq!(NSAppKitVersionNumber10_12, 1504.0);
    assert_eq!(NSWindowFullScreenButton, NSWindowButton(7));
    assert_eq!(NSAccessibilityPriorityLevel::High.0, 90);
    assert_eq!(NSApplicationActivationPolicy::Accessory.0, 1);
    assert_eq!(NSBackingStoreType::Buffered.0, 2);
    assert_eq!(NSDisplayGamut::P3.0, 2);
    assert_eq!(NSEventType::ScrollWheel.0, 22);
    assert_eq!(
        NSEventMask::from_type(NSEventType::KeyDown),
        NSEventMask::KeyDown
    );
    assert_eq!(NSEventMask::Any.bits(), c_ulonglong::MAX);
    assert_eq!(NSEventModifierFlags::Command.bits(), 1 << 20);
    assert_eq!(NSDragOperation::Every.bits(), NSUInteger::MAX);
    assert_eq!(NSWindowOcclusionState::Visible.bits(), 1 << 1);
    assert_eq!(NSWindowStyleMask::NonactivatingPanel.bits(), 1 << 7);
    assert_eq!(NSWindowStyleMask::FullSizeContentView.bits(), 1 << 15);
    assert_eq!(NSWindowOrderingMode::Below.0, -1);
    assert_eq!(NSVisualEffectMaterial::UnderWindowBackground.0, 21);
    #[cfg(target_arch = "x86_64")]
    assert_eq!(
        (NSImageResizingMode::Tile.0, NSImageResizingMode::Stretch.0),
        (0, 1)
    );
    #[cfg(not(target_arch = "x86_64"))]
    assert_eq!(
        (NSImageResizingMode::Stretch.0, NSImageResizingMode::Tile.0),
        (0, 1)
    );

    // Compile-time signature checks for review-hardened APIs (no WindowServer call).
    let _: fn(&NSColor) -> Option<NSColorType> = NSColor::color_type;
    let _: fn(&NSColor) -> Option<Retained<NSColorSpace>> = NSColor::color_space;
    let _: fn(&NSWindow, &NSString) = NSWindow::set_tabbing_identifier;
    let _: fn(&NSScreen) -> Option<rune_objc::CGFloat> =
        NSScreen::maximum_potential_edr_color_component_value;
    let _: fn(&NSScreen) -> Option<rune_objc::CGFloat> =
        NSScreen::maximum_reference_edr_color_component_value;
    let _: unsafe fn() -> Retained<NSApplication> = NSApplication::shared_application;
    let _: unsafe fn() -> Retained<NSAlert> = NSAlert::new;
    let _: unsafe fn() -> Retained<NSMenu> = NSMenu::new;
    let _: unsafe fn() -> Retained<NSMenuItem> = NSMenuItem::new;
    let _: unsafe fn() -> Retained<NSSavePanel> = NSSavePanel::save_panel;
    let _: unsafe fn() -> Retained<NSOpenPanel> = NSOpenPanel::open_panel;
    let _: unsafe fn(rune_objc::NSRect) -> Retained<NSView> = NSView::with_frame;

    // Function pointer linkage checks without invoking WindowServer.
    let _post: unsafe extern "C-unwind" fn(*const AnyObject, *const AnyObject) =
        NSAccessibilityPostNotification;
    let _post_info: unsafe extern "C-unwind" fn(
        *const AnyObject,
        *const AnyObject,
        *const AnyObject,
    ) = NSAccessibilityPostNotificationWithUserInfo;

    // Spot-check all 85 extern NSString globals and 2 extern numeric globals link non-null.
    // SAFETY: AppKit exports these immutable framework globals for the process lifetime.
    unsafe {
        assert!(NSAppKitVersionNumber > NSAppKitVersionNumber10_12);
        let _weight = NSFontWeightRegular;
        let globals: &[*const AnyObject] = &[
            NSAboutPanelOptionApplicationIcon,
            NSAboutPanelOptionApplicationName,
            NSAboutPanelOptionApplicationVersion,
            NSAboutPanelOptionCredits,
            NSAboutPanelOptionVersion,
            NSAccessibilityAnnouncementKey,
            NSAccessibilityAnnouncementRequestedNotification,
            NSAccessibilityButtonRole,
            NSAccessibilityCellRole,
            NSAccessibilityCheckBoxRole,
            NSAccessibilityColorWellRole,
            NSAccessibilityComboBoxRole,
            NSAccessibilityDialogSubrole,
            NSAccessibilityFocusedUIElementChangedNotification,
            NSAccessibilityGroupRole,
            NSAccessibilityImageRole,
            NSAccessibilityIncrementorRole,
            NSAccessibilityLevelIndicatorRole,
            NSAccessibilityLinkRole,
            NSAccessibilityListRole,
            NSAccessibilityMarkedMisspelledTextAttribute,
            NSAccessibilityMenuBarRole,
            NSAccessibilityMenuItemRole,
            NSAccessibilityMenuRole,
            NSAccessibilityMisspelledTextAttribute,
            NSAccessibilityOutlineRole,
            NSAccessibilityOutlineRowSubrole,
            NSAccessibilityPopUpButtonRole,
            NSAccessibilityPriorityKey,
            NSAccessibilityProgressIndicatorRole,
            NSAccessibilityRadioButtonRole,
            NSAccessibilityRadioGroupRole,
            NSAccessibilityRowCollapsedNotification,
            NSAccessibilityRowExpandedNotification,
            NSAccessibilityRowRole,
            NSAccessibilityScrollAreaRole,
            NSAccessibilityScrollBarRole,
            NSAccessibilitySearchFieldSubrole,
            NSAccessibilitySecureTextFieldSubrole,
            NSAccessibilitySelectedRowsChangedNotification,
            NSAccessibilitySelectedTextChangedNotification,
            NSAccessibilitySliderRole,
            NSAccessibilitySplitterRole,
            NSAccessibilityStaticTextRole,
            NSAccessibilitySwitchSubrole,
            NSAccessibilityTabButtonSubrole,
            NSAccessibilityTabGroupRole,
            NSAccessibilityTableRole,
            NSAccessibilityTextAreaRole,
            NSAccessibilityTextFieldRole,
            NSAccessibilityTitleChangedNotification,
            NSAccessibilityToggleSubrole,
            NSAccessibilityToolbarRole,
            NSAccessibilityUIElementDestroyedNotification,
            NSAccessibilityUnknownRole,
            NSAccessibilityValueChangedNotification,
            NSAccessibilityWindowRole,
            NSAppearanceNameAqua,
            NSApplicationDidChangeScreenParametersNotification,
            NSCalibratedRGBColorSpace,
            NSCharacterEncodingDocumentAttribute,
            NSDeviceRGBColorSpace,
            NSDocumentTypeDocumentAttribute,
            NSFontAttributeName,
            NSFontTextStyleBody,
            NSForegroundColorAttributeName,
            NSHTMLTextDocumentType,
            NSMenuDidBeginTrackingNotification,
            NSMenuDidEndTrackingNotification,
            NSPasteboardTypeFileURL,
            NSPasteboardTypeHTML,
            NSPasteboardTypePNG,
            NSPasteboardTypeRTF,
            NSPasteboardTypeString,
            NSPasteboardTypeTIFF,
            NSPasteboardTypeURL,
            NSPreferredScrollerStyleDidChangeNotification,
            NSPrintCopies,
            NSViewFrameDidChangeNotification,
            NSWindowDidChangeBackingPropertiesNotification,
            NSWindowDidChangeScreenNotification,
            NSWindowDidDeminiaturizeNotification,
            NSWindowDidMiniaturizeNotification,
            NSWindowDidResignKeyNotification,
            NSWindowWillCloseNotification,
        ];
        assert_eq!(globals.len(), 85);
        for &g in globals {
            assert!(!g.is_null());
        }
    }

    // Class registration check (no WindowServer / NSApplicationMain needed).
    let _ = (
        class!(NSApplication),
        class!(NSWindow),
        class!(NSPanel),
        class!(NSSavePanel),
        class!(NSOpenPanel),
        class!(NSView),
        class!(NSSpellChecker),
        class!(NSAccessibilityElement),
        class!(NSWorkspaceOpenConfiguration),
    );

    // Safe headless / thread-safe AppKit object smoke test.
    autoreleasepool(|| {
        let cur = NSRunningApplication::current_application();
        let pid = cur.process_identifier();
        let expected = i32::try_from(std::process::id()).expect("pid fits i32");
        // Per Apple's `NSRunningApplication.processIdentifier` docs, processes
        // without a LaunchServices PID (such as unbundled CLI test binaries on
        // headless macOS runners) return `-1`.
        assert!(
            pid == expected || pid == -1,
            "unexpected NSRunningApplication pid: {pid} (expected {expected} or -1)",
        );

        let clear = NSColor::clear_color();
        let _ = clear.color_space();
        let color = NSColor::with_srgb(0.25, 0.5, 0.75, 1.0);
        assert_eq!(color.color_type(), Some(NSColorType::ComponentBased));
        assert!(color.color_space().is_some());
        let dev_color = NSColor::with_device_rgb(0.25, 0.5, 0.75, 1.0);
        assert_eq!(dev_color.color_type(), Some(NSColorType::ComponentBased));
        assert!(dev_color.color_space().is_some());
        let label = NSColor::label_color();
        assert_eq!(label.color_type(), Some(NSColorType::Catalog));
        assert!(label.color_space().is_none());
        let win_bg = NSColor::window_background_color();
        assert_eq!(win_bg.color_type(), Some(NSColorType::Catalog));
        assert!(win_bg.color_space().is_none());
        let _srgb = NSColorSpace::srgb();
        let _ext = NSColorSpace::extended_srgb();
        let _dev = NSColorSpace::device_rgb();
        let _p3 = NSColorSpace::display_p3();

        let item = NSPasteboardItem::new();
        let key = NSString::from_str("public.utf8-plain-text");
        let val = NSString::from_str("rune");
        assert!(item.set_string_for_type(&val, &key));
        assert_eq!(
            item.string_for_type(&key)
                .map(|s| s.to_string_utf8())
                .as_deref(),
            Some("rune")
        );

        let cfg = NSWorkspaceOpenConfiguration::configuration();
        cfg.set_activates(false);

        let _font_size = NSFont::system_font_size();
        assert!(_font_size > 0.0);

        let img = NSImage::with_size(rune_objc::NSSize::new(16.0, 16.0));
        assert_eq!(img.size(), rune_objc::NSSize::new(16.0, 16.0));
        img.set_template(true);
        assert!(img.is_template());
    });
}

#[cfg(all(target_os = "macos", feature = "app-kit", feature = "core-graphics"))]
#[test]
fn app_kit_core_graphics_bridge() {
    use rune_objc::app_kit::{NSColor, NSColorSpace};
    autoreleasepool(|| {
        let color = NSColor::with_srgb(1.0, 0.0, 0.0, 1.0);
        let _cg = color.cg_color();
        let srgb = NSColorSpace::srgb();
        assert!(srgb.cg_color_space().is_some());
    });
}

#[cfg(all(target_os = "macos", feature = "app-kit", feature = "core-text"))]
#[test]
fn app_kit_core_text_bridge() {
    use rune_objc::app_kit::NSFont;
    autoreleasepool(|| {
        let font = NSFont::system_font_of_size(14.0);
        let _ct = font.to_ct_font();
    });
}

#[cfg(all(target_os = "macos", feature = "app-kit", feature = "foundation"))]
#[test]
fn app_kit_foundation_bridge() {
    use rune_objc::NSString;
    use rune_objc::app_kit::{NSPasteboardItem, NSPasteboardTypeString};
    use rune_objc::foundation::{NSData, NSObject};

    autoreleasepool(|| {
        let item = NSPasteboardItem::new();
        let _obj: &NSObject = &item;
        // SAFETY: `NSPasteboardTypeString` is an immutable AppKit string global.
        let ty = unsafe { NSString::retain_ptr(NSPasteboardTypeString) }.expect("pb type");
        let data = NSData::with_bytes(b"hello");
        assert!(item.set_data_for_type(&data, &ty));
        let back = item.data_for_type(&ty).expect("round-trip data");
        assert_eq!(back.to_vec(), b"hello");
        assert_eq!(item.types().count(), 1);
    });
}

#[cfg(all(target_os = "macos", feature = "app-kit", feature = "foundation"))]
#[test]
fn spell_checker_completion_accepts_nullable_results_and_orthography() {
    use core::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    use rune_objc::app_kit::NSSpellCheckerCompletion;
    use rune_objc::foundation::{NSArray, NSOrthography};
    use rune_objc::{NSInteger, RcBlock};

    let saw_nulls = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&saw_nulls);
    let completion = RcBlock::new(
        move |_seq: NSInteger,
              results: *mut NSArray,
              orthography: *mut NSOrthography,
              _word_count: NSInteger| {
            if results.is_null() && orthography.is_null() {
                flag.store(true, Ordering::Release);
            }
        },
    );
    let block: &NSSpellCheckerCompletion = &completion;
    block.call((1, ptr::null_mut(), ptr::null_mut(), 0));
    assert!(saw_nulls.load(Ordering::Acquire));
}
