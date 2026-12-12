//! Achromatic dark and light color themes and tabular typography tokens for [`super::PerfPanel`].
//!
//! Uses strict vermilion restraint: vermilion appears only on lagging display pace, frame bar tips
//! strictly above the work budget (`ms > budget`), over-ceiling cap ticks (`ms > ceil`), and the
//! greedy minimum culprit set in the Budget Waterfall (plus matching culprit host spans).

use rune::color::srgb_decode;
use rune::{Color, TextStyle};

/// Outer card corner radius (logical points) shared by all four docked panel layouts.
pub const CARD_CORNER_RADIUS: f32 = 8.0;

const DARK_STAGE_RGB: [u32; 9] = [
    0x2f2f2f, 0x434343, 0x5a5a5a, 0x787878, 0xa4a4a4, 0xdcdcdc, 0x4e4e4e, 0x393939, 0x262626,
];

const LIGHT_STAGE_RGB: [u32; 9] = [
    0xdcdcdc, 0xc2c2c2, 0xa0a0a0, 0x767676, 0x4c4c4c, 0x242424, 0xb2b2b2, 0xcfcfcf, 0xe6e6e6,
];

/// Decodes a packed 24-bit sRGB hex constant (`0xRRGGBB`) with straight alpha into linear [`Color`].
#[inline]
pub(crate) fn srgb_u24(rgb: u32, alpha: f32) -> Color {
    Color {
        r: srgb_decode(f32::from(((rgb >> 16) & 0xff) as u8) / 255.0),
        g: srgb_decode(f32::from(((rgb >> 8) & 0xff) as u8) / 255.0),
        b: srgb_decode(f32::from((rgb & 0xff) as u8) / 255.0),
        a: alpha,
    }
}

/// Semantic color palette for [`super::PerfPanel`] and its GPU vector charts.
///
/// Construct a default preset with [`PerfTheme::dark`], [`PerfTheme::light`], or
/// [`PerfTheme::for_dark`], and override individual fields to match the host application's theme.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PerfTheme {
    pub dark: bool,
    /// Outer panel card background.
    pub bg_base: Color,
    /// Recessed chart tray background.
    pub surface_1: Color,
    /// Whisper-ghost control hover overlay.
    pub surface_hover: Color,
    /// Whisper-ghost control press overlay.
    pub surface_press: Color,
    /// Outer panel card hairline border.
    pub border_base: Color,
    /// Recessed tray border and internal `0.5 pt` divider hairline.
    pub border_weak: Color,
    /// Primary KPI and active control text color.
    pub text_chrome: Color,
    /// Secondary labels, section headers, and inactive control text color.
    pub text_muted: Color,
    /// Faint unit labels, axis ticks, and calm status text color.
    pub text_faint: Color,
    /// Muted icon stroke and separator dot color.
    pub icon_weak: Color,
    /// Keyboard focus outline ring color.
    pub focus_ring: Color,
    /// Neutral status fill when calm or warming.
    pub led_neutral: Color,
    /// Muted amber accent for armed trigger, phantom wakes, slipping pace, and climbing memory slope.
    pub amber: Color,
    /// Subtle translucent tint above the frame budget line.
    pub chart_over: Color,
    /// Budget threshold hairline inside frame bar charts.
    pub chart_budget: Color,
    /// Monochrome UI-thread allocation lane bar color.
    pub chart_alloc: Color,
    /// Bottom stop of calm frame bars (`ms <= budget`).
    pub bar_calm: Color,
    /// Top stop of calm frame bars (and solid fill in compact tape charts).
    pub bar_calm_top: Color,
    /// Breach accent (bottom stop of tips strictly `ms > budget`, cap ticks, culprit waterfall bars).
    pub vermilion: Color,
    /// Top stop of breach frame bar tips (`ms > budget`).
    pub vermilion_top: Color,
    /// Rolling P99.5 polyline overlay color.
    pub p995: Color,
    /// Primary process memory sparkline stroke and endpoint dot color.
    pub mem_line: Color,
    /// Dashed counted live-heap overlay line color.
    pub mem_heap: Color,
    /// Dashed horizontal peak memory reference line color.
    pub mem_peak: Color,
    /// Dashed vertical rest-reclaim marker color.
    pub mem_rest: Color,
    /// Hollow stage donut ring background track color.
    pub ring_track: Color,
    /// Proportional memory split-bar live heap segment fill.
    pub split_heap: Color,
    /// Proportional memory split-bar non-heap / overhead segment fill.
    pub split_other: Color,
    /// Top opacity (`0.0..=1.0`) for the gradient fill beneath the memory sparkline.
    pub ram_grad_top: f32,
    /// 9-stop achromatic stage ramp: `0..=5` encode..runtime, `6` pacing, `7` other, `8` unattributed.
    pub stages: [Color; 9],
}

