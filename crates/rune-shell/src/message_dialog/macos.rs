//! macOS native message dialogs via AppKit `NSAlert`.
//!
//! Pure style, text, key-equivalent, and modal-response mapping helpers live outside
//! `#[cfg(target_os = "macos")]` so they compile and run in unit tests on every platform.

use super::{MessageDialog, MessageKind, MessageResult};

/// `NSAlertFirstButtonReturn` (`1000` in AppKit's `NSAlert.h`).
#[doc(hidden)] pub const NS_ALERT_FIRST_BUTTON_RETURN: isize = 1000;

/// `NSAlertStyleWarning` (`0` in AppKit's `NSAlert.h`).
#[doc(hidden)] pub const NS_ALERT_STYLE_WARNING: usize = 0;
/// `NSAlertStyleInformational` (`1` in AppKit's `NSAlert.h`).
#[doc(hidden)] pub const NS_ALERT_STYLE_INFORMATIONAL: usize = 1;
/// `NSAlertStyleCritical` (`2` in AppKit's `NSAlert.h`).
#[doc(hidden)] pub const NS_ALERT_STYLE_CRITICAL: usize = 2;

/// Maps [`MessageKind`] to AppKit's raw `NSAlertStyle` value.
#[doc(hidden)] pub fn alert_style_raw(kind: MessageKind) -> usize {
    match kind {
        MessageKind::Info => NS_ALERT_STYLE_INFORMATIONAL,
        MessageKind::Warning => NS_ALERT_STYLE_WARNING,
        MessageKind::Error => NS_ALERT_STYLE_CRITICAL,
    }
}

/// Maps an `NSAlert::runModal` return code (`NSModalResponse`) to a [`MessageResult`].
///
/// AppKit assigns buttons sequential codes starting at `NSAlertFirstButtonReturn` (`1000`) in
/// the order they were added with `addButtonWithTitle:`. Any negative or out-of-range modal
/// response (`NSModalResponseStop`, `NSModalResponseAbort`, etc.) maps to
/// [`MessageResult::Dismissed`].
#[doc(hidden)] pub fn map_modal_response(response: isize, button_count: usize) -> MessageResult {
    if response < NS_ALERT_FIRST_BUTTON_RETURN {
        return MessageResult::Dismissed;
    }
    let offset = (response - NS_ALERT_FIRST_BUTTON_RETURN) as usize;
    if offset < button_count {
        MessageResult::Clicked(offset)
    } else {
        MessageResult::Dismissed
    }
}

/// Resolves the primary `messageText` and secondary `informativeText` for `NSAlert`.
///
/// macOS alerts do not display a window titlebar; if `message` is empty, `title` falls back as
/// the bold `messageText`.
#[doc(hidden)] pub fn resolve_texts(dialog: &MessageDialog) -> (String, String) {
    let primary = if !dialog.message_text().is_empty() {
        dialog.message_text().to_owned()
    } else {
        dialog.title_text().to_owned()
    };
    let informative = dialog.detail_text().unwrap_or_default().to_owned();
    (primary, informative)
}

/// Computes the explicit AppKit `keyEquivalent` to assign to button `index`, if any.
///
/// AppKit gives button `0` `"\r"` by default; if another button is the resolved default, button
/// `0` must be cleared (`""`) or assigned `"\u{1b}"` (when it is the cancel button) so Return
/// activates the intended button.
#[doc(hidden)] pub fn button_key_equivalent(
    index: usize,
    default_idx: Option<usize>,
    cancel_idx: Option<usize>,
) -> Option<&'static str> {
    if default_idx == Some(index) {
        Some("\r")
    } else if cancel_idx == Some(index) {
        Some("\u{1b}")
    } else if index == 0 && default_idx.is_some() {
        Some("")
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
#[doc(hidden)] pub mod live {
    use rune_objc::app_kit::{NSAlert, NSAlertStyle, NSApplication};
    use rune_objc::foundation::NSThread;
    use rune_objc::{NSString, autoreleasepool};

    use super::{alert_style_raw, button_key_equivalent, map_modal_response, resolve_texts};
    use crate::message_dialog::{
        MessageButtonRole, MessageDialog, MessageResult, resolve_cancel_button_index,
        resolve_default_button_index,
    };

    #[doc(hidden)] pub fn is_supported() -> bool {
        NSThread::is_main_thread()
    }

    #[doc(hidden)] pub fn show(dialog: &MessageDialog) -> MessageResult {
        if !NSThread::is_main_thread() {
            return MessageResult::Unsupported;
        }

        autoreleasepool(|| {
            // Ensure AppKit's shared application exists so NSAlert::runModal works even before
            // App::run creates a window or event loop.
            // SAFETY: Verified above that we are running on the macOS main thread.
            let _app = unsafe { NSApplication::shared_application() };

            // SAFETY: Verified above that we are running on the macOS main thread.
            let alert = unsafe { NSAlert::new() };
            alert.set_alert_style(NSAlertStyle(alert_style_raw(dialog.message_kind())));

            let (primary, informative) = resolve_texts(dialog);
            alert.set_message_text(&NSString::from_str(&primary));
            if !informative.is_empty() {
                alert.set_informative_text(&NSString::from_str(&informative));
            }

            let buttons = dialog.effective_buttons();
            let default_idx = resolve_default_button_index(&buttons);
            let cancel_idx = resolve_cancel_button_index(&buttons);

            for (index, button) in buttons.iter().enumerate() {
                let ns_button = alert.add_button_with_title(&NSString::from_str(button.label()));
                if let Some(key) = button_key_equivalent(index, default_idx, cancel_idx) {
                    ns_button.set_key_equivalent(&NSString::from_str(key));
                }
                if button.role() == MessageButtonRole::Destructive {
                    let _ = ns_button.set_has_destructive_action(true);
                }
            }

            let response = alert.run_modal();
            map_modal_response(response, buttons.len())
        })
    }
}
