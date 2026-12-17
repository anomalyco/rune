//! Public types for the embedding-host virtual-list text selection bridge (`#4291`).

use crate::Direction;
use crate::runtime::selectable::VirtualDocumentEndpoint;

/// Visual-line / bidi affinity of a selection endpoint at a soft-wrap or bidi boundary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum VirtualSelectionAffinity {
    /// Attached to the character following the byte offset (start of the next wrapped line).
    #[default]
    Downstream,
    /// Attached to the character preceding the byte offset (end of the previous wrapped line).
    Upstream,
}

impl VirtualSelectionAffinity {
    #[inline]
    #[doc(hidden)] pub fn to_affinity(self) -> crate::text::Affinity {
        match self {
            Self::Downstream => crate::text::Affinity::Downstream,
            Self::Upstream => crate::text::Affinity::Upstream,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn from_affinity(aff: crate::text::Affinity) -> Self {
        match aff {
            crate::text::Affinity::Downstream => Self::Downstream,
            crate::text::Affinity::Upstream => Self::Upstream,
        }
    }
}

/// Element-addressed endpoint inside a virtualized list (`El::virtual_rows` or `El::virtualize`):
/// `(list_path, row_key, child_path, byte_offset)`.
///
/// Use `child_path: ""` when the row root itself is the selectable text element. Offsets are in
/// UTF-8 bytes of that text element's content and are clamped to a valid UTF-8 character boundary
/// when a mounted row resolves or when a row is copied.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct VirtualSelectionEndpoint {
    list_path: Box<str>,
    row_key: Box<str>,
    child_path: Box<str>,
    byte_offset: usize,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<VirtualSelectionEndpoint>() <= 56);

impl VirtualSelectionEndpoint {
    /// Constructs an element-addressed endpoint for a virtualized list.
    pub fn new(
        list_path: impl Into<String>,
        row_key: impl Into<String>,
        child_path: impl Into<String>,
        byte_offset: usize,
    ) -> Self {
        Self {
            list_path: list_path.into().into_boxed_str(),
            row_key: row_key.into().into_boxed_str(),
            child_path: child_path.into().into_boxed_str(),
            byte_offset,
        }
    }

    /// Builds a [`VirtualSelectionEndpoint`] from a [`VirtualDocumentEndpoint`] and its full
    /// virtual-list tree path.
    pub fn from_document_endpoint(
        list_path: impl Into<String>,
        endpoint: &VirtualDocumentEndpoint,
    ) -> Self {
        Self {
            list_path: list_path.into().into_boxed_str(),
            row_key: endpoint.row_key().into(),
            child_path: endpoint.child_path().into(),
            byte_offset: endpoint.byte_offset(),
        }
    }

    /// Canonical tree path of the virtual list container (e.g. `#0/scroll/transcript`).
    #[inline]
    pub fn list_path(&self) -> &str {
        &self.list_path
    }

    /// Stable key of the virtual row containing this endpoint.
    #[inline]
    pub fn row_key(&self) -> &str {
        &self.row_key
    }

    /// Selectable text element path relative to its row root, or `""` for a single-text row root.
    #[inline]
    pub fn child_path(&self) -> &str {
        &self.child_path
    }

    /// UTF-8 byte offset within the target selectable text element.
    #[inline]
    pub fn byte_offset(&self) -> usize {
        self.byte_offset
    }

    /// Returns a copy of this endpoint with `byte_offset` replaced.
    #[inline]
    pub fn with_byte_offset(mut self, byte_offset: usize) -> Self {
        self.byte_offset = byte_offset;
        self
    }

    /// Converts this endpoint into a [`VirtualDocumentEndpoint`] with `row_index`.
    pub fn to_document_endpoint(&self, row_index: usize) -> VirtualDocumentEndpoint {
        VirtualDocumentEndpoint::new(
            row_index,
            self.row_key.as_ref(),
            self.child_path.as_ref(),
            self.byte_offset,
        )
    }

