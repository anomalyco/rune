//! How a scroll bar looks and where its track runs: [`ScrollBarStyle`], its presets, and the
//! sizes and timings they share.

use std::time::Duration;

use rune::{Anim, Blend, Color, Curve, Easing, Spring, SystemContrast, Velocity};

#[cfg(doc)]
use super::ScrollBar;
use crate::Kit;

/// The strip along the right edge that takes presses: wider than the thumb, for an easier aim,
/// and wide enough for the thumb under the pointer (wider still for a wider styled thumb).
pub(super) const TRACK: f32 = 14.0;
/// The thumb's gap from the viewport's right edge.
pub(super) const EDGE: f32 = 2.0;
pub(super) const THUMB: f32 = 6.0;
/// How wide the thumb grows while the pointer is over the bar or holds it.
pub(super) const THUMB_HOVER: f32 = 10.0;
/// How far in from the right edge the pointer reveals an overlay bar.
pub(super) const REVEAL: f32 = 20.0;
/// The track's gap from the viewport's top and bottom.
pub(super) const INSET: f32 = 2.0;
/// The shortest the thumb gets, however long the content.
pub(super) const MIN_THUMB: f32 = 24.0;
/// How long an overlay scroll bar stays up after the last scroll, thumb release or the pointer
/// leaving its edge.
pub(super) const HOLD: Duration = Duration::from_millis(750);
pub(super) const ENTER: Anim = Anim::new(Curve::Spring(Spring::new(0.14, 0.0)));
pub(super) const LEAVE: Anim = Anim::new(Curve::Spring(Spring::new(0.28, 0.0)));
/// Minimum fade-out tail (s) for spring `leave` curves, matching the default `LEAVE` spring.
pub(super) const FADE_TAIL: f64 = 0.35;
/// Dwell delay (s) matching `ENTER`'s response before a hover-revealed overlay takes hits.
pub(super) const REVEAL_HIT_DELAY: f32 = 0.14;
/// CSS `transition: opacity 200ms ease`: a new fade starts from where the last one stopped, at
/// rest, as a CSS transition does, and lands exactly on its end value.
pub(super) const CSS_FADE: Anim =
    Anim { blend: Blend::Merge, velocity: Velocity::Zero, ..Anim::new(Curve::tween(0.2, Easing::EASE)) };
/// The thumb widening and changing colour under the pointer, and gliding to a new length when the content's changes.
pub(super) const WIDEN: Spring = Spring::new(0.12, 0.0);
/// How long a held track press waits before paging again, then how often it pages.
pub(super) const PAGE_DELAY: Duration = Duration::from_millis(300);
pub(super) const PAGE_EVERY: Duration = Duration::from_millis(60);

/// Windows 11 (`SysListView32`) scroll bar metrics at 100% scale: a 17 pt strip with 17 pt arrow
/// buttons at each end, a centred 6 pt thumb at least 17 pt long with 2 pt rounded corners, and
/// 40 pt line steps on arrow presses (matching Chromium's `kPixelsPerLineStep`).
pub(super) const WINDOWS_STRIP: f32 = 17.0;
pub(super) const WINDOWS_ARROW: f32 = 17.0;
pub(super) const WINDOWS_THUMB: f32 = 6.0;
pub(super) const WINDOWS_MIN_THUMB: f32 = 17.0;
pub(super) const WINDOWS_RADIUS: f32 = 2.0;
pub(super) const ARROW_STEP: f32 = 40.0;

pub(super) static ARROW_UP: rune::Icon = rune::Icon {
    name: "kit-scroll-arrow-up",
    view: 17.0,
    body: r#"<path d="M8.5 6.25L12 10.25H5L8.5 6.25Z" fill="currentColor"/>"#,
};
pub(super) static ARROW_DOWN: rune::Icon = rune::Icon {
    name: "kit-scroll-arrow-down",
    view: 17.0,
    body: r#"<path d="M5 6.75H12L8.5 10.75L5 6.75Z" fill="currentColor"/>"#,
};
pub(super) static ARROW_LEFT: rune::Icon = rune::Icon {
    name: "kit-scroll-arrow-left",
    view: 17.0,
    body: r#"<path d="M6.25 8.5L10.25 5V12L6.25 8.5Z" fill="currentColor"/>"#,
};
pub(super) static ARROW_RIGHT: rune::Icon = rune::Icon {
    name: "kit-scroll-arrow-right",
    view: 17.0,
    body: r#"<path d="M6.75 5L10.75 8.5L6.75 12V5Z" fill="currentColor"/>"#,
};