impl std::hash::Hash for PerfTheme {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.dark.hash(state);
        self.bg_base.hash(state);
        self.surface_1.hash(state);
        self.surface_hover.hash(state);
        self.surface_press.hash(state);
        self.border_base.hash(state);
        self.border_weak.hash(state);
        self.text_chrome.hash(state);
        self.text_muted.hash(state);
        self.text_faint.hash(state);
        self.icon_weak.hash(state);
        self.focus_ring.hash(state);
        self.led_neutral.hash(state);
        self.amber.hash(state);
        self.chart_over.hash(state);
        self.chart_budget.hash(state);
        self.chart_alloc.hash(state);
        self.bar_calm.hash(state);
        self.bar_calm_top.hash(state);
        self.vermilion.hash(state);
        self.vermilion_top.hash(state);
        self.p995.hash(state);
        self.mem_line.hash(state);
        self.mem_heap.hash(state);
        self.mem_peak.hash(state);
        self.mem_rest.hash(state);
        self.ring_track.hash(state);
        self.split_heap.hash(state);
        self.split_other.hash(state);
        let grad = if self.ram_grad_top == 0.0 {
            0.0
        } else {
            self.ram_grad_top
        };
        grad.to_bits().hash(state);
        self.stages.hash(state);
    }
}

impl Default for PerfTheme {
    fn default() -> Self {
        Self::dark()
    }
}

impl PerfTheme {
    /// Selects [`Self::dark`] or [`Self::light`] from `dark`.
    #[inline]
    pub fn for_dark(dark: bool) -> Self {
        if dark { Self::dark() } else { Self::light() }
    }

    /// Default pure achromatic dark palette.
    pub fn dark() -> Self {
        let ink = Color::WHITE;
        let neutral = srgb_u24(0x7a7a7a, 1.0);
        let chrome = srgb_u24(0xfafafa, 1.0);
        Self {
            dark: true,
            bg_base: srgb_u24(0x151515, 1.0),
            surface_1: srgb_u24(0x1c1c1c, 1.0),
            surface_hover: ink.alpha(0.06),
            surface_press: ink.alpha(0.11),
            border_base: ink.alpha(0.095),
            border_weak: ink.alpha(0.06),
            text_chrome: chrome,
            text_muted: srgb_u24(0x9e9e9e, 1.0),
            text_faint: srgb_u24(0x686868, 1.0),
            icon_weak: ink.alpha(0.45),
            focus_ring: ink.alpha(0.55),
            led_neutral: neutral,
            amber: srgb_u24(0xf2cf76, 1.0),
            chart_over: ink.alpha(0.025),
            chart_budget: ink.alpha(0.18),
            chart_alloc: ink.alpha(0.36),
            bar_calm: neutral,
            bar_calm_top: srgb_u24(0x9a9a9a, 1.0),
            vermilion: srgb_u24(0xf17471, 1.0),
            vermilion_top: srgb_u24(0xf78e8b, 1.0),
            p995: srgb_u24(0xe8e8e8, 0.92),
            mem_line: chrome,
            mem_heap: ink.alpha(0.26),
            mem_peak: ink.alpha(0.24),
            mem_rest: ink.alpha(0.52),
            ring_track: ink.alpha(0.08),
            split_heap: ink.alpha(0.56),
            split_other: ink.alpha(0.14),
            ram_grad_top: 0.14,
            stages: DARK_STAGE_RGB.map(|c| srgb_u24(c, 1.0)),
        }
    }

