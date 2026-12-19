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
#[doc(hidden)] pub struct InputModelFlags {
    pub focused: bool,
    #[doc(hidden)] pub composing: bool,
    pub single_line: bool,
    #[doc(hidden)] pub secure: bool,
    pub revealed: bool,
    #[doc(hidden)] pub line_home_end: bool,
}

impl InputModelFlags {
    #[inline]
    #[doc(hidden)] pub fn of(edit: &TextEdit) -> Self {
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
    #[doc(hidden)] pub fn caret(lines: &[TextGeometryLine], content: &str, at: usize) -> Option<[f32; 3]> {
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
    #[doc(hidden)] pub fn caret_end(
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
    #[doc(hidden)] pub fn caret_with_affinity(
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
    #[doc(hidden)] pub fn visual_line(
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
///
/// The detached [`TextEdit`] snapshot lives behind [`crate::cold::SharedBox`] so cloning a
/// non-secure `InputSpec` during borrowed `memo`/`region` flattening shares the backing buffer
/// (and preserves its `(ptr, len)` edit hint and certified hash) while keeping per-node styling
/// and override flags independent. Secure snapshots are always deep-cloned on clone/flatten.
pub struct InputSpec {
    /// Text edits are immediate, but dependent layout (e.g. filtered results) may animate.
    pub animate_layout: bool,
    pub edit: crate::cold::SharedBox<TextEdit>,
    pub placeholder: String,
    pub placeholder_color: Color,
    /// [`El::placeholder_font`]: the placeholder's own style, as CSS's `::placeholder`; else the field's.
    pub placeholder_style: Option<TextStyle>,
    pub caret: Color,
    pub selection: Color,
    /// One unwrapped line that scrolls sideways to keep the caret visible, like `<input>`.
    pub single_line: bool,
    /// [`El::max_len`] / [`El::input_budget`]: optional length budget override for the field.
    #[doc(hidden)] pub input_budget: Option<crate::edit::InputBudget>,
    /// `placeholder_color`, `caret` and `selection` came from [`El::placeholder`], [`El::caret`]
    /// and [`El::selection_color`]; otherwise they follow the field's text colour ([`El::color`],
    /// else [`Cx::foreground`](crate::Cx::foreground), else white).
    #[doc(hidden)] pub placeholder_inked: bool,
    pub caret_inked: bool,
    /// [`El::caret_blink`]: whether the focused caret blinks (on by default).
    #[doc(hidden)] pub caret_blink: bool,
    pub caret_style: Option<CaretStyle>,
    #[doc(hidden)] pub selection_inked: bool,
    pub model_flags: InputModelFlags,
    #[doc(hidden)] pub revealed_override: Option<bool>,
    pub line_home_end_override: Option<bool>,
    #[doc(hidden)] pub return_inserts_newline_override: Option<bool>,
    pub concealed_override: Option<Vec<std::ops::Range<usize>>>,
    #[doc(hidden)] pub replacements_override: Option<Vec<(std::ops::Range<usize>, String)>>,
    pub byte_order_override: Option<bool>,
    /// [`El::viewport_text_fill`]: override for viewport-bounded background shaping and off-screen eviction (`None` auto-enables at `>= 64 KiB`).
    #[doc(hidden)] pub viewport_text_fill: Option<bool>,
    pub decorations: SharedSpans,
    /// [`El::strike`] ranges over `edit.text`, mapped onto the drawn text with the spans.
    #[doc(hidden)] pub decoration_strikes: Vec<(u32, u32, Option<Color>)>,
    /// [`El::double_strike`] ranges over `edit.text`, mapped onto the drawn text with the spans.
    #[doc(hidden)] pub decoration_double_strikes: Vec<(u32, u32, Option<Color>)>,
    /// [`El::double_underline`] ranges over `edit.text`, mapped onto the drawn text with the spans.
    #[doc(hidden)] pub decoration_double_underlines: Vec<(u32, u32, Option<Color>)>,
    /// [`El::overline`] ranges over `edit.text`, mapped onto the drawn text with the spans.
    #[doc(hidden)] pub decoration_overlines: Vec<(u32, u32, Option<Color>)>,
    /// [`El::text_decoration`] ranges over `edit.text`, mapped onto the drawn text with the spans.
    #[doc(hidden)] pub decoration_lines: Vec<crate::text::TextDecoration>,
    /// [`El::text_highlight`] ranges and collapsed caret markers over `edit.text`, shifted across
    /// concealed ranges and active IME preedit.
    #[doc(hidden)] pub highlights: Vec<crate::text::TextHighlight>,
    /// [`El::line_fills`] ranges over `edit.text`, mapped onto the drawn text with the spans.
    #[doc(hidden)] pub line_fills: Vec<LineFill>,
    /// [`El::line_widget`] slots anchored at model bytes of `edit.text`, shifted across IME preedit.
    #[doc(hidden)] pub line_widgets: Vec<crate::text::LineWidgetRun>,
    /// [`El::line_layouts`] committed per-source-line overrides, remapped across IME preedit.
    #[doc(hidden)] pub line_layouts: Vec<crate::text::LineLayout>,
    /// [`El::no_wrap_range`] / [`El::no_wrap_ranges`] ranges over `edit.text`, mapped onto the drawn text.
    #[doc(hidden)] pub no_wrap_ranges: Vec<(u32, u32)>,
    /// [`El::span_family`] / [`El::span_style`] overrides over `edit.text`, mapped onto the drawn text.
    #[doc(hidden)] pub span_styles: Vec<crate::text::SpanStyle>,
    pub rich_style: crate::edit::RichStyle,
    #[doc(hidden)] pub code_block_style: crate::edit::CodeBlockStyle,
    pub pill_icon: Option<PillIconFn>,
    #[doc(hidden)] pub pill_image: Option<PillImageFn>,
    pub pill_inline_image: Option<PillInlineImageFn>,
    #[doc(hidden)] pub pill_style: Option<PillStyleFn>,
    pub pill_copy_text: Option<PillCopyTextFn>,
    #[doc(hidden)] pub on_pill_press: Option<PillPressFn>,
    pub on_pill_secondary: Option<PillSecondaryFn>,
    #[doc(hidden)] pub on_input_press: Option<InputPressFn>,
    pub access: Option<EditFn>,
    #[doc(hidden)] pub submit: Option<PressFn>,
    pub key: Option<InputKeyFn>,
    #[doc(hidden)] pub change: Option<PressFn>,
    pub selection_change: Option<PressFn>,
    #[doc(hidden)] pub paste: Option<InputPasteFn>,
    pub copy: Option<InputCopyFn>,
    #[doc(hidden)] pub field_menu: Option<(FieldMenuBuildFn, FieldMenuPickFn)>,
    /// [`El::without_field_menu`]: suppress the built-in context menu while keeping secondary-click editing.
    #[doc(hidden)] pub field_menu_disabled: bool,
    /// `El::spellcheck`: the platform's checker marks misspelled words.
    #[doc(hidden)] pub spellcheck: bool,
    /// [`El::spellcheck_skip`] / [`El::spellcheck_skip_range`]: sorted, disjoint UTF-8 byte ranges
    /// in `edit.text` excluded from spellchecking (paint marks, context-menu suggestions, and
    /// accessibility spelling-error runs).
    #[doc(hidden)] pub spellcheck_skip: Vec<(u32, u32)>,
    /// [`El::reveal_caret_on_focus`]: scroll enclosing viewports to the caret when this field gains focus.
    #[doc(hidden)] pub reveal_caret_on_focus: bool,
    /// [`El::select_all_on_focus`]: select all text on keyboard, autofocus, or programmatic focus.
    #[doc(hidden)] pub select_all_on_focus: bool,
    /// [`El::drag_selection`]: dragging a non-empty selection moves/copies text or starts an OS text drag.
    #[doc(hidden)] pub drag_selection: bool,
    /// [`El::accepts_text_drop`]: built-in plain-text drag-and-drop insertion into this field.
    #[doc(hidden)] pub accepts_text_drop: bool,
    /// [`El::indent_with_tab`]: unmodified `Tab` / `Shift+Tab` indent or outdent rich code blocks and list items.
    #[doc(hidden)] pub indent_with_tab: bool,
    /// [`El::coalesce_edits`]: caller guarantees plain edits keep binding and edit policy stable.
    #[doc(hidden)] pub coalesce_edits: bool,
    /// [`El::multi_caret_click`]: modifier key mode for additive pointer multi-caret clicks/drags.
    #[doc(hidden)] pub multi_caret_click: MultiCaretClick,
    /// `El::read_only`: mirrors read-only state onto offscreen virtual inputs.
    #[doc(hidden)] pub read_only: bool,
    /// `El::selectable`: opts a read-only field into selectable-text demotion for `El::selection_group`.
    #[doc(hidden)] pub selectable: bool,
    /// `El::local_only`: mirrors local-only state onto offscreen virtual inputs.
    #[doc(hidden)] pub local_only: bool,
    /// `El::secure`: mirrors inherited secure ancestry onto flattened and offscreen virtual inputs.
    #[doc(hidden)] pub secure: bool,
    /// [`El::selection_style`]: the selection's highlight and ink, by window focus, over `selection`.
    #[doc(hidden)] pub selection_style: Option<SelectionStyle>,
    /// [`El::input_mode`]: virtual keyboard / input mode hint (HTML `inputmode`).
    #[doc(hidden)] pub input_mode: InputMode,
    /// [`El::enter_key_hint`]: virtual keyboard Enter/Return key action hint (HTML `enterkeyhint`).
    #[doc(hidden)] pub enter_key_hint: Option<EnterKeyHint>,
    /// [`El::autofill`]: browser/OS autofill hint (HTML `autocomplete`).
    #[doc(hidden)] pub autofill: Option<Autofill>,
    /// [`El::autocapitalize`]: virtual keyboard auto-capitalization override (HTML `autocapitalize`).
    #[doc(hidden)] pub autocapitalize: Option<Autocapitalize>,
    /// [`El::autocorrect`]: virtual keyboard autocorrection, suggestions, and smart punctuation override.
    #[doc(hidden)] pub autocorrect: Option<bool>,
    /// [`El::writing_tools`]: system Writing Tools (proofread, rewrite, summarize) behavior.
    #[doc(hidden)] pub writing_tools: WritingTools,
    /// [`El::text_substitutions`] / [`El::smart_quotes`] / [`El::smart_dashes`] /
    /// [`El::text_replacement`]: explicit text-substitution settings (`None` leaves the model's
    /// own `TextEdit::substitutions` untouched, off by default).
    #[doc(hidden)] pub substitutions_override: Option<crate::edit::TextSubstitutions>,
    /// Optional per-field text replacement entries applied ahead of system text replacements.
    #[doc(hidden)] pub text_replacements: Option<std::sync::Arc<[crate::edit::TextReplacement]>>,
    /// [`El::text_geometry`]: where the app draws the field's characters.
    #[doc(hidden)] pub geometry: Option<std::sync::Arc<[TextGeometryLine]>>,
}

impl InputSpec {
    /// Effective Writing Tools policy after clamping [`El::secure`] fields (including inherited
    /// secure ancestry) and non-prose [`InputMode`] values (`Email`, `Url`, `Numeric`, `Decimal`,
    /// `Tel`, `None`) to [`WritingTools::None`].
    #[inline]
    #[doc(hidden)] pub fn effective_writing_tools(&self) -> WritingTools {
        if self.secure || self.edit.is_secure() || !matches!(self.input_mode, InputMode::Text | InputMode::Search) {
            WritingTools::None
        } else {
            self.writing_tools
        }
    }

