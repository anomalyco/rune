//! Reference-counted, tiered storage for [`A11y::more`].
//!
//! Elements that only carry `position_in_set` or table/row/cell counts and indices (such as list
//! items, tables, rows, and cells) live in a tiny shared `Rc<A11yPayload>` (`<= 16 B` + `Rc`
//! header on 64-bit, `<= 12 B` + `Rc` header on 32-bit) instead of cloning a `~432 B`
//! [`A11yMore`] between `ElCold` and `NodeCold`. Any richer field promotes the slot on demand to
//! `Full(Box<A11yMore>)` while preserving every index field, and clones share the underlying `Rc`
//! with copy-on-write detachment on mutation.

use std::borrow::Cow;
use std::num::NonZeroU32;
use std::ops::{Deref, DerefMut};

use super::{A11y, A11yMore, A11yMoreFlags, A11yProxy};
use crate::a11y::A11yTextActions;
use crate::cold::SharedBox;

/// Overflow storage for set/table counts, indices, and spans when an element combines more than
/// one compact shape, carries `row_span`/`column_span`, or passes 64-bit `position_in_set` values
/// exceeding `u32::MAX`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[doc(hidden)]
pub struct A11yIndex {
    pub set: Option<(usize, usize)>,
    pub row_count: Option<u32>,
    pub column_count: Option<u32>,
    pub row_index: Option<u32>,
    pub column_index: Option<u32>,
    pub row_span: Option<NonZeroU32>,
    pub column_span: Option<NonZeroU32>,
}

impl A11yIndex {
    const EMPTY: Self = Self {
        set: None,
        row_count: None,
        column_count: None,
        row_index: None,
        column_index: None,
        row_span: None,
        column_span: None,
    };

    #[inline]
    pub(super) const fn is_empty(self) -> bool {
        self.set.is_none()
            && self.row_count.is_none()
            && self.column_count.is_none()
            && self.row_index.is_none()
            && self.column_index.is_none()
            && self.row_span.is_none()
            && self.column_span.is_none()
    }

    #[inline]
    const fn from_more(m: &A11yMore) -> Self {
        Self {
            set: m.set,
            row_count: m.row_count,
            column_count: m.column_count,
            row_index: m.row_index,
            column_index: m.column_index,
            row_span: m.row_span,
            column_span: m.column_span,
        }
    }

    fn into_more(self) -> A11yMore {
        A11yMore {
            set: self.set,
            row_count: self.row_count,
            column_count: self.column_count,
            row_index: self.row_index,
            column_index: self.column_index,
            row_span: self.row_span,
            column_span: self.column_span,
            ..A11yMore::EMPTY
        }
    }
}

#[derive(Clone, Debug)]
pub(super) enum A11yPayload {
    Set(u32, u32),
    RowCount(u32),
    ColumnCount(u32),
    Table(u32, u32),
    RowIndex(u32),
    ColumnIndex(u32),
    Cell(u32, u32),
    Index(Box<A11yIndex>),
    Full(Box<A11yMore>),
}

impl A11yPayload {
    #[inline]
    fn from_set(pos: usize, size: usize) -> Self {
        match (u32::try_from(pos), u32::try_from(size)) {
            (Ok(p), Ok(s)) => Self::Set(p, s),
            _ => Self::Index(Box::new(A11yIndex {
                set: Some((pos, size)),
                ..A11yIndex::EMPTY
            })),
        }
    }