/// The most scroll bars kept between views; past it they're all dropped, and each comes back on
/// its next commit.
pub(super) const KEPT: usize = 256;

/// Colours for end arrow buttons when a style draws them (such as [`ScrollBarStyle::windows`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ArrowColors {
    pub(super) ink: Color,
    pub(super) ink_hover: Color,
    pub(super) ink_press: Option<Color>,
    pub(super) hover: Color,
    pub(super) press: Color,
}

/// How a scroll bar's thumb and optional track look, at rest and while the pointer is over the
/// bar or holds the thumb: `viewport.scroll_bar_styled(ScrollBarStyle::from_kit(&k).thumb_hover(k.c.border_hover))`.
/// Built from a kit by [`ScrollBarStyle::from_kit`], [`ScrollBarStyle::scroll_view`] or
/// [`ScrollBarStyle::windows`], or without one by [`ScrollBarStyle::neutral`]; each builder
/// overrides one thing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollBarStyle {
    pub(super) thumb: Color,
    pub(super) thumb_hover: Color,
    pub(super) thumb_press: Option<Color>,
    pub(super) track_fill: Option<Color>,
    pub(super) track_hover: Option<Color>,
    pub(super) track_border: Option<(f32, Color)>,
    pub(super) arrows: Option<ArrowColors>,
    pub(super) width: f32,
    pub(super) hover_width: f32,
    pub(super) track: Track,
}

/// Whether the scroll bar follows the system preference, stays an overlay, or stays always shown
/// while content overflows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ShowMode {
    /// Follow [`rune::system_scroll_bars`] and [`rune::system_scroller_overlay`].
    System,
    /// Overlaid and faded at rest whatever the system preference.
    Overlay,
    /// Always shown whenever content overflows, whatever the system preference.
    Always,
}

/// Where the thumb runs and when it shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Track {
    /// The press strip's width at least, and the thumb's gap from the right edge.
    pub(super) strip: f32,
    pub(super) edge: f32,
    /// The track's gap from the viewport's top and bottom, and the thumb's least length.
    pub(super) inset: f32,
    pub(super) min_thumb: f32,
    /// Minimum thumb length as a fraction of the track length (`0.0..=1.0`).
    pub(super) min_thumb_ratio: f32,
    /// A clear border at each end of the thumb, inside its length (`border: 2px solid
    /// transparent` on a Chromium thumb): the thumb is sized and placed on the track with it, and
    /// drawn without it.
    pub(super) border: f32,
    /// Length along the scroll axis of the arrow button at each end of the strip, or 0 for none.
    pub(super) arrow: f32,
    /// Centres the thumb across the strip instead of pinning it `edge` points from the outer side.
    pub(super) centered: bool,
    /// Explicit thumb corner radius in points, or `None` for a full pill (`widest() / 2.0`).
    pub(super) thumb_radius: Option<f32>,
    /// Uses Shift+click as the track-jump modifier on every platform (on Windows, Shift+click
    /// always jumps regardless of this flag).
    pub(super) shift_jumps: bool,
    /// How the bar's visibility relates to the system preference.
    pub(super) show: ShowMode,
    /// The strip sits beside the viewport, in room the caller leaves for it, rather than over
    /// its edge.
    pub(super) gutter: bool,
    /// Along the viewport's bottom edge, for a viewport that scrolls sideways.
    pub(super) x: bool,
    pub(super) start_edge: bool,
    /// ScrollView and MenuScroll install a pointer handler on the thumb, not the track.
    pub(super) thumb_only: bool,
    /// The pointer anywhere over the area shows an overlay bar, not only near its edge; only
    /// over the thumb does it take the hover colour.
    pub(super) area_reveals: bool,
    /// Only the pointer over the element marked [`ScrollBar::scroll_bar_hover`] shows the bar,
    /// not the pointer over its own area.
    pub(super) targeted: bool,
    /// Only scrolling shows the bar; the pointer holds it up only over its shown thumb.
    pub(super) scroll_only: bool,
    /// How much further down than the viewport's top the track starts, and how far in from the
    /// viewport's end edge its strip ends: a thumb in a column's gutter under a sticky header.
    pub(super) top: f32,
    pub(super) end: f32,
    pub(super) hold: Duration,
    /// Extra hold folded from any positive delay on `leave`.
    pub(super) leave_delay: Duration,
    /// How the overlay fades in, and out at a pulse's end or when let go.
    pub(super) enter: Anim,
    pub(super) leave: Anim,
    pub(super) tint: Spring,
    /// Device pixels per point the thumb is sized and placed in whole pixels of, or 0 for none.
    pub(super) pixels: f32,
    /// Uniform row pitch in points for quarter-row drag and page steering, or 0 for none.
    pub(super) row_pitch: f32,
}

