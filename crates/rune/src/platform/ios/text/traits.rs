//! Pure mapping from Rune's `InputMode`, `single_line`, `secure`, `Autofill`, and `ImePurpose`
//! to UIKit `UITextInputTraits` integer constants and `UITextContentType` symbols.

use crate::{Autofill, ImePurpose, InputMode};

// UIKit `UIKeyboardType` raw values.
pub(crate) const UI_KEYBOARD_TYPE_DEFAULT: isize = 0;
pub(crate) const UI_KEYBOARD_TYPE_URL: isize = 3;
pub(crate) const UI_KEYBOARD_TYPE_NUMBER_PAD: isize = 4;
pub(crate) const UI_KEYBOARD_TYPE_PHONE_PAD: isize = 5;
pub(crate) const UI_KEYBOARD_TYPE_EMAIL_ADDRESS: isize = 7;
pub(crate) const UI_KEYBOARD_TYPE_DECIMAL_PAD: isize = 8;

// UIKit `UIReturnKeyType` raw values.
pub(crate) const UI_RETURN_KEY_DEFAULT: isize = 0;
pub(crate) const UI_RETURN_KEY_GO: isize = 1;
pub(crate) const UI_RETURN_KEY_SEARCH: isize = 6;
pub(crate) const UI_RETURN_KEY_DONE: isize = 9;

// UIKit `UITextAutocorrectionType` raw values.
pub(crate) const UI_TEXT_AUTOCORRECTION_DEFAULT: isize = 0;
pub(crate) const UI_TEXT_AUTOCORRECTION_NO: isize = 1;

// UIKit `UITextAutocapitalizationType` raw values.
pub(crate) const UI_TEXT_AUTOCAPITALIZATION_NONE: isize = 0;
pub(crate) const UI_TEXT_AUTOCAPITALIZATION_SENTENCES: isize = 2;

// UIKit `UITextSpellCheckingType` raw values.
pub(crate) const UI_TEXT_SPELL_CHECKING_DEFAULT: isize = 0;
pub(crate) const UI_TEXT_SPELL_CHECKING_NO: isize = 1;

// UIKit `UITextSmartQuotesType` / `UITextSmartDashesType` / `UITextSmartInsertDeleteType`.
pub(crate) const UI_TEXT_SMART_DEFAULT: isize = 0;
pub(crate) const UI_TEXT_SMART_NO: isize = 1;

/// Maps a Rune [`Autofill`] hint to the corresponding UIKit `UITextContentType` framework global
/// symbol name (all available since iOS 10–12, within Rune's iOS 15.0 deployment target).
///
/// Returns `None` for [`Autofill::Off`], which leaves `textContentType` as `nil`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const fn ui_text_content_type_symbol(autofill: Autofill) -> Option<&'static str> {
    match autofill {
        Autofill::Off => None,
        Autofill::Username => Some("UITextContentTypeUsername"),
        Autofill::Email => Some("UITextContentTypeEmailAddress"),
        Autofill::CurrentPassword => Some("UITextContentTypePassword"),
        Autofill::NewPassword => Some("UITextContentTypeNewPassword"),
        Autofill::OneTimeCode => Some("UITextContentTypeOneTimeCode"),
        Autofill::Name => Some("UITextContentTypeName"),
        Autofill::GivenName => Some("UITextContentTypeGivenName"),
        Autofill::FamilyName => Some("UITextContentTypeFamilyName"),
        Autofill::Organization => Some("UITextContentTypeOrganizationName"),
        Autofill::Tel => Some("UITextContentTypeTelephoneNumber"),
        Autofill::Url => Some("UITextContentTypeURL"),
        Autofill::StreetAddress => Some("UITextContentTypeFullStreetAddress"),
        Autofill::PostalCode => Some("UITextContentTypePostalCode"),
    }
}

/// UIKit `UITextInputTraits` configuration for one `RuneTextInput` session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TextTraits {
    pub(crate) keyboard_type: isize,
    pub(crate) return_key_type: isize,
    pub(crate) autocorrection_type: isize,
    pub(crate) autocapitalization_type: isize,
    pub(crate) spell_checking_type: isize,
    pub(crate) smart_quotes_type: isize,
    pub(crate) smart_dashes_type: isize,
    pub(crate) smart_insert_delete_type: isize,
    pub(crate) secure_text_entry: bool,
    pub(crate) single_line: bool,
    pub(crate) autofill: Option<Autofill>,
}

