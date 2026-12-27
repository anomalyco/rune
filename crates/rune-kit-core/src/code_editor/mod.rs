//! Multi-line code editor ([`CodeEditor`]), read-only `&str` source view ([`CodeView`]), and
//! standalone line-number gutter ([`LineNumberGutter`]) sharing cached syntax highlighting,
//! active-line highlight, configurable `first_line` / digit-lane gutter sizing, horizontal scroll,
//! word wrap, and `wrap_anywhere` visual-row alignment.
//!
//! ```
//! # use rune::TextEdit;
//! # use rune_kit_core::{CodeEditor, Kit};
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
#[cfg(test)]
mod decoration_tests;
mod edit;
#[cfg(test)]
mod enter_passthrough_tests;
mod fold;
#[cfg(test)]
mod fold_a11y_tests;
#[cfg(test)]
mod fold_anchor_tests;
#[cfg(test)]
mod fold_byte_map_tests;
mod gutter;
#[cfg(test)]
mod gutter_press_tests;
mod highlight;
#[cfg(test)]
mod highlight_large_tests;
#[cfg(test)]
mod hover_offset_tests;
#[cfg(test)]
mod multi_caret_tests;
mod rooms;
#[cfg(test)]
mod rooms_tests;
mod source;
#[cfg(test)]
mod parity_and_layout_tests;
#[cfg(test)]
mod source_tests;
mod surface;
#[cfg(test)]
mod tests;
mod view;

use std::panic::Location;

use rune::{
    BoolHandler, CaretStyle, ClipboardContent, Color, EditLens, El, FieldMenuBuildHandler, FieldMenuContext,
    FieldMenuPickHandler, InputCopyHandler, InputPasteHandler, InputPress, InputPressHandler, KeyEvent, KeyHandler,
    MultiCaretClick, PointerHandler, PointerPress, PopupMenu, TextEdit, Tx, TxHandler,
};

use self::highlight::HighlightSource;
pub(super) use self::surface::{CodeSurfaceOpts, EditorScrollBar, impl_code_surface_builders};
use crate::State;
#[cfg(test)]
use crate::syntax::SyntaxTheme;

pub use self::anchor::{
    CodeLayoutHandle, CodeLayoutOptions, CodeLayoutSnapshot, SourceAnchor, VisibleLineMetrics, VisualRow,
    byte_to_line_col, line_col_to_byte,
};
pub use self::brackets::find_matching_bracket as match_bracket;
pub use self::edit::{IndentStyle, auto_indent_enter, indent_selection, outdent_selection};
pub use self::fold::{
    FOLD_LANE_WIDTH, FoldByteMap, FoldLabel, FoldMap, FoldRange, map_display_to_source_byte,
    map_source_to_display_byte, source_line_starts, toggle_fold,
};
#[cfg(test)]
pub(crate) use self::gutter::{GutterCaches, gutter_caches_slot};
pub use self::gutter::{
    GutterEvent, GutterLineFill, GutterMarker, GutterPhase, LineNumberGutter, MARKER_LANE_WIDTH, MarkerEvent,
    MarkerTone, gutter_width_for_digits, gutter_width_for_lines,
};
pub use self::highlight::HighlightSpanFn;
pub use self::source::CodeView;

