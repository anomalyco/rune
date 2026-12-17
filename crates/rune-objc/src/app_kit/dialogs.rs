//! Objective-C wrappers for [`NSAlert`], [`NSSavePanel`], and [`NSOpenPanel`].

use crate::cf::NSString;
#[cfg(feature = "foundation")]
use crate::foundation::{NSArray, NSURL};
use crate::macros::{opt_ns_str, opt_ptr};
use crate::retained::Retained;
use crate::runtime::{AnyObject, objc_bool};
use crate::{class, msg_send};

use super::enums::NSAlertStyle;
use super::sys::{NSAlert, NSButton, NSOpenPanel, NSSavePanel, NSView, NSWindow};
use super::types::{NSModalResponse, NSSavePanelCompletion};

impl NSAlert {
    /// Allocates and initializes a new `NSAlert` (`+[NSAlert new]`).
    ///
    /// # Safety
    ///
    /// Must be called on the macOS main thread (AppKit requirement).
    #[inline]
    pub unsafe fn new() -> Retained<Self> {
        let cls = class!(NSAlert);
        // SAFETY: Caller guarantees the macOS main thread; `+new` returns a `+1` instance.
        let raw: *mut Self = unsafe { msg_send![cls, new] };
        // SAFETY: `raw` is `+1` retained per the `new` method family.
        unsafe { Retained::from_retained(raw) }.expect("+[NSAlert new] returned NULL")
    }

    /// Sets the alert's severity style (`setAlertStyle:`).
    #[inline]
    pub fn set_alert_style(&self, style: NSAlertStyle) {
        // SAFETY: `self` is a valid `NSAlert`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setAlertStyle: style];
        }
    }

    /// Sets the alert's primary message text (`setMessageText:`).
    #[inline]
    pub fn set_message_text(&self, text: &NSString) {
        // SAFETY: Both `self` and `text` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setMessageText: text.as_objc_ptr()];
        }
    }

    /// Sets the alert's secondary informative text (`setInformativeText:`).
    #[inline]
    pub fn set_informative_text(&self, text: &NSString) {
        // SAFETY: Both `self` and `text` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setInformativeText: text.as_objc_ptr()];
        }
    }

    /// Appends a button titled `title` and returns it (`addButtonWithTitle:`).
    #[inline]
    pub fn add_button_with_title(&self, title: &NSString) -> Retained<NSButton> {
        // SAFETY: Both `self` and `title` are valid.
        let raw: *mut NSButton =
            unsafe { msg_send![self.as_objc_ptr(), addButtonWithTitle: title.as_objc_ptr()] };
        // SAFETY: Retains the returned button.
        unsafe { Retained::retain_raw(raw) }.expect("NSAlert.addButtonWithTitle: returned NULL")
    }

    /// Runs the alert as an application-modal dialog and returns its response code.
    #[inline]
    pub fn run_modal(&self) -> NSModalResponse {
        // SAFETY: `self` is a valid `NSAlert`.
        unsafe { msg_send![self.as_objc_ptr(), runModal] }
    }
}

impl NSSavePanel {
    /// Creates a new `NSSavePanel` (`+[NSSavePanel savePanel]`).
    ///
    /// # Safety
    ///
    /// Must be called on the macOS main thread (AppKit requirement).
    #[inline]
    pub unsafe fn save_panel() -> Retained<Self> {
        let cls = class!(NSSavePanel);
        // SAFETY: `+[NSSavePanel savePanel]` returns a non-null autoreleased panel.
        let raw: *mut Self = unsafe { msg_send![cls, savePanel] };
        // SAFETY: Retains the returned panel.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSSavePanel savePanel] returned NULL")
    }

