//! Android `EditorInfo` (`inputType` / `imeOptions`) mapping and soft-keyboard sampling.
//!
//! Compiles on every host target so field-kind mapping (`InputMode`, `single_line`, `El::secure`),
//! `InputMode::None` keyboard suppression, and re-tap detection are verified by unit tests
//! off-device.

use crate::runtime::RuntimeCore;
use crate::{Autocapitalize, Autofill, InputMode};

// Android `android.text.InputType` constants.
pub(crate) const TYPE_CLASS_TEXT: i32 = 0x0000_0001;
pub(crate) const TYPE_CLASS_NUMBER: i32 = 0x0000_0002;
pub(crate) const TYPE_CLASS_PHONE: i32 = 0x0000_0003;
pub(crate) const TYPE_TEXT_VARIATION_URI: i32 = 0x0000_0010;
pub(crate) const TYPE_TEXT_VARIATION_EMAIL_ADDRESS: i32 = 0x0000_0020;
pub(crate) const TYPE_TEXT_VARIATION_PASSWORD: i32 = 0x0000_0080;
pub(crate) const TYPE_TEXT_FLAG_CAP_CHARACTERS: i32 = 0x0000_1000;
pub(crate) const TYPE_TEXT_FLAG_CAP_WORDS: i32 = 0x0000_2000;
pub(crate) const TYPE_TEXT_FLAG_CAP_SENTENCES: i32 = 0x0000_4000;
pub(crate) const TYPE_TEXT_FLAG_AUTO_CORRECT: i32 = 0x0000_8000;
pub(crate) const TYPE_TEXT_FLAG_MULTI_LINE: i32 = 0x0002_0000;
pub(crate) const TYPE_TEXT_FLAG_NO_SUGGESTIONS: i32 = 0x0008_0000;
pub(crate) const TYPE_NUMBER_VARIATION_PASSWORD: i32 = 0x0000_0010;
pub(crate) const TYPE_NUMBER_FLAG_DECIMAL: i32 = 0x0000_2000;

// Android `android.view.inputmethod.EditorInfo` constants.
pub(crate) const IME_ACTION_SEARCH: i32 = 0x0000_0003;
pub(crate) const IME_ACTION_DONE: i32 = 0x0000_0006;
pub(crate) const IME_FLAG_NO_PERSONALIZED_LEARNING: i32 = 0x0100_0000;
pub(crate) const IME_FLAG_NO_FULLSCREEN: i32 = 0x0200_0000;
pub(crate) const IME_FLAG_NO_EXTRACT_UI: i32 = 0x1000_0000;

/// Maps a Rune [`Autofill`] hint to Android's canonical `View.AUTOFILL_HINT_*` / AndroidX
/// `HintConstants.AUTOFILL_HINT_*` string literal (compatible with pure Android SDK API 26+
/// without requiring an AndroidX dependency).
///
/// Returns `None` for [`Autofill::Off`] (handled via `IMPORTANT_FOR_AUTOFILL_NO`) and for variants
/// with no standard Android autofill hint constant (`Organization`, `Url`).
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) const fn android_autofill_hint(autofill: Autofill) -> Option<&'static str> {
    match autofill {
        Autofill::Off => None,
        Autofill::Username => Some("username"),
        Autofill::Email => Some("emailAddress"),
        Autofill::CurrentPassword => Some("password"),
        Autofill::NewPassword => Some("newPassword"),
        Autofill::OneTimeCode => Some("smsOTPCode"),
        Autofill::Name => Some("personName"),
        Autofill::GivenName => Some("personGivenName"),
        Autofill::FamilyName => Some("personFamilyName"),
        Autofill::Organization => None,
        Autofill::Tel => Some("phoneNumber"),
        Autofill::Url => None,
        Autofill::StreetAddress => Some("streetAddress"),
        Autofill::PostalCode => Some("postalCode"),
    }
}

/// Android `EditorInfo` and autofill attributes for an active editable text field or
/// `El::ime_cursor` host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EditorConfig {
    pub(crate) input_type: i32,
    pub(crate) ime_options: i32,
    pub(crate) autofill: Option<Autofill>,
    /// Whether the active editor accepts rich image/GIF content via
    /// `EditorInfo.contentMimeTypes` and `InputConnection.commitContent`. Always `false` for
    /// secure password/PIN fields.
    pub(crate) accepts_content: bool,
}

