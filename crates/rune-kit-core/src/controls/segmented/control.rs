//! Builds a [`SegmentedControl`]'s segment row, sliding indicator, and accessible items.

use rune::{Color, El, el, icon, row, text};

use super::super::actions::{compose_help_with_shortcut, format_shortcut};
use super::{ResolvedWidth, SegmentGlyph, SegmentedControl};
use crate::{Acts, FocusRingMetrics, Kit, SegmentedLook, State, headless};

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

impl SegmentedControl {
    pub(super) fn control(self, k: &Kit, look: &SegmentedLook) -> El {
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
        let indicator = |sel: usize| {
            let seg_extra = self.segments.get(sel);
            let (ind_fill, ind_bw, ind_bc) = resolve_active_surface(
                look,
                seg_extra.and_then(|s| s.active_fill),
                seg_extra.and_then(|s| s.active_border),
            );
            surface_ring(
                el().key("indicator")
                    .h(inner_h)
                    .radius(inner_r)
                    .fill(ind_fill)
                    .token_motion(k.motion.control)
                    .a11y_hidden(),
                ind_bw,
                ind_bc,
                look.flat,
            )
        };
        match (self.selected, rw) {
            (Some(sel), ResolvedWidth::Points(w)) if !uses_grid && sel < count => {
                let (x, seg) = match &sized {
                    Some(ws) if sel < ws.len() => (inset + ws[..sel].iter().sum::<f32>() + gap * sel as f32, ws[sel]),
                    _ => {
                        let seg = ((w - 2.0 * inset - gap * (n - 1) as f32) / n as f32).max(0.0);
                        (inset + (seg + gap) * sel as f32, seg)
                    }
                };
                root = root.child(indicator(sel).w(seg).absolute(x, inset));
            }
            // The indicator shares the selected segment's cell and slides between cells.
            (Some(sel), _) if uses_grid && sel < count => {
                root = root.child(indicator(sel).grid_cell(sel));
            }
            _ => {}
        }
        let focus_ring = k.focus_ring_metrics_or(FocusRingMetrics::inset(2.0));
        let mut seg_items = Vec::with_capacity(count);
        let mut extras = self.segments.into_iter();
        for (i, mut l) in self.labels.into_iter().enumerate() {
            let extra = extras.next().unwrap_or_default();
            let st = self.states.get(i).copied().unwrap_or_default();
            let disabled = st == State::Disabled;
            let aria_disabled = !disabled && (self.aria_disabled || extra.aria_disabled);
            let visual_disabled = disabled || aria_disabled;
            let on = self.selected == Some(i);
            let active_ink = extra.active_ink.unwrap_or(look.active_ink);
            let ink = if on {
                active_ink
            } else if st == State::Hover && !visual_disabled {
                look.active_ink
            } else {
                look.inactive_ink
            };
            // An unselected segment lights under the pointer on the first frame and fades as it
            // leaves (the runtime's default hover motion); the selected one already reads raised.
            let hovers = st == State::Rest && !on && !aria_disabled && self.pick.is_some();
            let has_label = !l.trim().is_empty();
            // Hide text only when the segment actually has an icon, so icon_only(true) never
            // produces blank segments if an icon is missing.
            let hide_label = self.icon_only && extra.glyph.is_some();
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

            let seg_key = extra.key.unwrap_or_else(|| format!("segment{i}"));
            let mut seg = row()
                .key(seg_key.as_str())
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
            match extra.glyph {
                Some(SegmentGlyph::Icon(ic)) => {
                    let mut glyph = icon(ic, r.icon_size).key("icon").color(ink).a11y_hidden();
                    if hovers {
                        glyph = glyph.group_color(look.active_ink);
                    }
                    seg = seg.child(glyph);
                }
                Some(SegmentGlyph::El(el)) => {
                    seg = seg.child(
                        row().key("icon").size(r.icon_size, r.icon_size).center().a11y_hidden().child(el.a11y_hidden()),
                    );
                }
                Some(SegmentGlyph::ElWith(mut f)) => {
                    let mut slot = row().key("icon").size(r.icon_size, r.icon_size).center().a11y_hidden();
                    if hovers && ink != look.active_ink {
                        seg = seg.hover_group_pointer();
                        let pin_layer = |key, from, to, child: El| {
                            row().key(key).pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).center().group_opacity(from, to).a11y_hidden().child(child.a11y_hidden())
                        };
                        slot = slot
                            .child(pin_layer("glyph-rest", 1.0, 0.0, f(ink)))
                            .child(pin_layer("glyph-hover", 0.0, 1.0, f(look.active_ink)));
                    } else {
                        slot = slot.child(f(ink).a11y_hidden());
                    }
                    seg = seg.child(slot);
                }
                None => {}
            }
            if !hide_label && !l.is_empty() {
                let mut label = text(l).key("label").font(font).color(ink).truncate().a11y_hidden();
                if hovers {
                    label = label.group_color(look.active_ink);
                }
                seg = seg.child(label);
            }
            if let Some(trailing) = extra.trailing {
                seg = seg.child(trailing);
            }
            let mut seg = k.focus_ring_state(seg, focus_ring.width, focus_ring.offset, st == State::Focus);
            if uses_grid {
                seg = seg.grid_cell(i);
            }
            if rw == ResolvedWidth::Fill && on {
                let (fill, bw, bc) = resolve_active_surface(look, extra.active_fill, extra.active_border);
                seg = surface_ring(seg.fill(fill), bw, bc, look.flat);
            }
            seg = k.disabled_dim_alpha(seg, visual_disabled, 0.45);
            if st == State::Hover && !on && !aria_disabled {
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
                .aria_disabled(aria_disabled)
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
            .aria_disabled(self.aria_disabled)
            .container(root)
            .items(seg_items);
        if self.as_tabs {
            segmented = segmented.as_tabs();
        }
        if !self.focus_follows {
            segmented = segmented.no_focus_follows();
        }
        if let Some(l) = group_label {
            segmented = segmented.label(l);
        }
        segmented.build()
    }
}

pub(super) fn groove(e: El, k: &Kit, look: &SegmentedLook) -> El {
    let e = e.radius(k.segmented_metrics().radius).fill(look.track_fill);
    surface_ring(e, look.track_border_width, look.track_border_color, look.flat)
}
