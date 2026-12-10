//! Component metrics a theme can set on [`Kit::metrics`](crate::Kit::metrics): the sizes,
//! padding, radii, text style and colours some controls otherwise fix in code. Each entry is
//! `None` by default, and a `None` entry keeps the control's built-in look, which follows the
//! kit's other tokens (`radius`, `ty`, `c`) as they are when the control is built.

use rune::{Color, TextStyle};

use crate::{ControlSize, Kit};

mod controls;
mod overlays;

pub use controls::{BadgeMetrics, CalloutMetrics, FocusRingMetrics, ImageZoomMetrics, RadioLook};
pub use overlays::{DialogMetrics, MenuMetrics, PopoverMetrics, PopupBackdrop, PopupRowMetrics, SelectMetrics};

pub(crate) fn non_neg(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

pub(crate) fn unit_alpha(v: f32) -> f32 {
    if v.is_nan() { 1.0 } else { v.clamp(0.0, 1.0) }
}

/// One value per [`ControlSize`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BySize<T> {
    pub mini: T,
    pub small: T,
    pub regular: T,
    pub large: T,
    pub extra_large: T,
}

impl<T: Copy> BySize<T> {
    /// The value for `size`.
    pub fn get(&self, size: ControlSize) -> T {
        match size {
            ControlSize::Mini => self.mini,
            ControlSize::Small => self.small,
            ControlSize::Regular => self.regular,
            ControlSize::Large => self.large,
            ControlSize::ExtraLarge => self.extra_large,
        }
    }
}

/// A push [`Button`](crate::Button)'s box at one size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ButtonMetrics {
    pub height: f32,
    /// Padding left and right of the label.
    pub padding_x: f32,
    pub radius: f32,
    pub icon: f32,
}

impl ButtonMetrics {
    /// The built-in table, as macOS 27's `NSButton` push buttons measure (16, 20, 24, 28 and 36
    /// points tall), with corners from `k.radius`. Large and ExtraLarge are capsules there; here
    /// they take the theme's larger radii.
    pub fn kit(k: &Kit) -> BySize<ButtonMetrics> {
        let m = |height, padding_x, radius, icon| ButtonMetrics { height, padding_x, radius, icon };
        BySize {
            mini: m(16.0, 8.0, k.radius.sm, 12.0),
            small: m(20.0, 10.0, k.radius.sm, 14.0),
            regular: m(24.0, 12.0, k.radius.md, 16.0),
            large: m(28.0, 14.0, k.radius.lg, 16.0),
            extra_large: m(36.0, 18.0, k.radius.xl, 16.0),
        }
    }
}

/// A square [`IconButton`](crate::IconButton)'s box and glyph size at one size.
///
/// ```
/// # use rune_kit_core::{BySize, ControlSize, IconButton, IconButtonMetrics, Kit};
/// let mut k = Kit::neutral(true);
/// let ib = |size, radius, icon| IconButtonMetrics { size, radius, icon };
/// k.metrics.icon_button = Some(BySize {
///     mini: ib(24.0, 6.0, 14.0),
///     small: ib(28.0, 8.0, 16.0),
///     regular: ib(32.0, 8.0, 16.0),
///     large: ib(36.0, 10.0, 18.0),
///     extra_large: ib(40.0, 10.0, 20.0),
/// });
/// let _ = IconButton::new(k.glyph.close).control_size(ControlSize::Regular).build(&k);
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IconButtonMetrics {
    /// Width and height of the square button, in points.
    pub size: f32,
    pub radius: f32,
    /// Glyph size, in points.
    pub icon: f32,
}

impl IconButtonMetrics {
    /// The built-in table: 16, 20, 24, 28 and 36 point squares with `k.radius` corners
    /// (`sm`, `sm`, `md`, `md`, `lg`) and 12, 16, 16, 16 and 18 point glyphs.
    pub fn kit(k: &Kit) -> BySize<IconButtonMetrics> {
        let m = |size, radius, icon| IconButtonMetrics { size, radius, icon };
        BySize {
            mini: m(16.0, k.radius.sm, 12.0),
            small: m(20.0, k.radius.sm, 16.0),
            regular: m(24.0, k.radius.md, 16.0),
            large: m(28.0, k.radius.md, 16.0),
            extra_large: m(36.0, k.radius.lg, 18.0),
        }
    }
}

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

