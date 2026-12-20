//! Files dropped on an element from another app: `El::on_drop_files`, acceptance hooks,
//! hover/move/reject callbacks, passive ancestor observers, drop operations and native drop
//! descriptions, `Tx::drop_point` and `Tx::drag_paths`. `runtime/input/drop.rs` routes the drag.
use std::rc::Rc;

use crate::drag_out::{DragOperation, DragOperations};
use crate::el::{El, PointerEvent, Tx, handlers::zst_cache::CachedHandler};
use crate::states::{StatesRef, downcast, downcast_ref};

/// The icon shown beside a native drop description label (Windows `DROPIMAGETYPE`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DropDescriptionKind {
    /// "Cannot drop" icon (`DROPIMAGE_NONE`).
    None,
    /// Copy badge (`DROPIMAGE_COPY`).
    Copy,
    /// Move badge (`DROPIMAGE_MOVE`).
    Move,
    /// Link / shortcut badge (`DROPIMAGE_LINK`).
    Link,
    /// Plain text label without an action badge (`DROPIMAGE_LABEL`).
    Label,
    /// Warning icon (`DROPIMAGE_WARNING`).
    Warning,
}

/// The label the shell draws beneath the drag image while hovering a drop target on Windows
/// (`CFSTR_DROPDESCRIPTION` / `DROPDESCRIPTION`).
///
/// `message` may include `%1`, which Windows replaces with `insert` in emphasis (for example
/// `"Copy to %1"` with insert `"Documents"`). Platforms without native drop descriptions ignore it.
///
/// ```
/// # use rune::{DropDescription, DropDescriptionKind};
/// let desc = DropDescription::copy_to("Documents");
/// assert_eq!(desc.kind(), DropDescriptionKind::Copy);
/// assert_eq!(desc.message(), "Copy to %1");
/// assert_eq!(desc.insert_text(), "Documents");
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DropDescription {
    kind: DropDescriptionKind,
    message: String,
    insert: String,
}

impl DropDescription {
    /// A drop description with `kind` and `message` (no `%1` insert).
    #[inline]
    pub fn new(kind: DropDescriptionKind, message: impl Into<String>) -> Self {
        Self::new_inner(kind, message.into())
    }

    #[inline(never)]
    fn new_inner(kind: DropDescriptionKind, message: String) -> Self {
        Self { kind, message, insert: String::new() }
    }

    /// Sets the `%1` insert text highlighted by the shell inside `message`.
    #[inline]
    pub fn insert(self, insert: impl Into<String>) -> Self {
        self.insert_inner(insert.into())
    }

    #[inline(never)]
    fn insert_inner(mut self, insert: String) -> Self {
        self.insert = insert;
        self
    }

    #[inline(never)]
    fn with_template(kind: DropDescriptionKind, template: &'static str, target: String) -> Self {
        Self { kind, message: template.into(), insert: target }
    }

    /// `"Copy to %1"` with `target` as the highlighted insert and a copy badge.
    #[inline]
    pub fn copy_to(target: impl Into<String>) -> Self {
        Self::with_template(DropDescriptionKind::Copy, "Copy to %1", target.into())
    }

    /// `"Move to %1"` with `target` as the highlighted insert and a move badge.
    #[inline]
    pub fn move_to(target: impl Into<String>) -> Self {
        Self::with_template(DropDescriptionKind::Move, "Move to %1", target.into())
    }

    /// `"Create link in %1"` with `target` as the highlighted insert and a link badge.
    #[inline]
    pub fn link_in(target: impl Into<String>) -> Self {
        Self::with_template(DropDescriptionKind::Link, "Create link in %1", target.into())
    }

    /// A "cannot drop" description (`DropDescriptionKind::None`).
    #[inline]
    pub fn none(message: impl Into<String>) -> Self {
        Self::new_inner(DropDescriptionKind::None, message.into())
    }

    /// A plain text label without an action badge (`DropDescriptionKind::Label`).
    #[inline]
    pub fn label(message: impl Into<String>) -> Self {
        Self::new_inner(DropDescriptionKind::Label, message.into())
    }

    /// A warning description (`DropDescriptionKind::Warning`).
    #[inline]
    pub fn warning(message: impl Into<String>) -> Self {
        Self::new_inner(DropDescriptionKind::Warning, message.into())
    }

    pub fn kind(&self) -> DropDescriptionKind { self.kind }
    pub fn message(&self) -> &str { &self.message }
    pub fn insert_text(&self) -> &str { &self.insert }
}

/// How a drop target answers a hovering file drag: the preferred [`DragOperation`] (or `None` to
/// refuse the drop), the set of accepted [`DragOperations`] (used on Wayland
/// `wl_data_offer.set_actions` so the compositor handles Shift/Ctrl), and an optional native
/// [`DropDescription`] drawn under Windows' drag image.
///
/// ```
/// # use rune::{DragOperation, DragOperations, DropDescription, DropFeedback};
/// let fb = DropFeedback::from(DragOperation::Move)
///     .description(DropDescription::move_to("Archive"));
/// assert_eq!(fb.operation(), Some(DragOperation::Move));
/// assert_eq!(fb.accepted_operations(), DragOperations::MOVE);
/// assert_eq!(fb.drop_description().map(DropDescription::insert_text), Some("Archive"));
///
/// let ask = DropFeedback::ask()
///     .accepts(DragOperations::COPY | DragOperations::MOVE | DragOperations::ASK);
/// assert_eq!(ask.operation(), Some(DragOperation::Ask));
/// assert_eq!(ask.accepted_operations(), DragOperations::COPY | DragOperations::MOVE | DragOperations::ASK);
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DropFeedback {
    operation: Option<DragOperation>,
    accepted: Option<DragOperations>,
    description: Option<DropDescription>,
}

