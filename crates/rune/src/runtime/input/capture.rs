//! The pointer's hold on an element: the primary (or an extra) button's press from down to up,
//! and the secondary button's beside it. A held press keeps what only it has (where and when it
//! went down, whether it's still inside its element or a scroll cancelled it, whether it
//! travelled past the click slop, whether it's the second of a double press, an armed OS drag,
//! the link it began on),
//! so none of it outlives the release. Between presses only the first click of a possible
//! double press is kept. The input routes in `pointer.rs`, `gesture.rs`, `secondary.rs` and
//! `selection/click.rs` drive it.
use rune_motion::NodeId;

mod stamp;
pub(in crate::runtime) use stamp::InteractionStamp;

use crate::PointerButton;
use crate::el::Drag;
use crate::runtime::types::TreeState;

/// Where a held press stands against its element: a browser's `:active` while it's inside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hit {
    /// It follows the pointer: `inside` its element or moved off it (back on, it's inside
    /// again), and whether it's the `second` press of a double press.
    Tracking { inside: bool, second: bool },
    /// A scroll under the press ([`Runtime::scroll_cancels_press`]), or a touch drag off a text
    /// input, let go of it: the release presses nothing, wherever the pointer is, and pairs with
    /// no other press.
    Cancelled,
}

/// What happens to a held press against its element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HitEvent {
    /// The pointer moved, to `inside` the element or off it.
    Moved { inside: bool },
    /// Something under the press let go of it.
    Cancel,
}

impl Hit {
    /// A press that just went down, inside its element.
    pub(crate) const fn down(second: bool) -> Hit { Hit::Tracking { inside: true, second } }

    /// Where the press stands after `event`. A cancelled press stays cancelled.
    #[must_use]
    pub(crate) fn step(self, event: HitEvent) -> Hit {
        match (self, event) {
            (Hit::Tracking { second, .. }, HitEvent::Moved { inside }) => Hit::Tracking { inside, second },
            (Hit::Cancelled, HitEvent::Moved { .. }) | (_, HitEvent::Cancel) => Hit::Cancelled,
        }
    }

    /// Inside its element (whatever the window).
    pub(crate) fn inside(self) -> bool { matches!(self, Hit::Tracking { inside: true, .. }) }

    /// The second press of a double press that still follows the pointer.
    pub(crate) fn second(self) -> bool { matches!(self, Hit::Tracking { second: true, .. }) }
}

/// The first click of a possible double press: the element, its down time, point and modality.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FirstClick {
    pub(crate) path: String,
    pub(crate) at: f64,
    pub(crate) point: (f32, f32),
    pub(crate) touch: bool,
}

/// A press the pointer holds on element `path`.
#[derive(Clone)]
pub(crate) struct Held {
    pub(crate) path: String,
    /// The `Phase::Down` its drags carry on from.
    pub(crate) drag: Drag,
    pub(crate) button: PointerButton,
    /// Where (window points) and when (`now_clock`) it went down.
    pub(crate) at: (f32, f32),
    pub(crate) down_at: f64,
    pub(crate) hit: Hit,
    /// It travelled past its click slop: it isn't a click of a double press, nor a press on an element that drags.
    pub(crate) moved: bool,
    /// Its element's `El::click_slop` under a mouse/pen (`None` keeps `CLICK_SLOP`; unused for touch).
    pub(crate) click_slop: Option<f32>,
    /// It's on a `drag_out` element and hasn't crossed this threshold (points) yet.
    pub(crate) drag_out: Option<f32>,
    /// The pointer left the window while it held; the leave lands on release.
    pub(crate) left: bool,
    /// The link of its text it began on: a release on the same link activates it.
    pub(crate) link: Option<usize>,
    /// It ran its element's `on_press` as it went down (`El::press_on_down`): its release
    /// runs nothing.
    pub(crate) pressed_on_down: bool,
    pub(crate) touch: bool,
    /// The `on_drag` handler that began this drag, kept so a cancel still reaches it if the
    /// element leaves the tree or stops dragging.
    pub(crate) drag_handler: Option<crate::el::DragFn>,
    /// Ancestor `El::claims_drag_axis` decision state for this press.
    pub(crate) claim: super::pointer::claim::DragClaim,
    /// Whether the mouse press that started this gesture activated the window (`None` for touch).
    pub(crate) activation: Option<crate::PressActivation>,
    /// Rolling 2D pointer velocity history in logical window points per second.
    pub(crate) vel: super::pointer::velocity::DragVelocity,
}

