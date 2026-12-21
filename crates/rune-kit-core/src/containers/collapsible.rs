//! Collapsible (`@opencode/ui` components/collapsible): a disclosure trigger row (32 points tall
//! by default, or scaled with [`Collapsible::control_size`]) with an arrow that shows on hover or
//! when open, and content below.
//!
//! The arrow can stay visible ([`Collapsible::arrow_always`]), sit at the row's start
//! ([`Collapsible::arrow_start`]) or end ([`Collapsible::arrow_end`]), take its own glyph, colour,
//! size, and rotation ([`Collapsible::arrow_glyph`], [`Collapsible::arrow_color`],
//! [`Collapsible::arrow_size`], [`Collapsible::arrow_rotation`]). Multi-line titles can wrap
//! cleanly and expand the header past its minimum height ([`Collapsible::wrap`],
//! [`Collapsible::grow_header`]). Leading status or kind visuals go inside the trigger before the
//! title ([`Collapsible::leading`]), rich title layouts replace the default plain text while
//! keeping or overriding the accessible label ([`Collapsible::title_with`],
//! [`Collapsible::a11y_label`]), inline controls sit directly beside the title before the spacer
//! ([`Collapsible::inline_trailing`]), and trailing controls go at the end of the header row
//! ([`Collapsible::trailing`]), outside the trigger button so they keep their own presses. Use
//! [`Collapsible::build_parts`] when the trigger and opened content mount in separate containers.

use std::f32::consts::FRAC_PI_2;

use rune::{Color, El, Icon, TextStyle, Tx, TxHandler, col, el, icon, row, spacer, text};

use crate::headless::Disclosure;
use crate::{ControlSize, Kit, State};

type TitleRender = Box<dyn FnOnce(TextStyle, Color) -> El>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ArrowPlace {
    #[default]
    AfterTitle,
    Start,
    End,
}

struct HeaderMetrics {
    height: f32,
    gap: f32,
    arrow_size: f32,
    arrow_box: f32,
    font: TextStyle,
}

#[inline(never)]
fn header_metrics(k: &Kit, size: Option<ControlSize>) -> HeaderMetrics {
    let Some(size) = size else {
        return HeaderMetrics {
            height: k.disclosure_header_height(),
            gap: 8.0,
            arrow_size: k.text_size(14.0),
            arrow_box: k.text_size(24.0),
            font: k.ty.text_small_medium,
        };
    };
    let height = crate::tokens::metrics::non_neg(k.button_metrics(size).height);
    let (gap, arrow_size, arrow_box, font) = match size {
        ControlSize::Mini => (4.0, k.text_size(10.0), k.text_size(16.0), k.ty.small_medium),
        ControlSize::Small => (6.0, k.text_size(12.0), k.text_size(16.0), k.ty.small_medium),
        ControlSize::Regular => (6.0, k.text_size(12.0), k.text_size(20.0), k.ty.text_small_medium),
        ControlSize::Large | ControlSize::ExtraLarge => {
            (8.0, k.text_size(14.0), k.text_size(24.0), k.ty.text_small_medium)
        }
    };
    HeaderMetrics { height, gap, arrow_size, arrow_box, font }
}

#[derive(Clone, Copy, Default)]
enum FocusRingOverride {
    #[default]
    Default,
    Inset,
    Custom(f32, f32),
}

struct InnerSpec {
    place: ArrowPlace,
    gap: f32,
    grow_header: bool,
    end_arrow_outside: bool,
    enabled: bool,
}

struct TriggerSpec {
    height: f32,
    grow_header: bool,
    has_inline_trailing: bool,
    has_trailing: bool,
    header_radius: f32,
    header_fill: Option<Color>,
    hover_fill: Option<Color>,
    state: State,
    focus_ring: FocusRingOverride,
}

struct HeaderRowSpec {
    height: f32,
    gap: f32,
    grow_header: bool,
    header_radius: f32,
    apply_radius: bool,
    header_fill: Option<Color>,
}

#[cold]
#[inline(never)]
fn slot_row(key: &'static str, gap: f32, children: Vec<El>) -> El {
    row().key(key).gap(gap).center_y().children(children)
}