    fn to_index(&self) -> A11yIndex {
        match self {
            Self::Set(p, s) => A11yIndex {
                set: Some((*p as usize, *s as usize)),
                ..A11yIndex::EMPTY
            },
            Self::RowCount(r) => A11yIndex {
                row_count: Some(*r),
                ..A11yIndex::EMPTY
            },
            Self::ColumnCount(c) => A11yIndex {
                column_count: Some(*c),
                ..A11yIndex::EMPTY
            },
            Self::Table(r, c) => A11yIndex {
                row_count: Some(*r),
                column_count: Some(*c),
                ..A11yIndex::EMPTY
            },
            Self::RowIndex(r) => A11yIndex {
                row_index: Some(*r),
                ..A11yIndex::EMPTY
            },
            Self::ColumnIndex(c) => A11yIndex {
                column_index: Some(*c),
                ..A11yIndex::EMPTY
            },
            Self::Cell(r, c) => A11yIndex {
                row_index: Some(*r),
                column_index: Some(*c),
                ..A11yIndex::EMPTY
            },
            Self::Index(idx) => **idx,
            Self::Full(m) => A11yIndex::from_more(m),
        }
    }
}

/// Shared, pointer-sized handle behind [`A11y::more`].
///
/// Dereferences to `A11yMore::EMPTY` while holding only compact set/table indices; read those
/// seven fields through [`A11y`]'s accessors (`set`, `row_count`, `column_count`, `row_index`,
/// `column_index`, `row_span`, `column_span`). Mutable dereference promotes compact storage into
/// `Full(Box<A11yMore>)` with copy-on-write cloning when shared.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct A11yMoreBox(SharedBox<A11yPayload>);

impl A11yMoreBox {
    #[inline]
    pub(super) fn new(payload: A11yPayload) -> Self {
        Self(SharedBox::new(payload))
    }

    #[inline]
    pub(super) fn from_set(pos: usize, size: usize) -> Self {
        Self(SharedBox::new(A11yPayload::from_set(pos, size)))
    }

    #[inline]
    pub(super) fn new_full() -> Self {
        Self(SharedBox::new(A11yPayload::Full(Box::default())))
    }

    /// Number of strong `Rc` owners sharing this payload allocation.
    #[inline(always)]
    #[doc(hidden)]
    pub fn strong_count(&self) -> usize {
        self.0.strong_count()
    }

    /// Stable address of the shared `A11yPayload` allocation for deduplicating heap gauges.
    #[inline(always)]
    #[doc(hidden)]
    pub fn rc_addr(&self) -> usize {
        let payload: &A11yPayload = &self.0;
        std::ptr::from_ref(payload).addr()
    }

    /// Whether this slot is backed by a full boxed [`A11yMore`].
    #[inline(always)]
    #[doc(hidden)]
    pub fn is_full(&self) -> bool {
        matches!(&*self.0, A11yPayload::Full(_))
    }

    /// The full [`A11yMore`] when promoted, or `None` for compact index-only variants.
    #[inline(always)]
    #[doc(hidden)]
    pub fn full(&self) -> Option<&A11yMore> {
        match &*self.0 {
            A11yPayload::Full(m) => Some(m),
            _ => None,
        }
    }

    /// Set/table counts, indices, and spans when at least one is populated.
    #[inline]
    #[doc(hidden)]
    pub fn index(&self) -> Option<A11yIndex> {
        let idx = self.0.to_index();
        (!idx.is_empty()).then_some(idx)
    }

    /// Total heap bytes owned by this allocation, including its `Rc` header and any boxed
    /// [`A11yIndex`], [`A11yMore`], and owned strings.
    #[doc(hidden)]
    pub fn heap_bytes(&self) -> usize {
        let rc_bytes =
            (2 * std::mem::size_of::<usize>()).saturating_add(std::mem::size_of::<A11yPayload>());
        match &*self.0 {
            A11yPayload::Set(..)
            | A11yPayload::RowCount(_)
            | A11yPayload::ColumnCount(_)
            | A11yPayload::Table(..)
            | A11yPayload::RowIndex(_)
            | A11yPayload::ColumnIndex(_)
            | A11yPayload::Cell(..) => rc_bytes,
            A11yPayload::Index(_) => rc_bytes.saturating_add(std::mem::size_of::<A11yIndex>()),
            A11yPayload::Full(m) => rc_bytes.saturating_add(m.heap_bytes()),
        }
    }

