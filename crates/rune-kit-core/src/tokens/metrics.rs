//! Component metrics a theme can set on [`Kit::metrics`](crate::Kit::metrics): the sizes,
//! padding, radii, text style and colours some controls otherwise fix in code. Each entry is
//! `None` by default, and a `None` entry keeps the control's built-in look, which follows the
//! kit's other tokens (`radius`, `ty`, `c`) as they are when the control is built.

use crate::{ControlSize, Kit};

mod containers;
mod controls;
mod inputs;
mod overlays;

pub use containers::{AccordionMetrics, TabStripMetrics};
pub use controls::{BadgeMetrics, CalloutMetrics, FocusRingMetrics, IconButtonLook, ImageZoomMetrics, RadioLook};
pub use inputs::{
    CheckboxColors, CheckboxMetrics, FieldMetrics, KeybindMetrics, ProgressMetrics, SegmentedLook, SegmentedMetrics,
    StandardSwitchMetrics, SwitchLook, SwitchMetrics, TextAreaMetrics,
};
pub use overlays::{
    DialogMetrics, MenuCheckPlacement, MenuMetrics, PopoverMetrics, PopupBackdrop, PopupRowMetrics, SelectMetrics,
};

/// Minimum hit-target extent in logical points under [`Kit::touch_controls`] (Apple HIG / WCAG).
pub(crate) const TOUCH_TARGET_MIN: f32 = 44.0;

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
    /// Square icon view-box size, in points.
    ///
    /// Built-in kit icons include ~2–4 units of optical padding on their 16-unit grid, so their
    /// visible strokes sit well inside the view box. Themes using custom edge-to-edge icon sets
    /// should override `icon` to smaller values (~60% of button size, e.g. `10 / 12 / 14 / 16 / 20`
    /// across `Mini`–`ExtraLarge`).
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
    /// Square icon view-box size, in points.
    ///
    /// Built-in kit icons include ~2–4 units of optical padding on their 16-unit grid, so the
    /// default `12 / 16 / 16 / 16 / 18` pt view boxes leave visual margin around the drawn
    /// strokes. Themes using custom edge-to-edge icon sets should override `icon` to smaller
    /// values (~60% of button `size`, e.g. `10 / 12 / 14 / 16 / 20` across `Mini`–`ExtraLarge`).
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
    /// Active (`pressed(true)` / `expanded(true)`) toggle surface and ink overrides for
    /// [`IconButton`](crate::IconButton); else [`IconButtonLook::kit`].
    pub icon_button_look: Option<IconButtonLook>,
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
    /// [`Checkbox`](crate::Checkbox) spacing and line heights; else [`CheckboxMetrics::kit`].
    pub checkbox_metrics: Option<CheckboxMetrics>,
    /// [`RadioItem`](crate::RadioItem) / [`RadioGroup`](crate::RadioGroup) look; else [`RadioLook::kit`].
    pub radio_look: Option<RadioLook>,

    // Controls and containers (#2362).
    /// [`SegmentedControl`](crate::SegmentedControl) height, side padding and corner radius; else
    /// [`SegmentedMetrics::kit`].
    pub segmented: Option<SegmentedMetrics>,
    /// [`SegmentedControl`](crate::SegmentedControl) track, indicator, and ink styling; else
    /// [`SegmentedLook::kit`].
    pub segmented_look: Option<SegmentedLook>,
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
    /// [`Accordion`](crate::Accordion) corners, borders, padding, gap, chevron, and surfaces; else
    /// [`AccordionMetrics::kit`].
    pub accordion: Option<AccordionMetrics>,
    /// [`TabStrip`](crate::TabStrip) tab pill corner radius; else [`TabStripMetrics::kit`].
    pub tab_strip: Option<TabStripMetrics>,

    // Overlays (#2362, #2364).
    /// [`Dialog`](crate::Dialog) radius, header padding, and title style; else [`DialogMetrics::kit`].
    pub dialog: Option<DialogMetrics>,
    /// Compact [`Menu`](crate::Menu), [`Select`](crate::Select), and [`PopupList`](crate::PopupList)
    /// row height, radius, and optional selected-row fill; else [`PopupRowMetrics::kit`].
    pub popup_row: Option<PopupRowMetrics>,
    /// [`Select`](crate::Select) trigger chevron; else [`SelectMetrics::kit`].
    pub select: Option<SelectMetrics>,
    /// [`Popover`](crate::Popover) default width limits; else [`PopoverMetrics::kit`].
    pub popover: Option<PopoverMetrics>,
    /// Minimum distance in points between a [`Popover`](crate::Popover) pointer arrow's base and
    /// each corner beyond the surface's corner radius; `None` defaults to `0.0`. Overridden per
    /// instance by [`Popover::arrow_inset`](crate::Popover::arrow_inset).
    pub popover_arrow_inset: Option<f32>,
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
    /// Active 12/24-hour preference stored by [`Kit::with_hour_cycle`] or propagated from
    /// [`KitEnv::hour_cycle`](crate::KitEnv::hour_cycle); `None` means [`HourCycle::H24`](crate::HourCycle::H24).
    pub(crate) hour_cycle: Option<crate::HourCycle>,
    /// Whether the 280 pt-default form controls ([`TextInput`](crate::TextInput),
    /// [`TextArea`](crate::TextArea), [`Select`](crate::Select) with
    /// [`SelectAppearance::Field`](crate::SelectAppearance::Field), and
    /// [`Combobox`](crate::Combobox)) fill their parent container width when no explicit width is
    /// set. Set by [`Kit::with_fill_fields`]; `false` by default.
    pub(crate) fill_fields: bool,
    /// Whether touch-sized control targets (44 pt minimum) are active. Stored by
    /// [`Kit::with_touch_controls`] or propagated from
    /// [`KitEnv::touch_controls`](crate::KitEnv::touch_controls); `None` means `false`.
    pub(crate) touch_controls: Option<bool>,
}

