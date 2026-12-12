//! The primary (or an extra) button's held press: where it stands against its element
//! ([`Hit`]), the first click of a possible double press ([`FirstClick`]), the held press itself
//! ([`Held`]) and the press machine between down and up ([`Press`]).
use crate::PointerButton;
use crate::el::Drag;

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
    /// Active modifiers captured at pointer-down when `El::on_press_with` claimed this press.
    pub(crate) modified_press: Option<crate::Mods>,
    /// Ancestor `El::claims_drag_axis` decision state for this press.
    pub(crate) claim: super::super::pointer::claim::DragClaim,
    /// Whether the mouse press that started this gesture activated the window (`None` for touch).
    pub(crate) activation: Option<crate::PressActivation>,
    /// Rolling 2D pointer velocity history in logical window points per second.
    pub(crate) vel: super::super::pointer::velocity::DragVelocity,
    /// Runtime-clock deadline until which a touch press inside a scrollable viewport defers its
    /// visual pressed state (`TOUCH_PRESS_DELAY`) while waiting to see whether the finger pans.
    pub(crate) press_visual_due: Option<f64>,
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
            .field("modified_press", &self.modified_press)
            .field("claim", &self.claim)
            .field("activation", &self.activation)
            .field("vel", &self.vel)
            .field("press_visual_due", &self.press_visual_due)
            .finish()
    }
}

impl Held {
    /// A press that just went down at `at`, inside its element and still.
    pub(crate) fn new(path: String, drag: Drag, button: PointerButton, at: (f32, f32), down_at: f64, second: bool, drag_out: Option<f32>) -> Self {
        Self { path, drag, button, at, down_at, hit: Hit::down(second), moved: false, click_slop: None, drag_out, left: false, link: None, pressed_on_down: false, touch: false, drag_handler: None, modified_press: None, claim: Default::default(), activation: None, vel: super::super::pointer::velocity::DragVelocity::new(down_at, down_at, false), press_visual_due: None }
    }
    pub(crate) fn inside(&self) -> bool { self.hit.inside() && !self.left }
    /// Held inside its element and ready to show visual pressed feedback (not waiting out a
    /// touch-in-scroll disambiguation delay).
    pub(crate) fn visual_pressed(&self) -> bool { self.inside() && self.press_visual_due.is_none() }
    /// `point` is within this press's movement drift slop (`TOUCH_SLOP` for touch, else `click_slop` or `CLICK_SLOP`).
    pub(crate) fn within_slop(&self, point: (f32, f32)) -> bool { super::super::press_run::within_drag_slop_of(self.at, point, self.touch, self.click_slop) }
    /// Began on link `link` of its text.
    pub(crate) fn on_link(self, link: Option<usize>) -> Self { Self { link, ..self } }
    /// Ran its element's `on_press` as it went down.
    pub(crate) fn pressed_on_down(self, pressed_on_down: bool) -> Self { Self { pressed_on_down, ..self } }
    /// Started an `on_drag` gesture on `drag_handler`.
    pub(crate) fn drag_handler(self, drag_handler: Option<crate::el::DragFn>) -> Self { Self { drag_handler, ..self } }
    /// Claimed by an `El::on_press_with` modifier-chord handler with down-time modifiers.
    pub(crate) fn modified_press(self, modified_press: Option<crate::Mods>) -> Self { Self { modified_press, ..self } }
    /// Records whether the mouse press that started this gesture activated the window.
    pub(crate) fn activation(self, activation: Option<crate::PressActivation>) -> Self { Self { activation, ..self } }
    /// Anchors the drag velocity tracker on the active input clock.
    pub(crate) fn velocity(self, vel: super::super::pointer::velocity::DragVelocity) -> Self { Self { vel, ..self } }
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