/// Vertical padding inside the editor viewport (shared by gutter and code pane).
pub(super) const PAD_Y: f32 = 8.0;
/// Horizontal padding inside the code pane.
pub(super) const PAD_X: f32 = 10.0;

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
/// - Line-based `Home`/`End` on ([`Self::line_home_end`]), spellcheck off, double-click trailing whitespace off on Windows ([`Self::trailing_space_on_double_click`]), and additive multi-caret click on ([`Self::multi_caret_click`], defaulting to [`MultiCaretClick::Primary`]).
pub struct CodeEditor {
    pub(super) spec: Box<rune::el::InputSpec>,
    pub(super) surface: CodeSurfaceOpts,
    pub(super) language: Option<String>,
    highlighter: Option<HighlightSource>,
    pub(super) highlight_key: Option<u64>,
    pub(super) gutter_width: Option<f32>,
    pub(super) wrap: bool,
    pub(super) wrap_anywhere: bool,
    pub(super) placeholder: String,
    pub(super) gutter_line_selection: bool,
    pub(super) highlight_active_line: bool,
    pub(super) highlight_matching_brackets: bool,
    pub(super) indent: IndentStyle,
    pub(super) indent_with_tab: bool,
    pub(super) handle_enter: bool,
    pub(super) auto_indent: bool,
    pub(super) auto_close_pairs: bool,
    pub(super) line_home_end: bool,
    pub(super) reveal_caret_on_focus: bool,
    pub(super) drag_selection: bool,
    pub(super) accepts_text_drop: bool,
    pub(super) spellcheck: bool,
    pub(super) trailing_space_on_double_click: bool,
    pub(super) multi_caret_click: MultiCaretClick,
    pub(super) invalid: bool,
    pub(super) read_only: bool,
    pub(super) state: State,
    pub(super) caret_color: Option<Color>,
    pub(super) caret_blink: Option<bool>,
    pub(super) caret_style: Option<CaretStyle>,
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
    pub(super) rooms: self::rooms::LineOverlays,
}

impl CodeEditor {
    /// Creates a code editor bound to `edit`. Pair with [`Self::on_edit`] so keyboard and
    /// pointer input update your model.
    #[track_caller]
    pub fn new(edit: &TextEdit) -> CodeEditor {
        CodeEditor {
            spec: rune::el::InputSpec::acquire_snapshot_certified(edit),
            surface: CodeSurfaceOpts::new(Location::caller(), Some(8)),
            language: None,
            highlighter: None,
            highlight_key: None,
            gutter_width: None,
            wrap: false,
            wrap_anywhere: false,
            placeholder: String::new(),
            gutter_line_selection: true,
            highlight_active_line: true,
            highlight_matching_brackets: true,
            indent: IndentStyle::default(),
            indent_with_tab: true,
            handle_enter: true,
            auto_indent: true,
            auto_close_pairs: false,
            line_home_end: true,
            reveal_caret_on_focus: false,
            drag_selection: true,
            accepts_text_drop: true,
            spellcheck: false,
            trailing_space_on_double_click: false,
            multi_caret_click: MultiCaretClick::Primary,
            invalid: false,
            read_only: false,
            state: State::Rest,
            caret_color: None,
            caret_blink: None,
            caret_style: None,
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
            rooms: self::rooms::LineOverlays::default(),
        }
    }

    impl_code_surface_builders!();

    /// Leaves `height` logical points under a 0-based source line and shows `child` there.
    ///
    /// Multiple rooms under the same line stack top-to-bottom in call order. Rooms with a
    /// non-positive or non-finite `height`, on a secure buffer, past the last source line, or
    /// under a line hidden inside a collapsed fold are omitted.
    pub fn line_room(mut self, line: usize, height: f32, child: El) -> Self {
        self.rooms.rooms.push(self::rooms::LineRoom { line, height, child });
        self
    }

    /// Shows `child` at the first visual row of a 0-based source line, pinned over the trailing
    /// end of its line number without widening the gutter.
    ///
    /// Omitted when line numbers are hidden, on a secure buffer, past the last source line, or on
    /// a line hidden inside a collapsed fold.
    pub fn line_button(mut self, line: usize, child: El) -> Self {
        self.rooms.buttons.push(self::rooms::LineButton { line, child });
        self
    }

