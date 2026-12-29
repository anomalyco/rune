//! Builds a [`SegmentedControl`]'s segment row, sliding indicator, and accessible items.

use rune::{Color, El, el, icon, row, text};

use super::super::actions::{compose_help_with_shortcut, format_shortcut};
use super::{Resolved, ResolvedWidth, Segment, SegmentGlyph, SegmentedControl};
use crate::{Acts, FocusRingMetrics, Kit, SegmentedLook, State, headless};

#[inline(never)]
fn surface_ring(e: El, width: f32, color: Color, flat: bool) -> El {
    if width > 0.0 && color.a > 0.0 {
        if flat {
            e.border(width, color)
        } else {
            e.box_shadow(rune::Shadow { spread: width, color, ..Default::default() })
        }
    } else {
        e
    }
}

fn resolve_active_surface(
    look: &SegmentedLook,
    active_fill: Option<Color>,
    active_border: Option<Color>,
) -> (Color, f32, Color) {
    let fill = active_fill.unwrap_or(look.indicator_fill);
    let (bw, bc) = match active_border {
        Some(color) => {
            let w = if look.indicator_border_width > 0.0 {
                look.indicator_border_width
            } else if look.flat {
                1.0
            } else {
                0.5
            };
            (w, color)
        }
        None => (look.indicator_border_width, look.indicator_border_color),
    };
    (fill, bw, bc)
}

struct IndicatorSpec {
    sel: usize,
    rw: ResolvedWidth,
    inner_h: f32,
    inner_r: f32,
    inset: f32,
    gap: f32,
    count: usize,
    uses_grid: bool,
}

struct SegmentCtx<'a> {
    k: &'a Kit,
    look: &'a SegmentedLook,
    r: &'a Resolved,
    rw: ResolvedWidth,
    inner_h: f32,
    inner_r: f32,
    uses_grid: bool,
    icon_only: bool,
    aria_disabled: bool,
    selected: Option<usize>,
    focus_ring: FocusRingMetrics,
    pick: Option<&'a (dyn Fn(usize, &mut Acts) + 'static)>,
}

struct SegmentMeta {
    tip: Option<String>,
    desc: Option<String>,
    shortcut: Option<String>,
    a11y_name: String,
}

#[inline(never)]
fn build_root(height: f32, inset: f32, gap: f32, count: usize, rw: ResolvedWidth, uses_grid: bool) -> El {
    let n = count.max(1);
    let root = row().h(height).center_y().padding(inset).gap(gap);
    match rw {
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
    }
}

#[inline(never)]
fn paint_pill(
    e: El,
    k: &Kit,
    look: &SegmentedLook,
    active_fill: Option<Color>,
    active_border: Option<Color>,
) -> El {
    let (fill, bw, bc) = resolve_active_surface(look, active_fill, active_border);
    let e = surface_ring(e.fill(fill), bw, bc, look.flat);
    if look.indicator_elevated {
        k.elevate(e, &k.elevation.elements)
    } else {
        e
    }
}

#[inline(never)]
fn build_indicator(k: &Kit, look: &SegmentedLook, seg_extra: Option<&Segment>, inner_h: f32, inner_r: f32) -> El {
    paint_pill(
        el().key("indicator").h(inner_h).radius(inner_r).token_motion(k.motion.control).a11y_hidden(),
        k,
        look,
        seg_extra.and_then(|s| s.active_fill),
        seg_extra.and_then(|s| s.active_border),
    )
}

#[inline(never)]
fn attach_indicator(
    root: El,
    sized: Option<&[f32]>,
    seg_extra: Option<&Segment>,
    spec: IndicatorSpec,
    k: &Kit,
    look: &SegmentedLook,
) -> El {
    let indicator = build_indicator(k, look, seg_extra, spec.inner_h, spec.inner_r);
    if !spec.uses_grid && let ResolvedWidth::Points(w) = spec.rw {
        let n = spec.count.max(1);
        let (x, seg) = match sized {
            Some(ws) if spec.sel < ws.len() => {
                (spec.inset + ws[..spec.sel].iter().sum::<f32>() + spec.gap * spec.sel as f32, ws[spec.sel])
            }
            _ => {
                let seg = ((w - 2.0 * spec.inset - spec.gap * (n - 1) as f32) / n as f32).max(0.0);
                (spec.inset + (seg + spec.gap) * spec.sel as f32, seg)
            }
        };
        return root.child(indicator.w(seg).absolute(x, spec.inset));
    }
    // The indicator shares the selected segment's cell and slides between cells.
    root.child(indicator.grid_cell(spec.sel))
}

