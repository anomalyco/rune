//! iOS software-keyboard and IME bridge (`UITextInput`, one input session per target).
//!
//! - `traits`: maps Rune `InputMode`, `single_line`, `secure`, and `ImePurpose` to UIKit
//!   `UITextInputTraits`.
//! - `doc`: synchronous shadow copy of the active target's text, selection, and marked text
//!   for UIKit queries and edits (`insertText:`, `deleteBackward`, `setMarkedText:selectedRange:`,
//!   `unmarkText`, `replaceRange:withText:`, `setSelectedTextRange:`).
//! - `session`: per-target input-session state machine with globally unique session ids and
//!   deferred trait reload after composition.
//! - `input`: iOS-only hidden `RuneTextInput` (`UIView` conforming to `UITextInput`, `UIKeyInput`,
//!   `UITextInputTraits`) plus `RuneTextPosition` and `RuneTextRange`.

pub(crate) mod doc;
#[cfg(target_os = "ios")]
pub(crate) mod input;
pub(crate) mod session;
pub(crate) mod traits;

#[cfg(test)]
mod tests;