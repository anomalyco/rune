//! Native modal message dialogs for questions and fatal notices shown before a window exists or
//! while the app is quitting.
//!
//! Unlike in-window overlays such as `rune-kit`'s `Dialog`, [`MessageDialog`] talks directly to
//! the operating system so an app can present a blocking system-styled alert before `App::run`
//! opens a window, when startup fails early, or during `on_close` / `on_quit` confirmation:
//!
//! - **macOS**: AppKit `NSAlert` (`setMessageText:`, `setInformativeText:`, `setAlertStyle:`,
//!   `addButtonWithTitle:`, `runModal`), calling `NSApplication.sharedApplication` first so it
//!   works before any window exists. Must be invoked on the main thread; returns
//!   [`MessageResult::Unsupported`] if called off the main thread.
//! - **Windows**: Win32 `TaskDialogIndirect` loaded dynamically from `comctl32.dll` (via
//!   `LOAD_LIBRARY_SEARCH_SYSTEM32`) so binaries without a Common Controls v6 manifest still
//!   launch cleanly and fall back automatically to `MessageBoxW`.
//! - **Linux**: `zenity` with `kdialog` fallback when a graphical session (`DISPLAY` or
//!   `WAYLAND_DISPLAY`) is present; returns [`MessageResult::Unsupported`] when headless or when
//!   neither helper is installed (never panics).
//! - **Web, Android, iOS, and headless runs**: safe no-op returning
//!   [`MessageResult::Unsupported`] (`MessageDialog::show` returns `None`).
//!
//! Verification status: builder defaults, button role resolution, headless handling, Windows
//! `TASKDIALOGCONFIG` / `MessageBoxW` mapping, macOS `NSAlert` response mapping, and Linux
//! `zenity` / `kdialog` argument and exit-code parsing are covered by unit tests. Live native
//! dialog UI on macOS, Windows, and Linux desktops was not clicked interactively.

#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[doc(hidden)] pub mod linux;
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[doc(hidden)] pub mod macos;
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[doc(hidden)] pub mod windows;

/// Severity and system icon shown by a [`MessageDialog`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MessageKind {
    /// Informational notice (default).
    #[default]
    Info,
    /// Caution or confirmation before an important action.
    Warning,
    /// Critical failure or error condition.
    Error,
}

/// Semantic role of a [`MessageButton`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MessageButtonRole {
    /// Standard action button.
    #[default]
    Normal,
    /// Primary / default action button activated by Enter / Return.
    Default,
    /// Cancel / dismiss button activated by Escape or closing the dialog.
    Cancel,
    /// Destructive action button (styled as destructive on macOS 11+ via
    /// `NSButton::setHasDestructiveAction`).
    Destructive,
}

/// A button shown in a [`MessageDialog`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MessageButton {
    #[doc(hidden)] pub label: String,
    #[doc(hidden)] pub role: MessageButtonRole,
}

impl MessageButton {
    /// Creates a standard action button with `label`.
    pub fn new(label: impl Into<String>) -> Self {
        Self { label: label.into(), role: MessageButtonRole::Normal }
    }

    /// Creates a primary / default action button activated by Enter / Return.
    pub fn default_action(label: impl Into<String>) -> Self {
        Self { label: label.into(), role: MessageButtonRole::Default }
    }

    /// Creates a cancel button activated by Escape or dismissing the dialog.
    pub fn cancel(label: impl Into<String>) -> Self {
        Self { label: label.into(), role: MessageButtonRole::Cancel }
    }

    /// Creates a destructive action button (for example `"Quit Anyway"` or `"Delete"`).
    pub fn destructive(label: impl Into<String>) -> Self {
        Self { label: label.into(), role: MessageButtonRole::Destructive }
    }

    /// Overrides the button's semantic [`MessageButtonRole`].
    pub fn with_role(mut self, role: MessageButtonRole) -> Self {
        self.role = role;
        self
    }

    /// The button's visible text label.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// The button's semantic role.
    pub fn role(&self) -> MessageButtonRole {
        self.role
    }
}

impl From<&str> for MessageButton {
    fn from(label: &str) -> Self {
        Self::new(label)
    }
}

impl From<String> for MessageButton {
    fn from(label: String) -> Self {
        Self::new(label)
    }
}

/// Outcome of presenting a [`MessageDialog`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MessageResult {
    /// The user clicked the button at this 0-based index into
    /// [`MessageDialog::effective_buttons`].
    Clicked(usize),
    /// The dialog was shown and dismissed without selecting a button (or closed when no button had
    /// [`MessageButtonRole::Cancel`]).
    Dismissed,
    /// No native message dialog could be shown on this platform or environment (for example
    /// headless mode, Web, Android, iOS, off-main-thread macOS, or Linux without `zenity` /
    /// `kdialog`). Apps can fall back to an in-window dialog when this is returned.
    Unsupported,
}

