//! Input-control metrics (`SwitchMetrics`, `SwitchLook`, `FieldMetrics`, `TextAreaMetrics`,
//! `CheckboxColors`, `CheckboxMetrics`, `SegmentedMetrics`, `SegmentedLook`,
//! `ProgressMetrics`, `KeybindMetrics`, `StandardSwitchMetrics`) and their built-in tables.

use rune::{Color, TextStyle};

use super::BySize;
use crate::Kit;

/// A compact [`Switch`](crate::Switch)'s track and knob at one size. The track is a capsule and
/// the knob a pill, `inset` points in from the track's edges.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SwitchMetrics {
    pub track_width: f32,
    pub track_height: f32,
    pub knob_width: f32,
    pub knob_height: f32,
    pub inset: f32,
}

impl SwitchMetrics {
    /// The built-in table: `NSSwitch`'s track and knob, measured on macOS 27.
    pub const NS_SWITCH: BySize<SwitchMetrics> = {
        const fn m(track_width: f32, track_height: f32, knob_width: f32, knob_height: f32, inset: f32) -> SwitchMetrics {
            SwitchMetrics { track_width, track_height, knob_width, knob_height, inset }
        }
        BySize {
            mini: m(36.0, 16.0, 21.0, 14.0, 1.0),
            small: m(44.0, 20.0, 26.0, 16.0, 2.0),
            regular: m(54.0, 24.0, 32.0, 20.0, 2.0),
            large: m(64.0, 28.0, 38.0, 24.0, 2.0),
            extra_large: m(80.0, 36.0, 48.0, 30.0, 3.0),
        }
    };
}

/// How a compact or web [`Switch`](crate::Switch) paints its track and knob over their fills.
/// Shadows stay in `Kit::elevation` (`switch_on`, `switch_off`, `elements`).
///
/// ```
/// # use rune_kit_core::{Kit, Switch, SwitchLook};
/// let mut k = Kit::neutral(true);
/// k.metrics.switch_look = Some(SwitchLook { track_border: 1.0, ..SwitchLook::flat(&k) });
/// let _ = Switch::new(true).build(&k);
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SwitchLook {
    /// The track's sheen: a white gradient that brightens towards its bottom.
    pub sheen: bool,
    /// The knob's depth gradient and its 0.5 point rim, from `c.depth_top` and `c.depth_bottom`.
    pub knob_depth: bool,
    /// The track's border width; 0 draws none.
    pub track_border: f32,
    /// The track border's colour while off.
    pub track_border_off: Color,
    /// The track border's colour while on.
    pub track_border_on: Color,
}

impl SwitchLook {
    /// The built-in look: sheen and knob depth, no track border (`c.border_base` off and
    /// `c.bg_accent` on once a width is set).
    pub fn kit(k: &Kit) -> SwitchLook {
        SwitchLook { sheen: true, knob_depth: true, track_border: 0.0, track_border_off: k.c.border_base, track_border_on: k.c.bg_accent }
    }

    /// Plain fills: no sheen, no knob gradient or rim, no track border.
    pub fn flat(k: &Kit) -> SwitchLook {
        SwitchLook { sheen: false, knob_depth: false, ..SwitchLook::kit(k) }
    }
}

/// A boxed [`TextInput`](crate::TextInput)'s and [`TextArea`](crate::TextArea)'s box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FieldMetrics {
    /// A `TextInput`'s height unless `.height` is set (at least its line plus 12).
    pub height: f32,
    /// The same with `.large()`.
    pub large_height: f32,
    /// A `TextInput`'s padding left and right of its text, or left of its leading icon. The
    /// text keeps the 6 point gap that follows the field's leading spacer, so with no leading
    /// icon it starts at least 6 points in: a `padding_x` below 6 still starts it at 6. The
    /// right padding is `padding_x` as given.
    pub padding_x: f32,
    pub radius: f32,
    /// The focus outline's width. It is drawn in `c.border_focus`; an invalid field's outline
    /// takes the same shape in `c.danger.fg`.
    pub focus_width: f32,
    /// The focus outline's offset outward from the box's edge, as `El::outline` takes it:
    /// `-focus_width` draws the ring just inside the edge, 0 or more a halo outside it.
    pub focus_offset: f32,
}

impl FieldMetrics {
    /// The built-in box: 28 points tall (32 large), 8 points in, `k.radius.md` corners and a
    /// 1 point focus outline just inside the edge.
    pub fn kit(k: &Kit) -> FieldMetrics {
        FieldMetrics {
            height: 28.0,
            large_height: 32.0,
            padding_x: 8.0,
            radius: k.radius.md,
            focus_width: 1.0,
            focus_offset: -1.0,
        }
    }
}