#[cold]
#[inline(never)]
fn build_outer_arrow(arrow: El, enabled: bool, on_toggles: Vec<TxHandler>) -> El {
    let mut end_arrow = arrow.a11y_hidden().focusable(false);
    if enabled {
        for h in on_toggles {
            end_arrow = end_arrow.on_press(h);
        }
    }
    end_arrow
}

#[inline(never)]
fn build_title(title: &str, title_el: Option<TitleRender>, font: TextStyle, color: Color, wrap: bool) -> El {
    match title_el {
        Some(f) => f(font, color),
        None => {
            let t = text(title.to_owned()).key("title").font(font).color(color);
            if wrap { t.wrap().shrink().min_w(0.0) } else { t }
        }
    }
}

#[inline(never)]
fn build_inner(
    title: El,
    arrow: El,
    leading: Option<El>,
    on_toggles: Vec<TxHandler>,
    spec: InnerSpec,
) -> (El, Option<El>) {
    let mut outer_arrow = None;
    let mut inner = row().gap(spec.gap).center_y();
    match spec.place {
        ArrowPlace::Start => {
            inner = inner.child(arrow);
            if let Some(leading) = leading {
                inner = inner.child(leading);
            }
            inner = inner.child(title);
        }
        ArrowPlace::AfterTitle => {
            if let Some(leading) = leading {
                inner = inner.child(leading);
            }
            inner = inner.child(title).child(arrow);
        }
        ArrowPlace::End => {
            if let Some(leading) = leading {
                inner = inner.child(leading);
            }
            if spec.end_arrow_outside {
                inner = inner.child(title);
                outer_arrow = Some(build_outer_arrow(arrow, spec.enabled, on_toggles));
            } else {
                inner = inner.w_full().child(title).child(spacer()).child(arrow);
                if spec.grow_header {
                    inner = inner.min_w(0.0);
                }
            }
        }
    }
    if spec.grow_header && (spec.place != ArrowPlace::End || spec.end_arrow_outside) {
        inner = inner.shrink().min_w(0.0);
    }
    (inner, outer_arrow)
}

#[cold]
#[inline(never)]
fn apply_hover_fill(k: &Kit, trigger: El, state: State, hover_fill: Color) -> El {
    match state {
        State::Hover => trigger.fill(hover_fill),
        State::Rest => k.apply_hover_motion(trigger.hover_fill(hover_fill)),
        _ => trigger,
    }
}

#[inline(never)]
fn build_trigger_el(k: &Kit, inner: El, spec: TriggerSpec) -> El {
    let has_header_row = spec.has_trailing || spec.has_inline_trailing;
    let trigger_base = if spec.grow_header { row().min_h(spec.height) } else { row().h(spec.height) }.center_y();
    let mut trigger_base = if spec.has_inline_trailing {
        if spec.grow_header { trigger_base.shrink().min_w(0.0) } else { trigger_base }
    } else if spec.has_trailing {
        let t = trigger_base.grow(1.0).min_w(0.0);
        if spec.grow_header { t.shrink().min_w(0.0) } else { t }
    } else {
        trigger_base.w_full()
    };
    if !has_header_row && let Some(hf) = spec.header_fill {
        trigger_base = trigger_base.fill(hf);
    }
    if spec.state != State::Disabled && let Some(hv) = spec.hover_fill {
        trigger_base = apply_hover_fill(k, trigger_base, spec.state, hv);
    }
    let (ring_w, ring_off) = match spec.focus_ring {
        FocusRingOverride::Default => {
            let fr = k.focus_ring_metrics();
            (fr.width, fr.offset)
        }
        FocusRingOverride::Inset => {
            let fr = k.focus_ring_metrics();
            (fr.width, -fr.width)
        }
        FocusRingOverride::Custom(w, off) => (w, off),
    };
    let trigger_el = trigger_base.radius(spec.header_radius).child(inner.a11y_hidden());
    if ring_w > 0.0 {
        k.focus_ring(trigger_el, ring_w, ring_off)
    } else {
        trigger_el.no_focus_ring()
    }
}

#[cold]
#[inline(never)]
fn scope_disclosure_keys(disclosure: Disclosure, key: &str) -> Disclosure {
    disclosure
        .trigger_key([key, "-trigger"].concat())
        .content_key([key, "-content"].concat())
}