impl MessageResult {
    /// Returns the clicked button index, or `None` if dismissed or unsupported.
    pub fn clicked(self) -> Option<usize> {
        match self {
            Self::Clicked(index) => Some(index),
            Self::Dismissed | Self::Unsupported => None,
        }
    }

    /// Returns `true` if the dialog was dismissed without selecting a button.
    pub fn is_dismissed(self) -> bool {
        matches!(self, Self::Dismissed)
    }

    /// Returns `true` if a native dialog was presented (either clicked or dismissed).
    pub fn is_supported(self) -> bool {
        !matches!(self, Self::Unsupported)
    }
}

/// Builder for a blocking, platform-native modal message dialog.
///
/// Works before any Rune window exists, on early startup errors, and during `on_close` /
/// `on_quit` shutdown hooks. When no buttons are configured, a single default `"OK"` button is
/// presented.
///
/// ```no_run
/// use rune::{MessageButton, MessageDialog};
///
/// let answer = MessageDialog::warning("Quit with running tasks?")
///     .title("Confirm Quit")
///     .detail("Background uploads will be cancelled if you quit now.")
///     .button(MessageButton::destructive("Quit"))
///     .button(MessageButton::cancel("Cancel"))
///     .show();
/// if answer == Some(0) {
///     // Proceed with quit.
/// }
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MessageDialog {
    #[doc(hidden)] pub title: String,
    #[doc(hidden)] pub message: String,
    #[doc(hidden)] pub detail: Option<String>,
    #[doc(hidden)] pub kind: MessageKind,
    #[doc(hidden)] pub buttons: Vec<MessageButton>,
}

impl MessageDialog {
    /// Creates an informational dialog with the primary `message`.
    pub fn new(message: impl Into<String>) -> Self {
        Self::info(message)
    }

    /// Creates an informational dialog ([`MessageKind::Info`]).
    pub fn info(message: impl Into<String>) -> Self {
        Self {
            title: String::new(),
            message: message.into(),
            detail: None,
            kind: MessageKind::Info,
            buttons: Vec::new(),
        }
    }

    /// Creates a warning dialog ([`MessageKind::Warning`]).
    pub fn warning(message: impl Into<String>) -> Self {
        Self::info(message).kind(MessageKind::Warning)
    }

    /// Creates an error dialog ([`MessageKind::Error`]).
    pub fn error(message: impl Into<String>) -> Self {
        Self::info(message).kind(MessageKind::Error)
    }

    /// Sets the dialog window title (shown in the titlebar on Windows and Linux, and used as a
    /// fallback heading on macOS if `message` is empty).
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// Sets the primary message heading.
    pub fn message(mut self, message: impl Into<String>) -> Self {
        self.message = message.into();
        self
    }

