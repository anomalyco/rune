//! Secondary-button capture and non-primary pressed tint.

use crate::PointerButton;

/// Which kind of link a secondary press began on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SecondaryLink {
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
#[doc(hidden)] pub enum Secondary {
    #[default]
    Up,
    Held {
        path: String,
        link: Option<SecondaryLink>,
        left: bool,
        activation: Option<crate::PressActivation>,
        touch: bool,
        clicks: u32,
    },
    /// An outside secondary press dismissed (or was swallowed by) an active modal; release does
    /// nothing, and on web `secondary_claim()` returns `"app"` so the browser's own context menu
    /// stays closed.
    Dismissed,
    /// An outside secondary press dismissed a `click_outside` modal (a Windows menu by default,
    /// or any modal with `El::modal_secondary_repost(true)`) and will repost to what lies under
    /// it once the dismissal commits and rebuilds hit-testing.
    DismissRepost {
        modal: String,
        outer: Option<String>,
        down: (f32, f32),
        left: bool,
        activation: Option<crate::PressActivation>,
        is_scrim: bool,
        touch: bool,
    },
}

/// The middle or secondary button held where the primary isn't: the element it shows pressed
/// ([`El::press`](crate::El::press)) while the pointer is over it, as a browser sets `:active`
/// for a press of any button. It's the element a primary press there would take; it hears
/// nothing, and the release lets go of it.
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum Tint {
    #[default]
    Up,
    Held {
        path: String,
        button: PointerButton,
    },
}

impl Tint {
    #[doc(hidden)] pub fn path(&self) -> Option<&str> {
        match self {
            Self::Held { path, .. } => Some(path),
            Self::Up => None,
        }
    }

    /// `button` came up: it lets go if it's the one holding.
    #[doc(hidden)] pub fn release(&mut self, button: PointerButton) {
        if matches!(self, Self::Held { button: b, .. } if *b == button) {
            *self = Self::Up;
        }
    }
}

impl Secondary {
    #[doc(hidden)] pub fn path(&self) -> Option<&str> {
        match self {
            Self::Held { path, .. } => Some(path),
            Self::Up | Self::Dismissed | Self::DismissRepost { .. } => None,
        }
    }

    #[doc(hidden)] pub fn is_held(&self) -> bool {
        matches!(self, Self::Held { .. })
    }

    #[doc(hidden)] pub fn is_captured(&self) -> bool {
        matches!(self, Self::Held { .. } | Self::DismissRepost { .. })
    }
}

impl super::PointerState {
    #[inline]
    #[doc(hidden)] pub fn note_primary_down(&mut self, touch: bool) {
        self.buttons_down |= if touch { Self::BTN_TOUCH_PRIMARY } else { Self::BTN_PRIMARY };
    }

    #[inline]
    #[doc(hidden)] pub fn note_primary_up(&mut self, touch: bool) {
        self.buttons_down &= if touch { !Self::BTN_TOUCH_PRIMARY } else { !Self::BTN_PRIMARY };
    }
}