impl std::fmt::Debug for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Held")
            .field("path", &self.path)
            .field("drag", &self.drag)
            .field("button", &self.button)
            .field("at", &self.at)
            .field("down_at", &self.down_at)
            .field("hit", &self.hit)
            .field("moved", &self.moved)
            .field("click_slop", &self.click_slop)
            .field("drag_out", &self.drag_out)
            .field("left", &self.left)
            .field("link", &self.link)
            .field("pressed_on_down", &self.pressed_on_down)
            .field("touch", &self.touch)
            .field("drag_handler", &self.drag_handler.is_some())
            .field("claim", &self.claim)
            .field("activation", &self.activation)
            .field("vel", &self.vel)
            .finish()
    }
}

impl Held {
    /// A press that just went down at `at`, inside its element and still.
    pub(crate) fn new(path: String, drag: Drag, button: PointerButton, at: (f32, f32), down_at: f64, second: bool, drag_out: Option<f32>) -> Self {
        Self { path, drag, button, at, down_at, hit: Hit::down(second), moved: false, click_slop: None, drag_out, left: false, link: None, pressed_on_down: false, touch: false, drag_handler: None, claim: Default::default(), activation: None, vel: super::pointer::velocity::DragVelocity::new(down_at, down_at, false) }
    }
    pub(crate) fn inside(&self) -> bool { self.hit.inside() && !self.left }
    /// `point` is within this press's movement drift slop (`TOUCH_SLOP` for touch, else `click_slop` or `CLICK_SLOP`).
    pub(crate) fn within_slop(&self, point: (f32, f32)) -> bool { super::press_run::within_drag_slop_of(self.at, point, self.touch, self.click_slop) }
    /// Began on link `link` of its text.
    pub(crate) fn on_link(self, link: Option<usize>) -> Self { Self { link, ..self } }
    /// Ran its element's `on_press` as it went down.
    pub(crate) fn pressed_on_down(self, pressed_on_down: bool) -> Self { Self { pressed_on_down, ..self } }
    /// Started an `on_drag` gesture on `drag_handler`.
    pub(crate) fn drag_handler(self, drag_handler: Option<crate::el::DragFn>) -> Self { Self { drag_handler, ..self } }
    /// Records whether the mouse press that started this gesture activated the window.
    pub(crate) fn activation(self, activation: Option<crate::PressActivation>) -> Self { Self { activation, ..self } }
    /// Anchors the drag velocity tracker on the active input clock.
    pub(crate) fn velocity(self, vel: super::pointer::velocity::DragVelocity) -> Self { Self { vel, ..self } }
}

#[derive(Clone, Debug)]
pub(crate) enum Press {
    Up { first: Option<FirstClick> },
    Held(Box<Held>),
}

impl Default for Press {
    fn default() -> Self { Self::Up { first: None } }
}

impl Press {
    pub(crate) fn held(&self) -> Option<&Held> {
        match self {
            Self::Held(h) => Some(h),
            Self::Up { .. } => None,
        }
    }

    pub(crate) fn held_mut(&mut self) -> Option<&mut Held> {
        match self {
            Self::Held(h) => Some(h),
            Self::Up { .. } => None,
        }
    }

    pub(crate) fn path(&self) -> Option<&str> { self.held().map(|h| h.path.as_str()) }

    pub(crate) fn is_held(&self) -> bool { matches!(self, Self::Held(_)) }

    /// Held, and inside its element.
    pub(crate) fn inside(&self) -> bool { self.held().is_some_and(Held::inside) }

    /// Lets go of a held press without a click to pair: a cancel, a drag-out taking the pointer,
    /// a modal opening. Returns it.
    pub(crate) fn drop_held(&mut self) -> Option<Box<Held>> {
        match std::mem::take(self) {
            Self::Held(h) => Some(h),
            up => {
                *self = up;
                None
            }
        }
    }

    /// The release: back up, with `first` the click a next press may pair with. Returns the
    /// press that was held.
    pub(crate) fn release(&mut self, first: Option<FirstClick>) -> Option<Box<Held>> {
        let held = self.drop_held()?;
        *self = Self::Up { first };
        Some(held)
    }

    /// A new press takes the place of whatever came before: the first click it may pair with.
    pub(crate) fn take_first(&mut self) -> Option<FirstClick> {
        match self {
            Self::Up { first } => first.take(),
            Self::Held(_) => None,
        }
    }

