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
    AlertDialog, Article, Banner, Blockquote, Canvas, Code, ColorWell, ComboBox, EditableComboBox,
    Complementary, Comment, ContentInfo, Definition, DescriptionList, Details, Dialog, Document,
    Feed, Figure, Footer, Form, Grid, GridCell, Group, Header, Heading, ListBox, Log, Main,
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

#[doc(hidden)]
pub mod actions {
    use super::Action;
    #[doc(hidden)]
    pub const EXPLICIT: [Action; 2] = [Action::Click, Action::Focus];
}