    /// Effective text-substitution flags after enforcing automatic suppression on secure/password
    /// fields and non-prose input modes (`Email`, `Url`, `Numeric`, `Decimal`, `Tel`, `None`).
    #[inline]
    #[doc(hidden)] pub fn effective_substitutions(
        &self,
        model: crate::edit::TextSubstitutions,
    ) -> crate::edit::TextSubstitutions {
        if self.edit.is_secure() || !matches!(self.input_mode, InputMode::Text | InputMode::Search) {
            return crate::edit::TextSubstitutions::NONE;
        }
        self.substitutions_override.unwrap_or(model)
    }

    #[inline]
    #[doc(hidden)] pub fn has_pixel_closures(&self) -> bool {
        self.pill_image.is_some() || self.pill_inline_image.is_some()
    }

    #[inline]
    #[doc(hidden)] pub fn clear_pixel_closures(&mut self) {
        self.pill_image = None;
        self.pill_inline_image = None;
    }

    /// Whether model UTF-8 byte range `(a, b)` in `self.edit.text` overlaps any explicit
    /// [`El::spellcheck_skip`] range or any atomic [`Mark::Pill`](crate::Mark::Pill) chip.
    #[doc(hidden)] pub fn is_spellcheck_skipped(&self, a: usize, b: usize) -> bool {
        if a >= b {
            return true;
        }
        if self.is_spellcheck_explicitly_skipped(a, b) {
            return true;
        }
        !self.edit.is_plain() && self.edit.pills().any(|(r, _)| r.start < b && a < r.end)
    }

    /// Whether model UTF-8 byte range `(a, b)` overlaps any explicit [`El::spellcheck_skip`] range.
    #[doc(hidden)] pub fn is_spellcheck_explicitly_skipped(&self, a: usize, b: usize) -> bool {
        if a >= b || self.spellcheck_skip.is_empty() {
            return false;
        }
        let idx = self.spellcheck_skip.partition_point(|&(_, end)| (end as usize) <= a);
        self.spellcheck_skip.get(idx).is_some_and(|&(start, _)| (start as usize) < b)
    }

    /// Whether the entire model slice `from..to` is covered by a single skipped range or pill,
    /// avoiding a spell-checker query altogether.
    #[doc(hidden)] pub fn is_spellcheck_slice_fully_skipped(&self, from: usize, to: usize) -> bool {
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
    #[doc(hidden)] pub fn active_misspelled_ranges(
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