    pub(crate) fn hold(&mut self, held: Held) { *self = Self::Held(Box::new(held)); }
}

/// Which kind of link a secondary press began on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SecondaryLink {
    /// Explicit `El::on_link_secondary` handler: wins over ancestors and claims `"app"` on web.
    Explicit(usize),
    /// Default Open Link / Copy Link menu: yields to ancestors and leaves web mouse right-clicks
    /// to the browser's `<a href>` menu.
    Default(usize),
}

/// The secondary button's hold: the element whose menu it opens on release, the link of its
/// text it began on (`on_link_secondary` or default link menu), and whether the pointer left
/// the window meanwhile.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum Secondary {
    #[default]
    Up,
    Held { path: String, link: Option<SecondaryLink>, left: bool, activation: Option<crate::PressActivation> },
    /// An outside secondary press dismissed (or was swallowed by) an active modal; release does
    /// nothing, and on web `secondary_claim()` returns `"app"` so the browser's own context menu
    /// stays closed.
    Dismissed,
    /// An outside secondary press dismissed a `click_outside` modal (a Windows menu by default,
    /// or any modal with `El::modal_secondary_repost(true)`) and will repost to what lies under
    /// it once the dismissal commits and rebuilds hit-testing.
    DismissRepost { modal: String, outer: Option<String>, down: (f32, f32), left: bool, activation: Option<crate::PressActivation> },
}

/// The middle or secondary button held where the primary isn't: the element it shows pressed
/// ([`El::press`](crate::El::press)) while the pointer is over it, as a browser sets `:active`
/// for a press of any button. It's the element a primary press there would take; it hears
/// nothing, and the release lets go of it.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum Tint {
    #[default]
    Up,
    Held { path: String, button: PointerButton },
}

impl Tint {
    pub(crate) fn path(&self) -> Option<&str> {
        match self {
            Self::Held { path, .. } => Some(path),
            Self::Up => None,
        }
    }

    /// `button` came up: it lets go if it's the one holding.
    pub(crate) fn release(&mut self, button: PointerButton) {
        if matches!(self, Self::Held { button: b, .. } if *b == button) { *self = Self::Up; }
    }
}

impl Secondary {
    pub(crate) fn path(&self) -> Option<&str> {
        match self {
            Self::Held { path, .. } => Some(path),
            Self::Up | Self::Dismissed | Self::DismissRepost { .. } => None,
        }
    }

    pub(crate) fn is_held(&self) -> bool { matches!(self, Self::Held { .. }) }

    pub(crate) fn is_captured(&self) -> bool {
        matches!(self, Self::Held { .. } | Self::DismissRepost { .. })
    }
}

/// Ownership of an active phased gesture (`!MagnifyEvent::wheel`, `RotateEvent`, or
/// handler-only touchscreen `WheelEvent`), locked from `GesturePhase::Began` until
/// `GesturePhase::Ended` (or pointer cancel / stage clear). Unphased `Moved` events (including
/// `Ctrl + wheel` with `wheel: true`) bypass this lock.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum GestureOwner {
    /// No phased gesture is active on this channel.
    #[default]
    Idle,
    /// Handler at `path` accepted `Began` and receives `Moved` and `Ended` in its own local
    /// coordinates even if the midpoint or cursor leaves its bounds.
    Owned(String),
    /// `Began` had no accepting handler (or the owning handler disappeared or declined); later
    /// `Moved` and `Ended` of this gesture are ignored until `Ended` returns to `Idle`.
    Declined,
}

/// Independent per-channel gesture owner locks stored on [`PointerState`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct GestureOwners {
    pub(crate) magnify: GestureOwner,
    pub(crate) rotate: GestureOwner,
    pub(crate) touch_wheel: GestureOwner,
}

impl GestureOwners {
    #[inline]
    pub(crate) fn clear(&mut self) {
        self.magnify = GestureOwner::Idle;
        self.rotate = GestureOwner::Idle;
        self.touch_wheel = GestureOwner::Idle;
    }
}

/// Basis for caching [`crate::el::HoverSnapshot`] on [`PointerState`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::runtime) struct HoverBasis {
    pub(in crate::runtime) commits: u64,
    pub(in crate::runtime) commit_gen: u64,
    pub(in crate::runtime) nodes_gen: u64,
    pub(in crate::runtime) hit_geom_gen: u64,
    pub(in crate::runtime) built: bool,
    pub(in crate::runtime) pos: Option<(u32, u32)>,
    pub(in crate::runtime) pressing: bool,
    pub(in crate::runtime) press_inside: bool,
    pub(in crate::runtime) secondary_held: bool,
    pub(in crate::runtime) captured: Option<String>,
    pub(in crate::runtime) held: bool,
    pub(in crate::runtime) modal: Option<usize>,
}