impl DropFeedback {
    /// Feedback with an explicit `operation` (or `None` to refuse the drop) and no description.
    pub fn new(operation: Option<DragOperation>) -> Self {
        Self { operation, accepted: None, description: None }
    }

    /// Refuse the drop (`DROPEFFECT_NONE`).
    pub fn none() -> Self { Self::new(None) }
    /// Accept the drop as a copy (`DROPEFFECT_COPY`).
    pub fn copy() -> Self { Self::new(Some(DragOperation::Copy)) }
    /// Accept the drop as a move (`DROPEFFECT_MOVE`).
    pub fn move_files() -> Self { Self::new(Some(DragOperation::Move)) }
    /// Accept the drop as a link (`DROPEFFECT_LINK`).
    pub fn link() -> Self { Self::new(Some(DragOperation::Link)) }
    /// Prefer asking the user on drop (`wl_data_device_manager.dnd_action::ask` on Wayland).
    /// Pair with [`Self::accepts`] to also accept `Copy` and `Move` when modifiers are held,
    /// and resolve an `Ask` drop via [`Tx::finish_drop`].
    pub fn ask() -> Self { Self::new(Some(DragOperation::Ask)) }

    /// Sets the preferred [`DragOperation`].
    pub fn prefers(mut self, operation: DragOperation) -> Self {
        self.operation = Some(operation);
        self
    }

    /// Sets or clears the preferred [`DragOperation`].
    pub fn with_operation(mut self, operation: Option<DragOperation>) -> Self {
        self.operation = operation;
        self
    }

    /// Sets the full set of [`DragOperations`] this target accepts (sent to Wayland
    /// `wl_data_offer.set_actions` alongside the preferred operation). When unset, accepted
    /// operations default to the single chosen [`Self::operation`].
    pub fn accepts(mut self, operations: DragOperations) -> Self {
        self.accepted = Some(operations);
        self
    }

    /// Sets or clears the explicit accepted [`DragOperations`] mask.
    pub fn with_accepted(mut self, operations: Option<DragOperations>) -> Self {
        self.accepted = operations;
        self
    }

    /// Attaches a native [`DropDescription`] drawn under the drag image on Windows.
    pub fn description(mut self, description: DropDescription) -> Self {
        self.description = Some(description);
        self
    }

    /// Attaches or clears the native [`DropDescription`].
    pub fn with_description(mut self, description: Option<DropDescription>) -> Self {
        self.description = description;
        self
    }

    /// Preferred (or single chosen) [`DragOperation`].
    pub fn operation(&self) -> Option<DragOperation> { self.operation }
    /// All [`DragOperations`] accepted by this target (defaults to the single [`Self::operation`]
    /// when [`Self::accepts`] was not called).
    pub fn accepted_operations(&self) -> DragOperations {
        self.accepted.unwrap_or_else(|| self.operation.map_or(DragOperations::NONE, DragOperations::from_operation))
    }
    pub fn drop_description(&self) -> Option<&DropDescription> { self.description.as_ref() }
    #[doc(hidden)] pub fn constrain(mut self, allowed: DragOperations) -> Self {
        if let Some(accepted) = self.accepted {
            let accepted = accepted.intersection(allowed);
            self.accepted = Some(accepted);
            self.operation = self.operation.filter(|&op| accepted.contains(op));
        } else {
            self.operation = self.operation.filter(|&op| allowed.contains(op));
        }
        self
    }
    /// Resolves a concrete operation when no compositor-selected action is supplied (Windows, web,
    /// headless): uses [`Self::operation`] if present, otherwise resolves explicit
    /// [`Self::accepts`] with `mods`.
    #[doc(hidden)] pub fn resolved_operation(&self, mods: crate::Mods) -> Option<DragOperation> {
        self.operation.or_else(|| self.accepted.and_then(|ops| ops.resolve(mods)))
    }
}

impl From<DragOperation> for DropFeedback {
    fn from(op: DragOperation) -> Self { Self::new(Some(op)) }
}

impl From<Option<DragOperation>> for DropFeedback {
    fn from(op: Option<DragOperation>) -> Self { Self::new(op) }
}

/// Monotonic identifier for a single file-drag session over a window.
///
/// Allocated when a file drag enters the window and cleared when it leaves or drops, so handlers
/// can distinguish sequential drags and correlate [`App::on_file_drag`](crate::App::on_file_drag),
/// [`El::drop_feedback`], hover/move observers, and [`El::on_drop_files`] belonging to the same
/// drag. Read from [`Tx::drag_id`] or [`DropInfo::drag_id`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FileDragId(std::num::NonZeroU64);

impl FileDragId {
    #[doc(hidden)] pub fn from_non_zero(id: std::num::NonZeroU64) -> Self { Self(id) }

    /// Raw monotonic non-zero integer value of this drag identifier.
    #[inline]
    pub fn raw(self) -> u64 { self.0.get() }
}