impl Kit {
    pub(crate) fn button_metrics(&self, size: ControlSize) -> ButtonMetrics {
        let m = self.metrics.button.unwrap_or_else(|| ButtonMetrics::kit(self)).get(size);
        ButtonMetrics {
            height: self.touch_floor(non_neg(m.height)),
            padding_x: non_neg(m.padding_x),
            radius: non_neg(m.radius),
            icon: non_neg(m.icon),
        }
    }
    pub(crate) fn raw_icon_button_metrics(&self, size: ControlSize) -> IconButtonMetrics {
        let m = self.metrics.icon_button.unwrap_or_else(|| IconButtonMetrics::kit(self)).get(size);
        IconButtonMetrics {
            size: non_neg(m.size),
            radius: non_neg(m.radius),
            icon: non_neg(m.icon),
        }
    }
    pub(crate) fn icon_button_metrics(&self, size: ControlSize) -> IconButtonMetrics {
        let m = self.raw_icon_button_metrics(size);
        IconButtonMetrics { size: self.touch_floor(m.size), ..m }
    }
    pub(crate) fn switch_metrics(&self, size: ControlSize) -> SwitchMetrics {
        let m = self.metrics.switch.unwrap_or(SwitchMetrics::NS_SWITCH).get(size);
        SwitchMetrics {
            track_width: non_neg(m.track_width),
            track_height: non_neg(m.track_height),
            knob_width: non_neg(m.knob_width),
            knob_height: non_neg(m.knob_height),
            inset: non_neg(m.inset),
        }
    }
    pub(crate) fn switch_look(&self) -> SwitchLook {
        let look = self.metrics.switch_look.unwrap_or_else(|| SwitchLook::kit(self));
        SwitchLook { track_border: non_neg(look.track_border), ..look }
    }
    pub(crate) fn raw_field_metrics(&self) -> FieldMetrics {
        let m = self.metrics.field.unwrap_or_else(|| FieldMetrics::kit(self));
        FieldMetrics {
            height: non_neg(m.height),
            large_height: non_neg(m.large_height),
            padding_x: non_neg(m.padding_x),
            radius: non_neg(m.radius),
            focus_width: non_neg(m.focus_width),
            focus_offset: if m.focus_offset.is_finite() { m.focus_offset } else { 0.0 },
        }
    }
    pub(crate) fn field_metrics(&self) -> FieldMetrics {
        let m = self.raw_field_metrics();
        FieldMetrics {
            height: self.touch_floor(m.height),
            large_height: self.touch_floor(m.large_height),
            ..m
        }
    }
    pub(crate) fn text_area_metrics(&self) -> TextAreaMetrics {
        let m = self.metrics.text_area.unwrap_or_else(|| TextAreaMetrics::kit(self));
        TextAreaMetrics { padding: non_neg(m.padding), ..m }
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

    pub(crate) fn checkbox_metrics(&self) -> CheckboxMetrics {
        let m = self.metrics.checkbox_metrics.unwrap_or_else(|| CheckboxMetrics::kit(self));
        let def = CheckboxMetrics::kit(self);
        let pos = |v: f32, fallback: f32| if v.is_finite() && v > 0.0 { v } else { fallback };
        CheckboxMetrics {
            gap: non_neg(m.gap),
            text_gap: non_neg(m.text_gap),
            label_line_height: pos(m.label_line_height, def.label_line_height),
            description_line_height: pos(m.description_line_height, def.description_line_height),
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

    pub(crate) fn segmented_look(&self) -> SegmentedLook {
        let m = self.metrics.segmented_look.unwrap_or_else(|| SegmentedLook::kit(self));
        SegmentedLook {
            track_border_width: non_neg(m.track_border_width),
            indicator_border_width: non_neg(m.indicator_border_width),
            ..m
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
    pub(crate) fn popover_arrow_inset(&self) -> f32 {
        non_neg(self.metrics.popover_arrow_inset.unwrap_or(0.0))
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
    #[cfg(any(feature = "code-editor", feature = "sortable"))]
    pub(crate) fn radius_xs(&self) -> f32 {
        non_neg(self.radius.xs)
    }
    pub(crate) fn radius_sm(&self) -> f32 {
        non_neg(self.radius.sm)
    }
    pub(crate) fn radius_md(&self) -> f32 {
        non_neg(self.radius.md)
    }
}
