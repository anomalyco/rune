//! SegmentedControl (`@opencode/ui` navigation/segmented-control): equal segments over a layer
//! with a sliding raised indicator.

use rune::{El, Icon, TextStyle, Tx, el, icon, row, text};

use super::actions::{compose_help_with_shortcut, format_shortcut};
use crate::{Acts, Kit, ScrollOverflow, State, headless};

/// How wide the control is.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Width {
    /// Default width: 232 pt for text segments, or compact square segments when
    /// [`SegmentedControl::icon_only`] is enabled.
    Default,
    /// Fixed total width in points.
    Points(f32),
    /// Fixed width per segment in points (total width includes groove inset and gaps).
    Segment(f32),
    /// The parent's width.
    Fill,
    /// Equal segments, each as wide as the widest segment needs.
    Fit,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ResolvedWidth {
    Points(f32),
    Segment(f32),
    Fill,
    Fit,
}

struct Resolved {
    height: f32,
    padding_x: f32,
    radius: f32,
    inset: f32,
    gap: f32,
    icon_size: f32,
    font: TextStyle,
}

fn sanitize_dim(points: f32) -> f32 {
    if points.is_finite() { points.max(1.0) } else { 1.0 }
}

#[derive(Default)]
struct Segment {
    icon: Option<&'static Icon>,
    trailing: Option<El>,
    help: Option<String>,
    shortcut: Option<String>,
    description: Option<String>,
    controls: Option<String>,
}

type Pick = Box<dyn Fn(usize, &mut Acts)>;

/// The type segment labels are set in.
fn label_font(k: &Kit) -> TextStyle {
    TextStyle { line_height: k.text_size(13.0), ..k.ty.ui }
}

/// A horizontal row of mutually exclusive segments with a sliding raised indicator.
///
/// Backed by [`crate::headless::Segmented`]: builds a WAI-ARIA `radiogroup` of `radio` segments
/// by default, or a `tablist` of `tab` segments delegating to [`crate::headless::Tabs`] with
/// [`Self::as_tabs`].
///
/// ```
/// # use rune_kit_core::{Badge, Kit, SegmentedControl};
/// # use rune_theme_opencode::icons;
/// # let k = Kit::neutral(true);
/// # let _ =
/// SegmentedControl::new(&["Comments", "Checks"], Some(0))
///     .icons(&[Some(&icons::COMMENT), Some(&icons::CIRCLE_CHECK)])
///     .trailing(0, Badge::new("3").build(&k))
///     .help(0, "Review comments")
///     .shortcut(0, "cmd+1")
///     .fit()
///     .build(&k)
/// # ;
/// ```
pub struct SegmentedControl {
    labels: Vec<String>,
    selected: Option<usize>,
    width: Width,
    height: Option<f32>,
    icon_size: Option<f32>,
    icon_only: bool,
    states: Vec<State>,
    segments: Vec<Segment>,
    as_tabs: bool,
    scrolls: Option<bool>,
    pick: Option<Pick>,
    label: Option<String>,
}

impl SegmentedControl {
    #[inline]
    pub fn new<S: AsRef<str>>(labels: &[S], selected: Option<usize>) -> SegmentedControl {
        Self::from_labels(labels.iter().map(|l| l.as_ref().to_owned()).collect(), selected)
    }

    fn from_labels(labels: Vec<String>, selected: Option<usize>) -> SegmentedControl {
        SegmentedControl {
            labels,
            selected,
            width: Width::Default,
            height: None,
            icon_size: None,
            icon_only: false,
            states: Vec::new(),
            segments: Vec::new(),
            as_tabs: false,
            scrolls: None,
            pick: None,
            label: None,
        }
    }