/// A [`TextArea`](crate::TextArea)'s text style and padding.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextAreaMetrics {
    pub style: TextStyle,
    /// Padding on every side.
    pub padding: f32,
}

impl TextAreaMetrics {
    /// The built-in look: `k.ty.ui` on a 1.35 line, 8 points in.
    pub fn kit(k: &Kit) -> TextAreaMetrics {
        TextAreaMetrics { style: TextStyle { line_height: (13.0f32 * 1.35 * 2.0).round() / 2.0, ..k.ty.ui }, padding: 8.0 }
    }
}

/// A [`Checkbox`](crate::Checkbox)'s checked/unchecked colours and box geometry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CheckboxColors {
    pub fill: Color,
    pub border: Color,
    pub mark: Color,
    /// Optional fill colour while unchecked (`None` keeps `Color::TRANSPARENT`).
    pub unchecked_fill: Option<Color>,
    /// Optional border colour while unchecked (`None` keeps `k.c.border_weak`).
    pub unchecked_border: Option<Color>,
    /// Square box width and height in points (`16.0` by default).
    pub size: f32,
    /// Corner radius of the checkbox box (`k.radius.sm` by default).
    pub radius: f32,
    /// Border width in points (`1.0` by default; `0.0` omits the border).
    pub border_width: f32,
}

impl CheckboxColors {
    /// The built-in colours and box geometry: `c.surface_weak` with a `c.std_border` edge and a
    /// `c.std_icon` mark while checked, transparent with `c.border_weak` while unchecked, 16 × 16
    /// box with `k.radius.sm` corners and a 1-point border.
    pub fn kit(k: &Kit) -> CheckboxColors {
        CheckboxColors {
            fill: k.c.surface_weak,
            border: k.c.std_border,
            mark: k.c.std_icon,
            unchecked_fill: None,
            unchecked_border: None,
            size: 16.0,
            radius: k.radius.sm,
            border_width: 1.0,
        }
    }
}

/// A [`Checkbox`](crate::Checkbox)'s spacing and unscaled label/description line heights.
///
/// ```
/// # use rune_kit_core::{Checkbox, CheckboxMetrics, Kit};
/// let mut k = Kit::neutral(true);
/// k.metrics.checkbox_metrics = Some(CheckboxMetrics {
///     gap: 8.0,
///     text_gap: 2.0,
///     ..CheckboxMetrics::kit(&k)
/// });
/// let _ = Checkbox::new(true).label("Remember me").build(&k);
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CheckboxMetrics {
    /// Horizontal gap between the checkbox indicator box and its text column (`12.0` by default).
    pub gap: f32,
    /// Vertical gap between the visible label and description (`0.0` by default).
    pub text_gap: f32,
    /// Unscaled line height for the checkbox label in points (`24.0` by default).
    pub label_line_height: f32,
    /// Unscaled line height for the checkbox description in points (`15.6` by default).
    pub description_line_height: f32,
}

impl CheckboxMetrics {
    /// The built-in spacing and line heights: `12.0` gap, `0.0` text gap, `24.0` label line
    /// height, and `15.6` description line height.
    pub fn kit(_k: &Kit) -> CheckboxMetrics {
        CheckboxMetrics {
            gap: 12.0,
            text_gap: 0.0,
            label_line_height: 24.0,
            description_line_height: 15.6,
        }
    }
}

/// A [`SegmentedControl`](crate::SegmentedControl)'s height, horizontal segment padding, corner
/// radius, and the groove left around the selected pill and between segments.
///
/// ```
/// # use rune_kit_core::{Kit, SegmentedControl, SegmentedMetrics};
/// let mut k = Kit::neutral(true);
/// k.metrics.segmented = Some(SegmentedMetrics { height: 24.0, padding_x: 8.0, ..SegmentedMetrics::kit(&k) });
/// let _ = SegmentedControl::new(&["List", "Grid"], Some(0)).build(&k);
///
/// // A 20-point pill with 2 points of groove around it and between segments.
/// k.metrics.segmented = Some(SegmentedMetrics { inset: 2.0, gap: 2.0, ..SegmentedMetrics::kit(&k) });
/// let _ = SegmentedControl::new(&["Edit", "Color", "Export"], Some(0)).build(&k);
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SegmentedMetrics {
    pub height: f32,
    /// Padding left and right of each segment's content.
    pub padding_x: f32,
    pub radius: f32,
    /// Groove between the control's edge and its segments, so the selected pill sits inside it
    /// (`height - 2 * inset` tall, with `radius - inset` corners). At most half the height.
    pub inset: f32,
    /// Space between neighbouring segments.
    pub gap: f32,
}

impl SegmentedMetrics {
    /// The built-in box: 28 points tall, 12 points of side padding, `k.radius.md` corners, and a
    /// pill that fills its segment (no inset, no gap).
    pub fn kit(k: &Kit) -> SegmentedMetrics {
        SegmentedMetrics { height: 28.0, padding_x: 12.0, radius: k.radius.md, inset: 0.0, gap: 0.0 }
    }
}

