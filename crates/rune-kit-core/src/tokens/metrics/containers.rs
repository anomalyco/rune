//! Container and navigation strip metrics ([`AccordionMetrics`], [`TabStripMetrics`]) and their
//! [`Kit`] accessors.

use rune::Color;

use super::non_neg;
use crate::Kit;

/// Layout and chrome tokens for [`Accordion`](crate::Accordion) items and headers.
///
/// ```
/// # use rune_kit_core::{AccordionMetrics, Kit};
/// let mut k = Kit::neutral(true);
/// k.metrics.accordion = Some(AccordionMetrics {
///     chevron: true,
///     gap: 6.0,
///     ..AccordionMetrics::kit(&k)
/// });
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AccordionMetrics {
    /// Outer corner radius in points (`k.radius.lg` by default).
    pub radius: f32,
    /// Border stroke width in points (`1.0` by default; `0.0` removes borders and `-bw` overlap).
    pub border_width: f32,
    /// Optional border colour override (`None` uses `k.c.border_base`).
    pub border_color: Option<Color>,
    /// Horizontal header padding in points (`12.0` by default).
    pub header_padding_x: f32,
    /// Vertical header padding in points (`8.0` by default).
    pub header_padding_y: f32,
    /// Vertical gap between accordion items in points (`0.0` by default, stacked with shared borders).
    pub gap: f32,
    /// Whether items show a trailing disclosure chevron by default (`false` to preserve the
    /// built-in borderless-chevron look).
    pub chevron: bool,
    /// Optional resting header fill override (`None` uses `k.c.bg_base`).
    pub header_fill: Option<Color>,
    /// Optional expanded content fill override (`None` uses `k.c.layer_01`).
    pub content_fill: Option<Color>,
}

impl AccordionMetrics {
    /// The built-in accordion metrics: `k.radius.lg` outer corners, 1-point `border_base` borders,
    /// 12×8 header padding, 0 gap, no default chevron, `bg_base` headers, and `layer_01` content.
    pub fn kit(k: &Kit) -> AccordionMetrics {
        AccordionMetrics {
            radius: k.radius.lg,
            border_width: 1.0,
            border_color: None,
            header_padding_x: 12.0,
            header_padding_y: 8.0,
            gap: 0.0,
            chevron: false,
            header_fill: None,
            content_fill: None,
        }
    }
}

/// Geometry tokens for [`TabStrip`](crate::TabStrip) tabs.
///
/// ```
/// # use rune_kit_core::{Kit, TabStripMetrics};
/// let mut k = Kit::neutral(true);
/// k.metrics.tab_strip = Some(TabStripMetrics { radius: 0.0 });
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TabStripMetrics {
    /// Tab pill corner radius in points (`k.radius.md` by default: `6.0` on neutral/opencode and
    /// `0.0` under [`Radius::square`](crate::Radius::square)).
    pub radius: f32,
}

impl TabStripMetrics {
    /// The built-in tab strip metrics: `k.radius.md` pill corners.
    pub fn kit(k: &Kit) -> TabStripMetrics {
        TabStripMetrics { radius: k.radius.md }
    }
}

impl Kit {
    #[cfg(feature = "extra-widgets")]
    pub(crate) fn accordion_metrics(&self) -> AccordionMetrics {
        let m = self.metrics.accordion.unwrap_or_else(|| AccordionMetrics::kit(self));
        AccordionMetrics {
            radius: non_neg(m.radius),
            border_width: non_neg(m.border_width),
            border_color: m.border_color,
            header_padding_x: non_neg(m.header_padding_x),
            header_padding_y: non_neg(m.header_padding_y),
            gap: non_neg(m.gap),
            chevron: m.chevron,
            header_fill: m.header_fill,
            content_fill: m.content_fill,
        }
    }

    pub(crate) fn tab_strip_metrics(&self) -> TabStripMetrics {
        let m = self.metrics.tab_strip.unwrap_or_else(|| TabStripMetrics::kit(self));
        TabStripMetrics { radius: non_neg(m.radius) }
    }
}