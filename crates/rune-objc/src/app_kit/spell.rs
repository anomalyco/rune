//! Objective-C wrappers for [`NSSpellChecker`] and [`NSAccessibilityCustomAction`].

use core::ptr;

use crate::cf::NSString;
#[cfg(feature = "foundation")]
use crate::foundation::{NSArray, NSDictionary, NSTextCheckingTypes};
#[cfg(feature = "foundation")]
use crate::macros::{opt_ns_str, opt_ptr};
use crate::retained::Retained;
use crate::runtime::{AnyObject, BOOL, NSInteger, NSRange, Sel, from_objc_bool};
use crate::{class, msg_send};

use super::sys::{NSAccessibilityCustomAction, NSSpellChecker};
#[cfg(feature = "foundation")]
use super::types::NSSpellCheckerCompletion;

impl NSSpellChecker {
    /// Returns the shared `NSSpellChecker` singleton (`sharedSpellChecker`).
    ///
    /// # Safety
    ///
    /// Must be called on the macOS main thread (AppKit initializes the shared
    /// spell checker on the main thread).
    #[inline]
    pub unsafe fn shared_spell_checker() -> Retained<Self> {
        let cls = class!(NSSpellChecker);
        // SAFETY: `+[NSSpellChecker sharedSpellChecker]` returns the process singleton.
        let raw: *mut Self = unsafe { msg_send![cls, sharedSpellChecker] };
        // SAFETY: Retains the returned singleton.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSSpellChecker sharedSpellChecker] returned NULL")
    }

    /// Synchronously finds the first misspelled word range starting at UTF-16 `offset`.
    #[inline]
    pub fn check_spelling_of_string(&self, string: &NSString, offset: NSInteger) -> NSRange {
        // SAFETY: Both `self` and `string` are valid.
        unsafe {
            msg_send![
                self.as_objc_ptr(),
                checkSpellingOfString: string.as_objc_ptr(),
                startingAt: offset
            ]
        }
    }

    /// Returns suggested spelling corrections (`NSArray<NSString>`) for `range` in `string`.
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn guesses_for_word_range(
        &self,
        range: NSRange,
        string: &NSString,
        language: Option<&NSString>,
        tag: NSInteger,
    ) -> Option<Retained<NSArray>> {
        // SAFETY: `self`, `string`, and optional `language` are valid.
        let raw: *mut NSArray = unsafe {
            msg_send![
                self.as_objc_ptr(),
                guessesForWordRange: range,
                inString: string.as_objc_ptr(),
                language: opt_ns_str(language),
                inSpellDocumentWithTag: tag
            ]
        };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Adds `word` to the user's learned spelling dictionary (`learnWord:`).
    #[inline]
    pub fn learn_word(&self, word: &NSString) {
        // SAFETY: Both `self` and `word` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), learnWord: word.as_objc_ptr()];
        }
    }

    /// Schedules asynchronous XPC text checking, returning the sequence number.
    ///
    /// # Safety
    ///
    /// `range` must lie within `0..=string.length()`. If `options` is `Some`,
    /// its keys and values must match `NSTextCheckingOptionKey` expectations.
    /// If `completion_handler` is `Some`, AppKit copies and invokes it
    /// asynchronously on an XPC reply queue; captured state must be `'static`
    /// and thread-safe, `results` and `orthography` may be null, and the
    /// handler must not unwind across Objective-C/XPC.
    #[cfg(feature = "foundation")]
    #[inline]
    pub unsafe fn request_checking_of_string(
        &self,
        string: &NSString,
        range: NSRange,
        checking_types: NSTextCheckingTypes,
        options: Option<&NSDictionary>,
        tag: NSInteger,
        completion_handler: Option<&NSSpellCheckerCompletion>,
    ) -> NSInteger {
        // SAFETY: Forwarded from caller.
        unsafe {
            msg_send![
                self.as_objc_ptr(),
                requestCheckingOfString: string.as_objc_ptr(),
                range: range,
                types: checking_types,
                options: opt_ptr(options),
                inSpellDocumentWithTag: tag,
                completionHandler: opt_ptr(completion_handler)
            ]
        }
    }

