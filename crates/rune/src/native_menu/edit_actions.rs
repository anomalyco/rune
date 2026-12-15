//! Standard Edit menu action hooks (`Edit > Substitutions` and `Edit > Spelling and Grammar`)
//! so apps can include macOS-standard Smart Quotes, Smart Dashes, Text Replacement, and
//! Check Spelling While Typing toggles with localized titles (`Label`) and checkmarks.

use std::sync::Arc;

use crate::{Label, StateAccess, TextSubstitutions, Tx, labels::label};

use super::{MenuActionHandler, MenuItem};

/// Standard Edit menu toggle actions for text substitutions and spell checking
/// (`Edit > Substitutions` and `Edit > Spelling and Grammar`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum StandardEditAction {
    /// `Edit > Substitutions > Smart Quotes` (`toggleAutomaticQuoteSubstitution:`).
    SmartQuotes,
    /// `Edit > Substitutions > Smart Dashes` (`toggleAutomaticDashSubstitution:`).
    SmartDashes,
    /// `Edit > Substitutions > Text Replacement` (`toggleAutomaticTextReplacement:`).
    TextReplacement,
    /// `Edit > Spelling and Grammar > Check Spelling While Typing` (`toggleContinuousSpellChecking:`).
    CheckSpellingWhileTyping,
}

impl StandardEditAction {
    /// Stable menu item id used by [`MenuItem::standard_edit_action`] and the submenu builders.
    #[inline]
    pub const fn id(self) -> &'static str {
        match self {
            Self::SmartQuotes => "edit.substitutions.smart-quotes",
            Self::SmartDashes => "edit.substitutions.smart-dashes",
            Self::TextReplacement => "edit.substitutions.text-replacement",
            Self::CheckSpellingWhileTyping => "edit.spelling.check-while-typing",
        }
    }

    /// Corresponding macOS AppKit `NSTextView` selector name.
    #[inline]
    pub const fn selector(self) -> &'static str {
        match self {
            Self::SmartQuotes => "toggleAutomaticQuoteSubstitution:",
            Self::SmartDashes => "toggleAutomaticDashSubstitution:",
            Self::TextReplacement => "toggleAutomaticTextReplacement:",
            Self::CheckSpellingWhileTyping => "toggleContinuousSpellChecking:",
        }
    }

    /// Localizable label (`rune::set_labels`) for this menu item.
    #[inline]
    pub const fn label(self) -> Label<'static> {
        match self {
            Self::SmartQuotes => Label::SmartQuotes,
            Self::SmartDashes => Label::SmartDashes,
            Self::TextReplacement => Label::TextReplacement,
            Self::CheckSpellingWhileTyping => Label::CheckSpellingWhileTyping,
        }
    }

    /// Resolves a macOS AppKit `NSTextView` selector name to its [`StandardEditAction`].
    pub fn from_selector(selector: &str) -> Option<Self> {
        match selector {
            "toggleAutomaticQuoteSubstitution:" => Some(Self::SmartQuotes),
            "toggleAutomaticDashSubstitution:" => Some(Self::SmartDashes),
            "toggleAutomaticTextReplacement:" => Some(Self::TextReplacement),
            "toggleContinuousSpellChecking:" => Some(Self::CheckSpellingWhileTyping),
            _ => None,
        }
    }

    /// Flips the matching flag on `subs` when this action is a substitution toggle
    /// (`SmartQuotes`, `SmartDashes`, or `TextReplacement`), returning the new flag value, or
    /// `None` for [`Self::CheckSpellingWhileTyping`].
    pub fn toggle_substitutions(self, subs: &mut TextSubstitutions) -> Option<bool> {
        match self {
            Self::SmartQuotes => {
                subs.smart_quotes = !subs.smart_quotes;
                Some(subs.smart_quotes)
            }
            Self::SmartDashes => {
                subs.smart_dashes = !subs.smart_dashes;
                Some(subs.smart_dashes)
            }
            Self::TextReplacement => {
                subs.text_replacement = !subs.text_replacement;
                Some(subs.text_replacement)
            }
            Self::CheckSpellingWhileTyping => None,
        }
    }
}

