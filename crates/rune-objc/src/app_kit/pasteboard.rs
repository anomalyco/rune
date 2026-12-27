//! Objective-C wrappers for [`NSPasteboard`], [`NSPasteboardItem`],
//! [`NSDraggingItem`], [`NSDraggingSession`], [`NSFilePromiseProvider`],
//! [`NSSharingService`], [`NSSharingServicePicker`], and AppKit's RTF/HTML
//! document-format helpers on `NSAttributedString`.

use core::ptr;

use crate::cf::NSString;
#[cfg(feature = "foundation")]
use crate::foundation::{
    FoundationResult, NSArray, NSAttributedString, NSData, NSDictionary, NSError, NSRectEdge,
};
use crate::macros::{opt_ptr, responds_to};
use crate::retained::Retained;
#[cfg(feature = "foundation")]
use crate::runtime::NSRange;
use crate::runtime::{AnyObject, BOOL, NSInteger, NSRect, from_objc_bool, objc_bool};
use crate::{class, msg_send, sel};

use super::enums::NSDraggingFormation;
#[cfg(feature = "foundation")]
use super::sys::NSView;
use super::sys::{
    NSDraggingItem, NSDraggingSession, NSFilePromiseProvider, NSPasteboard, NSPasteboardItem,
    NSSharingService, NSSharingServicePicker,
};

impl NSPasteboard {
    /// Returns the shared general clipboard pasteboard (`generalPasteboard`).
    #[inline]
    pub fn general_pasteboard() -> Retained<Self> {
        let cls = class!(NSPasteboard);
        // SAFETY: `+[NSPasteboard generalPasteboard]` returns the system pasteboard.
        let raw: *mut Self = unsafe { msg_send![cls, generalPasteboard] };
        // SAFETY: Retains the returned pasteboard.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSPasteboard generalPasteboard] returned NULL")
    }

