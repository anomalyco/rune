//! Opt-in WCAG 1.4.3 text contrast check (`A11yAuditRule::LowTextContrast`) over solid composited
//! ancestor fills, skipping subtrees over images, shaders, gradients, materials, or translucent
//! backdrops without an opaque solid fill.

use rune_a11y::Role;

use crate::color::Color;
use crate::runtime::Node;

use super::super::node::role as node_role;
use super::super::{roles, text};
use super::{A11yAuditRule, AuditCx};

impl AuditCx<'_> {
    #[doc(hidden)] pub fn audit_text_contrast(&mut self) {
        let view = self.view;
        if view.is_empty() {
            return;
        }
        let slot_cap = view.slot_cap();
        // Per-node inherited paint state: `(bg, unresolvable, effective_opacity, hidden)`.
        let mut states: Vec<(Option<Color>, bool, f32, bool)> =
            vec![(None, false, 1.0, false); slot_cap];
        crate::a11y::for_each_preorder_all(view, |i| {
            let n = view.node(i);
            let (parent_bg, parent_unres, parent_op, parent_hidden) = match n.parent() {
                Some(p) => states[p],
                None => (None, false, 1.0, false),
            };
            let hidden = parent_hidden
                || n.is_moved_stub()
                || n.hidden()
                || n.a11y.hidden
                || n.vis.opacity <= 0.01
                || view.is_exiting(n.id)
                || !view.scene_contains(n.id);
            let eff_op = (parent_op * n.vis.opacity.clamp(0.0, 1.0)).clamp(0.0, 1.0);
            let (bg, unres) = advance_backdrop(n, parent_bg, parent_unres, eff_op);
            states[i] = (bg, unres, eff_op, hidden);

            if hidden
                || unres
                || n.inert()
                || view.node_disabled(i)
                || (self.modal_active && !view.modal_member(i))
            {
                return;
            }
            let Some(bg_color) = bg.filter(|c| c.a >= 0.995) else { return };
            let Some(spec) = n.text_spec().filter(|_| n.input.is_none()) else { return };
            if spec.redacted || spec.has_text_gradient() || text::spoken_text(spec).trim().is_empty() {
                return;
            }
            let fg_alpha = (spec.color.a * eff_op).clamp(0.0, 1.0);
            let composited_fg = over(spec.color.alpha(fg_alpha), bg_color);
            let ratio = contrast_ratio(composited_fg, bg_color);
            let large = spec.style.size >= 18.0
                || (spec.style.size >= 14.0 && spec.style.weight >= 700.0);
            let threshold = if large {
                self.options.min_large_text_contrast
            } else {
                self.options.min_text_contrast
            };
            if ratio < threshold {
                let role_name = roles::name(node_role(view, i).unwrap_or(Role::Label));
                self.push_issue(
                    n.key.as_deref().map(str::to_owned),
                    role_name,
                    A11yAuditRule::LowTextContrast,
                    format!("text contrast {ratio:.2}:1 is below {threshold:.1}:1"),
                    view.node_is_secure(i),
                );
            }
        });
    }
}

fn advance_backdrop(
    n: &Node,
    parent_bg: Option<Color>,
    parent_unres: bool,
    eff_op: f32,
) -> (Option<Color>, bool) {
    let complex_bg = n.has_material()
        || !matches!(n.vis_flags.blend(), crate::render::Blend::SourceOver)
        || n.vis.blend_mode() != crate::blend_mode::BlendMode::Normal
        || n.vis.cold.get().is_some_and(|v| {
            v.pixels.is_some()
                || v.has_surface()
                || v.web_image.is_some()
                || v.shader.is_some()
                || v.effect.is_some()
                || v.gradient.is_some()
                || v.radial.is_some()
                || v.shape.is_some()
                || v.shape_builder.is_some()
                || v.backdrop_blur > 0.0
                || v.color_matrix.is_some()
        });
    if complex_bg {
        return (None, true);
    }
    let fill_a = (n.vis.fill.a * eff_op).clamp(0.0, 1.0);
    if fill_a <= 1e-4 {
        return (parent_bg, parent_unres);
    }
    let fill = n.vis.fill.alpha(fill_a);
    if fill_a >= 0.995 {
        return (Some(fill), false);
    }
    if parent_unres {
        return (None, true);
    }
    match parent_bg {
        Some(bg) if bg.a >= 0.995 => (Some(over(fill, bg)), false),
        _ => (None, true),
    }
}

#[inline]
fn over(fg: Color, bg: Color) -> Color {
    let a = fg.a.clamp(0.0, 1.0);
    let inv = 1.0 - a;
    let out_a = a + bg.a * inv;
    if out_a <= 1e-6 {
        return Color::TRANSPARENT;
    }
    Color {
        r: (fg.r * a + bg.r * bg.a * inv) / out_a,
        g: (fg.g * a + bg.g * bg.a * inv) / out_a,
        b: (fg.b * a + bg.b * bg.a * inv) / out_a,
        a: out_a,
    }
}

#[inline]
fn relative_luminance(c: Color) -> f32 {
    0.2126 * c.r.clamp(0.0, 1.0) + 0.7152 * c.g.clamp(0.0, 1.0) + 0.0722 * c.b.clamp(0.0, 1.0)
}

#[inline]
fn contrast_ratio(fg: Color, bg: Color) -> f32 {
    let l1 = relative_luminance(fg);
    let l2 = relative_luminance(bg);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}
