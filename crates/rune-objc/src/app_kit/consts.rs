//! Numeric constants and numeric framework globals for `AppKit`.

#![allow(non_upper_case_globals)]

use crate::runtime::CGFloat;

use super::enums::NSWindowButton;
use super::types::{NSAppKitVersion, NSControlStateValue, NSFontWeight, NSModalResponse};

/// AppKit version constant for macOS 10.12 (`NSAppKitVersionNumber10_12`).
pub const NSAppKitVersionNumber10_12: NSAppKitVersion = 1504.0;

/// Off control state (`NSControlStateValueOff`).
pub const NSControlStateValueOff: NSControlStateValue = 0;

/// On control state (`NSControlStateValueOn`).
pub const NSControlStateValueOn: NSControlStateValue = 1;

/// Modal cancel response (`NSModalResponseCancel`).
pub const NSModalResponseCancel: NSModalResponse = 0;

/// Modal OK response (`NSModalResponseOK`).
pub const NSModalResponseOK: NSModalResponse = 1;

/// Variable-width status-bar item sentinel (`NSVariableStatusItemLength`).
pub const NSVariableStatusItemLength: CGFloat = -1.0;

/// Legacy full-screen standard window button identifier
/// (`NSWindowFullScreenButton`; deprecated by AppKit in favor of
/// [`NSWindowButton::ZoomButton`]).
pub const NSWindowFullScreenButton: NSWindowButton = NSWindowButton(7);

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {
    /// Current runtime AppKit framework version (`NSAppKitVersionNumber`).
    pub static NSAppKitVersionNumber: NSAppKitVersion;

    /// Regular system font weight (`NSFontWeightRegular`).
    pub static NSFontWeightRegular: NSFontWeight;
}
