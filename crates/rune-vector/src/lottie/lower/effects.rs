//! Lowering for Bodymovin layer effects (`ef`) supported without custom pixel shaders:
//! Fill (`ty: 21`), Drop Shadow (`ty: 25`), Set Matte (`ty: 28`), Gaussian Blur (`ty: 29`),
//! and Transform (`ty: 35`).

use std::f32::consts::PI;

use rune_core::color::Color;
use rune_json::Value;

use crate::lottie::anim::{
    LowerCtx, TimeMap, parse_color_track, parse_scalar_track, parse_vec2_track,
};
use crate::lottie::limits::{LottieError, LottieWarningKind};
use crate::lottie::parse::{JsonObj, field_array, field_i64, field_str, obj_get};
use crate::scene::ext::{LayerEffect, LottieTransform};
use crate::track::Track;
use crate::track::eval::pair_vec2_track;

#[derive(Default)]
pub(super) struct ParsedEffects {
    pub(super) effects: Vec<LayerEffect>,
    /// `(source_layer_ind, inverted)` pairs from Set Matte (`ty: 28`).
    pub(super) set_mattes: Vec<(i64, bool)>,
    /// Extra local transforms + opacity multipliers from Transform (`ty: 35`).
    pub(super) transforms: Vec<(LottieTransform, Track<f32>)>,
}

fn param_val<'a>(params: &'a [Value], idx: usize, mn: &str) -> Option<&'a Value> {
    if !mn.is_empty() {
        for p in params {
            if let Some(obj) = p.as_object()
                && field_str(obj, "mn") == Some(mn)
            {
                return obj_get(obj, "v");
            }
        }
    }
    params.get(idx).and_then(Value::as_object).and_then(|o| obj_get(o, "v"))
}

fn param_i64(params: &[Value], idx: usize, mn: &str) -> Option<i64> {
    let v = param_val(params, idx, mn)?;
    if let Some(obj) = v.as_object() {
        return field_i64(obj, "k");
    }
    v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))
}

pub(super) fn parse_layer_effects(
    layer: &JsonObj,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<ParsedEffects, LottieError> {
    let mut out = ParsedEffects::default();
    let Some(efs) = field_array(layer, "ef") else {
        return Ok(out);
    };
    ctx.count_walk_steps(efs.len())?;
    let deg = PI / 180.0;
    for ev in efs {
        let Some(ef) = ev.as_object() else { continue };
        if field_i64(ef, "en") == Some(0) {
            continue;
        }
        let ty = field_i64(ef, "ty").unwrap_or(-1);
        let params = field_array(ef, "ef").unwrap_or(&[]);
        ctx.count_walk_steps(params.len())?;
        match ty {
            // Fill (ADBE Fill): matches lottie-web SVGFillFilter (RGB replaced, alpha *= opacity).
            21 => {
                let color = parse_color_track(param_val(params, 2, "ADBE Fill-0002"), Color::WHITE, time, ctx)?;
                // Bodymovin exports ADBE Fill-0005 opacity in 0..=1.
                let opacity = parse_scalar_track(param_val(params, 6, "ADBE Fill-0005"), 1.0, 1.0, time, ctx)?;
                out.effects.push(LayerEffect::Fill { color, opacity });
            }
            // Drop Shadow (ADBE Drop Shadow)
            25 => {
                let color = parse_color_track(param_val(params, 0, "ADBE Drop Shadow-0001"), Color::BLACK, time, ctx)?;
                let opacity = parse_scalar_track(param_val(params, 1, "ADBE Drop Shadow-0002"), 255.0, 1.0 / 255.0, time, ctx)?;
                let direction = parse_scalar_track(param_val(params, 2, "ADBE Drop Shadow-0003"), 135.0, deg, time, ctx)?;
                let distance = parse_scalar_track(param_val(params, 3, "ADBE Drop Shadow-0004"), 5.0, 1.0, time, ctx)?;
                let softness = parse_scalar_track(param_val(params, 4, "ADBE Drop Shadow-0005"), 0.0, 1.0, time, ctx)?;
                let shadow_only = param_i64(params, 5, "ADBE Drop Shadow-0006").unwrap_or(0) != 0;
                out.effects.push(LayerEffect::DropShadow {
                    color,
                    opacity,
                    direction,
                    distance,
                    softness,
                    shadow_only,
                });
            }
            // Set Matte (ADBE Set Matte3)
            28 => {
                let src_ind = param_i64(params, 0, "ADBE Set Matte3-0001").unwrap_or(0);
                let inv = param_i64(params, 2, "ADBE Set Matte3-0003").unwrap_or(0) != 0;
                if src_ind > 0 {
                    out.set_mattes.push((src_ind, inv));
                }
            }
            // Gaussian Blur (ADBE Gaussian Blur 2): lottie-web uses stdDeviation = v * 0.3.
            29 => {
                let sigma = parse_scalar_track(param_val(params, 0, "ADBE Gaussian Blur 2-0001"), 0.0, 0.3, time, ctx)?;
                out.effects.push(LayerEffect::Blur { sigma });
            }
            // Transform (ADBE Geometry2)
            35 => {
                let anchor = parse_vec2_track(param_val(params, 0, "ADBE Geometry2-0001"), [0.0, 0.0], 1.0, time, ctx)?;
                let position = parse_vec2_track(param_val(params, 1, "ADBE Geometry2-0002"), [0.0, 0.0], 1.0, time, ctx)?;
                let uniform = param_i64(params, 2, "ADBE Geometry2-0008").unwrap_or(1) != 0;
                let sh = parse_scalar_track(param_val(params, 3, "ADBE Geometry2-0003"), 100.0, 0.01, time, ctx)?;
                let sw = if uniform {
                    sh.clone()
                } else {
                    parse_scalar_track(param_val(params, 4, "ADBE Geometry2-0004"), 100.0, 0.01, time, ctx)?
                };
                let scale = if sw.is_constant() && sh.is_constant() {
                    Track::constant([sw.sample(0.0), sh.sample(0.0)])
                } else {
                    pair_vec2_track(sw, sh)
                };
                let skew = parse_scalar_track(param_val(params, 5, "ADBE Geometry2-0005"), 0.0, deg, time, ctx)?;
                let skew_axis = parse_scalar_track(param_val(params, 6, "ADBE Geometry2-0006"), 0.0, deg, time, ctx)?;
                let rz = parse_scalar_track(param_val(params, 7, "ADBE Geometry2-0007"), 0.0, deg, time, ctx)?;
                let opacity = parse_scalar_track(param_val(params, 8, "ADBE Geometry2-0009"), 100.0, 0.01, time, ctx)?;
                let lt = LottieTransform {
                    anchor,
                    anchor_z: Track::constant(0.0),
                    position,
                    position_z: Track::constant(0.0),
                    position_spatial: None,
                    scale,
                    scale_z: Track::constant(1.0),
                    rx: Track::constant(0.0),
                    ry: Track::constant(0.0),
                    rz,
                    or_x: Track::constant(0.0),
                    or_y: Track::constant(0.0),
                    or_z: Track::constant(0.0),
                    skew,
                    skew_axis,
                    is_3d: false,
                    auto_orient: false,
                };
                out.transforms.push((lt, opacity));
            }
            _ => {
                ctx.warn(
                    LottieWarningKind::UnsupportedEffect,
                    "unsupported layer effect ignored (supported: fill, drop shadow, set matte, blur, transform)",
                );
            }
        }
    }
    Ok(out)
}