#[cold]
#[inline(never)]
fn build_header_row(
    trigger: El,
    inline_trailing: Vec<El>,
    outer_arrow: Option<El>,
    trailing: Vec<El>,
    spec: HeaderRowSpec,
) -> El {
    let mut header_row = row().key("header").w_full();
    header_row = if spec.grow_header { header_row.min_h(spec.height) } else { header_row.h(spec.height) };
    if spec.apply_radius {
        header_row = header_row.radius(spec.header_radius);
    }
    if let Some(hf) = spec.header_fill {
        header_row = header_row.fill(hf);
    }
    header_row = header_row.gap(spec.gap).center_y().child(trigger);
    if !inline_trailing.is_empty() {
        header_row = header_row.child(slot_row("inline-trailing", spec.gap, inline_trailing)).child(spacer());
        if let Some(end_arrow) = outer_arrow {
            header_row = header_row.child(end_arrow);
        }
    }
    if !trailing.is_empty() {
        header_row = header_row.child(slot_row("trailing", spec.gap, trailing));
    }
    header_row
}

pub struct Collapsible {
    title: String,
    key: Option<String>,
    a11y_label: Option<String>,
    title_el: Option<TitleRender>,
    open: bool,
    ghost: bool,
    arrow_always: bool,
    arrow_place: ArrowPlace,
    grow_header: bool,
    wrap_title: bool,
    arrow_size: Option<f32>,
    arrow_glyph: Option<&'static Icon>,
    arrow_color: Option<Color>,
    arrow_rotation: Option<(f32, f32)>,
    fill: Option<Color>,
    header_fill: Option<Color>,
    hover_fill: Option<Color>,
    radius: Option<f32>,
    focus_ring: FocusRingOverride,
    size: Option<ControlSize>,
    leading: Vec<El>,
    inline_trailing: Vec<El>,
    trailing: Vec<El>,
    content: Vec<El>,
    state: State,
    disclosure: Disclosure,
    on_toggles: Vec<TxHandler>,
}

impl Collapsible {
    #[inline]
    pub fn new(title: impl Into<String>, open: bool) -> Collapsible {
        Collapsible::new_inner(title.into(), open)
    }

