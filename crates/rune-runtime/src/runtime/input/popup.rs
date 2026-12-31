use super::*;
use crate::popup_menu::{PopupAnchor, PopupMenu, PopupMenuError, Request, Show};
use std::collections::VecDeque;

#[doc(hidden)] pub struct QueuedPopup {
    request: Request,
    offscreen: bool,
}

/// The pop-up menus asked for (`Tx::popup_menu`) and not yet answered, oldest first. Menus show
/// one at a time, so only the first can be open, and an open one is always the first.
#[doc(hidden)] pub enum Popups {
    /// None is open: the first, if any, waits for the host to open it.
    Queued(VecDeque<QueuedPopup>),
    /// `open` is showing (or couldn't, and waits for its `None`); `next` wait behind it.
    Showing { open: Box<Request>, next: VecDeque<QueuedPopup> },
}

impl Default for Popups {
    fn default() -> Self { Popups::Queued(VecDeque::new()) }
}

impl Popups {
    #[doc(hidden)] pub fn front(&self) -> Option<&Request> {
        match self {
            Popups::Queued(queue) => queue.front().map(|e| &e.request),
            Popups::Showing { open, .. } => Some(open.as_ref()),
        }
    }
    #[doc(hidden)] pub fn push_back(&mut self, request: Request) {
        let entry = QueuedPopup { request, offscreen: crate::compose::offscreen_dialogs_suppressed() };
        match self {
            Popups::Queued(queue) | Popups::Showing { next: queue, .. } => queue.push_back(entry),
        }
    }
    #[doc(hidden)] pub fn extend(&mut self, requests: impl IntoIterator<Item = Request>) {
        for r in requests { self.push_back(r); }
    }
    #[doc(hidden)] pub fn len(&self) -> usize {
        match self {
            Popups::Queued(queue) => queue.len(),
            Popups::Showing { next, .. } => next.len() + 1,
        }
    }
    #[doc(hidden)] pub fn is_empty(&self) -> bool { self.len() == 0 }
    /// The first is showing.
    #[doc(hidden)] pub fn is_open(&self) -> bool { matches!(self, Popups::Showing { .. }) }

    /// Drops the front pop-up if it is a text menu (`text_menu == true`), whether queued or open.
    #[doc(hidden)] pub fn dismiss_front_text_menu(&mut self) -> bool {
        if !self.front().is_some_and(|r| r.text_menu) {
            return false;
        }
        let _ = self.answer_first();
        true
    }

    /// The host opens the first: it shows from now until it's answered.
    fn open_first(&mut self) -> Option<&Request> {
        if let Popups::Queued(queue) = self {
            let open = queue.pop_front()?.request;
            *self = Popups::Showing { open: Box::new(open), next: std::mem::take(queue) };
        }
        self.front()
    }

    /// The first is answered: it leaves, and the next waits for the host to open it.
    fn answer_first(&mut self) -> Option<Request> {
        match std::mem::take(self) {
            Popups::Queued(mut queue) => {
                let first = queue.pop_front().map(|e| e.request);
                *self = Popups::Queued(queue);
                first
            }
            Popups::Showing { open, next } => {
                *self = Popups::Queued(next);
                Some(*open)
            }
        }
    }

    /// Whether the front queued request originated from an offscreen turn.
    #[doc(hidden)] pub fn front_is_offscreen(&self) -> bool {
        match self {
            Popups::Queued(queue) => queue.front().is_some_and(|e| e.offscreen),
            Popups::Showing { .. } => false,
        }
    }

    /// Removes the first queued (not currently showing) request originating from an offscreen turn.
    fn take_offscreen(&mut self) -> Option<Request> {
        let queue = match self {
            Popups::Queued(queue) | Popups::Showing { next: queue, .. } => queue,
        };
        let pos = queue.iter().position(|e| e.offscreen)?;
        queue.remove(pos).map(|e| e.request)
    }

    #[doc(hidden)] pub fn drop_remaining_offscreen(&mut self) {
        match self {
            Popups::Queued(queue) | Popups::Showing { next: queue, .. } => queue.retain(|e| !e.offscreen),
        }
    }
}

impl RuntimeCore {
    /// The pop-up menu showing, or the next to show, from [`Tx::popup_menu`].
    #[doc(hidden)] pub fn popup_menu(&self) -> Option<&PopupMenu> { self.host.popups.front().map(|r| &r.menu) }