/// System Writing Tools (proofread, rewrite, summarize) behavior for a [`text_input`]
/// ([`El::writing_tools`]).
///
/// Mirrors UIKit's `UIWritingToolsBehavior` and AppKit's `NSWritingToolsBehavior`. Defaults to
/// [`WritingTools::Default`], letting the platform pick the experience. Automatically clamped to
/// [`WritingTools::None`] on [`El::secure`] fields (including fields inside a secure subtree) and
/// on non-prose [`InputMode`] values (`Email`, `Url`, `Numeric`, `Decimal`, `Tel`, `None`).
/// Ignored on platforms without system Writing Tools.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WritingTools {
    /// Let the platform choose the appropriate Writing Tools experience (the default).
    #[default]
    Default,
    /// Disable Writing Tools for this field (for example code, identifiers, or tokens).
    None,
    /// Request the limited overlay-panel Writing Tools experience when available.
    Limited,
    /// Request the complete inline Writing Tools experience when available.
    Complete,
}

impl InputSpec {
    #[doc(hidden)] pub fn new(edit: TextEdit, model_flags: InputModelFlags) -> Self {
        crate::el::used::mark_edit();
        let writing_tools = if edit.is_secure() { WritingTools::None } else { WritingTools::Default };
        Self {
            animate_layout: false,
            edit: crate::cold::SharedBox::new(edit),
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
            indent_with_tab: true,
            coalesce_edits: false,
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
            writing_tools,
            substitutions_override: None,
            text_replacements: None,
            geometry: None,
        }
    }
}

impl InputSpec {
    /// Resets every non-`edit` field to match [`InputSpec::new`], dropping all closures, vectors,
    /// and overrides strictly outside any pool borrow while keeping `edit.text`'s heap capacity.
    /// Returns `false` if `self` is secure or shares its `TextEdit` snapshot with another owner so
    /// secure specs drop and wipe immediately and shared snapshots are never cloned to recycle.
    #[doc(hidden)] pub fn reset_for_pool(&mut self) -> bool {
        if self.secure
            || self.edit.is_secure()
            || !self.is_edit_unique()
            || !self.edit.reset_for_non_secure_pool()
        {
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
        self.indent_with_tab = true;
        self.coalesce_edits = false;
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
        self.writing_tools = WritingTools::Default;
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
            .field("edit", &*self.edit)
            .field("placeholder", &self.placeholder)
            .field("placeholder_color", &self.placeholder_color)
            .field("caret", &self.caret)
            .field("selection", &self.selection)
            .field("single_line", &self.single_line)
            .finish_non_exhaustive()
    }
}
