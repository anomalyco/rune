//! The operations a drag offers its target ([`DragOperation`], [`DragOperations`]).

/// What a drag lets the target do with the data. A drag offers [`DragOperation::Copy`] unless
/// [`DragItem::operation`](super::DragItem::operation) or
/// [`DragItem::allow`](super::DragItem::allow) say otherwise, and modifier keys don't change the
/// offer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DragOperation {
    /// The target copies the data.
    Copy,
    /// The target moves the files.
    Move,
    /// The target makes a link or alias to the files.
    Link,
    /// Ask the user what action to take on drop (Wayland `dnd_action::ask`). The target resolves
    /// the final choice before reporting [`DragOutcome`](super::DragOutcome); ignored on macOS
    /// and Windows.
    Ask,
}

impl DragOperation {
    pub(super) const fn bit(self) -> u8 {
        match self { Self::Copy => 1, Self::Move => 2, Self::Link => 4, Self::Ask => 8 }
    }
}

/// Set of [`DragOperation`]s a drag source allows (or a drop target accepts).
///
/// ```
/// # use rune_edit::Mods;
/// # use rune_transfer::{DragOperation, DragOperations};
/// let allowed = DragOperations::COPY | DragOperations::MOVE;
/// assert!(allowed.contains(DragOperation::Move));
/// assert_eq!(allowed.resolve(Mods { shift: true, ..Mods::default() }), Some(DragOperation::Move));
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DragOperations(pub(super) u8);

impl DragOperations {
    pub const NONE: Self = Self(0);
    pub const COPY: Self = Self(DragOperation::Copy.bit());
    pub const MOVE: Self = Self(DragOperation::Move.bit());
    pub const LINK: Self = Self(DragOperation::Link.bit());
    pub const ASK: Self = Self(DragOperation::Ask.bit());
    pub const ALL: Self = Self(DragOperation::Copy.bit() | DragOperation::Move.bit() | DragOperation::Link.bit());

    /// A set containing only `operation`.
    pub const fn from_operation(operation: DragOperation) -> Self { Self(operation.bit()) }
    /// Whether no operations are allowed.
    pub const fn is_empty(self) -> bool { self.0 == 0 }
    /// Whether `operation` is allowed.
    pub const fn contains(self, operation: DragOperation) -> bool { self.0 & operation.bit() != 0 }
    /// Returns `self` with `operation` added.
    pub const fn with(self, operation: DragOperation) -> Self { Self(self.0 | operation.bit()) }
    /// Operations allowed by either `self` or `other`.
    pub const fn union(self, other: Self) -> Self { Self(self.0 | other.0) }
    /// Operations allowed by both `self` and `other`.
    pub const fn intersection(self, other: Self) -> Self { Self(self.0 & other.0) }

    /// Standard desktop modifier resolution among the operations in `self`:
    /// `Ctrl+Shift` or `Alt` prefers [`DragOperation::Link`], `Shift` prefers
    /// [`DragOperation::Move`], `Ctrl` prefers [`DragOperation::Copy`], and no modifier falls
    /// back to `Copy`, then `Move`, then `Link`. Returns `None` when `self` is empty.
    pub fn resolve(self, mods: rune_edit::Mods) -> Option<DragOperation> {
        if self.is_empty() { return None; }
        if (mods.alt || (mods.ctrl && mods.shift)) && self.contains(DragOperation::Link) {
            return Some(DragOperation::Link);
        }
        if mods.shift && !mods.ctrl && self.contains(DragOperation::Move) {
            return Some(DragOperation::Move);
        }
        if mods.ctrl && !mods.shift && self.contains(DragOperation::Copy) {
            return Some(DragOperation::Copy);
        }
        if self.contains(DragOperation::Copy) { Some(DragOperation::Copy) }
        else if self.contains(DragOperation::Move) { Some(DragOperation::Move) }
        else if self.contains(DragOperation::Link) { Some(DragOperation::Link) }
        else if self.contains(DragOperation::Ask) { Some(DragOperation::Ask) }
        else { None }
    }
}

impl From<DragOperation> for DragOperations {
    fn from(op: DragOperation) -> Self { Self::from_operation(op) }
}

impl std::ops::BitOr for DragOperations {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self { self.union(rhs) }
}

impl std::ops::BitOrAssign for DragOperations {
    fn bitor_assign(&mut self, rhs: Self) { *self = self.union(rhs); }
}

impl std::ops::BitAnd for DragOperations {
    type Output = Self;
    fn bitand(self, rhs: Self) -> Self { self.intersection(rhs) }
}

impl std::ops::BitAndAssign for DragOperations {
    fn bitand_assign(&mut self, rhs: Self) { *self = self.intersection(rhs); }
}