pub(super) const KIT_TRACK: Track = Track {
    strip: TRACK,
    edge: EDGE,
    inset: INSET,
    min_thumb: MIN_THUMB,
    min_thumb_ratio: 0.0,
    border: 0.0,
    arrow: 0.0,
    centered: false,
    thumb_radius: None,
    shift_jumps: false,
    show: ShowMode::System,
    gutter: false,
    x: false,
    start_edge: false,
    thumb_only: false,
    area_reveals: false,
    targeted: false,
    scroll_only: false,
    top: 0.0,
    end: 0.0,
    hold: HOLD,
    leave_delay: Duration::ZERO,
    enter: ENTER,
    leave: LEAVE,
    tint: WIDEN,
    pixels: 0.0,
    row_pitch: 0.0,
};

/// `@opencode/ui` ScrollView (`scroll-view.css`, `scroll-view.tsx`): a 12 point strip with a 4
/// point pill down its middle, 8 points in from the ends and 32 long at least, fading in and
/// out over 200 ms, held 800 ms after the last scroll, its colour changing over 150 ms.
pub(super) const SCROLL_VIEW_TRACK: Track = Track {
    strip: 12.0,
    edge: 4.0,
    inset: 8.0,
    min_thumb: 32.0,
    show: ShowMode::Overlay,
    thumb_only: true,
    area_reveals: true,
    hold: Duration::from_millis(800),
    enter: CSS_FADE,
    leave: CSS_FADE,
    tint: Spring::new(0.15, 0.0),
    ..KIT_TRACK
};

/// `@opencode/ui`'s `scrollbar.css`, which every plain `overflow: auto` container gets: an 8
/// point strip taken from layout, its track 4 in from the ends (`margin: 4px 0`), and a thumb 32
/// long at least with a 2 point clear border all round: a 4 point pill 2 in from the strip's
/// sides, sized and placed with its border as Chromium does, and drawn without it. It shows only
/// while the pointer is over the area, at once, with no fade or hold.
pub(super) const NATIVE_TRACK: Track = Track {
    strip: 8.0,
    edge: 2.0,
    inset: 4.0,
    min_thumb: 32.0,
    border: 2.0,
    show: ShowMode::Overlay,
    gutter: true,
    area_reveals: true,
    hold: Duration::ZERO,
    enter: Anim::INSTANT,
    leave: Anim::INSTANT,
    tint: Spring::NONE,
    ..KIT_TRACK
};

/// `@opencode/ui`'s MenuScroll (`menu-scroll.tsx`, `menu-scroll.css`), a menu's or dialog list's
/// thumb: an 8 point strip on the end edge with a 4 point pill down it, 4 points in from the
/// ends and 24 long at least, shown only while the list scrolls (and 800 ms after) or the thumb
/// is held or under the pointer, fading over 200 ms.
pub(super) const MENU_SCROLL_TRACK: Track = Track {
    strip: 8.0,
    edge: 2.0,
    inset: 4.0,
    min_thumb: 24.0,
    scroll_only: true,
    tint: Spring::NONE,
    ..SCROLL_VIEW_TRACK
};

/// Windows 11 (`SysListView32`) bar: an always-shown 17 point strip with 17 point arrow buttons at
/// both ends, a centred 6 point thumb at least 17 points long with 2 point corners, repeating track
/// paging and Shift+click jump.
pub(super) const WINDOWS_TRACK: Track = Track {
    strip: WINDOWS_STRIP,
    edge: 0.0,
    inset: 0.0,
    min_thumb: WINDOWS_MIN_THUMB,
    arrow: WINDOWS_ARROW,
    centered: true,
    thumb_radius: Some(WINDOWS_RADIUS),
    shift_jumps: true,
    show: ShowMode::Always,
    enter: Anim::INSTANT,
    leave: Anim::INSTANT,
    ..KIT_TRACK
};

fn is_instant_curve(curve: Curve) -> bool {
    match curve {
        Curve::Instant => true,
        Curve::Spring(s) => s == Spring::NONE,
        Curve::Tween { duration, .. } | Curve::Hermite { duration, .. } => duration <= 0.0 || duration.is_nan(),
        Curve::Decay(_) => false,
    }
}

/// Whether `anim` lands immediately with zero delay and no motion.
pub(super) fn is_instant_anim(anim: Anim) -> bool {
    (anim.delay <= 0.0 || anim.delay.is_nan()) && is_instant_curve(anim.curve)
}

fn fin_ge(v: f32, lo: f32, def: f32) -> f32 { if v.is_finite() { v.max(lo) } else { def } }

