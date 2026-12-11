//! HTML `inputmode` and `autocomplete` hints, captured model flags, line geometry, and [`InputSpec`].

use super::*;

macro_rules! html_token_enum {
    ($(
        $(#[$emeta:meta])*
        pub enum $Name:ident ($doc:literal) {
            $( $(#[$vmeta:meta])* $Variant:ident => $html:literal, )+
        }
    )*) => {
        $(
            $(#[$emeta])*
            pub enum $Name {
                $( $(#[$vmeta])* $Variant, )+
            }

            impl $Name {
                #[doc = $doc]
                pub const fn as_html(self) -> &'static str {
                    match self {
                        $( Self::$Variant => $html, )+
                    }
                }
            }
        )*
    };
}

html_token_enum! {
    /// Virtual keyboard layout and text-input mode hint ([`El::input_mode`]), following HTML's
    /// `inputmode` attribute.
    ///
    /// Defaults to [`InputMode::Text`]. On the web this configures the hidden editing input's
    /// `inputMode`, `type` (where selection-safe), `autocapitalize`, `autocorrect`, `spellcheck`,
    /// and `enterKeyHint`; mobile and desktop IME hosts can map it directly to native soft-keyboard
    /// types or content purposes.
    ///
    /// ```
    /// # use rune::{InputMode, TextEdit, TextStyle, text_input};
    /// # let edit = TextEdit::default();
    /// let field = text_input(&edit, TextStyle::new(14.0, 400.0))
    ///     .single_line()
    ///     .input_mode(InputMode::Email);
    /// ```
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub enum InputMode ("The corresponding HTML `inputmode` attribute value.") {
        /// Standard text keyboard (`inputmode="text"`).
        #[default]
        Text => "text",
        /// Email address keyboard with `@` and `.` (`inputmode="email"`), no autocapitalize or autocorrect.
        Email => "email",
        /// Web address keyboard with `/` and `.com` (`inputmode="url"`), no autocapitalize or autocorrect.
        Url => "url",
        /// Search keyboard with a Search submit key (`inputmode="search"`, `enterkeyhint="search"`).
        Search => "search",
        /// Integer numeric keypad (`inputmode="numeric"`), no autocapitalize or autocorrect.
        Numeric => "numeric",
        /// Decimal numeric keypad with a locale decimal separator (`inputmode="decimal"`).
        Decimal => "decimal",
        /// Telephone keypad (`inputmode="tel"`).
        Tel => "tel",
        /// Suppresses the virtual keyboard while still accepting hardware keyboard input (`inputmode="none"`).
        None => "none",
    }

    /// Browser and OS autofill hint for a text field ([`El::autofill`]), following HTML's
    /// `autocomplete` autofill tokens (distinct from ARIA's [`AutoComplete`], which describes
    /// inline/popup completion behaviour via `aria-autocomplete`).
    ///
    /// On the web, pairing a username or email field ([`Autofill::Username`] / [`Autofill::Email`])
    /// with a [`secure`](El::secure) password field ([`Autofill::CurrentPassword`] /
    /// [`Autofill::NewPassword`]) exposes both inside a hidden `<form>` so Safari AutoFill, Chrome
    /// Password Manager, Firefox Lockwise, and third-party password managers can offer and fill
    /// credentials into both fields simultaneously.
    ///
    /// ```
    /// # use rune::{Autofill, InputMode, TextEdit, TextStyle, text_input};
    /// # let edit = TextEdit::default();
    /// let email = text_input(&edit, TextStyle::new(14.0, 400.0))
    ///     .single_line()
    ///     .input_mode(InputMode::Email)
    ///     .autofill(Autofill::Username);
    /// ```
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum Autofill ("The corresponding HTML `autocomplete` attribute value.") {
        /// Disables browser autofill (`autocomplete="off"`).
        Off => "off",
        /// Account username or sign-in identifier (`autocomplete="username"`).
        Username => "username",
        /// Email address (`autocomplete="email"`).
        Email => "email",
        /// Existing account password (`autocomplete="current-password"`).
        CurrentPassword => "current-password",
        /// New password being created or changed (`autocomplete="new-password"`).
        NewPassword => "new-password",
        /// One-time verification code (`autocomplete="one-time-code"`).
        OneTimeCode => "one-time-code",
        /// Full name (`autocomplete="name"`).
        Name => "name",
        /// Given / first name (`autocomplete="given-name"`).
        GivenName => "given-name",
        /// Family / last name (`autocomplete="family-name"`).
        FamilyName => "family-name",
        /// Company or organization name (`autocomplete="organization"`).
        Organization => "organization",
        /// Telephone number (`autocomplete="tel"`).
        Tel => "tel",
        /// Website or profile URL (`autocomplete="url"`).
        Url => "url",
        /// Street address (`autocomplete="street-address"`).
        StreetAddress => "street-address",
        /// Postal or ZIP code (`autocomplete="postal-code"`).
        PostalCode => "postal-code",
    }
}

/// Snapshot of the app-owned [`TextEdit`] flags that focus sync inspects or writes,
/// captured before view-side modifiers (`.single_line()`, `.secure()`, `.revealed()`,
/// `.line_home_end()`, or inert virtual blurring) adjust `InputSpec::edit`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct InputModelFlags {
    pub(crate) focused: bool,
    pub(crate) composing: bool,
    pub(crate) single_line: bool,
    pub(crate) secure: bool,
    pub(crate) revealed: bool,
    pub(crate) line_home_end: bool,
}

impl InputModelFlags {
    #[inline]
    pub(crate) fn of(edit: &TextEdit) -> Self {
        Self {
            focused: edit.focused,
            composing: edit.is_composing(),
            single_line: edit.is_single_line(),
            secure: edit.is_secure(),
            revealed: edit.is_revealed(),
            line_home_end: edit.line_home_end(),
        }
    }
}

/// A line of a field's text as the app lays it out and draws it ([`El::text_geometry`]).
#[derive(Clone, Debug, PartialEq)]
pub struct TextGeometryLine {
    /// Its bytes in the field's shown text: the value, with an input method's composition at the
    /// caret. The lines cover it in order, each keeping the space or line break it ends at.
    pub range: std::ops::Range<usize>,
    /// Its box `[x, y, w, h]`, in points from the field's top-left.
    pub rect: [f32; 4],
    /// Where the caret goes before each of its characters and after the last, in points from the
    /// field's left: one more than its characters.
    pub carets: Vec<f32>,
}

impl TextGeometryLine {
    fn line_caret(&self, content: &str, at: usize) -> Option<[f32; 3]> {
        let k = content
            .get(self.range.start..at.min(content.len()))?
            .chars()
            .count();
        let x = *self.carets.get(k).or_else(|| self.carets.last())?;
        Some([x, self.rect[1], self.rect[3]])
    }

    /// The caret before byte `at` of `content` in `lines`: `[x, y, h]` in the field's points. A
    /// byte where one line ends and the next begins is the next line's start; the text's end is
    /// the last line's.
    pub(crate) fn caret(lines: &[TextGeometryLine], content: &str, at: usize) -> Option<[f32; 3]> {
        let l = lines
            .iter()
            .find(|l| at >= l.range.start && at < l.range.end)
            .or_else(|| {
                lines
                    .iter()
                    .rev()
                    .find(|l| at >= l.range.start && at <= l.range.end)
            })?;
        l.line_caret(content, at)
    }

    /// The caret after a run of text ending at byte `at`: where a line ends and the next begins,
    /// the end of the line the run is on, not the next line's start.
    pub(crate) fn caret_end(
        lines: &[TextGeometryLine],
        content: &str,
        at: usize,
    ) -> Option<[f32; 3]> {
        match lines
            .iter()
            .find(|l| at > l.range.start && at <= l.range.end)
        {
            Some(l) => l.line_caret(content, at),
            None => Self::caret(lines, content, at),
        }
    }

    /// 0-based visual line `(line, total)` holding display byte `at` with `side` affinity.
    /// At a soft-wrap boundary (preceding line does not end with `\n`), `Affinity::Upstream`
    /// resolves to the preceding line and `Affinity::Downstream` to the following line.
    pub(crate) fn visual_line(
        lines: &[TextGeometryLine],
        content: &str,
        at: usize,
        side: crate::text::parley::Affinity,
    ) -> Option<(usize, usize)> {
        use crate::text::parley::Affinity;
        let n = lines.len();
        if n == 0 {
            return None;
        }
        let ends_explicit = |l: &TextGeometryLine| {
            content
                .get(l.range.clone())
                .is_some_and(|s| s.ends_with('\n'))
        };
        for (li, l) in lines.iter().enumerate() {
            if l.range.start > l.range.end {
                continue;
            }
            if at < l.range.end {
                if at == l.range.start
                    && li > 0
                    && side == Affinity::Upstream
                    && !ends_explicit(&lines[li - 1])
                {
                    return Some((li - 1, n));
                }
                return Some((li, n));
            }
            if at == l.range.end {
                if li + 1 < n {
                    if !ends_explicit(l) && side == Affinity::Upstream {
                        return Some((li, n));
                    }
                    continue;
                }
                return Some((li, n));
            }
        }
        Some((n - 1, n))
    }
}

/// A text field bound to a [`TextEdit`] in app state.
#[derive(Clone)]
pub struct InputSpec {
    /// Text edits are immediate, but dependent layout (e.g. filtered results) may animate.
    pub animate_layout: bool,
    pub edit: TextEdit,
    pub placeholder: String,
    pub placeholder_color: Color,
    /// [`El::placeholder_font`]: the placeholder's own style, as CSS's `::placeholder`; else the field's.
    pub placeholder_style: Option<TextStyle>,
    pub caret: Color,
    pub selection: Color,
    /// One unwrapped line that scrolls sideways to keep the caret visible, like `<input>`.
    pub single_line: bool,
    /// [`El::max_len`] / [`El::input_budget`]: optional length budget override for the field.
    pub(crate) input_budget: Option<crate::edit::InputBudget>,
    /// `placeholder_color`, `caret` and `selection` came from [`El::placeholder`], [`El::caret`]
    /// and [`El::selection_color`]; otherwise they follow the field's text colour ([`El::color`],
    /// else [`Cx::foreground`](crate::Cx::foreground), else white).
    pub(crate) placeholder_inked: bool,
    pub(crate) caret_inked: bool,
    /// [`El::caret_blink`]: whether the focused caret blinks (on by default).
    pub(crate) caret_blink: bool,
    pub(crate) caret_style: Option<CaretStyle>,
    pub(crate) selection_inked: bool,
    pub(crate) model_flags: InputModelFlags,
    pub(crate) revealed_override: Option<bool>,
    pub(crate) line_home_end_override: Option<bool>,
    pub(crate) return_inserts_newline_override: Option<bool>,
    pub(crate) concealed_override: Option<Vec<std::ops::Range<usize>>>,
    pub(crate) replacements_override: Option<Vec<(std::ops::Range<usize>, String)>>,
    pub(crate) byte_order_override: Option<bool>,
    pub(crate) decorations: Vec<Span>,
    /// [`El::strike`] ranges over `edit.text`, mapped onto the drawn text with the spans.
    pub(crate) decoration_strikes: Vec<(u32, u32, Option<Color>)>,
    /// [`El::double_strike`] ranges over `edit.text`, mapped onto the drawn text with the spans.
    pub(crate) decoration_double_strikes: Vec<(u32, u32, Option<Color>)>,
    /// [`El::double_underline`] ranges over `edit.text`, mapped onto the drawn text with the spans.
    pub(crate) decoration_double_underlines: Vec<(u32, u32, Option<Color>)>,
    /// [`El::overline`] ranges over `edit.text`, mapped onto the drawn text with the spans.
    pub(crate) decoration_overlines: Vec<(u32, u32, Option<Color>)>,
    /// [`El::text_decoration`] ranges over `edit.text`, mapped onto the drawn text with the spans.
    pub(crate) decoration_lines: Vec<crate::text::TextDecoration>,
    /// [`El::line_fills`] ranges over `edit.text`, mapped onto the drawn text with the spans.
    pub(crate) line_fills: Vec<LineFill>,
    /// [`El::line_widget`] slots anchored at model bytes of `edit.text`, shifted across IME preedit.
    pub(crate) line_widgets: Vec<crate::text::LineWidgetRun>,
    /// [`El::line_layouts`] committed per-source-line overrides, remapped across IME preedit.
    pub(crate) line_layouts: Vec<crate::text::LineLayout>,
    /// [`El::no_wrap_range`] / [`El::no_wrap_ranges`] ranges over `edit.text`, mapped onto the drawn text.
    pub(crate) no_wrap_ranges: Vec<(u32, u32)>,
    pub(crate) rich_style: crate::edit::RichStyle,
    pub(crate) code_block_style: crate::edit::CodeBlockStyle,
    pub(crate) pill_icon: Option<PillIconFn>,
    pub(crate) pill_image: Option<PillImageFn>,
    pub(crate) pill_inline_image: Option<PillInlineImageFn>,
    pub(crate) pill_style: Option<PillStyleFn>,
    pub(crate) pill_copy_text: Option<PillCopyTextFn>,
    pub(crate) on_pill_press: Option<PillPressFn>,
    pub(crate) on_pill_secondary: Option<PillSecondaryFn>,
    pub(crate) on_input_press: Option<InputPressFn>,
    pub(crate) access: Option<EditFn>,
    pub(crate) submit: Option<PressFn>,
    pub(crate) key: Option<InputKeyFn>,
    pub(crate) change: Option<PressFn>,
    pub(crate) selection_change: Option<PressFn>,
    pub(crate) paste: Option<InputPasteFn>,
    pub(crate) copy: Option<InputCopyFn>,
    pub(crate) field_menu: Option<(FieldMenuBuildFn, FieldMenuPickFn)>,
    /// [`El::without_field_menu`]: suppress the built-in context menu while keeping secondary-click editing.
    pub(crate) field_menu_disabled: bool,
    /// `El::spellcheck`: the platform's checker marks misspelled words.
    pub(crate) spellcheck: bool,
    /// [`El::reveal_caret_on_focus`]: scroll enclosing viewports to the caret when this field gains focus.
    pub(crate) reveal_caret_on_focus: bool,
    /// [`El::select_all_on_focus`]: select all text on keyboard, autofocus, or programmatic focus.
    pub(crate) select_all_on_focus: bool,
    /// `El::read_only`: mirrors read-only state onto offscreen virtual inputs.
    pub(crate) read_only: bool,
    /// `El::local_only`: mirrors local-only state onto offscreen virtual inputs.
    pub(crate) local_only: bool,
    /// [`El::selection_style`]: the selection's highlight and ink, by window focus, over `selection`.
    pub(crate) selection_style: Option<SelectionStyle>,
    /// [`El::input_mode`]: virtual keyboard / input mode hint (HTML `inputmode`).
    pub(crate) input_mode: InputMode,
    /// [`El::autofill`]: browser/OS autofill hint (HTML `autocomplete`).
    pub(crate) autofill: Option<Autofill>,
    /// [`El::text_geometry`]: where the app draws the field's characters.
    pub(crate) geometry: Option<std::sync::Arc<[TextGeometryLine]>>,
}

impl InputSpec {
    #[inline]
    pub(crate) fn has_pixel_closures(&self) -> bool {
        self.pill_image.is_some() || self.pill_inline_image.is_some()
    }

    #[inline]
    pub(crate) fn clear_pixel_closures(&mut self) {
        self.pill_image = None;
        self.pill_inline_image = None;
    }
}

impl std::fmt::Debug for InputSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InputSpec")
            .field("animate_layout", &self.animate_layout)
            .field("edit", &self.edit)
            .field("placeholder", &self.placeholder)
            .field("placeholder_color", &self.placeholder_color)
            .field("caret", &self.caret)
            .field("selection", &self.selection)
            .field("single_line", &self.single_line)
            .finish_non_exhaustive()
    }
}
