/// Which edge or corner of a window an interactive pointer resize drags
/// ([`El::window_resize`](crate::El::window_resize),
/// [`Tx::drag_resize_window`](crate::Tx::drag_resize_window)).
///
/// Maps directly to `winit::window::ResizeDirection` (Win32 sizing borders, X11
/// `_NET_WM_MOVERESIZE`, Wayland `xdg_toplevel.resize`).
///
/// ```
/// use rune::{ResizeEdge, el};
///
/// # let _ =
/// el().pin(None, None, Some(0.0), Some(0.0))
///     .size(12.0, 12.0)
///     .window_resize(ResizeEdge::SouthEast)
/// # ;
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ResizeEdge {
    North,
    South,
    East,
    West,
    NorthEast,
    NorthWest,
    SouthEast,
    SouthWest,
}

impl ResizeEdge {
    /// The default hover cursor for a bare [`El::window_resize`](crate::El::window_resize) region.
    #[doc(hidden)] pub const fn cursor(self) -> crate::el::Cursor {
        match self {
            ResizeEdge::North | ResizeEdge::South => crate::el::Cursor::ResizeNs,
            ResizeEdge::East | ResizeEdge::West => crate::el::Cursor::ResizeEw,
            ResizeEdge::NorthWest | ResizeEdge::SouthEast => crate::el::Cursor::ResizeNwse,
            ResizeEdge::NorthEast | ResizeEdge::SouthWest => crate::el::Cursor::ResizeNesw,
        }
    }
}


/// Which edge or corner of a window stays fixed when Rune resizes it
/// ([`App::fit_content_height`](crate::App::fit_content_height),
/// [`Tx::resize_window`](crate::Tx::resize_window),
/// [`Tx::resize_window_instant`](crate::Tx::resize_window_instant),
/// [`WindowHandle::resize`](crate::WindowHandle::resize),
/// [`WindowHandle::resize_instant`](crate::WindowHandle::resize_instant)).
///
/// Defaults to [`ResizeAnchor::TopLeft`], keeping the top-left corner fixed as the window grows
/// rightward and downward. Use [`ResizeAnchor::Bottom`] (or [`ResizeAnchor::BottomLeft`] /
/// [`ResizeAnchor::BottomRight`]) for a bottom-anchored panel whose height grows upward.
///
/// Honoured on macOS (including spring-animated resizes), Windows (in one atomic `SetWindowPos`),
/// X11, and headless virtual desktops. Ignored on Wayland (where compositors own window positions)
/// and web.
///
/// ```no_run
/// use rune::{AppSpec, ResizeAnchor, WindowSpec, el};
///
/// let spec = WindowSpec::new("launcher", AppSpec::new("Launcher", (600.0, 400.0), || (), |_, _| el()))
///     .fit_content_height()
///     .resize_anchor(ResizeAnchor::Bottom);
/// let _ = spec;
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ResizeAnchor {
    /// Keep the top and left edges fixed (default).
    #[default]
    TopLeft,
    /// Keep the top edge fixed and preserve the horizontal centre when width changes.
    Top,
    /// Keep the top and right edges fixed.
    TopRight,
    /// Keep the left edge fixed and preserve the vertical centre when height changes.
    Left,
    /// Keep the centre fixed, growing and shrinking symmetrically.
    Center,
    /// Keep the right edge fixed and preserve the vertical centre when height changes.
    Right,
    /// Keep the bottom and left edges fixed.
    BottomLeft,
    /// Keep the bottom edge fixed and preserve the horizontal centre when width changes.
    Bottom,
    /// Keep the bottom and right edges fixed.
    BottomRight,
}

impl ResizeAnchor {
    /// Whether the right edge stays pinned when width changes.
    #[doc(hidden)] pub const fn pins_right(self) -> bool {
        matches!(self, Self::TopRight | Self::Right | Self::BottomRight)
    }

    /// Whether the horizontal centre stays pinned when width changes.
    #[doc(hidden)] pub const fn centers_x(self) -> bool {
        matches!(self, Self::Top | Self::Center | Self::Bottom)
    }

    /// Whether the bottom edge stays pinned when height changes.
    #[doc(hidden)] pub const fn pins_bottom(self) -> bool {
        matches!(self, Self::BottomLeft | Self::Bottom | Self::BottomRight)
    }

    /// Whether the vertical centre stays pinned when height changes.
    #[doc(hidden)] pub const fn centers_y(self) -> bool {
        matches!(self, Self::Left | Self::Center | Self::Right)
    }

    /// Vertical anchor fraction for aligning a `fit_content_height` root inside its viewport:
    /// `0.0` at the top, `0.5` centred, `1.0` at the bottom.
    #[doc(hidden)] pub const fn vertical_fraction(self) -> f32 {
        if self.pins_bottom() {
            1.0
        } else if self.centers_y() {
            0.5
        } else {
            0.0
        }
    }
}
