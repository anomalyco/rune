//! Bounded semantic action channel and public [`PopupContext`] runtime state for interactive
//! [`PopupHost`](super::PopupHost) surfaces.
//!
//! Because [`PopupHost`](super::PopupHost) is non-generic and can host heterogeneous popups at
//! once, popup subtrees do not run against the parent window's `App` state type. Interactive
//! elements avoid state-downcast panics in three ways:
//!
//! 1. State-independent handlers built via [`PopupActionSender`] (`on_press`, `on_press_dismiss`,
//!    `on_press_with`, `dismiss_handler`, backed by [`TxHandler::any`]).
//! 2. Typed handlers targeting the public [`PopupContext`] state used by `open_with`,
//!    `open_interactive`, `set_content`, and `set_content_builder`.
//! 3. Typed per-popup state `S` via `PopupHost::open_stateful` (with checked, non-panicking
//!    `PopupHost::update_popup_state`).
//! 4. Borrowing the parent app's own state instance `S` directly via `PopupHost::open_shared`
//!    paired with `App::popup_host` (or `PopupHost::poll_shared`).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use crate::{El, Tx, TxHandler};

use super::types::{PopupAnchorRect, PopupId};

/// Maximum queued semantic actions retained per [`PopupHost`](super::PopupHost) before the oldest
/// entry is dropped to keep memory strictly bounded.
pub const MAX_ACTIONS_PER_HOST: usize = 256;

/// Semantic action emitted by an interactive popup's retained `El` subtree and drained on the UI
/// thread via [`PopupHost::drain_actions`](super::PopupHost::drain_actions).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PopupAction {
    popup_id: PopupId,
    id: String,
    payload: Option<String>,
}

impl PopupAction {
    /// Creates an action with identifier `id` emitted from `popup_id`.
    pub fn new(popup_id: PopupId, id: impl Into<String>) -> Self {
        Self {
            popup_id,
            id: id.into(),
            payload: None,
        }
    }

    /// Creates an action carrying an optional UTF-8 string `payload`.
    pub fn with_payload(
        popup_id: PopupId,
        id: impl Into<String>,
        payload: impl Into<String>,
    ) -> Self {
        Self {
            popup_id,
            id: id.into(),
            payload: Some(payload.into()),
        }
    }

    /// Popup that emitted this action.
    pub const fn popup_id(&self) -> PopupId {
        self.popup_id
    }

    /// Action identifier supplied by the popup element (for example `"copy"` or `"open-submenu"`).
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Optional action payload supplied via [`PopupActionSender::emit_with`] or
    /// [`PopupActionSender::on_press_with`].
    pub fn payload(&self) -> Option<&str> {
        self.payload.as_deref()
    }
}

/// Shared, UI-thread-only bounded FIFO queue owned lazily by [`PopupHost`](super::PopupHost).
#[derive(Clone, Default)]
#[doc(hidden)] pub struct PopupActionQueue {
    items: Rc<RefCell<VecDeque<PopupAction>>>,
}

impl PopupActionQueue {
    #[doc(hidden)] pub fn push(&self, action: PopupAction) {
        let mut q = self.items.borrow_mut();
        if q.len() >= MAX_ACTIONS_PER_HOST {
            let _ = q.pop_front();
        }
        q.push_back(action);
    }

    #[doc(hidden)] pub fn drain(&self) -> Vec<PopupAction> {
        let mut q = self.items.borrow_mut();
        if q.is_empty() {
            return Vec::new();
        }
        let out: Vec<PopupAction> = q.drain(..).collect();
        if q.capacity() > 64 {
            q.shrink_to(16);
        }
        out
    }

    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.items.borrow().is_empty()
    }

    #[doc(hidden)] pub fn sender(&self, popup_id: PopupId) -> PopupActionSender {
        PopupActionSender {
            popup_id,
            queue: self.clone(),
        }
    }
}

/// Cheaply cloneable UI-thread sender binding a single popup to its owning
/// [`PopupHost`](super::PopupHost)'s bounded action queue.
///
/// Handler builders (`on_press`, `on_press_dismiss`, `on_press_with`, `dismiss_handler`) wrap
/// [`TxHandler::any`], so they never downcast runtime state and cannot panic on state-type
/// mismatches regardless of whether the popup was opened with `open_with`, `open_interactive`,
/// `open_stateful`, or `set_content`.
#[derive(Clone)]
pub struct PopupActionSender {
    popup_id: PopupId,
    queue: PopupActionQueue,
}

impl std::fmt::Debug for PopupActionSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PopupActionSender")
            .field("popup_id", &self.popup_id)
            .finish_non_exhaustive()
    }
}

impl PopupActionSender {
    /// Popup id stamped onto every [`PopupAction`] emitted by this sender.
    pub const fn popup_id(&self) -> PopupId {
        self.popup_id
    }

    /// Enqueues a [`PopupAction`] with identifier `id`.
    pub fn emit(&self, id: impl Into<String>) {
        self.queue.push(PopupAction::new(self.popup_id, id));
    }

    /// Enqueues a [`PopupAction`] with identifier `id` and `payload`.
    pub fn emit_with(&self, id: impl Into<String>, payload: impl Into<String>) {
        self.queue
            .push(PopupAction::with_payload(self.popup_id, id, payload));
    }

    /// Enqueues `id` (stamped with `self.popup_id()`) and calls `tx.close_window()`, which
    /// dismisses whichever popup runtime executes the handler once the current input step finishes.
    pub fn emit_and_dismiss(&self, id: impl Into<String>, tx: &mut Tx) {
        self.emit(id);
        tx.close_window();
    }