pub(in crate::runtime) type LastBuiltHover = (Option<(u32, u32)>, std::rc::Rc<crate::el::HoverSnapshot>);

/// Cached [`crate::el::HoverSnapshot`] plus the last snapshot computed on built frame geometry and
/// reusable paint-rank scratch for `collect_keyed_descendants`.
#[derive(Default)]
pub(in crate::runtime) struct HoverCache {
    pub(in crate::runtime) basis: Option<HoverBasis>,
    pub(in crate::runtime) snapshot: Option<std::rc::Rc<crate::el::HoverSnapshot>>,
    pub(in crate::runtime) last_built: Option<LastBuiltHover>,
    pub(in crate::runtime) rank_scratch: Vec<u32>,
    #[cfg(test)]
    pub(in crate::runtime) recomputes: usize,
}

/// Currently hovered link reported to a text node's [`crate::El::on_link_hover`] handler.
#[derive(Clone)]
pub(in crate::runtime) struct HoveredLink {
    pub(in crate::runtime) path: String,
    pub(in crate::runtime) node_id: crate::NodeId,
    pub(in crate::runtime) link_index: usize,
    pub(in crate::runtime) link_id: String,
    pub(in crate::runtime) handler: crate::el::LinkHoverFn,
}

/// Pointer position, button capture, hover/tooltip tracking, touch, autoscroll, file drops and OS
/// drag-out sessions owned by [`crate::runtime::RuntimeCore`]. Ordered hot-first under
/// `#[repr(C)]` so pointer position, press capture and hover state sit together at offset 0.
#[repr(C)]
pub(in crate::runtime) struct PointerState {
    pub(in crate::runtime) pos: Option<(f32, f32)>,
    /// A press or blur stopped the waits to report an enter; the pointer's next move restarts them.
    pub(in crate::runtime) hover_paused: bool,
    /// The host starts OS drags, so `drag_out` elements start one (headless tools act as one).
    pub(in crate::runtime) os_drag: bool,
    /// Distinct bits for currently held named mouse buttons (Primary..Forward), for
    /// `PointerEvent::pressing` and `El::on_any_press` chord suppression.
    buttons_down: u8,
    pub(in crate::runtime) hovered: Option<String>,
    /// Elements with `on_hover_change` that the pointer is inside.
    pub(in crate::runtime) hover_within: Vec<String>,
    /// Hover waiting out layout motion under a still pointer.
    pub(super) hover_hold: crate::runtime::hover::HoverHold,
    /// The press the pointer holds, or the click a next press may pair with
    /// (`runtime/input/capture.rs`).
    pub(super) press: Press,
    /// The secondary button's press, held beside it.
    secondary: Secondary,
    /// The middle or secondary button's pressed look (`capture::Tint`).
    tint: Tint,
    /// Elements with `hover_delays`: which heard the enter, and which wait out a delay.
    pub(in crate::runtime) hover_delays: crate::runtime::hover_delay::HoverDelays,
    /// `on_hover_change` handlers of elements that left the tree, owed their queued leave.
    hover_gone: Vec<(String, crate::el::WindowFocusFn)>,
    /// Currently hovered link reported to a text node's `on_link_hover` handler.
    pub(in crate::runtime) link_hover: Option<Box<HoveredLink>>,
    /// `on_link_hover` handlers of elements whose leave was queued when they left or switched.
    link_hover_gone: Vec<(String, crate::el::LinkHoverFn)>,
    /// `on_drag` handlers of cancelled drags, kept so the queued cancelled `Up` still reaches them.
    drag_gone: Vec<(String, crate::el::DragFn)>,
    /// The presses counted into `Drag::clicks`.
    press_clicks: crate::runtime::press_run::PressRun,
    /// The held press's drag repeat (`Tx::drag_repeat_after`).
    pub(super) press_repeat: crate::runtime::press_repeat::PressRepeat,
    drag_data: f32,
    drag_data_xy: [f32; 2],
    drag_data_rect: [f32; 4],
    /// The middle button's autoscroll (`runtime/input/autoscroll.rs`).
    pub(super) autoscroll: crate::runtime::autoscroll::Autoscroll,
    /// The finger that is down and the viewport a touch holds (`runtime/input/touch.rs`).
    pub(super) touch: crate::runtime::touch_input::Touch,
    pub(super) long_press: super::long_press::LongPressState,
    /// `El::help` tooltips.
    pub(super) help: crate::runtime::help::HelpState,
    /// Files dragged over the window from another app (`drop_dispatch`).
    pub(super) file_drag: crate::runtime::drop_dispatch::FileDrag,
    /// In-app typed payload drag and drop state (`runtime/input/app_drag.rs`).
    pub(in crate::runtime) app_drag: crate::runtime::app_drag::AppDragState,
    pub(in crate::runtime) drag_out_request: Option<crate::drag_out::DragOutStart>,
    /// How OS drags ended, filled by the host's session callbacks between frames.
    pub(in crate::runtime) drag_ends: crate::drag_out::DragEnds,
    /// Drag-outs whose `on_drag_start` ran and whose `on_drag_end` hasn't yet.
    pub(in crate::runtime) drags_open: usize,
    /// Currently held `PointerButton::Other(n)` ids (empty unless an extra button is held).
    other_buttons_down: Vec<u16>,
    /// Declarative pointer-lock state machine (`runtime/input/pointer_lock.rs`).
    pub(super) pointer_lock: super::pointer_lock::PointerLock,
    /// Locked owners for phased magnify, rotate, and touch-wheel gestures (`runtime/input/gesture.rs`).
    pub(super) gesture_owners: GestureOwners,
    /// Active composable `GestureArena` hit-chain session (`runtime/input/arena/dispatch.rs`).
    pub(super) gesture_arena: super::arena::GestureArenaState,
    /// Path of the topmost live hover hit (`top_hover_hit`), held across `HoverHold`.
    pub(in crate::runtime) hover_hit: Option<String>,
    /// Marked when pointer/capture/hover state mutates before `update_interaction` runs.
    pub(in crate::runtime) hover_dirty: bool,
    /// Inputs observed at the last completed `update_interaction` pass.
    pub(in crate::runtime) last_interaction: Option<InteractionStamp>,
    /// Cached `Tx::hovered` / `Tx::is_hovered` snapshot keyed by pointer, capture, modal and build.
    pub(in crate::runtime) hover_cache: std::cell::RefCell<HoverCache>,
    pub(in crate::runtime) cursor_override: Option<crate::Cursor>,
    pub(in crate::runtime) hook_pointer: Option<(f32, f32)>,
    pub(in crate::runtime) telemetry: super::pointer::TelemetryState,
}

