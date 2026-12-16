//! Pure Linux custom-frame geometry and button-layout PODs shared with `rune`.

#![forbid(unsafe_code)]

use super::CaptionButton;

/// Points along the window's edges, inside it, that resize it.
pub const EDGE: f32 = 5.0;
/// Points from a corner, along either edge, that resize the window diagonally.
pub const CORNER: f32 = 16.0;
/// Height, in logical window points, of Rune's compact GPU system headerbar on Wayland
/// compositors without server-side decorations.
pub const SYSTEM_HEADERBAR_HEIGHT: f32 = 36.0;
/// Corner radius, in logical window points, of a floating Rune Linux/Wayland CSD window
/// (all four corners matching Adwaita's 10 pt corner arc; square when maximized, tiled, or full
/// screen).
pub const SYSTEM_CORNER_RADIUS: f32 = 10.0;

/// The caption buttons the frame shows and the side they sit at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ButtonLayout {
    /// From the titlebar's middle towards the window's edge they sit at, as `Caption::buttons`
    /// lists them: a layout on the left is drawn mirrored (`Caption::mirrored`).
    pub buttons: [Option<CaptionButton>; 3],
    /// At the window's left (in an app that reads left to right).
    pub leading: bool,
}

impl Default for ButtonLayout {
    /// Minimize, maximize and close at the right, when the desktop doesn't say.
    fn default() -> Self {
        Self::DEFAULT
    }
}

fn parse_button_name(name: &str) -> Option<CaptionButton> {
    match name.trim() {
        "minimize" => Some(CaptionButton::Minimize),
        "maximize" => Some(CaptionButton::Maximize),
        "close" => Some(CaptionButton::Close),
        _ => None,
    }
}

fn button_index(button: CaptionButton) -> usize {
    match button {
        CaptionButton::Minimize => 0,
        CaptionButton::Maximize => 1,
        CaptionButton::Close => 2,
    }
}

impl ButtonLayout {
    /// Minimize, maximize and close at the right, when the desktop doesn't say.
    pub const DEFAULT: Self = Self {
        buttons: [
            Some(CaptionButton::Minimize),
            Some(CaptionButton::Maximize),
            Some(CaptionButton::Close),
        ],
        leading: false,
    };

    /// Builds a layout from leading (left in LTR) and trailing (right in LTR) button name lists,
    /// matching XDG `org.freedesktop.appearance` `button-placement` (`(asas)`) semantics: unknown
    /// names are skipped and duplicate buttons across both sides keep only their first mention.
    /// When buttons are split across both sides, the cluster sits on the side holding `close`,
    /// else the side with more buttons.
    pub fn from_sides<L, R>(leading_names: L, trailing_names: R) -> Self
    where
        L: IntoIterator,
        L::Item: AsRef<str>,
        R: IntoIterator,
        R::Item: AsRef<str>,
    {
        Self::from_button_sides(
            leading_names
                .into_iter()
                .filter_map(|name| parse_button_name(name.as_ref())),
            trailing_names
                .into_iter()
                .filter_map(|name| parse_button_name(name.as_ref())),
        )
    }

    /// Builds a layout from pre-parsed leading and trailing caption button iterators.
    pub fn from_button_sides(
        leading_buttons: impl IntoIterator<Item = CaptionButton>,
        trailing_buttons: impl IntoIterator<Item = CaptionButton>,
    ) -> Self {
        let mut seen = [false; 3];
        let mut left = Vec::with_capacity(3);
        for button in leading_buttons {
            let idx = button_index(button);
            if !seen[idx] {
                seen[idx] = true;
                left.push(button);
            }
        }
        let mut right = Vec::with_capacity(3);
        for button in trailing_buttons {
            let idx = button_index(button);
            if !seen[idx] {
                seen[idx] = true;
                right.push(button);
            }
        }
        let has_close = |side: &[CaptionButton]| side.contains(&CaptionButton::Close);
        let leading = has_close(&left) || (!has_close(&right) && left.len() > right.len());
        // The left side reads from the window's edge inwards.
        let order: Vec<CaptionButton> = if leading {
            left.into_iter().rev().collect()
        } else {
            right
        };
        let mut buttons = [None; 3];
        for (slot, button) in buttons.iter_mut().zip(order) {
            *slot = Some(button);
        }
        Self { buttons, leading }
    }

    /// GNOME/GTK's `button-layout` (`gtk-decoration-layout`): the left side's buttons, a colon,
    /// the right side's, each a comma-separated list (`appmenu:close`, `close,minimize,maximize:`).
    /// Names that aren't caption buttons (`appmenu`, `icon`, `spacer`) are skipped, and so is a
    /// button's second mention. Without a colon, all names are placed on the left side.
    pub fn parse(layout: &str) -> Self {
        match layout.split_once(':') {
            Some((left, right)) => Self::from_sides(left.split(','), right.split(',')),
            None => Self::from_sides(layout.split(','), std::iter::empty::<&str>()),
        }
    }
}

/// Sides of the window: the ones the compositor tiled, or the ones that resize it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sides {
    pub top: bool,
    pub right: bool,
    pub bottom: bool,
    pub left: bool,
}

impl Sides {
    pub const NONE: Sides = Sides {
        top: false,
        right: false,
        bottom: false,
        left: false,
    };
    pub const ALL: Sides = Sides {
        top: true,
        right: true,
        bottom: true,
        left: true,
    };

    pub fn any(self) -> bool {
        self.top || self.right || self.bottom || self.left
    }
}

/// What the frame's caption needs of its window (`Caption::own_frame`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowState {
    pub maximized: bool,
    pub full_screen: bool,
    pub resizable: bool,
    /// The compositor lets the window minimize and maximize (`Cx::window_actions`); one that
    /// doesn't say counts as yes.
    pub minimizable: bool,
    pub maximizable: bool,
    /// The sides tiled against a screen edge or another window (`Cx::tiled_edges`).
    pub tiled: Sides,
}

/// Logical 4-corner radius (in window points) for Rune's Linux/Wayland CSD frame (both default
/// system headerbar and custom `App::titlebar` own-frame windows): `SYSTEM_CORNER_RADIUS` while
/// the window floats, and `0.0` when maximized, full screen, or tiled on any edge.
pub fn system_csd_corner_radius(
    csd_corners: bool,
    maximized: bool,
    full_screen: bool,
    tiled: Sides,
) -> f32 {
    if csd_corners && !maximized && !full_screen && !tiled.any() {
        SYSTEM_CORNER_RADIUS
    } else {
        0.0
    }
}