    /// Default pure achromatic light palette.
    pub fn light() -> Self {
        let ink = Color::BLACK;
        let chrome = srgb_u24(0x161616, 1.0);
        Self {
            dark: false,
            bg_base: srgb_u24(0xffffff, 1.0),
            surface_1: srgb_u24(0xf5f5f5, 1.0),
            surface_hover: ink.alpha(0.05),
            surface_press: ink.alpha(0.10),
            border_base: ink.alpha(0.105),
            border_weak: ink.alpha(0.065),
            text_chrome: chrome,
            text_muted: srgb_u24(0x5c5c5c, 1.0),
            text_faint: srgb_u24(0x8a8a8a, 1.0),
            icon_weak: ink.alpha(0.45),
            focus_ring: ink.alpha(0.45),
            led_neutral: srgb_u24(0x808080, 1.0),
            amber: srgb_u24(0xb48414, 1.0),
            chart_over: ink.alpha(0.025),
            chart_budget: ink.alpha(0.22),
            chart_alloc: ink.alpha(0.30),
            bar_calm: srgb_u24(0x707070, 1.0),
            bar_calm_top: srgb_u24(0x4f4f4f, 1.0),
            vermilion: srgb_u24(0xb82d35, 1.0),
            vermilion_top: srgb_u24(0xcc424a, 1.0),
            p995: srgb_u24(0x161616, 0.92),
            mem_line: chrome,
            mem_heap: ink.alpha(0.24),
            mem_peak: ink.alpha(0.22),
            mem_rest: ink.alpha(0.46),
            ring_track: ink.alpha(0.08),
            split_heap: ink.alpha(0.55),
            split_other: ink.alpha(0.14),
            ram_grad_top: 0.12,
            stages: LIGHT_STAGE_RGB.map(|c| srgb_u24(c, 1.0)),
        }
    }

    /// Elevated neutral surface for chips and hatched bar backgrounds.
    #[inline]
    pub(crate) fn surface_2(&self) -> Color {
        if self.dark {
            srgb_u24(0x262626, 1.0)
        } else {
            srgb_u24(0xeaeaea, 1.0)
        }
    }

    /// Stronger hairline for continuous vertical dashed vsync reference lines.
    #[inline]
    pub(crate) fn border_strong(&self) -> Color {
        if self.dark {
            Color::WHITE.alpha(0.18)
        } else {
            Color::BLACK.alpha(0.22)
        }
    }

    /// Soft vermilion wash for hatched culprit residual bars.
    #[inline]
    pub(crate) fn vermilion_soft(&self) -> Color {
        self.vermilion.alpha(if self.dark { 0.14 } else { 0.12 })
    }

    /// High-contrast neutral peak stage bar and Heap composition fill.
    #[inline]
    pub(crate) fn stage_peak(&self) -> Color {
        if self.dark {
            srgb_u24(0xd6d6d6, 1.0)
        } else {
            srgb_u24(0x242424, 1.0)
        }
    }

    /// Medium-contrast neutral active stage bar fill.
    #[inline]
    pub(crate) fn stage_mid(&self) -> Color {
        if self.dark {
            srgb_u24(0x7d7d7d, 1.0)
        } else {
            srgb_u24(0x6e6e6e, 1.0)
        }
    }