    /// An icon-only segmented control where each `(label, icon)` pair renders only its centred
    /// `Icon` while using `label` as its accessible name (`El::label`) and default hover tooltip
    /// (`El::help`).
    ///
    /// Unless [`Self::width`], [`Self::segment_size`], or [`Self::fit`] is called, segments size
    /// as compact squares matching the inner pill height from
    /// [`Kit::metrics`](crate::Kit::metrics) (`segmented`, 28 pt tall by default, giving two
    /// 28 × 28 segments in a 56 × 28 pill).
    ///
    /// ```
    /// # use rune_kit_core::{Kit, SegmentedControl};
    /// # use rune_theme_opencode::icons;
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// SegmentedControl::icons_only(&[("List", &icons::BULLET_LIST), ("Code", &icons::CODE)], Some(0))
    ///     .label("View mode")
    ///     .segment_size(27.0, 28.0)
    ///     .build(&k)
    /// # ;
    /// ```
    #[inline]
    pub fn icons_only<S: AsRef<str>>(
        items: &[(S, &'static Icon)],
        selected: Option<usize>,
    ) -> SegmentedControl {
        let mut iter = items.iter().map(|(l, ic)| (l.as_ref(), *ic));
        Self::icons_only_inner(&mut iter, selected)
    }

    fn icons_only_inner(
        items: &mut dyn Iterator<Item = (&str, &'static Icon)>,
        selected: Option<usize>,
    ) -> SegmentedControl {
        let (cap, _) = items.size_hint();
        let mut labels = Vec::with_capacity(cap);
        let mut segments = Vec::with_capacity(cap);
        for (l, ic) in items {
            labels.push(l.to_owned());
            segments.push(Segment { icon: Some(ic), ..Segment::default() });
        }
        SegmentedControl {
            labels,
            selected,
            width: Width::Default,
            height: None,
            icon_size: None,
            icon_only: true,
            states: Vec::new(),
            segments,
            as_tabs: false,
            scrolls: None,
            pick: None,
            label: None,
        }
    }

    fn segment_mut(&mut self, i: usize) -> Option<&mut Segment> {
        if i >= self.labels.len() {
            return None;
        }
        if self.segments.len() <= i {
            self.segments.resize_with(i + 1, Segment::default);
        }
        Some(&mut self.segments[i])
    }

    /// The accessible name of the choice the segments make ("View").
    pub fn label(mut self, l: impl Into<String>) -> Self {
        self.label = Some(l.into());
        self
    }
    /// Render only each segment's centred icon visually, keeping each segment's label as its
    /// accessible name (`El::label`) and default hover tooltip (`El::help`) unless overridden via
    /// [`Self::help`]. Any segment without an icon falls back to showing its text label so it is
    /// never blank.
    ///
    /// Icon-only segments drop text-label horizontal padding so narrow toolbar footprints (such as
    /// 27 × 28 segments inside a 54 × 28 pill) centre their icons without overflow. When no width
    /// is set explicitly and every segment has an icon, segments default to compact squares
    /// matching the inner pill height.
    ///
    /// ```
    /// # use rune_kit_core::{Kit, SegmentedControl};
    /// # use rune_theme_opencode::icons;
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// SegmentedControl::new(&["List", "Code"], Some(0))
    ///     .icons(&[Some(&icons::BULLET_LIST), Some(&icons::CODE)])
    ///     .icon_only(true)
    ///     .width(Some(54.0))
    ///     .build(&k)
    /// # ;
    /// ```
    pub fn icon_only(mut self, on: bool) -> Self {
        self.icon_only = on;
        self
    }
    /// Explicit per-segment width and control height in points (each clamped to at least `1.0`),
    /// overriding [`Kit::metrics`](crate::Kit::metrics)'s `segmented.height` while preserving its
    /// corner radius, groove `inset`, and `gap`.
    ///
    /// Total control width is `n * width + 2 * inset + (n - 1) * gap`, so two `segment_size(27.0,
    /// 28.0)` segments with default zero inset/gap produce an exact 54 × 28 pt pill with 27 × 28
    /// pt segments.
    ///
    /// ```
    /// # use rune_kit_core::{Kit, SegmentedControl};
    /// # use rune_theme_opencode::icons;
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// SegmentedControl::icons_only(&[("List", &icons::BULLET_LIST), ("Code", &icons::CODE)], Some(0))
    ///     .segment_size(27.0, 28.0)
    ///     .build(&k)
    /// # ;
    /// ```
    pub fn segment_size(mut self, width: f32, height: f32) -> Self {
        self.width = Width::Segment(sanitize_dim(width));
        self.height = Some(sanitize_dim(height));
        self
    }
    /// Explicit glyph size in points for segment icons (default 14, clamped to at least `1.0`).
    pub fn icon_size(mut self, points: f32) -> Self {
        self.icon_size = Some(sanitize_dim(points));
        self
    }
    /// Width in points (default 232 for text segments, or compact squares for
    /// [`Self::icon_only`]); `None` fills the parent. The segments share a width in points
    /// equally. With the kit's [`Kit::segments_fit_labels`] on, when a share would cut a label
    /// that the width still holds, each segment is as wide as its label needs, plus an equal
    /// share of what is left (a long translation beside short ones). Whether the labels read whole
    /// is [`Self::labels_fit`].
    pub fn width(mut self, w: Option<f32>) -> Self {
        self.width = w.map_or(Width::Fill, Width::Points);
        self
    }
    /// Equal segments, each as wide as the widest segment needs (any language, any font).
    pub fn fit(mut self) -> Self {
        self.width = Width::Fit;
        self
    }
    /// Force a segment's visual state (hover, focus, disabled).
    pub fn segment_state(mut self, i: usize, s: State) -> Self {
        if self.states.len() <= i {
            self.states.resize(i + 1, State::Rest);
        }
        self.states[i] = s;
        self
    }
    /// Leading 14 pt icon for segment `i`, tinted to match the segment's ink and hover colour.
    /// Pair with an empty label (`""`) and [`Self::help`] for an icon-only segment.
    ///
    /// ```
    /// # use rune_kit_core::{Kit, SegmentedControl};
    /// # use rune_theme_opencode::icons;
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// SegmentedControl::new(&["List", "Grid"], Some(0))
    ///     .icon(0, &icons::BULLET_LIST)
    ///     .build(&k)
    /// # ;
    /// ```
    pub fn icon(mut self, i: usize, icon: &'static Icon) -> Self {
        if let Some(seg) = self.segment_mut(i) {
            seg.icon = Some(icon);
        }
        self
    }
    /// Leading 14 pt icons for segments in order (`None` leaves a segment without an icon).
    /// Entries past the number of segments are ignored.
    ///
    /// ```
    /// # use rune_kit_core::{Kit, SegmentedControl};
    /// # use rune_theme_opencode::icons;
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// SegmentedControl::new(&["", ""], Some(0))
    ///     .icons(&[Some(&icons::BULLET_LIST), Some(&icons::CODE)])
    ///     .help(0, "List")
    ///     .help(1, "Code")
    ///     .build(&k)
    /// # ;
    /// ```
    pub fn icons(mut self, icons: &[Option<&'static Icon>]) -> Self {
        let count = icons.len().min(self.labels.len());
        if self.segments.len() < count {
            self.segments.resize_with(count, Segment::default);
        }
        for (idx, seg) in self.segments.iter_mut().enumerate() {
            seg.icon = icons.get(idx).copied().flatten();
        }
        self
    }
    /// Trailing element rendered after segment `i`'s label (for example a count badge or status
    /// dot), separated by a 6 pt gap.
    ///
    /// ```
    /// # use rune_kit_core::{Badge, Kit, SegmentedControl};
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// SegmentedControl::new(&["Comments", "Checks"], Some(0))
    ///     .trailing(0, Badge::new("3").build(&k))
    ///     .build(&k)
    /// # ;
    /// ```
    pub fn trailing(mut self, i: usize, el: El) -> Self {
        if let Some(seg) = self.segment_mut(i) {
            seg.trailing = Some(el);
        }
        self
    }
    /// Tooltip text (`El::help`) for segment `i`, combined with [`Self::shortcut`] using the
    /// same formatting as [`Button`](crate::Button) and [`IconButton`](crate::IconButton).
    ///
    /// Supplies the accessible name when the segment's label is empty, and supplies the
    /// accessible description when it differs from a non-empty label and [`Self::description`]
    /// was not set.
    ///
    /// ```
    /// # use rune_kit_core::{Kit, SegmentedControl};
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// SegmentedControl::new(&["Comments", "Checks"], Some(0))
    ///     .help(0, "Review comments")
    ///     .shortcut(0, "cmd+1")
    ///     .build(&k)
    /// # ;
    /// ```
    pub fn help(mut self, i: usize, text: impl Into<String>) -> Self {
        if let Some(seg) = self.segment_mut(i) {
            seg.help = Some(text.into());
        }
        self
    }
    /// Keyboard shortcut hint for segment `i`, appended to its tooltip (e.g. `"Comments  ⌘1"`)
    /// and exposed to assistive technology via `El::shortcut_hint`. Accepts display strings
    /// (`"⌘1"`) or accelerator strings (`"cmd+1"`).
    ///
    /// ```
    /// # use rune_kit_core::{Kit, SegmentedControl};
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// SegmentedControl::new(&["Comments", "Checks"], Some(0))
    ///     .shortcut(0, "cmd+1")
    ///     .build(&k)
    /// # ;
    /// ```
    pub fn shortcut(mut self, i: usize, s: impl Into<String>) -> Self {
        if let Some(seg) = self.segment_mut(i) {
            seg.shortcut = Some(s.into());
        }
        self
    }
    /// Accessible description (`El::description`, ARIA `aria-description`) for segment `i`, for
    /// example naming the meaning of a trailing status dot. Overrides any tooltip-derived
    /// description; pass `""` to suppress tooltip fallback.
    ///
    /// ```
    /// # use rune::el;
    /// # use rune_kit_core::{Kit, SegmentedControl};
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// SegmentedControl::new(&["General", "Security"], Some(0))
    ///     .trailing(1, el().size(6.0, 6.0).radius(3.0).fill(k.c.danger.fg))
    ///     .description(1, "1 security warning")
    ///     .build(&k)
    /// # ;
    /// ```
    pub fn description(mut self, i: usize, text: impl Into<String>) -> Self {
        if let Some(seg) = self.segment_mut(i) {
            seg.description = Some(text.into());
        }
        self
    }
    /// Wire segment `i`'s ARIA `aria-controls` relation (`El::controls`) to the element keyed
    /// `key`, such as a `role("tabpanel")` in [`Self::as_tabs`] mode. An empty key has no effect.
    ///
    /// ```
    /// # use rune_kit_core::{Kit, SegmentedControl};
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// SegmentedControl::new(&["General", "Network"], Some(0))
    ///     .as_tabs()
    ///     .controls(0, "settings-panel")
    ///     .controls(1, "settings-panel")
    ///     .build(&k)
    /// # ;
    /// ```
    pub fn controls(mut self, i: usize, key: impl Into<String>) -> Self {
        if let Some(seg) = self.segment_mut(i) {
            seg.controls = Some(key.into());
        }
        self
    }
    /// Switch accessibility roles from WAI-ARIA Radio Group (`radiogroup` / `radio` with
    /// `aria-checked`) to WAI-ARIA Tabs (`tablist` with horizontal `aria-orientation` / `tab`
    /// with `aria-selected`), keeping roving focus and visual layout unchanged.
    ///
    /// ```
    /// # use rune_kit_core::{Kit, SegmentedControl};
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// SegmentedControl::new(&["General", "Network", "Security"], Some(0))
    ///     .label("Settings sections")
    ///     .as_tabs()
    ///     .controls(0, "settings-panel")
    ///     .build(&k)
    /// # ;
    /// ```
    pub fn as_tabs(mut self) -> Self {
        self.as_tabs = true;
        self
    }
    /// Scroll overflowing segments sideways with [`ScrollOverflow`] edge chevrons (viewport keyed
    /// `segments`). Defaults to `true` for [`Self::as_tabs`] with [`Self::fit`], `false` otherwise.
    pub fn scrolls(mut self, on: bool) -> Self {
        self.scrolls = Some(on);
        self
    }
    pub fn on_pick<S: 'static>(mut self, f: impl Fn(&mut S, usize, &mut Tx) + Clone + 'static) -> Self {
        self.pick = Some(Box::new(move |i, acts: &mut Acts| {
            let f = f.clone();
            acts.press_tx(move |s: &mut S, tx: &mut Tx| f(s, i, tx));
        }));
        self
    }

    /// Resolves effective control metrics from [`Kit::metrics`](crate::Kit::metrics),
    /// [`Self::segment_size`], and [`Self::icon_size`].
    fn resolve(&self, k: &Kit) -> Resolved {
        let m = k.segmented_metrics();
        let height = self.height.unwrap_or(m.height);
        let icon_size = self.icon_size.unwrap_or_else(|| k.text_size(14.0));
        let inset = m.inset.min(height / 2.0);
        Resolved { height, padding_x: m.padding_x, radius: m.radius, inset, gap: m.gap, icon_size, font: label_font(k) }
    }

    fn has_icon(&self, i: usize) -> bool {
        self.segments.get(i).is_some_and(|s| s.icon.is_some())
    }

    fn resolve_width(&self, k: &Kit, r: &Resolved) -> ResolvedWidth {
        let inner_h = (r.height - 2.0 * r.inset).max(0.0);
        match self.width {
            Width::Default if self.icon_only => {
                let has_text_fallback = self.labels.iter().enumerate().any(|(i, l)| !self.has_icon(i) && !l.is_empty());
                if has_text_fallback || self.segments.iter().any(|s| s.trailing.is_some()) {
                    ResolvedWidth::Fit
                } else {
                    ResolvedWidth::Segment(inner_h)
                }
            }
            Width::Default => {
                let scaled = k.text_size(232.0);
                if scaled <= 232.0 {
                    return ResolvedWidth::Points(scaled);
                }
                let fit = self.needs(r).map(|need| {
                    let n = need.len().max(1) as f32;
                    need.iter().copied().fold(0.0, f32::max) * n + 2.0 * r.inset + r.gap * (n - 1.0)
                });
                ResolvedWidth::Points(fit.map_or(scaled, |fit| scaled.min(fit.max(232.0))))
            }
            Width::Points(w) => ResolvedWidth::Points(w),
            Width::Segment(w) => ResolvedWidth::Segment(w),
            Width::Fill => ResolvedWidth::Fill,
            Width::Fit => ResolvedWidth::Fit,
        }
    }

    /// Whether every label reads whole at this width, in equal or label-sized segments
    /// ([`Self::width`]); when not, the labels are cut short with an ellipsis, so a caller can
    /// show icons instead ([`Self::icon`], [`Self::icon_only`], [`Self::help`]). Always true when
    /// every label is hidden in [`Self::icon_only`] mode, for [`Self::fit`], for a width that
    /// fills the parent, and when a segment has a trailing element (its width isn't known before
    /// layout).
    pub fn labels_fit(&self, k: &Kit) -> bool {
        if self.icon_only && self.labels.iter().enumerate().all(|(i, l)| l.is_empty() || self.has_icon(i)) {
            return true;
        }
        let r = self.resolve(k);
        match self.resolve_width(k, &r) {
            ResolvedWidth::Points(w) => self.needs(&r).is_none_or(|need| {
                let room = self.room(&r, w);
                if k.segments_fit_labels && !self.icon_only {
                    need.iter().sum::<f32>() <= room + 0.01
                } else {
                    let share = room / self.labels.len().max(1) as f32;
                    need.iter().all(|&x| x <= share + 0.01)
                }
            }),
            ResolvedWidth::Segment(seg_w) => {
                self.needs(&r).is_none_or(|need| need.iter().all(|&x| x <= seg_w + 0.01))
            }
            ResolvedWidth::Fill | ResolvedWidth::Fit => true,
        }
    }

    /// The room a width in points leaves the segments, inside the groove and between the gaps.
    fn room(&self, r: &Resolved, w: f32) -> f32 {
        (w - 2.0 * r.inset - r.gap * (self.labels.len().max(1) - 1) as f32).max(0.0)
    }

    /// The width each segment needs for its icon and label, or `None` when one has a trailing
    /// element (its width is unknown until layout).
    fn needs(&self, r: &Resolved) -> Option<Vec<f32>> {
        if self.segments.iter().any(|s| s.trailing.is_some()) {
            return None;
        }
        Some(self.labels.iter().enumerate().map(|(i, l)| {
            let glyph = self.has_icon(i);
            if self.icon_only && glyph {
                r.icon_size
            } else {
                let label = if l.is_empty() { 0.0 } else { rune::text::measure(l, &[], r.font, None).0 };
                2.0 * r.padding_x + if glyph { r.icon_size } else { 0.0 } + if glyph && !l.is_empty() { 6.0 } else { 0.0 } + label
            }
        }).collect())
    }

    /// Label-sized segments for a width in points, when the kit sizes them so
    /// ([`Kit::segments_fit_labels`]), an equal share would cut a label and the labels together
    /// still fit; `None` for equal segments.
    fn sized(&self, k: &Kit, r: &Resolved, w: f32) -> Option<Vec<f32>> {
        if !k.segments_fit_labels || self.icon_only {
            return None;
        }
        let room = self.room(r, w);
        let n = self.labels.len().max(1) as f32;
        let mut need = self.needs(r)?;
        let total: f32 = need.iter().sum();
        if need.iter().all(|&x| x <= room / n) || total > room + 0.01 {
            return None;
        }
        let extra = (room - total) / n;
        for x in &mut need {
            *x += extra;
        }
        Some(need)
    }

    pub fn build(self, k: &Kit) -> El {
        let scrolls = self.scrolls.unwrap_or(self.as_tabs && self.width == Width::Fit);
        if !scrolls {
            return groove(self.control(k), k);
        }
        let radius = k.segmented_metrics().radius;
        let viewport = row().scroll_x().clip_rounded(radius).child(self.control(k));
        groove(ScrollOverflow::new("segments", viewport).fill(k.c.layer_01).build(k).shrink().min_w(0.0).clip_rounded(radius), k)
    }

    fn control(self, k: &Kit) -> El {
        let r = self.resolve(k);
        let rw = self.resolve_width(k, &r);
        let sized = match rw {
            ResolvedWidth::Points(w) => self.sized(k, &r, w),
            _ => None,
        };
        let c = &k.c;
        let (height, radius) = (r.height, r.radius);
        // Segments and the pill sit inside the groove `r.inset` leaves around them.
        let (inset, gap) = (r.inset, r.gap);
        let (inner_h, inner_r) = ((height - 2.0 * inset).max(0.0), (radius - inset).max(0.0));
        let count = self.labels.len();
        let n = count.max(1);
        let font = r.font;
        let mut root = row().h(height).center_y().padding(inset).gap(gap);
        let group_label = self.label;
        // Keep the existing flex-row + absolute-indicator path for non-icon-only fixed-point
        // controls so default `SegmentedControl::new` behaviour stays unchanged.
        let uses_grid = matches!(rw, ResolvedWidth::Fit | ResolvedWidth::Segment(_))
            || (matches!(rw, ResolvedWidth::Points(_)) && self.icon_only);
        root = match rw {
            ResolvedWidth::Points(w) if uses_grid => root.w(w).equal_columns(n),
            ResolvedWidth::Points(w) => root.w(w),
            ResolvedWidth::Segment(seg_w) => {
                let total_w = if count == 0 {
                    2.0 * inset
                } else {
                    count as f32 * seg_w + 2.0 * inset + (count - 1) as f32 * gap
                };
                root.w(total_w).equal_columns(n)
            }
            ResolvedWidth::Fill => root.w_full(),
            ResolvedWidth::Fit => root.equal_columns(n),
        };
        let indicator = || {
            el().key("indicator")
                .h(inner_h)
                .radius(inner_r)
                .fill(c.bg_base)
                .box_shadow(rune::Shadow { spread: 0.5, color: c.border_strong, ..Default::default() })
                .token_motion(k.motion.control)
                .a11y_hidden()
        };
        match (self.selected, rw) {
            (Some(sel), ResolvedWidth::Points(w)) if !uses_grid => {
                let (x, seg) = match &sized {
                    Some(ws) if sel < ws.len() => (inset + ws[..sel].iter().sum::<f32>() + gap * sel as f32, ws[sel]),
                    _ => {
                        let seg = ((w - 2.0 * inset - gap * (n - 1) as f32) / n as f32).max(0.0);
                        (inset + (seg + gap) * sel as f32, seg)
                    }
                };
                root = root.child(indicator().w(seg).absolute(x, inset));
            }
            // The indicator shares the selected segment's cell and slides between cells.
            (Some(sel), _) if uses_grid && sel < count => {
                root = root.child(indicator().grid_cell(sel));
            }
            _ => {}
        }
        let mut seg_items = Vec::with_capacity(count);
        let mut extras = self.segments.into_iter();
        for (i, mut l) in self.labels.into_iter().enumerate() {
            let extra = extras.next().unwrap_or_default();
            let st = self.states.get(i).copied().unwrap_or_default();
            let disabled = st == State::Disabled;
            let on = self.selected == Some(i);
            let ink = if on || st == State::Hover { c.text_base } else { c.text_muted };
            // An unselected segment lights under the pointer on the first frame and fades as it
            // leaves (the runtime's default hover motion); the selected one already reads raised.
            let hovers = st == State::Rest && !on && self.pick.is_some();
            let has_label = !l.trim().is_empty();
            // Hide text only when the segment actually has an icon, so icon_only(true) never
            // produces blank segments if an icon is missing.
            let hide_label = self.icon_only && extra.icon.is_some();
            let help_text = extra.help.as_deref().filter(|h| !h.is_empty());
            // In icon-only mode, each item's label doubles as its default hover tooltip unless
            // the caller explicitly set `.help(i, ...)` (including `""` to suppress it).
            let effective_help = if hide_label && extra.help.is_none() && has_label {
                Some(l.as_str())
            } else {
                help_text
            };
            let shortcut_raw = extra.shortcut.as_deref().filter(|s| !s.trim().is_empty());
            let formatted_sc = shortcut_raw.map(format_shortcut).filter(|s| !s.is_empty());
            let has_shortcut = formatted_sc.is_some();
            let tip = compose_help_with_shortcut(effective_help, has_label.then_some(l.as_str()), formatted_sc);
            let desc_value = if let Some(desc) = extra.description {
                Some(desc)
            } else if let Some(h) = effective_help {
                if has_label && h.trim() != l.trim() {
                    Some(h.to_owned())
                } else {
                    // Help either names an icon-only segment or repeats the visible label; keep it
                    // from echoing as the description via El::help fallback.
                    Some(String::new())
                }
            } else if has_shortcut {
                // Tooltip only carries label + shortcut; keep it from leaking into description.
                Some(String::new())
            } else {
                None
            };
            let shortcut_value = shortcut_raw.map(str::to_owned);
            let a11y_name = if !has_label {
                help_text.unwrap_or("").to_owned()
            } else if hide_label {
                std::mem::take(&mut l)
            } else {
                l.clone()
            };
            let seg_pad_x = if hide_label {
                match rw {
                    ResolvedWidth::Fit if extra.trailing.is_some() => {
                        ((inner_h - r.icon_size) * 0.5).max(4.0)
                    }
                    _ => 0.0,
                }
            } else {
                r.padding_x
            };

            let seg_key = format!("segment{i}");
            let mut seg = row()
                .key(seg_key.clone())
                .shrink()
                .h(inner_h)
                .px(seg_pad_x)
                .gap(6.0)
                .center()
                .radius(inner_r);
            seg = match (&sized, rw) {
                (Some(ws), _) => seg.w(ws[i]),
                (None, ResolvedWidth::Segment(seg_w)) => seg.w(seg_w),
                (None, ResolvedWidth::Fit) if hide_label => seg.min_w(inner_h).grow(1.0),
                _ => seg.grow(1.0),
            };
            if let Some(t) = tip {
                seg = seg.help(t);
            }
            if let Some(ic) = extra.icon {
                let mut glyph = icon(ic, r.icon_size).key("icon").color(ink).a11y_hidden();
                if hovers {
                    glyph = glyph.group_color(c.text_base);
                }
                seg = seg.child(glyph);
            }
            if !hide_label && !l.is_empty() {
                let mut label = text(l).key("label").font(font).color(ink).truncate().a11y_hidden();
                if hovers {
                    label = label.group_color(c.text_base);
                }
                seg = seg.child(label);
            }
            if let Some(trailing) = extra.trailing {
                seg = seg.child(trailing);
            }
            let mut seg = k.focus_ring_state(seg, 2.0, -2.0, st == State::Focus);
            if uses_grid {
                seg = seg.grid_cell(i);
            }
            if rw == ResolvedWidth::Fill && on {
                seg = seg.fill(c.bg_base).box_shadow(rune::Shadow {
                    spread: 0.5,
                    color: c.border_strong,
                    ..Default::default()
                });
            }
            seg = k.disabled_dim_alpha(seg, disabled, 0.45);
            if st == State::Hover && !on {
                seg = seg.fill(c.hover);
            }
            if hovers {
                seg = k.interactive(seg);
            }

            let mut acts = Acts::new();
            if let Some(p) = &self.pick {
                p(i, &mut acts);
            }
            let mut item = headless::SegmentedItem::new(seg_key, a11y_name)
                .disabled(disabled)
                .visual(seg)
                .with_acts(acts);
            if let Some(desc) = desc_value {
                item = item.description(desc);
            }
            if let Some(sc) = shortcut_value {
                item = item.shortcut(sc);
            }
            if let Some(ctrl) = extra.controls {
                item = item.controls(ctrl);
            }
            seg_items.push(item);
        }

        let mut segmented = headless::Segmented::new("")
            .selected_opt(self.selected)
            .container(root)
            .items(seg_items);
        if self.as_tabs {
            segmented = segmented.as_tabs();
        }
        if let Some(l) = group_label {
            segmented = segmented.label(l);
        }
        segmented.build()
    }
}

fn groove(e: El, k: &Kit) -> El {
    e.radius(k.segmented_metrics().radius)
        .fill(k.c.layer_01)
        .box_shadow(rune::Shadow { spread: 0.5, color: k.c.border_base, ..Default::default() })
}

#[cfg(test)]
#[path = "segmented_tests.rs"]
mod tests;