    #[inline]
    pub(super) fn set(&self) -> Option<(usize, usize)> {
        match &*self.0 {
            A11yPayload::Set(p, s) => Some((*p as usize, *s as usize)),
            A11yPayload::Index(idx) => idx.set,
            A11yPayload::Full(m) => m.set,
            _ => None,
        }
    }

    #[inline]
    pub(super) fn row_count(&self) -> Option<u32> {
        match &*self.0 {
            A11yPayload::RowCount(r) | A11yPayload::Table(r, _) => Some(*r),
            A11yPayload::Index(idx) => idx.row_count,
            A11yPayload::Full(m) => m.row_count,
            _ => None,
        }
    }

    #[inline]
    pub(super) fn column_count(&self) -> Option<u32> {
        match &*self.0 {
            A11yPayload::ColumnCount(c) | A11yPayload::Table(_, c) => Some(*c),
            A11yPayload::Index(idx) => idx.column_count,
            A11yPayload::Full(m) => m.column_count,
            _ => None,
        }
    }

    #[inline]
    pub(super) fn row_index(&self) -> Option<u32> {
        match &*self.0 {
            A11yPayload::RowIndex(r) | A11yPayload::Cell(r, _) => Some(*r),
            A11yPayload::Index(idx) => idx.row_index,
            A11yPayload::Full(m) => m.row_index,
            _ => None,
        }
    }

    #[inline]
    pub(super) fn column_index(&self) -> Option<u32> {
        match &*self.0 {
            A11yPayload::ColumnIndex(c) | A11yPayload::Cell(_, c) => Some(*c),
            A11yPayload::Index(idx) => idx.column_index,
            A11yPayload::Full(m) => m.column_index,
            _ => None,
        }
    }

    #[inline]
    pub(super) fn row_span(&self) -> Option<NonZeroU32> {
        match &*self.0 {
            A11yPayload::Index(idx) => idx.row_span,
            A11yPayload::Full(m) => m.row_span,
            _ => None,
        }
    }

    #[inline]
    pub(super) fn column_span(&self) -> Option<NonZeroU32> {
        match &*self.0 {
            A11yPayload::Index(idx) => idx.column_span,
            A11yPayload::Full(m) => m.column_span,
            _ => None,
        }
    }

    #[inline]
    fn replace_payload(&mut self, next: A11yPayload) {
        if self.0.strong_count() == 1 && self.0.weak_count() == 0 {
            *self.0 = next;
        } else {
            self.0 = SharedBox::new(next);
        }
    }

    fn mutate_index(
        &mut self,
        try_compact: impl FnOnce(&A11yPayload) -> Option<A11yPayload>,
        apply: impl FnOnce(&mut A11yIndex),
        apply_full: impl FnOnce(&mut A11yMore),
    ) {
        if matches!(&*self.0, A11yPayload::Full(_) | A11yPayload::Index(_)) {
            match &mut *self.0 {
                A11yPayload::Full(m) => apply_full(m),
                A11yPayload::Index(idx) => apply(idx),
                _ => {}
            }
            return;
        }
        let next = try_compact(&self.0).unwrap_or_else(|| {
            let mut idx = self.0.to_index();
            apply(&mut idx);
            A11yPayload::Index(Box::new(idx))
        });
        self.replace_payload(next);
    }

    pub(super) fn set_position_in_set(&mut self, pos: usize, size: usize) {
        self.mutate_index(
            |cur| matches!(cur, A11yPayload::Set(..)).then(|| A11yPayload::from_set(pos, size)),
            |idx| idx.set = Some((pos, size)),
            |m| m.set = Some((pos, size)),
        );
    }

    pub(super) fn set_row_count(&mut self, count: u32) {
        self.mutate_index(
            |cur| match cur {
                A11yPayload::RowCount(_) => Some(A11yPayload::RowCount(count)),
                A11yPayload::ColumnCount(c) | A11yPayload::Table(_, c) => {
                    Some(A11yPayload::Table(count, *c))
                }
                _ => None,
            },
            |idx| idx.row_count = Some(count),
            |m| m.row_count = Some(count),
        );
    }

