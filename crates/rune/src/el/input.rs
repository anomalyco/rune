//! Text-field construction, security and editing callbacks.

use super::*;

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
pub enum InputMode {
    /// Standard text keyboard (`inputmode="text"`).
    #[default]
    Text,
    /// Email address keyboard with `@` and `.` (`inputmode="email"`), no autocapitalize or autocorrect.
    Email,
    /// Web address keyboard with `/` and `.com` (`inputmode="url"`), no autocapitalize or autocorrect.
    Url,
    /// Search keyboard with a Search submit key (`inputmode="search"`, `enterkeyhint="search"`).
    Search,
    /// Integer numeric keypad (`inputmode="numeric"`), no autocapitalize or autocorrect.
    Numeric,
    /// Decimal numeric keypad with a locale decimal separator (`inputmode="decimal"`).
    Decimal,
    /// Telephone keypad (`inputmode="tel"`).
    Tel,
    /// Suppresses the virtual keyboard while still accepting hardware keyboard input (`inputmode="none"`).
    None,
}

impl InputMode {
    /// The corresponding HTML `inputmode` attribute value.
    pub const fn as_html(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Email => "email",
            Self::Url => "url",
            Self::Search => "search",
            Self::Numeric => "numeric",
            Self::Decimal => "decimal",
            Self::Tel => "tel",
            Self::None => "none",
        }
    }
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
pub enum Autofill {
    /// Disables browser autofill (`autocomplete="off"`).
    Off,
    /// Account username or sign-in identifier (`autocomplete="username"`).
    Username,
    /// Email address (`autocomplete="email"`).
    Email,
    /// Existing account password (`autocomplete="current-password"`).
    CurrentPassword,
    /// New password being created or changed (`autocomplete="new-password"`).
    NewPassword,
    /// One-time verification code (`autocomplete="one-time-code"`).
    OneTimeCode,
    /// Full name (`autocomplete="name"`).
    Name,
    /// Given / first name (`autocomplete="given-name"`).
    GivenName,
    /// Family / last name (`autocomplete="family-name"`).
    FamilyName,
    /// Company or organization name (`autocomplete="organization"`).
    Organization,
    /// Telephone number (`autocomplete="tel"`).
    Tel,
    /// Website or profile URL (`autocomplete="url"`).
    Url,
    /// Street address (`autocomplete="street-address"`).
    StreetAddress,
    /// Postal or ZIP code (`autocomplete="postal-code"`).
    PostalCode,
}

impl Autofill {
    /// The corresponding HTML `autocomplete` attribute value.
    pub const fn as_html(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Username => "username",
            Self::Email => "email",
            Self::CurrentPassword => "current-password",
            Self::NewPassword => "new-password",
            Self::OneTimeCode => "one-time-code",
            Self::Name => "name",
            Self::GivenName => "given-name",
            Self::FamilyName => "family-name",
            Self::Organization => "organization",
            Self::Tel => "tel",
            Self::Url => "url",
            Self::StreetAddress => "street-address",
            Self::PostalCode => "postal-code",
        }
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
    /// The caret before byte `at` of `content` in `lines`: `[x, y, h]` in the field's points. A
    /// byte where one line ends and the next begins is the next line's start; the text's end is
    /// the last line's.
    pub(crate) fn caret(lines: &[TextGeometryLine], content: &str, at: usize) -> Option<[f32; 3]> {
        let l = lines.iter().find(|l| at >= l.range.start && at < l.range.end).or_else(|| lines.iter().rev().find(|l| at >= l.range.start && at <= l.range.end))?;
        let k = content.get(l.range.start..at.min(content.len()))?.chars().count();
        let x = *l.carets.get(k).or(l.carets.last())?;
        Some([x, l.rect[1], l.rect[3]])
    }