#[cold]
#[inline(never)]
fn resolve_segment_meta(label: &mut String, extra: &mut Segment, hide_label: bool) -> SegmentMeta {
    let has_label = !label.trim().is_empty();
    let help_text = extra.help.as_deref().filter(|h| !h.is_empty());
    // In icon-only mode, each item's label doubles as its default hover tooltip unless
    // the caller explicitly set `.help(i, ...)` (including `""` to suppress it).
    let effective_help = if hide_label && extra.help.is_none() && has_label {
        Some(label.as_str())
    } else {
        help_text
    };
    let shortcut_raw = extra.shortcut.as_deref().filter(|s| !s.trim().is_empty());
    let formatted_sc = shortcut_raw.map(format_shortcut).filter(|s| !s.is_empty());
    let has_shortcut = formatted_sc.is_some();
    let tip = compose_help_with_shortcut(effective_help, has_label.then_some(label.as_str()), formatted_sc);
    let desc = if let Some(desc) = extra.description.take() {
        Some(desc)
    } else if let Some(h) = effective_help {
        if has_label && h.trim() != label.trim() {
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
    let shortcut = shortcut_raw.map(str::to_owned);
    let a11y_name = if !has_label {
        help_text.unwrap_or("").to_owned()
    } else if hide_label {
        std::mem::take(label)
    } else {
        label.clone()
    };
    SegmentMeta { tip, desc, shortcut, a11y_name }
}

#[cold]
#[inline(never)]
fn attach_el_with_glyph(
    mut seg: El,
    f: &mut dyn FnMut(Color) -> El,
    icon_size: f32,
    ink: Color,
    active_ink: Color,
    hovers: bool,
) -> El {
    let mut slot = row().key("icon").size(icon_size, icon_size).center().a11y_hidden();
    if hovers && ink != active_ink {
        seg = seg.hover_group_pointer();
        let pin_layer = |key, from, to, child: El| {
            row()
                .key(key)
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .center()
                .group_opacity(from, to)
                .a11y_hidden()
                .child(child.a11y_hidden())
        };
        slot = slot
            .child(pin_layer("glyph-rest", 1.0, 0.0, f(ink)))
            .child(pin_layer("glyph-hover", 0.0, 1.0, f(active_ink)));
    } else {
        slot = slot.child(f(ink).a11y_hidden());
    }
    seg.child(slot)
}

#[inline(never)]
fn attach_glyph(
    seg: El,
    glyph: SegmentGlyph,
    icon_size: f32,
    ink: Color,
    active_ink: Color,
    hovers: bool,
) -> El {
    match glyph {
        SegmentGlyph::Icon(ic) => {
            let mut glyph = icon(ic, icon_size).key("icon").color(ink).a11y_hidden();
            if hovers {
                glyph = glyph.group_color(active_ink);
            }
            seg.child(glyph)
        }
        SegmentGlyph::El(el) => {
            seg.child(row().key("icon").size(icon_size, icon_size).center().a11y_hidden().child(el.a11y_hidden()))
        }
        SegmentGlyph::ElWith(mut f) => attach_el_with_glyph(seg, f.as_mut(), icon_size, ink, active_ink, hovers),
    }
}

#[cold]
#[inline(never)]
fn apply_fill_active(
    k: &Kit,
    seg: El,
    look: &SegmentedLook,
    active_fill: Option<Color>,
    active_border: Option<Color>,
) -> El {
    paint_pill(seg, k, look, active_fill, active_border)
}

#[cold]
#[inline(never)]
fn apply_disabled_or_hover(
    k: &Kit,
    mut seg: El,
    look: &SegmentedLook,
    visual_disabled: bool,
    forced_hover: bool,
) -> El {
    seg = k.disabled_dim_alpha(seg, visual_disabled, 0.45);
    if forced_hover {
        seg = seg.fill(look.hover_fill);
    }
    seg
}

#[cold]
#[inline(never)]
fn apply_item_a11y(
    mut item: headless::SegmentedItem,
    desc: Option<String>,
    shortcut: Option<String>,
    controls: Option<String>,
) -> headless::SegmentedItem {
    if let Some(desc) = desc {
        item = item.description(desc);
    }
    if let Some(sc) = shortcut {
        item = item.shortcut(sc);
    }
    if let Some(ctrl) = controls {
        item = item.controls(ctrl);
    }
    item
}

#[inline(never)]
fn build_segment(
    ctx: &SegmentCtx<'_>,
    i: usize,
    mut l: String,
    mut extra: Segment,
    st: State,
    fixed_w: Option<f32>,
) -> headless::SegmentedItem {
    let disabled = st == State::Disabled;
    let aria_disabled = !disabled && (ctx.aria_disabled || extra.aria_disabled);
    let visual_disabled = disabled || aria_disabled;
    let on = ctx.selected == Some(i);
    let active_ink = extra.active_ink.unwrap_or(ctx.look.active_ink);
    let ink = if on {
        active_ink
    } else if st == State::Hover && !visual_disabled {
        ctx.look.active_ink
    } else {
        ctx.look.inactive_ink
    };
    // An unselected segment lights under the pointer on the first frame and fades as it
    // leaves (the runtime's default hover motion); the selected one already reads raised.
    let hovers = st == State::Rest && !on && !aria_disabled && ctx.pick.is_some();
    // Hide text only when the segment actually has an icon, so icon_only(true) never
    // produces blank segments if an icon is missing.
    let hide_label = ctx.icon_only && extra.glyph.is_some();
    let meta = if !hide_label && extra.help.is_none() && extra.shortcut.is_none() && extra.description.is_none() {
        let a11y_name = if l.trim().is_empty() { String::new() } else { l.clone() };
        SegmentMeta { tip: None, desc: None, shortcut: None, a11y_name }
    } else {
        resolve_segment_meta(&mut l, &mut extra, hide_label)
    };
    let seg_pad_x = if hide_label {
        match ctx.rw {
            ResolvedWidth::Fit if extra.trailing.is_some() => ((ctx.inner_h - ctx.r.icon_size) * 0.5).max(4.0),
            _ => 0.0,
        }
    } else {
        ctx.r.padding_x
    };

    let seg_key = extra.key.unwrap_or_else(|| format!("segment{i}"));
    let mut seg = row()
        .key(seg_key.as_str())
        .shrink()
        .h(ctx.inner_h)
        .px(seg_pad_x)
        .gap(6.0)
        .center()
        .radius(ctx.inner_r);
    seg = match (fixed_w, ctx.rw) {
        (Some(w), _) => seg.w(w),
        (None, ResolvedWidth::Segment(seg_w)) => seg.w(seg_w),
        (None, ResolvedWidth::Fit) if hide_label => seg.min_w(ctx.inner_h).grow(1.0),
        _ => seg.grow(1.0),
    };
    if let Some(t) = meta.tip {
        seg = seg.help(t);
    }
    if let Some(glyph) = extra.glyph {
        seg = attach_glyph(seg, glyph, ctx.r.icon_size, ink, ctx.look.active_ink, hovers);
    }
    if !hide_label && !l.is_empty() {
        let mut label = text(l).key("label").font(ctx.r.font).color(ink).truncate().a11y_hidden();
        if hovers {
            label = label.group_color(ctx.look.active_ink);
        }
        seg = seg.child(label);
    }
    if let Some(trailing) = extra.trailing {
        seg = seg.child(trailing);
    }
    let mut seg = ctx.k.focus_ring_state(seg, ctx.focus_ring.width, ctx.focus_ring.offset, st == State::Focus);
    if ctx.uses_grid {
        seg = seg.grid_cell(i);
    }
    if ctx.rw == ResolvedWidth::Fill && on {
        seg = apply_fill_active(ctx.k, seg, ctx.look, extra.active_fill, extra.active_border);
    }
    let forced_hover = st == State::Hover && !on && !aria_disabled;
    if visual_disabled || forced_hover {
        seg = apply_disabled_or_hover(ctx.k, seg, ctx.look, visual_disabled, forced_hover);
    }
    if hovers {
        seg = ctx.k.interactive_with(seg, ctx.look.hover_fill, ctx.k.c.pressed);
    }

    let mut acts = Acts::new();
    if let Some(p) = ctx.pick {
        p(i, &mut acts);
    }
    let mut item = headless::SegmentedItem::new(seg_key, meta.a11y_name)
        .disabled(disabled)
        .aria_disabled(aria_disabled)
        .visual(seg)
        .with_acts(acts);
    if meta.desc.is_some() || meta.shortcut.is_some() || extra.controls.is_some() {
        item = apply_item_a11y(item, meta.desc, meta.shortcut, extra.controls);
    }
    item
}

impl SegmentedControl {
    /// Extra vertical clip headroom (in points) a scrolling viewport needs above and below the
    /// groove so the active indicator's outer ring, elevation shadow, and any outset focus ring
    /// stay visible without changing the groove's own height.
    pub(super) fn scroll_cross_bleed(&self, k: &Kit, look: &SegmentedLook, inset: f32) -> f32 {
        let mut outset = 0.0_f32;
        if !look.flat {
            let (_, bw, bc) = resolve_active_surface(look, None, None);
            if bc.a > 0.0 {
                outset = outset.max(bw);
            }
            for seg in &self.segments {
                if seg.active_border.is_some() {
                    let (_, bw, bc) = resolve_active_surface(look, None, seg.active_border);
                    if bc.a > 0.0 {
                        outset = outset.max(bw);
                    }
                }
            }
        }
        if look.indicator_elevated {
            for s in k.shadow_layers(&k.elevation.elements) {
                if !s.inset && s.color.a > 0.0 {
                    let reach = s.y.abs() + s.spread.max(0.0) + s.blur.max(0.0) * 1.5;
                    if reach.is_finite() {
                        outset = outset.max(reach);
                    }
                }
            }
        }
        let focus = k.focus_ring_metrics_or(FocusRingMetrics::inset(2.0));
        let focus_outset = (focus.width + focus.offset).max(0.0);
        if focus_outset.is_finite() {
            outset = outset.max(focus_outset);
        }
        let bleed = (outset - inset).max(0.0);
        if bleed > 0.0 && bleed.is_finite() {
            // Round up to a whole point so device-pixel snapping at 1x and fractional scales
            // cannot pull the viewport clip back onto a sub-point (e.g. 0.5 pt) ring edge.
            bleed.ceil()
        } else {
            0.0
        }
    }

    pub(super) fn control(self, k: &Kit, look: &SegmentedLook) -> El {
        let r = self.resolve(k);
        let rw = self.resolve_width(k, &r);
        let sized = match rw {
            ResolvedWidth::Points(w) => self.sized(k, &r, w),
            _ => None,
        };
        let (height, radius) = (r.height, r.radius);
        // Segments and the pill sit inside the groove `r.inset` leaves around them.
        let (inset, gap) = (r.inset, r.gap);
        let (inner_h, inner_r) = ((height - 2.0 * inset).max(0.0), (radius - inset).max(0.0));
        let count = self.labels.len();
        // Keep the existing flex-row + absolute-indicator path for non-icon-only fixed-point
        // controls so default `SegmentedControl::new` behaviour stays unchanged.
        let uses_grid = matches!(rw, ResolvedWidth::Fit | ResolvedWidth::Segment(_))
            || (matches!(rw, ResolvedWidth::Points(_)) && self.icon_only);
        let mut root = build_root(height, inset, gap, count, rw, uses_grid);
        if let Some(sel) = self.selected
            && sel < count
            && (uses_grid || matches!(rw, ResolvedWidth::Points(_)))
        {
            root = attach_indicator(
                root,
                sized.as_deref(),
                self.segments.get(sel),
                IndicatorSpec { sel, rw, inner_h, inner_r, inset, gap, count, uses_grid },
                k,
                look,
            );
        }
        let ctx = SegmentCtx {
            k,
            look,
            r: &r,
            rw,
            inner_h,
            inner_r,
            uses_grid,
            icon_only: self.icon_only,
            aria_disabled: self.aria_disabled,
            selected: self.selected,
            focus_ring: k.focus_ring_metrics_or(FocusRingMetrics::inset(2.0)),
            pick: self.pick.as_deref(),
        };
        let mut seg_items = Vec::with_capacity(count);
        let mut extras = self.segments.into_iter();
        for (i, l) in self.labels.into_iter().enumerate() {
            let extra = extras.next().unwrap_or_default();
            let st = self.states.get(i).copied().unwrap_or_default();
            let fixed_w = sized.as_deref().map(|ws| ws[i]);
            seg_items.push(build_segment(&ctx, i, l, extra, st, fixed_w));
        }

        let mut segmented = headless::Segmented::new("")
            .selected_opt(self.selected)
            .aria_disabled(self.aria_disabled)
            .container(root)
            .items(seg_items);
        if self.as_tabs {
            segmented = segmented.as_tabs();
        }
        if !self.focus_follows {
            segmented = segmented.no_focus_follows();
        }
        if let Some(l) = self.label {
            segmented = segmented.label(l);
        }
        segmented.build()
    }
}

pub(super) fn groove(e: El, k: &Kit, look: &SegmentedLook) -> El {
    let e = e.radius(k.segmented_metrics().radius).fill(look.track_fill);
    surface_ring(e, look.track_border_width, look.track_border_color, look.flat)
}