impl EditorConfig {
    /// Default multi-line text keyboard configuration used by multi-line `InputMode::Text`
    /// fields and app-owned `El::ime_cursor` editors.
    pub(crate) const fn default_multiline() -> Self {
        Self {
            input_type: TYPE_CLASS_TEXT | TYPE_TEXT_FLAG_MULTI_LINE,
            ime_options: IME_FLAG_NO_EXTRACT_UI | IME_FLAG_NO_FULLSCREEN,
            autofill: None,
            accepts_content: false,
        }
    }

    /// Returns a copy of this configuration with `accepts_content` set to `accepts`.
    pub(crate) const fn with_accepts_content(mut self, accepts: bool) -> Self {
        self.accepts_content = accepts;
        self
    }

    /// Returns a copy of this configuration with `IME_FLAG_NO_PERSONALIZED_LEARNING` set when
    /// `private` is `true` (keeping it set if already enabled for a secure field).
    pub(crate) const fn with_private_input(mut self, private: bool) -> Self {
        if private {
            self.ime_options |= IME_FLAG_NO_PERSONALIZED_LEARNING;
        }
        self
    }

    /// Returns the Android autofill hint string for `self.autofill`, if any.
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) const fn autofill_hint(self) -> Option<&'static str> {
        match self.autofill {
            Some(hint) => android_autofill_hint(hint),
            None => None,
        }
    }

    /// Whether autofill is explicitly disabled (`El::autofill(Autofill::Off)`).
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) const fn autofill_off(self) -> bool {
        matches!(self.autofill, Some(Autofill::Off))
    }
}

/// Snapshot of Android soft-keyboard state sampled from `RuntimeCore` after a frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct EditorSnapshot {
    /// Active soft-keyboard configuration, or `None` when no editable field wants the keyboard.
    pub(crate) config: Option<EditorConfig>,
    /// Physical-pixel bounding box `[left, top, right, bottom]` of the focused editable text
    /// field relative to the view origin, for anchoring Android's virtual autofill structure.
    /// Kept outside [`EditorConfig`] so scrolling never restarts the input connection.
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) bounds_px: Option<[i32; 4]>,
    /// Whether the runtime requested an input-method reset since the previous frame (focus moved
    /// between fields or composition was finished externally).
    pub(crate) reset: bool,
    /// Whether a finger tap landed on an editable text field since the previous frame, so the
    /// host can re-show a keyboard hidden by Back while the field kept focus.
    pub(crate) field_tap: bool,
}

/// Maps Rune's `InputMode`, `single_line`, `El::secure`, and `El::autofill` state to Android's
/// `EditorInfo.inputType`, `EditorInfo.imeOptions`, and autofill hint (without rich-content
/// MIME advertisement).
///
/// Returns `None` for `InputMode::None` so no soft keyboard is raised while hardware keyboard
/// events continue to arrive through `RuneView.onKeyDown`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const fn editor_config(
    mode: InputMode,
    single_line: bool,
    secure: bool,
    autofill: Option<Autofill>,
) -> Option<EditorConfig> {
    editor_config_with_content(mode, single_line, secure, autofill, false, None, None)
}