impl PointerState {
    pub(in crate::runtime) fn rest(&mut self) {
        use crate::runtime::rest::shrink_vec;
        shrink_vec(&mut self.hover_within, 16);
        shrink_vec(&mut self.hover_gone, 8);
        shrink_vec(&mut self.link_hover_gone, 8);
        shrink_vec(&mut self.other_buttons_down, 8);
        shrink_vec(&mut self.hover_hold.shared_hovered, 8);
    }

    // Single-caller constructor for `RuntimeCore::new`; inlined so it stays in its caller's
    // codegen unit instead of shifting partitioning and dropping inlining in the paint walk.
    #[inline]
    pub(in crate::runtime) fn new() -> Self {
        Self {
            pos: None,
            press: Default::default(),
            secondary: Default::default(),
            tint: Default::default(),
            press_clicks: Default::default(),
            press_repeat: Default::default(),
            drag_data: 0.0,
            drag_data_xy: [0.0; 2],
            drag_data_rect: [0.0; 4],
            autoscroll: Default::default(),
            touch: Default::default(),
            long_press: Default::default(),
            hovered: None,
            hover_within: Vec::new(),
            hover_gone: Vec::new(),
            link_hover: None,
            link_hover_gone: Vec::new(),
            drag_gone: Vec::new(),
            hover_delays: Default::default(),
            hover_paused: false,
            hover_hold: Default::default(),
            help: Default::default(),
            file_drag: Default::default(),
            app_drag: crate::runtime::app_drag::AppDragState::new(),
            os_drag: true,
            buttons_down: 0,
            drag_out_request: None,
            drag_ends: Default::default(),
            drags_open: 0,
            other_buttons_down: Vec::new(),
            pointer_lock: super::pointer_lock::PointerLock::new(),
            gesture_owners: GestureOwners::default(),
            gesture_arena: super::arena::GestureArenaState::default(),
            hover_hit: None,
            hover_dirty: true,
            last_interaction: None,
            hover_cache: std::cell::RefCell::new(HoverCache::default()),
            cursor_override: None,
            hook_pointer: None,
            telemetry: Default::default(),
        }
    }

