//! SegmentedControl (`@opencode/ui` navigation/segmented-control): equal segments over a layer
//! with a sliding raised indicator.

use rune::{Color, El, Icon, TextStyle, Tx, row};

use crate::tokens::metrics::non_neg;
use crate::{Acts, Kit, ScrollOverflow, SegmentedLook, State, nonblank};

mod control;
use control::groove;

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
    crate::controls::finite_pos(points).unwrap_or(1.0)
}

/// What a [`SegmentedControl`] segment draws in its leading icon slot: a static vector [`Icon`], a
/// fixed caller-supplied [`El`], or a closure producing an [`El`] from the resolved ink colour.
pub(super) enum SegmentGlyph {
    Icon(&'static Icon),
    El(El),
    ElWith(Box<dyn FnMut(Color) -> El>),
}

#[derive(Default)]
struct Segment {
    key: Option<String>,
    glyph: Option<SegmentGlyph>,
    trailing: Option<El>,
    help: Option<String>,
    shortcut: Option<String>,
    description: Option<String>,
    controls: Option<String>,
    aria_disabled: bool,
    active_fill: Option<Color>,
    active_ink: Option<Color>,
    active_border: Option<Color>,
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
/// # use rune_kit_core::{Badge, Kit, SegmentedControl, glyphs};
/// # let k = Kit::neutral(true);
/// # let _ =
/// SegmentedControl::new(&["Comments", "Checks"], Some(0))
///     .icons(&[Some(&glyphs::INFO), Some(&glyphs::CIRCLE_CHECK)])
///     .trailing(0, Badge::new("3").build(&k))
///     .help(0, "Review comments")
///     .shortcut(0, "cmd+1")
///     .fit()
///     .build(&k)
/// # ;
/// ```
pub struct SegmentedControl {
    key: Option<String>,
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
    aria_disabled: bool,
    focus_follows: bool,
    look: Option<SegmentedLook>,
    flat: bool,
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
            key: None,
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
            aria_disabled: false,
            focus_follows: true,
            look: None,
            flat: false,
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
    /// # use rune_kit_core::{Kit, SegmentedControl, glyphs};
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// SegmentedControl::icons_only(&[("List", &glyphs::FILE_TEXT), ("Code", &glyphs::FILE_CODE)], Some(0))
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
            segments.push(Segment { glyph: Some(SegmentGlyph::Icon(ic)), ..Segment::default() });
        }
        SegmentedControl {
            key: None,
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
            aria_disabled: false,
            focus_follows: true,
            look: None,
            flat: false,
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

    /// Explicit element key placed on the outermost control groove (even when
    /// [`Self::scrolls`] wraps the segment row).
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = nonblank(key);
        self
    }
    /// Explicit element key for segment `i` (overrides the default `segment{i}` key).
    pub fn segment_key(mut self, i: usize, key: impl Into<String>) -> Self {
        if let Some(seg) = self.segment_mut(i) {
            seg.key = nonblank(key);
        }
        self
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
    /// # use rune_kit_core::{Kit, SegmentedControl, glyphs};
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// SegmentedControl::new(&["List", "Code"], Some(0))
    ///     .icons(&[Some(&glyphs::FILE_TEXT), Some(&glyphs::FILE_CODE)])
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
    /// # use rune_kit_core::{Kit, SegmentedControl, glyphs};
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// SegmentedControl::icons_only(&[("List", &glyphs::FILE_TEXT), ("Code", &glyphs::FILE_CODE)], Some(0))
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
        self.width = match w {
            Some(pts) => crate::controls::finite_pos(pts).map_or(Width::Default, Width::Points),
            None => Width::Fill,
        };
        self
    }
    /// Equal segments, each as wide as the widest segment needs (any language, any font).
    pub fn fit(mut self) -> Self {
        self.width = Width::Fit;
        self
    }
    /// Force a segment's visual state (hover, focus, disabled).
    pub fn segment_state(mut self, i: usize, s: State) -> Self {
        if i >= self.labels.len() {
            return self;
        }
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
    /// # use rune_kit_core::{Kit, SegmentedControl, glyphs};
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// SegmentedControl::new(&["List", "Grid"], Some(0))
    ///     .icon(0, &glyphs::FILE_TEXT)
    ///     .build(&k)
    /// # ;
    /// ```
    pub fn icon(mut self, i: usize, icon: &'static Icon) -> Self {
        if let Some(seg) = self.segment_mut(i) {
            seg.glyph = Some(SegmentGlyph::Icon(icon));
        }
        self
    }
    /// Custom leading glyph element for segment `i` (for example an icon-font glyph, a rasterized
    /// image, or a colour swatch), centred inside an `icon_size × icon_size` box and hidden from
    /// assistive technology. Keeps its own colours (use [`Self::icon_with`] to tint with the
    /// segment's resolved ink and hover colour); out-of-range indices are ignored.
    ///
    /// ```
    /// # use rune::el;
    /// # use rune_kit_core::{Kit, SegmentedControl};
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// SegmentedControl::new(&["List", "Grid"], Some(0))
    ///     .icon_el(0, el().size(12.0, 12.0).fill(k.c.text_base))
    ///     .build(&k)
    /// # ;
    /// ```
    pub fn icon_el(mut self, i: usize, el: El) -> Self {
        if let Some(seg) = self.segment_mut(i) {
            seg.glyph = Some(SegmentGlyph::El(el));
        }
        self
    }
    /// Custom leading glyph element for segment `i` built from the segment's resolved ink colour
    /// (for example a PUA icon-font glyph or an `El::pixels` alpha mask), centred inside an
    /// `icon_size × icon_size` box and hidden from assistive technology. Out-of-range indices are
    /// ignored.
    ///
    /// For live (`State::Rest`, unselected, interactive) segments whose rest ink differs from the
    /// look's `active_ink`, `f` is called twice — first with the rest ink and then with
    /// `active_ink` — and both layers cross-fade inside the segment's own pointer hover group so
    /// hovering an enclosing `.hover_group()` or moving keyboard focus onto the segment does not
    /// tint it prematurely. In every other state (or when both inks match), `f` is called once.
    ///
    /// ```
    /// # use rune::text;
    /// # use rune_kit_core::{Kit, SegmentedControl};
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// SegmentedControl::new(&["Preview", "Code"], Some(0))
    ///     .icon_with(0, |ink| text("\u{e9b0}").color(ink))
    ///     .icon_only(true)
    ///     .build(&k)
    /// # ;
    /// ```
    pub fn icon_with(mut self, i: usize, f: impl FnMut(Color) -> El + 'static) -> Self {
        if let Some(seg) = self.segment_mut(i) {
            seg.glyph = Some(SegmentGlyph::ElWith(Box::new(f)));
        }
        self
    }
    /// Leading 14 pt icons for segments in order (`None` leaves a segment without an icon).
    /// Entries past the number of segments are ignored.
    ///
    /// ```
    /// # use rune_kit_core::{Kit, SegmentedControl, glyphs};
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// SegmentedControl::new(&["", ""], Some(0))
    ///     .icons(&[Some(&glyphs::FILE_TEXT), Some(&glyphs::FILE_CODE)])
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
            seg.glyph = icons.get(idx).copied().flatten().map(SegmentGlyph::Icon);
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
    /// Marks the control and all non-hard-disabled segments `aria-disabled` while keeping them
    /// focusable and dropping selection handlers.
    pub fn aria_disabled(mut self, disabled: bool) -> Self {
        self.aria_disabled = disabled;
        self
    }
    /// Marks segment `i` `aria-disabled` while keeping it focusable (so roving arrows can land on
    /// it and show tooltips) and dropping its selection handler. Hard `State::Disabled` takes
    /// precedence.
    pub fn segment_aria_disabled(mut self, i: usize, disabled: bool) -> Self {
        if let Some(seg) = self.segment_mut(i) {
            seg.aria_disabled = disabled;
        }
        self
    }
    /// Disables selection-follows-focus so arrow keys move focus between segments without invoking
    /// [`Self::on_pick`] until the user presses `Space` or `Enter`.
    pub fn no_focus_follows(mut self) -> Self {
        self.focus_follows = false;
        self
    }
    /// Overrides the track, active indicator, and segment ink styling for this control (superseding
    /// `Kit::metrics.segmented_look`).
    pub fn look(mut self, look: SegmentedLook) -> Self {
        self.look = Some(look);
        self
    }
    /// Flat presentation: omits the track and indicator ring shadows and indicator elevation (and
    /// zeroes both border widths) without mutating `Kit::metrics`.
    pub fn flat(mut self) -> Self {
        self.flat = true;
        self
    }
    /// Sets both the active indicator fill and active text/icon ink colour for segment `i` when
    /// selected.
    pub fn segment_active_tint(mut self, i: usize, fill: Color, ink: Color) -> Self {
        if let Some(seg) = self.segment_mut(i) {
            seg.active_fill = Some(fill);
            seg.active_ink = Some(ink);
        }
        self
    }
    /// Overrides the active indicator fill colour for segment `i` when selected.
    pub fn segment_active_fill(mut self, i: usize, fill: Color) -> Self {
        if let Some(seg) = self.segment_mut(i) {
            seg.active_fill = Some(fill);
        }
        self
    }
    /// Overrides the active text and icon ink colour for segment `i` when selected.
    pub fn segment_active_ink(mut self, i: usize, ink: Color) -> Self {
        if let Some(seg) = self.segment_mut(i) {
            seg.active_ink = Some(ink);
        }
        self
    }
    /// Overrides the active indicator border/ring colour for segment `i` when selected.
    pub fn segment_active_border(mut self, i: usize, color: Color) -> Self {
        if let Some(seg) = self.segment_mut(i) {
            seg.active_border = Some(color);
        }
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
        self.segments.get(i).is_some_and(|s| s.glyph.is_some())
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

    fn resolve_look(&self, k: &Kit) -> SegmentedLook {
        let mut look = match self.look {
            Some(l) => SegmentedLook {
                track_border_width: non_neg(l.track_border_width),
                indicator_border_width: non_neg(l.indicator_border_width),
                ..l
            },
            None => k.segmented_look(),
        };
        if self.flat {
            look.flat = true;
            look.track_border_width = 0.0;
            look.indicator_border_width = 0.0;
            look.indicator_elevated = false;
        }
        look
    }

    pub fn build(mut self, k: &Kit) -> El {
        let look = self.resolve_look(k);
        let key = self.key.take();
        let scrolls = self.scrolls.unwrap_or(self.as_tabs && self.width == Width::Fit);
        let mut out = if !scrolls {
            groove(self.control(k, &look, false), k, &look)
        } else {
            let radius = k.segmented_metrics().radius;
            let fill_w = self.width == Width::Fill;
            let mut viewport = row().scroll_x().clip_rounded(radius).child(self.control(k, &look, true));
            if fill_w {
                viewport = viewport.w_full();
            }
            // Round the viewport and chevron backings instead of calling `.clip_rounded(radius)` on
            // `groove`, because `El::clip_rounded` clips the groove's own outer `box_shadow` ring.
            let mut overflow = ScrollOverflow::new("segments", viewport)
                .fill(look.track_fill)
                .radius(radius)
                .build(k)
                .shrink()
                .min_w(0.0);
            if fill_w {
                overflow = overflow.w_full();
            }
            groove(overflow, k, &look)
        };
        if let Some(key) = key {
            out = out.key(key);
        }
        out
    }
}

#[cfg(test)]
#[path = "segmented_tests.rs"]
mod tests;