    /// Full node path of the addressed selectable text element in the runtime tree.
    #[doc(hidden)] pub fn full_path(&self) -> String {
        let row = crate::runtime::element_path::node_path(&self.list_path, Some(&self.row_key), 0);
        if self.child_path.is_empty() {
            row
        } else {
            format!("{row}/{}", self.child_path)
        }
    }

    /// Converts to an internal `VirtualEnd` stamped with `row_index`.
    #[doc(hidden)] pub fn to_virtual_end(&self, row_index: usize) -> VirtualEnd {
        VirtualEnd {
            list_path: self.list_path.as_ref().to_owned(),
            row_key: self.row_key.as_ref().to_owned(),
            row_index,
            rel_path: self.child_path.as_ref().to_owned(),
            offset: self.byte_offset,
        }
    }

    /// Builds a [`VirtualSelectionEndpoint`] from an internal `VirtualEnd` and byte offset.
    #[doc(hidden)] pub fn from_virtual_end(
        end: &VirtualEnd,
        byte_offset: usize,
    ) -> Self {
        Self {
            list_path: end.list_path.as_str().into(),
            row_key: end.row_key.as_str().into(),
            child_path: end.rel_path.as_str().into(),
            byte_offset,
        }
    }

    /// `true` when `self` and `other` address the exact same `(list_path, row_key, child_path)`.
    #[inline]
    #[doc(hidden)] pub fn same_element(&self, other: &Self) -> bool {
        self.list_path == other.list_path
            && self.row_key == other.row_key
            && self.child_path == other.child_path
    }
}

/// Hit-test outcome from [`Runtime::virtual_selection_hit_test`](crate::Runtime::virtual_selection_hit_test).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct VirtualSelectionHit {
    /// Element-addressed endpoint under the hit point.
    pub endpoint: VirtualSelectionEndpoint,
    /// Visual-line / bidi affinity at the hit point.
    pub affinity: VirtualSelectionAffinity,
    /// Resolved writing direction (`Direction::Ltr` or `Direction::Rtl`) at the hit point.
    pub direction: Direction,
}

/// Outcome of querying geometry or ordering for endpoints in a virtualized list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VirtualSelectionQuery<T> {
    /// Resolved cleanly without building unmounted rows.
    Ready(T),
    /// The row key still exists in the virtual list, but its row is currently unmounted.
    Unmounted,
    /// The virtual list, selection group, row key, or mounted `child_path` is no longer present.
    Missing,
}

impl<T> VirtualSelectionQuery<T> {
    /// Extracts the inner value when [`Self::Ready`].
    #[inline]
    pub fn ready(self) -> Option<T> {
        match self {
            Self::Ready(v) => Some(v),
            Self::Unmounted | Self::Missing => None,
        }
    }

    /// `true` when [`Self::Unmounted`].
    #[inline]
    pub fn is_unmounted(&self) -> bool {
        matches!(self, Self::Unmounted)
    }

    /// `true` when [`Self::Missing`].
    #[inline]
    pub fn is_missing(&self) -> bool {
        matches!(self, Self::Missing)
    }
}

/// Mount status of one endpoint during a range geometry query.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VirtualEndpointState {
    /// The row is mounted and its addressed selectable text node is live.
    Mounted,
    /// The row key exists in the virtual list, but the row is currently unmounted.
    Unmounted,
    /// The virtual list, row key, or mounted `child_path` is missing.
    Missing,
}

/// Clipped caret and visual line geometry for a mounted virtual-list selection endpoint, in
/// window points (after zoom).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VirtualEndpointGeometry {
    /// Clipped caret rectangle `[x, y, w, h]` in window points (`[0.0; 4]` when `!visible`).
    pub caret_rect: [f32; 4],
    /// Clipped visual line rectangle `[x, y, w, h]` in window points (`[0.0; 4]` when `!visible`).
    pub line_rect: [f32; 4],
    /// `true` when the caret lies inside its ancestor clips and the window viewport.
    pub visible: bool,
    /// Resolved writing direction (`Direction::Ltr` or `Direction::Rtl`) at the endpoint.
    pub direction: Direction,
    /// Affinity used to compute the caret and line geometry.
    pub affinity: VirtualSelectionAffinity,
    /// Effective UTF-8 byte offset after clamping to a valid character boundary.
    pub clamped_byte_offset: usize,
}