/// Overrides for metrics some controls otherwise fix in code. `Metrics::default()` overrides
/// nothing.
///
/// ```
/// # use rune_kit_core::{
/// #     BySize, ButtonMetrics, DialogMetrics, FieldMetrics, IconButtonMetrics, KeybindMetrics,
/// #     Kit, MenuMetrics, PopupRowMetrics, ProgressMetrics, SegmentedMetrics, SwitchLook,
/// # };
/// let mut k = Kit::neutral(true);
/// // Tailwind's 24/28/32/36 buttons and matching square icon buttons.
/// let m = |height, padding_x, radius| ButtonMetrics { height, padding_x, radius, icon: 16.0 };
/// k.metrics.button = Some(BySize {
///     mini: m(24.0, 8.0, 6.0),
///     small: m(28.0, 10.0, 8.0),
///     regular: m(32.0, 10.0, 8.0),
///     large: m(36.0, 12.0, 10.0),
///     extra_large: m(40.0, 16.0, 10.0),
/// });
/// let ib = |size, radius| IconButtonMetrics { size, radius, icon: 16.0 };
/// k.metrics.icon_button = Some(BySize {
///     mini: ib(24.0, 6.0),
///     small: ib(28.0, 8.0),
///     regular: ib(32.0, 8.0),
///     large: ib(36.0, 10.0),
///     extra_large: ib(40.0, 10.0),
/// });
/// // A 32 point field, 11 points in, with a 3 point focus halo outside its edge.
/// k.metrics.field = Some(FieldMetrics {
///     height: 32.0,
///     padding_x: 11.0,
///     radius: 10.0,
///     focus_width: 3.0,
///     focus_offset: 0.0,
///     ..FieldMetrics::kit(&k)
/// });
/// // Dense flat controls and overlays.
/// k.metrics.segmented = Some(SegmentedMetrics { height: 24.0, padding_x: 8.0, ..SegmentedMetrics::kit(&k) });
/// k.metrics.disclosure_header_height = Some(26.0);
/// k.metrics.progress = Some(ProgressMetrics { height: 6.0, ..ProgressMetrics::kit(&k) });
/// k.metrics.divider_thickness = Some(0.5);
/// k.metrics.keybind = Some(KeybindMetrics { height: 16.0, ..KeybindMetrics::kit(&k) });
/// k.metrics.text_area_min_height = Some(60.0);
/// k.metrics.switch_look = Some(SwitchLook { track_border: 1.0, ..SwitchLook::flat(&k) });
/// k.metrics.dialog = Some(DialogMetrics { padding: 12.0, ..DialogMetrics::kit(&k) });
/// k.metrics.popup_row = Some(PopupRowMetrics { height: 24.0, ..PopupRowMetrics::kit(&k) });
/// k.metrics.menu = Some(MenuMetrics { standard_inner_border: 0.0, ..MenuMetrics::kit(&k) });
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Metrics {
    /// Push [`Button`](crate::Button) boxes per [`ControlSize`]; else [`ButtonMetrics::kit`].
    /// The deprecated `ButtonSize` sizes keep their own metrics.
    pub button: Option<BySize<ButtonMetrics>>,
    /// Square [`IconButton`](crate::IconButton) boxes and glyph sizes per [`ControlSize`]; else
    /// [`IconButtonMetrics::kit`].
    pub icon_button: Option<BySize<IconButtonMetrics>>,
    /// Compact [`Switch`](crate::Switch) sizes per [`ControlSize`]; else
    /// [`SwitchMetrics::NS_SWITCH`]. The web and standard appearances keep their own.
    pub switch: Option<BySize<SwitchMetrics>>,
    /// Compact and web [`Switch`](crate::Switch) sheen, knob depth and track border; else
    /// [`SwitchLook::kit`]. The standard appearance keeps its own.
    pub switch_look: Option<SwitchLook>,
    /// Boxed text fields; else [`FieldMetrics::kit`].
    pub field: Option<FieldMetrics>,
    /// [`TextArea`](crate::TextArea); else [`TextAreaMetrics::kit`].
    pub text_area: Option<TextAreaMetrics>,
    /// Keyboard focus-ring width and offset for buttons and controls; else [`FocusRingMetrics::kit`].
    pub focus_ring: Option<FocusRingMetrics>,
    /// [`Checkbox`](crate::Checkbox) colours and box geometry; else [`CheckboxColors::kit`].
    pub checkbox: Option<CheckboxColors>,
    /// [`RadioItem`](crate::RadioItem) / [`RadioGroup`](crate::RadioGroup) look; else [`RadioLook::kit`].
    pub radio_look: Option<RadioLook>,

    // Controls and containers (#2362).
    /// [`SegmentedControl`](crate::SegmentedControl) height, side padding and corner radius; else
    /// [`SegmentedMetrics::kit`].
    pub segmented: Option<SegmentedMetrics>,
    /// [`Collapsible`](crate::Collapsible) and [`Accordion`](crate::Accordion) header row height;
    /// else `32.0`.
    pub disclosure_header_height: Option<f32>,
    /// Linear [`Progress`](crate::Progress) track height, rim width and fill corner radius; else
    /// [`ProgressMetrics::kit`].
    pub progress: Option<ProgressMetrics>,
    /// [`Divider`](crate::Divider) rule thickness in points; else `1.0`.
    pub divider_thickness: Option<f32>,
    /// [`Keybind`](crate::Keybind) keycap height, side padding, corner radius, border and label
    /// text style; else [`KeybindMetrics::kit`].
    pub keybind: Option<KeybindMetrics>,
    /// Minimum height for non-auto-growing [`TextArea`](crate::TextArea) boxes; else `80.0`.
    pub text_area_min_height: Option<f32>,
    /// Standard [`Switch`](crate::Switch) (`Switch::standard`) track and thumb geometry; else
    /// [`StandardSwitchMetrics::kit`].
    pub standard_switch: Option<StandardSwitchMetrics>,
    /// [`Badge`](crate::Badge) box geometry and border width; else [`BadgeMetrics::kit`].
    pub badge: Option<BadgeMetrics>,
    /// [`Callout`](crate::Callout) padding, gap, radius, border width, and neutral surface; else
    /// [`CalloutMetrics::kit`].
    pub callout: Option<CalloutMetrics>,
    /// [`Preview`](crate::Preview), [`PreviewFrame`](crate::PreviewFrame), and
    /// [`Stage`](crate::Stage) control-bar and backdrop surfaces; else [`ImageZoomMetrics::kit`].
    pub image_zoom: Option<ImageZoomMetrics>,

    // Overlays (#2362, #2364).
    /// [`Dialog`](crate::Dialog) radius, header padding, and title style; else [`DialogMetrics::kit`].
    pub dialog: Option<DialogMetrics>,
    /// Compact [`Menu`](crate::Menu), [`Select`](crate::Select), and [`PopupList`](crate::PopupList)
    /// row height and radius; else [`PopupRowMetrics::kit`].
    pub popup_row: Option<PopupRowMetrics>,
    /// [`Select`](crate::Select) trigger chevron; else [`SelectMetrics::kit`].
    pub select: Option<SelectMetrics>,
    /// [`Popover`](crate::Popover) default width limits; else [`PopoverMetrics::kit`].
    pub popover: Option<PopoverMetrics>,
    /// [`Menu`](crate::Menu) padding, separator spacing, and standard inner border; else [`MenuMetrics::kit`].
    pub menu: Option<MenuMetrics>,
    /// Backdrop blur and surface tint shared by transient overlay surfaces ([`Menu`](crate::Menu),
    /// [`Select`](crate::Select), [`PopupList`](crate::PopupList), [`Popover`](crate::Popover),
    /// [`Combobox`](crate::Combobox), [`HoverCard`](crate::HoverCard), and
    /// [`popover::raised`](crate::popover::raised)); else [`PopupBackdrop::NONE`].
    pub popup_backdrop: Option<PopupBackdrop>,
    /// Active text scale stored by [`Kit::with_text_scale`]; `None` means `1.0`.
    pub(crate) text_scale: Option<f32>,
    /// Set by [`Kit::increased_contrast`] so contrast-floor helpers use `7.0`/`4.5` floors.
    pub(crate) increased_contrast: bool,
}