    /// Returns the pasteboard registered under `name` (`pasteboardWithName:`), or `None` when no
    /// window server session is available.
    #[inline]
    pub fn with_name(name: &NSString) -> Option<Retained<Self>> {
        let cls = class!(NSPasteboard);
        // SAFETY: `+[NSPasteboard pasteboardWithName:]` accepts a valid `NSString *` and returns
        // the named pasteboard (+0) or nil.
        let raw: *mut Self = unsafe { msg_send![cls, pasteboardWithName: name.as_objc_ptr()] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Creates a private pasteboard with a unique name (`pasteboardWithUniqueName`).
    #[inline]
    pub fn with_unique_name() -> Retained<Self> {
        let cls = class!(NSPasteboard);
        // SAFETY: `+[NSPasteboard pasteboardWithUniqueName]` returns a new pasteboard.
        let raw: *mut Self = unsafe { msg_send![cls, pasteboardWithUniqueName] };
        // SAFETY: Retains the returned pasteboard.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSPasteboard pasteboardWithUniqueName] returned NULL")
    }

    /// Returns the pasteboard's monotonic change counter (`changeCount`).
    #[inline]
    pub fn change_count(&self) -> NSInteger {
        // SAFETY: `self` is a valid `NSPasteboard`.
        unsafe { msg_send![self.as_objc_ptr(), changeCount] }
    }

    /// Clears the pasteboard's contents and returns the new change count.
    #[inline]
    pub fn clear_contents(&self) -> NSInteger {
        // SAFETY: `self` is a valid `NSPasteboard`.
        unsafe { msg_send![self.as_objc_ptr(), clearContents] }
    }

    /// Returns the declared type identifiers (`NSArray<NSPasteboardType>`), if any.
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn types(&self) -> Option<Retained<NSArray>> {
        // SAFETY: `self` is a valid `NSPasteboard`.
        let raw: *mut NSArray = unsafe { msg_send![self.as_objc_ptr(), types] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the pasteboard items (`NSArray<NSPasteboardItem>`), if any.
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn pasteboard_items(&self) -> Option<Retained<NSArray>> {
        // SAFETY: `self` is a valid `NSPasteboard`.
        let raw: *mut NSArray = unsafe { msg_send![self.as_objc_ptr(), pasteboardItems] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Writes `objects` (`NSArray<id<NSPasteboardWriting>>`) to the pasteboard.
    ///
    /// # Safety
    ///
    /// Every element of `objects` must conform to `NSPasteboardWriting`.
    #[cfg(feature = "foundation")]
    #[inline]
    pub unsafe fn write_objects(&self, objects: &NSArray) -> bool {
        // SAFETY: Forwarded from caller.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), writeObjects: objects.as_ptr()] };
        from_objc_bool(ok)
    }

    /// Returns raw data for `data_type`, if present.
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn data_for_type(&self, data_type: &NSString) -> Option<Retained<NSData>> {
        // SAFETY: Both `self` and `data_type` are valid.
        let raw: *mut NSData =
            unsafe { msg_send![self.as_objc_ptr(), dataForType: data_type.as_objc_ptr()] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the string representation for `data_type`, if present.
    #[inline]
    pub fn string_for_type(&self, data_type: &NSString) -> Option<NSString> {
        // SAFETY: Both `self` and `data_type` are valid.
        let raw: *const AnyObject =
            unsafe { msg_send![self.as_objc_ptr(), stringForType: data_type.as_objc_ptr()] };
        // SAFETY: Retains the toll-free bridged `NSString *` if non-null.
        unsafe { NSString::retain_ptr(raw) }
    }

    /// Stores `data` for `data_type`, returning `true` on success.
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn set_data_for_type(&self, data: Option<&NSData>, data_type: &NSString) -> bool {
        // SAFETY: `self` and `data_type` are valid; `data` is null or valid.
        let ok: BOOL = unsafe {
            msg_send![
                self.as_objc_ptr(),
                setData: opt_ptr(data),
                forType: data_type.as_objc_ptr()
            ]
        };
        from_objc_bool(ok)
    }

    /// Stores `string` for `data_type`, returning `true` on success.
    #[inline]
    pub fn set_string_for_type(&self, string: &NSString, data_type: &NSString) -> bool {
        // SAFETY: All arguments are valid.
        let ok: BOOL = unsafe {
            msg_send![
                self.as_objc_ptr(),
                setString: string.as_objc_ptr(),
                forType: data_type.as_objc_ptr()
            ]
        };
        from_objc_bool(ok)
    }
}

impl NSPasteboardItem {
    /// Returns the item's available type identifiers (`NSArray<NSPasteboardType>`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn types(&self) -> Retained<NSArray> {
        // SAFETY: `self` is a valid `NSPasteboardItem`.
        let raw: *mut NSArray = unsafe { msg_send![self.as_objc_ptr(), types] };
        // SAFETY: Retains the returned array.
        unsafe { Retained::retain_raw(raw) }.expect("NSPasteboardItem.types returned NULL")
    }

    /// Returns raw data for `data_type`, if present.
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn data_for_type(&self, data_type: &NSString) -> Option<Retained<NSData>> {
        // SAFETY: Both `self` and `data_type` are valid.
        let raw: *mut NSData =
            unsafe { msg_send![self.as_objc_ptr(), dataForType: data_type.as_objc_ptr()] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the string value for `data_type`, if present.
    #[inline]
    pub fn string_for_type(&self, data_type: &NSString) -> Option<NSString> {
        // SAFETY: Both `self` and `data_type` are valid.
        let raw: *const AnyObject =
            unsafe { msg_send![self.as_objc_ptr(), stringForType: data_type.as_objc_ptr()] };
        // SAFETY: Retains the toll-free bridged `NSString *` if non-null.
        unsafe { NSString::retain_ptr(raw) }
    }

    /// Stores `data` for `data_type`, returning `true` on success.
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn set_data_for_type(&self, data: &NSData, data_type: &NSString) -> bool {
        // SAFETY: All arguments are valid.
        let ok: BOOL = unsafe {
            msg_send![
                self.as_objc_ptr(),
                setData: data.as_ptr(),
                forType: data_type.as_objc_ptr()
            ]
        };
        from_objc_bool(ok)
    }

    /// Stores `string` for `data_type`, returning `true` on success.
    #[inline]
    pub fn set_string_for_type(&self, string: &NSString, data_type: &NSString) -> bool {
        // SAFETY: All arguments are valid.
        let ok: BOOL = unsafe {
            msg_send![
                self.as_objc_ptr(),
                setString: string.as_objc_ptr(),
                forType: data_type.as_objc_ptr()
            ]
        };
        from_objc_bool(ok)
    }
}

impl NSDraggingItem {
    /// Creates a dragging item backed by `writer` (`id<NSPasteboardWriting>`).
    ///
    /// # Safety
    ///
    /// `writer` must conform to `NSPasteboardWriting`.
    #[inline]
    pub unsafe fn with_pasteboard_writer(writer: &AnyObject) -> Retained<Self> {
        let cls = class!(NSDraggingItem);
        // SAFETY: `alloc` + `initWithPasteboardWriter:` returns a `+1` instance.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithPasteboardWriter: ptr::from_ref(writer)]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }
            .expect("NSDraggingItem.initWithPasteboardWriter: failed")
    }

    /// Sets the dragging frame and optional image `contents`.
    ///
    /// # Safety
    ///
    /// `contents`, if `Some`, must be an `NSImage` or object accepted by AppKit's
    /// dragging preview machinery.
    #[inline]
    pub unsafe fn set_dragging_frame(&self, frame: NSRect, contents: Option<&AnyObject>) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setDraggingFrame: frame,
                contents: opt_ptr(contents)
            ];
        }
    }
}

impl NSDraggingSession {
    /// Sets the visual formation for dragged items (`setDraggingFormation:`).
    #[inline]
    pub fn set_dragging_formation(&self, formation: NSDraggingFormation) {
        // SAFETY: `self` is a valid `NSDraggingSession`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setDraggingFormation: formation];
        }
    }

    /// Sets whether cancelled drags animate back to their origin.
    #[inline]
    pub fn set_animates_to_starting_positions_on_cancel_or_fail(&self, animates: bool) {
        // SAFETY: `self` is a valid `NSDraggingSession`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setAnimatesToStartingPositionsOnCancelOrFail: objc_bool(animates)
            ];
        }
    }
}

impl NSFilePromiseProvider {
    /// Creates a file-promise provider for UTI `file_type` and `delegate`.
    ///
    /// # Safety
    ///
    /// `delegate` must conform to `NSFilePromiseProviderDelegate` with ABI-matching
    /// callbacks. `NSFilePromiseProvider` holds `delegate` weakly.
    #[inline]
    pub unsafe fn with_file_type_delegate(
        file_type: &NSString,
        delegate: &AnyObject,
    ) -> Retained<Self> {
        let cls = class!(NSFilePromiseProvider);
        // SAFETY: `alloc` + `initWithFileType:delegate:` returns a `+1` instance.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![
                alloc,
                initWithFileType: file_type.as_objc_ptr(),
                delegate: ptr::from_ref(delegate)
            ]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }
            .expect("NSFilePromiseProvider.initWithFileType:delegate: failed")
    }

    /// Sets (or clears when `None`) the strongly retained `userInfo` object.
    ///
    /// # Safety
    ///
    /// Callers reading `userInfo` back must match its actual Objective-C class.
    #[inline]
    pub unsafe fn set_user_info(&self, user_info: Option<&AnyObject>) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setUserInfo: opt_ptr(user_info)];
        }
    }
}

