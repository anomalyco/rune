//! `Tx`'s held-press repeat: a drag handler hears a press it holds still again, as AppKit
//! repeats a held scroll bar track or stepper.

use std::time::Duration;

use crate::Tx;

/// Whether the mouse press that started a gesture brought an inactive window to the front
/// ([`Tx::press_activation`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PressActivation {
    /// The window was already in front.
    Ordinary,
    /// This press brought the window forward.
    Activating,
    /// The window took focus just before this press, and the platform does not say whether this
    /// press gave it.
    Unknown,
}

impl Tx {
    /// Whether any mouse button is held down anywhere in the window, matching
    /// [`PointerEvent::pressing`](crate::PointerEvent::pressing). In
    /// [`El::on_link_hover`](crate::El::on_link_hover) (and `rune_kit::Markdown::on_link_hover`),
    /// reflects whether a button was held when the link hover transition occurred, so a hover
    /// card can stay out of the way while the user drags or selects text.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Link, Runtime, col, text};
    /// # #[derive(Default)] struct S { seen: Vec<(Option<String>, bool)> }
    /// # fn view(_: &S, _: &mut Cx<S>) -> El {
    /// col().size(240.0, 80.0).child(
    ///     text("Open the docs")
    ///         .selectable(true)
    ///         .link(Link::new(9..13, "docs"))
    ///         .on_link_hover(|s: &mut S, id, _, tx| {
    ///             s.seen.push((id.map(str::to_owned), tx.pressing()));
    ///         }),
    /// )
    /// # }
    /// # let mut rt = Runtime::new(S::default(), view, (240.0, 80.0), Env::new(true, 1.0));
    /// # rt.frame(0.0);
    /// # let (x, y) = rt.find("docs").unwrap();
    /// # rt.pointer_down(2.0, y);
    /// # rt.pointer_move(x, y);
    /// # rt.frame(0.0);
    /// # assert_eq!(rt.state.seen, [(Some("docs".into()), true)]);
    /// ```
    pub fn pressing(&self) -> bool { self.pressing }

    /// Whether this [`El::on_press`](crate::El::on_press),
    /// [`El::on_background_press`](crate::El::on_background_press),
    /// [`El::on_double_press`](crate::El::on_double_press),
    /// [`El::on_press_with`](crate::El::on_press_with),
    /// [`El::on_link`](crate::El::on_link), or
    /// [`El::on_link_secondary`](crate::El::on_link_secondary) came from a touch tap (or touch
    /// long-press for secondary link menus). A mouse click, keyboard activation, or
    /// assistive-technology action returns `false`, including on touch-capable hosts.
    pub fn touch_tap(&self) -> bool { self.touch_tap }

    /// In [`El::on_press`](crate::El::on_press),
    /// [`El::on_background_press`](crate::El::on_background_press),
    /// [`El::on_double_press`](crate::El::on_double_press),
    /// [`El::on_middle_press`](crate::El::on_middle_press),
    /// [`El::on_press_with`](crate::El::on_press_with),
    /// [`El::on_link`](crate::El::on_link), and
    /// [`El::on_link_secondary`](crate::El::on_link_secondary): where the pointer (mouse or touch)
    /// activated the element or link, in the element's own layout points (`x`, `y`, following
    /// scroll and transforms) and in window points (`window_x`, `window_y`). `None` for
    /// keyboard activation, assistive-technology Invoke or `ShowContextMenu`, and outside press
    /// handlers.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, PointerEvent, Runtime, Tx, col, el};
    /// # #[derive(Default)] struct S { last: Option<PointerEvent> }
    /// # fn view(_: &S, _: &mut Cx<S>) -> El {
    /// col().size(200.0, 100.0).child(
    ///     el().key("btn").size(100.0, 40.0).on_press(|s: &mut S, tx: &mut Tx| {
    ///         s.last = tx.press_point();
    ///     }),
    /// )
    /// # }
    /// # let mut rt = Runtime::new(S::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    /// # rt.frame(0.0);
    /// # rt.pointer_down(30.0, 15.0);
    /// # rt.pointer_up(30.0, 15.0);
    /// # rt.frame(0.0);
    /// # let p = rt.state.last.unwrap();
    /// # assert_eq!((p.x, p.y, p.window_x, p.window_y), (30.0, 15.0, 30.0, 15.0));
    /// ```
    pub fn press_point(&self) -> Option<crate::PointerEvent> { self.press_point.as_deref().copied() }

