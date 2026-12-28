//! Semantic roles, actions, ARIA state enums, text style tokens, and adapter handler traits.

#![forbid(unsafe_code)]

use crate::geometry::Point;
use crate::model::{NodeId, TreeId, TreeUpdate};

/// Semantic role of an accessibility node.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Role {
    #[default]
    Unknown,
    TextRun,
    Cell,
    Label,
    Image,
    Link,
    Row,
    ListItem,
    ListMarker,
    TreeItem,
    ListBoxOption,
    MenuItem,
    MenuListOption,
    Paragraph,
    GenericContainer,
    CheckBox,
    RadioButton,
    TextInput,
    Button,
    DefaultButton,
    Pane,
    RowHeader,
    ColumnHeader,
    RowGroup,
    List,
    Table,
    Switch,
    Menu,
    MultilineTextInput,
    SearchInput,
    DateInput,
    DateTimeInput,
    WeekInput,
    MonthInput,
    TimeInput,
    EmailInput,
    NumberInput,
    PasswordInput,
    PhoneNumberInput,
    UrlInput,
    Alert,
    AlertDialog,
    Application,
    Article,
    Banner,
    Blockquote,
    Canvas,
    Code,
    ColorWell,
    ComboBox,
    EditableComboBox,
    Complementary,
    Comment,
    ContentInfo,
    Definition,
    DescriptionList,
    Details,
    Dialog,
    Document,
    Feed,
    Figure,
    Footer,
    Form,
    Grid,
    GridCell,
    Group,
    Header,
    Heading,
    ListBox,
    Log,
    Main,
    Mark,
    MenuBar,
    MenuItemCheckBox,
    MenuItemRadio,
    Meter,
    Navigation,
    Note,
    ProgressIndicator,
    RadioGroup,
    Region,
    RootWebArea,
    ScrollBar,
    ScrollView,
    Search,
    Section,
    SectionFooter,
    SectionHeader,
    Slider,
    SpinButton,
    Splitter,
    Status,
    SvgRoot,
    Tab,
    TabList,
    TabPanel,
    Term,
    Timer,
    Toolbar,
    Tooltip,
    Tree,
    TreeGrid,
    Window,
    Terminal,
}

/// An action that an assistive technology can perform on a node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Action {
    Click,
    Focus,
    Collapse,
    Expand,
    CustomAction,
    Decrement,
    Increment,
    ReplaceSelectedText,
    ScrollDown,
    ScrollLeft,
    ScrollRight,
    ScrollUp,
    ScrollIntoView,
    ScrollToPoint,
    SetScrollOffset,
    SetTextSelection,
    SetValue,
    ShowContextMenu,
}

impl Action {
    #[inline]
    pub const fn mask(self) -> u32 {
        1u32 << (self as u8)
    }
}

/// Logical orientation of a widget such as a slider, scrollbar, or tab list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Orientation {
    Horizontal,
    Vertical,
}

/// Text writing direction of a text run or container.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TextDirection {
    LeftToRight,
    RightToLeft,
    TopToBottom,
    BottomToTop,
}

/// Validation state (`aria-invalid`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Invalid {
    True,
    Grammar,
    Spelling,
}

/// Tri-state toggle value (`aria-checked` / `aria-pressed`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Toggled {
    False,
    True,
    Mixed,
}

/// Live-region politeness level (`aria-live`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Live {
    Off,
    Polite,
    Assertive,
}

/// Sort order of a table column or row header (`aria-sort`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum SortDirection {
    Ascending,
    Descending,
    Other,
}

/// Current-item indicator (`aria-current`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum AriaCurrent {
    False,
    True,
    Page,
    Step,
    Location,
    Date,
    Time,
}

/// Autocomplete behavior (`aria-autocomplete`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum AutoComplete {
    Inline,
    List,
    Both,
}

/// Popup type triggered by an interactive control (`aria-haspopup`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum HasPopup {
    Menu,
    Listbox,
    Tree,
    Grid,
    Dialog,
}

/// Marker style of a list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ListStyle {
    Circle,
    Disc,
    Image,
    Numeric,
    Square,
    Other,
}

/// Scroll step unit for directional scroll actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ScrollUnit {
    Item,
    Page,
}

/// Target alignment hint for [`Action::ScrollIntoView`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ScrollHint {
    TopLeft,
    BottomRight,
    TopEdge,
    BottomEdge,
    LeftEdge,
    RightEdge,
}

/// A position inside a text run (or byte offset inside a long text field).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextPosition {
    pub node: NodeId,
    pub character_index: usize,
}

/// Anchor-to-focus text selection span.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextSelection {
    pub anchor: TextPosition,
    pub focus: TextPosition,
}

/// An application-defined custom accessibility action advertised on a node.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CustomAction {
    pub id: i32,
    pub description: String,
}

/// A text-editing operation requested by an assistive technology, resolved against the field's
/// live text and clipboard on the UI thread.
///
/// Offsets are Unicode scalar value (character) indices into the field's text.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TextEdit {
    /// Insert text at the given character offset.
    Insert(usize, Box<str>),
    /// Delete the character range `from..to`.
    Delete(usize, usize),
    /// Copy the character range `from..to` to the clipboard.
    Copy(usize, usize),
    /// Cut the character range `from..to` to the clipboard.
    Cut(usize, usize),
    /// Paste the clipboard at the given character offset.
    Paste(usize),
    /// Replace the current selection with the given text (or insert at the caret).
    Replace(Box<str>),
}

/// Payload accompanying an [`ActionRequest`].
#[derive(Clone, Debug, PartialEq)]
pub enum ActionData {
    CustomAction(i32),
    Value(Box<str>),
    NumericValue(f64),
    ScrollUnit(ScrollUnit),
    ScrollHint(ScrollHint),
    ScrollToPoint(Point),
    SetScrollOffset(Point),
    SetTextSelection(TextSelection),
    Edit(TextEdit),
}

/// A semantic action request dispatched from a platform accessibility bridge.
#[derive(Clone, Debug, PartialEq)]
pub struct ActionRequest {
    pub action: Action,
    pub target_tree: TreeId,
    pub target_node: NodeId,
    pub data: Option<ActionData>,
}

/// Callback invoked by a platform bridge when an assistive client first queries the tree.
pub trait ActivationHandler {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate>;
}

/// Callback invoked by a platform bridge when an assistive client performs an action.
pub trait ActionHandler {
    fn do_action(&mut self, request: ActionRequest);
}

/// Callback invoked by a platform bridge when assistive clients disconnect.
pub trait DeactivationHandler {
    fn deactivate_accessibility(&mut self);
}