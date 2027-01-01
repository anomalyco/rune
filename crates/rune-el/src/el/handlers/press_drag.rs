//! Element builders for press and drag handlers.

use std::rc::Rc;

use super::{
    Drag, DragActionHandler, DragEndHandler, DragHandler, IntoPressHandler, PointerEvent,
    PointerHandler, PointerPress,
    SwipeEdge, TxHandler, zst_cache::CachedHandler,
};
use crate::el::{DragOutFn, El, PointerFn, PressFn, RoleTag, Tx};
use crate::states::{StateRef, downcast, downcast_ref};

impl El {
    /// Installs a primary press handler, replacing any previously installed one and promoting a
    /// default `"group"` role to `"button"`.
    ///
    /// Accepts any [`IntoPressHandler`]: a state-only closure (`|s: &mut S| ...`), a state and
    /// transaction closure (`|s: &mut S, tx: &mut Tx| ...`), a function item/pointer, or a
    /// pre-erased [`TxHandler`] (moved directly with zero extra `Rc` allocation). For
    /// state-independent callbacks, pass [`TxHandler::any`].
    ///
    /// ```
    /// use rune::{El, Live, TxHandler, el};
    ///
    /// let dismissed = Live::new(0.0_f32);
    /// let d = dismissed.clone();
    /// let _close: El = el()
    ///     .key("dismiss")
    ///     .size(24.0, 24.0)
    ///     .on_press(TxHandler::any(move |tx| {
    ///         d.set(1.0);
    ///         tx.live_only();
    ///     }));
    /// ```
    #[inline]
    pub fn on_press<M>(mut self, handler: impl IntoPressHandler<M>) -> Self {
        self.set_on_press(handler);
        self
    }
    /// [`El::on_press`] in place without moving `self`.
    ///
    /// Moves a pre-erased [`TxHandler`]'s inner `Rc` directly into the slot with zero extra
    /// allocation and promotes a default `"group"` role to `"button"`.
    #[inline]
    pub fn set_on_press<M>(&mut self, handler: impl IntoPressHandler<M>) -> &mut Self {
        self.set_on_press_inner(handler.into_tx_handler().0)
    }

    #[inline(never)]
    fn set_on_press_inner(&mut self, handler: PressFn) -> &mut Self {
        self.handlers.on_press = Some(handler);
        if self.role.is_group() {
            self.role = RoleTag::BUTTON;
        }
        self
    }
    /// Like [`El::on_press`], but preserves any previously installed press handler on this element
    /// instead of overwriting it.
    ///
    /// When no press handler is installed yet, moves a [`TxHandler`]'s `Rc` straight into the slot
    /// with zero extra allocation (or allocates a single `Rc` for a typed closure) and promotes a
    /// default `"group"` role to `"button"`. When a handler is already installed, allocates one
    /// combined `Rc` that runs the previously installed handler first and `handler` second,
    /// reborrowing state across both layers, meeting [`Tx::live_only`] / [`Tx::local_only`] flags,
    /// and leaving the element's current role intact.
    #[inline] pub fn chain_on_press<M>(self, handler: impl IntoPressHandler<M>) -> Self { self.chain_on_press_inner(handler.into_tx_handler().0) }