    /// In [`El::on_press`](crate::El::on_press),
    /// [`El::on_background_press`](crate::El::on_background_press),
    /// [`El::on_double_press`](crate::El::on_double_press),
    /// [`El::on_middle_press`](crate::El::on_middle_press),
    /// [`El::on_press_with`](crate::El::on_press_with),
    /// [`El::on_secondary_press`](crate::El::on_secondary_press),
    /// [`El::on_link`](crate::El::on_link),
    /// [`El::on_link_secondary`](crate::El::on_link_secondary), and
    /// [`El::press_on_down`](crate::El::press_on_down): the 1-based consecutive pointer press count
    /// in the current multi-click run (matching [`Drag::clicks`](crate::Drag::clicks) and counted
    /// against [`Self::double_click_interval`]). Returns `0` for keyboard activation,
    /// assistive-technology actions, and outside press handlers.
    pub fn press_clicks(&self) -> u32 { self.press_clicks }

    /// The double-click interval (seconds) Rune uses to count consecutive presses
    /// ([`Self::press_clicks`], [`Drag::clicks`](crate::Drag::clicks)) and trigger
    /// [`El::on_double_press`](crate::El::on_double_press), matching
    /// [`Cx::double_click_interval`](crate::Cx::double_click_interval): the OS setting on macOS
    /// (`NSEvent.doubleClickInterval`), Windows (`GetDoubleClickTime`), and Linux (XDG Settings
    /// portal, GSettings, or `kdeglobals`), and `0.5` elsewhere, headless, or on a `Tx` no
    /// runtime made.
    pub fn double_click_interval(&self) -> f64 {
        crate::platform::preferences::sanitize_double_click_interval(self.double_click_interval)
    }

    /// Whether the mouse press that started this gesture brought an inactive window to the front.
    ///
    /// Readable in every handler that a mouse press's gesture runs: button-down handlers
    /// ([`El::on_drag`](crate::El::on_drag) at [`Phase::Down`](crate::Phase::Down),
    /// [`El::on_any_press`](crate::El::on_any_press), [`El::on_button`](crate::El::on_button),
    /// [`El::press_on_down`](crate::El::press_on_down)), the drag's moves and repeats, and the
    /// release's handlers ([`El::on_press`](crate::El::on_press),
    /// [`El::on_double_press`](crate::El::on_double_press),
    /// [`El::on_middle_press`](crate::El::on_middle_press),
    /// [`El::on_press_with`](crate::El::on_press_with),
    /// [`El::on_secondary_press`](crate::El::on_secondary_press),
    /// [`El::on_link`](crate::El::on_link), [`El::on_link_secondary`](crate::El::on_link_secondary),
    /// and [`Phase::Up`](crate::Phase::Up)).
    ///
    /// Returns `None` in handlers that no mouse press runs (keys, touches, timers, `poll`,
    /// `update`, accessibility actions, and pointer moves with no button held).
    ///
    /// ```
    /// # use rune::{Cx, Drag, El, Env, Phase, PressActivation, Runtime, col, el};
    /// # #[derive(Default)] struct Canvas { focus_click: bool, vertices: Vec<(f32, f32)> }
    /// # fn view(_: &Canvas, _: &mut Cx<Canvas>) -> El {
    /// col().size(200.0, 100.0).child(
    ///     el().key("canvas").size(200.0, 100.0).on_drag(|c: &mut Canvas, d: &mut Drag, tx| match d.phase {
    ///         Phase::Down => c.focus_click = tx.press_activation() == Some(PressActivation::Activating),
    ///         Phase::Up if !c.focus_click => c.vertices.push((d.x, d.y)),
    ///         _ => {}
    ///     }),
    /// )
    /// # }
    /// # let mut rt = Runtime::new(Canvas::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    /// # rt.frame(0.0);
    /// # // First click while unfocused activates the window without placing a vertex.
    /// # rt.pointer_down(40.0, 30.0);
    /// # rt.pointer_up(40.0, 30.0);
    /// # rt.frame(0.0);
    /// # assert!(rt.state.focus_click);
    /// # assert!(rt.state.vertices.is_empty());
    /// # // Once focused, subsequent clicks draw as usual.
    /// # rt.window_focus(true);
    /// # rt.pointer_down(10.0, 10.0);
    /// # rt.pointer_up(10.0, 10.0);
    /// # rt.pointer_down(60.0, 50.0);
    /// # rt.pointer_up(60.0, 50.0);
    /// # rt.frame(0.0);
    /// # assert!(!rt.state.focus_click);
    /// # assert_eq!(rt.state.vertices, vec![(10.0, 10.0), (60.0, 50.0)]);
    /// ```
    pub fn press_activation(&self) -> Option<PressActivation> { self.press_activation }

