//! HTML `inputmode`, `enterkeyhint`, and `autocomplete` hints, captured model flags, line geometry, and [`InputSpec`].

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

    /// Action label hint for the virtual keyboard's Enter / Return key ([`El::enter_key_hint`]),
    /// following HTML's `enterkeyhint` attribute.
    ///
    /// Defaults to `None`. On the web, [`InputMode::Search`] implies `enterkeyhint="search"` when
    /// no explicit hint is set, while an explicit `enter_key_hint` overrides it (on both plain and
    /// [`secure`](El::secure) fields).
    ///
    /// ```
    /// # use rune::{EnterKeyHint, TextEdit, TextStyle, text_input};
    /// # let edit = TextEdit::default();
    /// let composer = text_input(&edit, TextStyle::new(14.0, 400.0))
    ///     .enter_key_hint(EnterKeyHint::Send);
    /// ```
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum EnterKeyHint ("The corresponding HTML `enterkeyhint` attribute value.") {
        /// Inserts a new line (`enterkeyhint="enter"`).
        Enter => "enter",
        /// Finishes editing and closes the virtual keyboard (`enterkeyhint="done"`).
        Done => "done",
        /// Navigates to the entered target or URL (`enterkeyhint="go"`).
        Go => "go",
        /// Moves focus to the next field (`enterkeyhint="next"`).
        Next => "next",
        /// Moves focus to the previous field (`enterkeyhint="previous"`).
        Previous => "previous",
        /// Submits a search query (`enterkeyhint="search"`).
        Search => "search",
        /// Delivers the text to its target, such as a chat message (`enterkeyhint="send"`).
        Send => "send",
    }

    /// Virtual keyboard auto-capitalization mode for a text field ([`El::autocapitalize`]),
    /// following HTML's `autocapitalize` attribute.
    ///
    /// Defaults to unset on the element, preserving each platform's [`InputMode`] default.
    /// Ignored on [`El::secure`] password and PIN fields.
    ///
    /// ```
    /// # use rune::{Autocapitalize, TextEdit, TextStyle, text_input};
    /// # let edit = TextEdit::default();
    /// let username = text_input(&edit, TextStyle::new(14.0, 400.0))
    ///     .single_line()
    ///     .autocapitalize(Autocapitalize::None);
    /// ```
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum Autocapitalize ("The corresponding HTML `autocapitalize` attribute value.") {
        /// Disables automatic capitalization (`autocapitalize="none"`).
        None => "none",
        /// Capitalizes the first letter of each word (`autocapitalize="words"`).
        Words => "words",
        /// Capitalizes the first letter of each sentence (`autocapitalize="sentences"`).
        Sentences => "sentences",
        /// Capitalizes every character (`autocapitalize="characters"`).
        Characters => "characters",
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

    /// Resolves `(visual_line_index, [x, y, h])` for display byte `at` with `side` affinity in
    /// field-local logical points, using the visual line chosen by [`Self::visual_line`] so a
    /// shared soft-wrap boundary returns the preceding line's end X for `Affinity::Upstream` and
    /// the following line's start X for `Affinity::Downstream`.
    pub(crate) fn caret_with_affinity(
        lines: &[TextGeometryLine],
        content: &str,
        at: usize,
        side: crate::text::Affinity,
    ) -> Option<(usize, [f32; 3])> {
        let (li, _) = Self::visual_line(lines, content, at, side)?;
        let l = lines.get(li)?;
        let clamped = at.clamp(l.range.start, l.range.end).min(content.len());
        let caret = l.line_caret(content, clamped)?;
        Some((li, caret))
    }

    /// 0-based visual line `(line, total)` holding display byte `at` with `side` affinity.
    /// At a soft-wrap boundary (preceding line does not end with `\n`), `Affinity::Upstream`
    /// resolves to the preceding line and `Affinity::Downstream` to the following line.
    pub(crate) fn visual_line(
        lines: &[TextGeometryLine],
        content: &str,
        at: usize,
        side: crate::text::Affinity,
    ) -> Option<(usize, usize)> {
        use crate::text::Affinity;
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
    /// [`El::viewport_text_fill`]: override for viewport-bounded background shaping and off-screen eviction (`None` auto-enables at `>= 64 KiB`).
    pub(crate) viewport_text_fill: Option<bool>,
    pub(crate) decorations: SharedSpans,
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
    /// [`El::text_highlight`] ranges and collapsed caret markers over `edit.text`, shifted across
    /// concealed ranges and active IME preedit.
    pub(crate) highlights: Vec<crate::text::TextHighlight>,
    /// [`El::line_fills`] ranges over `edit.text`, mapped onto the drawn text with the spans.
    pub(crate) line_fills: Vec<LineFill>,
    /// [`El::line_widget`] slots anchored at model bytes of `edit.text`, shifted across IME preedit.
    pub(crate) line_widgets: Vec<crate::text::LineWidgetRun>,
    /// [`El::line_layouts`] committed per-source-line overrides, remapped across IME preedit.
    pub(crate) line_layouts: Vec<crate::text::LineLayout>,
    /// [`El::no_wrap_range`] / [`El::no_wrap_ranges`] ranges over `edit.text`, mapped onto the drawn text.
    pub(crate) no_wrap_ranges: Vec<(u32, u32)>,
    /// [`El::span_family`] / [`El::span_style`] overrides over `edit.text`, mapped onto the drawn text.
    pub(crate) span_styles: Vec<crate::text::SpanStyle>,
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
    /// [`El::spellcheck_skip`] / [`El::spellcheck_skip_range`]: sorted, disjoint UTF-8 byte ranges
    /// in `edit.text` excluded from spellchecking (paint marks, context-menu suggestions, and
    /// accessibility spelling-error runs).
    pub(crate) spellcheck_skip: Vec<(u32, u32)>,
    /// [`El::reveal_caret_on_focus`]: scroll enclosing viewports to the caret when this field gains focus.
    pub(crate) reveal_caret_on_focus: bool,
    /// [`El::select_all_on_focus`]: select all text on keyboard, autofocus, or programmatic focus.
    pub(crate) select_all_on_focus: bool,
    /// [`El::drag_selection`]: dragging a non-empty selection moves/copies text or starts an OS text drag.
    pub(crate) drag_selection: bool,
    /// [`El::accepts_text_drop`]: built-in plain-text drag-and-drop insertion into this field.
    pub(crate) accepts_text_drop: bool,
    /// [`El::multi_caret_click`]: modifier key mode for additive pointer multi-caret clicks/drags.
    pub(crate) multi_caret_click: MultiCaretClick,
    /// `El::read_only`: mirrors read-only state onto offscreen virtual inputs.
    pub(crate) read_only: bool,
    /// `El::selectable`: opts a read-only field into selectable-text demotion for `El::selection_group`.
    pub(crate) selectable: bool,
    /// `El::local_only`: mirrors local-only state onto offscreen virtual inputs.
    pub(crate) local_only: bool,
    /// `El::secure`: mirrors inherited secure ancestry onto offscreen virtual inputs.
    pub(crate) secure: bool,
    /// [`El::selection_style`]: the selection's highlight and ink, by window focus, over `selection`.
    pub(crate) selection_style: Option<SelectionStyle>,
    /// [`El::input_mode`]: virtual keyboard / input mode hint (HTML `inputmode`).
    pub(crate) input_mode: InputMode,
    /// [`El::enter_key_hint`]: virtual keyboard Enter/Return key action hint (HTML `enterkeyhint`).
    pub(crate) enter_key_hint: Option<EnterKeyHint>,
    /// [`El::autofill`]: browser/OS autofill hint (HTML `autocomplete`).
    pub(crate) autofill: Option<Autofill>,
    /// [`El::autocapitalize`]: virtual keyboard auto-capitalization override (HTML `autocapitalize`).
    pub(crate) autocapitalize: Option<Autocapitalize>,
    /// [`El::autocorrect`]: virtual keyboard autocorrection, suggestions, and smart punctuation override.
    pub(crate) autocorrect: Option<bool>,
    /// [`El::text_substitutions`] / [`El::smart_quotes`] / [`El::smart_dashes`] /
    /// [`El::text_replacement`]: explicit text-substitution settings (`None` leaves the model's
    /// own `TextEdit::substitutions` untouched, off by default).
    pub(crate) substitutions_override: Option<crate::edit::TextSubstitutions>,
    /// Optional per-field text replacement entries applied ahead of system text replacements.
    pub(crate) text_replacements: Option<std::sync::Arc<[crate::edit::TextReplacement]>>,
    /// [`El::text_geometry`]: where the app draws the field's characters.
    pub(crate) geometry: Option<std::sync::Arc<[TextGeometryLine]>>,
}

impl InputSpec {
    /// Effective text-substitution flags after enforcing automatic suppression on secure/password
    /// fields and non-prose input modes (`Email`, `Url`, `Numeric`, `Decimal`, `Tel`, `None`).
    #[inline]
    pub(crate) fn effective_substitutions(
        &self,
        model: crate::edit::TextSubstitutions,
    ) -> crate::edit::TextSubstitutions {
        if self.edit.is_secure() || !matches!(self.input_mode, InputMode::Text | InputMode::Search) {
            return crate::edit::TextSubstitutions::NONE;
        }
        self.substitutions_override.unwrap_or(model)
    }

    #[inline]
    pub(crate) fn has_pixel_closures(&self) -> bool {
        self.pill_image.is_some() || self.pill_inline_image.is_some()
    }

    #[inline]
    pub(crate) fn clear_pixel_closures(&mut self) {
        self.pill_image = None;
        self.pill_inline_image = None;
    }

    /// Whether model UTF-8 byte range `(a, b)` in `self.edit.text` overlaps any explicit
    /// [`El::spellcheck_skip`] range or any atomic [`Mark::Pill`](crate::Mark::Pill) chip.
    pub(crate) fn is_spellcheck_skipped(&self, a: usize, b: usize) -> bool {
        if a >= b {
            return true;
        }
        if self.is_spellcheck_explicitly_skipped(a, b) {
            return true;
        }
        !self.edit.is_plain() && self.edit.pills().any(|(r, _)| r.start < b && a < r.end)
    }

    /// Whether model UTF-8 byte range `(a, b)` overlaps any explicit [`El::spellcheck_skip`] range.
    pub(crate) fn is_spellcheck_explicitly_skipped(&self, a: usize, b: usize) -> bool {
        if a >= b || self.spellcheck_skip.is_empty() {
            return false;
        }
        let idx = self.spellcheck_skip.partition_point(|&(_, end)| (end as usize) <= a);
        self.spellcheck_skip.get(idx).is_some_and(|&(start, _)| (start as usize) < b)
    }

    /// Whether the entire model slice `from..to` is covered by a single skipped range or pill,
    /// avoiding a spell-checker query altogether.
    pub(crate) fn is_spellcheck_slice_fully_skipped(&self, from: usize, to: usize) -> bool {
        if from >= to {
            return true;
        }
        let idx = self.spellcheck_skip.partition_point(|&(_, end)| (end as usize) < to);
        if self
            .spellcheck_skip
            .get(idx)
            .is_some_and(|&(start, end)| (start as usize) <= from && (end as usize) >= to)
        {
            return true;
        }
        !self.edit.is_plain() && self.edit.pills().any(|(r, _)| r.start <= from && r.end >= to)
    }

    /// Active misspelled model byte ranges in `self.edit.text`, filtered by
    /// [`El::spellcheck_skip`], atomic [`Mark::Pill`](crate::Mark::Pill) ranges, and optional
    /// typing-pause caret offset. Always empty when spellcheck is off, the field is secure,
    /// read-only, or actively composing IME preedit.
    pub(crate) fn active_misspelled_ranges(
        &self,
        read_only: bool,
        wake: Option<&std::sync::Arc<crate::live::Wake>>,
        pause_caret: Option<usize>,
    ) -> Vec<(usize, usize)> {
        let e = &self.edit;
        if !self.spellcheck || e.is_secure() || read_only || e.preedit().is_some() {
            return Vec::new();
        }
        if self.is_spellcheck_slice_fully_skipped(0, e.text.len()) {
            return Vec::new();
        }
        crate::spell::misspelled(&e.text, wake)
            .iter()
            .copied()
            .filter(|&(a, b)| {
                !self.is_spellcheck_skipped(a, b) && pause_caret.is_none_or(|c| c < a || c > b)
            })
            .collect()
    }
}

/// Modifier key mode for adding or toggling carets with a pointer click in a [`text_input`]
/// ([`El::multi_caret_click`]).
///
/// Defaults to [`MultiCaretClick::Off`] on plain text fields and [`MultiCaretClick::Primary`] on
/// code editors. Accepts `bool` via `From<bool>` (`false => Off`, `true => Primary`).
///
/// ```
/// # use rune::{MultiCaretClick, TextEdit, TextStyle, text_input};
/// # let edit = TextEdit::default();
/// let field = text_input(&edit, TextStyle::new(14.0, 400.0))
///     .multi_caret_click(MultiCaretClick::Primary);
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MultiCaretClick {
    /// Pointer clicks always replace the selection (default for ordinary text fields).
    #[default]
    Off,
    /// Primary modifier + click (`⌘+click` on macOS, `Ctrl+click` on Windows and Linux) adds a
    /// caret or toggles an existing collapsed caret off.
    Primary,
    /// `Alt+click` (`Option+click` on macOS) adds a caret or toggles an existing collapsed caret
    /// off.
    Alt,
}

impl From<bool> for MultiCaretClick {
    #[inline]
    fn from(on: bool) -> Self {
        if on { Self::Primary } else { Self::Off }
    }
}

impl InputSpec {
    pub(crate) fn new(edit: TextEdit, model_flags: InputModelFlags) -> Self {
        crate::runtime::hooks::register_edit();
        Self {
            animate_layout: false,
            edit,
            placeholder: String::new(),
            placeholder_color: Color::WHITE.alpha(0.4),
            placeholder_style: None,
            caret: Color::WHITE,
            selection: DEFAULT_SELECTION,
            single_line: false,
            input_budget: None,
            placeholder_inked: false,
            caret_inked: false,
            caret_blink: true,
            caret_style: None,
            selection_inked: false,
            model_flags,
            revealed_override: None,
            line_home_end_override: None,
            return_inserts_newline_override: None,
            concealed_override: None,
            replacements_override: None,
            byte_order_override: None,
            viewport_text_fill: None,
            decorations: SharedSpans::EMPTY,
            decoration_strikes: Vec::new(),
            decoration_double_strikes: Vec::new(),
            decoration_double_underlines: Vec::new(),
            decoration_overlines: Vec::new(),
            decoration_lines: Vec::new(),
            highlights: Vec::new(),
            line_fills: Vec::new(),
            line_widgets: Vec::new(),
            line_layouts: Vec::new(),
            no_wrap_ranges: Vec::new(),
            span_styles: Vec::new(),
            rich_style: crate::edit::RichStyle::default(),
            code_block_style: crate::edit::CodeBlockStyle::DEFAULT,
            pill_icon: None,
            pill_image: None,
            pill_inline_image: None,
            pill_style: None,
            pill_copy_text: None,
            on_pill_press: None,
            on_pill_secondary: None,
            on_input_press: None,
            access: None,
            submit: None,
            key: None,
            change: None,
            selection_change: None,
            paste: None,
            copy: None,
            field_menu: None,
            field_menu_disabled: false,
            spellcheck: false,
            spellcheck_skip: Vec::new(),
            reveal_caret_on_focus: false,
            select_all_on_focus: false,
            drag_selection: true,
            accepts_text_drop: true,
            multi_caret_click: MultiCaretClick::Off,
            read_only: false,
            selectable: false,
            local_only: false,
            secure: false,
            selection_style: None,
            input_mode: InputMode::Text,
            enter_key_hint: None,
            autofill: None,
            autocapitalize: None,
            autocorrect: None,
            substitutions_override: None,
            text_replacements: None,
            geometry: None,
        }
    }
}

impl InputSpec {
    /// Resets every non-`edit` field to match [`InputSpec::new`], dropping all closures, vectors,
    /// and overrides strictly outside any pool borrow while keeping `edit.text`'s heap capacity.
    /// Returns `false` if `self.edit.is_secure()` so secure specs drop and wipe immediately.
    pub(crate) fn reset_for_pool(&mut self) -> bool {
        if self.secure || !self.edit.reset_for_non_secure_pool() {
            return false;
        }
        self.animate_layout = false;
        self.placeholder = String::new();
        self.placeholder_color = Color::WHITE.alpha(0.4);
        self.placeholder_style = None;
        self.caret = Color::WHITE;
        self.selection = DEFAULT_SELECTION;
        self.single_line = false;
        self.input_budget = None;
        self.placeholder_inked = false;
        self.caret_inked = false;
        self.caret_blink = true;
        self.caret_style = None;
        self.selection_inked = false;
        self.model_flags = InputModelFlags::default();
        self.revealed_override = None;
        self.line_home_end_override = None;
        self.return_inserts_newline_override = None;
        self.concealed_override = None;
        self.replacements_override = None;
        self.byte_order_override = None;
        self.viewport_text_fill = None;
        self.decorations = SharedSpans::EMPTY;
        self.decoration_strikes = Vec::new();
        self.decoration_double_strikes = Vec::new();
        self.decoration_double_underlines = Vec::new();
        self.decoration_overlines = Vec::new();
        self.decoration_lines = Vec::new();
        self.highlights = Vec::new();
        self.line_fills = Vec::new();
        self.line_widgets = Vec::new();
        self.line_layouts = Vec::new();
        self.no_wrap_ranges = Vec::new();
        self.span_styles = Vec::new();
        self.rich_style = crate::edit::RichStyle::default();
        self.code_block_style = crate::edit::CodeBlockStyle::DEFAULT;
        self.pill_icon = None;
        self.pill_image = None;
        self.pill_inline_image = None;
        self.pill_style = None;
        self.pill_copy_text = None;
        self.on_pill_press = None;
        self.on_pill_secondary = None;
        self.on_input_press = None;
        self.access = None;
        self.submit = None;
        self.key = None;
        self.change = None;
        self.selection_change = None;
        self.paste = None;
        self.copy = None;
        self.field_menu = None;
        self.field_menu_disabled = false;
        self.spellcheck = false;
        self.spellcheck_skip = Vec::new();
        self.reveal_caret_on_focus = false;
        self.select_all_on_focus = false;
        self.drag_selection = true;
        self.accepts_text_drop = true;
        self.multi_caret_click = MultiCaretClick::Off;
        self.read_only = false;
        self.selectable = false;
        self.local_only = false;
        self.secure = false;
        self.selection_style = None;
        self.input_mode = InputMode::Text;
        self.enter_key_hint = None;
        self.autofill = None;
        self.autocapitalize = None;
        self.autocorrect = None;
        self.substitutions_override = None;
        self.text_replacements = None;
        self.geometry = None;
        true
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