    /// Drops any cached hover snapshot (called when the pointer leaves or a modal cancels hover).
    #[inline]
    pub(in crate::runtime) fn clear_hover_cache(&self) {
        let mut cache = self.hover_cache.borrow_mut();
        cache.basis = None;
        cache.snapshot = None;
        cache.last_built = None;
        cache.rank_scratch.clear();
        if cache.rank_scratch.capacity() > 4096 {
            cache.rank_scratch.shrink_to(256);
        }
    }

    #[inline]
    pub(in crate::runtime) fn hover_held(&self) -> bool {
        self.hover_hold.held()
    }

    const BTN_PRIMARY: u8 = 1 << 0;
    const BTN_SECONDARY: u8 = 1 << 1;
    const BTN_MIDDLE: u8 = 1 << 2;
    const BTN_BACK: u8 = 1 << 3;
    const BTN_FORWARD: u8 = 1 << 4;

    #[inline]
    const fn button_bit(button: PointerButton) -> u8 {
        match button {
            PointerButton::Primary => Self::BTN_PRIMARY,
            PointerButton::Secondary => Self::BTN_SECONDARY,
            PointerButton::Middle => Self::BTN_MIDDLE,
            PointerButton::Back => Self::BTN_BACK,
            PointerButton::Forward => Self::BTN_FORWARD,
            PointerButton::Other(_) => 0,
        }
    }

    /// Whether any mouse button is currently held down anywhere in the window.
    #[inline]
    pub(in crate::runtime) fn any_button_down(&self) -> bool {
        self.buttons_down != 0 || !self.other_buttons_down.is_empty()
    }

    #[inline]
    pub(in crate::runtime) fn note_button_down(&mut self, button: PointerButton) {
        if button != PointerButton::Primary { self.long_press.disarm_mouse(); }
        if let PointerButton::Other(id) = button {
            if !self.other_buttons_down.contains(&id) {
                self.other_buttons_down.push(id);
            }
        } else {
            self.buttons_down |= Self::button_bit(button);
        }
    }

    #[inline]
    pub(in crate::runtime) fn note_button_up(&mut self, button: PointerButton) {
        if let PointerButton::Other(id) = button {
            self.other_buttons_down.retain(|&b| b != id);
        } else {
            self.buttons_down &= !Self::button_bit(button);
        }
    }

    #[inline]
    pub(in crate::runtime) fn clear_buttons_down(&mut self) {
        self.buttons_down = 0;
        self.other_buttons_down.clear();
    }

    #[inline]
    pub(in crate::runtime) fn pos(&self) -> Option<(f32, f32)> { self.pos }

    /// A press on an element is held (the hand drives whatever follows it).
    #[inline]
    pub(in crate::runtime) fn pressing(&self) -> bool { self.press.is_held() }

    /// A button holds the pointer: the OS keeps sending its moves to this window, and a leave
    /// waits for the release.
    #[inline]
    pub(in crate::runtime) fn captured(&self) -> bool {
        self.press.is_held() || self.secondary.is_captured() || self.tint.path().is_some() || self.app_drag.owns_active() || self.long_press.has_active_drag() || self.gesture_arena.has_mouse_contact()
    }

    #[inline]
    pub(in crate::runtime) fn captured_path(&self) -> Option<&str> {
        self.press
            .path()
            .or_else(|| self.long_press.active_drag_path())
            .or_else(|| self.secondary.path())
    }

    #[inline]
    pub(in crate::runtime) fn press_inside(&self) -> bool { self.press.inside() }

    #[inline]
    pub(in crate::runtime) fn press_held(&self) -> Option<&Held> { self.press.held() }

    #[inline]
    pub(in crate::runtime) fn hold_press(&mut self, held: Held) {
        self.press.hold(held);
        self.hover_dirty = true;
    }
    pub(in crate::runtime) fn clear_press_link(&mut self) { if let Some(h) = self.press.held_mut() { h.link = None; } }

    /// Whether the pointer left the window while a press holds capture.
    #[inline]
    pub(in crate::runtime) fn left(&self) -> bool {
        self.press.held().is_some_and(|h| h.left)
            || matches!(self.secondary, Secondary::Held { left: true, .. } | Secondary::DismissRepost { left: true, .. })
            || self.long_press.active_left()
    }