fn sanitize_fade_anim(mut anim: Anim) -> (Anim, Duration) {
    let delay = if anim.delay.is_finite() && anim.delay > 0.0 {
        Duration::try_from_secs_f64(f64::from(anim.delay)).unwrap_or(Duration::MAX)
    } else {
        Duration::ZERO
    };
    anim.delay = 0.0;
    if matches!(anim.curve, Curve::Decay(_)) { anim.curve = Curve::Instant; }
    (anim, delay)
}

impl Track {
    /// The index of the axis the thumb runs along in a point or size: 0 sideways, 1 down.
    pub(super) fn along(&self) -> usize {
        usize::from(!self.x)
    }

    /// The drawn part of a thumb at `top`, `len` long on the track: less its clear border.
    pub(super) fn pill(&self, (top, len): (f32, f32)) -> (f32, f32) {
        (top + self.border, (len - 2.0 * self.border).max(0.0))
    }

    /// Effective minimum thumb length along a track `track_len` points long.
    pub(super) fn min_thumb_for(&self, track_len: f32) -> f32 {
        self.min_thumb.max(track_len.max(0.0) * self.min_thumb_ratio)
    }

    /// Total hold before fade-out begins: [`ScrollBarStyle::hold`] plus any positive `leave` delay.
    pub(super) fn effective_hold(&self) -> Duration {
        self.hold.saturating_add(self.leave_delay)
    }

    /// Seconds after [`Self::effective_hold`] until `self.leave` finishes fading the overlay out.
    pub(super) fn fade_tail(&self) -> f64 {
        if is_instant_anim(self.leave) { return 0.0; }
        match self.leave.curve {
            Curve::Instant | Curve::Decay(_) => 0.0,
            Curve::Spring(s) if s == Spring::NONE => 0.0,
            Curve::Spring(s) => f64::from(s.duration * 1.25).max(FADE_TAIL),
            Curve::Tween { duration, .. } | Curve::Hermite { duration, .. } => {
                if duration.is_finite() { f64::from(duration.max(0.0)) } else { 0.0 }
            }
        }
    }
}

impl ScrollBarStyle {
    const fn with_track(thumb: Color, thumb_hover: Color, width: f32, hover_width: f32, track: Track) -> Self {
        Self {
            thumb,
            thumb_hover,
            thumb_press: None,
            track_fill: None,
            track_hover: None,
            track_border: None,
            arrows: None,
            width,
            hover_width,
            track,
        }
    }

    const fn pill(thumb: Color, thumb_hover: Color, track: Track) -> Self {
        Self::with_track(thumb, thumb_hover, 4.0, 4.0, track)
    }

    /// The kit's thumb: `border_base` and 6 points wide at rest, `border_strong` and 10 points
    /// under the pointer.
    pub fn from_kit(k: &Kit) -> Self {
        Self::with_track(k.c.border_base, k.c.border_strong, THUMB, THUMB_HOVER, KIT_TRACK)
    }

    /// `@opencode/ui`'s ScrollView thumb: always an overlay, hidden at rest and shown while the
    /// pointer is over the area or it scrolls; a 4 point `border_muted` pill that turns
    /// `border_strong` under the pointer or while dragged.
    pub fn scroll_view(k: &Kit) -> Self {
        Self::pill(k.c.border_muted, k.c.border_strong, SCROLL_VIEW_TRACK)
    }

    /// `@opencode/ui`'s `scrollbar.css`, the scroll bar of every plain `overflow: auto` box
    /// there: an 8 point strip beside the viewport (leave the room for it: the bar draws
    /// there, or over the viewport's edge with [`Self::inside`]), its track 4 points in from the
    /// ends and a 4 point `thumb` pill sized and placed as Chromium's thumb with its 2 point clear
    /// border, shown only while the pointer is over the area, and `thumb_hover` while the pointer
    /// is over the thumb or drags it. It shows and hides at once. Pass `border_muted` and
    /// `border_strong`.
    pub fn native(thumb: Color, thumb_hover: Color) -> Self {
        Self::pill(thumb, thumb_hover, NATIVE_TRACK)
    }

    /// `@opencode/ui`'s MenuScroll thumb, for menus, popovers and dialog lists such as the
    /// command palette: a 4 point `thumb` pill on an 8 point strip, shown only while the list
    /// scrolls (and 800 ms after) or the thumb is held or under the pointer, and `thumb_hover`
    /// under the pointer or held. Pass `border_muted` and `border_strong`.
    pub fn menu_scroll(thumb: Color, thumb_hover: Color) -> Self {
        Self::pill(thumb, thumb_hover, MENU_SCROLL_TRACK)
    }

