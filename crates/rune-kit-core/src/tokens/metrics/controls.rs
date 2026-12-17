//! Control, feedback, and media metrics (`FocusRingMetrics`, `IconButtonLook`, `RadioLook`,
//! `BadgeMetrics`, `CalloutMetrics`, `ImageZoomMetrics`) and their [`Kit`] accessors.

use rune::Color;

use super::non_neg;
use crate::Kit;

/// Width and outward offset of the keyboard focus ring drawn around push [`Button`](crate::Button),
/// [`IconButton`](crate::IconButton), [`Checkbox`](crate::Checkbox), [`RadioItem`](crate::RadioItem),
/// [`Switch`](crate::Switch), [`Link`](crate::Link), [`SegmentedControl`](crate::SegmentedControl),
/// [`TextInput`](crate::TextInput) action buttons, [`Slider`](crate::Slider),
/// [`RangeSlider`](crate::RangeSlider), [`ShortcutRecorder`](crate::ShortcutRecorder),
/// [`ColorPicker`](crate::ColorPicker), [`DatePicker`](crate::DatePicker),
/// [`Select`](crate::Select), [`Accordion`](crate::Accordion), [`Collapsible`](crate::Collapsible),
/// [`ListRow`](crate::ListRow), `WheelPicker`, [`SplitView`](crate::SplitView),
/// [`SplitPane`](crate::SplitPane), [`TabStrip`](crate::TabStrip), and
/// [`DiffView`](crate::diff::DiffView)
/// controls (as well as custom elements painted with [`ButtonSkin::paint`](crate::ButtonSkin::paint)).
///
/// Defaults to `width: 2.0, offset: 2.0` (a 2-point ring sitting 2 points outside the control's
/// edge) unless a control defines its own inset/tighter default when `Kit::metrics.focus_ring` is
/// `None` (`1.0, -1.0` on `SelectAppearance::Field`; `2.0, -2.0` on `SegmentedControl`,
/// `TextInput` action buttons, `Accordion`, `ListRow`, `SplitView`, `SplitPane`, `TabStrip`, and
/// `DiffView`; `2.0, 1.0` on `DatePicker` day cells). Set `offset: -width` (for example
/// [`FocusRingMetrics::inset`]) for an inset ring that stays visible inside clipped toolbars and
/// split panes.
///
/// ```
/// # use rune_kit_core::{Button, FocusRingMetrics, Kit};
/// let mut k = Kit::neutral(true);
/// k.metrics.focus_ring = Some(FocusRingMetrics::inset(1.0));
/// let btn = Button::new("Save").build(&k).key("save");
/// assert_eq!(btn.key_ref(), Some("save"));
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FocusRingMetrics {
    /// Ring stroke width in points (`0.0` hides the ring).
    pub width: f32,
    /// Outward offset from the control's edge in points, as [`El::focus_ring`](rune::El::focus_ring)
    /// takes it: `-width` draws the ring flush inside the edge; `>= 0.0` draws it outside.
    pub offset: f32,
}

impl FocusRingMetrics {
    /// The built-in control focus ring: 2 points wide, 2 points outside the control's edge.
    pub fn kit(_k: &Kit) -> FocusRingMetrics {
        FocusRingMetrics { width: 2.0, offset: 2.0 }
    }

    /// An inset ring of `width` points drawn flush inside the control's edge (`offset: -width`).
    pub fn inset(width: f32) -> FocusRingMetrics {
        let w = non_neg(width);
        FocusRingMetrics { width: w, offset: -w }
    }
}

