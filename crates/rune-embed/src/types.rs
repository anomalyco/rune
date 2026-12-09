//! Protocol data types for retained embedded Rune trees, incremental patches, events, host
//! commands, bounding limits, and structured errors.

use std::fmt;

use rune::{Align, Color, Cursor, InputMode};

use crate::props::{NodeProps, PropsPatch};

/// Caller-assigned stable identifier for a node in an embedded [`crate::TreeStore`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "json", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "json", serde(transparent))]
pub struct NodeId(pub u32);

impl NodeId {
    /// Returns the unique internal Rune [`rune::El::key`] string for this node (`"embed:<id>"`).
    ///
    /// Every node receives a collision-free key derived solely from its numeric ID so focus,
    /// scroll, and layout queries stay unambiguous even when two nodes share a caller-facing
    /// [`TreeSpec::key`] string.
    #[inline]
    pub fn element_key(self) -> String {
        format!("embed:{}", self.0)
    }

    /// Returns the unique memo cache key string for this node (`"embed:m:<id>"`).
    #[inline]
    pub(crate) fn memo_key(self) -> String {
        format!("embed:m:{}", self.0)
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Element primitive kind for an embedded node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "json", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "json", serde(rename_all = "snake_case"))]
pub enum NodeKind {
    /// Generic box container (`rune::el()`).
    Box,
    /// Horizontal flex container (`rune::row()`).
    Row,
    /// Vertical flex container (`rune::col()`).
    Col,
    /// Flexible empty spacer leaf (`rune::spacer()`).
    Spacer,
    /// Styled text leaf (`rune::text(...)`).
    Text,
    /// Controlled single- or multi-line text input leaf (`rune::text_input(...)`).
    TextInput,
}

impl NodeKind {
    /// Whether this node kind accepts child elements.
    #[inline]
    pub const fn is_container(self) -> bool {
        matches!(self, Self::Box | Self::Row | Self::Col)
    }
}

/// Colour specification accepted by embedded node properties.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "json", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "json", serde(untagged))]
pub enum ColorSpec {
    /// Hex sRGB string: `"#rgb"`, `"#rrggbb"`, or `"#rrggbbaa"`.
    Hex(String),
    /// Straight-alpha sRGB channels `[r, g, b, a]` in `0.0..=1.0`.
    Srgba([f32; 4]),
}

impl ColorSpec {
    /// Validates and converts this specification into a linear sRGB [`Color`].
    pub fn to_color(&self) -> Result<Color, PatchError> {
        match self {
            Self::Hex(s) => rune::color::hex(s).ok_or_else(|| PatchError::InvalidColor(s.clone())),
            Self::Srgba([r, g, b, a]) => {
                if !r.is_finite() || !g.is_finite() || !b.is_finite() || !a.is_finite() {
                    return Err(PatchError::InvalidColor(format!(
                        "non-finite srgba [{r}, {g}, {b}, {a}]"
                    )));
                }
                Ok(Color {
                    r: rune::color::srgb_decode(r.clamp(0.0, 1.0)),
                    g: rune::color::srgb_decode(g.clamp(0.0, 1.0)),
                    b: rune::color::srgb_decode(b.clamp(0.0, 1.0)),
                    a: a.clamp(0.0, 1.0),
                })
            }
        }
    }
}

/// Cross-axis flex alignment (`align-items`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "json", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "json", serde(rename_all = "snake_case"))]
pub enum ItemsAlign {
    Start,
    Center,
    End,
    Stretch,
    Baseline,
}

/// Main-axis flex distribution (`justify-content`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "json", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "json", serde(rename_all = "snake_case"))]
pub enum Justify {
    Start,
    Center,
    End,
    Between,
    Around,
    Evenly,
}

/// Horizontal text alignment within a text or input box.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "json", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "json", serde(rename_all = "snake_case"))]
pub enum TextAlign {
    Start,
    Center,
    End,
}

impl TextAlign {
    #[inline]
    pub(crate) const fn to_rune(self) -> Align {
        match self {
            Self::Start => Align::Start,
            Self::Center => Align::Center,
            Self::End => Align::End,
        }
    }
}

/// Child clipping mode for containers.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "json", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "json", serde(tag = "mode", rename_all = "snake_case"))]
pub enum ClipMode {
    /// Rounded-rectangle clip with the given corner radius in points.
    Rounded { radius: f32 },
    /// Soft feathered clip on all four edges with fade width in points (`0.0` for crisp box clip).
    Soft { fade: f32 },
    /// Clip strictly horizontally, inheriting vertical bounds from ancestors.
    X,
    /// Clip strictly vertically, inheriting horizontal bounds from ancestors.
    Y,
}

/// Scroll viewport mode for containers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "json", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "json", serde(rename_all = "snake_case"))]
pub enum ScrollMode {
    Vertical,
    VerticalStickBottom,
    Horizontal,
    Both,
}