    /// Floating overlay pill for wide Markdown tables (and, through
    /// [`MarkdownStyle::code_scroll_bar`](crate::MarkdownStyle::code_scroll_bar), code blocks): a 4 point `thumb` pill on an 8 point strip
    /// (2 points in from the edge, 4 points in from the ends, 24 long at least), hidden at rest
    /// and eased in over 200 ms while the pointer is over the table or the viewport scrolls (held
    /// 800 ms after), turning `thumb_hover` under the pointer or held, without capturing presses
    /// outside the thumb.
    #[cfg(feature = "markdown")]
    pub fn table_overlay(thumb: Color, thumb_hover: Color) -> Self {
        Self::pill(
            thumb,
            thumb_hover,
            Track { strip: 8.0, edge: 2.0, inset: 4.0, min_thumb: 24.0, ..SCROLL_VIEW_TRACK },
        )
    }

    /// Windows 11's scroll bar (`SysListView32`): an always-shown 17 point strip with a 17 point
    /// arrow button at each end, a centred 6 point thumb at least 17 points long with 2 point
    /// rounded corners, repeating track paging, 40 point arrow line steps, and Shift+click jump.
    /// Pair with [`Self::horizontal`] or [`ScrollBar::scroll_bars_xy_styled`] for sideways bars.
    /// When [`Kit::forced`] is set, colours automatically adapt to forced-colors mode; chain
    /// [`Self::system_contrast`] with [`rune::Cx::system_contrast`] for the full OS contrast
    /// palette.
    ///
    /// ```
    /// # use rune::{col, el, ScrollSpec};
    /// # use rune_kit_core::{Kit, ScrollBar, ScrollBarStyle};
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// col().key("list").w(240.0).h(200.0)
    ///     .scroll(ScrollSpec { stick_bottom: false })
    ///     .child(el().w_full().h(800.0))
    ///     .scroll_bar_styled(ScrollBarStyle::windows(&k))
    /// # ;
    /// ```
    pub fn windows(k: &Kit) -> Self {
        let base = Self {
            track_fill: Some(k.c.layer_02),
            arrows: Some(ArrowColors {
                ink: k.c.icon_muted,
                ink_hover: k.c.icon_base,
                ink_press: None,
                hover: k.c.hover,
                press: k.c.pressed,
            }),
            ..Self::with_track(k.c.icon_muted, k.c.icon_base, WINDOWS_THUMB, WINDOWS_THUMB, WINDOWS_TRACK)
        };
        match k.forced {
            Some(highlight) => base.system_contrast(Some(SystemContrast {
                window: k.c.bg_base,
                text: k.c.text_base,
                highlight,
                highlight_text: k.c.text_contrast,
                disabled: k.c.text_faint,
                button: k.c.bg_base,
                button_text: k.c.text_base,
                link: highlight,
            })),
            None => base,
        }
    }

    /// A [`Self::native`] bar over the viewport's own end edge, in room its content leaves there,
    /// rather than beside it: a plain `overflow-y: auto` box (a sidebar's list) whose styled
    /// scroll bar takes its 8 point gutter from the box while the content overflows. Give the
    /// content [`Self::strip`] of end padding while it overflows.
    pub fn inside(mut self) -> Self {
        self.track.gutter = false;
        self
    }

    /// Places the strip beside the viewport in reserved gutter space instead of over its edge.
    pub fn gutter(mut self) -> Self {
        self.track.gutter = true;
        self
    }

    /// Captures pointer drags only on the thumb, letting clicks on empty track space pass through.
    pub fn thumb_only(mut self) -> Self {
        self.track.thumb_only = true;
        self
    }

    /// Reveals an overlay bar only while scrolling (holding while hovered on the shown thumb).
    pub fn scroll_only(mut self) -> Self {
        self.track.scroll_only = true;
        self
    }

    /// The bar along the bottom edge of a viewport that scrolls sideways
    /// ([`El::scroll_x`](rune::El::scroll_x))
    /// rather than down its right edge.
    pub fn horizontal(mut self) -> Self {
        self.track.x = true;
        self
    }

    /// Shows an overlay bar while the pointer is over the element marked
    /// [`ScrollBar::scroll_bar_hover`] for this viewport, or over the thumb, rather than over
    /// the viewport, as `@opencode/ui` ScrollView's `thumbHoverTarget` reveals its thumb: a
    /// timeline whose root also holds the Jump to latest button floating over it, or a page
    /// whose thumb belongs to one of its columns.
    pub fn hover_target(mut self) -> Self {
        self.track.targeted = true;
        self
    }