/// Active file-drag details passed to [`El::drop_feedback`].
#[derive(Clone, Copy, Debug)]
pub struct DropInfo<'a> {
    #[doc(hidden)] pub id: FileDragId,
    pub paths: &'a [std::path::PathBuf],
    #[doc(hidden)] pub point: Option<PointerEvent>,
    pub mods: crate::Mods,
    #[doc(hidden)] pub allowed: DragOperations,
}

impl<'a> DropInfo<'a> {
    /// Monotonic identifier for the active file drag.
    pub fn drag_id(&self) -> FileDragId { self.id }
    /// All paths carried by the active file drag.
    pub fn paths(&self) -> &'a [std::path::PathBuf] { self.paths }
    /// Where the drag is on this element, in its own points and window points.
    pub fn point(&self) -> Option<PointerEvent> { self.point }
    /// Modifier keys currently held by the user during the drag (e.g. Shift to move, Ctrl to copy).
    pub fn mods(&self) -> crate::Mods { self.mods }
    /// Operations the drag source allows (`Copy`, `Move`, `Link`).
    pub fn allowed(&self) -> DragOperations { self.allowed }
    /// Standard modifier-based choice among [`Self::allowed`] (`Shift` -> Move, `Ctrl` -> Copy,
    /// `Ctrl+Shift`/`Alt` -> Link, otherwise Copy/Move/Link).
    pub fn default_operation(&self) -> Option<DragOperation> { self.allowed.resolve(self.mods) }
}

#[doc(hidden)] pub type DropFilesFn = Rc<dyn Fn(crate::states::States<'_>, &[std::path::PathBuf], &mut Tx)>;
pub type DropFileHandlesFn = Rc<dyn Fn(crate::states::States<'_>, &[rune_transfer::FileHandle], &mut Tx)>;
#[doc(hidden)] pub type DropTextFn = Rc<dyn Fn(crate::states::States<'_>, &str, &mut Tx)>;

/// [`El::on_drop_files`], [`El::on_drop_file_handles`], [`El::on_drop_text`],
/// [`El::accepts_files`], [`El::accepts_drag`], [`El::drop_feedback`], [`El::on_drop_hover`],
/// [`El::on_drop_move`], [`El::on_drop_rejected`], [`El::on_drop_rejected_file_handles`],
/// [`El::on_drop_rejected_hover`], [`El::on_drop_hover_within`] and [`El::on_drop_move_within`].
#[derive(Clone)]
#[cfg_attr(not(target_os = "macos"), derive(Default))]
#[doc(hidden)] pub struct DropSpec {
    pub on_drop: Option<DropFilesFn>,
    pub on_drop_handles: Option<DropFileHandlesFn>,
    pub on_drop_text: Option<DropTextFn>,
    pub accepts: Option<AcceptsFn>,
    pub accepts_drag: Option<AcceptsDragFn>,
    pub feedback: Option<DropFeedbackFn>,
    pub on_hover: Option<DropHoverFn>,
    pub on_reject: Option<DropFilesFn>,
    pub on_reject_handles: Option<DropFileHandlesFn>,
    pub on_reject_hover: Option<DropHoverFn>,
    pub on_move: Option<DropMoveFn>,
    pub on_hover_within: Option<DropHoverFn>,
    pub on_move_within: Option<DropMoveFn>,
}
#[doc(hidden)] pub type AcceptsFn = Rc<dyn Fn(&std::path::Path) -> bool>;
pub type AcceptsDragFn = Rc<dyn Fn(StatesRef<'_>, &[std::path::PathBuf]) -> bool>;
#[doc(hidden)] pub type DropFeedbackFn = Rc<dyn Fn(StatesRef<'_>, &DropInfo<'_>) -> DropFeedback>;
pub type DropHoverFn = Rc<dyn Fn(crate::states::States<'_>, bool, &mut Tx)>;
#[doc(hidden)] pub type DropMoveFn = Rc<dyn Fn(crate::states::States<'_>, PointerEvent, &mut Tx)>;
impl DropSpec {
    /// Whether this element accepts desktop path-backed file drops (either [`El::on_drop_files`]
    /// or [`El::on_drop_file_handles`]).
    #[doc(hidden)] pub fn takes_drop(&self) -> bool {
        self.on_drop.is_some() || self.on_drop_handles.is_some()
    }
    /// Whether this element accepts cross-target [`FileHandle`](rune_transfer::FileHandle) drops.
    #[doc(hidden)] pub fn takes_handle_drop(&self) -> bool {
        self.on_drop_handles.is_some()
    }
    /// Whether this element accepts plain-text drops ([`El::on_drop_text`]).
    #[doc(hidden)] pub fn takes_text_drop(&self) -> bool {
        self.on_drop_text.is_some()
    }
    /// The files of `paths` this element takes, when it's a drop target, and the rest. When
    /// `states` is `Some`, evaluates [`El::accepts_drag`] over the full drag slice first; if it
    /// returns `false`, all `paths` are rejected.
    #[doc(hidden)] pub fn split(
        &self,
        states: Option<StatesRef<'_>>,
        paths: &[std::path::PathBuf],
    ) -> (Vec<std::path::PathBuf>, Vec<std::path::PathBuf>) {
        if paths.is_empty() { return (Vec::new(), Vec::new()); }
        if !self.takes_drop() { return (Vec::new(), paths.to_vec()); }
        if let Some(accepts_drag) = &self.accepts_drag
            && let Some(states) = states
            && !accepts_drag(states, paths)
        {
            return (Vec::new(), paths.to_vec());
        }
        paths.iter().cloned().partition(|p| self.accepts.as_ref().is_none_or(|f| f(p)))
    }
    /// The files of `handles` this element takes, when it registers [`El::on_drop_file_handles`],
    /// and the rest. Evaluates [`El::accepts_files`] / [`El::accepts_extensions`] against each
    /// handle's path when present, or its file name otherwise.
    #[doc(hidden)] pub fn split_handles(
        &self,
        handles: &[rune_transfer::FileHandle],
    ) -> (Vec<rune_transfer::FileHandle>, Vec<rune_transfer::FileHandle>) {
        if handles.is_empty() { return (Vec::new(), Vec::new()); }
        if !self.takes_handle_drop() { return (Vec::new(), handles.to_vec()); }
        handles.iter().cloned().partition(|h| {
            let path = h.path().unwrap_or_else(|| std::path::Path::new(h.name()));
            self.accepts.as_ref().is_none_or(|f| f(path))
        })
    }
    /// It stops a desktop path drag it takes none of, rather than passing it to the target around it.
    #[doc(hidden)] pub fn claims_rejects(&self) -> bool {
        self.on_reject.is_some() || self.on_reject_handles.is_some() || self.on_reject_hover.is_some()
    }
    /// It stops a handle/web drop it takes none of, rather than passing it to an ancestor or
    /// focused text field.
    #[doc(hidden)] pub fn claims_rejects_handles(&self) -> bool {
        self.on_reject_handles.is_some() || (self.on_drop_handles.is_some() && self.on_reject_hover.is_some())
    }
    /// It passively observes file drags crossing its subtree.
    #[doc(hidden)] pub fn observes_within(&self) -> bool { self.on_hover_within.is_some() || self.on_move_within.is_some() }
    /// Its hover callback for a drag it takes (`accepted`) or rejects.
    #[doc(hidden)] pub fn hover_fn(&self, accepted: bool) -> Option<DropHoverFn> {
        if accepted { self.on_hover.clone() } else { self.on_reject_hover.clone() }
    }
}

