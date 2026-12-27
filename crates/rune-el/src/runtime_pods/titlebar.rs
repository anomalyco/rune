//! Pure custom-titlebar caption PODs and element builders shared with `rune`.

#![forbid(unsafe_code)]

use crate::window::titlebar::TitlebarSet;

pub mod caption;
pub mod linux;

/// One of the Windows caption buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptionButton {
    Minimize,
    Maximize,
    Close,
}

impl CaptionButton {
    const ALL: [CaptionButton; 3] = [
        CaptionButton::Minimize,
        CaptionButton::Maximize,
        CaptionButton::Close,
    ];
}

/// The caption buttons a window draws ([`Caption::buttons`]), at most one of each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Buttons {
    list: [CaptionButton; 3],
    len: usize,
}

impl Buttons {
    fn of(buttons: impl IntoIterator<Item = CaptionButton>) -> Self {
        let mut out = Buttons {
            list: CaptionButton::ALL,
            len: 0,
        };
        for button in buttons.into_iter().take(3) {
            out.list[out.len] = button;
            out.len += 1;
        }
        out
    }
}

impl std::ops::Deref for Buttons {
    type Target = [CaptionButton];

    fn deref(&self) -> &[CaptionButton] {
        &self.list[..self.len]
    }
}

/// Where the pointer is with the caption buttons. The system answers presses on them as
/// non-client hits, so the buttons see neither hover nor press as pointer events: the window
/// procedure keeps this, and the buttons draw from it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaptionState {
    #[default]
    Idle,
    /// Over `button` with no press.
    Hovered(CaptionButton),
    /// A press began on `button`; `over` while the pointer is still on it. Releasing there acts.
    Pressed { button: CaptionButton, over: bool },
}

/// The caption buttons Rune draws over a custom titlebar: on Windows, and on Linux where the
/// window has a frame of Rune's own (`linux`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Caption {
    pub height: f32,
    pub state: CaptionState,
    pub maximized: bool,
    /// The window has a minimize box (`WS_MINIMIZEBOX`); without one, the button is dimmed.
    pub minimizable: bool,
    /// The window has a maximize box (`WS_MAXIMIZEBOX`); a window without one, a window that
    /// isn't resizable, never maximizes, and the button is dimmed.
    pub maximizable: bool,
    /// Full screen: the window draws no buttons, but keeps the frame that hosts them.
    pub hidden: bool,
    /// The app's language reads right to left (`labels::set_direction`): the buttons sit at the
    /// window's top-left, Close first, as Windows mirrors a right-to-left window's caption and
    /// Chrome and Edge draw theirs in Arabic or Hebrew. A Linux frame's sit at the left
    /// when the desktop's layout puts them there.
    pub mirrored: bool,
    /// A Linux frame's buttons, as the desktop lays them out, in GNOME's look
    /// (`caption::round_buttons`); `None` is the Windows caption.
    pub layout: Option<linux::ButtonLayout>,
    /// The sides the frame resizes the window from, by a band inside them (`caption::edges`):
    /// a Linux frame's, on a resizable window that is neither maximized nor full screen, less
    /// the sides the compositor tiled.
    pub edges: linux::Sides,
    /// Linux/Wayland default system CSD headerbar (no custom `App::titlebar`): reserves a
    /// compact headerbar strip (`linux::SYSTEM_HEADERBAR_HEIGHT`) above the view with window
    /// title text, `.window_drag()`, desktop `ButtonLayout` buttons, and resize edges.
    pub system_bar: bool,
    /// Logical corner radius (in window points) for a floating Linux/Wayland CSD frame
    /// (`linux::SYSTEM_CORNER_RADIUS` while floating on Wayland; `0.0` when maximized, tiled,
    /// full screen, on X11, or on non-Linux platforms). Drives the 1 pt floating perimeter border.
    pub csd_radius: f32,
    /// Whether the window currently holds keyboard focus; dims Rune's Linux/Wayland default system
    /// headerbar title and window controls when `false` to match GNOME's inactive backdrop state.
    pub focused: bool,
}

impl Caption {
    pub fn new(height: f32) -> Self {
        Self {
            height,
            state: CaptionState::Idle,
            maximized: false,
            minimizable: true,
            maximizable: true,
            hidden: false,
            mirrored: crate::labels::rtl(),
            layout: None,
            edges: linux::Sides::NONE,
            system_bar: false,
            csd_radius: 0.0,
            focused: true,
        }
    }