    /// The pointer left the window (`true`) or came back (`false`) while a press holds it.
    #[inline]
    pub(super) fn set_left(&mut self, out: bool) {
        if let Some(held) = self.press.held_mut() { held.left = out; }
        self.long_press.set_active_left(out);
        match &mut self.secondary {
            Secondary::Held { left, .. } | Secondary::DismissRepost { left, .. } => *left = out,
            Secondary::Up | Secondary::Dismissed => {}
        }
        self.hover_dirty = true;
    }

    /// The host moved its window by `(dx, dy)` points under a still pointer.
    #[inline]
    pub(in crate::runtime) fn window_moved(&mut self, dx: f32, dy: f32) {
        if let Some((x, y)) = self.pos { self.pos = Some((x - dx, y - dy)); }
        if let Some(held) = self.press.held_mut() { held.at = (held.at.0 - dx, held.at.1 - dy); }
        self.long_press.window_moved(dx, dy);
        self.gesture_arena.window_moved(dx, dy);
        if let Secondary::DismissRepost { down, .. } = &mut self.secondary { *down = (down.0 - dx, down.1 - dy); }
        self.hover_dirty = true;
    }

    /// The button is up, so the held press can no longer start a drag-out; it stays a press.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[inline]
    pub(in crate::runtime) fn disarm_drag_out(&mut self) {
        if let Some(held) = self.press.held_mut() { held.drag_out = None; }
    }

    #[cfg(all(test, target_os = "macos"))]
    #[inline]
    pub(in crate::runtime) fn end_click_run(&mut self) {
        self.press_clicks.clear();
        self.press.take_first();
    }

    #[inline]
    pub(super) fn drag_data(&self) -> f32 { self.drag_data }

    #[inline]
    pub(super) fn set_drag_data(&mut self, data: f32) { self.drag_data = data; }

    #[inline]
    pub(super) fn drag_data_xy(&self) -> [f32; 2] { self.drag_data_xy }

    #[inline]
    pub(super) fn set_drag_data_xy(&mut self, data: [f32; 2]) { self.drag_data_xy = data; }

    #[inline]
    pub(super) fn drag_data_rect(&self) -> [f32; 4] { self.drag_data_rect }

    #[inline]
    pub(super) fn set_drag_data_rect(&mut self, data: [f32; 4]) { self.drag_data_rect = data; }

    #[inline]
    pub(super) fn tint_path(&self) -> Option<&str> { self.tint.path() }

    #[inline]
    pub(super) fn set_tint(&mut self, tint: Tint) { self.tint = tint; self.hover_dirty = true; }

    #[inline]
    pub(super) fn release_tint(&mut self, button: PointerButton) { self.tint.release(button); self.hover_dirty = true; }

    #[inline]
    pub(super) fn clear_tint(&mut self) { self.tint = Tint::Up; self.hover_dirty = true; }

    #[inline]
    pub(super) fn press_click(&mut self, path: &str, button: PointerButton, now: f64, at: (f32, f32), interval: f64, touch: bool) -> u32 {
        self.press_clicks.press_button(path, button, now, at, interval, touch)
    }

    #[inline]
    pub(super) fn clear_press_clicks(&mut self) { self.press_clicks.clear(); }

    #[inline]
    pub(super) fn push_hover_gone(&mut self, path: String, f: crate::el::WindowFocusFn) {
        self.hover_gone.push((path, f));
    }

    #[inline]
    pub(super) fn take_hover_gone(&mut self, path: &str) -> Option<crate::el::WindowFocusFn> {
        self.hover_gone.iter().position(|g| g.0 == path).map(|i| self.hover_gone.swap_remove(i).1)
    }

    #[inline]
    pub(in crate::runtime) fn push_link_hover_gone(&mut self, path: String, f: crate::el::LinkHoverFn) {
        self.link_hover_gone.push((path, f));
    }

    #[inline]
    pub(in crate::runtime) fn take_link_hover_gone(&mut self, path: &str) -> Option<crate::el::LinkHoverFn> {
        self.link_hover_gone.iter().position(|g| g.0 == path).map(|i| self.link_hover_gone.swap_remove(i).1)
    }

    #[inline]
    pub(super) fn push_drag_gone(&mut self, path: String, f: crate::el::DragFn) {
        self.drag_gone.push((path, f));
    }

