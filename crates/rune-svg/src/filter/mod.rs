//! SVG `<filter>` execution engine supporting `sRGB` / `linearRGB` color interpolation.

pub(crate) mod blur;
pub(crate) mod ops;
pub(crate) mod parse;

use rune_core::HashMap as FxHashMap;
use zeno::Transform;

use crate::blit::pixmap::{BlendMode, Pixmap};
use crate::compile::defs::Units;
use crate::compile::shapes::tf_scale;
use crate::compile::{ColorInterp, FilterInput, FilterPlan, FilterPrimKind};
use crate::limits::{CompileBudget, SvgError};

/// Executes a compiled [`FilterPlan`] over `source_graphic` in place, returning the filtered pixmap.
pub(crate) fn apply_filter(
    source_graphic: &Pixmap,
    plan: &FilterPlan,
    layer_tf: Transform,
    vp: [f32; 2],
    current_color: [u8; 4],
    stroke_scale: f32,
    budget: &mut CompileBudget,
) -> Result<Pixmap, SvgError> {
    let w = source_graphic.width();
    let h = source_graphic.height();
    let src_alpha = ops::source_alpha(source_graphic);
    let mut named: FxHashMap<Box<str>, Pixmap> = FxHashMap::default();
    let mut last: Pixmap = source_graphic.clone();

    let (sx, sy) = tf_scale(crate::compile::shapes::concat_tf(layer_tf, plan.owner_ctm));
    let (unit_sx, unit_sy) = match (plan.primitive_units, plan.owner_bbox) {
        (Units::ObjectBoundingBox, Some(b)) => (sx * (b[2] - b[0]).max(0.0), sy * (b[3] - b[1]).max(0.0)),
        _ => (sx, sy),
    };

    let resolve_in = |inp: &FilterInput,
                      sg: &Pixmap,
                      sa: &Pixmap,
                      prev: &Pixmap,
                      map: &FxHashMap<Box<str>, Pixmap>|
     -> Pixmap {
        match inp {
            FilterInput::SourceGraphic => sg.clone(),
            FilterInput::SourceAlpha => sa.clone(),
            FilterInput::Previous => prev.clone(),
            FilterInput::Named(name) => map.get(name).cloned().unwrap_or_else(|| prev.clone()),
        }
    };

    for prim in &plan.prims {
        let to_space = |pm: Pixmap| -> Pixmap {
            if prim.interp == ColorInterp::LinearRgb {
                ops::srgb_to_linear_pixmap(&pm)
            } else {
                pm
            }
        };
        let from_space = |pm: Pixmap| -> Pixmap {
            if prim.interp == ColorInterp::LinearRgb {
                ops::linear_to_srgb_pixmap(&pm)
            } else {
                pm
            }
        };

        let result_pm = match &prim.kind {
            FilterPrimKind::GaussianBlur { input, std_x, std_y } => {
                let inp = to_space(resolve_in(input, source_graphic, &src_alpha, &last, &named));
                from_space(blur::gaussian_blur(&inp, std_x * unit_sx, std_y * unit_sy))
            }
            FilterPrimKind::DropShadow {
                input,
                dx,
                dy,
                std_x,
                std_y,
                color,
            } => {
                let inp = resolve_in(input, source_graphic, &src_alpha, &last, &named);
                blur::drop_shadow(
                    &inp,
                    dx * unit_sx,
                    dy * unit_sy,
                    std_x * unit_sx,
                    std_y * unit_sy,
                    *color,
                )
            }
            FilterPrimKind::Offset { input, dx, dy } => {
                let inp = resolve_in(input, source_graphic, &src_alpha, &last, &named);
                ops::fe_offset(&inp, dx * unit_sx, dy * unit_sy)
            }
            FilterPrimKind::Flood { color } => {
                ops::fe_flood(w, h, *color).unwrap_or_else(|| source_graphic.clone())
            }
            FilterPrimKind::ColorMatrix { input, op } => {
                let inp = to_space(resolve_in(input, source_graphic, &src_alpha, &last, &named));
                from_space(ops::fe_color_matrix(&inp, op))
            }
            FilterPrimKind::Blend { in1, in2, mode } => {
                let a = to_space(resolve_in(in1, source_graphic, &src_alpha, &last, &named));
                let b = to_space(resolve_in(in2, source_graphic, &src_alpha, &last, &named));
                from_space(ops::fe_blend(&a, &b, *mode))
            }
            FilterPrimKind::Composite { in1, in2, op } => {
                let a = to_space(resolve_in(in1, source_graphic, &src_alpha, &last, &named));
                let b = to_space(resolve_in(in2, source_graphic, &src_alpha, &last, &named));
                from_space(ops::fe_composite(&a, &b, *op))
            }
            FilterPrimKind::Merge { inputs } => {
                let resolved: Vec<Pixmap> = inputs
                    .iter()
                    .map(|i| to_space(resolve_in(i, source_graphic, &src_alpha, &last, &named)))
                    .collect();
                let refs: Vec<&Pixmap> = resolved.iter().collect();
                let merged = ops::fe_merge(w, h, &refs).unwrap_or_else(|| source_graphic.clone());
                from_space(merged)
            }
            FilterPrimKind::Image { pixmap, cmds, .. } => {
                if let Some(pm) = pixmap {
                    let Some(mut out) = Pixmap::new(w, h) else {
                        return Ok(source_graphic.clone());
                    };
                    out.composite_pixmap(pm, 0, 0, 1.0, BlendMode::Normal);
                    out
                } else if !cmds.is_empty() {
                    crate::blit::render_commands_into_pixmap(
                        cmds,
                        w,
                        h,
                        layer_tf,
                        vp,
                        current_color,
                        stroke_scale,
                        budget,
                    )?
                } else {
                    Pixmap::new(w, h).unwrap_or_else(|| source_graphic.clone())
                }
            }
        };

        if let Some(ref name) = prim.result {
            named.insert(name.clone(), result_pm.clone());
        }
        last = result_pm;
    }

    Ok(last)
}