    pub(super) fn set_column_count(&mut self, count: u32) {
        self.mutate_index(
            |cur| match cur {
                A11yPayload::ColumnCount(_) => Some(A11yPayload::ColumnCount(count)),
                A11yPayload::RowCount(r) | A11yPayload::Table(r, _) => {
                    Some(A11yPayload::Table(*r, count))
                }
                _ => None,
            },
            |idx| idx.column_count = Some(count),
            |m| m.column_count = Some(count),
        );
    }

    pub(super) fn set_row_index(&mut self, index: u32) {
        self.mutate_index(
            |cur| match cur {
                A11yPayload::RowIndex(_) => Some(A11yPayload::RowIndex(index)),
                A11yPayload::ColumnIndex(c) | A11yPayload::Cell(_, c) => {
                    Some(A11yPayload::Cell(index, *c))
                }
                _ => None,
            },
            |idx| idx.row_index = Some(index),
            |m| m.row_index = Some(index),
        );
    }

    pub(super) fn set_column_index(&mut self, index: u32) {
        self.mutate_index(
            |cur| match cur {
                A11yPayload::ColumnIndex(_) => Some(A11yPayload::ColumnIndex(index)),
                A11yPayload::RowIndex(r) | A11yPayload::Cell(r, _) => {
                    Some(A11yPayload::Cell(*r, index))
                }
                _ => None,
            },
            |idx| idx.column_index = Some(index),
            |m| m.column_index = Some(index),
        );
    }

    pub(super) fn set_row_span(&mut self, span: Option<NonZeroU32>) {
        if span.is_none() && self.row_span().is_none() {
            return;
        }
        self.mutate_index(|_| None, |idx| idx.row_span = span, |m| m.row_span = span);
    }

    pub(super) fn set_column_span(&mut self, span: Option<NonZeroU32>) {
        if span.is_none() && self.column_span().is_none() {
            return;
        }
        self.mutate_index(
            |_| None,
            |idx| idx.column_span = span,
            |m| m.column_span = span,
        );
    }

    #[cold]
    #[inline(never)]
    fn promote_to_full(&mut self) {
        let more = Box::new(self.0.to_index().into_more());
        self.replace_payload(A11yPayload::Full(more));
    }
}

impl Deref for A11yMoreBox {
    type Target = A11yMore;

    #[inline]
    fn deref(&self) -> &A11yMore {
        match &*self.0 {
            A11yPayload::Full(m) => m,
            _ => &A11yMore::EMPTY,
        }
    }
}

impl DerefMut for A11yMoreBox {
    #[inline]
    fn deref_mut(&mut self) -> &mut A11yMore {
        if !self.is_full() {
            self.promote_to_full();
        }
        match &mut *self.0 {
            A11yPayload::Full(m) => m,
            _ => unreachable!(),
        }
    }
}

impl PartialEq for A11yMoreBox {
    fn eq(&self, other: &Self) -> bool {
        if SharedBox::ptr_eq(&self.0, &other.0) {
            let has_float = matches!(
                &*self.0,
                A11yPayload::Full(m) if m.range.is_some() || m.proxy.scroll_y.is_some()
            );
            if !has_float {
                return true;
            }
        }
        match (&*self.0, &*other.0) {
            (A11yPayload::Full(a), A11yPayload::Full(b)) => a == b,
            (A11yPayload::Full(m), compact) | (compact, A11yPayload::Full(m)) => {
                m.is_non_index_empty() && A11yIndex::from_more(m) == compact.to_index()
            }
            (a, b) => a.to_index() == b.to_index(),
        }
    }
}

#[inline]
fn cow_owned_bytes(c: Option<&Cow<'_, str>>) -> usize {
    match c {
        Some(Cow::Owned(s)) => s.capacity(),
        _ => 0,
    }
}