    /// Sets (or clears when `None`) the panel title.
    #[inline]
    pub fn set_title(&self, title: Option<&NSString>) {
        // SAFETY: `self` is valid; `title` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setTitle: opt_ns_str(title)];
        }
    }

    /// Sets (or clears when `None`) the default confirmation button label.
    #[inline]
    pub fn set_prompt(&self, prompt: Option<&NSString>) {
        // SAFETY: `self` is valid; `prompt` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setPrompt: opt_ns_str(prompt)];
        }
    }

    /// Sets (or clears when `None`) the explanatory message above the file list.
    #[inline]
    pub fn set_message(&self, message: Option<&NSString>) {
        // SAFETY: `self` is valid; `message` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setMessage: opt_ns_str(message)];
        }
    }

    /// Sets the initial filename in the Save field.
    #[inline]
    pub fn set_name_field_string_value(&self, value: &NSString) {
        // SAFETY: Both `self` and `value` are valid.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), setNameFieldStringValue: value.as_objc_ptr()];
        }
    }

    /// Sets the initial directory URL (`setDirectoryURL:`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn set_directory_url(&self, url: Option<&NSURL>) {
        // SAFETY: `self` is valid; `url` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setDirectoryURL: opt_ptr(url)];
        }
    }

    /// Returns the chosen file URL, if any (`URL`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn url(&self) -> Option<Retained<NSURL>> {
        // SAFETY: `self` is a valid `NSSavePanel`.
        let raw: *mut NSURL = unsafe { msg_send![self.as_objc_ptr(), URL] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Sets whether the user can create new directories.
    #[inline]
    pub fn set_can_create_directories(&self, can_create: bool) {
        // SAFETY: `self` is a valid `NSSavePanel`.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), setCanCreateDirectories: objc_bool(can_create)];
        }
    }

    /// Sets whether arbitrary file extensions are permitted.
    #[inline]
    pub fn set_allows_other_file_types(&self, allows: bool) {
        // SAFETY: `self` is a valid `NSSavePanel`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setAllowsOtherFileTypes: objc_bool(allows)];
        }
    }

    /// Sets the allowed filename extensions / UTIs (`NSArray<NSString>`).
    ///
    /// # Safety
    ///
    /// If `types` is `Some`, every element must be a valid `NSString`.
    #[cfg(feature = "foundation")]
    #[inline]
    pub unsafe fn set_allowed_file_types(&self, types: Option<&NSArray>) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setAllowedFileTypes: opt_ptr(types)];
        }
    }

    /// Sets (or clears when `None`) the custom accessory view.
    #[inline]
    pub fn set_accessory_view(&self, view: Option<&NSView>) {
        // SAFETY: `self` is valid; `view` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setAccessoryView: opt_ptr(view)];
        }
    }

    /// Presents the panel modelessly and calls `handler` on dismissal.
    ///
    /// # Safety
    ///
    /// AppKit copies `handler` and invokes it asynchronously on the main thread
    /// when the panel closes; captured state must be `'static`.
    #[inline]
    pub unsafe fn begin_with_completion_handler(&self, handler: &NSSavePanelCompletion) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), beginWithCompletionHandler: handler.as_ptr()];
        }
    }

    /// Presents the panel as a sheet attached to `window` and calls `handler` on dismissal.
    ///
    /// # Safety
    ///
    /// AppKit copies `handler` and invokes it asynchronously on the main thread
    /// when the sheet closes; captured state must be `'static`.
    #[inline]
    pub unsafe fn begin_sheet_modal_for_window(
        &self,
        window: &NSWindow,
        handler: &NSSavePanelCompletion,
    ) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                beginSheetModalForWindow: window.as_ptr(),
                completionHandler: handler.as_ptr()
            ];
        }
    }

    /// Cancels an open panel (`cancel:`).
    #[inline]
    pub fn cancel(&self, sender: Option<&AnyObject>) {
        // SAFETY: `self` is valid; `sender` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), cancel: opt_ptr(sender)];
        }
    }
}

impl NSOpenPanel {
    /// Creates a new `NSOpenPanel` (`+[NSOpenPanel openPanel]`).
    ///
    /// # Safety
    ///
    /// Must be called on the macOS main thread (AppKit requirement).
    #[inline]
    pub unsafe fn open_panel() -> Retained<Self> {
        let cls = class!(NSOpenPanel);
        // SAFETY: `+[NSOpenPanel openPanel]` returns a non-null autoreleased panel.
        let raw: *mut Self = unsafe { msg_send![cls, openPanel] };
        // SAFETY: Retains the returned panel.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSOpenPanel openPanel] returned NULL")
    }

    /// Returns the selected URLs (`NSArray<NSURL>`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn urls(&self) -> Retained<NSArray> {
        // SAFETY: `self` is a valid `NSOpenPanel`.
        let raw: *mut NSArray = unsafe { msg_send![self.as_objc_ptr(), URLs] };
        // SAFETY: Retains the returned array.
        unsafe { Retained::retain_raw(raw) }.expect("NSOpenPanel.URLs returned NULL")
    }

    /// Sets whether the user can select files.
    #[inline]
    pub fn set_can_choose_files(&self, can_choose: bool) {
        // SAFETY: `self` is a valid `NSOpenPanel`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setCanChooseFiles: objc_bool(can_choose)];
        }
    }

    /// Sets whether the user can select directories.
    #[inline]
    pub fn set_can_choose_directories(&self, can_choose: bool) {
        // SAFETY: `self` is a valid `NSOpenPanel`.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), setCanChooseDirectories: objc_bool(can_choose)];
        }
    }

    /// Sets whether the user can select multiple items.
    #[inline]
    pub fn set_allows_multiple_selection(&self, allows: bool) {
        // SAFETY: `self` is a valid `NSOpenPanel`.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), setAllowsMultipleSelection: objc_bool(allows)];
        }
    }

    /// Sets whether the panel's accessory view is initially disclosed.
    #[inline]
    pub fn set_accessory_view_disclosed(&self, disclosed: bool) {
        // SAFETY: `self` is a valid `NSOpenPanel`.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), setAccessoryViewDisclosed: objc_bool(disclosed)];
        }
    }
}