impl El {
    #[inline(never)]
    fn set_on_drop_files_inner(mut self, f: DropFilesFn) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.handlers.drop.get_or_insert_default().on_drop = Some(f);
        self
    }

    #[inline(never)]
    fn set_on_drop_file_handles_inner(mut self, f: DropFileHandlesFn) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.handlers.drop.get_or_insert_default().on_drop_handles = Some(f);
        self
    }

    #[inline(never)]
    fn set_on_drop_text_inner(mut self, f: DropTextFn) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.handlers.drop.get_or_insert_default().on_drop_text = Some(f);
        self
    }

    #[inline(never)]
    fn set_accepts_files_inner(mut self, f: AcceptsFn) -> Self {
        self.handlers.drop.get_or_insert_default().accepts = Some(f);
        self
    }

    #[inline(never)]
    fn set_accepts_drag_inner(mut self, f: AcceptsDragFn) -> Self {
        self.handlers.drop.get_or_insert_default().accepts_drag = Some(f);
        self
    }

    #[inline(never)]
    fn set_on_drop_hover_inner(mut self, f: DropHoverFn) -> Self {
        self.handlers.drop.get_or_insert_default().on_hover = Some(f);
        self
    }

    #[inline(never)]
    fn set_on_drop_move_inner(mut self, f: DropMoveFn) -> Self {
        self.handlers.drop.get_or_insert_default().on_move = Some(f);
        self
    }

    #[inline(never)]
    fn set_on_drop_rejected_inner(mut self, f: DropFilesFn) -> Self {
        self.handlers.drop.get_or_insert_default().on_reject = Some(f);
        self
    }

    #[inline(never)]
    fn set_on_drop_rejected_handles_inner(mut self, f: DropFileHandlesFn) -> Self {
        self.handlers.drop.get_or_insert_default().on_reject_handles = Some(f);
        self
    }

    #[inline(never)]
    fn set_on_drop_rejected_hover_inner(mut self, f: DropHoverFn) -> Self {
        self.handlers.drop.get_or_insert_default().on_reject_hover = Some(f);
        self
    }

    #[inline(never)]
    fn set_on_drop_hover_within_inner(mut self, f: DropHoverFn) -> Self {
        self.handlers.drop.get_or_insert_default().on_hover_within = Some(f);
        self
    }

    #[inline(never)]
    fn set_on_drop_move_within_inner(mut self, f: DropMoveFn) -> Self {
        self.handlers.drop.get_or_insert_default().on_move_within = Some(f);
        self
    }

    #[inline(never)]
    fn set_drop_feedback_inner(mut self, f: DropFeedbackFn) -> Self {
        self.handlers.drop.get_or_insert_default().feedback = Some(f);
        self
    }

    /// Take files dropped on this element from another app (Finder, Explorer, a file manager).
    /// The innermost target under the drop that accepts any of the files gets the ones it
    /// accepts, all in one call; files it doesn't accept are left out. A drop no target takes
    /// is ignored: put `on_drop_files` on the root as well to catch drops anywhere. While a modal
    /// is open, its root stands in for the window's, and a drop outside it reaches nothing. A drop
    /// target takes no pointer events, so one laid over other elements leaves their clicks,
    /// context menus and help.
    ///
    /// ```
    /// # use rune::el::el;
    /// # use std::path::PathBuf;
    /// # struct App { attachments: Vec<PathBuf>, over: bool }
    /// # let s = App { attachments: Vec::new(), over: false };
    /// el().fill(if s.over { rune::Color::WHITE.alpha(0.1) } else { rune::Color::TRANSPARENT })
    ///     .on_drop_files(|s: &mut App, files, _| s.attachments.extend_from_slice(files))
    ///     .accepts_extensions(&["png", "jpg", "m4a"])
    ///     .on_drop_hover(|s: &mut App, over, _| s.over = over);
    /// ```
    ///
    /// [`Tx::drop_point`] says where on the element the files landed, to insert them there.
    ///
    /// macOS, Windows, Wayland and X11; the web build has no paths to give (use
    /// [`El::on_drop_file_handles`] for cross-target desktop and web drop targets). Headless
    /// scripts drop files with `drop_files` events.
    #[inline] pub fn on_drop_files<S: 'static>(self, f: impl Fn(&mut S, &[std::path::PathBuf], &mut Tx) + 'static) -> Self {
        self.set_on_drop_files_inner(Rc::new(move |s, files, tx| f(downcast::<S>(s), files, tx)))
    }
    /// Take files dropped on this element from another app on every target (macOS, Windows,
    /// Wayland, X11, and web) as platform-neutral [`FileHandle`](rune_transfer::FileHandle) values.
    ///
    /// On desktop hosts each handle wraps the dropped local path (so
    /// [`FileHandle::path`](rune_transfer::FileHandle::path) is `Some`). On the web each handle wraps the
    /// browser `File` (with [`FileHandle::name`](rune_transfer::FileHandle::name),
    /// [`FileHandle::extension`](rune_transfer::FileHandle::extension),
    /// [`FileHandle::mime`](rune_transfer::FileHandle::mime),
    /// [`FileHandle::size`](rune_transfer::FileHandle::size), async
    /// [`FileHandle::read`](rune_transfer::FileHandle::read), and `js_file()`), and a hit-tested drop
    /// target takes precedence over
    /// focused text-field file paste.
    ///
    /// Works with [`El::accepts_extensions`], [`El::accepts_files`], [`El::on_drop_hover`],
    /// [`El::on_drop_move`], [`El::on_drop_rejected_file_handles`], [`El::on_drop_rejected_hover`],
    /// [`El::on_drop_hover_within`], [`El::on_drop_move_within`], [`El::drop_feedback`], and
    /// [`Tx::drop_point`]. On the web, browsers hide file names until `drop`, so targets with
    /// [`El::accepts_extensions`] optimistically accept during `dragover` and filter by file name
    /// when the drop lands.
    ///
    /// ```
    /// # use rune::{FileHandle, el::el};
    /// # struct App { dropped: Vec<FileHandle>, over: bool }
    /// # let s = App { dropped: Vec::new(), over: false };
    /// el().fill(if s.over { rune::Color::WHITE.alpha(0.1) } else { rune::Color::TRANSPARENT })
    ///     .on_drop_file_handles(|s: &mut App, files, _| s.dropped.extend_from_slice(files))
    ///     .accepts_extensions(&["png", "jpg"])
    ///     .on_drop_hover(|s: &mut App, over, _| s.over = over);
    /// ```
    #[inline] pub fn on_drop_file_handles<S: 'static>(self, f: impl Fn(&mut S, &[rune_transfer::FileHandle], &mut Tx) + 'static) -> Self {
        self.set_on_drop_file_handles_inner(Rc::new(move |s, files, tx| f(downcast::<S>(s), files, tx)))
    }
    /// Take plain text dropped on this element from another app (such as a selection dragged out
    /// of a browser or terminal). The innermost target under the pointer with `on_drop_text`
    /// receives the text, with [`El::on_drop_hover`], [`El::on_drop_move`],
    /// [`El::on_drop_hover_within`], [`El::on_drop_move_within`], [`El::drop_feedback`], and
    /// [`Tx::drop_point`] firing alongside it.
    ///
    /// When a drag carries both files and text, files win for any target that accepts them
    /// (including an element that registers both [`El::on_drop_files`] and `on_drop_text`), so
    /// existing file-drop behaviour stays unchanged. File filters ([`El::accepts_files`],
    /// [`El::accepts_extensions`], [`El::accepts_drag`]) apply to file drags only and do not
    /// block pure text drops.
    ///
    /// Supported on Wayland (toplevel windows and layer-shell overlays), Windows, macOS, and web
    /// (X11 XDND text drops are not wired yet).
    ///
    /// ```
    /// # use rune::el::el;
    /// # struct App { notes: Vec<String>, over: bool }
    /// # let s = App { notes: Vec::new(), over: false };
    /// el().fill(if s.over { rune::Color::WHITE.alpha(0.2) } else { rune::Color::TRANSPARENT })
    ///     .on_drop_text(|s: &mut App, text, _| s.notes.push(text.to_owned()))
    ///     .on_drop_hover(|s: &mut App, over, _| s.over = over);
    /// ```
    #[inline] pub fn on_drop_text<S: 'static>(self, f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        self.set_on_drop_text_inner(Rc::new(move |s, text, tx| f(downcast::<S>(s), text, tx)))
    }
    /// Only the files `accepts` returns true for reach this element's [`El::on_drop_files`]. A
    /// drag carrying none of them passes this element over: the next accepting ancestor takes
    /// the drop and shows the drop hover.
    #[inline] pub fn accepts_files(self, accepts: impl Fn(&std::path::Path) -> bool + 'static) -> Self {
        self.set_accepts_files_inner(Rc::new(accepts))
    }
    /// [`El::accepts_files`] for files with one of these extensions, compared without case.
    pub fn accepts_extensions(self, extensions: &[&str]) -> Self {
        let extensions: Box<[Box<str>]> = extensions
            .iter()
            .map(|e| Box::<str>::from(e.trim_start_matches('.')))
            .collect();
        self.accepts_files(move |path| {
            path.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| extensions.iter().any(|x| x.eq_ignore_ascii_case(e)))
        })
    }
    /// Decide whether this element takes a file drag as a whole, with read access to app state
    /// `&S` and every dragged path together. When `accepts` returns `false`, the whole drag is
    /// refused (passed to the next accepting ancestor, or stopped by [`El::on_drop_rejected`] /
    /// [`El::on_drop_rejected_hover`]). When paired with [`El::accepts_files`] or
    /// [`El::accepts_extensions`], `accepts_drag` runs first over all paths and the per-file
    /// filter partitions what remains.
    ///
    /// ```
    /// # use rune::el::el;
    /// # use std::path::PathBuf;
    /// # struct App { read_only: bool, dir: PathBuf }
    /// el().on_drop_files(|_: &mut App, _, _| {})
    ///     .accepts_drag(|s: &App, paths| !s.read_only && !paths.iter().any(|p| p == &s.dir));
    /// ```
    #[inline] pub fn accepts_drag<S: 'static>(
        self,
        accepts: impl Fn(&S, &[std::path::PathBuf]) -> bool + 'static,
    ) -> Self {
        self.set_accepts_drag_inner(Rc::new(move |s, paths| accepts(downcast_ref::<S>(s), paths)))
    }
    /// Called with `true` when an external drag over the window makes this element the drop target
    /// (the innermost [`El::on_drop_files`], [`El::on_drop_file_handles`], or
    /// [`El::on_drop_text`] under the pointer that accepts it), and with
    /// `false` when the drag moves off it, leaves the window, or drops, or when the element goes
    /// away under the drag. Draw a drop highlight from it. With `true`, [`Tx::drop_point`] says
    /// where the drag came in.
    #[inline] pub fn on_drop_hover<S: 'static>(self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.set_on_drop_hover_inner(cache_drop_hover::<OnDropHover, S, _>(f))
    }
    /// Follow a file drag this element takes ([`El::on_drop_files`]) while it's over it: `f`
    /// hears the drag's point on the element, in the element's own points as
    /// [`El::on_pointer_move_local`] gives them, when it becomes the target and then as the drag
    /// moves, at most once a frame. Draw a drop caret from it, cleared by
    /// [`El::on_drop_hover`]'s `false`, and insert where [`Tx::drop_point`] says on the drop.
    /// Only an element with this asks the window for frames as the drag moves over it, and a
    /// drag the platform gives no position for is never heard here. Scripts move a drag with
    /// further `drag_files` events.
    #[inline] pub fn on_drop_move<S: 'static>(self, f: impl Fn(&mut S, PointerEvent, &mut Tx) + 'static) -> Self {
        self.set_on_drop_move_inner(cache_drop_move::<OnDropMove, S, _>(f))
    }
    /// Hear the files dropped on this element that it doesn't accept ([`El::accepts_files`]),
    /// to say why ("that isn't an export"). With this, or [`El::on_drop_rejected_hover`], the
    /// element stops a drag carrying none of the files it takes instead of passing it to the
    /// target around it, and a drop of only those files comes here. On a drop of some files it
    /// takes and some it doesn't, [`El::on_drop_files`] gets the first and this the rest.
    ///
    /// ```
    /// # use rune::el::el;
    /// # struct App { error: Option<String>, wrong: bool }
    /// el().on_drop_files(|s: &mut App, _, _| s.error = None)
    ///     .accepts_extensions(&["json"])
    ///     .on_drop_rejected(|s: &mut App, files, _| s.error = Some(format!("{} isn't an export", files[0].display())))
    ///     .on_drop_rejected_hover(|s: &mut App, over, _| s.wrong = over);
    /// ```
    #[inline] pub fn on_drop_rejected<S: 'static>(self, f: impl Fn(&mut S, &[std::path::PathBuf], &mut Tx) + 'static) -> Self {
        self.set_on_drop_rejected_inner(Rc::new(move |s, files, tx| f(downcast::<S>(s), files, tx)))
    }
    /// Cross-target counterpart to [`El::on_drop_rejected`] delivering rejected files as
    /// [`FileHandle`](rune_transfer::FileHandle) values on both desktop and web. Stops a drag carrying
    /// none of the files this element accepts instead of passing it to an enclosing target or
    /// focused text field.
    #[inline] pub fn on_drop_rejected_file_handles<S: 'static>(self, f: impl Fn(&mut S, &[rune_transfer::FileHandle], &mut Tx) + 'static) -> Self {
        self.set_on_drop_rejected_handles_inner(Rc::new(move |s, files, tx| f(downcast::<S>(s), files, tx)))
    }
    /// [`El::on_drop_hover`] for a drag this element stops but takes none of (see
    /// [`El::on_drop_rejected`]): `true` when the drag reaches it, `false` when it moves off,
    /// leaves the window or drops, or when the element goes away under it. Draw a "can't drop
    /// here" state from it.
    #[inline] pub fn on_drop_rejected_hover<S: 'static>(self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.set_on_drop_rejected_hover_inner(cache_drop_hover::<OnDropRejectedHover, S, _>(f))
    }
    /// Passively observe when a file drag enters (`true`) or leaves (`false`) this element or
    /// any descendant along the hit path, alongside the innermost drop target without stealing
    /// the drop. Fires innermost first across ancestors (matching DOM `dragenter`/`dragleave`
    /// bubbling), and hears `false` when the drag moves outside the subtree, leaves the window,
    /// drops, or when the element unmounts. With `true`, [`Tx::drop_point`] and
    /// [`Tx::drag_paths`] give the drag's point on this element and the dragged files.
    ///
    /// ```
    /// # use rune::el::el;
    /// # struct App { strip_over: bool }
    /// el().on_drop_hover_within(|s: &mut App, over, _| s.strip_over = over);
    /// ```
    #[inline] pub fn on_drop_hover_within<S: 'static>(self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.set_on_drop_hover_within_inner(cache_drop_hover::<OnDropHoverWithin, S, _>(f))
    }
    /// Passively follow a file drag's position while it moves anywhere over this element or its
    /// descendants, alongside the innermost drop target without stealing the drop. `f` hears the
    /// drag's point in this element's own points (and [`Tx::drop_point`] / [`Tx::drag_paths`]),
    /// at most once a frame, innermost ancestor first. Only an element with this (or
    /// [`El::on_drop_move`]) asks for frames as the drag moves across it; a drag without a
    /// platform position is never heard here.
    ///
    /// ```
    /// # use rune::el::el;
    /// # struct App { drag_x: Option<f32> }
    /// el().on_drop_move_within(|s: &mut App, p, _| s.drag_x = Some(p.x));
    /// ```
    #[inline] pub fn on_drop_move_within<S: 'static>(self, f: impl Fn(&mut S, PointerEvent, &mut Tx) + 'static) -> Self {
        self.set_on_drop_move_within_inner(cache_drop_move::<OnDropMoveWithin, S, _>(f))
    }
    /// Choose the drop operation (`Copy`, `Move`, `Link`, or `None` to refuse) and optional
    /// native [`DropDescription`] while a file drag hovers this element, with read access to app
    /// state `&S` and [`DropInfo`] (dragged paths, local pointer position, modifier keys, and
    /// source-allowed operations).
    ///
    /// Re-runs whenever the drag moves over this element, modifier keys change, or the view
    /// commits. The chosen operation is constrained to [`DropInfo::allowed`] and reported in
    /// [`Tx::drop_operation`] during hover, move, and [`El::on_drop_files`]. Without this (and
    /// without calling [`Tx::set_drop_operation`] from hover/move handlers), accepting targets
    /// default to [`DragOperation::Copy`] when the source allows it.
    ///
    /// ```
    /// # use rune::{DragOperation, DropDescription, DropFeedback, el};
    /// # struct App { folder: String }
    /// el().on_drop_files(|_: &mut App, _, _| {})
    ///     .drop_feedback(|s: &App, info| {
    ///         let Some(op) = info.default_operation() else { return DropFeedback::none() };
    ///         let desc = match op {
    ///             DragOperation::Move => DropDescription::move_to(&s.folder),
    ///             DragOperation::Link => DropDescription::link_in(&s.folder),
    ///             _ => DropDescription::copy_to(&s.folder),
    ///         };
    ///         DropFeedback::from(op).description(desc)
    ///     });
    /// ```
    #[inline] pub fn drop_feedback<S: 'static>(
        self,
        feedback: impl Fn(&S, &DropInfo<'_>) -> DropFeedback + 'static,
    ) -> Self {
        self.set_drop_feedback_inner(Rc::new(move |s, info| feedback(downcast_ref::<S>(s), info)))
    }
}