    /// Starts the track `top` points further down the viewport than its top and ends its strip
    /// `end` points in from the viewport's end edge, as ScrollView's `thumbContainer` mounts its
    /// thumb in a track the page places: a column's gutter under its sticky header, with the
    /// track as long as the viewport below `top`, the thumb sized to it, and track pages stepped
    /// against the visible span below `top` (`viewport - top`).
    pub fn track_offset(mut self, top: f32, end: f32) -> Self {
        self.track.top = fin_ge(top, 0.0, 0.0);
        self.track.end = if end.is_finite() { end } else { 0.0 };
        self
    }

    /// How thick the strip beside the viewport is, for the room a [`Self::native`] bar takes
    /// (`TRACK`, the preset's own strip, or wider for a thumb too wide to sit in it).
    pub fn strip(&self) -> f32 {
        self.track.strip.max(self.widest() + 2.0 * self.track.edge)
    }

    /// The kit's thumb on Rune's neutral light or dark tokens, for apps without a kit.
    pub fn neutral(dark: bool) -> Self {
        Self::from_kit(&Kit::neutral(dark))
    }

    /// The thumb's colour at rest.
    pub fn thumb(mut self, c: Color) -> Self {
        self.thumb = c;
        self
    }

    /// The thumb's colour while the pointer is over the bar or holds the thumb (unless
    /// [`Self::thumb_press`] is set for an active drag).
    pub fn thumb_hover(mut self, c: Color) -> Self {
        self.thumb_hover = c;
        self
    }

    /// The thumb's colour while actively pressed and dragged (including a Shift+click track jump
    /// while held). Unset by default, falling back to [`Self::thumb_hover`].
    pub fn thumb_press(mut self, c: Color) -> Self {
        self.thumb_press = Some(c);
        self
    }

    /// Paints a trough fill behind the thumb at rest (CSS `::-webkit-scrollbar-track { background }`).
    /// Without [`Self::track_hover`], the same colour stays while hovered; by default no trough is
    /// drawn.
    ///
    /// ```
    /// # use rune_kit_core::{Kit, ScrollBarStyle};
    /// # let k = Kit::neutral(true);
    /// let style = ScrollBarStyle::native(k.c.border_base, k.c.border_strong)
    ///     .always_visible()
    ///     .track(k.c.layer_02);
    /// ```
    pub fn track(mut self, c: Color) -> Self {
        self.track_fill = Some(c);
        self
    }

    /// Paints a trough fill while the pointer is over the scroll bar strip or dragging it (CSS
    /// `::-webkit-scrollbar-track:hover { background }`). Pair with [`Self::track`] for a rest and
    /// hover pair, or set alone to show a trough only on hover.
    ///
    /// ```
    /// # use rune_kit_core::{Kit, ScrollBarStyle};
    /// # let k = Kit::neutral(true);
    /// let style = ScrollBarStyle::native(k.c.border_base, k.c.border_strong)
    ///     .always_visible()
    ///     .track(k.c.layer_02)
    ///     .track_hover(k.c.surface_hover);
    /// ```
    pub fn track_hover(mut self, c: Color) -> Self {
        self.track_hover = Some(c);
        self
    }

    /// Paints an inner separator border along the viewport-facing edge of the scroll bar strip
    /// (left in LTR and right in RTL for vertical bars; top for horizontal bars) without widening
    /// [`Self::strip`]. Non-positive or non-finite `width` clears the border.
    pub fn track_border(mut self, width: f32, c: Color) -> Self {
        self.track_border = (width.is_finite() && width > 0.0).then_some((width, c));
        self
    }

    fn map_arrows(mut self, f: impl FnOnce(&mut ArrowColors)) -> Self {
        if let Some(a) = &mut self.arrows {
            f(a);
        }
        self
    }

    /// Rest glyph ink colour for end arrow buttons. No-op on styles without end arrows.
    pub fn arrow_ink(self, c: Color) -> Self {
        self.map_arrows(|a| a.ink = c)
    }

    /// Hovered glyph ink colour for end arrow buttons (also used while pressed unless
    /// [`Self::arrow_ink_press`] is set). No-op on styles without end arrows.
    pub fn arrow_ink_hover(self, c: Color) -> Self {
        self.map_arrows(|a| a.ink_hover = c)
    }

    /// Pressed glyph ink colour for end arrow buttons. Unset by default, falling back to
    /// [`Self::arrow_ink_hover`]. No-op on styles without end arrows.
    pub fn arrow_ink_press(self, c: Color) -> Self {
        self.map_arrows(|a| a.ink_press = Some(c))
    }

