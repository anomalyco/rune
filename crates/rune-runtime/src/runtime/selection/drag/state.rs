//! Phase, source, and drop-caret state types for in-window and OS text selection drag-and-drop.

/// Live drop-caret location shown over a target `text_input` during an in-window text selection
/// drag or an external OS text drag.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct DropCaret {
    #[doc(hidden)] pub path: String,
    #[doc(hidden)] pub byte: usize,
    #[doc(hidden)] pub side: crate::text::Affinity,
}

/// Boxed payload for [`crate::runtime::Action::TextDrag`]: commits an in-window text selection
/// drop on the next frame's action pass.
#[doc(hidden)] pub struct TextDragDrop {
    #[doc(hidden)] pub source_path: String,
    #[doc(hidden)] pub target_path: String,
    #[doc(hidden)] pub source_range: (usize, usize),
    #[doc(hidden)] pub drop_offset: usize,
    #[doc(hidden)] pub copy: bool,
    #[doc(hidden)] pub source_read_only: bool,
    /// Pre-extracted plain text when dragging from read-only `El::selectable` /
    /// `El::selection_group` text (always copy-only; `source_path` is never mutated).
    #[doc(hidden)] pub plain_text: Option<String>,
}

/// Source range remembered across an OS `drag_out` handoff from a non-read-only text field so
/// [`DragOutcome::Moved`](crate::DragOutcome::Moved) removes the moved selection cleanly.
pub(super) struct PendingOsMove {
    #[doc(hidden)] pub path: String,
    pub(super) range: (usize, usize),
    pub(super) plain: String,
}

pub(super) enum PendingSource {
    Input {
        direct: bool,
        read_only: bool,
        selection: (usize, usize),
    },
    Selectable {
        revision: u64,
        on_link: bool,
        wait_slop: bool,
    },
}

pub(super) enum ActiveSource {
    Input {
        read_only: bool,
        selection: (usize, usize),
    },
    Selectable {
        revision: u64,
        plain: String,
        html: Option<String>,
    },
}

#[derive(Default)]
pub(super) enum TextDragPhase {
    #[default]
    Idle,
    /// Primary press landed inside an existing non-empty selection; waiting for pointer travel
    /// past `threshold` to start dragging, or release to collapse the caret as a plain click.
    Pending {
        source_path: String,
        down: (f32, f32),
        threshold: f32,
        source: PendingSource,
    },
    /// Active in-window text selection drag past `threshold`.
    Active {
        source_path: String,
        source: ActiveSource,
        target: Option<DropCaret>,
        outside_attempted: bool,
        drag_image: Option<Box<crate::drag_out::DragImage>>,
    },
}

fn path_holds(ancestor: &str, descendant: &str) -> bool {
    !ancestor.is_empty()
        && descendant
            .strip_prefix(ancestor)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Per-runtime state for in-window text selection drags and external text-drop carets.
#[derive(Default)]
#[doc(hidden)] pub struct TextDragState {
    pub(super) phase: TextDragPhase,
    /// Live drop-caret tracked while an external OS text drag hovers an editable `text_input`.
    external_caret: Option<DropCaret>,
    /// Source metadata for an in-flight OS `drag_out` started from a writable text field.
    pub(super) pending_os_move: Option<PendingOsMove>,
}

impl TextDragState {
    #[inline]
    #[doc(hidden)] pub fn is_active(&self) -> bool {
        matches!(self.phase, TextDragPhase::Active { .. })
    }

    #[inline]
    #[doc(hidden)] pub fn is_engaged(&self) -> bool {
        !matches!(self.phase, TextDragPhase::Idle)
    }

    #[inline]
    #[doc(hidden)] pub fn is_active_selectable(&self) -> bool {
        matches!(self.phase, TextDragPhase::Active { source: ActiveSource::Selectable { .. }, .. })
    }

    #[inline]
    fn is_selectable(&self) -> bool {
        matches!(
            self.phase,
            TextDragPhase::Pending { source: PendingSource::Selectable { .. }, .. }
                | TextDragPhase::Active { source: ActiveSource::Selectable { .. }, .. }
        )
    }

    /// The live drop-caret currently displayed (from either an active in-window text selection
    /// drag or a hovering external OS text drag).
    #[inline]
    #[doc(hidden)] pub fn drop_caret(&self) -> Option<&DropCaret> {
        match &self.phase {
            TextDragPhase::Active { target, .. } => target.as_ref(),
            _ => self.external_caret.as_ref(),
        }
    }

    /// Returns `(byte, affinity)` if `path` currently shows a live drop-caret.
    #[inline]
    #[doc(hidden)] pub fn drop_caret_for(&self, path: &str) -> Option<(usize, crate::text::Affinity)> {
        let caret = self.drop_caret()?;
        (caret.path == path).then_some((caret.byte, caret.side))
    }

    #[inline]
    #[doc(hidden)] pub fn set_external_caret(&mut self, caret: Option<DropCaret>) {
        self.external_caret = caret;
    }

    pub(super) fn arm(
        &mut self,
        source_path: String,
        down: (f32, f32),
        threshold: f32,
        direct: bool,
        read_only: bool,
        selection: (usize, usize),
    ) {
        self.phase = TextDragPhase::Pending {
            source_path,
            down,
            threshold,
            source: PendingSource::Input { direct, read_only, selection },
        };
    }

    pub(super) fn arm_selectable(
        &mut self,
        source_path: String,
        down: (f32, f32),
        threshold: f32,
        revision: u64,
        on_link: bool,
        wait_slop: bool,
    ) {
        self.phase = TextDragPhase::Pending {
            source_path,
            down,
            threshold,
            source: PendingSource::Selectable { revision, on_link, wait_slop },
        };
    }

    /// Cancels any pending or active in-window text drag. Returns `true` if one was active or
    /// pending.
    #[doc(hidden)] pub fn cancel(&mut self) -> bool {
        let was = self.is_engaged();
        self.phase = TextDragPhase::Idle;
        was
    }

    /// Cancels any pending or active drag originating from read-only selectable text.
    #[doc(hidden)] pub fn cancel_selectable(&mut self) -> bool {
        if self.is_selectable() {
            self.phase = TextDragPhase::Idle;
            true
        } else {
            false
        }
    }

    /// Cancels any pending or active drag if focus moved away from its source field (or to an
    /// unrelated control for read-only selectable text, which is not focusable itself).
    #[doc(hidden)] pub fn on_focus_change(&mut self, focused: Option<&str>) {
        let cancel = match &self.phase {
            TextDragPhase::Idle => false,
            TextDragPhase::Pending { source_path, source: PendingSource::Input { .. }, .. }
            | TextDragPhase::Active { source_path, source: ActiveSource::Input { .. }, .. } => {
                Some(source_path.as_str()) != focused
            }
            TextDragPhase::Pending { source_path, source: PendingSource::Selectable { .. }, .. }
            | TextDragPhase::Active { source_path, source: ActiveSource::Selectable { .. }, .. } => {
                focused.is_some_and(|f| !path_holds(f, source_path))
            }
        };
        if cancel {
            self.phase = TextDragPhase::Idle;
        }
    }

    pub(super) fn take_os_move(&mut self, path: &str) -> Option<PendingOsMove> {
        if self.pending_os_move.as_ref().is_some_and(|p| p.path == path) {
            self.pending_os_move.take()
        } else {
            None
        }
    }
}
