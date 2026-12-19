//! Platform text-substitution preferences (macOS System Settings > Keyboard > Text Input)
//! and user-defined text replacements (`NSUserDictionaryReplacementItems` +
//! `NSSpellChecker.userReplacementsDictionary`), with deterministic thread-local overrides
//! for cross-platform headless tests.

use std::cell::RefCell;

use rune_core::fx::FxHashSet;

/// System-wide automatic text-substitution preferences reported by the OS (macOS
/// `NSSpellChecker`; all `false` on platforms without system-wide toggles).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SystemSubstitutionPrefs {
    pub smart_quotes: bool,
    pub smart_dashes: bool,
    pub text_replacement: bool,
    pub smart_period: bool,
}

rune_core::tls::thread_local! {
    static TEST_REPLACEMENTS: RefCell<Option<Vec<(String, String)>>> = const { RefCell::new(None) };
    static TEST_PREFS: RefCell<Option<SystemSubstitutionPrefs>> = const { RefCell::new(None) };
    static TEST_QUOTES: RefCell<Option<[String; 4]>> = const { RefCell::new(None) };
    #[cfg(target_os = "macos")]
    static CACHED_REPLACEMENTS: RefCell<Option<Vec<(String, String)>>> = const { RefCell::new(None) };
}

/// Restores the previous thread-local test text-replacements override on drop.
#[doc(hidden)]
pub struct TestReplacementsGuard {
    prev: Option<Vec<(String, String)>>,
}

impl Drop for TestReplacementsGuard {
    fn drop(&mut self) {
        TEST_REPLACEMENTS.with_borrow_mut(|slot| *slot = self.prev.take());
    }
}

/// Installs deterministic thread-local user text replacements for tests, bypassing OS defaults
/// until the returned guard drops.
#[doc(hidden)]
pub fn with_test_replacements(items: Vec<(String, String)>) -> TestReplacementsGuard {
    let prev = TEST_REPLACEMENTS.with_borrow_mut(|slot| slot.replace(items));
    TestReplacementsGuard { prev }
}

/// Restores the previous thread-local test substitution-preferences override on drop.
#[doc(hidden)]
pub struct TestSubstitutionPrefsGuard {
    prev: Option<SystemSubstitutionPrefs>,
}

impl Drop for TestSubstitutionPrefsGuard {
    fn drop(&mut self) {
        TEST_PREFS.with_borrow_mut(|slot| *slot = self.prev.take());
    }
}

/// Installs deterministic thread-local system substitution preferences for tests until the
/// returned guard drops.
#[doc(hidden)]
pub fn with_test_substitution_prefs(
    prefs: SystemSubstitutionPrefs,
) -> TestSubstitutionPrefsGuard {
    let prev = TEST_PREFS.with_borrow_mut(|slot| slot.replace(prefs));
    TestSubstitutionPrefsGuard { prev }
}

/// Restores the previous thread-local test typographic quote pair override on drop.
#[doc(hidden)]
pub struct TestQuotesGuard {
    prev: Option<[String; 4]>,
}

impl Drop for TestQuotesGuard {
    fn drop(&mut self) {
        TEST_QUOTES.with_borrow_mut(|slot| *slot = self.prev.take());
    }
}

/// Installs deterministic thread-local typographic quotes
/// `[double_open, double_close, single_open, single_close]` for tests until the guard drops.
#[doc(hidden)]
pub fn with_test_quotes(quotes: [String; 4]) -> TestQuotesGuard {
    let prev = TEST_QUOTES.with_borrow_mut(|slot| slot.replace(quotes));
    TestQuotesGuard { prev }
}

/// Merges `NSUserDefaults`'s `NSUserDictionaryReplacementItems` (`(replace, with, enabled)`)
/// with `NSSpellChecker.userReplacementsDictionary` (`(replace, with)`).
///
/// Disabled items from `defaults` suppress stale entries with the same shortcut in `checker`;
/// enabled `defaults` entries take precedence over `checker`; empty shortcuts and no-op pairs
/// (`replace == with`) are ignored.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub(crate) fn merge_replacement_pairs(
    defaults: Vec<(String, String, bool)>,
    checker: Vec<(String, String)>,
) -> Vec<(String, String)> {
    let mut disabled = FxHashSet::default();
    let mut seen = FxHashSet::default();
    let mut out = Vec::new();
    for (replace, with, on) in defaults {
        if replace.is_empty() {
            continue;
        }
        if !on {
            disabled.insert(replace);
            continue;
        }
        if replace == with {
            continue;
        }
        if seen.insert(replace.clone()) {
            out.push((replace, with));
        }
    }
    for (replace, with) in checker {
        if replace.is_empty() || replace == with || disabled.contains(&replace) {
            continue;
        }
        if seen.insert(replace.clone()) {
            out.push((replace, with));
        }
    }
    out
}

/// System-wide Smart Quotes, Smart Dashes, and Text Replacement settings reported by the OS
/// (`NSSpellChecker` on macOS; all `false` on platforms without system toggles).
pub fn system_substitution_prefs() -> SystemSubstitutionPrefs {
    if let Some(prefs) = TEST_PREFS.with_borrow(|slot| *slot) {
        return prefs;
    }
    #[cfg(target_os = "macos")]
    {
        crate::platform::system_substitution_prefs()
    }
    #[cfg(not(target_os = "macos"))]
    {
        SystemSubstitutionPrefs::default()
    }
}

/// User-defined system text replacements as `(shortcut, replacement)` pairs (for example
/// `("omw", "On my way!")`). On macOS, loads `NSUserDefaults`'s
/// `NSUserDictionaryReplacementItems` merged with `NSSpellChecker.userReplacementsDictionary`.
pub fn user_replacements() -> Vec<(String, String)> {
    if let Some(items) = TEST_REPLACEMENTS.with_borrow(Clone::clone) {
        return items;
    }
    #[cfg(target_os = "macos")]
    {
        CACHED_REPLACEMENTS.with_borrow_mut(|cache| {
            if let Some(items) = cache.as_ref() {
                return items.clone();
            }
            let loaded = crate::platform::user_replacements();
            *cache = Some(loaded.clone());
            loaded
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        Vec::new()
    }
}

/// Clears any cached system text replacements on the current thread so the next
/// [`user_replacements`] call re-reads macOS System Settings.
pub fn refresh_user_replacements() {
    #[cfg(target_os = "macos")]
    CACHED_REPLACEMENTS.with_borrow_mut(|cache| *cache = None);
}

/// User's configured typographic quotes `[double_open, double_close, single_open, single_close]`
/// for `language` (`NSSpellChecker.userQuotesArrayForLanguage:` on macOS; `None` elsewhere).
#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
pub fn user_quotes(language: &str) -> Option<[String; 4]> {
    if let Some(quotes) = TEST_QUOTES.with_borrow(Clone::clone) {
        return Some(quotes);
    }
    #[cfg(target_os = "macos")]
    {
        crate::platform::user_quotes(language)
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

#[cfg(test)]
#[path = "substitutions_tests.rs"]
mod tests;