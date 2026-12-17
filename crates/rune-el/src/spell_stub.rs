//! No-op compile-time stub for `rune::spell` when the `spellcheck` feature is disabled.
//!
//! Keeps internal `runtime`, `a11y`, `el`, and `platform/android` call sites and `#[cfg(test)]`
//! targets compiling without linking `rune-spell` (or platform spellcheckers / `spellbook`).

#![forbid(unsafe_code)]
#![allow(dead_code, unused_variables, clippy::all)]

use std::rc::Rc;

/// Shared list of misspelled UTF-8 byte ranges (always empty without `spellcheck`).
pub type Ranges = Rc<[(usize, usize)]>;

/// System-wide automatic text-substitution preferences (all `false` without `spellcheck`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SystemSubstitutionPrefs {
    pub smart_quotes: bool,
    pub smart_dashes: bool,
    pub text_replacement: bool,
    pub smart_period: bool,
}

#[doc(hidden)]
pub struct TestOverrideGuard;

#[doc(hidden)]
pub struct TestReplacementsGuard;

#[doc(hidden)]
pub struct TestSubstitutionPrefsGuard;

#[doc(hidden)]
pub struct TestQuotesGuard;

pub fn available_languages() -> Vec<String> {
    Vec::new()
}

pub fn languages() -> Vec<String> {
    Vec::new()
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub fn set_web_dictionaries(_tags: &[&str]) {}

pub fn set_web_spell_url(_url: impl AsRef<str>) {}

pub fn set_languages(_tags: &[String]) {}

pub fn language_name(tag: &str) -> String {
    tag.to_owned()
}

pub fn language_name_in(_tag: &str, _locale: &str) -> Option<String> {
    None
}

pub fn sort_names_in<T>(_items: &mut [(String, T)], _locale: &str) {}

pub fn misspelled(_text: &str, _wake: Option<&std::sync::Arc<rune_core::live::Wake>>) -> Ranges {
    Rc::<[(usize, usize)]>::from([])
}

pub fn misspelled_at(_text: &str, _at: usize) -> Option<(usize, usize)> {
    None
}

pub fn suggest(_word: &str) -> Vec<String> {
    Vec::new()
}

pub fn learn(_word: &str) {}

#[doc(hidden)]
pub fn revision() -> u64 {
    0
}

#[doc(hidden)]
pub fn thread_learn_count() -> u64 {
    0
}

#[doc(hidden)]
pub fn with_test_misspelled(_f: fn(&str) -> Vec<(usize, usize)>) -> TestOverrideGuard {
    TestOverrideGuard
}

pub fn system_substitution_prefs() -> SystemSubstitutionPrefs {
    SystemSubstitutionPrefs::default()
}

pub fn user_replacements() -> Vec<(String, String)> {
    Vec::new()
}

pub fn refresh_user_replacements() {}

pub fn user_quotes(_language: &str) -> Option<[String; 4]> {
    None
}

#[doc(hidden)]
pub fn with_test_replacements(_items: Vec<(String, String)>) -> TestReplacementsGuard {
    TestReplacementsGuard
}

#[doc(hidden)]
pub fn with_test_substitution_prefs(
    _prefs: SystemSubstitutionPrefs,
) -> TestSubstitutionPrefsGuard {
    TestSubstitutionPrefsGuard
}

#[doc(hidden)]
pub fn with_test_quotes(_quotes: [String; 4]) -> TestQuotesGuard {
    TestQuotesGuard
}

#[doc(hidden)]
pub mod pause {
    #[doc(hidden)]
    #[derive(Clone, Debug)]
    pub struct Watch {
        #[doc(hidden)]
        pub wake: Option<f64>,
    }

    pub fn observe(
        _watch: &mut Option<Watch>,
        _path: &str,
        _text: &str,
        _range: (usize, usize),
        _now: f64,
    ) -> Option<usize> {
        None
    }

    pub fn tick(_watch: &mut Option<Watch>, _now: f64) -> (Option<f64>, bool) {
        (None, false)
    }

    pub fn waiting_for(
        _watch: Option<&Watch>,
        _path: &str,
        _range: (usize, usize),
    ) -> Option<usize> {
        None
    }

    pub fn state_sig(_watch: Option<&Watch>) -> u64 {
        0
    }
}

#[cfg(any(any(test, feature = "test-helpers"), target_os = "android"))]
#[doc(hidden)]
pub mod android {
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct RawAndroidSpan {
        pub offset_utf16: i32,
        pub length_utf16: i32,
        pub suggestions: Vec<String>,
    }

    pub type DispatchFn = fn(u64, &str, usize) -> bool;

    pub fn set_dispatcher(_dispatch: Option<DispatchFn>) {}

    pub fn invalidate() {}

    pub fn deliver(_request_id: u64, _spans: &[RawAndroidSpan]) -> bool {
        false
    }
}