/// Theme-level surface and ink overrides for active (`pressed(true)` or `expanded(true)`)
/// [`IconButton`](crate::IconButton) toggles.
///
/// Every field defaults to `None`, preserving each variant's built-in active treatment (reusing
/// the variant's `pressed` fill, default hover overlay, and variant-specific active ink). Set any
/// subset on [`Kit::metrics`](crate::Kit::metrics) (`metrics.icon_button_look`) to give active
/// toggle buttons one consistent theme-wide surface treatment.
///
/// ```
/// # use rune::Color;
/// # use rune_kit_core::{IconButton, IconButtonLook, IconButtonVariant, Kit};
/// let mut k = Kit::neutral(true);
/// k.metrics.icon_button_look = Some(IconButtonLook {
///     active_fill: Some(Color { r: 0.2, g: 0.4, b: 0.8, a: 0.2 }),
///     active_hover: Some(Color { r: 0.2, g: 0.4, b: 0.8, a: 0.3 }),
///     active_ink: Some(k.c.text_accent),
/// });
/// let btn = IconButton::new(k.glyph.copy)
///     .variant(IconButtonVariant::Ghost)
///     .pressed(true)
///     .label("Highlight")
///     .build(&k)
///     .key("toggle");
/// assert_eq!(btn.key_ref(), Some("toggle"));
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct IconButtonLook {
    /// Optional fill colour for an active toggle button (`None` keeps the variant's `pressed`
    /// fill).
    pub active_fill: Option<Color>,
    /// Optional hover overlay colour over an active toggle button (`None` keeps the variant's
    /// active hover overlay).
    pub active_hover: Option<Color>,
    /// Optional glyph ink colour for an active toggle button (`None` keeps the variant's
    /// built-in active ink).
    pub active_ink: Option<Color>,
}

impl IconButtonLook {
    /// The built-in look: every override is `None`, keeping each variant's default active fill,
    /// hover overlay, and ink.
    pub fn kit(_k: &Kit) -> IconButtonLook {
        IconButtonLook::default()
    }
}

/// How a [`RadioItem`](crate::RadioItem) / [`RadioGroup`](crate::RadioGroup) paints its outer
/// circle and inner indicator dot.
///
/// ```
/// # use rune_kit_core::{Kit, RadioGroup, RadioItem, RadioLook};
/// let mut k = Kit::neutral(true);
/// k.metrics.radio_look = Some(RadioLook { border_width: 1.0, ..RadioLook::flat(&k) });
/// let group = RadioGroup::new().item(RadioItem::new("Compact", true)).build(&k).key("radio");
/// assert_eq!(group.key_ref(), Some("radio"));
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RadioLook {
    /// Outer diameter of the radio circle in points (`16.0` by default).
    pub size: f32,
    /// Inner selected dot diameter in points (`6.0` by default).
    pub dot_size: f32,
    /// Top sheen gradient on the selected circle (`true` by default).
    pub sheen: bool,
    /// Depth gradient, 0.5-point contrast rim, and `k.elevation.elements` shadow on the inner dot
    /// (`true` by default).
    pub dot_depth: bool,
    /// Inset border width on the outer circle in points (`0.5` by default; `0.0` omits the ring).
    pub border_width: f32,
    /// Optional fill colour while unselected (`None` keeps `c.bg_base` / `c.layer_01`).
    pub unchecked_fill: Option<Color>,
    /// Optional border colour while unselected (`None` keeps `c.border_strong`; invalid still
    /// uses `c.danger.fg`).
    pub unchecked_border: Option<Color>,
    /// Optional fill colour while selected (`None` keeps `c.bg_accent`).
    pub checked_fill: Option<Color>,
    /// Optional border colour while selected (`None` keeps `c.border_strong`).
    pub checked_border: Option<Color>,
    /// Optional inner dot fill colour while selected (`None` keeps `c.knob_on`).
    pub dot_fill: Option<Color>,
}

impl RadioLook {
    /// The built-in look: 16-point circle, 6-point dot, selected sheen, dot depth/rim/shadow,
    /// and a 0.5-point inset ring using the kit's palette tokens.
    pub fn kit(_k: &Kit) -> RadioLook {
        RadioLook {
            size: 16.0,
            dot_size: 6.0,
            sheen: true,
            dot_depth: true,
            border_width: 0.5,
            unchecked_fill: None,
            unchecked_border: None,
            checked_fill: None,
            checked_border: None,
            dot_fill: None,
        }
    }

    /// Plain flat fills: no selected sheen and no dot depth gradient, contrast rim, or elevation
    /// shadow.
    pub fn flat(k: &Kit) -> RadioLook {
        RadioLook { sheen: false, dot_depth: false, ..RadioLook::kit(k) }
    }
}