    /// Sets optional secondary explanatory text shown below the primary message.
    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        let text = detail.into();
        self.detail = if text.is_empty() { None } else { Some(text) };
        self
    }

    /// Sets the dialog severity ([`MessageKind`]).
    pub fn kind(mut self, kind: MessageKind) -> Self {
        self.kind = kind;
        self
    }

    /// Appends one button to the dialog.
    pub fn button(mut self, button: impl Into<MessageButton>) -> Self {
        self.buttons.push(button.into());
        self
    }

    /// Appends multiple buttons to the dialog.
    pub fn buttons<I, B>(mut self, buttons: I) -> Self
    where
        I: IntoIterator<Item = B>,
        B: Into<MessageButton>,
    {
        self.buttons.extend(buttons.into_iter().map(Into::into));
        self
    }

    /// Convenience helper that appends a primary default button and a cancel button.
    pub fn ok_cancel(
        self,
        ok_label: impl Into<String>,
        cancel_label: impl Into<String>,
    ) -> Self {
        self.button(MessageButton::default_action(ok_label))
            .button(MessageButton::cancel(cancel_label))
    }

    /// Configured window title (empty if unset).
    pub fn title_text(&self) -> &str {
        &self.title
    }

    /// Configured primary message text.
    pub fn message_text(&self) -> &str {
        &self.message
    }

    /// Configured secondary detail text, if any.
    pub fn detail_text(&self) -> Option<&str> {
        self.detail.as_deref()
    }

    /// Configured severity kind.
    pub fn message_kind(&self) -> MessageKind {
        self.kind
    }

    /// Explicitly configured buttons (may be empty before [`Self::effective_buttons`] applies the
    /// default `"OK"` button).
    pub fn button_list(&self) -> &[MessageButton] {
        &self.buttons
    }

    /// Returns the buttons that will be presented, defaulting to a single `"OK"` default button
    /// when no buttons were added.
    pub fn effective_buttons(&self) -> Vec<MessageButton> {
        if self.buttons.is_empty() {
            vec![MessageButton::default_action("OK")]
        } else {
            self.buttons.clone()
        }
    }

    /// Resolves the 0-based index of the default button in [`Self::effective_buttons`]:
    ///
    /// 1. The first button with [`MessageButtonRole::Default`].
    /// 2. Otherwise the first button with [`MessageButtonRole::Normal`].
    /// 3. Otherwise the first button with [`MessageButtonRole::Cancel`] (avoiding accidental Enter
    ///    activation of a destructive button unless it was explicitly marked `Default`).
    /// 4. Otherwise `0`.
    pub fn default_button_index(&self) -> Option<usize> {
        let buttons = self.effective_buttons();
        resolve_default_button_index(&buttons)
    }

    /// Resolves the 0-based index of the first button with [`MessageButtonRole::Cancel`] in
    /// [`Self::effective_buttons`], if any.
    pub fn cancel_button_index(&self) -> Option<usize> {
        let buttons = self.effective_buttons();
        resolve_cancel_button_index(&buttons)
    }

    /// Reports whether native message dialogs are available in the current environment.
    ///
    /// Always returns `false` in headless/test runs and on Web, Android, and iOS.
    pub fn is_supported() -> bool {
        if headless() {
            return false;
        }
        system::is_supported()
    }

    /// Presents the native modal message dialog and returns the full [`MessageResult`], letting
    /// callers distinguish user dismissal ([`MessageResult::Dismissed`]) from an unavailable
    /// platform backend ([`MessageResult::Unsupported`]).
    ///
    /// In headless runs and tests this never spawns OS UI and returns
    /// [`MessageResult::Unsupported`].
    pub fn try_show(&self) -> MessageResult {
        if headless() || crate::compose::offscreen_dialogs_suppressed() {
            return MessageResult::Unsupported;
        }
        system::show(self)
    }

    /// Presents the native modal message dialog and returns the 0-based index of the clicked
    /// button, or `None` if dismissed or unsupported.
    ///
    /// In headless runs and tests this never spawns OS UI and returns `None`.
    pub fn show(&self) -> Option<usize> {
        self.try_show().clicked()
    }
}

#[doc(hidden)] pub fn resolve_default_button_index(buttons: &[MessageButton]) -> Option<usize> {
    if buttons.is_empty() {
        return None;
    }
    buttons
        .iter()
        .position(|b| b.role() == MessageButtonRole::Default)
        .or_else(|| buttons.iter().position(|b| b.role() == MessageButtonRole::Normal))
        .or_else(|| buttons.iter().position(|b| b.role() == MessageButtonRole::Cancel))
        .or(Some(0))
}

#[doc(hidden)] pub fn resolve_cancel_button_index(buttons: &[MessageButton]) -> Option<usize> {
    buttons.iter().position(|b| b.role() == MessageButtonRole::Cancel)
}

#[cfg(any(test, feature = "test-hooks", target_os = "windows", target_os = "linux"))]
#[doc(hidden)] pub fn combined_body(message: &str, detail: Option<&str>) -> String {
    match (message.is_empty(), detail.filter(|d| !d.is_empty())) {
        (false, Some(detail)) => [message, "\n\n", detail].concat(),
        (false, None) => message.to_owned(),
        (true, Some(detail)) => detail.to_owned(),
        (true, None) => String::new(),
    }
}

#[doc(hidden)] pub fn headless() -> bool {
    cfg!(any(test, feature = "test-hooks"))
        || crate::credentials::headless_runtime_noted()
        || crate::app::headless_run().is_some()
        || crate::app::is_headless()
}

#[cfg(target_os = "macos")]
use macos::live as system;
#[cfg(target_os = "windows")]
use windows::live as system;
#[cfg(target_os = "linux")]
use linux::live as system;

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
#[doc(hidden)] pub mod system {
    use super::{MessageDialog, MessageResult};

    #[doc(hidden)] pub fn is_supported() -> bool {
        false
    }

    #[doc(hidden)] pub fn show(_dialog: &MessageDialog) -> MessageResult {
        MessageResult::Unsupported
    }
}
