//! A strip of tabs across a titlebar or down a sidebar: keyed tabs that open and close on
//! springs, shrink then scroll when they overflow, reorder by drag, drop onto another tab, tear
//! out, and close with a middle click.

use std::borrow::Cow;
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use rune::{Color, Direction, Drag, DragHandler, El, Icon, Key, KeyEvent, Phase, PointerHandler, PointerPress, Spring, TextStyle, Tx, TxHandler};

use crate::overlays::combobox::builder_setters;
use crate::{IconButton, Kit};

mod auto_scroll;
mod band;
mod drag;
#[cfg(test)]
mod drag_out_scroll_tests;
#[cfg(test)]
mod drop_onto_tests;
mod group;
#[cfg(test)]
mod group_tests;
#[cfg(test)]
mod help_tests;
#[cfg(test)]
mod keyboard_and_metrics_tests;
mod layout;
#[cfg(test)]
mod mutation_tests;
#[cfg(test)]
mod overflow_tests;
#[cfg(test)]
mod rtl_drag_tests;
#[cfg(test)]
mod saved_intrinsic_slop_tests;
mod tab;
#[cfg(test)]
mod tests;
mod types;
mod widths;

pub use drag::{TabDragMode, TabDragPhase, TabDragState, TabGroupDragMode, TabGroupDragPhase, TearOutSpec};
pub use types::{
    TabDensity, TabDropOnto, TabGroupReorder, TabGroupTearMove, TabGroupTearOut, TabItemStatus, TabOrientation,
    TabOverflow, TabReorder, TabSlot, TabTearMove, TabTearOut, TabWords,
};

use drag::Release;
use group::{GroupBindCtx, TabGroupCore};
use layout::{TabBind, TabBindCtx, TabBreakCore, TabItemCore, TabStripCore};

/// Something that stands in a strip before one of its tabs and is not a tab ([`TabStrip::breaks`]):
/// a group's header down a sidebar, a divider across a titlebar.
pub struct TabBreak {
    core: TabBreakCore,
}

impl TabBreak {
    /// `el` before the tab at index `before` (the tab count: after the last tab), `length` long
    /// along the strip: its height in a vertical strip, its width in a horizontal one, with any
    /// margins of its own. `key` names it among the strip's breaks and stays with it while tabs
    /// come and go, so it keeps its hover and focus.
    pub fn new(key: impl Into<String>, before: usize, el: El, length: f32) -> Self {
        TabBreak { core: TabBreakCore { key: key.into(), before, el, length: length.max(0.0) } }
    }
}

/// A named group of contiguous tabs in a [`TabStrip`] ([`TabStrip::groups`]): a draggable header
/// chip ahead of its member tabs that reorders or tears out the whole group as one unit, and
/// optionally collapses or tints its tabs.
pub struct TabGroup {
    core: TabGroupCore,
}

impl TabGroup {
    /// A group identified by `id` owning the contiguous tab range `range` (`start..end` in the
    /// strip's tabs), preceded by `header` (`header_length` points along the strip: width in a
    /// horizontal strip, height in a vertical one). The header wrapper is keyed `g-{id}`.
    ///
    /// An empty range (`at..at`) places a header with no tabs in the strip's tab list (for
    /// example when the app omits collapsed tabs); use [`Self::tab_ids`] to supply the group's
    /// ordered member tab IDs for tear-out callbacks.
    pub fn new(id: impl Into<String>, range: Range<usize>, header: El, header_length: f32) -> Self {
        TabGroup {
            core: TabGroupCore {
                id: id.into(), range, header, header_length: header_length.max(0.0),
                collapsed: false, color: None, tab_ids: None, wrap: None,
            },
        }
    }
    builder_setters! {
        /// Whether the group's member tabs are collapsed behind its header chip (default `false`).
        /// When `true`, tabs in `range` are hidden from layout and rendering while the header
        /// remains visible, draggable, reorderable, and tear-out-able with all member tab IDs.
        [set] collapsed(collapsed: bool) => core.collapsed;
        /// Optional accent colour drawn along expanded member tabs (bottom edge horizontally, leading
        /// edge vertically).
        [some] color(color: Color) => core.color;
    }
    /// Explicit ordered member tab IDs for group reorder and tear-out callbacks (useful when the
    /// app omits collapsed tabs from [`TabStrip::tabs`] and passes an empty `range`). When
    /// omitted, IDs are collected automatically from the tabs in `range`.
    pub fn tab_ids(mut self, ids: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.core.tab_ids = Some(ids.into_iter().map(Into::into).collect());
        self
    }
    /// Wraps the built group header element (for example, to attach a context menu handler).
    pub fn decorate(mut self, f: impl FnOnce(El) -> El + 'static) -> Self {
        self.core.wrap = Some(Box::new(f));
        self
    }
}

/// Past this many tabs a strip builds only those near what it shows ([`TabStrip::lazy_tabs`]).
pub const BAND_PAST: usize = 40;

type Each<S> = Rc<dyn Fn(&mut S, &str, &mut Tx)>;
type Hover<S> = Rc<dyn Fn(&mut S, &str, bool, &mut Tx)>;
type Commit<S, T> = Rc<dyn Fn(&mut S, T, &mut Tx)>;
type Access<S> = Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut TabDragState>;

/// One tab: `TabItem::new(id, title).avatar(..).status(..)`
pub struct TabItem<'a, S: 'static> {
    core: TabItemCore<'a>,
    _s: std::marker::PhantomData<fn(&mut S)>,
}