    /// Whether this host serves text menus natively (`host.text_menus`) and the front queued or
    /// open pop-up is a text menu (a text field's menu or selectable text's Copy menu).
    #[doc(hidden)] pub fn front_is_text_menu(&self) -> bool {
        self.host.text_menus && self.host.popups.front().is_some_and(|r| r.text_menu)
    }

    /// Whether the front queued or open pop-up is marked `Request::text_menu`, regardless of
    /// whether `host.text_menus` is enabled (used by the web host to place touch text menus).
    #[doc(hidden)] pub fn front_popup_is_text_menu(&self) -> bool {
        self.host.popups.front().is_some_and(|r| r.text_menu)
    }

    /// Dismisses the front text menu (queued or open) without invoking a pick, used when a touch
    /// hold transitions into selection dragging or a web selection handle grab begins.
    #[doc(hidden)] pub fn dismiss_front_text_menu(&mut self) -> bool {
        if !self.host.popups.dismiss_front_text_menu() {
            return false;
        }
        self.clear_popup_fallback();
        true
    }

    /// Takes the next queued text menu for a host with `host.text_menus`, marking it open.
    /// Returns `None` when no text menu is waiting or one is already open.
    #[cfg_attr(not(any(target_os = "android", target_os = "ios", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn take_text_menu(&mut self) -> Option<Show> {
        if !self.host.text_menus || self.host.popups.is_open() {
            return None;
        }
        if !self.host.popups.front().is_some_and(|r| r.text_menu) {
            return None;
        }
        self.take_popup().flatten()
    }

    /// Cancels non-text pop-ups queued at the front of `self.host.popups` while leaving any
    /// text menu intact when `self.host.text_menus` is enabled.
    #[cfg_attr(not(any(target_vendor = "apple", target_os = "android", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn cancel_non_text_popups(&mut self, app: &mut dyn AppDriver) {
        if !self.host.text_menus {
            self.cancel_popups(app);
            return;
        }
        self.clear_popup_fallback();
        for _ in 0..64 {
            if self.front_is_text_menu() || self.host.popups.is_empty() {
                return;
            }
            if self.resolve_popup(app, None).is_err() {
                return;
            }
        }
    }

    /// Answers the pop-up menu showing (or next to show) as if the user picked `picked`, or
    /// dismissed it with `None`. Its callback runs now and the next frame commits it, as for
    /// [`Runtime::update`]. For tests and headless drivers; native menus answer themselves.
    #[doc(hidden)] pub fn resolve_popup(&mut self, app: &mut dyn AppDriver, picked: Option<&str>) -> Result<(), PopupMenuError> {
        let mut one = self.transaction(app);
        self.resolve_popup_into(app, picked, &mut one)?;
        self.latch_requests(app, &mut one);
        merge(&mut self.frame.pending, one);
        Ok(())
    }

    /// Like [`Self::resolve_popup`], latching the pick callback's effects into `out_tx` so an
    /// in-frame caller (such as the in-window fallback hook) keeps them in the current commit.
    #[doc(hidden)] pub fn resolve_popup_into(&mut self, app: &mut dyn AppDriver, picked: Option<&str>, out_tx: &mut Tx) -> Result<(), PopupMenuError> {
        let request = self.host.popups.front().ok_or(PopupMenuError::NotOpen)?;
        if let Some(id) = picked {
            let item = request.menu.find(id).ok_or_else(|| PopupMenuError::UnknownItem(id.into()))?;
            if !item.enabled { return Err(PopupMenuError::Disabled(id.into())); }
        }
        let Some(request) = self.host.popups.answer_first() else { return Err(PopupMenuError::NotOpen) };
        self.clear_popup_fallback();
        match picked {
            Some(id) => self.trace_event(format_args!("popup-menu:pick:{id}")),
            None => self.trace_event("popup-menu:cancel"),
        }
        let mut one = self.transaction(app);
        let field_local = request.field.as_ref().is_some_and(|f| self.path_local_only(f.path()));
        if let (Some(field), Some(id)) = (request.field, picked) {
            self.field_menu_pick(app, *field, id, &mut one);
        }
        (request.on_pick)(app.states(), picked, &mut one);
        let local_only = one.stays_local() || field_local;
        merge(out_tx, one);
        self.commit.dirty = true;
        self.commit.note_state_mutated();
        if !local_only {
            app.notify_state_changed();
        }
        Ok(())
    }

    /// The next menu for the shell to open, marked open. `Some(None)` is a request that can't
    /// open (its anchor element is gone, or its ids repeat): answer it with `None`. Nothing while
    /// a menu is open, so menus show one at a time.
    #[doc(hidden)] pub fn take_popup(&mut self) -> Option<Option<Show>> {
        if self.host.popups.is_open() || self.host.popups.front_is_offscreen() { return None; }
        let rect = match &self.host.popups.front()?.anchor {
            PopupAnchor::Key(key) => self.anchor_rect(key).ok_or_else(|| format!("no element keyed {key:?} to anchor to")),
            &PopupAnchor::Point(x, y) => Ok([x, y, 0.0, 0.0]),
        };
        // The host places it in window points: the view's times its zoom.
        let rect = rect.map(|r| self.to_window(r));
        let request = self.host.popups.open_first()?;
        match request.validate().and(rect) {
            Ok(rect) => {
                let show = Show::new(request.menu.clone(), &request.anchor, rect);
                self.trace_event("popup-menu:open");
                // Asked for outside a frame (an update): the next frame drops the hover.
                if self.release_pointer_for_popup() { self.commit.dirty = true; }
                Some(Some(show))
            }
            Err(problem) => {
                eprintln!("rune: pop-up menu: {problem}");
                Some(None)
            }
        }
    }

    /// The next menu anchors to an element and the runtime has changes the next frame commits
    /// (a pick that asked for another menu over what it mounted): open it after that frame.
    #[doc(hidden)] pub fn popup_waits_for_layout(&self) -> bool {
        !self.host.popups.is_open() && (self.commit.dirty || self.commit.relayout)
            && self.host.popups.front().is_some_and(|r| matches!(r.anchor, PopupAnchor::Key(_)))
    }

    /// A menu is about to take the mouse: press, capture and hover end now, as if the pointer
    /// left, rather than when it next moves. True when that changed anything.
    ///
    /// When the active touch already entered `Mode::Menu` (for example a long press that opened
    /// this very menu), keep the contact alive so lifting it suppresses activation without a tap
    /// and dragging can still widen a text selection into `Mode::SelectDrag`. Native host text
    /// menus (iOS `UIEditMenuInteraction`, Android floating `ActionMode`) are non-modal overlays
    /// that do not grab the pointer, so outside a long-press they leave in-flight touches, held
    /// presses, raw/arena gestures, and multi-tap press runs intact.
    #[doc(hidden)] pub fn release_pointer_for_popup(&mut self) -> bool {
        if self.host.popups.is_empty() || (self.pointer.pos.is_none() && !self.pointer_captured()) {
            return false;
        }
        if self.front_is_text_menu() && !self.touch_in_menu() {
            return false;
        }
        if self.touch_in_menu() {
            self.cancel_raw_touches();
            self.cancel_gesture_arena();
            self.cancel_pointer_keep_raw_touches();
        } else {
            self.cancel_pointer();
        }
        true
    }

    fn refuse_one_offscreen_popup(&mut self, app: &mut dyn AppDriver) -> bool {
        let Some(request) = self.host.popups.take_offscreen() else { return false };
        self.trace_event("popup-menu:cancel");
        self.run_offscreen_refusal_callback(app, |_, app, one| {
            (request.on_pick)(app.states(), None, one);
        });
        true
    }

    /// Answers every queued pop-up menu requested during an offscreen turn with `None`, while
    /// preserving any user pop-up that is already showing or waiting for layout.
    #[doc(hidden)] pub fn refuse_offscreen_popups(&mut self, app: &mut dyn AppDriver, remaining: &mut usize) -> bool {
        let mut refused = false;
        while *remaining > 0 {
            if !self.refuse_one_offscreen_popup(app) { return refused; }
            refused = true;
            *remaining -= 1;
        }
        if self.host.popups.take_offscreen().is_some() {
            eprintln!("rune: offscreen pop-up menu callbacks kept asking for menus; dropping remaining");
            self.host.popups.drop_remaining_offscreen();
        }
        refused
    }

    /// Answers every waiting menu with `None`, as its window goes away. A callback that asks
    /// for another menu is answered too, up to a bound against one that always asks again.
    #[doc(hidden)] pub fn cancel_popups(&mut self, app: &mut dyn AppDriver) {
        self.clear_popup_fallback();
        for _ in 0..64 {
            if self.host.popups.front_is_offscreen() {
                if !self.refuse_one_offscreen_popup(app) { return; }
                continue;
            }
            if self.resolve_popup(app, None).is_err() { return; }
        }
        eprintln!("rune: pop-up menu callbacks kept asking for menus while their window went away; dropping {}", self.host.popups.len());
        self.host.popups = Popups::default();
    }

    /// A headless run's stand-in for the window's menu: the next menu opens and waits for
    /// [`Runtime::resolve_popup`], and one that can't open answers `None` now.
    #[doc(hidden)] pub fn open_popup_headless(&mut self, app: &mut dyn AppDriver) {
        while let Some(None) = self.take_popup() {
            self.resolve_popup(app, None).ok();
        }
    }

    /// Drawn rect of the element a menu anchors to, matched as [`Runtime::find`] matches.
    #[doc(hidden)] pub fn anchor_rect(&self, key: &str) -> Option<[f32; 4]> {
        let i = self.live_named(None, key)?;
        self.paint.drawn.get(i).copied().filter(|r| r[2] > 0.0 || r[3] > 0.0).map(|r| self.offset_xywh_for_presented(i, r))
    }

    #[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn popup_json(&self) -> Option<rune_json::Value> {
        let request = self.host.popups.front()?;
        let mut v = request.menu.to_json();
        v["open"] = self.host.popups.is_open().into();
        v["anchor"] = match &request.anchor {
            PopupAnchor::Key(key) => rune_json::json!({ "key": key }),
            PopupAnchor::Point(x, y) => rune_json::json!({ "x": x, "y": y }),
        };
        v["queued"] = (self.host.popups.len() - 1).into();
        Some(v)
    }
}
