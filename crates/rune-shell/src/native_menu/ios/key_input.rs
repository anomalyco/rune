//! Resolves platform-independent [`UiKeyInput`] values to real UIKit `NSString` instances,
//! using UIKit's exported `UIKeyInput*` `NSString * const` symbols for named special keys.

#![allow(unsafe_code)]

use rune_objc::{AnyObject, NSString};

use super::{UiKeyInput, UiKeyInputSpecial};

#[link(name = "UIKit", kind = "framework")]
unsafe extern "C" {
    // SAFETY: immutable, non-null global `NSString * const` constants exported by UIKit
    // (iOS 7.0–15.0; Rune targets iOS 15.0+).
    static UIKeyInputEscape: *const AnyObject;
    static UIKeyInputUpArrow: *const AnyObject;
    static UIKeyInputDownArrow: *const AnyObject;
    static UIKeyInputLeftArrow: *const AnyObject;
    static UIKeyInputRightArrow: *const AnyObject;
    static UIKeyInputPageUp: *const AnyObject;
    static UIKeyInputPageDown: *const AnyObject;
    static UIKeyInputHome: *const AnyObject;
    static UIKeyInputEnd: *const AnyObject;
    static UIKeyInputDelete: *const AnyObject;
    static UIKeyInputF1: *const AnyObject;
    static UIKeyInputF2: *const AnyObject;
    static UIKeyInputF3: *const AnyObject;
    static UIKeyInputF4: *const AnyObject;
    static UIKeyInputF5: *const AnyObject;
    static UIKeyInputF6: *const AnyObject;
    static UIKeyInputF7: *const AnyObject;
    static UIKeyInputF8: *const AnyObject;
    static UIKeyInputF9: *const AnyObject;
    static UIKeyInputF10: *const AnyObject;
    static UIKeyInputF11: *const AnyObject;
    static UIKeyInputF12: *const AnyObject;
}

/// Owned or UIKit-exported `NSString` for `UIKeyCommand.input`.
#[doc(hidden)] pub enum ResolvedKeyInput {
    Owned(NSString),
    Static(*const AnyObject),
}

impl ResolvedKeyInput {
    #[doc(hidden)] pub fn as_objc_ptr(&self) -> *const AnyObject {
        match self {
            Self::Owned(s) => s.as_objc_ptr(),
            Self::Static(s) => *s,
        }
    }
}

/// Resolves `input` to either a freshly allocated literal `NSString` or UIKit's real exported
/// `UIKeyInput*` `NSString * const` symbol.
#[doc(hidden)] pub fn resolve(input: &UiKeyInput) -> ResolvedKeyInput {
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