impl A11yMore {
    pub(super) const EMPTY: Self = Self {
        description: None,
        role_description: None,
        value: None,
        range: None,
        set: None,
        shortcut: None,
        active: None,
        flags: A11yMoreFlags(0),
        sorted: None,
        href: None,
        labelled_by: None,
        described_by: None,
        row_count: None,
        column_count: None,
        row_index: None,
        column_index: None,
        row_span: None,
        column_span: None,
        has_popup: None,
        orientation: None,
        auto_complete: None,
        current: None,
        controls: None,
        owns: None,
        list_start: None,
        test_id: None,
        proxy: A11yProxy {
            clip: false,
            scroll_y: None,
            selected: None,
            actions: None,
            text_actions: A11yTextActions::EMPTY,
            omit_bounds: false,
            focused: false,
            modal: false,
        },
        settle_announce: None,
    };

    /// Whether every field other than the seven set/table index fields is at its default value.
    #[doc(hidden)]
    pub fn is_non_index_empty(&self) -> bool {
        let Self {
            description,
            role_description,
            value,
            range,
            set: _,
            shortcut,
            active,
            flags,
            sorted,
            href,
            labelled_by,
            described_by,
            row_count: _,
            column_count: _,
            row_index: _,
            column_index: _,
            row_span: _,
            column_span: _,
            has_popup,
            orientation,
            auto_complete,
            current,
            controls,
            owns,
            list_start,
            test_id,
            proxy,
            settle_announce,
        } = self;
        description.is_none()
            && role_description.is_none()
            && value.is_none()
            && range.is_none()
            && shortcut.is_none()
            && active.is_none()
            && *flags == A11yMoreFlags(0)
            && sorted.is_none()
            && href.is_none()
            && labelled_by.is_none()
            && described_by.is_none()
            && has_popup.is_none()
            && orientation.is_none()
            && auto_complete.is_none()
            && current.is_none()
            && controls.is_none()
            && owns.is_none()
            && list_start.is_none()
            && test_id.is_none()
            && *proxy == Self::EMPTY.proxy
            && settle_announce.is_none()
    }

    pub(super) fn heap_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(cow_owned_bytes(self.description.as_ref()))
            .saturating_add(cow_owned_bytes(self.role_description.as_ref()))
            .saturating_add(cow_owned_bytes(self.labelled_by.as_ref()))
            .saturating_add(cow_owned_bytes(self.described_by.as_ref()))
            .saturating_add(self.value.as_ref().map_or(0, String::capacity))
            .saturating_add(self.shortcut.as_ref().map_or(0, String::capacity))
            .saturating_add(self.active.as_ref().map_or(0, String::capacity))
            .saturating_add(self.href.as_ref().map_or(0, String::capacity))
            .saturating_add(self.controls.as_deref().map_or(0, str::len))
            .saturating_add(self.owns.as_deref().map_or(0, str::len))
            .saturating_add(self.test_id.as_deref().map_or(0, str::len))
            .saturating_add(self.settle_announce.as_deref().map_or(0, |a| {
                std::mem::size_of_val(a).saturating_add(a.text.capacity())
            }))
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<A11yPayload>() <= 16);
    assert!(std::mem::size_of::<A11yIndex>() <= 64);
    assert!(std::mem::size_of::<A11yMoreBox>() == 8);
    assert!(std::mem::size_of::<Option<A11yMoreBox>>() == 8);
    assert!(std::mem::size_of::<A11y>() <= 24);
};

#[cfg(target_pointer_width = "32")]
const _: () = {
    assert!(std::mem::size_of::<A11yPayload>() <= 12);
    assert!(std::mem::size_of::<A11yIndex>() <= 52);
    assert!(std::mem::size_of::<A11yMoreBox>() == 4);
    assert!(std::mem::size_of::<Option<A11yMoreBox>>() == 4);
    assert!(std::mem::size_of::<A11y>() <= 20);
};
