//! Multi-line code editor ([`CodeEditor`]), read-only `&str` source view ([`CodeView`]), and
//! standalone line-number gutter ([`LineNumberGutter`]) sharing cached syntax highlighting,
//! active-line highlight, configurable `first_line` / digit-lane gutter sizing, horizontal scroll,
//! word wrap, and `wrap_anywhere` visual-row alignment.
//!
//! ```
//! # use rune::TextEdit;
//! # use rune_kit::{CodeEditor, Kit};
//! # struct App { code: TextEdit }
//! # let s = App { code: TextEdit::new("fn main() {\n    println!(\"hi\");\n}") };
//! # let k = Kit::neutral(true);
//! # let _ =
//! CodeEditor::new(&s.code)
//!     .language("rust")
//!     .on_edit(|s: &mut App| &mut s.code)
//!     .build(&k)
//! # ;
//! ```

mod anchor;
mod brackets;
mod edit;
mod fold;
#[cfg(test)]
mod fold_anchor_tests;
mod gutter;
mod highlight;
mod source;
#[cfg(test)]
mod source_tests;
#[cfg(test)]
mod tests;
mod view;

use std::hash::Hash;
use std::panic::Location;

use rune::{
    BoolHandler, CaretStyle, ClipboardContent, Color, EditLens, FieldMenuBuildHandler,
    FieldMenuContext, FieldMenuPickHandler, InputCopyHandler, InputPasteHandler, InputPress,
    InputPressHandler, KeyEvent, KeyHandler, LineFill, PointerHandler, PointerPress, PopupMenu,
    SelectionStyle, Span, TextEdit, TextStyle, Tx, TxHandler,
};
use self::fold::{FoldToggleFn, erase_fold_toggle};
use self::highlight::HighlightSource;
use crate::syntax::{Highlight, Highlighter, SyntaxTheme, hash_of};
use crate::{ScrollBarStyle, State};

pub use self::anchor::{
    CodeLayoutHandle, CodeLayoutOptions, CodeLayoutSnapshot, SourceAnchor, VisibleLineMetrics,
    VisualRow, byte_to_line_col, line_col_to_byte,
};
pub use self::brackets::find_matching_bracket as match_bracket;
pub use self::edit::{IndentStyle, auto_indent_enter, indent_selection, outdent_selection};
pub use self::fold::{FOLD_LANE_WIDTH, FoldMap, FoldRange, source_line_starts, toggle_fold};
#[cfg(test)]
pub(crate) use self::gutter::{GutterCaches, gutter_caches_slot};
pub use self::gutter::{LineNumberGutter, gutter_width_for_digits, gutter_width_for_lines};
pub use self::highlight::HighlightSpanFn;
pub use self::source::CodeView;

/// Vertical padding inside the editor viewport (shared by gutter and code pane).
pub(super) const PAD_Y: f32 = 8.0;
/// Horizontal padding inside the code pane.
pub(super) const PAD_X: f32 = 10.0;

#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy)]
pub(super) enum EditorScrollBar {
    None,
    Kit,
    Styled(ScrollBarStyle),
}