    #[inline(never)] fn chain_on_press_inner(mut self, handler: PressFn) -> Self {
        let promote = super::setters::chain_press_fn(&mut self.handlers.on_press, handler);
        if promote && self.role.is_group() { self.role = RoleTag::BUTTON; }
        self
    }
    /// A press on a surface that isn't a control: a pane that clears a selection or takes
    /// keyboard routing when clicked, a scrim that closes what it covers. It runs as
    /// [`El::on_press`] does under the pointer, accepts any [`IntoPressHandler`], keeps the
    /// element's current role (it doesn't become a button), takes no keyboard focus and isn't a
    /// Tab stop; assistive technology can still press it.
    #[inline]
    pub fn on_background_press<M>(self, handler: impl IntoPressHandler<M>) -> Self {
        self.on_background_press_inner(handler.into_tx_handler().0)
    }

    #[inline(never)]
    fn on_background_press_inner(mut self, handler: PressFn) -> Self {
        self.handlers.on_press = Some(handler);
        self.focusable(false)
    }

    /// Like [`El::on_background_press`], but preserves any previously installed press handler on
    /// this element instead of overwriting it.
    ///
    /// When no press handler is installed yet, moves a [`TxHandler`]'s `Rc` straight into the slot
    /// with zero extra allocation (or allocates a single `Rc` for a typed closure). When a handler
    /// is already installed, runs the previously installed handler first and `handler` second,
    /// reborrowing state across both layers and meeting [`Tx::live_only`] / [`Tx::local_only`]
    /// flags. Unlike [`El::chain_on_press`], this never promotes the element's role to `"button"`;
    /// unlike [`El::on_background_press`], it leaves the element's existing focusability intact
    /// (avoiding clearing `.focusable(true)` or allocating cold focus state when unset).
    #[inline] pub fn chain_on_background_press<M>(self, handler: impl IntoPressHandler<M>) -> Self {
        self.chain_on_background_press_inner(handler.into_tx_handler().0)
    }

    /// Runs on the second of two presses on this element, as a double-click does: the second
    /// press lands within the system double-click interval of the first and within 4 pt of it,
    /// and releases inside. `on_press` still runs for each press, the first one right away, so a
    /// row selects on the first click and opens on the second, as in AppKit. A third press starts
    /// a new pair. Pointer only: the keyboard runs `on_press` (Space, and Return on a row).
    /// Accepts any [`IntoPressHandler`].
    #[inline]
    pub fn on_double_press<M>(self, handler: impl IntoPressHandler<M>) -> Self {
        self.on_double_press_inner(handler.into_tx_handler().0)
    }

    #[inline(never)]
    fn on_double_press_inner(mut self, handler: PressFn) -> Self {
        self.handlers.on_double_press = Some(handler);
        self
    }

    /// Runs when a pointer press of any button lands on this element or a descendant, after that
    /// press has queued its focus or blur change and before release.
    ///
    /// Nested containers run innermost first, and the pressed descendant's own `on_press` still
    /// runs on release. Presses on overlays drawn over this element (not inside it) and presses
    /// blocked by an open modal do not trigger it. Accepts any [`IntoPressHandler`].
    #[inline]
    pub fn on_press_within<M>(self, handler: impl IntoPressHandler<M>) -> Self {
        self.on_press_within_inner(handler.into_tx_handler().0)
    }

    #[inline(never)]
    fn on_press_within_inner(mut self, handler: PressFn) -> Self {
        self.handlers.on_press_within = Some(handler);
        self
    }

    /// Prevents a primary press on this element's own bare surface (not on a control inside it)
    /// from running [`El::on_press_within`] on its ancestors.
    #[inline]
    pub fn keeps_press_from_within(mut self) -> Self {
        self.handlers.keeps_press_from_within = true;
        self
    }
    /// A middle click (a browser's `auxclick` with the wheel button): the middle button went
    /// down on this element, or one inside it that doesn't take the middle button itself, and
    /// came up over it. A tab closes this way, a row opens in the background. A press that leaves
    /// first runs nothing. It changes no focus, starts no drag (`on_drag` hears only the buttons
    /// [`El::pointer_buttons`] names) and, where the platform has it, keeps the middle button's
    /// autoscroll from starting. Accepts any [`IntoPressHandler`].
    #[inline]
    pub fn on_middle_press<M>(self, handler: impl IntoPressHandler<M>) -> Self {
        self.on_middle_press_inner(handler.into_tx_handler().0)
    }

    #[inline(never)]
    fn on_middle_press_inner(mut self, handler: PressFn) -> Self {
        self.handlers.on_middle_press = Some(handler);
        self
    }

    /// Chains a middle-click handler after any [`El::on_middle_press`] already installed on this
    /// element without altering its role.
    #[inline] pub fn chain_on_middle_press<M>(self, handler: impl IntoPressHandler<M>) -> Self {
        self.chain_on_middle_press_inner(handler.into_tx_handler().0)
    }

    /// Installs a pointer-only primary press handler for a non-empty modifier chord (`Alt+click`,
    /// `Cmd+click`, `Ctrl+Shift+click`, etc.) without promoting the element's role to `"button"`,
    /// advertising an AccessKit `Click` action, taking keyboard focus, or showing pressed paint.
    ///
    /// Hit-tested like [`El::on_press`]: the topmost live, enabled element wins, interactive
    /// children that own primary presses keep their clicks, and overlying popups or modals block
    /// presses behind them. When the modifiers held at pointer-down match `mods` (folded for the
    /// active [`KeyPlatform`](crate::KeyPlatform): [`Mods::CMD`](crate::Mods::CMD) is ⌘ on macOS
    /// and Ctrl elsewhere), releasing inside the element runs `handler` instead of plain
    /// `on_press`. Plain clicks and presses with other modifiers leave `on_press` and ancestor
    /// press handlers intact.
    ///
    /// Distinct chords stack on the same element; registering the same `mods` again replaces its
    /// handler and moves it to the latest registration position (so when two chords alias on the
    /// active platform, such as `Mods::CMD` and `Mods::CTRL` off macOS, the latest registration
    /// always wins). An empty [`Mods::NONE`](crate::Mods::NONE) is a no-op so it never intercepts
    /// plain clicks. Accepts any [`IntoPressHandler`].
    #[inline]
    pub fn on_press_with<M>(self, mods: crate::Mods, handler: impl IntoPressHandler<M>) -> Self {
        if mods.is_empty() {
            return self;
        }
        self.on_press_with_inner(mods, handler.into_tx_handler().0)
    }

    #[inline(never)]
    fn on_press_with_inner(mut self, mods: crate::Mods, handler: PressFn) -> Self {
        let list = self.handlers.modified_presses.get_or_insert_with(Box::default);
        if let Some(pos) = list.iter().position(|entry| entry.mods == mods) {
            list.remove(pos);
        }
        list.push(crate::el::ModifiedPress { mods, handler });
        self
    }

    /// Secondary release inside the captured element (right-click or macOS control-click), at a
    /// point in window points: a context menu's anchor. [`El::on_secondary_press_local`] gives
    /// the element's own points as well. The Menu key and Shift+F10 call it too, while this
    /// element, one inside it, or a container naming it with [`El::active_descendant`] is
    /// focused and no key handler took the key, at that element's bottom-left.
    #[inline] pub fn on_secondary_press<S: 'static>(
        self,
        f: impl Fn(&mut S, PointerPress, &mut Tx) + 'static,
    ) -> Self {
        self.on_secondary_press_inner(<PointerFn as CachedHandler>::get_or_init::<OnSecondaryPress, S, _>(f, |f| -> PointerFn {
            Rc::new(move |s, p, tx| f(downcast::<S>(s), p.window(), tx))
        }))
    }

    #[inline(never)]
    fn on_secondary_press_inner(mut self, handler: PointerFn) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.handlers.on_secondary_press = Some(handler);
        self
    }
    /// [`El::on_secondary_press`] with the point in this element's own layout points too, as
    /// [`Drag`] gives them, so a canvas finds what was right-clicked at any zoom. Open the menu
    /// at [`PointerEvent::window`].
    ///
    /// ```
    /// # use rune::{PointerPress, el};
    /// # struct Canvas { menu: Option<(usize, PointerPress)> }
    /// # impl Canvas { fn shape_at(&self, _: f32, _: f32) -> usize { 0 } }
    /// # let _ = el()
    /// .on_secondary_press_local(|s: &mut Canvas, p, _tx| {
    ///     s.menu = Some((s.shape_at(p.x, p.y), p.window()));
    /// })
    /// # ;
    /// ```
    #[inline]
    pub fn on_secondary_press_local<S: 'static>(
        self,
        f: impl Fn(&mut S, PointerEvent, &mut Tx) + 'static,
    ) -> Self {
        self.on_secondary_press_local_handler(PointerHandler::new(f))
    }

    /// Receives Down, Move, then Up. Up also ends a cancelled gesture: always check
    /// [`Drag::cancelled`] before committing a drop or notifying an application callback.
    /// Save the original value on Down (in state, or [`Drag::data`]) and restore it on cancel.
    /// Move commits are instant unless the handler calls [`Tx::animated`].
    #[inline]
    pub fn on_drag<S: 'static>(self, f: impl Fn(&mut S, &mut Drag, &mut Tx) + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.on_drag_handler(DragHandler::new(f))
    }
    /// [`El::on_drag`] for a component that doesn't read the app's state (a scroll bar that
    /// only scrolls through its `Tx`), so it works in any app.
    #[inline]
    pub fn on_drag_any(self, f: impl Fn(&mut Drag, &mut Tx) + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.on_drag_handler(DragHandler::any(f))
    }
    /// Drag this element out of the window into another app, as a file, image or text. Once
    /// the pointer travels [`crate::drag_out::DRAG_THRESHOLD`] from the press, `f` reads the
    /// state and returns what to carry (`None`: no drag this time, the press stays a press),
    /// and the system takes over the pointer until the drop. The drag shows a snapshot of the
    /// element unless the item sets [`crate::DragItem::image`].
    ///
    /// ```
    /// # use rune::{DragItem, el::el};
    /// # struct App { bundle: std::path::PathBuf }
    /// el().drag_out(|s: &App| Some(DragItem::new().file(&s.bundle)));
    /// ```
    ///
    /// Pairing `drag_out` with [`El::on_drag_payload`] / [`El::drag_payload`] lets one element
    /// drag in-app with a live preview while inside the app's windows and hand off cleanly to an
    /// OS drag-out when leaving app window bounds (ending the in-app drag with
    /// [`crate::PayloadDragOutcome::HandedOff`]). When `on_drag_payload` returns `None`, `drag_out`
    /// starts immediately on crossing the threshold. Without `on_drag_payload`, a `drag_out`
    /// element never runs its `on_drag`; a press released before the threshold still runs `on_press`.
    #[inline] pub fn drag_out<S: 'static>(self, f: impl Fn(&S) -> Option<crate::DragItem> + 'static) -> Self {
        self.drag_out_inner(<DragOutFn as CachedHandler>::get_or_init::<DragOut, S, _>(
            f,
            |f| -> DragOutFn { Rc::new(move |s| f(downcast_ref::<S>(s))) },
        ))
    }

    /// [`El::drag_out`] delivering read-only state via [`StateRef`] so non-generic component
    /// builders can offer OS drag-out items without naming the app's state type `S`.
    ///
    /// Call [`StateRef::cast`] inside `f` to return `None` cleanly if a playground stage was
    /// dropped, or [`StateRef::downcast`] when `S` is required.
    #[inline] pub fn drag_out_handler(self, f: impl Fn(StateRef<'_>) -> Option<crate::DragItem> + 'static) -> Self {
        self.drag_out_inner(<DragOutFn as CachedHandler>::get_or_init::<DragOutHandler, (), _>(
            f,
            |f| -> DragOutFn { Rc::new(move |s| f(StateRef::new(s))) },
        ))
    }

    /// [`El::drag_out`] for a component that doesn't read the app's state, so it works in any app.
    #[inline] pub fn drag_out_any(self, f: impl Fn() -> Option<crate::DragItem> + 'static) -> Self {
        self.drag_out_inner(<DragOutFn as CachedHandler>::get_or_init::<DragOutAny, (), _>(
            f,
            |f| -> DragOutFn { Rc::new(move |_| f()) },
        ))
    }

    #[inline(never)]
    fn drag_out_inner(mut self, handler: DragOutFn) -> Self {
        crate::el::used::mark_drag_out();
        rune_core::render_used::mark_layer_isolation();
        self.handlers.drag_out = Some(handler);
        self
    }
    /// A finger on this [`El::on_drag`] element drags it from where it lands: no 8-point slop,
    /// no long press (a finger held still keeps dragging, as a game's paddle wants), and never a
    /// pan of the page under it. A mouse is unchanged.
    pub fn touch_drags_at_once(mut self) -> Self {
        self.handlers.touch_at_once = true;
        self
    }
    /// A finger on this [`El::on_drag`] element drags it only along one axis (`true` for
    /// horizontal, `false` for vertical). When the finger leaves the 8-point touch slop mostly
    /// along the other axis, the scroll viewport under it pans instead and this element's drag
    /// hears a cancelled `Phase::Up`. Mouse input is unchanged.
    pub fn touch_drag_axis(mut self, horizontal: bool) -> Self {
        self.handlers.touch_drag_axis = Some(horizontal);
        self
    }
    /// Lets this [`El::on_drag`] element take over a primary press that began on a descendant
    /// once pointer travel leads along one axis (`true` for horizontal, `false` for vertical)
    /// — for pagers, carousels, and drag-to-dismiss sheets whose children are pressable.
    ///
    /// Under a mouse, the press stays undecided until it travels more than this element's
    /// [`El::drag_threshold`] (default [`crate::drag_out::DRAG_THRESHOLD`]) along the axis while
    /// that axis leads (claiming the drag) or across the axis first (staying with the pressed
    /// descendant for the rest of the press); releasing before either still clicks the descendant.
    /// On claim, the descendant lets go without firing `on_press` and clears its pressed look
    /// while keeping focus; this element's `on_drag` hears `Down` at the original press point,
    /// `Move` with travel from there, then `Up` (or a cancelled `Up` on cancel), and this
    /// element's own `on_press` does not run. Descendants that drag for themselves (`on_drag`,
    /// `drag_out`), and under a mouse text inputs and selectable text, keep their press — except
    /// an `on_drag` descendant that declares its own axis with `claims_drag_axis` (or
    /// [`El::touch_drag_axis`] on touch), which hands off to an orthogonal claiming ancestor with
    /// one cancelled `Phase::Up` when travel leads along the ancestor's axis. The innermost live,
    /// non-inert, non-modal-occluded claiming ancestor for the axis wins.
    ///
    /// On touchscreens, the decision happens when the finger leaves the 8-point touch slop: along
    /// the axis this element claims unless an inner scroll viewport pans along that same axis
    /// first; across the axis the scroll viewport under the finger pans instead.
    pub fn claims_drag_axis(mut self, horizontal: bool) -> Self {
        self.handlers.claims_drag_axis = Some(horizontal);
        self
    }
    /// Minimum `|major| / |minor|` travel ratio required for [`El::claims_drag_axis`] to claim a
    /// drag (default `1.0`, meaning the claimed axis must strictly lead).
    ///
    /// Values above `1.0` (for example `1.5` so a horizontal drawer only claims when
    /// `|dx| >= 1.5 * |dy|`) apply on both touch and mouse; flatter diagonal swipes decline the
    /// claim so a perpendicular scroll viewport under the finger can pan instead. Values below
    /// `1.0` and `NaN` clamp to `1.0`; positive infinity disables claiming.
    pub fn claims_drag_axis_ratio(mut self, ratio: f32) -> Self {
        let ratio = if ratio.is_finite() {
            ratio.max(1.0)
        } else if ratio == f32::INFINITY {
            f32::INFINITY
        } else {
            1.0
        };
        self.handlers.claims_drag_axis_ratio = Some(ratio);
        self
    }
    /// A finger that lands within `width` points of the window's `edge` (measured across
    /// `[0, safe_inset + width]` using [`Runtime::set_safe_area`](crate::Runtime::set_safe_area)
    /// or browser safe-area insets) and first moves mostly away from it, past the 8 pt touch slop,
    /// drives this element's `f` as an [`El::on_drag`] would: `Down` where it landed, then
    /// `Move`, then `Up` (check [`Drag::cancelled`] and [`Drag::edge`]). It wins over
    /// everything under the finger: a child's `on_drag` or [`El::touch_drags_at_once`], a
    /// scroll viewport's pan, a tap. A child's drag that already heard `Down` hears a cancelled
    /// `Up`, and nothing is pressed. A first move along the edge or back toward it leaves the
    /// touch to the content, as iOS's `UIScreenEdgePanGestureRecognizer` does. So an
    /// [`El::touch_drags_at_once`] element inside a zone waits for the touch slop before it drags
    /// (it still has no long press). If the element unmounts, turns inert, loses its handler, or
    /// the gesture is cancelled by Escape, focus loss, a modal, or `cancel_pointer`, `f` hears
    /// a cancelled `Phase::Up` just as `on_drag` does.
    ///
    /// One element may attach multiple edges independently (for example `Left` and `Right`),
    /// and corners disambiguate by swipe direction. Put it on an ancestor of what's at the edge:
    /// the app root for a drawer, an item page for a back swipe. Where several on the finger's
    /// hit path take the same edge, the innermost wins; raised overlays and modals occlude
    /// claimants beneath them. A mouse never starts an edge drag; once active, a second finger is
    /// ignored while an unclaimed pending edge touch yields to a two-finger pinch/pan/rotate.
    ///
    /// On iOS a host defers system edge gestures with `preferredScreenEdgesDeferringSystemGestures`
    /// (or SwiftUI `.defersSystemGestures(on:)`) and forwards `UIView.safeAreaInsets` through
    /// [`Runtime::set_safe_area`](crate::Runtime::set_safe_area); on Android, use
    /// `View.setSystemGestureExclusionRects` and `WindowInsets`.
    ///
    /// ```
    /// # use rune::{Drag, Phase, SwipeEdge, col};
    /// # struct App { drawer: f32 }
    /// col().on_edge_drag(SwipeEdge::Left, 20.0, |s: &mut App, d: &mut Drag, _| {
    ///     s.drawer = if d.phase == Phase::Up && d.cancelled() { 0.0 } else { d.dx.max(0.0) };
    /// });
    /// ```
    #[inline]
    pub fn on_edge_drag<S: 'static>(
        self,
        edge: SwipeEdge,
        width: f32,
        f: impl Fn(&mut S, &mut Drag, &mut Tx) + 'static,
    ) -> Self {
        self.on_edge_drag_handler(edge, width, DragHandler::new(f))
    }
    /// A menu button: a mouse's primary button runs [`El::on_press`] as it goes down, and that
    /// press's release runs nothing (the web's Kobalte `Menu.Trigger` opens on `pointerdown`).
    /// With [`HasPopup::Menu`](crate::HasPopup::Menu), releasing after dragging onto a leaf menu
    /// item activates it. Keys, Invoke, and finger taps run on the click, as without this.
    pub fn press_on_down(mut self) -> Self {
        self.handlers.press_on_down = true;
        self
    }
    /// On macOS (native and web), keep `Ctrl` + primary click over this element or anything
    /// inside it as a primary press with [`Mods::ctrl`](crate::Mods::ctrl) set instead of
    /// translating it into a secondary (context-menu) press. A real secondary button still
    /// reaches [`El::on_secondary_press`]; off macOS, `Ctrl` + primary is a primary press
    /// already, so this changes nothing there.
    ///
    /// ```no_run
    /// # use rune::{Drag, El, el};
    /// # struct Canvas { panning: bool }
    /// let _: El = el()
    ///     .control_click_presses()
    ///     .on_drag(|c: &mut Canvas, _d: &mut Drag, tx| c.panning = tx.mods().ctrl);
    /// ```
    pub fn control_click_presses(mut self) -> Self {
        self.handlers.control_click_presses = true;
        self
    }
    /// How far (points) the pointer travels from the press before this element's
    /// [`El::drag_out`] starts (straight-line) or its [`El::claims_drag_axis`] takes over a
    /// descendant's press under a mouse (along or across the claimed axis), instead of
    /// [`crate::drag_out::DRAG_THRESHOLD`].
    ///
    /// ```
    /// # use rune::{DragItem, el::el};
    /// # struct App;
    /// el().drag_out(|_: &App| Some(DragItem::new().text("row"))).drag_threshold(3.0);
    /// ```
    pub fn drag_threshold(mut self, points: f32) -> Self {
        self.handlers.drag_threshold = Some(points.max(0.0));
        self
    }
    /// How far (points, along each axis) a mouse or pen press on this element may travel from
    /// where it went down and still count as a click, instead of the default 4 points.
    ///
    /// While a single primary press stays within `points` on both axes, selectable text under
    /// this element waits to start selecting (matching inline links), [`El::on_press`] still
    /// runs alongside [`El::on_drag`], [`El::on_double_press`] stays eligible, and mouse
    /// [`El::on_long_press`] / [`El::on_long_press_drag`] stays armed. Past `points`, the press
    /// latches as a drag: text selection starts from the original press point and suppresses
    /// [`El::on_press`], `on_drag` suppresses [`El::on_press`], and mouse long press cancels.
    /// Touch keeps its 8-point Euclidean touch slop, and multi-click pairing keeps 4 points.
    /// Negative and non-finite (`NaN`, `±∞`) values clamp to `0.0`.
    ///
    /// ```
    /// # use rune::{el, text};
    /// # struct App { picked: bool }
    /// el().on_press(|s: &mut App| s.picked = true).click_slop(10.0).child(text("word").selectable(true));
    /// ```
    pub fn click_slop(mut self, points: f32) -> Self {
        let slop = if points.is_finite() && points > 0.0 {
            points
        } else {
            0.0
        };
        self.handlers.click_slop = Some(slop);
        self
    }
    /// Called when a [`El::drag_out`] drag starts, after the drag image was taken, so the app
    /// can style the source while it's dragged. Every start is followed by exactly one
    /// [`El::on_drag_end`], also when the system couldn't start the session.
    ///
    /// ```
    /// # use rune::{DragItem, el::el};
    /// # struct App { file: std::path::PathBuf, dragging: bool }
    /// # let s = App { file: "/tmp/a.txt".into(), dragging: false };
    /// el().opacity(if s.dragging { 0.28 } else { 1.0 })
    ///     .drag_out(|s: &App| Some(DragItem::new().file(&s.file)))
    ///     .on_drag_start(|s: &mut App, _| s.dragging = true)
    ///     .on_drag_end(|s: &mut App, _, _| s.dragging = false);
    /// ```
    #[inline]
    pub fn on_drag_start<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_drag_start_handler(TxHandler::new(f))
    }
    /// Called when the drop target's chosen [`DragOperation`](crate::DragOperation) changes during
    /// an active [`El::drag_out`] session, or with `None` when no action is currently selected
    /// (for example, the target refuses the drop or the pointer leaves it).
    ///
    /// Platform support:
    /// - **Wayland** (`wl_data_source.action`, v3+): reports `Copy`, `Move`, `Ask`, and `None`
    ///   (Wayland's `dnd_action` has no `Link` bit).
    /// - **X11** (XDND `XdndStatus`, target leave, and status timeout): reports `Copy`, `Move`,
    ///   `Link`, `Ask`, and `None`.
    /// - **Windows** (`IDropSource::GiveFeedback`): reports `Copy`, `Move`, `Link`, and `None`
    ///   when the target's `DROPEFFECT` changes during `DoDragDrop`, delivered on the next pumped
    ///   frame.
    /// - **macOS**: not fired mid-drag; public `NSDraggingSource` does not report the destination's
    ///   chosen operation until `draggingSession:endedAtPoint:operation:`, which drives
    ///   [`El::on_drag_end`].
    /// - **iOS / Android / Web**: not fired.
    #[inline]
    pub fn on_drag_action<S: 'static>(
        self,
        f: impl Fn(&mut S, Option<crate::DragOperation>, &mut Tx) + 'static,
    ) -> Self {
        self.on_drag_action_handler(DragActionHandler::new(f))
    }
    /// Called once when a [`El::drag_out`] drag ends, with what the drop did.
    #[inline]
    pub fn on_drag_end<S: 'static>(
        self,
        f: impl Fn(&mut S, crate::DragOutcome, &mut Tx) + 'static,
    ) -> Self {
        self.on_drag_end_handler(DragEndHandler::new(f))
    }

    #[inline(never)]
    fn chain_on_background_press_inner(mut self, handler: PressFn) -> Self {
        let _ = super::setters::chain_press_fn(&mut self.handlers.on_press, handler);
        self
    }

    #[inline(never)]
    fn chain_on_middle_press_inner(mut self, handler: PressFn) -> Self {
        let _ = super::setters::chain_press_fn(&mut self.handlers.on_middle_press, handler);
        self
    }
}

struct OnSecondaryPress;
struct DragOut;
struct DragOutHandler;
struct DragOutAny;
