#![forbid(unsafe_code)]

#[doc(hidden)]
pub mod roles;

#[cfg(feature = "a11y-tree")]
pub use rune_a11y::{Action, Role};

#[cfg(not(feature = "a11y-tree"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Role {
    #[default]
    Unknown, TextRun, Cell, Label, Image, Link, Row, ListItem, ListMarker, TreeItem,
    ListBoxOption, MenuItem, MenuListOption, Paragraph, GenericContainer, CheckBox, RadioButton,
    TextInput, Button, DefaultButton, Pane, RowHeader, ColumnHeader, RowGroup, List, Table,
    Switch, Menu, MultilineTextInput, SearchInput, DateInput, DateTimeInput, WeekInput, MonthInput,
    TimeInput, EmailInput, NumberInput, PasswordInput, PhoneNumberInput, UrlInput, Alert,
    AlertDialog, Application, Article, Banner, Blockquote, Canvas, Code, ColorWell, ComboBox, EditableComboBox,
    Complementary, Comment, ContentInfo, Definition, DescriptionList, Details, Dialog, Document,
    Feed, Figure, Footer, Form, Grid, GridCell, Group, Header, Heading, ListBox, Log, Main, Mark,
    MenuBar, MenuItemCheckBox, MenuItemRadio, Meter, Navigation, Note, ProgressIndicator,
    RadioGroup, Region, RootWebArea, ScrollBar, ScrollView, Search, Section, SectionFooter,
    SectionHeader, Slider, SpinButton, Splitter, Status, SvgRoot, Tab, TabList, TabPanel, Term,
    Timer, Toolbar, Tooltip, Tree, TreeGrid, Window, Terminal,
}

#[cfg(not(feature = "a11y-tree"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Action {
    Click, Focus, Collapse, Expand, CustomAction, Decrement, Increment, ReplaceSelectedText,
    ScrollDown, ScrollLeft, ScrollRight, ScrollUp, ScrollIntoView, ScrollToPoint, SetScrollOffset,
    SetTextSelection, SetValue, ShowContextMenu,
}

#[cfg(not(feature = "a11y-tree"))]
impl Action {
    #[inline]
    pub const fn mask(self) -> u32 { 1u32 << (self as u8) }
}

/// A delegated assistive-technology text request delivered to
/// [`El::on_a11y_text_action`](crate::El::on_a11y_text_action) on an unbound
/// [`text_input`](crate::text_input).
///
/// Selection offsets are UTF-8 byte offsets into the element's published text, preserving
/// selection direction when `anchor > focus`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum A11yTextAction {
    /// Move the caret or selection to `anchor..focus` (or reversed when `anchor > focus`), in
    /// UTF-8 byte offsets into the element's published text.
    SetTextSelection {
        /// Selection anchor UTF-8 byte offset.
        anchor: usize,
        /// Selection focus (active caret) UTF-8 byte offset.
        focus: usize,
    },
    /// Replace the provider's current selection with `text` (or insert at a collapsed caret).
    ReplaceSelectedText {
        /// Replacement text supplied by the assistive client.
        text: String,
    },
    /// Replace the provider's entire text value with `value`.
    SetValue {
        /// New whole-value text supplied by the assistive client.
        value: String,
    },
}

impl A11yTextAction {
    /// The corresponding [`Action`] kind for this delegated text request.
    #[inline]
    pub const fn action(&self) -> Action {
        match self {
            Self::SetTextSelection { .. } => Action::SetTextSelection,
            Self::ReplaceSelectedText { .. } => Action::ReplaceSelectedText,
            Self::SetValue { .. } => Action::SetValue,
        }
    }
}

/// Compact 1-byte bitmask for [`El::a11y_text_actions`](crate::El::a11y_text_actions), fitting in
/// `A11yProxy`'s trailing padding without growing `A11yMore`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[doc(hidden)]
pub struct A11yTextActions(u8);

impl A11yTextActions {
    const SET_TEXT_SELECTION: u8 = 1 << 0;
    const REPLACE_SELECTED_TEXT: u8 = 1 << 1;
    const SET_VALUE: u8 = 1 << 2;
    const EDIT_MASK: u8 = Self::REPLACE_SELECTED_TEXT | Self::SET_VALUE;
    const EXPLICIT: u8 = 1 << 7;

    #[doc(hidden)]
    pub const EMPTY: Self = Self(0);

    #[doc(hidden)]
    pub fn from_slice(actions: &[Action]) -> Self {
        let mut bits = Self::EXPLICIT;
        for &action in actions {
            match action {
                Action::SetTextSelection => bits |= Self::SET_TEXT_SELECTION,
                Action::ReplaceSelectedText => bits |= Self::REPLACE_SELECTED_TEXT,
                Action::SetValue => bits |= Self::SET_VALUE,
                _ => {}
            }
        }
        Self(bits)
    }

    #[inline]
    #[doc(hidden)]
    pub const fn is_set(self) -> bool {
        (self.0 & Self::EXPLICIT) != 0
    }

    #[inline]
    #[doc(hidden)]
    pub const fn allows_edit(self) -> bool {
        (self.0 & Self::EDIT_MASK) != 0
    }

    #[inline]
    #[doc(hidden)]
    pub const fn contains(self, action: Action) -> bool {
        let bit = match action {
            Action::SetTextSelection => Self::SET_TEXT_SELECTION,
            Action::ReplaceSelectedText => Self::REPLACE_SELECTED_TEXT,
            Action::SetValue => Self::SET_VALUE,
            _ => return false,
        };
        (self.0 & bit) != 0
    }
}

#[doc(hidden)]
pub mod actions {
    use super::Action;
    #[doc(hidden)]
    pub const EXPLICIT: [Action; 2] = [Action::Click, Action::Focus];
    #[doc(hidden)]
    pub const TEXT: [Action; 3] = [
        Action::SetTextSelection,
        Action::ReplaceSelectedText,
        Action::SetValue,
    ];
}