impl NSSharingService {
    /// Returns the localized service title (`title`).
    #[inline]
    pub fn title(&self) -> NSString {
        // SAFETY: `self` is a valid `NSSharingService`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), title] };
        // SAFETY: Retains the toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }.expect("NSSharingService.title returned NULL")
    }
}

impl NSSharingServicePicker {
    /// Creates a sharing-service picker for `items` (`NSArray<id>`).
    ///
    /// # Safety
    ///
    /// Every element of `items` must be an object supported by `NSSharingServicePicker`
    /// (such as `NSString`, `NSURL`, or `NSImage`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub unsafe fn with_items(items: &NSArray) -> Retained<Self> {
        let cls = class!(NSSharingServicePicker);
        // SAFETY: `alloc` + `initWithItems:` returns a `+1` instance.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithItems: items.as_ptr()]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }
            .expect("NSSharingServicePicker.initWithItems: failed")
    }

    /// Sets (or clears when `None`) the picker's delegate (`setDelegate:`).
    ///
    /// # Safety
    ///
    /// `delegate`, if `Some`, must conform to `NSSharingServicePickerDelegate`.
    /// AppKit stores `delegate` weakly.
    #[inline]
    pub unsafe fn set_delegate(&self, delegate: Option<&AnyObject>) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setDelegate: opt_ptr(delegate)];
        }
    }

    /// Displays the picker popover anchored to `rect` in `view`.
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn show_relative_to_rect(&self, rect: NSRect, view: &NSView, preferred_edge: NSRectEdge) {
        // SAFETY: Both `self` and `view` are valid.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                showRelativeToRect: rect,
                ofView: view.as_ptr(),
                preferredEdge: preferred_edge
            ];
        }
    }

    /// Closes an open picker popover (macOS 13+).
    ///
    /// Returns `true` if `-[NSSharingServicePicker close]` is supported.
    #[inline]
    pub fn close(&self) -> bool {
        let obj = self.as_objc_ptr();
        // SAFETY: `self` is a valid `NSSharingServicePicker`.
        if !unsafe { responds_to(obj, sel!(close)) } {
            return false;
        }
        // SAFETY: Verified above that `obj` responds to `close`.
        unsafe {
            let (): () = msg_send![obj, close];
        }
        true
    }
}