impl<S: 'static> MenuItem<S> {
    /// Builds one standard Edit menu toggle item (`Smart Quotes`, `Smart Dashes`,
    /// `Text Replacement`, or `Check Spelling While Typing`) with its localized [`Label`] title,
    /// stable [`StandardEditAction::id`], and checked state.
    pub fn standard_edit_action(
        action: StandardEditAction,
        checked: bool,
        on_toggle: impl Fn(&mut S, &mut Tx) + Send + Sync + 'static,
    ) -> Self {
        Self::with_action(label(action.label()), on_toggle)
            .id(action.id())
            .checked(checked)
    }

    /// Builds the standard `Edit > Substitutions` submenu (`Smart Quotes`, `Smart Dashes`,
    /// `Text Replacement`) placed in the `"Edit"` top-level menu with checkmarks matching `subs`.
    ///
    /// Picking any item calls `on_toggle(state, action, tx)`. Pair with
    /// [`StandardEditAction::toggle_substitutions`] to flip the corresponding flag on `subs`.
    pub fn substitutions_submenu(
        subs: TextSubstitutions,
        on_toggle: impl Fn(&mut S, StandardEditAction, &mut Tx) + Send + Sync + 'static,
    ) -> Self {
        let on_toggle = Arc::new(on_toggle);
        let item = |action: StandardEditAction, checked: bool| {
            let cb = Arc::clone(&on_toggle);
            Self::standard_edit_action(action, checked, move |s, tx| cb(s, action, tx))
        };
        Self::submenu(
            label(Label::Substitutions),
            [
                item(StandardEditAction::SmartQuotes, subs.smart_quotes),
                item(StandardEditAction::SmartDashes, subs.smart_dashes),
                item(StandardEditAction::TextReplacement, subs.text_replacement),
            ],
        )
        .id("edit.substitutions")
        .menu("Edit")
    }

    /// Builds the standard `Edit > Spelling and Grammar` submenu (`Check Spelling While Typing`)
    /// placed in the `"Edit"` top-level menu with its checkmark matching `check_while_typing`.
    pub fn spelling_submenu(
        check_while_typing: bool,
        on_toggle: impl Fn(&mut S, &mut Tx) + Send + Sync + 'static,
    ) -> Self {
        Self::submenu(
            label(Label::SpellingAndGrammar),
            [Self::standard_edit_action(
                StandardEditAction::CheckSpellingWhileTyping,
                check_while_typing,
                on_toggle,
            )],
        )
        .id("edit.spelling")
        .menu("Edit")
    }
}

impl<S: 'static> MenuItem<S> {
    /// Like [`Self::standard_edit_action`], accepting a pre-erased [`MenuActionHandler`]. Works
    /// identically on typed [`MenuItem<S>`] and non-generic [`ErasedMenuItem`](super::ErasedMenuItem).
    pub fn standard_edit_action_with_handler(
        action: StandardEditAction,
        checked: bool,
        on_toggle: MenuActionHandler,
    ) -> Self {
        Self::with_handler(label(action.label()), on_toggle)
            .id(action.id())
            .checked(checked)
    }

    /// Like [`Self::substitutions_submenu`], passing [`StateAccess`] into `on_toggle` so
    /// non-generic menu builders can construct `Edit > Substitutions` on
    /// [`ErasedMenuItem`](super::ErasedMenuItem) without naming an app state type `S`.
    pub fn substitutions_submenu_erased(
        subs: TextSubstitutions,
        on_toggle: impl Fn(StateAccess<'_>, StandardEditAction, &mut Tx) + Send + Sync + 'static,
    ) -> Self {
        let on_toggle = Arc::new(on_toggle);
        let item = |action: StandardEditAction, checked: bool| {
            let cb = Arc::clone(&on_toggle);
            Self::standard_edit_action_with_handler(
                action,
                checked,
                MenuActionHandler::from_erased(move |s, tx| cb(s, action, tx)),
            )
        };
        Self::submenu(
            label(Label::Substitutions),
            [
                item(StandardEditAction::SmartQuotes, subs.smart_quotes),
                item(StandardEditAction::SmartDashes, subs.smart_dashes),
                item(StandardEditAction::TextReplacement, subs.text_replacement),
            ],
        )
        .id("edit.substitutions")
        .menu("Edit")
    }

    /// Like [`Self::spelling_submenu`], accepting a pre-erased [`MenuActionHandler`]. Works
    /// identically on typed [`MenuItem<S>`] and non-generic [`ErasedMenuItem`](super::ErasedMenuItem).
    pub fn spelling_submenu_with_handler(
        check_while_typing: bool,
        on_toggle: MenuActionHandler,
    ) -> Self {
        Self::submenu(
            label(Label::SpellingAndGrammar),
            [Self::standard_edit_action_with_handler(
                StandardEditAction::CheckSpellingWhileTyping,
                check_while_typing,
                on_toggle,
            )],
        )
        .id("edit.spelling")
        .menu("Edit")
    }
}

#[cfg(test)]
#[path = "edit_actions_tests.rs"]
mod tests;