impl<'a, S: 'static> TabItem<'a, S> {
    pub fn new(id: impl Into<Cow<'a, str>>, title: impl Into<Cow<'a, str>>) -> Self {
        TabItem { core: TabItemCore::new(id.into(), title.into()), _s: std::marker::PhantomData }
    }
    builder_setters! {
        /// A second, muted line under the title in a vertical strip (a project's name); the row
        /// grows to 45 points.
        [some_into] subtitle(subtitle: impl Into<Cow<'a, str>>) => core.subtitle;
        /// Explicit hover tooltip ([`El::help`]) on the tab slot. When set, skips the strip's
        /// automatic truncated-title and hidden-title tooltips (including vertical subtitles) and
        /// ignores [`Self::help_detail`], so inner labels never shadow it. Pass `""` to suppress
        /// tooltips on this tab.
        [some_into] help(text: impl Into<String>) => core.help;
        /// Secondary hover tooltip row on the tab slot that composes with automatic title truncation.
        ///
        /// When set and non-empty (and [`Self::help`] is unset), the tab slot always shows `text`, and
        /// whenever [`TabStrip::help_when_truncated`] is enabled (and not inline-editing via
        /// [`Self::editor`]) and the title is non-empty and truncated or hidden (`Compact`,
        /// `IconOnly`, or pinned), the full title is prepended as the first tooltip row
        /// ([`El::help_row`]) above `text`. Passing `""` leaves automatic tooltips unchanged.
        [some_into] help_detail(text: impl Into<String>) => core.help_detail;
        /// A 16 point leading element: a project's avatar.
        [some] avatar(avatar: El) => core.avatar;
        /// A 16 point leading icon in place of an avatar (a draft's pencil), muted until active.
        [some] icon(icon: &'static Icon) => core.icon;
        /// Its status mark. The strip shows what it's given; OpenCode leaves the dots off the
        /// active tab and keeps the busy ring.
        [set] status(status: Option<TabItemStatus>) => core.status;
        /// Pinned tabs come first in the strip, keep [`TabOverflow`]'s `pinned_width` as icons,
        /// have no close button and reorder only among themselves.
        [set] pinned(pinned: bool) => core.pinned;
        /// Whether the close button and a middle click close it (default true).
        [set] closable(closable: bool) => core.closable;
        /// Highlights the tab while its context menu is open.
        [set] marked(marked: bool) => core.marked;
        /// Draws and measures the title in italics (for example, a preview tab that the next open replaces). Default `false`.
        [set] italic(italic: bool) => core.italic;
        /// Raise it to ring a background tab once (900 ms), as a prompt arriving does.
        [set] pulse(seq: u32) => core.pulse_seq;
        /// A field in place of the title while renaming in place. The tab doesn't drag meanwhile.
        [some] editor(field: El) => core.editor;
        /// Lets dragging this tab move the window and double-clicking it trigger the titlebar's
        /// double-click action (for example when it is the only tab in a custom titlebar). When
        /// `true` and not inline-editing via [`Self::editor`], the slot attaches [`El::window_drag`]
        /// and omits its press, double-click and tab-drag handlers while keeping its close button,
        /// middle-click close, hover, keyboard focus and [`Self::decorate`] context menus working.
        /// Default `false`.
        [set] window_drag(enabled: bool) => core.window_drag;
        /// Omits the strip's built-in `on_drag` handler on this tab so [`Self::decorate`] can attach
        /// an OS [`El::drag_out`] gesture (with `on_drag_start`, `on_drag_end`, and `drag_threshold`)
        /// for cross-window tear-off and drop-based reorder via [`TabDragState::set_incoming`] and
        /// [`TabDragState::incoming_slot`].
        ///
        /// Hover, the close button, middle-click close, double-click, keyboard focus, and selection
        /// stay active; when [`TabStrip::select_on_drag_start`] is enabled (the default), mouse-down
        /// selects the tab via [`El::press_on_down`] without duplicating `on_select` on release.
        /// Suppressed while inline-editing via [`Self::editor`]; [`Self::window_drag`] takes
        /// precedence when both are set. Default `false`.
        [set] drag_out(enabled: bool) => core.drag_out;
        /// Per-tab override for [`TabStrip::allow_drop_onto`]. Pass `false` to opt an already-split
        /// or pinned tab out of drop-onto targeting, or `true` to opt a single tab in when strip-level
        /// drop-onto is disabled.
        [some] allow_drop_onto(allow: bool) => core.allow_drop_onto;
        /// Sets ARIA `aria-controls` ([`El::controls`]) on the tab element (`pill`), safe inside `rune::memo`.
        [some_into] controls(id: impl Into<String>) => core.controls;
        /// Overrides the tab element's accessible description ([`El::description`], replacing status words), safe inside `rune::memo`.
        [some_into] description(text: impl Into<String>) => core.description;
        /// Runs the tab's press handler on primary mouse-down ([`El::press_on_down`]), safe inside `rune::memo`.
        [set] press_on_down(on: bool) => core.press_on_down;
    }
    /// Accessible label for this tab's close button, overriding [`TabWords::close`] (and the
    /// localized [`rune::Label::CloseTab`] fallback). Blank values restore the default fallback so
    /// the close button is never unnamed.
    pub fn close_label(mut self, label: impl Into<String>) -> Self {
        self.core.close_label = crate::nonblank(label);
        self
    }
    /// Sets the tab's explicit unshrunk horizontal width in points in place of measuring its
    /// title, for a tab that draws its own title (for example inside [`Self::decorate`]). Applies
    /// to unpinned horizontal tabs in [`TabOverflow::Scroll`] and [`TabOverflow::ShrinkThenScroll`]
    /// with [`TabStrip::intrinsic_widths`] enabled, clamped to the strip's min and max bounds.
    /// Negative and non-finite values clamp to `0.0` before bound clamping. Ignored on pinned
    /// tabs, vertical strips, and equal-width `ShrinkThenScroll`. For lazy strips past
    /// [`BAND_PAST`], pass the same width on [`TabSlot::width`] so unbuilt tabs reserve matching
    /// space.
    pub fn width(mut self, points: f32) -> Self {
        self.core.width = Some(crate::tokens::metrics::non_neg(points));
        self
    }
    /// Enables per-tab memoization keyed on `ver` together with this tab's non-opaque fields,
    /// placement, and strip styling, skipping pill construction, handler binding, and
    /// [`Self::decorate`] when nothing changes.
    ///
    /// When `None` (the default), only undecorated, avatar-free tabs on strips with no attached
    /// tab handlers (and using the built-in busy indicator when busy) are memoized automatically;
    /// tabs with opaque handlers, [`Self::avatar`], or [`Self::decorate`] rebuild each frame.
    /// Passing `Some(ver)` asserts that any attached [`Self::avatar`], [`Self::decorate`], custom
    /// [`TabStrip::busy_indicator`], and all attached strip-level handler closures and captures
    /// remain unchanged while `ver` is unchanged. Note that `rune::labels::set_locale()` and
    /// `rune::labels::set_direction()` do not bump `rune::labels::epoch()`, and versioned custom
    /// decorators that measure text should mix `metrics_stamp()` into `ver`. Memoization is always
    /// bypassed while the tab is lifted during a drag or inline-editing via [`Self::editor`].
    pub fn memo_version(mut self, ver: Option<u64>) -> Self {
        self.core.memo_version = ver;
        self
    }
    /// Attaches a secondary-press (right-click / touch long-press) handler on both the tab wrapper
    /// and `pill`, so touch long-press works on draggable tabs and inside `rune::memo`.
    pub fn on_secondary_press(mut self, f: impl Fn(&mut S, PointerPress, &mut Tx) + 'static) -> Self {
        self.core.on_secondary_press = Some(PointerHandler::new(move |s: &mut S, p, tx| f(s, p.window(), tx)));
        self
    }
    /// Wraps the built tab: a context menu handler, a hover card's anchor, or a pane chip with
    /// `.on_drag(...).claims_drag_axis(vertical).touch_drag_axis(vertical)`.
    pub fn decorate(mut self, f: impl FnOnce(El, TabDensity) -> El + 'a) -> Self { self.core.wrap = Some(Box::new(f)); self }
}

fn seg_matches(seg: &str, key: &str) -> bool {
    let Some(body) = seg.strip_prefix("#!") else {
        let b = seg.as_bytes();
        let synthetic = b.len() > 1 && b[0] == b'#'
            && (b[1..].iter().all(u8::is_ascii_digit) || (b[1] == b'p' && b[2..].iter().all(u8::is_ascii_digit)));
        return !synthetic && seg == key;
    };
    if !body.as_bytes().contains(&b'%') { return body == key; }
    let (mut out, b, mut i, mut s) = (String::with_capacity(body.len()), body.as_bytes(), 0, 0);
    while i < b.len() {
        let ch = (b[i] == b'%' && i + 2 < b.len()).then(|| match (b[i + 1], b[i + 2]) {
            (b'2', b'F') => Some('/'), (b'2', b'5') => Some('%'), _ => None,
        }).flatten();
        if let Some(c) = ch { out.push_str(&body[s..i]); out.push(c); i += 3; s = i; } else { i += 1; }
    }
    out.push_str(&body[s..]);
    out == key
}

/// Matches `path` ending in `[..., list_key, (#n...), "t-{id}", "pill"]` so nested strips and
/// unrelated ancestors keyed `t-{id}` cannot trigger another strip's keyboard reorder. Returns
/// `(index, wrapper_path, list_scope_len)` where `wrapper_path` ends at `t-{id}`.
fn focused_tab_in_list<'a>(path: &'a str, list_key: &str, ids: &[String]) -> Option<(usize, &'a str, usize)> {
    let rest = path.strip_suffix("/pill")?;
    let (mut above, slot_seg) = rest.rsplit_once('/').unwrap_or(("", rest));
    let mut buf = String::new();
    let idx = ids.iter().position(|id| { buf.clear(); buf.push_str("t-"); buf.push_str(id); seg_matches(slot_seg, &buf) })?;
    while !above.is_empty() {
        let (head, seg) = above.rsplit_once('/').unwrap_or(("", above));
        if seg_matches(seg, list_key) { return Some((idx, rest, above.len())); }
        let b = seg.as_bytes();
        if b.len() > 1 && b[0] == b'#' && b[1..].iter().all(u8::is_ascii_digit) { above = head; continue; }
        break;
    }
    None
}

/// Shifts the first unkeyed `#n` segment immediately after `list_len` by `delta`, preserving
/// deeper `#k` segments and the trailing `/t-{id}` (unchanged when `t-{id}` sits directly under `list_key`).
fn shifted_wrapper_path(wrapper: &str, list_len: usize, delta: isize) -> String {
    let tail = &wrapper[list_len + 1..];
    if let Some((first, after)) = tail.split_once('/')
        && let Some(num) = first.strip_prefix('#')
        && let Ok(n) = num.parse::<usize>()
        && let Some(next) = n.checked_add_signed(delta)
    {
        return format!("{}/#{next}/{after}", &wrapper[..list_len]);
    }
    wrapper.to_owned()
}

fn close_handler<S: 'static>(access: Option<Access<S>>, close: Option<Each<S>>, id: String, lock: f32, ratio_lock: Option<f32>) -> impl Fn(&mut S, &mut Tx) + 'static {
    move |s: &mut S, tx: &mut Tx| {
        if let Some(a) = access.as_ref().filter(|_| lock > 0.0) {
            let drag = a(s);
            drag.width_lock = Some(lock);
            drag.set_ratio_lock(ratio_lock);
        }
        if let Some(f) = &close {
            f(s, &id, tx);
        }
    }
}

struct TabHandlers<S> {
    access: Option<Access<S>>,
    select: Option<Each<S>>,
    close: Option<Each<S>>,
    double: Option<Each<S>>,
    hover: Option<Hover<S>>,
    reorder: Option<Commit<S, TabReorder>>,
    drop_onto: Option<Commit<S, TabDropOnto>>,
    tear_out: Option<Commit<S, TabTearOut>>,
    tear_move: Option<Commit<S, TabTearMove>>,
    group_press: Option<Each<S>>,
    group_reorder: Option<Commit<S, TabGroupReorder>>,
    group_tear_out: Option<Commit<S, TabGroupTearOut>>,
    group_tear_move: Option<Commit<S, TabGroupTearMove>>,
}

impl<S: 'static> TabBind for TabHandlers<S> {
    fn has_close(&self) -> bool { self.close.is_some() }
    fn has_access(&self) -> bool { self.access.is_some() }
    fn state_type_id(&self) -> std::any::TypeId { std::any::TypeId::of::<S>() }
    fn tab_handler_mask(&self) -> u16 {
        u16::from(self.access.is_some())
            | (u16::from(self.select.is_some()) << 1)
            | (u16::from(self.close.is_some()) << 2)
            | (u16::from(self.double.is_some()) << 3)
            | (u16::from(self.hover.is_some()) << 4)
            | (u16::from(self.reorder.is_some()) << 5)
            | (u16::from(self.drop_onto.is_some()) << 6)
            | (u16::from(self.tear_out.is_some()) << 7)
            | (u16::from(self.tear_move.is_some()) << 8)
    }

    fn bind_root_hover(&self, root: El) -> El {
        let Some(access) = self.access.clone() else { return root };
        root.on_hover_change(move |s: &mut S, inside, tx: &mut Tx| {
            // Only letting go of the width lock a close left changes what the strip draws.
            if inside || !access(s).leave() {
                tx.live_only();
            }
        })
    }

    fn bind_incoming_dwell(&self, sentinel: El) -> El {
        let Some(access) = self.access.clone() else { return sentinel };
        sentinel.on_anim_complete(move |s: &mut S, token, finished, tx: &mut Tx| {
            if finished && access(s).complete_incoming_dwell(token) {
                tx.animated();
            } else {
                tx.live_only();
            }
        })
    }

    fn bind_reconcile_drag(&self, sentinel: El, auto: &Rc<auto_scroll::View>) -> El {
        let Some(access) = self.access.clone() else { return sentinel };
        let auto = Rc::clone(auto);
        sentinel.on_mount(move |s: &mut S, tx: &mut Tx| {
            if !auto_scroll::with_drop_onto_snapshot(&auto, |snap| access(s).reconcile_snapshot(snap)) {
                tx.live_only();
            }
        })
    }

    fn bind_torn_anchor(&self, place: El) -> El {
        let Some(access) = self.access.clone() else { return place };
        place.on_layout_tx(move |s: &mut S, r, tx: &mut Tx| {
            access(s).report_rect(r);
            tx.live_only();
        })
    }

    fn bind_close_button(&self, button: IconButton, id: String, lock: f32, ratio_lock: Option<f32>) -> IconButton {
        button.on_press(close_handler(self.access.clone(), self.close.clone(), id, lock, ratio_lock))
    }

    fn bind_tab(&self, mut pill: El, mut slot: El, ctx: TabBindCtx<'_>) -> (El, El) {
        let (access, lane, vertical, lock) = (self.access.clone(), ctx.lane, ctx.vertical, ctx.lock);
        let (select_early, active) = (ctx.select_early, ctx.active);
        let reveal = (ctx.scroll_key.to_owned(), format!("t-{}", ctx.id));
        if let Some(close) = self.close.clone().filter(|_| ctx.closable) {
            slot = slot.on_middle_press(close_handler(access.clone(), Some(close), ctx.id.to_owned(), lock, ctx.ratio_lock));
        }
        if access.is_some() || self.hover.is_some() {
            let (id, hover, access) = (ctx.id.to_owned(), self.hover.clone(), access.clone());
            slot = slot.on_hover_change(move |s: &mut S, inside, tx: &mut Tx| {
                if let Some(a) = &access { a(s).set_hovered(&id, inside); }
                match &hover {
                    Some(f) => f(s, &id, inside, tx),
                    None => tx.live_only(),
                }
            });
        }
        if ctx.window_drag {
            let pill = if ctx.decorated || tab::needs_client_messages(&slot) { pill.window_drag_thresholded() } else { pill.window_drag() };
            return (pill, slot.window_drag());
        }
        if let Some(slop) = ctx.click_slop { (pill, slot) = (pill.click_slop(slop), slot.click_slop(slop)); }
        {
            let (id, select, reveal, access) = (ctx.id.to_owned(), self.select.clone(), reveal.clone(), access.clone());
            let press = TxHandler::new(move |s: &mut S, tx: &mut Tx| {
                if let Some(a) = &access && a(s).take_swallowed_press(tx.press_point().is_some()) { tx.live_only(); return; }
                if let Some(f) = &select {
                    f(s, &id, tx);
                    tx.scroll_into_view_in(reveal.0.clone(), reveal.1.clone());
                }
            });
            (pill, slot) = (pill.on_press(press.clone()), slot.on_press(press));
        }
        if let Some(f) = self.double.clone() {
            let id = ctx.id.to_owned();
            let dbl = TxHandler::new(move |s: &mut S, tx: &mut Tx| f(s, &id, tx));
            (pill, slot) = (pill.on_double_press(dbl.clone()), slot.on_double_press(dbl));
        }
        if ctx.press_on_down || (ctx.drag_out && select_early && self.select.is_some()) {
            (pill, slot) = (pill.press_on_down(), slot.press_on_down());
        }
        if ctx.drag_out { return (pill, slot); }
        let Some(access) = access else { return (pill, slot) };

        let claim_threshold = lane.slop;
        let (id, select, reorder, drop_onto, tear, tear_move) = (
            ctx.id.to_owned(), self.select.clone(), self.reorder.clone(),
            self.drop_onto.clone(), self.tear_out.clone(), self.tear_move.clone(),
        );
        let target = tab::DragTarget { lane, vertical, row_h: ctx.row_h, select_early, active, scroll: ctx.scroll_key.to_owned(), auto: ctx.auto.clone() };
        let drag = DragHandler::new(move |s: &mut S, d: &mut Drag, tx: &mut Tx| match d.phase {
            Phase::Down => {
                if tab::drag_down(access(s), &target, d, &id, select.is_some(), tx)
                    && let Some(f) = &select
                {
                    f(s, &id, tx);
                    tx.scroll_into_view_in(reveal.0.clone(), reveal.1.clone());
                }
            }
            Phase::Move => {
                if let Some(mv) = tab::drag_move(access(s), &target, d, &id, reorder.is_some(), tear_move.is_some(), tx)
                    && let Some(f) = &tear_move
                {
                    f(s, mv, tx);
                }
            }
            Phase::Up => match tab::drag_up(access(s), d, target.select_early, tx) {
                Release::Click | Release::None => {}
                Release::Reorder { to } => {
                    if let Some(f) = &reorder
                        && let Some(ev) = auto_scroll::with_drop_onto_snapshot(&target.auto, |snap| drag::validate_tab_reorder(snap, &id, to))
                    {
                        f(s, ev, tx);
                    }
                    access(s).dropped();
                }
                Release::DropOnto(target_id) => {
                    let validated = auto_scroll::with_drop_onto_snapshot(&target.auto, |snap| {
                        drag::validate_drop_onto(snap, &id, &target_id)
                    });
                    if let Some(onto) = validated
                        && let Some(f) = &drop_onto
                    {
                        f(s, onto, tx);
                    }
                }
                Release::TearOut { offset } => {
                    if let Some(f) = &tear
                        && let Some(out) = auto_scroll::with_drop_onto_snapshot(&target.auto, |snap| {
                            drag::validate_tab_tear_out(snap, &id, offset, Some(d.window_point()), d.screen_point())
                        })
                    {
                        f(s, out, tx);
                    }
                }
                Release::GroupReorder(_) | Release::GroupTearOut(_) => {}
            },
        });
        (
            pill.claims_drag_axis(!vertical).drag_threshold(claim_threshold).on_drag_handler(drag.clone()),
            slot.claims_drag_axis(!vertical).drag_threshold(claim_threshold).on_drag_handler(drag),
        )
    }

    fn bind_group_header(&self, mut header: El, ctx: GroupBindCtx<'_>) -> El {
        let access = self.access.clone();
        if let Some(press) = self.group_press.clone() {
            let (id, access) = (ctx.lane.id.clone(), access.clone());
            header = header.on_press(move |s: &mut S, tx: &mut Tx| {
                if let Some(a) = &access && a(s).take_swallowed_click() {
                    tx.live_only();
                    return;
                }
                press(s, &id, tx);
            });
        }
        if let Some(slop) = ctx.click_slop { header = header.click_slop(slop); }
        let Some(access) = access else { return header };
        let (reorder, tear, tear_move) = (self.group_reorder.clone(), self.group_tear_out.clone(), self.group_tear_move.clone());
        let target = group::GroupDragTarget { lane: ctx.lane, vertical: ctx.vertical, scroll: ctx.scroll_key.to_owned(), auto: ctx.auto.clone() };
        header.on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| match d.phase {
            Phase::Down => group::drag_down(access(s), &target, d, tx),
            Phase::Move => {
                if let Some(mv) = group::drag_move(access(s), &target, d, reorder.is_some(), tear_move.is_some(), tx)
                    && let Some(f) = &tear_move
                {
                    f(s, mv, tx);
                }
            }
            Phase::Up => match group::drag_up(access(s), d, tx) {
                Release::GroupReorder(r) => {
                    if let Some(f) = &reorder
                        && let Some(ev) = auto_scroll::with_drop_onto_snapshot(&target.auto, |snap| drag::validate_group_reorder(snap, *r))
                    {
                        f(s, ev, tx);
                    }
                    access(s).dropped();
                }
                Release::GroupTearOut(t) => {
                    if let Some(f) = &tear
                        && let Some(out) = auto_scroll::with_drop_onto_snapshot(&target.auto, |snap| {
                            drag::validate_group_tear_out(snap, *t, Some(d.window_point()), d.screen_point())
                        })
                    {
                        f(s, out, tx);
                    }
                }
                Release::Click | Release::None | Release::Reorder { .. } | Release::DropOnto(_) | Release::TearOut { .. } => {}
            },
        })
    }

    fn bind_list_key(&self, list: El, ctx: layout::ListKeyCtx) -> El {
        let Some(reorder) = self.reorder.clone() else { return list };
        list.chain_on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
            if !ev.mods.alt || ev.mods.cmd || ev.mods.ctrl || ev.mods.logo {
                return false;
            }
            let delta: isize = match (ctx.vertical, &ev.key) {
                (true, Key::Up) => -1,
                (true, Key::Down) => 1,
                (false, Key::Left) => if tx.key_direction() == Direction::Rtl { 1 } else { -1 },
                (false, Key::Right) => if tx.key_direction() == Direction::Rtl { -1 } else { 1 },
                _ => return false,
            };
            if tx.focused() != Some("pill") { return false; }
            let Some((idx, wrapper, list_len)) = tx.focused_path().and_then(|p| focused_tab_in_list(p, &ctx.list_key, &ctx.ids)) else {
                return false;
            };
            let wrapper = wrapper.to_owned();
            let (lo, hi) = ctx.partitions[idx];
            if hi <= lo {
                return false;
            }
            let dst = (idx as isize + delta).clamp(lo as isize, (hi - 1) as isize) as usize;
            if dst != idx {
                let id = ctx.ids[idx].clone();
                let tab_key = ["t-", id.as_str()].concat();
                reorder(s, TabReorder { id, from: idx, to: dst }, tx);
                let scope = shifted_wrapper_path(&wrapper, list_len, dst as isize - idx as isize);
                tx.focus_in_path(scope, "pill", true);
                tx.scroll_into_view_in(ctx.scroll_key.clone(), tab_key);
            }
            true
        })
    }
}