/// A multi-line code editor built on [`TextEdit`] and Rune's monospace text input.
///
/// Defaults:
/// - Line-number gutter on ([`Self::line_numbers`]), aligned row-for-row with logical and
///   soft-wrapped lines.
/// - Active-line highlight on ([`Self::highlight_active_line`]).
/// - Matching-bracket highlight on ([`Self::highlight_matching_brackets`]); bracket/quote
///   auto-closing is opt-in ([`Self::auto_close_pairs`]).
/// - Unwrapped lines with horizontal scrolling ([`Self::wrap`] defaults to `false`).
/// - 4-space indentation with `Tab`/`Shift+Tab` indent/outdent and auto-indent on `Enter`.
/// - Line-based `Home`/`End` on ([`Self::line_home_end`]), spellcheck off, and double-click trailing whitespace off on Windows ([`Self::trailing_space_on_double_click`]).
pub struct CodeEditor {
    pub(super) edit: TextEdit,
    pub(super) site: &'static Location<'static>,
    pub(super) label: Option<String>,
    pub(super) description: Option<String>,
    pub(super) placeholder: String,
    pub(super) language: Option<String>,
    highlighter: Option<HighlightSource>,
    pub(super) highlight_key: Option<u64>,
    pub(super) syntax_theme: Option<SyntaxTheme>,
    pub(super) style: Option<TextStyle>,
    pub(super) width: Option<f32>,
    pub(super) rows: usize,
    pub(super) height: Option<f32>,
    pub(super) max_height: Option<f32>,
    pub(super) plain: bool,
    pub(super) scroll_bar: EditorScrollBar,
    pub(super) line_numbers: bool,
    pub(super) first_line: usize,
    pub(super) gutter_digits: Option<usize>,
    pub(super) gutter_width: Option<f32>,
    pub(super) highlight_active_line: bool,
    pub(super) highlight_matching_brackets: bool,
    pub(super) wrap: bool,
    pub(super) wrap_anywhere: bool,
    pub(super) indent: IndentStyle,
    pub(super) indent_with_tab: bool,
    pub(super) auto_indent: bool,
    pub(super) auto_close_pairs: bool,
    pub(super) line_home_end: bool,
    pub(super) reveal_caret_on_focus: bool,
    pub(super) spellcheck: bool,
    pub(super) trailing_space_on_double_click: bool,
    pub(super) invalid: bool,
    pub(super) read_only: bool,
    pub(super) state: State,
    pub(super) extra_spans: Vec<Span>,
    pub(super) line_fills: Vec<LineFill>,
    pub(super) caret_color: Option<Color>,
    pub(super) caret_blink: Option<bool>,
    pub(super) caret_style: Option<CaretStyle>,
    pub(super) selection_color: Option<Color>,
    pub(super) selection_style: Option<SelectionStyle>,
    pub(super) lens: Option<EditLens>,
    pub(super) on_submit: Option<TxHandler>,
    pub(super) on_key: Option<KeyHandler>,
    pub(super) on_change: Option<TxHandler>,
    pub(super) on_selection: Option<TxHandler>,
    pub(super) on_input_press: Option<InputPressHandler>,
    pub(super) on_paste: Option<InputPasteHandler>,
    pub(super) on_copy: Option<InputCopyHandler>,
    pub(super) on_secondary: Option<PointerHandler>,
    pub(super) field_menu: Option<(FieldMenuBuildHandler, FieldMenuPickHandler)>,
    pub(super) field_menu_disabled: bool,
    pub(super) on_blur: Option<TxHandler>,
    pub(super) on_focus_change: Option<BoolHandler>,
    pub(super) folds: Vec<FoldRange>,
    pub(super) on_fold_toggle: Option<FoldToggleFn>,
    pub(super) layout_handle: Option<CodeLayoutHandle>,
}

impl CodeEditor {
    /// Creates a code editor bound to `edit`. Pair with [`Self::on_edit`] so keyboard and
    /// pointer input update your model.
    #[track_caller]
    pub fn new(edit: &TextEdit) -> CodeEditor {
        CodeEditor {
            edit: edit.clone(),
            site: Location::caller(),
            label: None,
            description: None,
            placeholder: String::new(),
            language: None,
            highlighter: None,
            highlight_key: None,
            syntax_theme: None,
            style: None,
            width: None,
            rows: 8,
            height: None,
            max_height: None,
            plain: false,
            scroll_bar: EditorScrollBar::None,
            line_numbers: true,
            first_line: 1,
            gutter_digits: None,
            gutter_width: None,
            highlight_active_line: true,
            highlight_matching_brackets: true,
            wrap: false,
            wrap_anywhere: false,
            indent: IndentStyle::default(),
            indent_with_tab: true,
            auto_indent: true,
            auto_close_pairs: false,
            line_home_end: true,
            reveal_caret_on_focus: false,
            spellcheck: false,
            trailing_space_on_double_click: false,
            invalid: false,
            read_only: false,
            state: State::Rest,
            extra_spans: Vec::new(),
            line_fills: Vec::new(),
            caret_color: None,
            caret_blink: None,
            caret_style: None,
            selection_color: None,
            selection_style: None,
            lens: None,
            on_submit: None,
            on_key: None,
            on_change: None,
            on_selection: None,
            on_input_press: None,
            on_paste: None,
            on_copy: None,
            on_secondary: None,
            field_menu: None,
            field_menu_disabled: false,
            on_blur: None,
            on_focus_change: None,
            folds: Vec::new(),
            on_fold_toggle: None,
            layout_handle: None,
        }
    }

