#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

//! Cross-platform clipboard, drag-and-drop payload codecs, and bounded OS byte transport for Rune.
//!
//! Seat, window, gesture, and runtime ownership remain in the host (`rune`), which registers narrow
//! platform callbacks where OS transport needs window-owned devices (focused Wayland
//! `wl_data_device`, Android JNI clipboard bridge, macOS `NSView`, Windows `HWND` drop-target
//! muting, and `wasm32` browser file handles).

// Ignore closed-pipe stderr errors (EPIPE / ERROR_NO_DATA) so runtime diagnostics never panic.
#[allow(unused_macros)]
macro_rules! eprintln {
    ($($arg:tt)*) => { ::rune_core::eprintln_lossy!($($arg)*) };
}

pub mod clipboard;
pub mod drag_out;
pub mod file_handle;
#[doc(hidden)]
pub mod pipe;
#[doc(hidden)]
pub mod pipe_write;

pub use clipboard::{
    ClipboardChange, ClipboardContent, ClipboardHandoffOutcome, ClipboardImage, ClipboardOffer,
    ClipboardOfferToken, ClipboardOwner, ClipboardSubscription, ClipboardWrite, CopyError,
    CopyImageError, SecretCopy, SecretState, WebFile,
};
pub use drag_out::{
    DragDataError, DragImage, DragImageEl, DragItem, DragOperation, DragOperations, DragOutcome,
    LazyDragData,
    PromisedFile,
};
pub use file_handle::{FileHandle, FileHandleProvider};