/// How a [`SegmentedControl`](crate::SegmentedControl) paints its track groove, active indicator,
/// and segment text/icon inks.
///
/// ```
/// # use rune_kit_core::{Kit, SegmentedControl, SegmentedLook};
/// let mut k = Kit::neutral(true);
/// k.metrics.segmented_look = Some(SegmentedLook::recessed(&k));
/// let _ = SegmentedControl::new(&["List", "Grid"], Some(0)).build(&k);
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SegmentedLook {
    /// Fill colour of the outer track groove (`k.c.layer_01` by default).
    pub track_fill: Color,
    /// Spread/border width of the track outline in points (`0.5` by default; `0.0` omits it).
    pub track_border_width: f32,
    /// Colour of the track outline (`k.c.border_base` by default).
    pub track_border_color: Color,
    /// Fill colour of the active segment indicator (`k.c.bg_base` by default).
    pub indicator_fill: Color,
    /// Spread/border width of the active indicator outline in points (`0.5` by default; `0.0`
    /// omits it).
    pub indicator_border_width: f32,
    /// Colour of the active indicator outline (`k.c.border_strong` by default).
    pub indicator_border_color: Color,
    /// Whether the active indicator lifts with `k.elevation.elements` (`false` by default), on top
    /// of its fill and any indicator outline.
    pub indicator_elevated: bool,
    /// Fill painted under an unselected hovered segment (`k.c.hover` by default). Also the live
    /// hover overlay on interactive segments.
    pub hover_fill: Color,
    /// Text and icon ink colour for selected (and hovered) segments (`k.c.text_base` by default).
    pub active_ink: Color,
    /// Text and icon ink colour for unselected segments (`k.c.text_muted` by default).
    pub inactive_ink: Color,
    /// Flat presentation: paints crisp hairline borders instead of raised spread box shadows
    /// ([`SegmentedLook::flat`] also zeroes both border widths and drops indicator elevation unless
    /// overridden).
    pub flat: bool,
}

impl SegmentedLook {
    /// The built-in raised look: `k.c.layer_01` groove with a `0.5`-point `k.c.border_base` ring,
    /// `k.c.bg_base` indicator with a `0.5`-point `k.c.border_strong` ring, and `k.c.text_base` /
    /// `k.c.text_muted` inks.
    pub fn kit(k: &Kit) -> SegmentedLook {
        SegmentedLook {
            track_fill: k.c.layer_01,
            track_border_width: 0.5,
            track_border_color: k.c.border_base,
            indicator_fill: k.c.bg_base,
            indicator_border_width: 0.5,
            indicator_border_color: k.c.border_strong,
            indicator_elevated: false,
            hover_fill: k.c.hover,
            active_ink: k.c.text_base,
            inactive_ink: k.c.text_muted,
            flat: false,
        }
    }

    /// Plain flat look: `flat: true` with zero track and indicator border widths and no indicator
    /// elevation, keeping the kit's track, indicator, and ink fills.
    pub fn flat(k: &Kit) -> SegmentedLook {
        SegmentedLook {
            track_border_width: 0.0,
            indicator_border_width: 0.0,
            indicator_elevated: false,
            flat: true,
            ..SegmentedLook::kit(k)
        }
    }

    /// Recessed track with a lifted active indicator: the groove takes a `0.5`-point
    /// `k.c.border_muted` outline and the indicator drops its own outline, lifting instead with
    /// `k.elevation.elements` (`indicator_elevated: true`, `indicator_border_width: 0.0`).
    ///
    /// Dark kits paint the groove `k.c.bg_deep` under a `k.c.layer_02` indicator; light kits paint
    /// it `k.c.layer_02` under a `k.c.bg_base` indicator. Inks and [`Self::hover_fill`] keep
    /// [`Self::kit`]'s defaults.
    pub fn recessed(k: &Kit) -> SegmentedLook {
        let (track_fill, indicator_fill) =
            if k.dark { (k.c.bg_deep, k.c.layer_02) } else { (k.c.layer_02, k.c.bg_base) };
        SegmentedLook {
            track_fill,
            track_border_width: 0.5,
            track_border_color: k.c.border_muted,
            indicator_fill,
            indicator_border_width: 0.0,
            indicator_border_color: k.c.border_strong,
            indicator_elevated: true,
            ..SegmentedLook::kit(k)
        }
    }
}