    /// Sets the language name or alias for syntax highlighting (e.g. `"rust"`, `"sql"`, `"ts"`).
    /// Uses the built-in `rune-highlights` lexers when the `syntax` feature is enabled, or
    /// forwards the language name to a custom [`Self::highlighter`].
    pub fn language(mut self, lang: impl Into<String>) -> Self {
        let lang = lang.into();
        self.language = (!lang.trim().is_empty()).then_some(lang);
        self
    }

    /// Sets an optional language name for syntax highlighting (`None` disables language lexing).
    pub fn language_opt(mut self, lang: Option<String>) -> Self {
        self.language = lang.filter(|s| !s.trim().is_empty());
        self
    }

    /// Uses `highlighter` (cached per highlighter, language, theme, and buffer text) instead of
    /// the built-in lexers.
    pub fn highlighter(mut self, highlighter: Highlighter) -> Self {
        self.highlighter = Some(HighlightSource::Syntax(highlighter));
        self
    }

    /// Shorthand for [`Self::highlighter`] with a custom `(Option<&str>, &str) -> Vec<Highlight>`
    /// callback.
    pub fn highlight_with<F: Fn(Option<&str>, &str) -> Vec<Highlight> + 'static>(self, f: F) -> Self {
        self.highlighter(Highlighter::new(f))
    }

    /// Supplies a custom span highlighter returning [`rune::Span`] ranges directly for the buffer.
    /// Works even when the optional `syntax` feature is disabled, and caches output per buffer
    /// revision so caret moves and scrolling skip re-highlighting.
    pub fn highlight_spans<F: Fn(&str) -> Vec<Span> + 'static>(mut self, f: F) -> Self {
        self.highlighter = Some(HighlightSource::custom_spans(f));
        self
    }

    /// Disambiguates cached highlight output when a custom highlighter closure captures external
    /// state (such as a theme toggle or search query), regardless of builder call order.
    pub fn highlight_key(mut self, key: impl Hash) -> Self {
        let k = hash_of(key);
        self.highlight_key = Some(match self.highlight_key {
            Some(prev) => hash_of((prev, k)),
            None => k,
        });
        self
    }

    /// Overrides the [`SyntaxTheme`] used to colour syntax tokens (defaults to
    /// [`SyntaxTheme::from_kit`]).
    pub fn syntax_theme(mut self, theme: SyntaxTheme) -> Self {
        self.syntax_theme = Some(theme);
        self
    }

    /// Overrides the monospace text style (defaults to `k.ty.mono`).
    pub fn style(mut self, style: TextStyle) -> Self {
        self.style = Some(style);
        self
    }

    /// Shows or hides the line-number gutter (`true` by default).
    pub fn line_numbers(mut self, on: bool) -> Self {
        self.line_numbers = on;
        self
    }

    /// Sets the 1-based line number shown for the first logical line (clamped to `>= 1`;
    /// defaults to `1`).
    pub fn first_line(mut self, line: usize) -> Self {
        self.first_line = line.max(1);
        self
    }

    /// Sets a minimum digit-lane width in characters (clamped to `>= 1`) so multiple editors or
    /// chunked views align their gutters consistently.
    pub fn gutter_digits(mut self, digits: usize) -> Self {
        self.gutter_digits = Some(digits.max(1));
        self
    }

    /// Sets an explicit outer gutter width in points (finite values `> 0.0` skip digit
    /// measurement; other values revert to automatic sizing).
    pub fn gutter_width(mut self, width: f32) -> Self {
        self.gutter_width = (width.is_finite() && width > 0.0).then_some(width);
        self
    }

    /// Highlights the active caret line across both the gutter and code pane (`true` by default).
    pub fn highlight_active_line(mut self, on: bool) -> Self {
        self.highlight_active_line = on;
        self
    }

    /// Highlights matching `()`, `[]`, and `{}` pairs when the caret sits beside a bracket
    /// (`true` by default). Uses paint-only [`TextHighlight`](rune::TextHighlight)s so highlighting never reshapes text.
    pub fn highlight_matching_brackets(mut self, on: bool) -> Self {
        self.highlight_matching_brackets = on;
        self
    }

    /// Wraps long lines to the editor width when `true`; keeps lines unwrapped with horizontal
    /// scrolling when `false` (the default). Setting `false` also clears [`Self::wrap_anywhere`].
    pub fn wrap(mut self, on: bool) -> Self {
        self.wrap = on;
        if !on {
            self.wrap_anywhere = false;
        }
        self
    }

    /// Wraps long lines using [`El::wrap_anywhere`](rune::El::wrap_anywhere) so unbroken tokens
    /// break inside the viewport without horizontal overflow (`false` by default). Enabling
    /// `wrap_anywhere(true)` also enables [`Self::wrap`].
    pub fn wrap_anywhere(mut self, on: bool) -> Self {
        self.wrap_anywhere = on;
        if on {
            self.wrap = true;
        }
        self
    }

    /// Sets the indentation unit used by `Tab`, `Shift+Tab`, and auto-indent
    /// (defaults to [`IndentStyle::Spaces(4)`](IndentStyle::Spaces)).
    pub fn indent(mut self, style: IndentStyle) -> Self {
        self.indent = style;
        self
    }

    /// Convenience setter for space indentation of `spaces` columns (minimum 1).
    pub fn tab_width(mut self, spaces: usize) -> Self {
        self.indent = IndentStyle::Spaces(spaces.max(1));
        self
    }

    /// Convenience setter switching between literal `\t` tabs (`true`) and spaces (`false`).
    pub fn use_tabs(mut self, tabs: bool) -> Self {
        self.indent = if tabs { IndentStyle::Tabs } else { IndentStyle::Spaces(self.indent.width()) };
        self
    }

    /// Whether `Tab` / `Shift+Tab` indent and outdent instead of moving focus (`true` by default).
    pub fn indent_with_tab(mut self, on: bool) -> Self {
        self.indent_with_tab = on;
        self
    }

    /// Preserves leading whitespace and indents new blocks on `Enter` (`true` by default).
    pub fn auto_indent(mut self, on: bool) -> Self {
        self.auto_indent = on;
        self
    }

    /// Opt-in auto-closing for `()`, `[]`, `{}`, `""`, `''`, and backticks, plus selection
    /// wrapping, closer overtype, and paired backspace deletion (`false` by default).
    pub fn auto_close_pairs(mut self, on: bool) -> Self {
        self.auto_close_pairs = on;
        self
    }

    /// Placeholder text shown when the editor is empty.
    pub fn placeholder(mut self, p: impl Into<String>) -> Self {
        self.placeholder = p.into();
        self
    }

    /// Accessible name for the inner editor (accessibility-only; wrap in [`crate::Field`] for a
    /// visible label).
    pub fn label(mut self, l: impl Into<String>) -> Self {
        self.label = Some(l.into());
        self
    }

    /// Accessible help or validation description for the inner editor (accessibility-only).
    pub fn description(mut self, d: impl Into<String>) -> Self {
        self.description = Some(d.into());
        self
    }

    /// Explicit width in points, or `None` (default) to fill the parent width.
    pub fn width(mut self, w: Option<f32>) -> Self {
        self.width = w;
        self
    }

    /// Minimum visible line count when no fixed [`Self::height`] is set (default `8`).
    pub fn rows(mut self, r: usize) -> Self {
        self.rows = r.max(1);
        self
    }

    /// Fixed editor height in points with internal vertical scrolling.
    pub fn height(mut self, h: f32) -> Self {
        self.height = Some(h);
        self
    }

    /// Maximum editor height in points before internal vertical scrolling begins.
    pub fn max_height(mut self, h: f32) -> Self {
        self.max_height = Some(h);
        self
    }

    /// Borderless mode for embedding inside a custom surface (no fill, shadow, or focus ring).
    pub fn plain(mut self) -> Self {
        self.plain = true;
        self
    }

    /// Attaches kit scroll bars to the internal scroll viewport(s) (`false` by default).
    pub fn scroll_bar(mut self, on: bool) -> Self {
        self.scroll_bar = if on { EditorScrollBar::Kit } else { EditorScrollBar::None };
        self
    }

    /// Attaches styled scroll bars to the internal scroll viewport(s).
    pub fn scroll_bar_styled(mut self, style: ScrollBarStyle) -> Self {
        self.scroll_bar = EditorScrollBar::Styled(style);
        self
    }

    /// Uses visual line start/end for plain `Home`/`End` on macOS (`true` by default).
    pub fn line_home_end(mut self, on: bool) -> Self {
        self.line_home_end = on;
        self
    }

    /// Brings the caret into view when the editor gains focus (`false` by default).
    pub fn reveal_caret_on_focus(mut self, on: bool) -> Self {
        self.reveal_caret_on_focus = on;
        self
    }

    /// Enables or disables spellchecking (`false` by default for code).
    pub fn spellcheck(mut self, on: bool) -> Self {
        self.spellcheck = on;
        self
    }

    /// Whether double-clicking a word on Windows also selects immediately following spaces and
    /// tabs ([`El::trailing_space_on_double_click`](rune::El::trailing_space_on_double_click)).
    /// Defaults to `false` for code.
    pub fn trailing_space_on_double_click(mut self, on: bool) -> Self {
        self.trailing_space_on_double_click = on;
        self
    }

    /// Marks the editor as invalid (danger outline / ink).
    pub fn invalid(mut self, invalid: bool) -> Self {
        self.invalid = invalid;
        self
    }

    /// Makes the code read-only: keeps focus, selection, and Copy while ignoring all editing keys
    /// and letting `Tab` move focus normally.
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    crate::controls::state_setters!();

    /// Additional spans merged on top of syntax highlighting spans.
    pub fn spans(mut self, spans: impl Into<Vec<Span>>) -> Self {
        self.extra_spans.extend(spans.into());
        self
    }

    /// Adds a full-width [`LineFill`] under the specified byte range.
    pub fn line_fill(mut self, fill: LineFill) -> Self {
        self.line_fills.push(fill);
        self
    }

    /// Adds multiple full-width [`LineFill`]s.
    pub fn line_fills(mut self, fills: impl IntoIterator<Item = LineFill>) -> Self {
        self.line_fills.extend(fills);
        self
    }

    /// Overrides the insertion caret colour.
    pub fn caret_color(mut self, color: Color) -> Self {
        self.caret_color = Some(color);
        self
    }

    /// Controls caret blinking while focused.
    pub fn caret_blink(mut self, on: bool) -> Self {
        self.caret_blink = Some(on);
        self
    }

    /// Configures the insertion caret's geometry and optional smooth pulse animation.
    pub fn caret_style(mut self, style: CaretStyle) -> Self {
        self.caret_style = Some(style);
        self
    }

    /// Overrides the selection highlight colour.
    pub fn selection_color(mut self, color: Color) -> Self {
        self.selection_color = Some(color);
        self
    }

    /// Overrides active/inactive selection styling.
    pub fn selection_style(mut self, style: SelectionStyle) -> Self {
        self.selection_style = Some(style);
        self
    }

    /// Connects the editor to the app-owned [`TextEdit`].
    pub fn on_edit<S: 'static>(
        mut self,
        f: impl for<'a> Fn(&'a mut S) -> &'a mut TextEdit + 'static,
    ) -> Self {
        self.lens = Some(EditLens::new(f));
        self
    }

    /// Fallible [`Self::on_edit`]: returning `None` drops events and focus sync when the
    /// [`TextEdit`] is gone.
    pub fn on_edit_opt<S: 'static>(
        mut self,
        f: impl for<'a> Fn(&'a mut S) -> Option<&'a mut TextEdit> + 'static,
    ) -> Self {
        self.lens = Some(EditLens::new_opt(f));
        self
    }

    /// Called on submit (`Cmd/Ctrl+Enter`). Skipped when disabled.
    pub fn on_submit<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_submit = Some(TxHandler::new(f));
        self
    }

    /// Intercepts keys on the focused editor before built-in code-editing shortcuts (`Tab`,
    /// `Enter`, auto-close pairs). Return `true` to consume the key.
    pub fn on_key<S: 'static>(
        mut self,
        f: impl Fn(&mut S, &KeyEvent, &mut Tx) -> bool + 'static,
    ) -> Self {
        self.on_key = Some(KeyHandler::new(f));
        self
    }

    /// Called after the buffer text changes (from both default editing and built-in code shortcuts).
    pub fn on_change<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_change = Some(TxHandler::new(f));
        self
    }

    /// Called after caret or selection changes.
    pub fn on_input_selection<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_selection = Some(TxHandler::new(f));
        self
    }

    /// Intercepts primary pointer presses before caret placement or selection drag
    /// ([`rune::El::on_input_press`]). Return `true` to claim the press without disturbing
    /// focus, caret, existing selection, or scroll offset, or `false` to fall through.
    pub fn on_input_press<S: 'static>(
        mut self,
        f: impl Fn(&mut S, &InputPress, &mut Tx) -> bool + 'static,
    ) -> Self {
        self.on_input_press = Some(InputPressHandler::new(f));
        self
    }

    /// Intercepts paste into the focused editor.
    pub fn on_input_paste<S: 'static>(
        mut self,
        f: impl Fn(&mut S, &ClipboardContent, &mut Tx) -> bool + 'static,
    ) -> Self {
        self.on_paste = Some(InputPasteHandler::new(f));
        self
    }

    /// Intercepts Copy and Cut on the focused editor.
    pub fn on_input_copy<S: 'static>(
        mut self,
        f: impl Fn(&mut S, bool, &mut Tx) -> Option<ClipboardContent> + 'static,
    ) -> Self {
        self.on_copy = Some(InputCopyHandler::new(f));
        self
    }

    /// Secondary press (right-click, context menu) on the inner editor.
    pub fn on_secondary_press<S: 'static>(
        mut self,
        f: impl Fn(&mut S, PointerPress, &mut Tx) + 'static,
    ) -> Self {
        self.on_secondary = Some(PointerHandler::new(move |s: &mut S, p, tx| f(s, p.window(), tx)));
        self
    }

    /// Extends or customizes the inner editor's built-in context menu.
    pub fn field_menu<S: 'static>(
        mut self,
        build: impl Fn(&mut S, &FieldMenuContext, PopupMenu) -> PopupMenu + 'static,
        on_pick: impl Fn(&mut S, &str, &FieldMenuContext, &mut Tx) + 'static,
    ) -> Self {
        self.field_menu = Some((
            FieldMenuBuildHandler::new(build),
            FieldMenuPickHandler::new(on_pick),
        ));
        self
    }

    /// Suppresses the inner editor's built-in context menu while keeping secondary-button focus,
    /// caret placement, and spellcheck word selection ([`rune::El::without_field_menu`]).
    pub fn without_field_menu(mut self) -> Self {
        self.field_menu_disabled = true;
        self
    }

    /// Called when the focused inner editor loses focus.
    pub fn on_blur<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_blur = Some(TxHandler::new(f));
        self
    }

    /// Called with `true`/`false` when focus enters or leaves the editor inside the window.
    pub fn on_focus_change<S: 'static>(mut self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.on_focus_change = Some(BoolHandler::new(f));
        self
    }

    /// Sets collapsible 0-based logical line ranges concealed via [`El::conceal`](rune::El::conceal)
    /// without mutating the underlying [`TextEdit`].
    pub fn folds(mut self, folds: &[FoldRange]) -> Self {
        self.folds = folds.to_vec();
        self
    }

    /// Appends a single collapsible 0-based [`FoldRange`].
    pub fn fold(mut self, fold: FoldRange) -> Self {
        self.folds.push(fold);
        self
    }

    /// Invoked with the 0-based source `start_line` when a gutter fold disclosure button is
    /// pressed. Skipped when disabled.
    pub fn on_fold_toggle<S: 'static>(
        mut self,
        f: impl Fn(&mut S, usize, &mut Tx) + 'static,
    ) -> Self {
        self.on_fold_toggle = Some(erase_fold_toggle(f));
        self
    }

    /// Attaches a [`CodeLayoutHandle`] that receives the latest settled [`CodeLayoutSnapshot`]
    /// and internal scroll viewport offset for source-position anchor reads and restoration.
    pub fn layout_handle(mut self, handle: &CodeLayoutHandle) -> Self {
        self.layout_handle = Some(handle.clone());
        self
    }
}