/// Compact [`Badge`](crate::Badge) geometry and border width. Standard badges
/// (`Badge::standard`) keep their 18-point height and 6-point horizontal padding while sharing
/// `radius` and `border_width`.
///
/// ```
/// # use rune_kit_core::{Badge, BadgeMetrics, Kit};
/// let mut k = Kit::neutral(true);
/// k.metrics.badge = Some(BadgeMetrics { height: 20.0, padding_x: 6.0, border_width: 1.0, ..BadgeMetrics::kit(&k) });
/// let badge = Badge::new("Beta").build(&k).key("beta");
/// assert_eq!(badge.key_ref(), Some("beta"));
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BadgeMetrics {
    /// Compact badge height in points (`16.0` by default).
    pub height: f32,
    /// Compact badge horizontal padding in points (`4.0` by default).
    pub padding_x: f32,
    /// Badge corner radius in points (`k.radius.xs` by default).
    pub radius: f32,
    /// Border width in points for bordered badges (`0.5` by default; `0.0` omits borders).
    pub border_width: f32,
}

impl BadgeMetrics {
    /// The built-in compact badge: 16 points tall, 4 points of horizontal padding, `k.radius.xs`
    /// corners, and a 0.5-point border.
    pub fn kit(k: &Kit) -> BadgeMetrics {
        BadgeMetrics { height: 16.0, padding_x: 4.0, radius: k.radius.xs, border_width: 0.5 }
    }
}

/// Padding, gap, corner radius, border width, and neutral surface overrides for
/// [`Callout`](crate::Callout).
///
/// ```
/// # use rune_kit_core::{Callout, CalloutMetrics, Kit};
/// let mut k = Kit::neutral(true);
/// k.metrics.callout = Some(CalloutMetrics { padding_x: 16.0, padding_y: 12.0, ..CalloutMetrics::kit(&k) });
/// let callout = Callout::neutral().title("Notice").build(&k).key("notice");
/// assert_eq!(callout.key_ref(), Some("notice"));
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CalloutMetrics {
    /// Horizontal padding in points (`12.0` by default).
    pub padding_x: f32,
    /// Vertical padding in points (`10.0` by default).
    pub padding_y: f32,
    /// Space between leading icon, body, trailing slot, and close button (`10.0` by default).
    pub gap: f32,
    /// Corner radius for card callouts (`k.radius.md` by default; `Banner` always uses `0.0`).
    pub radius: f32,
    /// Border width in points (`1.0` by default; `0.0` omits borders).
    pub border_width: f32,
    /// Optional fill override for [`CalloutVariant::Neutral`](crate::CalloutVariant::Neutral)
    /// (`None` keeps `k.c.layer_02`).
    pub neutral_fill: Option<Color>,
    /// Optional border colour override for [`CalloutVariant::Neutral`](crate::CalloutVariant::Neutral)
    /// (`None` keeps `k.c.border_base`).
    pub neutral_border: Option<Color>,
}

impl CalloutMetrics {
    /// The built-in callout: 12 × 10 pt padding, 10 pt gap, `k.radius.md` corners, 1 pt border,
    /// and default `c.layer_02` / `c.border_base` neutral surface.
    pub fn kit(k: &Kit) -> CalloutMetrics {
        CalloutMetrics {
            padding_x: 12.0,
            padding_y: 10.0,
            gap: 10.0,
            radius: k.radius.md,
            border_width: 1.0,
            neutral_fill: None,
            neutral_border: None,
        }
    }
}

/// Surface and floating control-bar tokens for [`Preview`](crate::Preview),
/// [`PreviewFrame`](crate::PreviewFrame), and [`Stage`](crate::Stage).
///
/// ```
/// # use rune_kit_core::{ImageZoomMetrics, Kit};
/// let mut k = Kit::neutral(true);
/// k.metrics.image_zoom = Some(ImageZoomMetrics { bar_radius: 0.0, ..ImageZoomMetrics::kit(&k) });
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageZoomMetrics {
    /// Corner radius of the floating controls bar (`k.radius.lg` by default).
    pub bar_radius: f32,
    /// Optional fill override for [`Preview`](crate::Preview) /
    /// [`PreviewFrame`](crate::PreviewFrame) controls bars (`None` keeps `k.c.layer_01`).
    pub preview_bar_fill: Option<Color>,
    /// Optional canvas backdrop fill for [`Stage`](crate::Stage) (`None` keeps `k.c.layer_01`).
    pub stage_backdrop_fill: Option<Color>,
    /// Optional floating controls bar fill for [`Stage`](crate::Stage) (`None` keeps `k.c.bg_base`).
    pub stage_bar_fill: Option<Color>,
    /// Border width of [`Stage`](crate::Stage)'s floating controls bar (`0.5` by default; `0.0`
    /// omits the border).
    pub stage_bar_border_width: f32,
    /// Optional border colour of [`Stage`](crate::Stage)'s floating controls bar (`None` keeps
    /// `k.c.border_base`).
    pub stage_bar_border_color: Option<Color>,
}