impl Kit {
    pub(crate) fn button_metrics(&self, size: ControlSize) -> ButtonMetrics {
        self.metrics.button.unwrap_or_else(|| ButtonMetrics::kit(self)).get(size)
    }
    pub(crate) fn icon_button_metrics(&self, size: ControlSize) -> IconButtonMetrics {
        let m = self.metrics.icon_button.unwrap_or_else(|| IconButtonMetrics::kit(self)).get(size);
        IconButtonMetrics { size: non_neg(m.size), radius: non_neg(m.radius), icon: non_neg(m.icon) }
    }
    pub(crate) fn switch_metrics(&self, size: ControlSize) -> SwitchMetrics {
        self.metrics.switch.unwrap_or(SwitchMetrics::NS_SWITCH).get(size)
    }
    pub(crate) fn switch_look(&self) -> SwitchLook {
        let look = self.metrics.switch_look.unwrap_or_else(|| SwitchLook::kit(self));
        SwitchLook { track_border: non_neg(look.track_border), ..look }
    }
    pub(crate) fn field_metrics(&self) -> FieldMetrics {
        self.metrics.field.unwrap_or_else(|| FieldMetrics::kit(self))
    }
    pub(crate) fn text_area_metrics(&self) -> TextAreaMetrics {
        self.metrics.text_area.unwrap_or_else(|| TextAreaMetrics::kit(self))
    }
    pub(crate) fn checkbox_colors(&self) -> CheckboxColors {
        let m = self.metrics.checkbox.unwrap_or_else(|| CheckboxColors::kit(self));
        CheckboxColors {
            size: non_neg(m.size),
            radius: non_neg(m.radius),
            border_width: non_neg(m.border_width),
            ..m
        }
    }