/// Pointer cursor shape for hit elements.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "json", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "json", serde(rename_all = "snake_case"))]
pub enum CursorKind {
    Default,
    Pointer,
    Text,
    Grab,
    Grabbing,
    NotAllowed,
    Move,
    AllScroll,
    ResizeColumn,
    ResizeRow,
    ResizeEw,
    ResizeNs,
}

impl CursorKind {
    #[inline]
    pub(crate) const fn to_rune(self) -> Cursor {
        match self {
            Self::Default => Cursor::Default,
            Self::Pointer => Cursor::Pointer,
            Self::Text => Cursor::Text,
            Self::Grab => Cursor::Grab,
            Self::Grabbing => Cursor::Grabbing,
            Self::NotAllowed => Cursor::NotAllowed,
            Self::Move => Cursor::Move,
            Self::AllScroll => Cursor::AllScroll,
            Self::ResizeColumn => Cursor::ResizeColumn,
            Self::ResizeRow => Cursor::ResizeRow,
            Self::ResizeEw => Cursor::ResizeEw,
            Self::ResizeNs => Cursor::ResizeNs,
        }
    }
}

/// Virtual keyboard / HTML `inputmode` hint for [`NodeKind::TextInput`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "json", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "json", serde(rename_all = "snake_case"))]
pub enum InputModeKind {
    Text,
    Email,
    Url,
    Search,
    Numeric,
    Decimal,
    Tel,
    None,
}

impl InputModeKind {
    #[inline]
    pub(crate) const fn to_rune(self) -> InputMode {
        match self {
            Self::Text => InputMode::Text,
            Self::Email => InputMode::Email,
            Self::Url => InputMode::Url,
            Self::Search => InputMode::Search,
            Self::Numeric => InputMode::Numeric,
            Self::Decimal => InputMode::Decimal,
            Self::Tel => InputMode::Tel,
            Self::None => InputMode::None,
        }
    }
}

/// Curated ARIA / Rune accessibility roles mapped directly to static `&'static str` names so
/// external strings are never leaked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "json", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "json", serde(rename_all = "snake_case"))]
pub enum RoleKind {
    Group,
    Button,
    Text,
    Heading,
    Link,
    Textbox,
    Searchbox,
    Checkbox,
    Switch,
    Radio,
    List,
    ListItem,
    Listbox,
    Option,
    Tab,
    TabList,
    TabPanel,
    Dialog,
    Region,
    Main,
    Navigation,
    Toolbar,
    Status,
    Alert,
    Separator,
    None,
}

impl RoleKind {
    #[inline]
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Group => "group",
            Self::Button => "button",
            Self::Text => "text",
            Self::Heading => "heading",
            Self::Link => "link",
            Self::Textbox => "textbox",
            Self::Searchbox => "searchbox",
            Self::Checkbox => "checkbox",
            Self::Switch => "switch",
            Self::Radio => "radio",
            Self::List => "list",
            Self::ListItem => "listitem",
            Self::Listbox => "listbox",
            Self::Option => "option",
            Self::Tab => "tab",
            Self::TabList => "tablist",
            Self::TabPanel => "tabpanel",
            Self::Dialog => "dialog",
            Self::Region => "region",
            Self::Main => "main",
            Self::Navigation => "navigation",
            Self::Toolbar => "toolbar",
            Self::Status => "status",
            Self::Alert => "alert",
            Self::Separator => "separator",
            Self::None => "none",
        }
    }
}

/// Recursive full-tree snapshot used for initial mounts or full-tree replacement.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "json", derive(serde::Serialize, serde::Deserialize))]
pub struct TreeSpec {
    pub id: NodeId,
    pub kind: NodeKind,
    #[cfg_attr(
        feature = "json",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub key: Option<String>,
    #[cfg_attr(feature = "json", serde(default))]
    pub props: NodeProps,
    #[cfg_attr(
        feature = "json",
        serde(default, skip_serializing_if = "Vec::is_empty")
    )]
    pub children: Vec<TreeSpec>,
}

impl TreeSpec {
    /// Creates a node snapshot with default properties and no children.
    pub fn new(id: NodeId, kind: NodeKind) -> Self {
        Self {
            id,
            kind,
            key: None,
            props: NodeProps::default(),
            children: Vec::new(),
        }
    }

    /// Sets the caller-facing stable key reported back in [`EmbedEvent`]s.
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }

    /// Replaces this node's property set.
    pub fn props(mut self, props: NodeProps) -> Self {
        self.props = props;
        self
    }

    /// Appends one child snapshot.
    pub fn child(mut self, child: TreeSpec) -> Self {
        self.children.push(child);
        self
    }

    /// Appends multiple child snapshots.
    pub fn children(mut self, children: impl IntoIterator<Item = TreeSpec>) -> Self {
        self.children.extend(children);
        self
    }
}