/// One clipped visual selection rectangle in window points (after zoom).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VirtualSelectionRect {
    /// Clipped rectangle `[x, y, w, h]` in window points (after zoom).
    pub rect: [f32; 4],
    /// `true` when this rectangle contains the logical start (earlier) endpoint of the range.
    pub contains_start: bool,
    /// `true` when this rectangle contains the logical end (later) endpoint of the range.
    pub contains_end: bool,
    /// Resolved writing direction (`Direction::Ltr` or `Direction::Rtl`) of the line/run.
    pub direction: Direction,
}

/// Clipped selection highlight rectangles and endpoint mount states for a range query.
#[derive(Clone, Debug, PartialEq)]
pub struct VirtualRangeGeometry {
    /// Visible clipped highlight rectangles in reading order, in window points (after zoom).
    pub rects: Vec<VirtualSelectionRect>,
    /// Mount status of the logical start (earlier) endpoint (or `anchor` when order is unknown).
    pub start_state: VirtualEndpointState,
    /// Mount status of the logical end (later) endpoint (or `focus` when order is unknown).
    pub end_state: VirtualEndpointState,
    /// `true` when `focus` precedes `anchor` in document order (`false` if forward, collapsed, or
    /// indeterminate in the same unmounted row).
    pub backward: bool,
}

impl VirtualRangeGeometry {
    /// `true` when either endpoint is [`VirtualEndpointState::Missing`].
    #[inline]
    pub fn has_missing(&self) -> bool {
        self.start_state == VirtualEndpointState::Missing
            || self.end_state == VirtualEndpointState::Missing
    }
}

/// Read-back of the active virtual-list selection, without building any unmounted row.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct VirtualSelectionRange {
    /// Anchor endpoint (where the selection began).
    pub anchor: VirtualSelectionEndpoint,
    /// Focus endpoint (where the selection ends).
    pub focus: VirtualSelectionEndpoint,
    /// `Some(true)` when `focus` precedes `anchor`, `Some(false)` when forward or collapsed, and
    /// `None` when both endpoints sit in the same unmounted row with distinct `child_path`s.
    pub backward: Option<bool>,
    /// `true` when installed via [`Runtime::set_virtual_selection`](crate::Runtime::set_virtual_selection).
    pub host_owned: bool,
    /// Pollable selection revision counter at the time of read-back.
    pub revision: u64,
}

impl VirtualSelectionRange {
    /// Returns `(start, end)` in document order when known.
    #[inline]
    pub fn ordered(&self) -> Option<(&VirtualSelectionEndpoint, &VirtualSelectionEndpoint)> {
        match self.backward? {
            true => Some((&self.focus, &self.anchor)),
            false => Some((&self.anchor, &self.focus)),
        }
    }
}

/// Status of Rune-owned edge scrolling during a host-driven handle drag.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VirtualEdgeScrollStatus {
    /// `true` while the edge-scroll timer pump is actively stepping a viewport.
    pub active: bool,
    /// Monotonic counter incremented on every frame where host edge scrolling moved a viewport.
    pub revision: u64,
    /// Scroll offset delta `[dx, dy]` (in view points) applied since the previous update/stop.
    pub delta: [f32; 2],
}
/// Identity of a selection endpoint inside a virtual list: `(row key/index, element path within
/// the row, text offset)`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct VirtualEnd {
    pub list_path: String,
    pub row_key: String,
    pub row_index: usize,
    pub rel_path: String,
    pub offset: usize,
}


impl VirtualEnd {
    pub fn full_path(&self) -> String {
        let row = crate::runtime::element_path::node_path(&self.list_path, Some(&self.row_key), 0);
        if self.rel_path.is_empty() {
            row
        } else {
            format!("{row}/{}", self.rel_path)
        }
    }
}


impl VirtualSelectionEndpoint {
    #[doc(hidden)] pub fn with_byte_offset_ref(
        &self,
        byte_offset: usize,
        row_index: usize,
    ) -> crate::runtime::selectable::VirtualDocumentEndpoint {
        crate::runtime::selectable::VirtualDocumentEndpoint::new(
            row_index,
            self.row_key().to_owned(),
            self.child_path().to_owned(),
            byte_offset,
        )
    }
}
