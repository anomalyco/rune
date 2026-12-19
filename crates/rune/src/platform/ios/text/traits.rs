//! Pure mapping from Rune's `InputMode`, `single_line`, `secure`, `return_inserts_newline`,
//! `EnterKeyHint`, `Autofill`, and `ImePurpose` to UIKit `UITextInputTraits` integer constants
//! and `UITextContentType` symbols.

use crate::{Autocapitalize, Autofill, EnterKeyHint, ImePurpose, InputMode, WritingTools};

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
pub(crate) const UI_RETURN_KEY_NEXT: isize = 4;
pub(crate) const UI_RETURN_KEY_SEARCH: isize = 6;
pub(crate) const UI_RETURN_KEY_SEND: isize = 7;
pub(crate) const UI_RETURN_KEY_DONE: isize = 9;

// UIKit `UITextAutocorrectionType` raw values.
pub(crate) const UI_TEXT_AUTOCORRECTION_DEFAULT: isize = 0;
pub(crate) const UI_TEXT_AUTOCORRECTION_NO: isize = 1;
pub(crate) const UI_TEXT_AUTOCORRECTION_YES: isize = 2;

// UIKit `UITextAutocapitalizationType` raw values.
pub(crate) const UI_TEXT_AUTOCAPITALIZATION_NONE: isize = 0;
pub(crate) const UI_TEXT_AUTOCAPITALIZATION_WORDS: isize = 1;
pub(crate) const UI_TEXT_AUTOCAPITALIZATION_SENTENCES: isize = 2;
pub(crate) const UI_TEXT_AUTOCAPITALIZATION_ALL_CHARACTERS: isize = 3;

// UIKit `UITextSpellCheckingType` raw values.
pub(crate) const UI_TEXT_SPELL_CHECKING_DEFAULT: isize = 0;
pub(crate) const UI_TEXT_SPELL_CHECKING_NO: isize = 1;
pub(crate) const UI_TEXT_SPELL_CHECKING_YES: isize = 2;

// UIKit `UITextSmartQuotesType` / `UITextSmartDashesType` / `UITextSmartInsertDeleteType`.
pub(crate) const UI_TEXT_SMART_DEFAULT: isize = 0;
pub(crate) const UI_TEXT_SMART_NO: isize = 1;

// UIKit `UIWritingToolsBehavior` (`NSInteger`, iOS 18.0+) raw values.
pub(crate) const UI_WRITING_TOOLS_BEHAVIOR_NONE: isize = -1;
pub(crate) const UI_WRITING_TOOLS_BEHAVIOR_DEFAULT: isize = 0;
pub(crate) const UI_WRITING_TOOLS_BEHAVIOR_COMPLETE: isize = 1;
pub(crate) const UI_WRITING_TOOLS_BEHAVIOR_LIMITED: isize = 2;

// UIKit `UIWritingToolsResultOptions` (`NSUInteger`, iOS 18.0+) raw bitmask values.
pub(crate) const UI_WRITING_TOOLS_RESULT_DEFAULT: usize = 0;
pub(crate) const UI_WRITING_TOOLS_RESULT_PLAIN_TEXT: usize = 1 << 0;

/// Maps a Rune [`WritingTools`] policy, [`InputMode`], and `secure` flag to UIKit's
/// `UIWritingToolsBehavior` (`NSInteger`). Secure fields and non-prose input modes always
/// resolve to [`UI_WRITING_TOOLS_BEHAVIOR_NONE`].
pub(crate) const fn ui_writing_tools_behavior(
    mode: InputMode,
    secure: bool,
    policy: WritingTools,
) -> isize {
    if secure || !matches!(mode, InputMode::Text | InputMode::Search) {
        return UI_WRITING_TOOLS_BEHAVIOR_NONE;
    }
    match policy {
        WritingTools::None => UI_WRITING_TOOLS_BEHAVIOR_NONE,
        WritingTools::Default => UI_WRITING_TOOLS_BEHAVIOR_DEFAULT,
        WritingTools::Complete => UI_WRITING_TOOLS_BEHAVIOR_COMPLETE,
        WritingTools::Limited => UI_WRITING_TOOLS_BEHAVIOR_LIMITED,
    }
}