    /// Reports the 0-based source line under the pointer across line numbers, text, and trailing
    /// blank space, or `None` when the pointer leaves the editor's lines.
    ///
    /// A pointer beside or over a [`Self::line_room`] counts as the line above it. Consecutive
    /// moves on the same line are deduplicated. Skipped when disabled.
    pub fn on_line_hover<S: 'static>(mut self, f: impl Fn(&mut S, Option<usize>, &mut Tx) + 'static) -> Self {
        self.rooms.on_hover = Some(self::rooms::erase_line_hover(f));
        self
    }

    /// Selects full logical lines on primary gutter press and drag (`true` by default).
    ///
    /// Disable when handling gutter gestures exclusively via [`Self::on_gutter_press`].
    pub fn gutter_line_selection(mut self, on: bool) -> Self {
        self.gutter_line_selection = on;
        self
    }

    /// Highlights the caret line when collapsed or the selection's active `focus` line across both
    /// the gutter and code pane (`true` by default), keeping full-line forward selections ending at
    /// `'\n'` on the last selected line.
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

    /// Whether plain `Enter` is handled by `CodeEditor` for newline insertion and auto-indent
    /// (`true` by default).
    ///
    /// Set to `false` to pass plain `Enter` through to the underlying text input so the host's
    /// [`TextEdit`] configuration decides what happens: by default it fires [`Self::on_submit`]
    /// (or the window's [`El::default_button`](rune::El::default_button) when none is set) while
    /// `Shift+Enter` still inserts a newline; when the [`TextEdit`] opts into
    /// [`TextEdit::with_return_inserts_newline`], plain `Enter` inserts a raw newline (including
    /// across multiple carets) and `Cmd/Ctrl+Enter` submits.
    pub fn handle_enter(mut self, on: bool) -> Self {
        self.handle_enter = on;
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

    /// Whether dragging inside a non-empty selection starts a built-in text drag
    /// ([`El::drag_selection`](rune::El::drag_selection)). On by default (`true`).
    pub fn drag_selection(mut self, on: bool) -> Self {
        self.drag_selection = on;
        self
    }

    /// Whether dropping plain text inserts it into this editor
    /// ([`El::accepts_text_drop`](rune::El::accepts_text_drop)). On by default (`true`).
    pub fn accepts_text_drop(mut self, on: bool) -> Self {
        self.accepts_text_drop = on;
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

    /// Configures modifier+click additive multi-caret placement and dragging
    /// ([`El::multi_caret_click`](rune::El::multi_caret_click)). Defaults to
    /// [`MultiCaretClick::Primary`] (`⌘+click` on macOS, `Ctrl+click` elsewhere).
    pub fn multi_caret_click(mut self, mode: impl Into<MultiCaretClick>) -> Self {
        self.multi_caret_click = mode.into();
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

    /// Connects the editor to the app-owned [`TextEdit`].
    pub fn on_edit<S: 'static>(mut self, f: impl for<'a> Fn(&'a mut S) -> &'a mut TextEdit + 'static) -> Self {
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

    /// Called on submit (`Cmd/Ctrl+Enter`, or plain `Enter` when [`Self::handle_enter`] is `false`
    /// and the underlying [`TextEdit`]'s [`return_inserts_newline`](TextEdit::return_inserts_newline)
    /// is `false`). Skipped when disabled.
    pub fn on_submit<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_submit = Some(TxHandler::new(f));
        self
    }

    /// Intercepts keys on the focused editor before built-in code-editing shortcuts (`Tab`,
    /// `Enter`, auto-close pairs). Return `true` to consume the key.
    pub fn on_key<S: 'static>(mut self, f: impl Fn(&mut S, &KeyEvent, &mut Tx) -> bool + 'static) -> Self {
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
    pub fn on_input_press<S: 'static>(mut self, f: impl Fn(&mut S, &InputPress, &mut Tx) -> bool + 'static) -> Self {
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
    pub fn on_secondary_press<S: 'static>(mut self, f: impl Fn(&mut S, PointerPress, &mut Tx) + 'static) -> Self {
        self.on_secondary = Some(PointerHandler::new(move |s: &mut S, p, tx| f(s, p.window(), tx)));
        self
    }

    /// Extends or customizes the inner editor's built-in context menu.
    pub fn field_menu<S: 'static>(
        mut self,
        build: impl Fn(&mut S, &FieldMenuContext, PopupMenu) -> PopupMenu + 'static,
        on_pick: impl Fn(&mut S, &str, &FieldMenuContext, &mut Tx) + 'static,
    ) -> Self {
        self.field_menu = Some((FieldMenuBuildHandler::new(build), FieldMenuPickHandler::new(on_pick)));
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
}