impl Tx {
    /// In [`El::on_drop_files`], [`El::on_drop_rejected`], [`El::on_drop_move`],
    /// [`El::on_drop_move_within`], and [`El::on_drop_hover`] / [`El::on_drop_rejected_hover`] /
    /// [`El::on_drop_hover_within`]'s `true`: where the file drag is on the element, in its own
    /// points (`x`, `y`, following its scroll and transforms) and in the window's. `None` when
    /// the platform gave no position and in every other handler.
    pub fn drop_point(&self) -> Option<PointerEvent> { self.drop_point.as_deref().copied() }

    /// In [`El::on_drop_files`], [`El::on_drop_rejected`], [`El::on_drop_move`],
    /// [`El::on_drop_move_within`], and [`El::on_drop_hover`] / [`El::on_drop_rejected_hover`] /
    /// [`El::on_drop_hover_within`]'s `true`: all paths carried by the active file drag. `None`
    /// when a hover ends (`false`) and in every other handler.
    ///
    /// ```
    /// # use rune::el::el;
    /// # struct App { count: usize }
    /// el().on_drop_hover(|s: &mut App, over, tx| {
    ///     s.count = if over { tx.drag_paths().map_or(0, |p| p.len()) } else { 0 };
    /// });
    /// ```
    pub fn drag_paths(&self) -> Option<&[std::path::PathBuf]> { self.drag_paths.as_deref() }