impl TextTraits {
    /// Returns the UIKit `UITextContentType` global symbol name for `self.autofill`, or `None`
    /// when `textContentType` should report `nil`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) const fn text_content_type_symbol(self) -> Option<&'static str> {
        match self.autofill {
            Some(hint) => ui_text_content_type_symbol(hint),
            None => None,
        }
    }

    /// Maps a focused editable `text_input`'s `(InputMode, single_line, secure, autofill)` to
    /// UIKit `UITextInputTraits`. Returns `None` for `InputMode::None` so no soft keyboard opens.
    pub(crate) const fn from_field(
        mode: InputMode,
        single_line: bool,
        secure: bool,
        autofill: Option<Autofill>,
    ) -> Option<Self> {
        if matches!(mode, InputMode::None) {
            return None;
        }
        if secure {
            let keyboard_type = match mode {
                InputMode::Numeric => UI_KEYBOARD_TYPE_NUMBER_PAD,
                InputMode::Decimal => UI_KEYBOARD_TYPE_DECIMAL_PAD,
                InputMode::Tel => UI_KEYBOARD_TYPE_PHONE_PAD,
                InputMode::Text | InputMode::Email | InputMode::Url | InputMode::Search => {
                    UI_KEYBOARD_TYPE_DEFAULT
                }
                InputMode::None => unreachable!(),
            };
            let return_key_type = if matches!(mode, InputMode::Search) {
                UI_RETURN_KEY_SEARCH
            } else if single_line {
                UI_RETURN_KEY_DONE
            } else {
                UI_RETURN_KEY_DEFAULT
            };
            return Some(Self {
                keyboard_type,
                return_key_type,
                autocorrection_type: UI_TEXT_AUTOCORRECTION_NO,
                autocapitalization_type: UI_TEXT_AUTOCAPITALIZATION_NONE,
                spell_checking_type: UI_TEXT_SPELL_CHECKING_NO,
                smart_quotes_type: UI_TEXT_SMART_NO,
                smart_dashes_type: UI_TEXT_SMART_NO,
                smart_insert_delete_type: UI_TEXT_SMART_NO,
                secure_text_entry: true,
                single_line,
                autofill,
            });
        }

        let (keyboard_type, return_key_type, auto_corr, auto_cap, spell, smart) = match mode {
            InputMode::Text => (
                UI_KEYBOARD_TYPE_DEFAULT,
                if single_line {
                    UI_RETURN_KEY_DONE
                } else {
                    UI_RETURN_KEY_DEFAULT
                },
                UI_TEXT_AUTOCORRECTION_DEFAULT,
                UI_TEXT_AUTOCAPITALIZATION_SENTENCES,
                UI_TEXT_SPELL_CHECKING_DEFAULT,
                UI_TEXT_SMART_DEFAULT,
            ),
            InputMode::Email => (
                UI_KEYBOARD_TYPE_EMAIL_ADDRESS,
                if single_line {
                    UI_RETURN_KEY_DONE
                } else {
                    UI_RETURN_KEY_DEFAULT
                },
                UI_TEXT_AUTOCORRECTION_NO,
                UI_TEXT_AUTOCAPITALIZATION_NONE,
                UI_TEXT_SPELL_CHECKING_NO,
                UI_TEXT_SMART_NO,
            ),
            InputMode::Url => (
                UI_KEYBOARD_TYPE_URL,
                if single_line {
                    UI_RETURN_KEY_GO
                } else {
                    UI_RETURN_KEY_DEFAULT
                },
                UI_TEXT_AUTOCORRECTION_NO,
                UI_TEXT_AUTOCAPITALIZATION_NONE,
                UI_TEXT_SPELL_CHECKING_NO,
                UI_TEXT_SMART_NO,
            ),
            InputMode::Search => (
                UI_KEYBOARD_TYPE_DEFAULT,
                UI_RETURN_KEY_SEARCH,
                UI_TEXT_AUTOCORRECTION_DEFAULT,
                UI_TEXT_AUTOCAPITALIZATION_NONE,
                UI_TEXT_SPELL_CHECKING_DEFAULT,
                UI_TEXT_SMART_DEFAULT,
            ),
            InputMode::Numeric => (
                UI_KEYBOARD_TYPE_NUMBER_PAD,
                if single_line {
                    UI_RETURN_KEY_DONE
                } else {
                    UI_RETURN_KEY_DEFAULT
                },
                UI_TEXT_AUTOCORRECTION_NO,
                UI_TEXT_AUTOCAPITALIZATION_NONE,
                UI_TEXT_SPELL_CHECKING_NO,
                UI_TEXT_SMART_NO,
            ),
            InputMode::Decimal => (
                UI_KEYBOARD_TYPE_DECIMAL_PAD,
                if single_line {
                    UI_RETURN_KEY_DONE
                } else {
                    UI_RETURN_KEY_DEFAULT
                },
                UI_TEXT_AUTOCORRECTION_NO,
                UI_TEXT_AUTOCAPITALIZATION_NONE,
                UI_TEXT_SPELL_CHECKING_NO,
                UI_TEXT_SMART_NO,
            ),
            InputMode::Tel => (
                UI_KEYBOARD_TYPE_PHONE_PAD,
                if single_line {
                    UI_RETURN_KEY_DONE
                } else {
                    UI_RETURN_KEY_DEFAULT
                },
                UI_TEXT_AUTOCORRECTION_NO,
                UI_TEXT_AUTOCAPITALIZATION_NONE,
                UI_TEXT_SPELL_CHECKING_NO,
                UI_TEXT_SMART_NO,
            ),
            InputMode::None => unreachable!(),
        };

        Some(Self {
            keyboard_type,
            return_key_type,
            autocorrection_type: auto_corr,
            autocapitalization_type: auto_cap,
            spell_checking_type: spell,
            smart_quotes_type: smart,
            smart_dashes_type: smart,
            smart_insert_delete_type: smart,
            secure_text_entry: false,
            single_line,
            autofill,
        })
    }

    /// Traits for an app-owned `El::ime_cursor` editor.
    pub(crate) const fn for_app(purpose: ImePurpose) -> Self {
        match purpose {
            ImePurpose::Password => Self {
                keyboard_type: UI_KEYBOARD_TYPE_DEFAULT,
                return_key_type: UI_RETURN_KEY_DEFAULT,
                autocorrection_type: UI_TEXT_AUTOCORRECTION_NO,
                autocapitalization_type: UI_TEXT_AUTOCAPITALIZATION_NONE,
                spell_checking_type: UI_TEXT_SPELL_CHECKING_NO,
                smart_quotes_type: UI_TEXT_SMART_NO,
                smart_dashes_type: UI_TEXT_SMART_NO,
                smart_insert_delete_type: UI_TEXT_SMART_NO,
                secure_text_entry: true,
                single_line: false,
                autofill: None,
            },
            ImePurpose::Terminal => Self {
                keyboard_type: UI_KEYBOARD_TYPE_DEFAULT,
                return_key_type: UI_RETURN_KEY_DEFAULT,
                autocorrection_type: UI_TEXT_AUTOCORRECTION_NO,
                autocapitalization_type: UI_TEXT_AUTOCAPITALIZATION_NONE,
                spell_checking_type: UI_TEXT_SPELL_CHECKING_NO,
                smart_quotes_type: UI_TEXT_SMART_NO,
                smart_dashes_type: UI_TEXT_SMART_NO,
                smart_insert_delete_type: UI_TEXT_SMART_NO,
                secure_text_entry: false,
                single_line: false,
                autofill: None,
            },
            ImePurpose::Normal => Self {
                keyboard_type: UI_KEYBOARD_TYPE_DEFAULT,
                return_key_type: UI_RETURN_KEY_DEFAULT,
                autocorrection_type: UI_TEXT_AUTOCORRECTION_DEFAULT,
                autocapitalization_type: UI_TEXT_AUTOCAPITALIZATION_SENTENCES,
                spell_checking_type: UI_TEXT_SPELL_CHECKING_DEFAULT,
                smart_quotes_type: UI_TEXT_SMART_DEFAULT,
                smart_dashes_type: UI_TEXT_SMART_DEFAULT,
                smart_insert_delete_type: UI_TEXT_SMART_DEFAULT,
                secure_text_entry: false,
                single_line: false,
                autofill: None,
            },
        }
    }
}