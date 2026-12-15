//! Direct AT-SPI2 D-Bus wire types, object identifiers, event payloads, and window coordinate
//! conversions.

use core::fmt;
use core::ops::{BitAnd, BitOr, BitXor};

use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Deserialize, Serialize, Serializer};
use zbus::fdo;
use zbus::names::UniqueName;
use zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Signature, Type, Value};

use crate::geometry::{Point, Rect};
use crate::model::NodeId;
use crate::roles::ScrollHint;
use crate::tree::NodeRef;

const ACCESSIBLE_PATH_PREFIX: &str = "/org/a11y/atspi/accessible/";
pub(crate) const ROOT_PATH: &str = "/org/a11y/atspi/accessible/root";
pub(crate) const CACHE_PATH: &str = "/org/a11y/atspi/cache";
pub(crate) const NULL_PATH: &str = "/org/a11y/atspi/null";

pub(crate) fn cache_path() -> OwnedObjectPath {
    ObjectPath::from_static_str_unchecked(CACHE_PATH).into()
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Error {
    Defunct,
    UnsupportedInterface,
    TooManyChildren,
    IndexOutOfRange,
    TooManyCharacters,
    UnsupportedTextGranularity,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Defunct => "defunct",
            Self::UnsupportedInterface => "unsupported interface",
            Self::TooManyChildren => "too many children",
            Self::IndexOutOfRange => "index out of range",
            Self::TooManyCharacters => "too many characters",
            Self::UnsupportedTextGranularity => "unsupported text granularity",
        })
    }
}

impl std::error::Error for Error {}

pub(crate) type Result<T> = core::result::Result<T, Error>;