    /// In [`App::on_file_drag`](crate::App::on_file_drag) (`true`), [`El::on_drop_files`],
    /// [`El::on_drop_rejected`], [`El::on_drop_move`], [`El::on_drop_move_within`], and `true`
    /// calls of [`El::on_drop_hover`] / [`El::on_drop_rejected_hover`] /
    /// [`El::on_drop_hover_within`]: the monotonic [`FileDragId`] of the active file drag. `None`
    /// when a hover or window drag ends (`false`) and in every other handler.
    pub fn drag_id(&self) -> Option<FileDragId> { self.drag_id }

    /// In file-drop callbacks (`on_drop_files`, `on_drop_rejected`, `on_drop_move`,
    /// `on_drop_move_within`, and `true` calls of `on_drop_hover` / `on_drop_rejected_hover` /
    /// `on_drop_hover_within`): the modifier keys held during the OS drag (such as `Shift` to
    /// move or `Ctrl` to copy on Windows). Defaults to empty elsewhere.
    pub fn drag_mods(&self) -> crate::Mods { self.drag_mods }

    /// In file-drop callbacks: the set of [`DragOperation`]s allowed by the drag source
    /// (`Copy`, `Move`, `Link`). Defaults to empty outside file-drop callbacks.
    pub fn drag_operations(&self) -> DragOperations { self.drag_operations }