/// Ordered batch of incremental [`TreeOp`] mutations.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(feature = "json", derive(serde::Serialize, serde::Deserialize))]
pub struct Patch {
    pub ops: Vec<TreeOp>,
}

impl Patch {
    /// Creates an empty patch.
    pub fn new() -> Self {
        Self { ops: Vec::new() }
    }

    /// Appends an operation and returns `self` for chaining.
    pub fn push(mut self, op: TreeOp) -> Self {
        self.ops.push(op);
        self
    }

    /// Returns `true` when this patch contains no operations.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }
}

/// Single flat-ID incremental mutation against a [`crate::TreeStore`].
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "json", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "json", serde(tag = "op", rename_all = "snake_case"))]
pub enum TreeOp {
    /// Removes all nodes and controlled inputs and resets the root to `None`.
    Clear,
    /// Sets or clears the root node ID.
    SetRoot { id: Option<NodeId> },
    /// Creates a new detached node with the given ID, kind, optional caller key, and properties.
    Create {
        id: NodeId,
        kind: NodeKind,
        #[cfg_attr(
            feature = "json",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        key: Option<String>,
        #[cfg_attr(feature = "json", serde(default))]
        props: NodeProps,
    },
    /// Updates the caller-facing key reported in [`EmbedEvent`]s for `id`.
    SetKey { id: NodeId, key: Option<String> },
    /// Replaces all properties on `id`.
    SetProps { id: NodeId, props: NodeProps },
    /// Applies a partial [`PropsPatch`] to `id`.
    PatchProps { id: NodeId, patch: PropsPatch },
    /// Fast-path content update for a [`NodeKind::Text`] node.
    SetText { id: NodeId, text: String },
    /// Fast-path controlled value sync for a [`NodeKind::TextInput`] node.
    ///
    /// When `ack_seq` is `Some(s)` and `s < current_seq`, the update is treated as a stale echo
    /// from before newer user typing and ignored without touching the caret or undo history.
    SetValue {
        id: NodeId,
        value: String,
        #[cfg_attr(
            feature = "json",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        ack_seq: Option<u64>,
        #[cfg_attr(
            feature = "json",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        selection: Option<[usize; 2]>,
    },
    /// Replaces `parent`'s ordered child list (rejects duplicates and cycles).
    SetChildren {
        parent: NodeId,
        children: Vec<NodeId>,
    },
    /// Inserts (or reparents/moves) `child` inside `parent` at `index` (append when `None`).
    InsertChild {
        parent: NodeId,
        child: NodeId,
        #[cfg_attr(
            feature = "json",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        index: Option<usize>,
    },
    /// Detaches `child` from `parent` while keeping `child` allocated for possible reuse.
    RemoveChild { parent: NodeId, child: NodeId },
    /// Reorders an existing `child` of `parent` to `index`.
    MoveChild {
        parent: NodeId,
        child: NodeId,
        index: usize,
    },
    /// Deletes `id`, detaching it from its parent and clearing root if needed.
    ///
    /// When `recursive` is `true`, deletes all descendant nodes as well; when `false`, leaves
    /// direct children detached in the store.
    Remove {
        id: NodeId,
        #[cfg_attr(feature = "json", serde(default))]
        recursive: bool,
    },
    /// Replaces the set of nodes observed for [`EmbedEvent::LayoutRect`] reports.
    WantRects { ids: Vec<NodeId> },
    /// Requests programmatic keyboard focus on `id` (`ring` controls focus-ring visibility).
    Focus {
        id: NodeId,
        #[cfg_attr(feature = "json", serde(default))]
        ring: bool,
    },
    /// Clears keyboard focus.
    Blur,
    /// Scrolls container `id` to `(x, y)` in logical points.
    ScrollTo {
        id: NodeId,
        x: f32,
        y: f32,
        #[cfg_attr(feature = "json", serde(default))]
        instant: bool,
    },
    /// Scrolls enclosing scroll viewports to reveal `id`.
    ScrollIntoView { id: NodeId },
}