impl ImageZoomMetrics {
    /// The built-in image zoom surfaces: `k.radius.lg` control bars, `c.layer_01` preview bar and
    /// stage backdrop, and `c.bg_base` stage bar with a 0.5-point `c.border_base` border.
    pub fn kit(k: &Kit) -> ImageZoomMetrics {
        ImageZoomMetrics {
            bar_radius: k.radius.lg,
            preview_bar_fill: None,
            stage_backdrop_fill: None,
            stage_bar_fill: None,
            stage_bar_border_width: 0.5,
            stage_bar_border_color: None,
        }
    }
}

impl Kit {
    pub(crate) fn focus_ring_metrics_or(&self, default: FocusRingMetrics) -> FocusRingMetrics {
        let m = self.metrics.focus_ring.unwrap_or(default);
        let width = non_neg(m.width);
        let offset = if m.offset.is_finite() { m.offset } else { 0.0 };
        FocusRingMetrics { width, offset }
    }

    pub(crate) fn focus_ring_metrics(&self) -> FocusRingMetrics {
        self.focus_ring_metrics_or(FocusRingMetrics::kit(self))
    }

    pub(crate) fn icon_button_look(&self) -> IconButtonLook {
        self.metrics.icon_button_look.unwrap_or_else(|| IconButtonLook::kit(self))
    }

    pub(crate) fn radio_look(&self) -> RadioLook {
        let m = self.metrics.radio_look.unwrap_or_else(|| RadioLook::kit(self));
        let size = non_neg(m.size);
        RadioLook {
            size,
            dot_size: non_neg(m.dot_size).min(size),
            sheen: m.sheen,
            dot_depth: m.dot_depth,
            border_width: non_neg(m.border_width),
            unchecked_fill: m.unchecked_fill,
            unchecked_border: m.unchecked_border,
            checked_fill: m.checked_fill,
            checked_border: m.checked_border,
            dot_fill: m.dot_fill,
        }
    }

    pub(crate) fn badge_metrics(&self) -> BadgeMetrics {
        let m = self.metrics.badge.unwrap_or_else(|| BadgeMetrics::kit(self));
        BadgeMetrics {
            height: non_neg(m.height),
            padding_x: non_neg(m.padding_x),
            radius: non_neg(m.radius),
            border_width: non_neg(m.border_width),
        }
    }

    pub(crate) fn callout_metrics(&self) -> CalloutMetrics {
        let m = self.metrics.callout.unwrap_or_else(|| CalloutMetrics::kit(self));
        CalloutMetrics {
            padding_x: non_neg(m.padding_x),
            padding_y: non_neg(m.padding_y),
            gap: non_neg(m.gap),
            radius: non_neg(m.radius),
            border_width: non_neg(m.border_width),
            neutral_fill: m.neutral_fill,
            neutral_border: m.neutral_border,
        }
    }

    pub(crate) fn image_zoom_metrics(&self) -> ImageZoomMetrics {
        let m = self.metrics.image_zoom.unwrap_or_else(|| ImageZoomMetrics::kit(self));
        ImageZoomMetrics {
            bar_radius: non_neg(m.bar_radius),
            preview_bar_fill: m.preview_bar_fill,
            stage_backdrop_fill: m.stage_backdrop_fill,
            stage_bar_fill: m.stage_bar_fill,
            stage_bar_border_width: non_neg(m.stage_bar_border_width),
            stage_bar_border_color: m.stage_bar_border_color,
        }
    }
}