/// Maps a resolved `UIWritingToolsBehavior` raw value to UIKit's `UIWritingToolsResultOptions`.
/// Disabled fields report `0` (`UIWritingToolsResultDefault`); enabled fields request plain text
/// because the iOS bridge synchronizes plain UTF-8 text into `TextEdit`.
#[inline]
pub(crate) const fn ui_writing_tools_result_options(behavior: isize) -> usize {
    if behavior == UI_WRITING_TOOLS_BEHAVIOR_NONE {
        UI_WRITING_TOOLS_RESULT_DEFAULT
    } else {
        UI_WRITING_TOOLS_RESULT_PLAIN_TEXT
    }
}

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

/// Maps a Rune [`EnterKeyHint`] to its UIKit `UIReturnKeyType` raw value.
const fn ui_return_key_type_for_hint(hint: EnterKeyHint) -> isize {
    match hint {
        EnterKeyHint::Enter | EnterKeyHint::Previous => UI_RETURN_KEY_DEFAULT,
        EnterKeyHint::Done => UI_RETURN_KEY_DONE,
        EnterKeyHint::Go => UI_RETURN_KEY_GO,
        EnterKeyHint::Next => UI_RETURN_KEY_NEXT,
        EnterKeyHint::Search => UI_RETURN_KEY_SEARCH,
        EnterKeyHint::Send => UI_RETURN_KEY_SEND,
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
    pub(crate) return_inserts_newline: bool,
    /// Whether an `El::ime_cursor` session (`ImePurpose::Terminal`) should keep a synthetic
    /// delete sentinel before the caret so UIKit repeats held Delete and emits word deletes.
    pub(crate) delete_sentinel: bool,
    pub(crate) autofill: Option<Autofill>,
    pub(crate) writing_tools_behavior: isize,
    pub(crate) allowed_writing_tools_result_options: usize,
    pub(crate) supports_adaptive_image_glyph: bool,
}

impl TextTraits {
    /// Whether inline adaptive image glyphs (such as Genmoji on iOS 18.0+) are enabled for this
    /// session (never true on secure fields).
    #[inline]
    pub(crate) const fn adaptive_image_glyph_enabled(self) -> bool {
        !self.secure_text_entry && self.supports_adaptive_image_glyph
    }

    /// Returns a copy of `self` with `supports_adaptive_image_glyph` applied, clamped to `false`
    /// on secure fields.
    #[inline]
    pub(crate) const fn with_adaptive_image_glyph(mut self, enabled: bool) -> Self {
        self.supports_adaptive_image_glyph = !self.secure_text_entry && enabled;
        self
    }

    /// Whether Writing Tools is enabled for this session (never true on secure fields).
    #[inline]
    pub(crate) const fn writing_tools_enabled(self) -> bool {
        !self.secure_text_entry && self.writing_tools_behavior != UI_WRITING_TOOLS_BEHAVIOR_NONE
    }

    /// Returns a copy of `self` with `policy` applied for `(mode, self.secure_text_entry)`.
    /// Secure fields and non-prose input modes stay clamped to [`UI_WRITING_TOOLS_BEHAVIOR_NONE`].
    #[inline]
    pub(crate) const fn with_writing_tools(mut self, mode: InputMode, policy: WritingTools) -> Self {
        let behavior = ui_writing_tools_behavior(mode, self.secure_text_entry, policy);
        self.writing_tools_behavior = behavior;
        self.allowed_writing_tools_result_options = ui_writing_tools_result_options(behavior);
        self
    }

    /// Returns the UIKit `UITextContentType` global symbol name for `self.autofill`, or `None`
    /// when `textContentType` should report `nil`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) const fn text_content_type_symbol(self) -> Option<&'static str> {
        match self.autofill {
            Some(hint) => ui_text_content_type_symbol(hint),
            None => None,
        }
    }

    /// Maps a focused editable `text_input`'s traits to UIKit `UITextInputTraits` using default
    /// autocapitalization and autocorrection for `mode`. Returns `None` for `InputMode::None`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) const fn from_field(
        mode: InputMode,
        single_line: bool,
        secure: bool,
        return_inserts_newline: bool,
        enter_key_hint: Option<EnterKeyHint>,
        autofill: Option<Autofill>,
    ) -> Option<Self> {
        Self::from_field_with_overrides(
            mode,
            single_line,
            secure,
            return_inserts_newline,
            enter_key_hint,
            autofill,
            None,
            None,
        )
    }

    /// Maps a focused editable `text_input`'s traits (plus optional `El::autocapitalize` and
    /// `El::autocorrect` overrides) to UIKit `UITextInputTraits`. Secure fields always clamp
    /// capitalization, autocorrection, spell checking, and smart punctuation off. Returns `None`
    /// for `InputMode::None` so no soft keyboard opens.
    #[allow(clippy::too_many_arguments)]
    pub(crate) const fn from_field_with_overrides(
        mode: InputMode,
        single_line: bool,
        secure: bool,
        return_inserts_newline: bool,
        enter_key_hint: Option<EnterKeyHint>,
        autofill: Option<Autofill>,
        autocapitalize: Option<Autocapitalize>,
        autocorrect: Option<bool>,
    ) -> Option<Self> {
        if matches!(mode, InputMode::None) {
            return None;
        }
        let effective_newline = !single_line && (secure || return_inserts_newline);
        let return_key_type = match enter_key_hint {
            Some(hint) => ui_return_key_type_for_hint(hint),
            None => match mode {
                InputMode::Search => UI_RETURN_KEY_SEARCH,
                _ if secure => {
                    if single_line {
                        UI_RETURN_KEY_DONE
                    } else {
                        UI_RETURN_KEY_DEFAULT
                    }
                }
                _ if effective_newline => UI_RETURN_KEY_DEFAULT,
                InputMode::Url => UI_RETURN_KEY_GO,
                InputMode::Text => {
                    if single_line {
                        UI_RETURN_KEY_DONE
                    } else {
                        UI_RETURN_KEY_SEND
                    }
                }
                InputMode::Email | InputMode::Numeric | InputMode::Decimal | InputMode::Tel => {
                    UI_RETURN_KEY_DONE
                }
                InputMode::None => unreachable!(),
            },
        };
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
                return_inserts_newline: effective_newline,
                delete_sentinel: false,
                autofill,
                writing_tools_behavior: UI_WRITING_TOOLS_BEHAVIOR_NONE,
                allowed_writing_tools_result_options: UI_WRITING_TOOLS_RESULT_DEFAULT,
                supports_adaptive_image_glyph: false,
            });
        }

        let (keyboard_type, auto_corr, auto_cap, spell, smart) = match mode {
            InputMode::Text => (
                UI_KEYBOARD_TYPE_DEFAULT,
                UI_TEXT_AUTOCORRECTION_DEFAULT,
                UI_TEXT_AUTOCAPITALIZATION_SENTENCES,
                UI_TEXT_SPELL_CHECKING_DEFAULT,
                UI_TEXT_SMART_DEFAULT,
            ),
            InputMode::Email => (
                UI_KEYBOARD_TYPE_EMAIL_ADDRESS,
                UI_TEXT_AUTOCORRECTION_NO,
                UI_TEXT_AUTOCAPITALIZATION_NONE,
                UI_TEXT_SPELL_CHECKING_NO,
                UI_TEXT_SMART_NO,
            ),
            InputMode::Url => (
                UI_KEYBOARD_TYPE_URL,
                UI_TEXT_AUTOCORRECTION_NO,
                UI_TEXT_AUTOCAPITALIZATION_NONE,
                UI_TEXT_SPELL_CHECKING_NO,
                UI_TEXT_SMART_NO,
            ),
            InputMode::Search => (
                UI_KEYBOARD_TYPE_DEFAULT,
                UI_TEXT_AUTOCORRECTION_DEFAULT,
                UI_TEXT_AUTOCAPITALIZATION_NONE,
                UI_TEXT_SPELL_CHECKING_DEFAULT,
                UI_TEXT_SMART_DEFAULT,
            ),
            InputMode::Numeric => (
                UI_KEYBOARD_TYPE_NUMBER_PAD,
                UI_TEXT_AUTOCORRECTION_NO,
                UI_TEXT_AUTOCAPITALIZATION_NONE,
                UI_TEXT_SPELL_CHECKING_NO,
                UI_TEXT_SMART_NO,
            ),
            InputMode::Decimal => (
                UI_KEYBOARD_TYPE_DECIMAL_PAD,
                UI_TEXT_AUTOCORRECTION_NO,
                UI_TEXT_AUTOCAPITALIZATION_NONE,
                UI_TEXT_SPELL_CHECKING_NO,
                UI_TEXT_SMART_NO,
            ),
            InputMode::Tel => (
                UI_KEYBOARD_TYPE_PHONE_PAD,
                UI_TEXT_AUTOCORRECTION_NO,
                UI_TEXT_AUTOCAPITALIZATION_NONE,
                UI_TEXT_SPELL_CHECKING_NO,
                UI_TEXT_SMART_NO,
            ),
            InputMode::None => unreachable!(),
        };

        let auto_cap = match autocapitalize {
            Some(Autocapitalize::None) => UI_TEXT_AUTOCAPITALIZATION_NONE,
            Some(Autocapitalize::Words) => UI_TEXT_AUTOCAPITALIZATION_WORDS,
            Some(Autocapitalize::Sentences) => UI_TEXT_AUTOCAPITALIZATION_SENTENCES,
            Some(Autocapitalize::Characters) => UI_TEXT_AUTOCAPITALIZATION_ALL_CHARACTERS,
            None => auto_cap,
        };
        let (auto_corr, spell, smart) = match autocorrect {
            Some(false) => (UI_TEXT_AUTOCORRECTION_NO, UI_TEXT_SPELL_CHECKING_NO, UI_TEXT_SMART_NO),
            Some(true) => (
                UI_TEXT_AUTOCORRECTION_YES,
                UI_TEXT_SPELL_CHECKING_YES,
                UI_TEXT_SMART_DEFAULT,
            ),
            None => (auto_corr, spell, smart),
        };

        let writing_tools_behavior =
            ui_writing_tools_behavior(mode, false, WritingTools::Default);
        let allowed_writing_tools_result_options =
            ui_writing_tools_result_options(writing_tools_behavior);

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
            return_inserts_newline: effective_newline,
            delete_sentinel: false,
            autofill,
            writing_tools_behavior,
            allowed_writing_tools_result_options,
            supports_adaptive_image_glyph: false,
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
                return_inserts_newline: false,
                delete_sentinel: false,
                autofill: None,
                writing_tools_behavior: UI_WRITING_TOOLS_BEHAVIOR_NONE,
                allowed_writing_tools_result_options: UI_WRITING_TOOLS_RESULT_DEFAULT,
                supports_adaptive_image_glyph: false,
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
                return_inserts_newline: false,
                delete_sentinel: true,
                autofill: None,
                writing_tools_behavior: UI_WRITING_TOOLS_BEHAVIOR_NONE,
                allowed_writing_tools_result_options: UI_WRITING_TOOLS_RESULT_DEFAULT,
                supports_adaptive_image_glyph: false,
            },
            ImePurpose::Normal | _ => Self {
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
                return_inserts_newline: false,
                delete_sentinel: false,
                autofill: None,
                writing_tools_behavior: UI_WRITING_TOOLS_BEHAVIOR_DEFAULT,
                allowed_writing_tools_result_options: UI_WRITING_TOOLS_RESULT_PLAIN_TEXT,
                supports_adaptive_image_glyph: false,
            },
        }
    }
}