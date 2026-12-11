//! A window's own titlebar band, laid out clear of the window's controls (`ChromeInsets`).

use rune::{ChromeInsets, Color, Direction, El, row, text};

use crate::Kit;

/// The band's height where the window keeps its native frame (`ChromeInsets::height` is 0).
const HEIGHT: f32 = 44.0;

/// A titlebar the app draws: leading controls, either a [`TabStrip`](super::TabStrip) or a
/// geometrically centred title / custom slot, and trailing controls, in a `.window_drag()` band
/// that keeps clear of the traffic lights on macOS and the caption buttons on Windows.
/// `WindowTitlebar::from_insets(cx.chrome_insets()).leading(menu).tabs(strip).build(&kit)` or
/// `WindowTitlebar::from_insets(cx.chrome_insets()).leading(menu).title("Document").trailing(bell).build(&kit)`.
///
/// Its buttons and tabs take their presses; the gaps between items, the bands above and below
/// them and the empty stretches around the centre or after the strip move the window,
/// double-click to zoom it and, on Windows, right-click for the window menu.
pub struct WindowTitlebar {
    key: String,
    height: f32,
    top_pad: f32,
    leading_inset: f32,
    trailing_inset: f32,
    leading_pad: f32,
    trailing_pad: f32,
    gap: f32,
    leading: Vec<El>,
    tabs: Option<El>,
    center: Option<El>,
    title: Option<String>,
    trailing: Vec<El>,
    fill: Option<Color>,
    direction: Direction,
}