    /// Background fill for an end arrow button while hovered. No-op on styles without end arrows.
    pub fn arrow_hover(self, c: Color) -> Self {
        self.map_arrows(|a| a.hover = c)
    }

    /// Background fill for an end arrow button while pressed. No-op on styles without end arrows.
    pub fn arrow_press(self, c: Color) -> Self {
        self.map_arrows(|a| a.press = c)
    }

    /// Adapts track, border, thumb, and end arrow colours to a Windows Contrast / CSS
    /// `forced-colors` palette ([`rune::Cx::system_contrast`]), leaving `self` unchanged when
    /// `contrast` is `None`. Chain [`Self::thumb_press`], [`Self::track_border`], or `arrow_*`
    /// setters afterwards to override individual slots.
    ///
    /// - Track: `window` fill (clearing any `track_hover`) and a `1.0` pt `button_text` inner border.
    /// - Thumb: `button_text` at rest, `highlight` on hover and press.
    /// - Arrows (when present): `button_text` rest ink; `highlight` hover fill with `highlight_text`
    ///   ink; `button_text` pressed fill with `button` ink.
    pub fn system_contrast(mut self, contrast: Option<SystemContrast>) -> Self {
        let Some(sc) = contrast else {
            return self;
        };
        self.thumb = sc.button_text;
        self.thumb_hover = sc.highlight;
        self.thumb_press = Some(sc.highlight);
        self.track_fill = Some(sc.window);
        self.track_hover = None;
        self.track_border = Some((1.0, sc.button_text));
        if let Some(a) = &mut self.arrows {
            a.ink = sc.button_text;
            a.ink_hover = sc.highlight_text;
            a.ink_press = Some(sc.button);
            a.hover = sc.highlight;
            a.press = sc.button_text;
        }
        self
    }

    /// Keeps the scroll bar visible whenever its content overflows, overriding overlay presets
    /// ([`Self::native`], [`Self::scroll_view`], [`Self::menu_scroll`]) and the system "Show
    /// scroll bars" preference ([`rune::ScrollBars`]). The bar still hides when the content fits.
    ///
    /// ```
    /// # use rune_kit_core::{Kit, ScrollBarStyle};
    /// # let k = Kit::neutral(true);
    /// let style = ScrollBarStyle::native(k.c.border_muted, k.c.border_strong)
    ///     .inside()
    ///     .always_visible();
    /// ```
    pub fn always_visible(mut self) -> Self {
        self.track.show = ShowMode::Always;
        self
    }

    /// Sets the track's gap from both ends of the viewport, in points (clamped at 0), without
    /// changing the strip width, thumb width or clear border (CSS
    /// `::-webkit-scrollbar-track { margin }`).
    ///
    /// ```
    /// # use rune_kit_core::{Kit, ScrollBarStyle};
    /// # let k = Kit::neutral(true);
    /// let style = ScrollBarStyle::from_kit(&k).track_inset(4.0).min_thumb(40.0);
    /// ```
    pub fn track_inset(mut self, inset: f32) -> Self {
        self.track.inset = fin_ge(inset, 0.0, self.track.inset);
        self
    }

    /// The thumb's width at rest, in points.
    pub fn width(mut self, w: f32) -> Self {
        self.width = fin_ge(w, 1.0, self.width);
        self
    }

    /// The thumb's width while the pointer is over the bar or holds the thumb; the same as
    /// [`Self::width`] for a thumb that doesn't widen.
    pub fn hover_width(mut self, w: f32) -> Self {
        self.hover_width = fin_ge(w, 1.0, self.hover_width);
        self
    }

    /// The sizes a `::-webkit-scrollbar` look sets, for a [`Self::native`] bar that copies another
    /// page's: the bar `size` wide (its `width`), the thumb drawn inside a clear `thumb_border`
    /// all round (`border: Npx solid transparent; background-clip: content-box`), so as wide as
    /// `size` less two borders, and the track `track_margin` in from each end
    /// (`::-webkit-scrollbar-track { margin }`). [`Self::native`] is `(8.0, 2.0, 4.0)`.
    pub fn webkit_parts(mut self, size: f32, thumb_border: f32, track_margin: f32) -> Self {
        let (size, thumb_border) = (fin_ge(size, 1.0, self.track.strip), fin_ge(thumb_border, 0.0, self.track.border));
        let width = (size - 2.0 * thumb_border).max(1.0);
        self.track.strip = size;
        self.track.edge = thumb_border;
        self.track.border = thumb_border;
        self.track.inset = fin_ge(track_margin, 0.0, self.track.inset);
        (self.width, self.hover_width) = (width, width);
        self
    }