    /// In file-drop callbacks: the chosen [`DragOperation`] for the active drag or completed drop
    /// (for example `Some(DragOperation::Move)` when Shift-dropping onto a target that accepts
    /// moves). `None` when no operation is selected or outside file-drop callbacks.
    pub fn drop_operation(&self) -> Option<DragOperation> { self.drop_operation }

    /// In [`El::on_drop_hover`] (`true`), [`El::on_drop_move`], or
    /// [`El::on_drop_rejected_hover`] (`true`): set the [`DragOperation`] this target offers
    /// to the OS (`Copy`, `Move`, `Link`, or `None` to refuse the drop). Constrained to
    /// [`Tx::drag_operations`] and cleared when the drag leaves this target.
    pub fn set_drop_operation(&mut self, operation: Option<DragOperation>) {
        self.cold_mut().drop_op_set = Some(operation);
    }

    /// In [`El::on_drop_hover`] (`true`), [`El::on_drop_move`], or
    /// [`El::on_drop_rejected_hover`] (`true`): set or clear the native [`DropDescription`]
    /// shown beneath the drag image on Windows (for example `"Copy to Documents"`). Cleared
    /// automatically when the drag leaves this target.
    pub fn set_drop_description(&mut self, description: Option<DropDescription>) {
        self.cold_mut().drop_desc_set = Some(description);
    }