    /// Applies per-commit `Cx::set_titlebar` / `Cx::titlebar_height` overrides to a custom
    /// titlebar caption; leaves Rune's default system headerbar untouched.
    pub fn with_view_titlebar(self, set: TitlebarSet) -> Self {
        if self.system_bar {
            return self;
        }
        let height = set
            .height
            .or(set.titlebar.map(|t| t.height()))
            .unwrap_or(self.height);
        let hidden = self.hidden || set.titlebar.is_some_and(|t| !t.has_controls());
        Self {
            height,
            hidden,
            ..self
        }
    }

    /// The caption of Rune's own frame on Linux (`linux`) for a window in this state:
    /// `layout`'s buttons, at the left when the layout puts them there (the right, in an app
    /// that reads right to left), the ones the compositor allows, and resize edges along the
    /// sides that are free while the window floats.
    pub fn own_frame(height: f32, layout: linux::ButtonLayout, window: linux::WindowState) -> Self {
        let floats = window.resizable && !window.maximized && !window.full_screen;
        let free = |tiled: bool| floats && !tiled;
        Self {
            maximized: window.maximized,
            minimizable: window.minimizable,
            maximizable: window.maximizable,
            hidden: window.full_screen,
            mirrored: layout.leading != crate::labels::rtl(),
            layout: Some(layout),
            edges: linux::Sides {
                top: free(window.tiled.top),
                right: free(window.tiled.right),
                bottom: free(window.tiled.bottom),
                left: free(window.tiled.left),
            },
            ..Self::new(height)
        }
    }

    /// Rune's compact 36 pt GPU system headerbar on Linux/Wayland compositors without server-side
    /// decorations (default system chrome without custom `App::titlebar`).
    pub fn system_headerbar(layout: linux::ButtonLayout, window: linux::WindowState) -> Self {
        Self {
            system_bar: true,
            csd_radius: linux::system_csd_corner_radius(
                true,
                window.maximized,
                window.full_screen,
                window.tiled,
            ),
            ..Self::own_frame(linux::SYSTEM_HEADERBAR_HEIGHT, layout, window)
        }
    }

    /// The buttons drawn, left to right (right to left when `mirrored`). A window that can
    /// neither minimize nor maximize shows only Close, as Windows draws its native caption. A
    /// Linux frame shows the ones the desktop's layout names, less those the window can't do,
    /// as GTK's window controls do.
    pub fn buttons(&self) -> Buttons {
        match (
            self.hidden,
            self.layout,
            self.minimizable || self.maximizable,
        ) {
            (true, ..) => Buttons::of([]),
            (false, Some(layout), _) => Buttons::of(
                layout
                    .buttons
                    .into_iter()
                    .flatten()
                    .filter(|&button| self.enabled(button)),
            ),
            (false, None, true) => Buttons::of(CaptionButton::ALL),
            (false, None, false) => Buttons::of([CaptionButton::Close]),
        }
    }

    /// Whether `button` does anything: a press on a dimmed button doesn't.
    pub fn enabled(&self, button: CaptionButton) -> bool {
        match button {
            CaptionButton::Minimize => self.minimizable,
            CaptionButton::Maximize => self.maximizable,
            CaptionButton::Close => true,
        }
    }

    /// The buttons' rects, in [`Caption::buttons`]' order, in points from the window's top-left for
    /// a window `width` points wide at `scale`: each a whole number of pixels, flush with the right
    /// edge, or the left one mirrored (Close leftmost).
    pub fn rects(
        &self,
        width: f32,
        scale: f32,
    ) -> impl Iterator<Item = (CaptionButton, [f32; 4])> + use<> {
        let (w, h) = caption::size(self.height, scale);
        let buttons = self.buttons();
        let (n, mirrored) = (buttons.len(), self.mirrored);
        (0..n).map(move |i| {
            (
                buttons[i],
                [
                    if mirrored {
                        w * (n - 1 - i) as f32
                    } else {
                        width - w * (n - i) as f32
                    },
                    0.0,
                    w,
                    h,
                ],
            )
        })
    }

    /// The enabled button at (x, y), in points from the window's top-left, in a window `width`
    /// points wide at `scale`.
    pub fn hit(&self, width: f32, scale: f32, (x, y): (f32, f32)) -> Option<CaptionButton> {
        self.rects(width, scale)
            .find(|(_, [rx, ry, rw, rh])| x >= *rx && x < rx + rw && y >= *ry && y < ry + rh)
            .map(|(button, _)| button)
            .filter(|&b| self.enabled(b))
    }

    /// Points the buttons take from their edge at `scale`: the right, or the left mirrored.
    pub fn width(&self, scale: f32) -> f32 {
        let n = self.buttons().len();
        if self.layout.is_some() {
            return caption::round_width(n, scale);
        }
        caption::size(self.height, scale).0 * n as f32
    }
}