    /// Low-contrast neutral quiet stage bar fill.
    #[inline]
    pub(crate) fn stage_low(&self) -> Color {
        if self.dark {
            srgb_u24(0x555555, 1.0)
        } else {
            srgb_u24(0x9a9a9a, 1.0)
        }
    }

    /// 45-degree diagonal hatch stroke color for Native memory and neutral Unattributed bars.
    #[inline]
    pub(crate) fn hatch_stroke(&self) -> Color {
        if self.dark {
            Color::WHITE.alpha(0.22)
        } else {
            Color::BLACK.alpha(0.22)
        }
    }
}

/// Shared sentence-case sans typography styles with OpenType tabular figures (`'tnum' 1`).
pub(crate) mod typo {
    use super::TextStyle;

    // Tier 1 — Section headers (`12.0 pt / lh 16.0`), baseline-locked across Frame / Stages / Memory.
    pub const HEADER_LABEL: TextStyle = TextStyle::new(12.0, 400.0).lh(16.0).tracking(-0.015);
    pub const HEADER_VALUE: TextStyle = TextStyle::new(12.0, 500.0)
        .lh(16.0)
        .tracking(-0.02)
        .features("'tnum' 1");
    pub const HEADER_NOTE: TextStyle = TextStyle::new(12.0, 400.0)
        .lh(16.0)
        .tracking(-0.015)
        .features("'tnum' 1");
    pub const HEADER_NOTE_MED: TextStyle = TextStyle::new(12.0, 500.0)
        .lh(16.0)
        .tracking(-0.015)
        .features("'tnum' 1");

    // Tier 2 — Footers & `BottomTape` (`11.0 pt / lh 14.0`).
    pub const META: TextStyle = TextStyle::new(11.0, 400.0)
        .lh(14.0)
        .tracking(-0.015)
        .features("'tnum' 1");
    pub const META_MED: TextStyle = TextStyle::new(11.0, 500.0)
        .lh(14.0)
        .tracking(-0.015)
        .features("'tnum' 1");

    // Tier 3 — Body metric rows (`10.5 pt / lh 13.0`).
    pub const ROW_LABEL_NARROW: TextStyle = TextStyle::new(10.5, 400.0).lh(13.0).tracking(-0.015);
    pub const ROW_LABEL_NARROW_MED: TextStyle =
        TextStyle::new(10.5, 500.0).lh(13.0).tracking(-0.015);
    pub const ROW_VALUE_NARROW: TextStyle = TextStyle::new(10.5, 500.0)
        .lh(13.0)
        .tracking(-0.02)
        .features("'tnum' 1");
    pub const MICRO: TextStyle = TextStyle::new(10.5, 400.0)
        .lh(13.0)
        .tracking(-0.01)
        .features("'tnum' 1");
    pub const MICRO_MED: TextStyle = TextStyle::new(10.5, 500.0)
        .lh(13.0)
        .tracking(-0.01)
        .features("'tnum' 1");

    // Tier 4 — Chips, axes, and vertical tape micro-metrics.
    pub const KPI_TAPE_V: TextStyle = TextStyle::new(12.5, 500.0)
        .lh(14.0)
        .tracking(-0.03)
        .features("'tnum' 1");
    pub const CHIP: TextStyle = TextStyle::new(9.5, 500.0).lh(12.0).tracking(0.04);
    pub const AXIS: TextStyle = TextStyle::new(9.5, 400.0)
        .lh(11.0)
        .tracking(-0.01)
        .features("'tnum' 1");
    pub const TINY: TextStyle = TextStyle::new(9.0, 400.0)
        .lh(10.5)
        .tracking(-0.01)
        .features("'tnum' 1");
    pub const TINY_MED: TextStyle = TextStyle::new(9.0, 500.0)
        .lh(11.0)
        .tracking(-0.01)
        .features("'tnum' 1");
    pub const MEM_TAPE_V: TextStyle = TextStyle::new(10.0, 500.0)
        .lh(12.0)
        .tracking(-0.02)
        .features("'tnum' 1");
}