/// A keyed strip of tabs: `TabStrip::new("tabs", TabOrientation::Horizontal).tabs(..)
/// .active(..).drag_state(&s.drag, |s| &mut s.drag).on_select(..).build(&kit)`.
///
/// Horizontal tabs are 28 points tall with 6 between them, share the strip from 224 points
/// down to 28 and then scroll; a 1.5 point separator stands between neighbours that aren't
/// active or hovered. In a `.window_drag()` titlebar the gaps between tabs, the bands above and
/// below them and the space after the trailing action move the window, as only the tabs and
/// buttons take presses. Vertical tabs fill the row with 3 points between them, each reaching
/// across half the gap so no press misses. Each tab is keyed `t-{id}`; a vertical tab's row as
/// drawn, without that reach, is keyed `t-{id}-pill`, for overlays anchored beside it.
///
/// A press selects a tab as the button goes down, so a drag carries the selected tab and the
/// release draws nothing ([`Self::select_on_drag_start`]); a press on the selected tab and a
/// press on a close button select nothing. Dragging 4 points along
/// the strip reorders, Escape puts the tab back, and with [`Self::tear_out`] dragging it off
/// the strip tears it out. A middle click closes a tab.
///
/// Draggable tab slots claim drags along the strip axis (`El::claims_drag_axis(!vertical)` with
/// the strip's [`Self::drag_threshold`]), so a decorated child chip declaring
/// `.claims_drag_axis(vertical).touch_drag_axis(vertical)` keeps across-strip drags and hands off
/// along-strip drags to tab reorder.
///
/// [`Self::breaks`] puts what is not a tab between the tabs (a group's header, a divider), and a
/// drag stays between two of them.
pub struct TabStrip<'a, S: 'static> {
    core: TabStripCore<'a>,
    handlers: TabHandlers<S>,
}