/// Event emitted from Rune back to the driving external runtime.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "json", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "json", serde(tag = "type", rename_all = "snake_case"))]
pub enum EmbedEvent {
    Press {
        id: NodeId,
        #[cfg_attr(
            feature = "json",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        key: Option<String>,
    },
    DoublePress {
        id: NodeId,
        #[cfg_attr(
            feature = "json",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        key: Option<String>,
    },
    Input {
        id: NodeId,
        #[cfg_attr(
            feature = "json",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        key: Option<String>,
        value: String,
        seq: u64,
        anchor: usize,
        focus: usize,
    },
    Submit {
        id: NodeId,
        #[cfg_attr(
            feature = "json",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        key: Option<String>,
        value: String,
        seq: u64,
    },
    Focus {
        id: NodeId,
        #[cfg_attr(
            feature = "json",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        key: Option<String>,
        focused: bool,
    },
    Hover {
        id: NodeId,
        #[cfg_attr(
            feature = "json",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        key: Option<String>,
        hovered: bool,
    },
    LayoutRect {
        id: NodeId,
        #[cfg_attr(
            feature = "json",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        key: Option<String>,
        rect: [f32; 4],
        scale: f32,
    },
    /// Reports an asynchronously applied patch or tree-replacement error.
    Error { message: String },
    /// Emitted once when the handle is unmounted or its host window quits.
    Unmounted,
}

/// Canonical wire command envelope shared by `wasm-bindgen` and desktop stdio/IPC hosts.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "json", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "json", serde(tag = "cmd", rename_all = "snake_case"))]
pub enum HostCommand {
    ReplaceTree {
        tree: TreeSpec,
    },
    Patch {
        ops: Vec<TreeOp>,
    },
    WantRects {
        ids: Vec<NodeId>,
    },
    Focus {
        id: NodeId,
        #[cfg_attr(feature = "json", serde(default))]
        ring: bool,
    },
    Blur,
    ScrollTo {
        id: NodeId,
        x: f32,
        y: f32,
        #[cfg_attr(feature = "json", serde(default))]
        instant: bool,
    },
    ScrollIntoView {
        id: NodeId,
    },
    Unmount,
}

/// Resource ceilings enforced by [`crate::TreeStore`] and the event queue to bound memory and
/// recursion depth against malformed or hostile external inputs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Maximum live nodes in the store (default: `100_000`).
    pub max_nodes: usize,
    /// Maximum parent-to-leaf nesting depth (default: `128`).
    pub max_depth: usize,
    /// Maximum operations accepted in a single patch batch (default: `100_000`).
    pub max_ops_per_patch: usize,
    /// Maximum direct children on one container node (default: `100_000`).
    pub max_children_per_node: usize,
    /// Maximum buffered events when no `on_event` callback is installed (default: `16_384`).
    pub max_events_queued: usize,
    /// Maximum byte length of any single string property or key (default: `4 MiB`).
    pub max_string_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_nodes: 100_000,
            max_depth: 128,
            max_ops_per_patch: 100_000,
            max_children_per_node: 100_000,
            max_events_queued: 16_384,
            max_string_bytes: 4 * 1024 * 1024,
        }
    }
}

/// Errors returned when validating or applying a [`TreeSpec`], [`Patch`], or JSON wire command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PatchError {
    DuplicateNode(NodeId),
    UnknownNode(NodeId),
    NotAContainer(NodeId),
    NotText(NodeId),
    NotTextInput(NodeId),
    CycleDetected {
        parent: NodeId,
        child: NodeId,
    },
    DuplicateChild {
        parent: NodeId,
        child: NodeId,
    },
    ChildNotFound {
        parent: NodeId,
        child: NodeId,
    },
    IndexOutOfBounds {
        parent: NodeId,
        index: usize,
        len: usize,
    },
    LimitExceeded {
        what: &'static str,
        limit: usize,
    },
    InvalidColor(String),
    InvalidJson(String),
    AtOp {
        index: usize,
        source: Box<PatchError>,
    },
}

impl fmt::Display for PatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateNode(id) => write!(f, "duplicate node id {id}"),
            Self::UnknownNode(id) => write!(f, "unknown node id {id}"),
            Self::NotAContainer(id) => write!(f, "node {id} is not a container"),
            Self::NotText(id) => write!(f, "node {id} is not a text node"),
            Self::NotTextInput(id) => write!(f, "node {id} is not a text_input node"),
            Self::CycleDetected { parent, child } => {
                write!(
                    f,
                    "attaching child {child} to parent {parent} would create a cycle"
                )
            }
            Self::DuplicateChild { parent, child } => {
                write!(f, "duplicate child {child} in parent {parent}")
            }
            Self::ChildNotFound { parent, child } => {
                write!(f, "child {child} is not a direct child of parent {parent}")
            }
            Self::IndexOutOfBounds { parent, index, len } => {
                write!(
                    f,
                    "index {index} out of bounds for parent {parent} with {len} children"
                )
            }
            Self::LimitExceeded { what, limit } => {
                write!(f, "{what} exceeds configured limit ({limit})")
            }
            Self::InvalidColor(raw) => write!(f, "invalid colour specification: {raw}"),
            Self::InvalidJson(msg) => write!(f, "invalid JSON payload: {msg}"),
            Self::AtOp { index, source } => write!(f, "patch op {index}: {source}"),
        }
    }
}

impl std::error::Error for PatchError {}