impl WindowTitlebar {
    /// Sized from the window's insets (`Cx::chrome_insets`, in the view's points at any
    /// `Cx::zoom`): the band is as tall as the window's titlebar and reserves its controls.
    pub fn from_insets(insets: ChromeInsets) -> Self {
        WindowTitlebar {
            key: "titlebar".into(),
            height: if insets.height > 0.0 { insets.height } else { HEIGHT },
            top_pad: 0.0,
            leading_inset: insets.leading,
            trailing_inset: insets.trailing,
            leading_pad: 14.0,
            trailing_pad: 12.0,
            gap: 6.0,
            leading: Vec::new(),
            tabs: None,
            center: None,
            title: None,
            trailing: Vec::new(),
            fill: None,
            direction: Direction::Ltr,
        }
    }
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = key.into();
        self
    }
    /// The band's height in points, in place of the insets'.
    pub fn height(mut self, logical_height: f32) -> Self {
        self.height = logical_height.max(0.0);
        self
    }
    /// Points above the controls (8 on macOS, whose 28 point row sits low in a 36 point band).
    pub fn top_padding(mut self, points: f32) -> Self {
        self.top_pad = points.max(0.0);
        self
    }
    /// Points past the leading inset (default 14; 10 on macOS, 9 beside side tabs on Windows).
    pub fn leading_padding(mut self, points: f32) -> Self {
        self.leading_pad = points.max(0.0);
        self
    }
    /// Points before the trailing inset (default 12).
    pub fn trailing_padding(mut self, points: f32) -> Self {
        self.trailing_pad = points.max(0.0);
        self
    }
    /// Points between items (default 6).
    pub fn gap(mut self, points: f32) -> Self {
        self.gap = points.max(0.0);
        self
    }
    /// The band's colour (default `bg_deep`).
    pub fn fill(mut self, color: Color) -> Self {
        self.fill = Some(color);
        self
    }
    pub fn leading(mut self, el: El) -> Self {
        self.leading.push(el);
        self
    }
    /// A horizontal strip, which takes the space between the sides. Its trailing action hugs the
    /// last tab, and the rest of its space stays bare, moving the window. Replaces
    /// [`Self::center`] and [`Self::title`].
    pub fn tabs(mut self, strip: El) -> Self {
        self.tabs = Some(strip);
        self.center = None;
        self.title = None;
        self
    }
    /// A slot centred geometrically across the bar while clearing the measured leading and
    /// trailing sides (and chrome insets), shrinking cleanly when squeezed. Replaces
    /// [`Self::title`] and [`Self::tabs`].
    pub fn center(mut self, el: El) -> Self {
        self.center = Some(el);
        self.title = None;
        self.tabs = None;
        self
    }
    /// A geometrically centred title in the kit's medium UI type that clears the leading and
    /// trailing sides (and chrome insets) and truncates when squeezed. Also names the toolbar for
    /// assistive technology. Replaces [`Self::center`] and [`Self::tabs`].
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self.center = None;
        self.tabs = None;
        self
    }
    pub fn trailing(mut self, el: El) -> Self {
        self.trailing.push(el);
        self
    }
    /// The direction the band sits in. Inside [`El::dir`](rune::El::dir)`(Direction::Rtl)` pass
    /// `Rtl`: its controls and tabs run from the right, while the room kept for the window's
    /// controls stays on their side (the caption buttons' on the right, the traffic lights' on
    /// the left), as Desktop's titlebar does under `dir="rtl"`. `Ltr` (the default) and `Auto`
    /// lay it out left to right.
    pub fn direction(mut self, direction: Direction) -> Self {
        self.direction = direction;
        self
    }

    pub fn build(self, k: &Kit) -> El {
        // Right to left the row's left padding is its start side: the insets keep their sides.
        let (left_inset, right_inset) = match self.direction {
            Direction::Rtl => (self.trailing_inset, self.leading_inset),
            Direction::Ltr | Direction::Auto => (self.leading_inset, self.trailing_inset),
        };
        let label = self.title.clone();
        let center = match (self.center, self.title) {
            (Some(el), _) => Some(el),
            (None, Some(t)) => Some(
                text(t)
                    .key([self.key.as_str(), "-title"].concat())
                    .font(k.ty.ui_medium)
                    .color(k.c.text_base)
                    .truncate(),
            ),
            (None, None) => None,
        };
        if let Some(center) = center {
            // Equal-growing, non-shrinking wings with zero padding of their own (so both flex
            // from base size 0 while their inner rows enforce `min-width: auto` for the chrome
            // insets, edge paddings, and side controls). The centre stays at W / 2 whenever room
            // allows, yields gently when one side is wider, and shrinks cleanly without overlap.
            let leading = row()
                .key([self.key.as_str(), "-leading"].concat())
                .grow(1.0)
                .shrink_by(0.0)
                .h_full()
                .center_y()
                .child(row().h_full().pl(left_inset + self.leading_pad).gap(self.gap).center_y().children(self.leading));
            let center_slot = row()
                .key([self.key.as_str(), "-center"].concat())
                .shrink()
                .min_w(0.0)
                .h_full()
                .center()
                .child(center.shrink());
            let trailing = row()
                .key([self.key.as_str(), "-trailing"].concat())
                .grow(1.0)
                .shrink_by(0.0)
                .h_full()
                .justify_end()
                .center_y()
                .child(row().h_full().pr(right_inset + self.trailing_pad).gap(self.gap).center_y().children(self.trailing));
            let mut band = row()
                .key(self.key)
                .role("toolbar")
                .w_full()
                .h(self.height)
                .pt(self.top_pad)
                .gap(self.gap)
                .center_y()
                .fill(self.fill.unwrap_or(k.c.bg_deep))
                .window_drag()
                .child(leading)
                .child(center_slot)
                .child(trailing);
            if let Some(label) = label {
                band = band.label(label);
            }
            return band;
        }
        let slot = row().key([self.key.as_str(), "-tabs"].concat()).grow(1.0).shrink().min_w(0.0).h_full().center_y().children(self.tabs);
        row()
            .key(self.key)
            .role("toolbar")
            .w_full()
            .h(self.height)
            .pt(self.top_pad)
            .pl(left_inset + self.leading_pad)
            .pr(right_inset + self.trailing_pad)
            .gap(self.gap)
            .center_y()
            .fill(self.fill.unwrap_or(k.c.bg_deep))
            .window_drag()
            .children(self.leading)
            .child(slot)
            .children(self.trailing)
    }
}