    /// The caret after a run of text ending at byte `at`: where a line ends and the next begins,
    /// the end of the line the run is on, not the next line's start.
    pub(crate) fn caret_end(lines: &[TextGeometryLine], content: &str, at: usize) -> Option<[f32; 3]> {
        let Some(l) = lines.iter().find(|l| at > l.range.start && at <= l.range.end) else { return Self::caret(lines, content, at) };
        let k = content.get(l.range.start..at.min(content.len()))?.chars().count();
        let x = *l.carets.get(k).or(l.carets.last())?;
        Some([x, l.rect[1], l.rect[3]])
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
            content.get(l.range.clone()).is_some_and(|s| s.ends_with('\n'))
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

/// A text field showing `edit`; route edits back with `.on_edit(|s| &mut s.field)`.
///
/// Multi-line by default (see [`El::single_line`]). Plain Return in a paragraph submits (calling
/// [`El::on_submit`], or pressing the [`El::default_button`] when none is set) while Shift+Return
/// and Option+Return insert a line break; pass [`.return_inserts_newline(true)`](El::return_inserts_newline)
/// for document-style editing where plain Return breaks paragraphs and primary+Return submits.
pub fn text_input(edit: &TextEdit, style: TextStyle) -> El {
    let model_flags = InputModelFlags::of(edit);
    // An app may have assigned `edit.text` directly: clamp stale marks, blocks and caret to it.
    let mut edit = edit.clone();
    edit.set_single_line(false);
    edit.sync_invariants();
    let direct = edit.is_direct_display();
    let mut e = text(if direct { String::new() } else { edit.display().0 }).font(style);
    e.role = RoleTag::TEXTBOX;
    e.cold_mut().a11y.secure = edit.is_secure();
    if let Some(t) = &mut e.text {
        t.wrap = true;
        t.set_wrap_anywhere(edit.is_secure());
        t.redacted = edit.is_secure();
        t.set_input_plain_content(direct);
        if edit.is_byte_order() {
            t.set_dir(TextDir::ByteOrder);
        }
    }
    e.cold_mut().input = Some(Box::new(InputSpec {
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
        decorations: Vec::new(),
        decoration_strikes: Vec::new(),
        decoration_double_strikes: Vec::new(),
        decoration_double_underlines: Vec::new(),
        decoration_overlines: Vec::new(),
        decoration_lines: Vec::new(),
        line_fills: Vec::new(),
        line_widgets: Vec::new(),
        line_layouts: Vec::new(),
        no_wrap_ranges: Vec::new(),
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
        reveal_caret_on_focus: false,
        select_all_on_focus: false,
        read_only: false,
        local_only: false,
        selection_style: None,
        input_mode: InputMode::Text,
        autofill: None,
        geometry: None,
    }));
    e.sync_input_pills();
    e.sync_input_rich();
    e
}

/// Fits a multi-line [`text_input`] to its text: `min_lines` tall at least, growing with each
/// wrapped line up to `max_lines`, then scrolling inside with the caret kept in view. The height
/// springs on the element's motion. Returns `field` inside a scroll viewport keyed `"scroll"`, so
/// key the field and attach its handlers first. A smaller `.max_h(..)` caps it in points.
#[cfg_attr(debug_assertions, track_caller)]
pub fn auto_grow(field: El, min_lines: usize, max_lines: usize) -> El {
    let line = field.text.as_ref().map_or(0.0, |t| t.style.line_px());
    let (min, max) = (min_lines.max(1), max_lines.max(min_lines.max(1)));
    col().key("scroll").w_full().shrink().min_h(min as f32 * line).max_h(max as f32 * line)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(field.animate_edit_layout())
}

/// Pins a closure to the signature [`El::on_edit`] needs, so Rust ties the returned borrow to
/// the state: `.on_edit(edit_access(move |s: &mut App| &mut s.rows[i].name))`.
pub fn edit_access<S, F: for<'a> Fn(&'a mut S) -> &'a mut TextEdit>(f: F) -> F {
    f
}

impl El {
    /// The most characters this text field takes (Unicode scalar values, as PDF's `MaxLen`
    /// counts them), kept by the field itself as HTML's `maxlength`: typing past it does
    /// nothing, and a paste or an input method's commit is cut to fit, at a grapheme's edge. A
    /// composition shows in full while it's composed; only what's committed is cut. Rich paste
    /// takes the plain text. Text the app sets longer stays, only kept from growing.
    pub fn max_len(mut self, n: usize) -> Self {
        self.input_budget(crate::edit::InputBudget::chars(n))
    }