    /// In [`El::on_link`](crate::El::on_link) (including `rune_kit::Markdown::on_link_tx`):
    /// the activated link's first drawn line box `[left, top, width, height]` in window points,
    /// after scrolling and transforms. Works identically for a pointer click (primary, middle,
    /// or touch tap), keyboard activation (Enter or Space on a focused link), and
    /// assistive-technology activation. `None` in every other handler and when the link was not
    /// drawn this frame (for example, truncated away or before the first frame).
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Link, Runtime, col, text};
    /// # #[derive(Default)] struct S { opened: Option<(String, Option<[f32; 4]>)> }
    /// # fn view(_: &S, _: &mut Cx<S>) -> El {
    /// col().size(240.0, 80.0).child(
    ///     text("Open the docs").link(Link::new(9..13, "docs")).on_link(|s: &mut S, id, tx| {
    ///         s.opened = Some((id.to_owned(), tx.link_rect()));
    ///     }),
    /// )
    /// # }
    /// # let mut rt = Runtime::new(S::default(), view, (240.0, 80.0), Env::new(true, 1.0));
    /// # rt.frame(0.0);
    /// # let (x, y) = rt.find("docs").unwrap();
    /// # rt.pointer_down(x, y);
    /// # rt.pointer_up(x, y);
    /// # rt.frame(0.0);
    /// # let (id, rect) = rt.state.opened.as_ref().unwrap();
    /// # assert_eq!(id, "docs");
    /// # let r = rect.unwrap();
    /// # assert!(r[2] > 0.0 && r[3] > 0.0);
    /// ```
    pub fn link_rect(&self) -> Option<[f32; 4]> { self.cold().and_then(|cold| cold.link_rect) }

    /// Replaces the active link's drawn rect without boxing `TxCold` when clearing an absent rect.
    #[doc(hidden)] pub fn replace_link_rect(&mut self, rect: Option<[f32; 4]>) -> Option<[f32; 4]> {
        match (self.cold.as_deref_mut(), rect) {
            (None, None) => None,
            (Some(cold), rect) => std::mem::replace(&mut cold.link_rect, rect),
            (None, Some(rect)) => self.cold_mut().link_rect.replace(rect),
        }
    }

    /// From a drag handler: while this press stays held, send the handler the pointer again as
    /// a [`Phase::Move`](crate::Phase::Move) after `delay`, moved or not. [`Tx::drag_repeat`]
    /// tells that move from the hand's. Ask again from the repeat, with the repeat interval, to
    /// keep going; releasing or cancelling the press ends it.
    ///
    /// For a per-frame tick while held, see [`Tx::drag_repeat_next_frame`]. To recheck a held
    /// drag from outside its own handler (for example after content height grows in `update`,
    /// `poll`, or `on_layout_tx`), see [`Tx::recheck_held_drag`].
    ///
    /// ```
    /// # use std::time::Duration;
    /// # use rune::{Phase, el};
    /// # let _ = el()
    /// .on_drag_any(|d, tx| {
    ///     if d.phase == Phase::Down || tx.drag_repeat() {
    ///         tx.scroll_page("list", 1);
    ///         tx.drag_repeat_after(Duration::from_millis(if tx.drag_repeat() { 60 } else { 300 }));
    ///     }
    /// })
    /// # ;
    /// ```
    pub fn drag_repeat_after(&mut self, delay: Duration) { self.cold_mut().drag_repeat_after = Some(delay); }

    /// From a drag handler: while this press stays held, send the handler the pointer again on
    /// the next frame as a [`Phase::Move`](crate::Phase::Move) with [`Tx::drag_repeat`] set to
    /// `true` and fresh post-layout pointer coordinates.
    ///
    /// Equivalent to `self.drag_repeat_after(Duration::ZERO)`. Call again from each tick to keep
    /// stepping every frame, and stop calling it once done so the window returns to idle.
    /// Cancels automatically on release, Escape, focus loss, unmount, or [`Tx::cancel_pointer`].
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Phase, Runtime, el};
    /// # #[derive(Default)] struct S { ticks: u32 }
    /// # fn view(_: &S, _: &mut Cx<S>) -> El {
    /// el().key("arrow").size(40.0, 40.0).on_drag(|s: &mut S, d, tx| {
    ///     if d.phase == Phase::Down || tx.drag_repeat() {
    ///         s.ticks += 1;
    ///         tx.drag_repeat_next_frame();
    ///     }
    /// })
    /// # }
    /// # let mut rt = Runtime::new(S::default(), view, (80.0, 80.0), Env::new(true, 1.0));
    /// # rt.frame(0.0);
    /// # rt.pointer_down(10.0, 10.0);
    /// # rt.frame(1.0 / 60.0);
    /// # rt.frame(1.0 / 60.0);
    /// # assert_eq!(rt.state.ticks, 2);
    /// # rt.pointer_up(10.0, 10.0);
    /// # rt.frame(1.0 / 60.0);
    /// # rt.frame(1.0 / 60.0);
    /// # assert_eq!(rt.state.ticks, 2);
    /// ```
    #[inline]
    pub fn drag_repeat_next_frame(&mut self) { self.drag_repeat_after(Duration::ZERO); }

    /// From any handler, `poll`, or `update`: if the active held pointer drag belongs to a live
    /// element matching `key` (its key, key path, or full path, as [`Cx::layout`](crate::Cx::layout)
    /// resolves it), queue a [`Phase::Move`](crate::Phase::Move) tick with [`Tx::drag_repeat`]
    /// set to `true` on the next frame, with fresh post-layout pointer coordinates.
    ///
    /// When called alongside a state change or scroll request, the recheck arms after that frame's
    /// commit, layout, and scroll stepping finish so the callback observes the updated geometry
    /// and scroll extent. When called from `update_if` returning `false` with no pending commit
    /// or scroll work, it arms immediately for the very next frame.
    ///
    /// Does nothing if no drag is held, if the held element only has `on_press`, or if another
    /// element owns the drag. Cancels automatically on release, Escape, focus loss, modal/popup
    /// capture loss, unmount, [`El::claims_drag_axis`](crate::El::claims_drag_axis) handoff, or
    /// [`Tx::cancel_pointer`].
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Phase, Runtime, el};
    /// # #[derive(Default)] struct S { rechecks: u32 }
    /// # fn view(_: &S, _: &mut Cx<S>) -> El {
    /// el().key("track").size(20.0, 100.0).on_drag(|s: &mut S, d, tx| {
    ///     if d.phase == Phase::Move && tx.drag_repeat() { s.rechecks += 1; }
    /// })
    /// # }
    /// # let mut rt = Runtime::new(S::default(), view, (80.0, 120.0), Env::new(true, 1.0));
    /// # rt.frame(0.0);
    /// # rt.pointer_down(10.0, 50.0);
    /// # rt.frame(1.0 / 60.0);
    /// # assert!(rt.update_if(|_, tx| { tx.recheck_held_drag("track"); false }));
    /// # rt.frame(1.0 / 60.0);
    /// # assert_eq!(rt.state.rechecks, 1);
    /// ```
    pub fn recheck_held_drag(&mut self, key: impl Into<String>) {
        self.cold_mut().recheck_held_drag.push(key.into());
    }

    /// Whether the drag handler is hearing a repeat or recheck asked for with
    /// [`Tx::drag_repeat_after`], [`Tx::drag_repeat_next_frame`], or [`Tx::recheck_held_drag`];
    /// false for the hand's moves and outside drag handlers.
    pub fn drag_repeat(&self) -> bool { self.drag_repeat }

    /// Cancel any active pointer capture, drag or hover once this handler finishes, delivering a
    /// cancelled [`Phase::Up`](crate::Phase::Up) ([`Drag::cancelled`](crate::Drag::cancelled))
    /// without re-entering the calling handler and clearing press, secondary, tint, autoscroll
    /// and hover state, as [`Runtime::cancel_pointer`](crate::Runtime::cancel_pointer) does.
    ///
    /// Call this when an app hands the pointer over to a system drag or external grab from an
    /// `on_drag` or other handler so Rune does not stay pressing after the compositor takes the
    /// pointer. Does nothing when no pointer capture or hover is active.
    ///
    /// ```
    /// # use rune::{Cx, Drag, El, Env, Phase, Runtime, col, el};
    /// # #[derive(Default)] struct S { phases: Vec<(Phase, bool)> }
    /// # fn view(_: &S, _: &mut Cx<S>) -> El {
    /// col().size(200.0, 100.0).child(
    ///     el().key("tile").size(100.0, 60.0).on_drag(|s: &mut S, d: &mut Drag, tx| {
    ///         s.phases.push((d.phase, d.cancelled()));
    ///         if d.phase == Phase::Move && d.dx >= 10.0 {
    ///             tx.cancel_pointer();
    ///         }
    ///     }),
    /// )
    /// # }
    /// # let mut rt = Runtime::new(S::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    /// # rt.frame(0.0);
    /// # let (x, y) = rt.find("tile").unwrap();
    /// # rt.pointer_move(x, y);
    /// # rt.pointer_down(x, y);
    /// # rt.pointer_move(x + 12.0, y);
    /// # rt.frame(0.0);
    /// # assert!(!rt.pressing());
    /// # assert_eq!(rt.state.phases, [(Phase::Down, false), (Phase::Move, false), (Phase::Up, true)]);
    /// ```
    pub fn cancel_pointer(&mut self) { self.cold_mut().cancel_pointer = true; }

    /// Explicitly hand off the active in-app payload drag owned by this window to an OS
    /// [`El::drag_out`](crate::El::drag_out) session carrying `item`, once this handler finishes.
    ///
    /// Ends the in-app drag cleanly with
    /// [`PayloadDragOutcome::HandedOff`](crate::PayloadDragOutcome::HandedOff) (clearing its ghost
    /// preview and hovered targets) and queues [`El::on_drag_start`](crate::El::on_drag_start) /
    /// [`El::on_drag_end`](crate::El::on_drag_end) for the OS session. Does nothing if `item` is
    /// empty, no in-app drag is owned by this window, or the host does not support OS drags.
    pub fn handoff_drag_out(&mut self, item: crate::DragItem) {
        if !item.is_empty() {
            rune_core::render_used::mark_layer_isolation(); crate::el::used::mark_drag_out();
            self.cold_mut().handoff_drag_out = Some(item);
        }
    }

    /// Start an OS [`El::drag_out`](crate::El::drag_out) session carrying `item` from the primary
    /// pointer press currently owned by an [`El::on_drag`](crate::El::on_drag) handler, once this
    /// handler finishes.
    ///
    /// Takes over the held press, delivers one final [`Phase::Up`](crate::Phase::Up) with
    /// [`Drag::cancelled`](crate::Drag::cancelled) to the owning `on_drag` handler, suppresses any
    /// remaining queued moves for that press, and queues the owning element's
    /// [`El::on_drag_start`](crate::El::on_drag_start) / [`El::on_drag_end`](crate::El::on_drag_end)
    /// callbacks for the OS session. Does nothing (leaving `on_drag` active) if `item` is empty,
    /// no primary `on_drag` press is held, or the host does not support OS drags. If
    /// [`Tx::cancel_pointer`] is also called in the same turn, cancellation wins.
    pub fn start_drag_out(&mut self, item: crate::DragItem) {
        if !item.is_empty() {
            rune_core::render_used::mark_layer_isolation();
            crate::el::used::mark_drag_out();
            self.cold_mut().start_drag_out = Some(item);
        }
    }

    /// Replace the picture shown under the pointer by the active OS
    /// [`El::drag_out`](crate::El::drag_out) session this window (or overlay) started.
    ///
    /// Accepts both raster [`DragImage`](crate::DragImage) values and deferred
    /// [`DragImage::el`](crate::DragImage::el) trees (laid out and drawn synchronously with the
    /// window's fonts, `Env`, and scale). Does nothing when no session is running, when a deferred
    /// `El` lays out to zero size, or on platforms whose public API cannot replace the drag
    /// picture mid-session.
    ///
    /// Platform support:
    /// - **Wayland**: attaches and commits a new `wl_shm` buffer on the active drag-icon
    ///   `wl_surface` (no-op if the session started without an icon surface).
    /// - **X11**: updates the backing pixmap, size, and position of the floating drag-icon window.
    /// - **macOS**: updates the active `NSDraggingSession`'s items via
    ///   `enumerateDraggingItemsWithOptions:forView:classes:searchOptions:usingBlock:`.
    /// - **Windows**: no-op (`IDragSourceHelper` / `IDragSourceHelper2` sets the bitmap once
    ///   before `DoDragDrop`, with no documented API to replace it mid-drag).
    /// - **iOS / Android / Web**: no-op.
    pub fn set_drag_image(&mut self, image: crate::DragImage) {
        self.cold_mut().set_drag_image = Some(image);
    }
}