    /// Returns `true` if automatic smart-quote substitution is enabled system-wide.
    #[inline]
    pub fn is_automatic_quote_substitution_enabled() -> bool {
        let cls = class!(NSSpellChecker);
        // SAFETY: Standard `NSSpellChecker` class getter.
        let ok: BOOL = unsafe { msg_send![cls, isAutomaticQuoteSubstitutionEnabled] };
        from_objc_bool(ok)
    }

    /// Returns `true` if automatic smart-dash substitution is enabled system-wide.
    #[inline]
    pub fn is_automatic_dash_substitution_enabled() -> bool {
        let cls = class!(NSSpellChecker);
        // SAFETY: Standard `NSSpellChecker` class getter.
        let ok: BOOL = unsafe { msg_send![cls, isAutomaticDashSubstitutionEnabled] };
        from_objc_bool(ok)
    }

    /// Returns `true` if automatic text replacement is enabled system-wide.
    #[inline]
    pub fn is_automatic_text_replacement_enabled() -> bool {
        let cls = class!(NSSpellChecker);
        // SAFETY: Standard `NSSpellChecker` class getter.
        let ok: BOOL = unsafe { msg_send![cls, isAutomaticTextReplacementEnabled] };
        from_objc_bool(ok)
    }

    /// Returns `true` if automatic double-space period substitution is enabled system-wide
    /// (`NSAutomaticPeriodSubstitutionEnabled`).
    #[inline]
    pub fn is_automatic_period_substitution_enabled() -> bool {
        let cls = class!(NSSpellChecker);
        // SAFETY: Standard `NSSpellChecker` class getter (macOS 10.12+).
        let ok: BOOL = unsafe { msg_send![cls, isAutomaticPeriodSubstitutionEnabled] };
        from_objc_bool(ok)
    }

    /// Returns the user's text-replacement dictionary (`NSDictionary<NSString, NSString>`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn user_replacements_dictionary(&self) -> Retained<NSDictionary> {
        // SAFETY: `self` is a valid `NSSpellChecker`.
        let raw: *mut NSDictionary =
            unsafe { msg_send![self.as_objc_ptr(), userReplacementsDictionary] };
        // SAFETY: Retains the returned dictionary.
        unsafe { Retained::retain_raw(raw) }
            .expect("NSSpellChecker.userReplacementsDictionary returned NULL")
    }

    /// Returns the user's preferred quotation-mark array (`NSArray<NSString>`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn user_quotes_array_for_language(&self, language: &NSString) -> Retained<NSArray> {
        // SAFETY: Both `self` and `language` are valid.
        let raw: *mut NSArray = unsafe {
            msg_send![
                self.as_objc_ptr(),
                userQuotesArrayForLanguage: language.as_objc_ptr()
            ]
        };
        // SAFETY: Retains the returned array.
        unsafe { Retained::retain_raw(raw) }
            .expect("NSSpellChecker.userQuotesArrayForLanguage: returned NULL")
    }
}

impl NSAccessibilityCustomAction {
    /// Creates a custom accessibility action (`initWithName:target:selector:`).
    ///
    /// # Safety
    ///
    /// `target` is held weakly by AppKit and must respond to `selector` with
    /// ABI `BOOL (void)` (or `BOOL (id)`).
    #[inline]
    pub unsafe fn with_name_target_selector(
        name: &NSString,
        target: &AnyObject,
        selector: Sel,
    ) -> Retained<Self> {
        let cls = class!(NSAccessibilityCustomAction);
        // SAFETY: `alloc` + `initWithName:target:selector:` returns a `+1` instance.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![
                alloc,
                initWithName: name.as_objc_ptr(),
                target: ptr::from_ref(target),
                selector: selector
            ]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }
            .expect("NSAccessibilityCustomAction.initWithName:target:selector: failed")
    }

    /// Returns the localized display name of the action (`name`).
    #[inline]
    pub fn name(&self) -> NSString {
        // SAFETY: `self` is a valid `NSAccessibilityCustomAction`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), name] };
        // SAFETY: Retains the toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }
            .expect("NSAccessibilityCustomAction.name returned NULL")
    }

    /// Returns the action selector, if any (`selector`).
    #[inline]
    pub fn selector(&self) -> Option<Sel> {
        // SAFETY: `self` is a valid `NSAccessibilityCustomAction`.
        unsafe { msg_send![self.as_objc_ptr(), selector] }
    }
}