    pub(crate) fn segmented_metrics(&self) -> SegmentedMetrics {
        let m = self.metrics.segmented.unwrap_or_else(|| SegmentedMetrics::kit(self));
        let height = non_neg(m.height);
        SegmentedMetrics {
            height,
            padding_x: non_neg(m.padding_x),
            radius: non_neg(m.radius),
            inset: non_neg(m.inset).min(height / 2.0),
            gap: non_neg(m.gap),
        }
    }
    pub(crate) fn disclosure_header_height(&self) -> f32 {
        non_neg(self.metrics.disclosure_header_height.unwrap_or(32.0))
    }
    pub(crate) fn progress_metrics(&self) -> ProgressMetrics {
        let m = self.metrics.progress.unwrap_or_else(|| ProgressMetrics::kit(self));
        ProgressMetrics {
            height: non_neg(m.height),
            border_width: non_neg(m.border_width),
            track_radius: non_neg(m.track_radius),
            fill_radius: non_neg(m.fill_radius),
        }
    }
    pub(crate) fn divider_thickness(&self) -> f32 {
        non_neg(self.metrics.divider_thickness.unwrap_or(1.0))
    }
    pub(crate) fn keybind_metrics(&self) -> KeybindMetrics {
        let m = self.metrics.keybind.unwrap_or_else(|| KeybindMetrics::kit(self));
        KeybindMetrics {
            height: non_neg(m.height),
            padding_x: non_neg(m.padding_x),
            radius: non_neg(m.radius),
            border_width: non_neg(m.border_width),
            border_color: m.border_color,
            label: m.label,
            fill: m.fill,
            text_color: m.text_color,
        }
    }
    pub(crate) fn text_area_min_height(&self) -> f32 {
        non_neg(self.metrics.text_area_min_height.unwrap_or(80.0))
    }
    pub(crate) fn standard_switch_metrics(&self) -> StandardSwitchMetrics {
        let m = self.metrics.standard_switch.unwrap_or_else(|| StandardSwitchMetrics::kit(self));
        StandardSwitchMetrics {
            track_width: non_neg(m.track_width),
            track_height: non_neg(m.track_height),
            thumb: non_neg(m.thumb),
            inset: non_neg(m.inset),
        }
    }
    pub(crate) fn radius_xs(&self) -> f32 {
        non_neg(self.radius.xs)
    }
    pub(crate) fn radius_sm(&self) -> f32 {
        non_neg(self.radius.sm)
    }
    pub(crate) fn radius_md(&self) -> f32 {
        non_neg(self.radius.md)
    }
    pub(crate) fn radius_lg(&self) -> f32 {
        non_neg(self.radius.lg)
    }
}