    /// Sets how long an overlay scroll bar stays up after scrolling, thumb release, or pointer
    /// leave before fading (`Duration::ZERO` fades immediately; no-op when always visible).
    pub fn hold(mut self, hold: Duration) -> Self {
        self.track.hold = hold;
        self
    }

    /// Sets the fade-in (`enter`) and fade-out (`leave`) opacity animations (`Anim`, `Curve`,
    /// `Spring`, or `SpringPair`). Non-converging [`Curve::Decay`] normalizes to [`Curve::Instant`],
    /// `enter` delay is stripped so scroll pulses reveal immediately, and positive finite `leave`
    /// delay extends [`Self::hold`] so pulse, hit-gate, and `PoseOnly` deadlines stay aligned.
    pub fn fade(mut self, enter: impl Into<Anim>, leave: impl Into<Anim>) -> Self {
        let (enter, _) = sanitize_fade_anim(enter.into());
        let (leave, leave_delay) = sanitize_fade_anim(leave.into());
        self.track.enter = enter;
        self.track.leave = leave;
        self.track.leave_delay = leave_delay;
        self
    }

    /// The thumb is never shorter than `len` points, its clear border included.
    pub fn min_thumb(mut self, len: f32) -> Self {
        self.track.min_thumb = fin_ge(len, 0.0, self.track.min_thumb);
        self
    }

    /// The thumb is never shorter than `ratio` (`0.0..=1.0`) of the track length, clear border
    /// included, composed with [`Self::min_thumb`] via `max` (non-finite values reset to `0.0`).
    pub fn min_thumb_ratio(mut self, ratio: f32) -> Self {
        self.track.min_thumb_ratio = if ratio.is_finite() { ratio.clamp(0.0, 1.0) } else { 0.0 };
        self
    }

    /// Sizes and places the thumb in whole device pixels, `scale` of them to a point, as Chromium
    /// does a native scroll bar's (its length rounded, its place truncated): for a look that copies
    /// one ([`Self::native`]), so the thumb lands on the browser's pixels at every offset. 0, the
    /// default, leaves both unrounded.
    pub fn device_pixels(mut self, scale: f32) -> Self {
        self.track.pixels = fin_ge(scale, 0.0, 0.0);
        self
    }

    /// Steers thumb drags and track page steps for lists whose rows are evenly spaced `points`
    /// apart, so continuous drags don't alias onto whole-row multiples that read as still or
    /// moving backwards.
    ///
    /// When positive:
    /// - Continuous thumb drags whose step is at least half a row step whole rows plus a quarter
    ///   row in the drag direction, staying within half a row of the thumb and landing exact at
    ///   `0.0` and `max`. Short lists where a pixel of thumb is under half a row stay linear.
    /// - A fine nudge after the thumb rests for at least 100 ms moves by the exact raw delta from
    ///   the previous thumb position without a catch-up jump.
    /// - Track page steps snap to whole rows plus a quarter row when `0.9 * visible >= points`,
    ///   falling back to `0.9 * visible` otherwise.
    ///
    /// `0.0` (the default) disables steering; non-positive or non-finite values disable it too.
    ///
    /// ```
    /// # use rune_kit_core::{Kit, ScrollBarStyle};
    /// # let k = Kit::neutral(true);
    /// let style = ScrollBarStyle::from_kit(&k).row_pitch(276.0);
    /// ```
    pub fn row_pitch(mut self, points: f32) -> Self {
        self.track.row_pitch = if points.is_finite() && points > 0.0 { points } else { 0.0 };
        self
    }

    /// The widest the thumb gets.
    pub(super) fn widest(&self) -> f32 {
        self.width.max(self.hover_width)
    }

    /// Corner radius for the thumb element.
    pub(super) fn thumb_radius(&self) -> f32 {
        let half = self.widest() / 2.0;
        self.track.thumb_radius.map_or(half, |r| r.min(half))
    }

    pub(crate) fn top_offset(&self) -> f32 {
        self.track.top
    }

    pub(crate) fn end_offset(&self) -> f32 {
        self.track.end
    }

    /// Delay before a hover-revealed overlay strip accepts pointer hits (0 for instant bars).
    pub(super) fn reveal_hit_delay(&self) -> f32 {
        if is_instant_anim(self.track.enter) { return 0.0; }
        let delay = if self.track.enter.delay.is_nan() { 0.0 } else { self.track.enter.delay.max(0.0) };
        let dur = self.track.enter.curve.logical_duration();
        (delay + if dur.is_nan() { 0.0 } else { dur.max(0.0) }).min(REVEAL_HIT_DELAY)
    }
}