/// Maps Rune's `InputMode`, `single_line`, `El::secure`, `El::autofill`, and rich-content
/// opt-in state to Android's `EditorInfo`. Secure password/PIN fields always clamp
/// `accepts_content` to `false`.
pub(crate) const fn editor_config_with_content(
    mode: InputMode,
    single_line: bool,
    secure: bool,
    autofill: Option<Autofill>,
    accepts_content: bool,
    autocapitalize: Option<Autocapitalize>,
    autocorrect: Option<bool>,
) -> Option<EditorConfig> {
    if matches!(mode, InputMode::None) {
        return None;
    }

    let mut input_type = if secure {
        match mode {
            InputMode::Numeric => TYPE_CLASS_NUMBER | TYPE_NUMBER_VARIATION_PASSWORD,
            InputMode::Decimal => {
                TYPE_CLASS_NUMBER | TYPE_NUMBER_VARIATION_PASSWORD | TYPE_NUMBER_FLAG_DECIMAL
            }
            InputMode::Text
            | InputMode::Email
            | InputMode::Url
            | InputMode::Search
            | InputMode::Tel => {
                let base = TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_PASSWORD;
                if single_line || matches!(mode, InputMode::Search) {
                    base
                } else {
                    base | TYPE_TEXT_FLAG_MULTI_LINE
                }
            }
            InputMode::None => unreachable!(),
        }
    } else {
        match mode {
            InputMode::Text => {
                if single_line {
                    TYPE_CLASS_TEXT
                } else {
                    TYPE_CLASS_TEXT | TYPE_TEXT_FLAG_MULTI_LINE
                }
            }
            InputMode::Email => TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_EMAIL_ADDRESS,
            InputMode::Url => TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_URI,
            InputMode::Search => TYPE_CLASS_TEXT,
            InputMode::Numeric => TYPE_CLASS_NUMBER,
            InputMode::Decimal => TYPE_CLASS_NUMBER | TYPE_NUMBER_FLAG_DECIMAL,
            InputMode::Tel => TYPE_CLASS_PHONE,
            InputMode::None => unreachable!(),
        }
    };

    // Apply text-class flags only to non-secure `TYPE_CLASS_TEXT` fields: `TYPE_TEXT_FLAG_CAP_*`
    // overlaps `TYPE_NUMBER_FLAG_SIGNED` (0x1000) and `TYPE_NUMBER_FLAG_DECIMAL` (0x2000).
    if !secure && (input_type & 0x0f) == TYPE_CLASS_TEXT {
        if let Some(cap) = autocapitalize {
            input_type &= !(TYPE_TEXT_FLAG_CAP_CHARACTERS
                | TYPE_TEXT_FLAG_CAP_WORDS
                | TYPE_TEXT_FLAG_CAP_SENTENCES);
            input_type |= match cap {
                Autocapitalize::None => 0,
                Autocapitalize::Characters => TYPE_TEXT_FLAG_CAP_CHARACTERS,
                Autocapitalize::Words => TYPE_TEXT_FLAG_CAP_WORDS,
                Autocapitalize::Sentences => TYPE_TEXT_FLAG_CAP_SENTENCES,
            };
        }
        if let Some(correct) = autocorrect {
            if correct {
                input_type =
                    (input_type & !TYPE_TEXT_FLAG_NO_SUGGESTIONS) | TYPE_TEXT_FLAG_AUTO_CORRECT;
            } else {
                input_type =
                    (input_type & !TYPE_TEXT_FLAG_AUTO_CORRECT) | TYPE_TEXT_FLAG_NO_SUGGESTIONS;
            }
        }
    }

    let mut ime_options = IME_FLAG_NO_EXTRACT_UI | IME_FLAG_NO_FULLSCREEN;
    if secure {
        ime_options |= IME_FLAG_NO_PERSONALIZED_LEARNING;
    }
    if matches!(mode, InputMode::Search) {
        ime_options |= IME_ACTION_SEARCH;
    } else if single_line {
        ime_options |= IME_ACTION_DONE;
    }

    Some(EditorConfig {
        input_type,
        ime_options,
        autofill,
        accepts_content: !secure && accepts_content,
    })
}

/// Returns the active Android `EditorConfig` for `rt`, if an editable text field (including a
/// secure password/PIN field) or an app-owned `El::ime_cursor` wants a soft keyboard.
pub(crate) fn active_editor_config(rt: &RuntimeCore) -> Option<EditorConfig> {
    if let Some((mode, single_line, secure)) = rt.focused_editable_input() {
        return editor_config_with_content(
            mode,
            single_line,
            secure,
            rt.focused_editable_autofill(),
            rt.focused_editable_accepts_content(),
            rt.focused_editable_autocapitalize(),
            rt.focused_editable_autocorrect(),
        )
        .map(|cfg| cfg.with_private_input(rt.focused_editable_private_input()));
    }
    rt.ime_area.map(|_| {
        EditorConfig::default_multiline()
            .with_accepts_content(rt.accepts_commit_content())
            .with_private_input(rt.ime_private())
    })
}

/// Samples the current Android soft-keyboard configuration and consumes pending `ime_reset` and
/// `take_field_tap` flags from `rt`.
pub(crate) fn sample_editor(rt: &mut RuntimeCore) -> EditorSnapshot {
    let reset = std::mem::take(&mut rt.edit.ime_reset);
    let field_tap = rt.take_field_tap();
    let config = active_editor_config(rt);
    let bounds_px = config.and_then(|_| rt.focused_editable_bounds_px());
    EditorSnapshot {
        config,
        bounds_px,
        reset,
        field_tap,
    }
}