/// A linear [`Progress`](crate::Progress) bar's track height, rim width, track corner radius,
/// and fill corner radius.
///
/// ```
/// # use rune_kit_core::{Kit, Progress, ProgressMetrics};
/// let mut k = Kit::neutral(true);
/// k.metrics.progress = Some(ProgressMetrics { border_width: 0.0, ..ProgressMetrics::kit(&k) });
/// let _ = Progress::new(Some(0.6)).build(&k);
///
/// // A slim 4-point bar with no rim and a square fill end inside the rounded track.
/// k.metrics.progress = Some(ProgressMetrics { height: 4.0, border_width: 0.0, fill_radius: 0.0, ..ProgressMetrics::kit(&k) });
/// let _ = Progress::new(Some(0.4)).build(&k);
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProgressMetrics {
    pub height: f32,
    /// Track rim width; `0.0` omits the border.
    pub border_width: f32,
    /// Corner radius of the outer track (`999.0` for a pill track; `0.0` for square ends).
    pub track_radius: f32,
    /// Corner radius of the filled bar (`999.0` for a pill end; `0.0` ends the fill square while
    /// a rounded track still clips it inside its rounded ends).
    pub fill_radius: f32,
}

impl ProgressMetrics {
    /// The built-in track: 8 points tall with a 1 point rim and pill ends
    /// (`track_radius: 999.0`, `fill_radius: 999.0`).
    pub fn kit(_k: &Kit) -> ProgressMetrics {
        ProgressMetrics { height: 8.0, border_width: 1.0, track_radius: 999.0, fill_radius: 999.0 }
    }
}

/// A [`Keybind`](crate::Keybind) keycap's height (and minimum width), horizontal padding,
/// corner radius, optional border rim, and label text style.
///
/// ```
/// # use rune_kit_core::{Keybind, KeybindMetrics, Kit};
/// let mut k = Kit::neutral(true);
/// k.metrics.keybind = Some(KeybindMetrics {
///     height: 20.0,
///     padding_x: 6.0,
///     border_width: 1.0,
///     label: k.ty.text_xsmall_medium,
///     ..KeybindMetrics::kit(&k)
/// });
/// let _ = Keybind::new(&["⌘", "K"]).build(&k);
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KeybindMetrics {
    /// Keycap height and minimum width.
    pub height: f32,
    /// Padding left and right of each keycap's label.
    pub padding_x: f32,
    pub radius: f32,
    /// Keycap rim width on `Neutral` keycaps; `0.0` omits the border. `Ghost` stays unbordered.
    pub border_width: f32,
    /// Keycap border colour once [`Self::border_width`] is positive; fully transparent omits it.
    pub border_color: Color,
    /// Label text style.
    pub label: TextStyle,
    /// Optional fill colour on `Neutral` keycaps (`None` keeps `k.c.layer_03`). `Ghost` stays
    /// transparent.
    pub fill: Option<Color>,
    /// Optional text colour on `Neutral` keycaps (`None` keeps `k.c.text_muted`). `Ghost` keeps
    /// `k.c.text_faint`.
    pub text_color: Option<Color>,
}

impl KeybindMetrics {
    /// The built-in keycap: 14 points tall, 4 points of side padding, `k.radius.xs` corners, no
    /// border (`k.c.border_base` once [`Self::border_width`] is positive), `k.ty.small_medium`
    /// on an 11 point line, and default `k.c.layer_03` / `k.c.text_muted` neutral colours.
    pub fn kit(k: &Kit) -> KeybindMetrics {
        KeybindMetrics {
            height: 14.0,
            padding_x: 4.0,
            radius: k.radius.xs,
            border_width: 0.0,
            border_color: k.c.border_base,
            label: TextStyle { line_height: 11.0, ..k.ty.small_medium },
            fill: None,
            text_color: None,
        }
    }
}

/// A standard [`Switch`](crate::Switch)'s (`Switch::standard`) track and thumb geometry.
///
/// ```
/// # use rune_kit_core::{Kit, StandardSwitchMetrics, Switch};
/// let mut k = Kit::neutral(true);
/// k.metrics.standard_switch = Some(StandardSwitchMetrics {
///     track_width: 32.0,
///     track_height: 20.0,
///     thumb: 16.0,
///     ..StandardSwitchMetrics::kit(&k)
/// });
/// let _ = Switch::new(true).standard().build(&k);
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StandardSwitchMetrics {
    pub track_width: f32,
    pub track_height: f32,
    /// Diameter of the checked thumb; unchecked adds the 1 point border on each side.
    pub thumb: f32,
    /// Space between the track edge and the checked thumb.
    pub inset: f32,
}

impl StandardSwitchMetrics {
    /// The built-in standard switch: a 28 × 16 track with a 14 point thumb, 1 point inside.
    pub fn kit(_k: &Kit) -> StandardSwitchMetrics {
        StandardSwitchMetrics { track_width: 28.0, track_height: 16.0, thumb: 14.0, inset: 1.0 }
    }
}