#[cfg(feature = "foundation")]
impl NSAttributedString {
    /// Decodes RTF `data` into an `NSAttributedString` (`initWithRTF:documentAttributes:`).
    #[inline]
    pub fn with_rtf(data: &NSData) -> Option<Retained<Self>> {
        let cls = class!(NSAttributedString);
        let null_dict: *mut *mut NSDictionary = ptr::null_mut();
        // SAFETY: `alloc` + `initWithRTF:documentAttributes:` returns `+1` or null.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithRTF: data.as_ptr(), documentAttributes: null_dict]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family when non-null.
        unsafe { Retained::from_retained(raw) }
    }

    /// Decodes HTML `data` into an `NSAttributedString` (`initWithHTML:documentAttributes:`).
    ///
    /// # Safety
    ///
    /// Must be called on the macOS main thread (AppKit's HTML importer runs on
    /// the main thread).
    #[inline]
    pub unsafe fn with_html(data: &NSData) -> Option<Retained<Self>> {
        let cls = class!(NSAttributedString);
        let null_dict: *mut *mut NSDictionary = ptr::null_mut();
        // SAFETY: `alloc` + `initWithHTML:documentAttributes:` returns `+1` or null.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithHTML: data.as_ptr(), documentAttributes: null_dict]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family when non-null.
        unsafe { Retained::from_retained(raw) }
    }

    /// Serializes `range` using AppKit document `attributes`
    /// (`dataFromRange:documentAttributes:error:`).
    ///
    /// # Safety
    ///
    /// `range` must lie within `0..=self.length()`, and `attributes` keys/values
    /// must match AppKit's `NSAttributedStringDocumentAttributeKey` contract.
    #[inline]
    pub unsafe fn data_from_range(
        &self,
        range: NSRange,
        attributes: &NSDictionary,
    ) -> FoundationResult<Retained<NSData>> {
        let mut err: *mut NSError = ptr::null_mut();
        // SAFETY: Forwarded from caller; returns an autoreleased `NSData *` or null.
        let raw: *mut NSData = unsafe {
            msg_send![
                self.as_objc_ptr(),
                dataFromRange: range,
                documentAttributes: attributes.as_ptr(),
                error: &raw mut err
            ]
        };
        // SAFETY: `raw` is null or a valid autoreleased `NSData *`.
        if let Some(data) = unsafe { Retained::retain_raw(raw) } {
            Ok(data)
        } else {
            // SAFETY: `err` is null or a valid autoreleased `NSError *`.
            Err(unsafe { Retained::retain_raw(err) })
        }
    }
}
