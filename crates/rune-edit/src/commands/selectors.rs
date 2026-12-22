macro_rules! define_edit_cmds {
    (
        paired_moves { $( $(#[$p_doc:meta])* $p_var:ident => $p_stem:literal, )* }
        extend_only_moves { $( $(#[$e_doc:meta])* $e_var:ident => $e_stem:literal, )* }
        units { $( $(#[$u_doc:meta])* $u_var:ident => [$($u_stem:literal),+], )* }
    ) => {
        /// A standard text-editing command resolved by the host platform's keybinding system (such as
        /// macOS AppKit `NSStandardKeyBindingResponding` selectors from `DefaultKeyBinding.dict`).
        #[doc(hidden)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum EditCmd {
            $( $(#[$p_doc])* $p_var { extend: bool }, )*
            $( $(#[$e_doc])* $e_var { extend: bool }, )*
            $( $(#[$u_doc])* $u_var, )*
        }

        impl EditCmd {
            /// Maps a macOS AppKit `NSStandardKeyBindingResponding` selector name (from
            /// `-[NSTextInputClient doCommandBySelector:]`) to an [`EditCmd`].
            ///
            /// Returns `None` for `noop:`, `cancelOperation:`, viewport-only scroll selectors
            /// (`scrollPageUp:`, `scrollPageDown:`, `scrollToBeginningOfDocument:`,
            /// `scrollToEndOfDocument:`), and unrecognized selectors. Always returns `None` on
            /// browser `wasm32-unknown-unknown` builds outside `test`, where AppKit
            /// `doCommandBySelector:` is never invoked.
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(test))))]
            pub fn from_macos_selector(selector: &str) -> Option<Self> {
                let stem = selector.strip_suffix(':')?;
                let (stem, extend) = match stem.strip_suffix("AndModifySelection") {
                    Some(base) => (base, true),
                    None => (stem, false),
                };
                match stem {
                    $( $p_stem => Some(Self::$p_var { extend }), )*
                    $( $e_stem if extend => Some(Self::$e_var { extend: true }), )*
                    $( $($u_stem)|+ if !extend => Some(Self::$u_var), )*
                    _ => None,
                }
            }

            /// Maps a macOS AppKit `NSStandardKeyBindingResponding` selector name (from
            /// `-[NSTextInputClient doCommandBySelector:]`) to an [`EditCmd`].
            ///
            /// Always returns `None` on browser `wasm32-unknown-unknown` builds outside `test`,
            /// where AppKit `doCommandBySelector:` is never invoked.
            #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(test)))]
            #[inline]
            pub fn from_macos_selector(_selector: &str) -> Option<Self> {
                None
            }

            const fn move_extend(self) -> Option<bool> {
                match self {
                    $( Self::$p_var { extend } )|* | $( Self::$e_var { extend } )|* => Some(extend),
                    _ => None,
                }
            }

            /// Whether this command only moves the caret or updates selection and is safe on a read-only
            /// text field.
            pub const fn is_read_only_safe(self) -> bool {
                self.move_extend().is_some()
                    || matches!(self, Self::SelectAll | Self::SelectLine | Self::SelectParagraph | Self::SelectWord)
            }

            #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown", not(test)), allow(dead_code))]
            pub(super) const fn preserves_column(self) -> bool {
                matches!(self, Self::MoveUp { .. } | Self::MoveDown { .. } | Self::PageUp { .. } | Self::PageDown { .. })
            }

            #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown", not(test)), allow(dead_code))]
            pub(super) const fn is_multi_caret_move(self) -> bool {
                self.move_extend().is_some()
                    && !matches!(self, Self::MoveToBeginningOfDocument { .. } | Self::MoveToEndOfDocument { .. })
            }

            #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown", not(test)), allow(dead_code))]
            pub(super) const fn hidden_multiline_extend(self) -> bool {
                matches!(self.move_extend(), Some(true))
                    || matches!(self, Self::SelectLine | Self::SelectParagraph | Self::SelectWord)
            }
        }
    };
}

define_edit_cmds! {
    paired_moves {
        /// Logical forward by one grapheme (`moveForward:` / `moveForwardAndModifySelection:`).
        MoveForward => "moveForward",
        /// Logical backward by one grapheme (`moveBackward:` / `moveBackwardAndModifySelection:`).
        MoveBackward => "moveBackward",
        /// Visual left by one grapheme (`moveLeft:` / `moveLeftAndModifySelection:`).
        MoveLeft => "moveLeft",
        /// Visual right by one grapheme (`moveRight:` / `moveRightAndModifySelection:`).
        MoveRight => "moveRight",
        /// Move up one visual line (`moveUp:` / `moveUpAndModifySelection:`).
        MoveUp => "moveUp",
        /// Move down one visual line (`moveDown:` / `moveDownAndModifySelection:`).
        MoveDown => "moveDown",
        /// Logical forward by one word (`moveWordForward:` / `moveWordForwardAndModifySelection:`).
        MoveWordForward => "moveWordForward",
        /// Logical backward by one word (`moveWordBackward:` / `moveWordBackwardAndModifySelection:`).
        MoveWordBackward => "moveWordBackward",
        /// Visual left by one word (`moveWordLeft:` / `moveWordLeftAndModifySelection:`).
        MoveWordLeft => "moveWordLeft",
        /// Visual right by one word (`moveWordRight:` / `moveWordRightAndModifySelection:`).
        MoveWordRight => "moveWordRight",
        /// Move to start of visual line (`moveToBeginningOfLine:` / `*AndModifySelection:`).
        MoveToBeginningOfLine => "moveToBeginningOfLine",
        /// Move to end of visual line (`moveToEndOfLine:` / `*AndModifySelection:`).
        MoveToEndOfLine => "moveToEndOfLine",
        /// Move to visual left end of line (`moveToLeftEndOfLine:` / `*AndModifySelection:`).
        MoveToLeftEndOfLine => "moveToLeftEndOfLine",
        /// Move to visual right end of line (`moveToRightEndOfLine:` / `*AndModifySelection:`).
        MoveToRightEndOfLine => "moveToRightEndOfLine",
        /// Move to start of hard paragraph (`moveToBeginningOfParagraph:` / `*AndModifySelection:`).
        MoveToBeginningOfParagraph => "moveToBeginningOfParagraph",
        /// Move to end of hard paragraph (`moveToEndOfParagraph:` / `*AndModifySelection:`).
        MoveToEndOfParagraph => "moveToEndOfParagraph",
        /// Move to start of document (`moveToBeginningOfDocument:` / `*AndModifySelection:`).
        MoveToBeginningOfDocument => "moveToBeginningOfDocument",
        /// Move to end of document (`moveToEndOfDocument:` / `*AndModifySelection:`).
        MoveToEndOfDocument => "moveToEndOfDocument",
        /// Move caret up one page (`pageUp:` / `pageUpAndModifySelection:`).
        PageUp => "pageUp",
        /// Move caret down one page (`pageDown:` / `pageDownAndModifySelection:`).
        PageDown => "pageDown",
    }
    extend_only_moves {
        /// Move forward to end of current or next hard paragraph (`moveParagraphForwardAndModifySelection:`).
        MoveParagraphForward => "moveParagraphForward",
        /// Move backward to start of current or previous hard paragraph (`moveParagraphBackwardAndModifySelection:`).
        MoveParagraphBackward => "moveParagraphBackward",
    }
    units {
        /// Delete one grapheme/code point backward (`deleteBackward:`).
        DeleteBackward => ["deleteBackward", "deleteBackwardByDecomposingPreviousCharacter"],
        /// Delete one grapheme forward (`deleteForward:`).
        DeleteForward => ["deleteForward"],
        /// Delete one word backward and save to kill buffer (`deleteWordBackward:`).
        DeleteWordBackward => ["deleteWordBackward"],
        /// Delete one word forward and save to kill buffer (`deleteWordForward:`).
        DeleteWordForward => ["deleteWordForward"],
        /// Delete to start of visual line and save to kill buffer (`deleteToBeginningOfLine:`).
        DeleteToBeginningOfLine => ["deleteToBeginningOfLine"],
        /// Delete to end of visual line and save to kill buffer (`deleteToEndOfLine:`).
        DeleteToEndOfLine => ["deleteToEndOfLine"],
        /// Delete to start of hard paragraph and save to kill buffer (`deleteToBeginningOfParagraph:`).
        DeleteToBeginningOfParagraph => ["deleteToBeginningOfParagraph"],
        /// Delete to end of hard paragraph (or trailing newline) and save to kill buffer (`deleteToEndOfParagraph:`).
        DeleteToEndOfParagraph => ["deleteToEndOfParagraph"],
        /// Transpose the two graphemes around (or before at line end) the caret (`transpose:`).
        Transpose => ["transpose"],
        /// Insert the last killed text from the kill buffer (`yank:`). Yanking into a secure field
        /// inserts the existing kill buffer (sanitized and budget-checked, matching paste), while
        /// kill commands in a secure field never record deleted secrets into the kill buffer.
        Yank => ["yank"],
        /// Select all text (`selectAll:`).
        SelectAll => ["selectAll"],
        /// Select the current visual line (`selectLine:`).
        SelectLine => ["selectLine"],
        /// Select the current hard paragraph (`selectParagraph:`).
        SelectParagraph => ["selectParagraph"],
        /// Select the word at the caret (`selectWord:`).
        SelectWord => ["selectWord"],
        /// Insert a newline or submit a single-line field (`insertNewline:` / `insertParagraphSeparator:`).
        InsertNewline => ["insertNewline", "insertParagraphSeparator"],
        /// Insert a literal newline without submitting (`insertNewlineIgnoringFieldEditor:`).
        InsertNewlineIgnoringFieldEditor => ["insertNewlineIgnoringFieldEditor"],
        /// Insert a soft line break (`insertLineBreak:`).
        InsertLineBreak => ["insertLineBreak"],
        /// Insert a tab / indent (`insertTab:` / `insertTabIgnoringFieldEditor:`).
        InsertTab => ["insertTab", "insertTabIgnoringFieldEditor"],
        /// Outdent list (`insertBacktab:`).
        InsertBacktab => ["insertBacktab"],
    }
}

/// Platform text-editing commands resolved for one key press (such as macOS AppKit
/// `doCommandBySelector:` selectors from `DefaultKeyBinding.dict`).
#[doc(hidden)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyCommands {
    /// Recognized [`EditCmd`]s in invocation order.
    pub cmds: Vec<EditCmd>,
    /// True whenever the platform dispatched at least one non-`noop:` selector via
    /// `doCommandBySelector:`, even if no selector mapped to an [`EditCmd`], so bogus Option
    /// character text is never inserted into a focused text field.
    pub from_selector: bool,
}

impl KeyCommands {
    /// Translates macOS `doCommandBySelector:` selector names (in invocation order) into a
    /// [`KeyCommands`] bundle, ignoring empty strings and `"noop:"`. Always returns
    /// [`Self::default()`] on browser `wasm32-unknown-unknown` builds outside `test`, where
    /// AppKit `doCommandBySelector:` is never invoked.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(test))))]
    pub fn from_macos_selectors<S: AsRef<str>>(selectors: &[S]) -> Self {
        let mut cmds = Vec::with_capacity(selectors.len());
        let mut from_selector = false;
        for selector in selectors {
            let s = selector.as_ref();
            if s.is_empty() || s == "noop:" {
                continue;
            }
            from_selector = true;
            if let Some(cmd) = EditCmd::from_macos_selector(s) {
                cmds.push(cmd);
            }
        }
        Self {
            cmds,
            from_selector,
        }
    }

    /// Translates macOS `doCommandBySelector:` selector names into a [`KeyCommands`] bundle.
    ///
    /// Always returns [`Self::default()`] on browser `wasm32-unknown-unknown` builds outside
    /// `test`, where AppKit `doCommandBySelector:` is never invoked.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(test)))]
    #[inline]
    pub fn from_macos_selectors<S: AsRef<str>>(_selectors: &[S]) -> Self {
        Self::default()
    }

    /// True when no selector and no commands are present.
    pub fn is_empty(&self) -> bool {
        !self.from_selector && self.cmds.is_empty()
    }
}