    fn new_inner(title: String, open: bool) -> Collapsible {
        Collapsible {
            title,
            key: None,
            a11y_label: None,
            title_el: None,
            open,
            ghost: false,
            arrow_always: false,
            arrow_place: ArrowPlace::default(),
            grow_header: false,
            wrap_title: false,
            arrow_size: None,
            arrow_glyph: None,
            arrow_color: None,
            arrow_rotation: None,
            fill: None,
            header_fill: None,
            hover_fill: None,
            radius: None,
            focus_ring: FocusRingOverride::Default,
            size: None,
            leading: Vec::new(),
            inline_trailing: Vec::new(),
            trailing: Vec::new(),
            content: Vec::new(),
            state: State::Rest,
            disclosure: Disclosure::new("", open).trigger_key("trigger").content_key("content"),
            on_toggles: Vec::new(),
        }
    }
    /// Sets a base key scoping the trigger and content region keys to `"{key}-trigger"` and
    /// `"{key}-content"` (and keying the outer group in [`Self::build`]). Blank values restore
    /// the default `"trigger"` / `"content"` keys.
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = crate::nonblank(key);
        self
    }
    pub fn ghost(mut self) -> Self {
        self.ghost = true;
        self
    }
    /// Scales the header row to a [`ControlSize`], taking its height from `Kit::metrics.button`
    /// (`Mini` 16 pt, `Small` 20 pt, `Regular` 24 pt, `Large` 28 pt, `ExtraLarge` 36 pt by
    /// default) so headers line up with neighbouring buttons at the same size. Compact sizes also
    /// scale the header gap, title font, and default arrow box so disclosure rows fit cleanly in
    /// dense lists and notice cards. Without this call, the header stays at
    /// `Kit::metrics.disclosure_header_height` (32 pt by default).
    pub fn control_size(mut self, size: ControlSize) -> Self {
        self.size = Some(size);
        self
    }
    /// Draws the arrow while closed and not hovered too, so a closed section reads as one that
    /// opens. By default the arrow shows only when open or under the pointer.
    pub fn arrow_always(mut self) -> Self {
        self.arrow_always = true;
        self
    }
    /// Puts the arrow at the start of the trigger row (before any [`Collapsible::leading`]
    /// content and the title) instead of right after the title. Mirrors automatically in
    /// right-to-left layouts; calling this after [`Collapsible::arrow_end`] moves the arrow to
    /// the start.
    pub fn arrow_start(mut self) -> Self {
        self.arrow_place = ArrowPlace::Start;
        self
    }
    /// Puts the arrow at the end of the trigger row (before any [`Collapsible::trailing`]
    /// content) instead of right after the title. Calling this after [`Collapsible::arrow_start`]
    /// moves the arrow to the end.
    pub fn arrow_end(mut self) -> Self {
        self.arrow_place = ArrowPlace::End;
        self
    }
    /// Lets the header row grow taller than its minimum height (`Kit::metrics.disclosure_header_height`
    /// or the active [`Collapsible::control_size`] height) when a wrapping title or custom
    /// [`Collapsible::title_with`] spans multiple lines, while keeping single-line headers at the
    /// exact minimum height. Also allows the trigger and inner header row to shrink horizontally
    /// so wrapping titles break lines cleanly without crushing the arrow or [`Collapsible::trailing`]
    /// controls.
    pub fn grow_header(mut self) -> Self {
        self.grow_header = true;
        self
    }
    /// Wraps the default plain title onto multiple lines when it exceeds the available header
    /// width, and enables [`Collapsible::grow_header`] so the header grows to fit. When
    /// [`Collapsible::title_with`] provides a custom title, the header still grows while the
    /// custom title keeps control of its own wrapping.
    pub fn wrap(mut self) -> Self {
        self.wrap_title = true;
        self.grow_header = true;
        self
    }
    /// The arrow icon's size in points; else `14.0` (or `10.0` / `12.0` at compact
    /// [`Collapsible::control_size`]s). Its box stays at least the size's arrow box (`24.0` by
    /// default, `16.0` for `Mini`/`Small`, `20.0` for `Regular`), or the icon's size when larger.
    pub fn arrow_size(mut self, size: f32) -> Self {
        self.arrow_size = Some(crate::tokens::metrics::non_neg(size));
        self
    }
    /// Replaces the disclosure arrow glyph (default `k.glyph.triangle_right`).
    pub fn arrow_glyph(mut self, glyph: &'static Icon) -> Self {
        self.arrow_glyph = Some(glyph);
        self
    }
    /// Overrides the disclosure arrow's ink colour (default `k.c.icon_weaker`).
    pub fn arrow_color(mut self, color: Color) -> Self {
        self.arrow_color = Some(color);
        self
    }
    /// Sets the arrow's clockwise rotation in radians when closed (`closed_rad`) and open
    /// (`open_rad`), replacing `(0.0, FRAC_PI_2)`. Non-finite values fall back to the defaults.
    pub fn arrow_rotation(mut self, closed_rad: f32, open_rad: f32) -> Self {
        let closed = if closed_rad.is_finite() { closed_rad } else { 0.0 };
        let open = if open_rad.is_finite() { open_rad } else { FRAC_PI_2 };
        self.arrow_rotation = Some((closed, open));
        self
    }
    /// Sets a background fill on the outer collapsible container built by [`Self::build`].
    pub fn fill(mut self, color: Color) -> Self {
        self.fill = Some(color);
        self
    }
    /// Sets a background fill on the header row (or trigger when there are no trailing slots).
    pub fn header_fill(mut self, color: Color) -> Self {
        self.header_fill = Some(color);
        self
    }
    /// Sets a replacement hover fill on the disclosure trigger while enabled.
    pub fn hover_fill(mut self, color: Color) -> Self {
        self.hover_fill = Some(color);
        self
    }
    /// Overrides the corner radius in points for the header/trigger and outer container.
    pub fn radius(mut self, radius: f32) -> Self {
        self.radius = Some(crate::tokens::metrics::non_neg(radius));
        self
    }
    /// Overrides the trigger's keyboard focus-ring width and offset in points (default `(2.0, 2.0)`).
    /// Pass a negative offset to draw the ring inset inside clipped rows; width `0.0` disables it.
    pub fn focus_ring(mut self, width: f32, offset: f32) -> Self {
        let width = crate::tokens::metrics::non_neg(width);
        let offset = if offset.is_finite() { offset } else { 0.0 };
        self.focus_ring = FocusRingOverride::Custom(width, offset);
        self
    }
    /// Draws the trigger's keyboard focus ring inset inside its bounds (`offset = -width`, default
    /// from [`Kit::metrics`](crate::Kit::metrics), or `(2.0, -2.0)`) so clipped containers do not
    /// trim it.
    pub fn focus_ring_inset(mut self) -> Self {
        self.focus_ring = match self.focus_ring {
            FocusRingOverride::Custom(w, _) => FocusRingOverride::Custom(w, -w),
            FocusRingOverride::Default | FocusRingOverride::Inset => FocusRingOverride::Inset,
        };
        self
    }
    /// Adds leading content inside the trigger row before the title, such as a status spinner,
    /// checkmark, or kind icon. Unlike [`Collapsible::trailing`], it sits inside the trigger so
    /// pressing it toggles the section, and is hidden from the accessibility tree so the trigger
    /// keeps the plain [`Collapsible::new`] title as its accessible label.
    pub fn leading(mut self, e: El) -> Self {
        self.leading.push(e);
        self
    }
    /// Adds content directly beside the trigger title before the flexible spacer (for example an
    /// info button or status badge). Placed as a sibling of the `role="button"` trigger rather
    /// than nested inside it so interactive controls keep their own presses and semantics.
    pub fn inline_trailing(mut self, e: El) -> Self {
        self.inline_trailing.push(e);
        self
    }
    /// Overrides the accessible name on the disclosure trigger and opened content region,
    /// independent of the visible title passed to [`Collapsible::new`] or rendered by
    /// [`Collapsible::title_with`]. Blank values clear the override and fall back to the
    /// [`Collapsible::new`] title.
    pub fn a11y_label(mut self, label: impl Into<String>) -> Self {
        self.a11y_label = crate::nonblank(label);
        self
    }
    /// Draws the title with `f`, given the font and ink colour the header would set its text in:
    /// a rich label with styled spans, a muted path, or an inline summary. The string given to
    /// [`Collapsible::new`] stays the accessible label for the trigger and opened content region
    /// unless overridden with [`Collapsible::a11y_label`].
    ///
    /// ```
    /// # use rune::{row, text};
    /// # use rune_kit_core::{Collapsible, ControlSize, Kit};
    /// # let k = Kit::neutral(true);
    /// let muted = k.c.text_muted;
    /// # let _ =
    /// Collapsible::new("Read lib.rs — 42 lines", false)
    ///     .control_size(ControlSize::Small)
    ///     .title_with(move |font, ink| {
    ///         row()
    ///             .gap(6.0)
    ///             .center_y()
    ///             .child(text("Read lib.rs").font(font).color(ink))
    ///             .child(text("42 lines").font(font).color(muted))
    ///     })
    ///     .build(&k)
    /// # ;
    /// ```
    pub fn title_with(mut self, f: impl FnOnce(TextStyle, Color) -> El + 'static) -> Self {
        self.title_el = Some(Box::new(f));
        self
    }
    /// Adds content at the end of the header row, such as a reset button or a switch. It sits
    /// beside the trigger, not inside it, so pressing it does not toggle the section.
    pub fn trailing(mut self, e: El) -> Self {
        self.trailing.push(e);
        self
    }
    pub fn child(mut self, c: El) -> Self {
        self.content.push(c);
        self
    }
    crate::controls::state_setters!();
    pub fn on_toggle<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        let h = TxHandler::new(move |s: &mut S, _: &mut Tx| f(s));
        self.disclosure = self.disclosure.on_toggle_handler(h.clone());
        self.on_toggles.push(h);
        self
    }
    pub fn on_toggle_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        let h = TxHandler::new(f);
        self.disclosure = self.disclosure.on_toggle_handler(h.clone());
        self.on_toggles.push(h);
        self
    }

    #[inline(never)]
    fn build_arrow(&self, k: &Kit, m: &HeaderMetrics) -> El {
        let show = self.arrow_always || self.open || self.state == State::Hover;
        let arrow_size = self.arrow_size.unwrap_or(m.arrow_size);
        let arrow_box = arrow_size.max(m.arrow_box);
        let arrow_glyph = self.arrow_glyph.unwrap_or(k.glyph.triangle_right);
        let arrow_color = self.arrow_color.unwrap_or(k.c.icon_weaker);
        let (closed_rad, open_rad) = self.arrow_rotation.unwrap_or((0.0, FRAC_PI_2));
        el().key("arrow")
            .size(arrow_box, arrow_box)
            .center()
            .opacity(if show { 1.0 } else { 0.0 })
            .child(
                icon(arrow_glyph, arrow_size)
                    .color(arrow_color)
                    .icon_rotation(if self.open { open_rad } else { closed_rad })
                    // A collapsed disclosure points along the line: right in LTR, left in RTL.
                    .mirror_in_rtl()
                    .token_motion(k.motion.disclosure),
            )
    }

    /// Builds the header (trigger, plus any inline or trailing controls) and the optional opened
    /// content region separately so callers can mount them in different layout containers.
    pub fn build_parts(self, k: &Kit) -> (El, Option<El>) {
        let m = header_metrics(k, self.size);
        let arrow = self.build_arrow(k, &m);
        let enabled = self.state != State::Disabled;
        let title = build_title(&self.title, self.title_el, m.font, k.c.std_text, self.wrap_title);
        let has_trailing = !self.trailing.is_empty();
        let has_inline_trailing = !self.inline_trailing.is_empty();
        let has_header_row = has_trailing || has_inline_trailing;
        let leading = (!self.leading.is_empty()).then(|| slot_row("leading", m.gap, self.leading));
        let (inner, outer_arrow) = build_inner(
            title,
            arrow,
            leading,
            self.on_toggles,
            InnerSpec {
                place: self.arrow_place,
                gap: m.gap,
                grow_header: self.grow_header,
                end_arrow_outside: has_inline_trailing && self.arrow_place == ArrowPlace::End,
                enabled,
            },
        );
        let apply_radius = self.radius.is_some() || self.header_fill.is_some();
        let header_radius = self.radius.unwrap_or_else(|| k.radius_sm());
        let trigger_el = build_trigger_el(
            k,
            inner,
            TriggerSpec {
                height: m.height,
                grow_header: self.grow_header,
                has_inline_trailing,
                has_trailing,
                header_radius,
                header_fill: self.header_fill,
                hover_fill: self.hover_fill,
                state: self.state,
                focus_ring: self.focus_ring,
            },
        );
        let disclosure = match self.key.as_deref() {
            Some(key) => scope_disclosure_keys(self.disclosure, key),
            None => self.disclosure,
        };
        let a11y_label = self.a11y_label.unwrap_or(self.title);
        let (trigger, content) = disclosure
            .label(a11y_label)
            .disabled(!enabled)
            .trigger(trigger_el)
            .content_with(|| col().w_full().children(self.content))
            .build_parts();
        let header = if has_header_row {
            build_header_row(
                trigger,
                self.inline_trailing,
                outer_arrow,
                self.trailing,
                HeaderRowSpec {
                    height: m.height,
                    gap: m.gap,
                    grow_header: self.grow_header,
                    header_radius,
                    apply_radius,
                    header_fill: self.header_fill,
                },
            )
        } else {
            trigger
        };
        (header, content)
    }

    pub fn build(self, k: &Kit) -> El {
        let root_key = self.key.clone();
        let root_fill = self.fill;
        let root_radius = self.radius.unwrap_or_else(|| k.radius_md());
        let (header, content) = self.build_parts(k);
        let mut root = col().role("group").w_full().radius(root_radius).child(header);
        if let Some(key) = root_key {
            root = root.key(key);
        }
        if let Some(fill) = root_fill {
            root = root.fill(fill);
        }
        if let Some(content) = content {
            root = root.child(content);
        }
        root
    }
}

#[cfg(test)]
#[path = "collapsible_tests.rs"]
mod tests;