pub(crate) fn map_error(source: ObjectId, error: Error) -> fdo::Error {
    match error {
        Error::Defunct | Error::UnsupportedInterface => fdo::Error::UnknownObject(source.path().to_string()),
        Error::TooManyChildren => fdo::Error::Failed("Too many children.".into()),
        Error::IndexOutOfRange => fdo::Error::Failed("Index is too big.".into()),
        Error::TooManyCharacters => fdo::Error::Failed("Too many characters.".into()),
        Error::UnsupportedTextGranularity => fdo::Error::Failed("Unsupported text granularity.".into()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NodeIdOrRoot {
    Node(NodeId),
    Root,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ObjectId {
    Root,
    Node { adapter: usize, node: NodeId },
}

impl ObjectId {
    pub(crate) fn to_address(self, bus_name: &UniqueName<'_>) -> ObjectAddress {
        ObjectAddress::new(bus_name, self.path())
    }

    pub(crate) fn path(self) -> OwnedObjectPath {
        match self {
            Self::Root => ObjectPath::from_static_str_unchecked(ROOT_PATH).into(),
            Self::Node { adapter, node } => {
                ObjectPath::from_string_unchecked(format!("{ACCESSIBLE_PATH_PREFIX}{adapter}/{}", node.0)).into()
            }
        }
    }
}

/// D-Bus `(so)` object reference used across AT-SPI2 replies, signals, and cache items.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, OwnedValue, Type, Value)]
pub(crate) struct ObjectAddress {
    pub(crate) bus_name: String,
    pub(crate) path: OwnedObjectPath,
}

impl ObjectAddress {
    pub(crate) fn new(bus_name: &UniqueName<'_>, path: OwnedObjectPath) -> Self {
        Self { bus_name: bus_name.to_string(), path }
    }

    pub(crate) fn null() -> Self {
        Self {
            bus_name: String::new(),
            path: ObjectPath::from_static_str_unchecked(NULL_PATH).into(),
        }
    }
}

impl Default for ObjectAddress {
    fn default() -> Self { Self::null() }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, OwnedValue, Type, Value)]
pub(crate) struct AtspiRect {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) width: i32,
    pub(crate) height: i32,
}

impl AtspiRect {
    pub(crate) const INVALID: Self = Self { x: -1, y: -1, width: -1, height: -1 };
}

impl From<Rect> for AtspiRect {
    fn from(v: Rect) -> Self {
        Self { x: v.x0 as i32, y: v.y0 as i32, width: v.width() as i32, height: v.height() as i32 }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
pub(crate) struct AtspiAction {
    pub(crate) localized_name: String,
    pub(crate) description: String,
    pub(crate) key_binding: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
pub(crate) struct DocumentTextSelection {
    pub(crate) start_obj: ObjectAddress,
    pub(crate) start_idx: i32,
    pub(crate) end_obj: ObjectAddress,
    pub(crate) end_idx: i32,
    pub(crate) start_is_active: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[repr(u32)]
pub(crate) enum CoordType { Screen = 0, Window = 1, Parent = 2 }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[repr(u32)]
pub(crate) enum Granularity { Char = 0, Word = 1, Sentence = 2, Line = 3, Paragraph = 4 }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[repr(u32)]
pub(crate) enum ScrollType { TopLeft = 0, BottomRight = 1, TopEdge = 2, BottomEdge = 3, LeftEdge = 4, RightEdge = 5, Anywhere = 6 }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum Layer { Widget = 3, Window = 7 }

impl Serialize for Layer {
    fn serialize<S: Serializer>(&self, s: S) -> core::result::Result<S::Ok, S::Error> { (*self as u32).serialize(s) }
}
impl Type for Layer { const SIGNATURE: &'static Signature = <u32 as Type>::SIGNATURE; }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(i32)]
pub(crate) enum Politeness { #[default] None = 0, Polite = 1, Assertive = 2 }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub(crate) enum RelationType { ControllerFor = 3 }

impl Serialize for RelationType {
    fn serialize<S: Serializer>(&self, s: S) -> core::result::Result<S::Ok, S::Error> { (*self as u32).serialize(s) }
}
impl Type for RelationType { const SIGNATURE: &'static Signature = <u32 as Type>::SIGNATURE; }

/// AT-SPI2 role discriminants matching `AtspiRole` in `at-spi2-core`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub(crate) enum AtspiRole {
    Alert = 2, Canvas = 6, CheckBox = 7, CheckMenuItem = 8, ColumnHeader = 10, ComboBox = 11,
    DateEditor = 12, Dialog = 16, Frame = 23, Image = 27, InternalFrame = 28, Label = 29,
    List = 31, ListItem = 32, Menu = 33, MenuBar = 34, MenuItem = 35, PageTab = 37,
    PageTabList = 38, Panel = 39, PasswordText = 40, ProgressBar = 42, Button = 43,
    RadioButton = 44, RadioMenuItem = 45, RowHeader = 47, ScrollBar = 48, ScrollPane = 49,
    Separator = 50, Slider = 51, SpinButton = 52, StatusBar = 54, Table = 55, TableCell = 56,
    Terminal = 60, ToggleButton = 62, ToolBar = 63, ToolTip = 64, Tree = 65, TreeTable = 66,
    Unknown = 67, Window = 69, Extended = 70, Header = 71, Footer = 72, Paragraph = 73,
    Application = 75, Embedded = 78, Entry = 79, Caption = 81, DocumentFrame = 82, Heading = 83,
    Section = 85, RedundantObject = 86, Form = 87, Link = 88, TableRow = 90, TreeItem = 91,
    DocumentWeb = 95, Comment = 97, ListBox = 98, Notification = 101, LevelBar = 103,
    TitleBar = 104, BlockQuote = 105, Audio = 106, Video = 107, Article = 109, Landmark = 110,
    Log = 111, Marquee = 112, Math = 113, Timer = 115, Static = 116, DescriptionList = 121,
    DescriptionTerm = 122, DescriptionValue = 123, Footnote = 124, ContentDeletion = 125,
    ContentInsertion = 126,
}

impl Serialize for AtspiRole {
    fn serialize<S: Serializer>(&self, s: S) -> core::result::Result<S::Ok, S::Error> { (*self as u32).serialize(s) }
}
impl Type for AtspiRole { const SIGNATURE: &'static Signature = <u32 as Type>::SIGNATURE; }

/// AT-SPI2 state bit indices matching `AtspiStateType` in `at-spi2-core`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub(crate) enum State {
    Active = 1, Busy = 3, Checked = 4, Defunct = 6, Editable = 7, Enabled = 8, Focusable = 11,
    Focused = 12, Horizontal = 14, Modal = 16, MultiLine = 17, Multiselectable = 18, Pressed = 20,
    Selectable = 22, Selected = 23, Sensitive = 24, Showing = 25, SingleLine = 26, Vertical = 29,
    Visible = 30, Indeterminate = 32, Required = 33, SelectableText = 38, Checkable = 41,
    ReadOnly = 43,
}

impl State {
    const ALL: [Self; 25] = [
        Self::Active, Self::Busy, Self::Checked, Self::Defunct, Self::Editable, Self::Enabled,
        Self::Focusable, Self::Focused, Self::Horizontal, Self::Modal, Self::MultiLine,
        Self::Multiselectable, Self::Pressed, Self::Selectable, Self::Selected, Self::Sensitive,
        Self::Showing, Self::SingleLine, Self::Vertical, Self::Visible, Self::Indeterminate,
        Self::Required, Self::SelectableText, Self::Checkable, Self::ReadOnly,
    ];

    #[inline] pub(crate) const fn bit(self) -> u64 { 1u64 << (self as u8) }

    pub(crate) const fn to_static_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Busy => "busy",
            Self::Checked => "checked",
            Self::Defunct => "defunct",
            Self::Editable => "editable",
            Self::Enabled => "enabled",
            Self::Focusable => "focusable",
            Self::Focused => "focused",
            Self::Horizontal => "horizontal",
            Self::Modal => "modal",
            Self::MultiLine => "multi-line",
            Self::Multiselectable => "multiselectable",
            Self::Pressed => "pressed",
            Self::Selectable => "selectable",
            Self::Selected => "selected",
            Self::Sensitive => "sensitive",
            Self::Showing => "showing",
            Self::SingleLine => "single-line",
            Self::Vertical => "vertical",
            Self::Visible => "visible",
            Self::Indeterminate => "indeterminate",
            Self::Required => "required",
            Self::SelectableText => "selectable-text",
            Self::Checkable => "checkable",
            Self::ReadOnly => "read-only",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct StateSet(u64);

impl StateSet {
    #[inline] pub(crate) const fn empty() -> Self { Self(0) }
    #[inline] pub(crate) const fn from_state(state: State) -> Self { Self(state.bit()) }
    #[inline] pub(crate) fn insert(&mut self, state: State) { self.0 |= state.bit(); }
    #[inline] pub(crate) const fn contains(self, state: State) -> bool { (self.0 & state.bit()) != 0 }

    pub(crate) fn iter(self) -> impl Iterator<Item = State> {
        let bits = self.0;
        State::ALL.into_iter().filter(move |s| (bits & s.bit()) != 0)
    }
}

impl From<State> for StateSet { fn from(v: State) -> Self { Self::from_state(v) } }
impl BitOr for StateSet { type Output = Self; fn bitor(self, rhs: Self) -> Self { Self(self.0 | rhs.0) } }
impl BitXor for StateSet { type Output = Self; fn bitxor(self, rhs: Self) -> Self { Self(self.0 ^ rhs.0) } }

impl Serialize for StateSet {
    fn serialize<S: Serializer>(&self, serializer: S) -> core::result::Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(2))?;
        seq.serialize_element(&(self.0 as u32))?;
        seq.serialize_element(&((self.0 >> 32) as u32))?;
        seq.end()
    }
}
impl Type for StateSet { const SIGNATURE: &'static Signature = <Vec<u32> as Type>::SIGNATURE; }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub(crate) enum Interface {
    Accessible = 1 << 0, Action = 1 << 1, Application = 1 << 2, Component = 1 << 3,
    Document = 1 << 4, EditableText = 1 << 5, Hyperlink = 1 << 6, Image = 1 << 7,
    Selection = 1 << 8, TableCell = 1 << 9, Text = 1 << 10, Value = 1 << 11,
}

impl Interface {
    const ALL: [Self; 12] = [
        Self::Accessible, Self::Action, Self::Application, Self::Component, Self::Document,
        Self::EditableText, Self::Hyperlink, Self::Image, Self::Selection, Self::TableCell,
        Self::Text, Self::Value,
    ];

    pub(crate) const fn as_dbus_name(self) -> &'static str {
        match self {
            Self::Accessible => "org.a11y.atspi.Accessible",
            Self::Action => "org.a11y.atspi.Action",
            Self::Application => "org.a11y.atspi.Application",
            Self::Component => "org.a11y.atspi.Component",
            Self::Document => "org.a11y.atspi.Document",
            Self::EditableText => "org.a11y.atspi.EditableText",
            Self::Hyperlink => "org.a11y.atspi.Hyperlink",
            Self::Image => "org.a11y.atspi.Image",
            Self::Selection => "org.a11y.atspi.Selection",
            Self::TableCell => "org.a11y.atspi.TableCell",
            Self::Text => "org.a11y.atspi.Text",
            Self::Value => "org.a11y.atspi.Value",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct InterfaceSet(u32);

impl InterfaceSet {
    #[inline] pub(crate) const fn new(interface: Interface) -> Self { Self(interface as u32) }
    #[inline] pub(crate) fn insert(&mut self, interface: Interface) { self.0 |= interface as u32; }
    #[inline] pub(crate) const fn contains(self, interface: Interface) -> bool { (self.0 & (interface as u32)) != 0 }
    #[inline] pub(crate) const fn is_empty(self) -> bool { self.0 == 0 }
}

impl BitAnd for InterfaceSet { type Output = Self; fn bitand(self, rhs: Self) -> Self { Self(self.0 & rhs.0) } }
impl BitOr for InterfaceSet { type Output = Self; fn bitor(self, rhs: Self) -> Self { Self(self.0 | rhs.0) } }
impl BitXor for InterfaceSet { type Output = Self; fn bitxor(self, rhs: Self) -> Self { Self(self.0 ^ rhs.0) } }

impl Serialize for InterfaceSet {
    fn serialize<S: Serializer>(&self, serializer: S) -> core::result::Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.0.count_ones() as usize))?;
        for iface in Interface::ALL {
            if self.contains(iface) {
                seq.serialize_element(iface.as_dbus_name())?;
            }
        }
        seq.end()
    }
}
impl Type for InterfaceSet { const SIGNATURE: &'static Signature = <Vec<String> as Type>::SIGNATURE; }

/// D-Bus `((so)(so)(so)iiassusau)` item for `org.a11y.atspi.Cache`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Type)]
pub(crate) struct CacheItem {
    pub(crate) object: ObjectAddress,
    pub(crate) app: ObjectAddress,
    pub(crate) parent: ObjectAddress,
    pub(crate) index: i32,
    pub(crate) children: i32,
    pub(crate) ifaces: InterfaceSet,
    pub(crate) short_name: String,
    pub(crate) role: AtspiRole,
    pub(crate) name: String,
    pub(crate) states: StateSet,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Type)]
#[zvariant(signature = "a{sv}")]
pub(crate) struct EmptyProperties;

impl Serialize for EmptyProperties {
    fn serialize<S: Serializer>(&self, s: S) -> core::result::Result<S::Ok, S::Error> {
        s.serialize_map(Some(0))?.end()
    }
}

/// D-Bus `(siiva{sv})` AT-SPI2 event signal body.
#[derive(Debug, Serialize, Type)]
pub(crate) struct EventBody<'a> {
    pub(crate) kind: &'a str,
    pub(crate) detail1: i32,
    pub(crate) detail2: i32,
    pub(crate) any_data: Value<'a>,
    pub(crate) properties: EmptyProperties,
}

impl Default for EventBody<'_> {
    fn default() -> Self {
        Self { kind: "", detail1: 0, detail2: 0, any_data: Value::new(0u32), properties: EmptyProperties }
    }
}

pub(crate) struct CacheNode {
    pub(crate) adapter_id: usize,
    pub(crate) id: NodeId,
    pub(crate) parent: NodeIdOrRoot,
    pub(crate) index_in_parent: i32,
    pub(crate) child_count: i32,
    pub(crate) interfaces: InterfaceSet,
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) role: AtspiRole,
    pub(crate) states: StateSet,
}

#[derive(Debug)]
pub(crate) enum Event {
    Object { target: NodeIdOrRoot, event: ObjectEvent },
    Window { target: NodeId, name: String, event: WindowEvent },
    Document { target: NodeId, event: DocumentEvent },
    Cache(CacheEvent),
}

#[derive(Debug)]
pub(crate) enum CacheEvent { Added(NodeId), Removed(NodeId) }

#[derive(Debug)]
pub(crate) enum Property {
    Name(String),
    Description(String),
    Parent(NodeIdOrRoot),
    Role(AtspiRole),
    Value(f64),
}

#[derive(Debug)]
pub(crate) enum ObjectEvent {
    ActiveDescendantChanged(NodeId),
    Announcement(String, Politeness),
    BoundsChanged(AtspiRect),
    CaretMoved(i32),
    ChildAdded(usize, NodeId),
    ChildRemoved(NodeId),
    PropertyChanged(Property),
    SelectionChanged,
    StateChanged(State, bool),
    TextInserted { start_index: i32, length: i32, content: String },
    TextRemoved { start_index: i32, length: i32, content: String },
    TextSelectionChanged,
}

#[derive(Debug)]
pub(crate) enum WindowEvent { Activated, Deactivated }

#[derive(Debug)]
pub(crate) enum DocumentEvent { LoadComplete }

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct WindowBounds {
    pub(crate) inner: Rect,
}

impl WindowBounds {
    pub(crate) fn new(_outer: Rect, inner: Rect) -> Self { Self { inner } }

    pub(crate) fn accesskit_point_to_atspi_point(
        &self,
        point: Point,
        parent: Option<NodeRef<'_>>,
        coord_type: CoordType,
    ) -> Point {
        let origin = self.origin(parent, coord_type);
        Point::new(origin.x + point.x, origin.y + point.y)
    }

    pub(crate) fn atspi_point_to_accesskit_point(
        &self,
        point: Point,
        parent: Option<NodeRef<'_>>,
        coord_type: CoordType,
    ) -> Point {
        let origin = self.origin(parent, coord_type);
        Point::new(point.x - origin.x, point.y - origin.y)
    }

    fn origin(&self, parent: Option<NodeRef<'_>>, coord_type: CoordType) -> Point {
        match coord_type {
            CoordType::Screen => self.inner.origin(),
            CoordType::Window => Point::ZERO,
            CoordType::Parent => match parent {
                Some(parent) => {
                    let o = parent.bounding_box().unwrap_or_default().origin();
                    Point::new(-o.x, -o.y)
                }
                None => self.inner.origin(),
            },
        }
    }
}

pub(crate) fn atspi_scroll_type_to_scroll_hint(scroll_type: ScrollType) -> Option<ScrollHint> {
    match scroll_type {
        ScrollType::TopLeft => Some(ScrollHint::TopLeft),
        ScrollType::BottomRight => Some(ScrollHint::BottomRight),
        ScrollType::TopEdge => Some(ScrollHint::TopEdge),
        ScrollType::BottomEdge => Some(ScrollHint::BottomEdge),
        ScrollType::LeftEdge => Some(ScrollHint::LeftEdge),
        ScrollType::RightEdge => Some(ScrollHint::RightEdge),
        ScrollType::Anywhere => None,
    }
}