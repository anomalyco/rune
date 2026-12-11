//! Resolves platform-independent [`UiKeyInput`] values to real UIKit `NSString` instances,
//! using UIKit's exported `UIKeyInput*` `NSString * const` symbols for named special keys.

#![allow(unsafe_code)]

use objc2::rc::Retained;
use objc2_foundation::NSString;

use super::{UiKeyInput, UiKeyInputSpecial};

#[link(name = "UIKit", kind = "framework")]
unsafe extern "C" {
    // SAFETY: immutable, non-null global `NSString * const` constants exported by UIKit
    // (iOS 7.0–15.0; Rune targets iOS 15.0+).
    static UIKeyInputEscape: &'static NSString;
    static UIKeyInputUpArrow: &'static NSString;
    static UIKeyInputDownArrow: &'static NSString;
    static UIKeyInputLeftArrow: &'static NSString;
    static UIKeyInputRightArrow: &'static NSString;
    static UIKeyInputPageUp: &'static NSString;
    static UIKeyInputPageDown: &'static NSString;
    static UIKeyInputHome: &'static NSString;
    static UIKeyInputEnd: &'static NSString;
    static UIKeyInputDelete: &'static NSString;
    static UIKeyInputF1: &'static NSString;
    static UIKeyInputF2: &'static NSString;
    static UIKeyInputF3: &'static NSString;
    static UIKeyInputF4: &'static NSString;
    static UIKeyInputF5: &'static NSString;
    static UIKeyInputF6: &'static NSString;
    static UIKeyInputF7: &'static NSString;
    static UIKeyInputF8: &'static NSString;
    static UIKeyInputF9: &'static NSString;
    static UIKeyInputF10: &'static NSString;
    static UIKeyInputF11: &'static NSString;
    static UIKeyInputF12: &'static NSString;
}

/// Owned or UIKit-exported `NSString` for `UIKeyCommand.input`.
pub(super) enum ResolvedKeyInput {
    Owned(Retained<NSString>),
    Static(&'static NSString),
}

impl ResolvedKeyInput {
    pub(super) fn as_ns_string(&self) -> &NSString {
        match self {
            Self::Owned(s) => s,
            Self::Static(s) => s,
        }
    }
}

/// Resolves `input` to either a freshly allocated literal `NSString` or UIKit's real exported
/// `UIKeyInput*` `NSString * const` symbol.
pub(super) fn resolve(input: &UiKeyInput) -> ResolvedKeyInput {
    match input {
        UiKeyInput::Literal(s) => ResolvedKeyInput::Owned(NSString::from_str(s)),
        UiKeyInput::Special(special) => {
            // SAFETY: each `UIKeyInput*` static is an immortal UIKit framework `NSString * const`
            // available on iOS 15.0+ (Rune's minimum iOS deployment target).
            let constant = unsafe {
                match special {
                    UiKeyInputSpecial::Escape => UIKeyInputEscape,
                    UiKeyInputSpecial::UpArrow => UIKeyInputUpArrow,
                    UiKeyInputSpecial::DownArrow => UIKeyInputDownArrow,
                    UiKeyInputSpecial::LeftArrow => UIKeyInputLeftArrow,
                    UiKeyInputSpecial::RightArrow => UIKeyInputRightArrow,
                    UiKeyInputSpecial::PageUp => UIKeyInputPageUp,
                    UiKeyInputSpecial::PageDown => UIKeyInputPageDown,
                    UiKeyInputSpecial::Home => UIKeyInputHome,
                    UiKeyInputSpecial::End => UIKeyInputEnd,
                    UiKeyInputSpecial::Delete => UIKeyInputDelete,
                    UiKeyInputSpecial::F1 => UIKeyInputF1,
                    UiKeyInputSpecial::F2 => UIKeyInputF2,
                    UiKeyInputSpecial::F3 => UIKeyInputF3,
                    UiKeyInputSpecial::F4 => UIKeyInputF4,
                    UiKeyInputSpecial::F5 => UIKeyInputF5,
                    UiKeyInputSpecial::F6 => UIKeyInputF6,
                    UiKeyInputSpecial::F7 => UIKeyInputF7,
                    UiKeyInputSpecial::F8 => UIKeyInputF8,
                    UiKeyInputSpecial::F9 => UIKeyInputF9,
                    UiKeyInputSpecial::F10 => UIKeyInputF10,
                    UiKeyInputSpecial::F11 => UIKeyInputF11,
                    UiKeyInputSpecial::F12 => UIKeyInputF12,
                }
            };
            ResolvedKeyInput::Static(constant)
        }
    }
}
