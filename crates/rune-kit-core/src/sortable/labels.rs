//! Localisable visible and accessible strings for [`SortableList`](super::SortableList).

use std::rc::Rc;

pub(crate) type LabelsFn = Rc<dyn Fn(SortableLabel<'_>) -> Option<String>>;

/// Something [`SortableList`](super::SortableList) names on screen or announces to assistive
/// technology.
///
/// Pass a closure to [`SortableList::labels`](super::SortableList::labels) to translate or rename
/// any variant. Returning `None` (or an empty or whitespace-only string) keeps the default text,
/// falling back to [`rune::Label::MoveUp`] / [`rune::Label::MoveDown`] for the reorder actions and
/// English otherwise.
///
/// ```
/// # extern crate rune_kit_core as rune_kit;
/// use rune_kit::SortableLabel;
///
/// let name = |label: SortableLabel<'_>| -> Option<String> {
///     match label {
///         SortableLabel::MoveUp => Some("Nach oben".into()),
///         SortableLabel::MoveDown => Some("Nach unten".into()),
///         SortableLabel::DropItemsHere => Some("Elemente hier ablegen".into()),
///         _ => None,
///     }
/// };
/// # assert_eq!(name(SortableLabel::MoveUp).as_deref(), Some("Nach oben"));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SortableLabel<'a> {
    /// Assistive custom action that moves a focused item up one slot (English: `"Move up"`,
    /// falling back to [`rune::Label::MoveUp`]).
    MoveUp,
    /// Assistive custom action that moves a focused item down one slot (English: `"Move down"`,
    /// falling back to [`rune::Label::MoveDown`]).
    MoveDown,
    /// Default placeholder text inside an empty [`SortableGroup`](super::SortableGroup)
    /// (English: `"Drop items here"`).
    DropItemsHere,
    /// Live-region announcement when entering keyboard lift mode (`position` is 1-based).
    ///
    /// English (ungrouped): `"Picked up {item}, position {position} of {total}. Use Up and Down arrows to move, Enter or Space to drop, Escape to cancel."`
    /// English (grouped): `"Picked up {item} in {group}, position {position} of {total}. Use Up and Down arrows to move, Enter or Space to drop, Escape to cancel."`
    AnnounceLift {
        item: &'a str,
        group: Option<&'a str>,
        position: usize,
        total: usize,
    },
    /// Live-region announcement when stepping a keyboard-lifted item (`position` is 1-based).
    ///
    /// English (ungrouped): `"{item}, position {position} of {total}"`
    /// English (grouped): `"{item}, {group}, position {position} of {total}"`
    AnnounceMovePreview {
        item: &'a str,
        group: Option<&'a str>,
        position: usize,
        total: usize,
    },
    /// Live-region announcement when committing a keyboard-lifted reorder to a new slot
    /// (`position` is 1-based).
    ///
    /// English (ungrouped): `"Dropped {item} at position {position} of {total}"`
    /// English (grouped): `"Dropped {item} in {group}, position {position} of {total}"`
    AnnounceDrop {
        item: &'a str,
        group: Option<&'a str>,
        position: usize,
        total: usize,
    },
    /// Live-region announcement when committing a keyboard-lifted item at its original slot
    /// (`position` is 1-based).
    ///
    /// English (ungrouped): `"{item} kept at position {position} of {total}"`
    /// English (grouped): `"{item} kept in {group}, position {position} of {total}"`
    AnnounceKept {
        item: &'a str,
        group: Option<&'a str>,
        position: usize,
        total: usize,
    },
    /// Live-region announcement for a direct `Alt+Arrow` or assistive custom-action move
    /// (`position` is 1-based).
    ///
    /// English (ungrouped): `"Moved {item} to position {position} of {total}"`
    /// English (grouped): `"Moved {item} to {group}, position {position} of {total}"`
    AnnounceDirectMove {
        item: &'a str,
        group: Option<&'a str>,
        position: usize,
        total: usize,
    },
    /// Live-region announcement when cancelling a keyboard lift via `Escape` or focus loss.
    ///
    /// English: `"Reorder cancelled. {item} returned to original position."`
    AnnounceCancelled {
        item: &'a str,
    },
}

/// Resolves `label` through `namer`, falling back to [`rune::Label`] for `MoveUp` / `MoveDown`
/// and English otherwise whenever `namer` is absent or returns `None` or a blank string.
pub(crate) fn resolve(namer: Option<&LabelsFn>, label: SortableLabel<'_>) -> String {
    namer
        .and_then(|f| f(label))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| default_text(label))
}

fn non_blank_global(label: rune::Label<'_>, fallback: &str) -> String {
    let s = rune::labels::label(label);
    if s.trim().is_empty() { fallback.to_owned() } else { s }
}

pub(crate) fn default_text(label: SortableLabel<'_>) -> String {
    match label {
        SortableLabel::MoveUp => non_blank_global(rune::Label::MoveUp, "Move up"),
        SortableLabel::MoveDown => non_blank_global(rune::Label::MoveDown, "Move down"),
        SortableLabel::DropItemsHere => "Drop items here".into(),
        SortableLabel::AnnounceLift { item, group, position, total } => match group {
            Some(g) => format!(
                "Picked up {item} in {g}, position {position} of {total}. Use Up and Down arrows to move, Enter or Space to drop, Escape to cancel."
            ),
            None => format!(
                "Picked up {item}, position {position} of {total}. Use Up and Down arrows to move, Enter or Space to drop, Escape to cancel."
            ),
        },
        SortableLabel::AnnounceMovePreview { item, group, position, total } => match group {
            Some(g) => format!("{item}, {g}, position {position} of {total}"),
            None => format!("{item}, position {position} of {total}"),
        },
        SortableLabel::AnnounceDrop { item, group, position, total } => match group {
            Some(g) => format!("Dropped {item} in {g}, position {position} of {total}"),
            None => format!("Dropped {item} at position {position} of {total}"),
        },
        SortableLabel::AnnounceKept { item, group, position, total } => match group {
            Some(g) => format!("{item} kept in {g}, position {position} of {total}"),
            None => format!("{item} kept at position {position} of {total}"),
        },
        SortableLabel::AnnounceDirectMove { item, group, position, total } => match group {
            Some(g) => format!("Moved {item} to {g}, position {position} of {total}"),
            None => format!("Moved {item} to position {position} of {total}"),
        },
        SortableLabel::AnnounceCancelled { item } => {
            ["Reorder cancelled. ", item, " returned to original position."].concat()
        }
    }
}
