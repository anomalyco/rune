//! iOS software-keyboard, IME, text geometry, and undo-gesture bridge (`UITextInput`, one input
//! session per target).
//!
//! - `traits`: maps Rune `InputMode`, `single_line`, `secure`, and `ImePurpose` to UIKit
//!   `UITextInputTraits`.
//! - `doc`: synchronous shadow copy of the active target's text, selection, and marked text,
//!   plus UTF-16 <-> full-field UTF-8 byte offset conversions (`field_byte`, `offset_of`).
//! - `geometry`: per-character / caret / selection rects and point hit-testing from
//!   `RuntimeCore::focused_field_lines` (`firstRectForRange:`, `caretRectForPosition:`,
//!   `selectionRectsForRange:`, `closestPositionToPoint:`, `characterRangeAtPoint:`).
//! - `session`: per-target input-session state machine with globally unique session ids and
//!   deferred trait reload after composition.
//! - `undo`: shake-to-undo (`motionEnded:withEvent:`) and three-finger swipe/tap undo/redo
//!   gesture state machines.
//! - `input`: iOS-only hidden `RuneTextInput` (`UIView` conforming to `UITextInput`, `UIKeyInput`,
//!   `UITextInputTraits`) plus `RuneTextPosition` and `RuneTextRange`.

pub(crate) mod adaptive_glyph;
pub(crate) mod doc;
pub(crate) mod geometry;
#[cfg(target_os = "ios")]
pub(crate) mod input;
pub(crate) mod lazy_lines;
pub(crate) mod session;
pub(crate) mod traits;
pub(crate) mod undo;
pub(crate) mod writing_tools;

#[cfg(test)]
mod adaptive_glyph_tests;
#[cfg(test)]
mod autocap_tests;
#[cfg(test)]
mod autofill_tests;
#[cfg(test)]
mod geometry_tests;
#[cfg(test)]
mod lazy_lines_tests;
#[cfg(test)]
mod return_tests;
#[cfg(test)]
mod session_reuse_tests;
#[cfg(test)]
mod terminal_delete_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod undo_tests;
#[cfg(test)]
mod writing_tools_tests;