impl<'a, S: 'static> TabStrip<'a, S> {
    pub fn new(key: impl Into<String>, orientation: TabOrientation) -> Self {
        TabStrip {
            core: TabStripCore::new(key.into(), orientation),
            handlers: TabHandlers {
                access: None, select: None, close: None, double: None, hover: None, reorder: None,
                drop_onto: None, tear_out: None, tear_move: None, group_press: None, group_reorder: None,
                group_tear_out: None, group_tear_move: None,
            },
        }
    }
    pub fn tabs(mut self, tabs: impl IntoIterator<Item = TabItem<'a, S>>) -> Self {
        self.core.items.extend(tabs.into_iter().map(|t| t.core));
        self
    }
    /// The tabs, of which the strip builds only those it shows (`build(index)`), when there are
    /// more than [`BAND_PAST`]: the rest stand as empty space their length, so a strip of
    /// hundreds of tabs costs a frame what a screenful does. In place of [`Self::tabs`].
    pub fn lazy_tabs(mut self, slots: Vec<TabSlot<'a>>, mut build: impl FnMut(usize) -> TabItem<'a, S> + 'a) -> Self {
        self.core.lazy = Some((slots, Box::new(move |i| build(i).core)));
        self
    }
    /// What stands between the tabs and is not one ([`TabBreak`]): each break before the tab it
    /// names, several before one tab in the order given. A break has the strip's gap on each side
    /// a tab or another break stands on, and takes no part in the tabs' keys or count. The tabs
    /// between two breaks reorder only among themselves: a drag stops at a break. A horizontal
    /// tab right after a break has no separator before it.
    pub fn breaks(mut self, breaks: impl IntoIterator<Item = TabBreak>) -> Self {
        self.core.breaks.extend(breaks.into_iter().map(|b| b.core));
        self
    }
    /// Named groups of contiguous tabs ([`TabGroup`]): each group places a draggable header chip
    /// before its tabs. Dragging a group header reorders the entire group (header + member tabs,
    /// whether expanded or collapsed) across ungrouped tabs and other groups without splitting
    /// any group ([`Self::on_group_reorder`]), and with [`Self::tear_out`] dragging past the
    /// detach threshold tears out the whole group ([`Self::on_group_tear_out`],
    /// [`Self::on_group_tear_move`]). Single-tab reorders stay confined within their group (or
    /// outside groups).
    pub fn groups(mut self, groups: impl IntoIterator<Item = TabGroup>) -> Self {
        self.core.groups.extend(groups.into_iter().map(|g| g.core));
        self
    }
    /// A tab's height (default 28).
    pub fn row_height(mut self, points: f32) -> Self { self.core.row_height = Some(points.max(1.0)); self }
    /// Overrides the corner radius of tab pills in points (defaults to
    /// `Kit::metrics.tab_strip.radius` / `k.radius.md`).
    pub fn tab_radius(mut self, radius: f32) -> Self {
        self.core.tab_radius = Some(crate::tokens::metrics::non_neg(radius));
        self
    }
    crate::containers::scroll_bar_setters!(core.scroll_bar);
    /// Pointer travel (points) before a tab or group drag starts (default `4.0`), also forwarded
    /// as [`El::click_slop`] on tabs and group headers and [`El::drag_threshold`] for orthogonal
    /// child-chip drag handoff. Negative and non-finite values clamp to `0.0`.
    pub fn drag_threshold(mut self, points: f32) -> Self {
        self.core.drag_threshold = Some(if points.is_finite() && points > 0.0 { points } else { 0.0 });
        self
    }
    /// The strip's gestures, kept in the app's state; `access` finds them there. Without it the
    /// tabs select and close but don't drag, and closing doesn't lock their width.
    pub fn drag_state(mut self, state: &TabDragState, access: impl for<'s> Fn(&'s mut S) -> &'s mut TabDragState + 'static) -> Self {
        self.core.drag = Some(state.clone());
        self.handlers.access = Some(Rc::new(access));
        self
    }
    /// Fires when a dragged tab is released onto another drop-onto-eligible tab's middle band
    /// after dwell latches, instead of [`Self::on_reorder`].
    pub fn on_drop_onto(self, f: impl Fn(&mut S, TabDropOnto) + 'static) -> Self {
        self.on_drop_onto_tx(move |s, onto, _| f(s, onto))
    }
    builder_setters! {
        /// The selected tab, by id.
        [set] active(active_id: Option<&'a str>) => core.active;
        /// The points a horizontal strip has, trailing action included: `cx.layout_size(key)`'s
        /// width (the strip's root grows into the space it's given). It sets the tabs' shared
        /// width and density; without it they take their widest.
        [set] viewport_width(width: Option<f32>) => core.viewport;
        /// The overflow policy (default [`TabOverflow::HORIZONTAL_DEFAULT`] or
        /// [`TabOverflow::VERTICAL_DEFAULT`]).
        [some] overflow(policy: TabOverflow) => core.overflow;
        /// Sizes unpinned horizontal [`TabOverflow::ShrinkThenScroll`] tabs to their intrinsic
        /// title width (clamped to `[min_width, max_width]`), shrinking proportionally by excess
        /// above `min_width` before scrolling (default `false`, equal-width shares).
        [set] intrinsic_widths(enabled: bool) => core.intrinsic_widths;
        /// Narrowest horizontal tab at large text in points at text scale 1 (default `Some(TabOverflow::TITLE_FLOOR)`). `None` disables the floor.
        [set] title_floor(points: Option<f32>) => core.title_floor;
        /// Whether a horizontal strip overlays [`ScrollOverflow`](crate::ScrollOverflow) paging chevrons when overflowing (default `true`).
        [set] overflow_chevrons(on: bool) => core.chevrons;
        /// Whether an unconsumed plain vertical mouse wheel scrolls an overflowing horizontal strip
        /// sideways (default `true`; ignored on vertical strips). Pass `false` to opt out and let
        /// plain vertical wheels pass through to enclosing vertical scrollers (see
        /// [`El::scroll_x_wheel`]).
        [set] scroll_x_wheel(enabled: bool) => core.scroll_x_wheel;
        /// Enables `Alt+Arrow` and `Alt+Shift+Arrow` keyboard tab reordering within each tab's
        /// pin/break/group partition (default `true`). Requires [`Self::on_reorder`].
        [set] keyboard_reorder(enabled: bool) => core.keyboard_reorder;
        /// Minimum width (points) for unpinned horizontal tabs under [`TabOverflow::Scroll`] (default
        /// `28.0`, matching [`TabOverflow::HORIZONTAL_DEFAULT`]). Ignored for vertical strips and
        /// [`TabOverflow::ShrinkThenScroll`], whose variant carries its own bounds. When greater than
        /// [`Self::tab_max_width`] (or when `tab_max_width` is `NaN`), this minimum wins; a `NaN`
        /// minimum leaves the lower bound open.
        [some] tab_min_width(points: f32) => core.tab_min_width;
        /// Maximum width (points) for unpinned horizontal tabs under [`TabOverflow::Scroll`] (default
        /// `224.0`, matching [`TabOverflow::HORIZONTAL_DEFAULT`]; pass `f32::INFINITY` for uncapped
        /// content width). Ignored for vertical strips and [`TabOverflow::ShrinkThenScroll`].
        [some] tab_max_width(points: f32) => core.tab_max_width;
        /// Width (points) for pinned horizontal tabs under [`TabOverflow::Scroll`] (default `36.0`,
        /// matching [`TabOverflow::HORIZONTAL_DEFAULT`]). Ignored for vertical strips and
        /// [`TabOverflow::ShrinkThenScroll`].
        [some] pinned_tab_width(points: f32) => core.pinned_tab_width;
        /// Points between tabs (default 6 horizontal, 3 vertical).
        [some_max0] gap(points: f32) => core.gap;
        /// The font of the tab titles, in place of the kit's compact UI type at medium weight.
        /// [`TabItem::italic`] still applies on top of it; vertical tab subtitles keep the kit's
        /// compact UI type.
        ///
        /// Used verbatim without re-applying [`Kit::with_text_scale`]; derive it from `k.ty` (for
        /// example `k.ty.ui_compact` with the size and weight changed, or [`Kit::text`]) so it
        /// follows the app's text scale.
        [some] title_font(font: TextStyle) => core.title_font;
        /// Whether a press selects the tab as the button goes down, so a drag selects it too (default
        /// true, as tab-nav.tsx's onMouseDown does in either orientation), or the release does and
        /// a drag leaves the selection (for touch, where a long press opens a menu).
        [some] select_on_drag_start(on: bool) => core.select_on_drag_start;
        /// Lets a drag across the strip tear a tab out ([`Self::on_tear_out`]). Off by default, and
        /// never for the only tab unless [`TearOutSpec::lone`].
        [set] tear_out(spec: Option<TearOutSpec>) => core.tear;
        /// Opts the strip into dropping a dragged or incoming tab onto another tab's middle 50%
        /// band (default `false`). Override per tab with [`TabItem::allow_drop_onto`].
        [set] allow_drop_onto(allow: bool) => core.allow_drop_onto;
        /// Hover dwell duration before hovering an eligible tab's middle 50% band latches as a
        /// drop-onto target (default `300ms`; pass [`Duration::ZERO`] to latch immediately). Shared
        /// by in-strip drags and [`TabDragState::set_incoming`].
        [set] drop_onto_dwell(dwell: Duration) => core.drop_onto_dwell;
        /// Gives each tab `El::matched("{prefix}-{id}")`, so a tab flies between strips when the
        /// layout swaps one for another.
        [set] matched_prefix(prefix: Option<&'a str>) => core.matched;
        /// The spring tabs step aside on during a drag (default `SNAP`, 0.25 s). Drops, tabs opening and
        /// closing, and widths changing reflow on `REFLOW`.
        [set] reorder_spring(spring: Spring) => core.spring;
        /// An element right after the last horizontal tab (the new-tab button), outside the
        /// scrolling, with the space past it left bare.
        [some] trailing_action(action: El) => core.trailing;
        /// The trailing action's width, which the tabs leave it (default 28, a large icon button).
        [some_max0] trailing_width(points: f32) => core.trailing_width;
        /// The colour under the strip (default `bg_deep`), which a dragged tab and the close slot
        /// paint opaque.
        [some] fill(color: Color) => core.fill;
        /// The close button's glyph (default the kit's close glyph).
        [some] close_icon(icon: &'static Icon) => core.close_icon;
        /// Each tab's close button is a Tab stop after its tab with the kit's focus ring, as a web
        /// page's `<button>` is. Off, it's pointer only: the strip's arrows move between tabs.
        /// A primary pointer that can't hover (`@media (hover: none)`, `tab-nav.css`): every tab shows
        /// its close button on its painted slot, its status mark 16 points before it, and its title
        /// fades clear of both, as a hover shows them.
        [set] hover_none(on: bool) => core.hover_none;
        [set] close_tab_stop(on: bool) => core.close_tab_stop;
        /// Whether tabs without an explicit [`TabItem::help`] automatically show hover tooltips across
        /// the whole tab pill when their visible title label is truncated (or hidden/omitted on
        /// `Compact`, `IconOnly`, and pinned tabs), and on truncated vertical subtitles. Composes with
        /// [`TabItem::help_detail`] by prepending the full title as the first tooltip row. Suppressed
        /// while inline-editing via [`TabItem::editor`]. Default `true`; pass `false` for strips using
        /// a `HoverCard` or custom [`TabItem::decorate`] tips.
        [set] help_when_truncated(enabled: bool) => core.help_when_truncated;
        /// What a busy tab shows (default the kit's spinner at 14 points).
        [some] busy_indicator(f: fn(&Kit) -> El) => core.busy;
        /// Whether the kit's busy indicator keeps sweeping while the window reduces motion
        /// ([`crate::Spinner::essential`]); off by default. A custom [`Self::busy_indicator`]
        /// decides for itself, whichever is set first.
        [set] busy_essential(on: bool) => core.busy_essential;
        /// The tab list's accessible name (default "Tabs").
        /// What a screen reader hears of each tab beyond its title, in the app's language: its
        /// close button's name and its status. English by default.
        [set] words(words: TabWords) => core.words;
        [into] label(label: impl Into<String>) => core.label;
        [rc] on_select(f: impl Fn(&mut S, &str, &mut Tx) + 'static) => handlers.select;
        /// The close button, a middle click.
        [rc] on_close(f: impl Fn(&mut S, &str, &mut Tx) + 'static) => handlers.close;
        [rc] on_double_click(f: impl Fn(&mut S, &str, &mut Tx) + 'static) => handlers.double;
        /// The pointer entering (`true`) and leaving a tab. The strip draws its hover by hover
        /// groups, so a handler that changes nothing the view draws says `tx.live_only()`, and the
        /// hover runs no view; without a handler it never does.
        [rc] on_hover(f: impl Fn(&mut S, &str, bool, &mut Tx) + 'static) => handlers.hover;
        [rc] on_reorder(f: impl Fn(&mut S, TabReorder, &mut Tx) + 'static) => handlers.reorder;
        /// Like [`Self::on_drop_onto`], passing [`Tx`] so the handler can control motion or side
        /// effects in the same transaction.
        [rc] on_drop_onto_tx(f: impl Fn(&mut S, TabDropOnto, &mut Tx) + 'static) => handlers.drop_onto;
        [rc] on_tear_out(f: impl Fn(&mut S, TabTearOut, &mut Tx) + 'static) => handlers.tear_out;
        /// Each move of a torn-out tab, and its return to the strip, while the button is still down.
        [rc] on_tear_move(f: impl Fn(&mut S, TabTearMove, &mut Tx) + 'static) => handlers.tear_move;
        /// A click (without dragging) on a [`TabGroup`]'s header chip — for example, to toggle
        /// [`TabGroup::collapsed`].
        [rc] on_group_press(f: impl Fn(&mut S, &str, &mut Tx) + 'static) => handlers.group_press;
        /// A drop that moved a [`TabGroup`] to a new position in the strip.
        [rc] on_group_reorder(f: impl Fn(&mut S, TabGroupReorder, &mut Tx) + 'static) => handlers.group_reorder;
        /// A [`TabGroup`] dragged past the tear-out threshold and released.
        [rc] on_group_tear_out(f: impl Fn(&mut S, TabGroupTearOut, &mut Tx) + 'static) => handlers.group_tear_out;
        /// Each move of a torn-out [`TabGroup`], and its return to the strip, while the button is still down.
        [rc] on_group_tear_move(f: impl Fn(&mut S, TabGroupTearMove, &mut Tx) + 'static) => handlers.group_tear_move;
    }

    /// The strip. A torn-out tab stays inside the strip's clip; [`Self::build_layered`] lifts it out.
    pub fn build(self, k: &Kit) -> El { self.core.assemble(k, None, &self.handlers) }

    /// The strip, with a torn-out tab floating over the window in `layer`, which the view mounts
    /// at its root with [`crate::root`] as it does popovers and menus.
    pub fn build_layered(self, k: &Kit, layer: &mut Vec<El>) -> El { self.core.assemble(k, Some(layer), &self.handlers) }
}