    /// Configure a length budget on this text field (counting unit and enforcement scope).
    ///
    /// Use [`InputBudget::utf16_user`](crate::InputBudget::utf16_user) for browser HTML
    /// `maxlength` / JS `String.length` parity: UTF-16 code units (surrogate pairs such as emoji
    /// count as 2) enforced on user typing, paste, and IME commits with a shared budget across
    /// multi-caret insertions, while programmatic [`TextEdit::insert`](crate::TextEdit::insert)
    /// and active [`Ime::Preedit`](crate::Ime::Preedit) stay unrestricted.
    pub fn input_budget(mut self, budget: crate::edit::InputBudget) -> Self {
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            i.input_budget = Some(budget);
            i.edit.set_input_budget(Some(budget));
        }
        self
    }

    /// On the root or around text fields: the app's spell checking setting, `on`, which the
    /// fields' menus show as a Spellcheck item with a check mark, as a browser's do. Picking it
    /// calls `f` with the setting flipped; the app keeps it and passes it to its fields'
    /// [`El::spellcheck`].
    pub fn on_spellcheck<S: 'static>(mut self, on: bool, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.handlers.on_spellcheck = Some((on, Rc::new(move |s, on, tx| f(downcast::<S>(s), on, tx))));
        self
    }
    /// Beside [`El::on_spellcheck`], where the platform has dictionaries to choose
    /// ([`crate::spell::available_languages`]): the fields' menus add a Spellcheck Languages
    /// submenu, as Chromium's do off macOS. Picking a dictionary checks with the new choice at
    /// once ([`crate::spell::set_languages`]) and calls `f` with it, for the app to keep and
    /// pass to `set_languages` at its next launch.
    pub fn on_spellcheck_languages<S: 'static>(mut self, f: impl Fn(&mut S, Vec<String>, &mut Tx) + 'static) -> Self {
        self.handlers.on_spellcheck_languages = Some(Rc::new(move |s, tags, tx| f(downcast::<S>(s), tags, tx)));
        self
    }
    /// Mask a text element or text input before layout; disable undo, copy, cut, selection and
    /// IME composition, omit accessibility text, redact [`Debug`], bypass layout/raster caches,
    /// and zeroize owned buffers on conceal and drop.
    ///
    /// Non-empty read-only [`text`] and [`rich`] labels show a fixed twelve-bullet mask on
    /// one line, hiding their length as well as their content. Explicit labels and help must
    /// describe the field, not contain its secret value. Links and rolling text are disabled.
    /// Pair with [`revealed`](Self::revealed) to toggle plaintext display.
    pub fn secure(mut self) -> Self {
        self.cold_mut().a11y.secure = true;
        if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            input.edit.set_secure(true);
            input.concealed_override = None;
            input.replacements_override = None;
            let single = input.single_line;
            let dropped: Vec<usize> = input.line_widgets.drain(..).map(|w| w.child as usize).collect();
            if let Some(text) = &mut self.text {
                text.replace_content(input.edit.display().0);
                text.redacted = true;
                if !single {
                    text.set_wrap_anywhere(true);
                }
            }
            if !dropped.is_empty() {
                self.drop_widget_children(dropped);
            }
            self.sync_input_pills();
            self.sync_input_rich();
        } else if let Some(text) = &mut self.text {
            text.redacted = true;
            if text.selectable {
                text.selectable = false; text.flags.set(crate::el::text_spec::TextFlags::SELECTABLE_CURSOR, false);
                if self.handlers.cursor == Some(Cursor::Text) {
                    self.handlers.cursor = None;
                }
            }
        }
        self
    }

    /// Show the plain characters of a [`secure`](Self::secure) text element or text input while
    /// keeping all other secure protections (no undo, copy, cut, selection, IME or accessibility
    /// text, redacted [`Debug`], uncached shaping/raster, and zeroized buffers). Prefer
    /// [`TextEdit::revealed`] or [`TextEdit::set_revealed`] when an input model owns the state.
    pub fn revealed(mut self, revealed: bool) -> Self {
        if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            input.edit.set_revealed(revealed);
            input.revealed_override = Some(revealed);
            if let Some(text) = &mut self.text {
                text.sync_input_content(&input.edit);
            }
            self.sync_input_pills();
            self.sync_input_rich();
        } else if let Some(text) = &mut self.text {
            text.cold.secure_revealed = revealed;
        }
        self
    }
    /// Use visual line start/end for plain `Home` and `End` (and `Shift+Home` / `Shift+End`) on
    /// macOS instead of document start/end, keeping `Cmd+Home`/`Cmd+End`, `Ctrl+Home`/`Ctrl+End`,
    /// and `Cmd+Up`/`Cmd+Down` on the document's ends. Off by default (`false`) so native macOS
    /// text navigation is unchanged; on Windows and Linux plain `Home` and `End` already move to
    /// the current visual line's edges.
    ///
    /// ```no_run
    /// # use rune::{TextEdit, TextStyle, text_input};
    /// let code = TextEdit::new("first\nsecond");
    /// let editor = text_input(&code, TextStyle::new(13.0, 400.0).mono()).line_home_end(true);
    /// ```
    pub fn line_home_end(mut self, on: bool) -> Self {
        if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            input.edit.set_line_home_end(on);
            input.line_home_end_override = Some(on);
        }
        self
    }
    /// Insert a newline on plain `Return` (`Key::Enter`) in a multi-line text field instead of
    /// submitting, and submit on the platform's primary shortcut modifier plus `Return`
    /// (`⌘Return` on macOS/iOS, `Ctrl+Return` elsewhere). Single-line fields still submit on
    /// `Return`, and active IME compositions keep `Return` to commit composition. Off by default
    /// (`false`, chat-composer semantics); applies as a view override without mutating app state.
    pub fn return_inserts_newline(mut self, on: bool) -> Self {
        if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            input.edit.set_return_inserts_newline(on);
            input.return_inserts_newline_override = Some(on);
        }
        self
    }
    /// Scroll enclosing scroll viewports to bring this text field's caret into view when it gains
    /// focus (via Tab, F6, [`Tx::focus`](crate::Tx::focus), `TextEdit::focused`, modal focus, a
    /// click on a clipped line, or assistive technology), matching Chrome's focus scroll for
    /// `<textarea>` and `<input>`.
    ///
    /// Off by default (`false`). A caret already inside the viewport moves nothing, and while the
    /// field keeps focus, wheel scrolling away from the caret or empty IME events leave the scroll
    /// position untouched. Respects [`El::scroll_margin`].
    ///
    /// ```no_run
    /// # use rune::{ScrollSpec, TextEdit, TextStyle, col, text_input};
    /// let edit = TextEdit::new("line 1\nline 2\nline 3");
    /// let view = col()
    ///     .h(80.0)
    ///     .scroll(ScrollSpec::default())
    ///     .child(text_input(&edit, TextStyle::new(13.0, 400.0)).reveal_caret_on_focus(true));
    /// ```
    pub fn reveal_caret_on_focus(mut self, on: bool) -> Self {
        if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            input.reveal_caret_on_focus = on;
        }
        self
    }
    /// Select all text on keyboard focus (`Tab`), `autofocus`, or programmatic focus; off by default.
    /// Pointer clicks still place the caret where clicked.
    pub fn select_all_on_focus(mut self, on: bool) -> Self {
        if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) { input.select_all_on_focus = on; }
        self
    }
    /// Called after a focused field's text changes, with the updated model available.
    /// Use [`TextEdit::amend_text`](crate::TextEdit::amend_text) here to shape or filter the
    /// edited text while keeping the field's undo history, active IME composition, and caret.
    pub fn on_input_change<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            input.change = Some(Rc::new(move |s, tx| f(downcast::<S>(s), tx)));
        }
        self
    }
    /// Called after a focused text field's caret or selection (`anchor`, `focus`) changes from
    /// runtime input (arrow keys, `Home`/`End`, `Shift` navigation, `Cmd/Ctrl+A`, clicks,
    /// double/triple clicks, pointer drags, edge autoscroll, field context-menu caret moves,
    /// assistive-technology selection actions, or text edits), in the same turn before the view
    /// rebuilds.
    ///
    /// When an edit changes both the text and the caret/selection, [`El::on_input_change`] runs
    /// first and `on_input_selection` runs immediately after it. No-op moves (such as `Left` at
    /// offset 0) do not fire it, and direct app-side mutations to `TextEdit` outside runtime
    /// input do not re-trigger it.
    ///
    /// ```no_run
    /// # use rune::{TextEdit, TextStyle, text_input};
    /// # struct App { edit: TextEdit, sel: (usize, usize) }
    /// # let s = App { edit: TextEdit::new("hello"), sel: (0, 0) };
    /// let _ = text_input(&s.edit, TextStyle::new(14.0, 400.0))
    ///     .on_edit(|s: &mut App| &mut s.edit)
    ///     .on_input_selection(|s: &mut App, _tx| {
    ///         s.sel = (s.edit.anchor, s.edit.focus);
    ///     });
    /// ```
    pub fn on_input_selection<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            input.selection_change = Some(Rc::new(move |s, tx| f(downcast::<S>(s), tx)));
        }
        self
    }
    /// Handle a paste into this focused text field before the editor, with every form the
    /// clipboard held ([`ClipboardContent`](crate::ClipboardContent): plain text, and sanitised
    /// HTML and RTF when the source offered them). Return true when the app took it; false lets
    /// the editor paste the plain text as usual. Without it a field pastes plain text only.
    ///
    /// ```
    /// # use rune::{TextEdit, TextStyle, text_input};
    /// # struct Chat { draft: TextEdit, draft_rich: TextEdit }
    /// # let s = Chat { draft: TextEdit::default(), draft_rich: TextEdit::new("").rich() };
    /// # let style = TextStyle::new(14.0, 400.0);
    /// # let _ =
    /// text_input(&s.draft, style).on_input_paste(|s: &mut Chat, content, _| match content.html() {
    ///     Some(html) => { s.draft_rich.paste_html(html, content.text()); true }
    ///     None => false,
    /// })
    /// # ;
    /// ```
    pub fn on_input_paste<S: 'static>(mut self, f: impl Fn(&mut S, &crate::ClipboardContent, &mut Tx) -> bool + 'static) -> Self {
        if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            input.paste = Some(Rc::new(move |s, content, tx| f(downcast::<S>(s), content, tx)));
        }
        self
    }
    /// Intercept Copy and Cut on this focused text field across both keyboard shortcuts
    /// (`Cmd/Ctrl+C`, `Cmd/Ctrl+X`) and the field's context menu. The `bool` argument is `true`
    /// for Cut and `false` for Copy.
    ///
    /// Return `Some(content)` to write that [`ClipboardContent`](crate::ClipboardContent) via
    /// [`Tx::copy_rich`] (on Cut, the editor still deletes the selection and records undo after
    /// the hook returns); return `None` to fall back to the default plain/rich copy. Never
    /// invoked for secure fields or empty selections.
    ///
    /// ```no_run
    /// # use rune::{ClipboardContent, TextEdit, TextStyle, text_input};
    /// # struct App { draft: TextEdit }
    /// # let s = App { draft: TextEdit::new("hello").rich() };
    /// let _ = text_input(&s.draft, TextStyle::new(14.0, 400.0))
    ///     .on_edit(|s: &mut App| &mut s.draft)
    ///     .on_input_copy(|s: &mut App, _cut, _| {
    ///         let plain = s.draft.selected().to_uppercase();
    ///         Some(ClipboardContent::new(plain).with_html(s.draft.selected_html()))
    ///     });
    /// ```
    pub fn on_input_copy<S: 'static>(
        mut self,
        f: impl Fn(&mut S, bool, &mut Tx) -> Option<crate::ClipboardContent> + 'static,
    ) -> Self {
        if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            input.copy = Some(Rc::new(move |s, cut, tx| f(downcast::<S>(s), cut, tx)));
        }
        self
    }
    /// Plain-text copy/cut payload for each [`Mark::Pill`](crate::Mark::Pill) in this
    /// [`text_input`], by the pill's id (`None` falls back to the pill's display label).
    ///
    /// During Copy and Cut (both keyboard and context menu), wholly selected pills are expanded
    /// with [`TextEdit::selected_with_pills`](crate::TextEdit::selected_with_pills) for the plain
    /// clipboard representation while rich fields keep `<span data-pill="id">label</span>` in
    /// HTML so pasting back into Rune restores the pill. Defaults to `None` (copies the display
    /// label).
    ///
    /// ```no_run
    /// # use rune::{TextEdit, TextStyle, text_input};
    /// # let draft = TextEdit::new("").rich();
    /// let _ = text_input(&draft, TextStyle::new(14.0, 400.0))
    ///     .pill_copy_text(|id| id.strip_prefix("url:").map(str::to_owned));
    /// ```
    pub fn pill_copy_text(mut self, f: impl Fn(&str) -> Option<String> + 'static) -> Self {
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            inp.pill_copy_text = Some(Rc::new(f));
        }
        self
    }
    /// Handle a focused text field's key before the editor. Return true to consume it.
    pub fn on_input_key<S: 'static>(mut self, f: impl Fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            input.key = Some(Rc::new(move |s, key, tx| f(downcast::<S>(s), key, tx)));
        }
        self
    }
    /// Like [`El::on_input_key`], preserving any previously installed input-key handler instead of
    /// overwriting it. No-op when this element is not a [`text_input`].
    ///
    /// Runs existing-first with short-circuiting on `true`, clearing any declined [`Tx::live_only`]
    /// or [`Tx::local_only`] flags before calling `f`. Zero extra `Rc` indirection when empty.
    pub fn chain_on_input_key<S: 'static>(mut self, f: impl Fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            input.key = Some(match input.key.take() {
                Some(prev) => Rc::new(move |mut s, key, tx| {
                    Tx::took(prev(s.reborrow(), key, tx), tx) || f(downcast::<S>(s), key, tx)
                }),
                None => Rc::new(move |s, key, tx| f(downcast::<S>(s), key, tx)),
            });
        }
        self
    }
    /// Like [`El::on_submit`], preserving any previously installed submit handler instead of
    /// overwriting it. No-op when this element is not a [`text_input`].
    ///
    /// Runs existing-first, reborrowing state across layers and meeting [`Tx::live_only`] /
    /// [`Tx::local_only`] flags. Zero extra `Rc` indirection when empty.
    pub fn chain_on_submit<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            input.submit = Some(match input.submit.take() {
                Some(prev) => Rc::new(move |mut s, tx| {
                    prev(s.reborrow(), tx);
                    let flags = super::handlers::take_chain_flags(tx);
                    f(downcast::<S>(s), tx);
                    super::handlers::merge_chain_flags(tx, flags);
                }),
                None => Rc::new(move |s, tx| f(downcast::<S>(s), tx)),
            });
        }
        self
    }
    /// Set the virtual keyboard layout and input mode hint for this [`text_input`] (HTML
    /// `inputmode`). Defaults to [`InputMode::Text`].
    ///
    /// ```
    /// # use rune::{InputMode, TextEdit, TextStyle, text_input};
    /// # let edit = TextEdit::default();
    /// let _ = text_input(&edit, TextStyle::new(14.0, 400.0))
    ///     .single_line()
    ///     .input_mode(InputMode::Search);
    /// ```
    pub fn input_mode(mut self, mode: InputMode) -> Self {
        if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            input.input_mode = mode;
        }
        self
    }
    /// Set the browser and OS autofill hint for this [`text_input`] (HTML `autocomplete`,
    /// distinct from ARIA [`El::auto_complete`]). Defaults to `None` (no explicit hint on plain
    /// fields; `"current-password"` on [`El::secure`] fields).
    ///
    /// ```
    /// # use rune::{Autofill, TextEdit, TextStyle, text_input};
    /// # let edit = TextEdit::default();
    /// let _ = text_input(&edit, TextStyle::new(14.0, 400.0))
    ///     .single_line()
    ///     .secure()
    ///     .autofill(Autofill::NewPassword);
    /// ```
    pub fn autofill(mut self, hint: Autofill) -> Self {
        if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            input.autofill = Some(hint);
        }
        self
    }
}