    /// Builds a state-independent [`TxHandler`] that emits `id` when invoked (for example via
    /// [`El::on_press`]).
    pub fn on_press(&self, id: impl Into<String>) -> TxHandler {
        let sender = self.clone();
        let action_id: Rc<str> = Rc::from(id.into());
        TxHandler::any(move |_| {
            sender.emit(action_id.as_ref());
        })
    }

    /// Builds a state-independent [`TxHandler`] that emits `id` (stamped with `self.popup_id()`)
    /// and dismisses whichever popup runtime executes the handler via `tx.close_window()`.
    pub fn on_press_dismiss(&self, id: impl Into<String>) -> TxHandler {
        let sender = self.clone();
        let action_id: Rc<str> = Rc::from(id.into());
        TxHandler::any(move |tx| {
            sender.emit_and_dismiss(action_id.as_ref(), tx);
        })
    }

    /// Builds a state-independent [`TxHandler`] that emits `(id, payload)` when invoked.
    pub fn on_press_with(&self, id: impl Into<String>, payload: impl Into<String>) -> TxHandler {
        let sender = self.clone();
        let action_id: Rc<str> = Rc::from(id.into());
        let data: Rc<str> = Rc::from(payload.into());
        TxHandler::any(move |_| {
            sender.emit_with(action_id.as_ref(), data.as_ref());
        })
    }

    /// Builds a state-independent [`TxHandler`] that emits `(id, payload)` (stamped with
    /// `self.popup_id()`) and dismisses whichever popup runtime executes the handler via
    /// `tx.close_window()`.
    pub fn on_press_with_dismiss(
        &self,
        id: impl Into<String>,
        payload: impl Into<String>,
    ) -> TxHandler {
        let sender = self.clone();
        let action_id: Rc<str> = Rc::from(id.into());
        let data: Rc<str> = Rc::from(payload.into());
        TxHandler::any(move |tx| {
            sender.emit_with(action_id.as_ref(), data.as_ref());
            tx.close_window();
        })
    }

    /// Builds a state-independent [`TxHandler`] that dismisses whichever popup runtime executes
    /// the handler via `tx.close_window()`, without emitting an action.
    pub fn dismiss_handler(&self) -> TxHandler {
        TxHandler::any(|tx| tx.close_window())
    }
}

/// View builder receiving `(configured_rect, scale_factor)`.
#[doc(hidden)] pub type PopupBuilder = Box<dyn FnMut(PopupAnchorRect, f32) -> El>;

/// Interactive view builder receiving `&PopupContext` (rect, scale, popup id, and action sender).
#[doc(hidden)] pub type InteractivePopupBuilder = Box<dyn FnMut(&PopupContext) -> El>;

#[doc(hidden)] pub enum ContentSource {
    Empty,
    Static(El),
    Builder(RefCell<PopupBuilder>),
    Interactive(RefCell<InteractivePopupBuilder>),
}

/// Public runtime state type for popups opened with
/// [`PopupHost::open_with`](super::PopupHost::open_with),
/// [`PopupHost::open_interactive`](super::PopupHost::open_interactive),
/// [`PopupHost::set_content`](super::PopupHost::set_content), or
/// [`PopupHost::set_content_builder`](super::PopupHost::set_content_builder).
///
/// Exposing `PopupContext` eliminates the private-state `downcast` panic trap: handlers on popup
/// subtrees can take `&mut PopupContext` directly (for example `.on_press(|p: &mut PopupContext|
/// p.emit("copy"))` or `.on_key(|p: &mut PopupContext, ev, tx| ...)`), or use zero-downcast
/// [`PopupActionSender`] handlers (`ctx.sender().on_press_dismiss("copy")`). For rich local widget
/// state `S`, prefer [`PopupHost::open_stateful`](super::PopupHost::open_stateful).
pub struct PopupContext {
    #[doc(hidden)] pub rect: PopupAnchorRect,
    #[doc(hidden)] pub scale_factor: f32,
    #[doc(hidden)] pub sender: PopupActionSender,
    #[doc(hidden)] pub source: ContentSource,
}

impl std::fmt::Debug for PopupContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PopupContext")
            .field("popup_id", &self.sender.popup_id())
            .field("rect", &self.rect)
            .field("scale_factor", &self.scale_factor)
            .finish_non_exhaustive()
    }
}

impl PopupContext {
    /// Owning popup's identifier.
    pub const fn popup_id(&self) -> PopupId {
        self.sender.popup_id()
    }

    /// Latest configured popup rectangle in immediate-parent logical points (for root popups,
    /// window points including any Rune-drawn title bar; see
    /// [`PopupPlacement`](super::PopupPlacement)).
    pub const fn rect(&self) -> PopupAnchorRect {
        self.rect
    }

    /// Authoritative logical-to-physical HiDPI scale factor active for this popup.
    pub const fn scale_factor(&self) -> f32 {
        self.scale_factor
    }

    /// Clones a [`PopupActionSender`] bound to this popup and its owning
    /// [`PopupHost`](super::PopupHost).
    pub fn sender(&self) -> PopupActionSender {
        self.sender.clone()
    }

    /// Enqueues a semantic [`PopupAction`] with identifier `id`.
    pub fn emit(&self, id: impl Into<String>) {
        self.sender.emit(id);
    }

    /// Enqueues a semantic [`PopupAction`] with identifier `id` and `payload`.
    pub fn emit_with(&self, id: impl Into<String>, payload: impl Into<String>) {
        self.sender.emit_with(id, payload);
    }

    /// Enqueues `id` and requests programmatic dismissal of this popup.
    pub fn emit_and_dismiss(&self, id: impl Into<String>, tx: &mut Tx) {
        self.sender.emit_and_dismiss(id, tx);
    }
}