    /// Completes or cancels a pending [`DragOperation::Ask`] file drop identified by `id` (from
    /// [`Tx::drag_id`] inside [`El::on_drop_files`]).
    ///
    /// On Wayland v3+, when a target accepts [`DragOperation::Ask`] and the compositor selects
    /// `Ask` on drop, the `wl_data_offer` stays alive after `on_drop_files` returns so the app
    /// can show an in-window Move/Copy/Cancel menu. Call `finish_drop` with
    /// `Some(DragOperation::Copy)` or `Some(DragOperation::Move)` to commit that final action
    /// (`wl_data_offer.set_actions` + `finish` + `destroy`), or `None` to cancel (`destroy`
    /// without `finish`). Unresolved offers are cancelled automatically on window close or when
    /// the next drag enters. Calling this for a non-`Ask` drop or a stale `id` is a no-op.
    pub fn finish_drop(&mut self, id: FileDragId, operation: Option<DragOperation>) {
        self.cold_mut().drop_finishes.push((id, operation));
    }
}

#[cfg(target_os = "macos")]
impl Default for DropSpec {
    fn default() -> Self {
        crate::el::used::mark_tiff_to_png();
        Self {
            on_drop: None,
            on_drop_handles: None,
            on_drop_text: None,
            accepts: None,
            accepts_drag: None,
            feedback: None,
            on_hover: None,
            on_reject: None,
            on_reject_handles: None,
            on_reject_hover: None,
            on_move: None,
            on_hover_within: None,
            on_move_within: None,
        }
    }
}

#[inline] fn cache_drop_hover<Tag: 'static, S: 'static, F: Fn(&mut S, bool, &mut Tx) + 'static>(f: F) -> DropHoverFn {
    <DropHoverFn as CachedHandler>::get_or_init::<Tag, S, F>(f, |f| -> DropHoverFn { Rc::new(move |s, over, tx| f(downcast::<S>(s), over, tx)) })
}
#[inline] fn cache_drop_move<Tag: 'static, S: 'static, F: Fn(&mut S, PointerEvent, &mut Tx) + 'static>(f: F) -> DropMoveFn {
    <DropMoveFn as CachedHandler>::get_or_init::<Tag, S, F>(f, |f| -> DropMoveFn { Rc::new(move |s, p, tx| f(downcast::<S>(s), p, tx)) })
}
struct OnDropHover;
struct OnDropMove;
struct OnDropRejectedHover;
struct OnDropHoverWithin;
struct OnDropMoveWithin;