    #[inline]
    pub(super) fn take_drag_gone(&mut self, path: &str) -> Option<crate::el::DragFn> {
        self.drag_gone.iter().position(|g| g.0 == path).map(|i| self.drag_gone.swap_remove(i).1)
    }

    #[inline]
    pub(super) fn peek_drag_gone(&self, path: &str) -> Option<crate::el::DragFn> {
        self.drag_gone.iter().find(|g| g.0 == path).map(|g| g.1.clone())
    }

    #[cfg(all(test, target_os = "macos"))]
    #[inline]
    pub(super) fn clear_drag_gone(&mut self) {
        self.drag_gone.clear();
    }

    /// Follows a held press or active `on_long_press_drag` whose path shifted across an unkeyed
    /// ancestor's sibling change.
    pub(in crate::runtime) fn rebind_press_path(&mut self, next: &str) {
        if let Some(held) = self.press.held_mut() {
            let old = std::mem::replace(&mut held.path, next.to_owned());
            self.press_repeat.rebind(&old, next);
            self.app_drag.rebind_path(&old, next);
            self.long_press.rebind_path(&old, next);
            self.gesture_arena.rebind_path(&old, next);
            self.hover_dirty = true;
            return;
        }
        if let Some(old) = self.long_press.active_drag_path().map(str::to_owned) {
            self.long_press.rebind_path(&old, next);
            self.gesture_arena.rebind_path(&old, next);
            self.hover_dirty = true;
        }
    }

    #[inline]
    pub(in crate::runtime) fn secondary_held(&self) -> bool { self.secondary.is_held() }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline]
    pub(super) fn secondary(&self) -> &Secondary { &self.secondary }

    #[inline]
    pub(super) fn set_secondary(&mut self, secondary: Secondary) { self.secondary = secondary; self.hover_dirty = true; }

    #[inline]
    pub(super) fn clear_secondary(&mut self) { self.secondary = Secondary::Up; self.hover_dirty = true; }

    #[inline]
    pub(super) fn take_secondary(&mut self) -> Secondary { self.hover_dirty = true; std::mem::take(&mut self.secondary) }

    /// Drops transient pointer, hover, click-run and drop-target state when a playground stage
    /// swaps views.
    pub(in crate::runtime) fn clear_for_stage(&mut self) {
        self.press = Press::default();
        self.end_press_repeat();
        self.secondary = Secondary::Up;
        self.clear_buttons_down();
        self.hovered = None;
        self.hover_gone.clear();
        self.drag_gone.clear();
        self.hover_within.clear();
        self.hover_delays.clear();
        self.forget_drop_targets();
        self.app_drag.clear_for_stage();
        self.press_clicks.clear();
        self.pointer_lock.step(super::pointer_lock::LockEvent::Released);
        self.gesture_owners.clear();
        self.gesture_arena.clear();
        self.touch.clear_edge_state();
        self.touch.raw.clear();
        self.long_press.clear();
        self.hover_dirty = true;
        self.last_interaction = None;
    }

    /// Scrolling viewport `id` under a held press inside it cancels the press, as a UIScrollView
    /// cancels its content's touches: the row lets go and the release doesn't press. A drag
    /// keeps its capture.
    pub(in crate::runtime) fn scroll_cancels_press(&mut self, tree: &TreeState, id: NodeId) {
        self.long_press.cancel_if_inside(tree, id);
        let Some(path) = self.press.path() else { return };
        let Some(i) = tree.find_path(path, |_| true) else { return };
        let nodes = &tree.nodes;
        let inside = std::iter::successors(nodes[i].parent(), |&p| nodes[p].parent()).any(|p| nodes[p].id == id);
        if inside
            && nodes[i].handlers.on_drag.is_none()
            && let Some(held) = self.press.held_mut()
        {
            held.hit = held.hit.step(HitEvent::Cancel);
            self.hover_dirty = true;
        }
    }

    #[inline]
    pub(in crate::runtime) fn touch_scroll_mut(&mut self) -> &mut Option<crate::runtime::scroll_touch::TouchScroll> {
        &mut self.touch.scroll
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    #[inline]
    pub(in crate::runtime) fn touch_scroll(&self) -> Option<crate::runtime::scroll_touch::TouchScroll> {
        self.touch.scroll
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn hover_hold(&self) -> &crate::runtime::hover::HoverHold {
        &self.hover_hold
    }
}

#[cfg(test)]
#[path = "capture_hit_tests.rs"]
mod hit_tests;
