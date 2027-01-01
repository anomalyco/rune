//! Trim paths (`tm`), strokes (`st`/`gs`) with gradients and animated dashes, polystars (`sr`)
//! with roundness/animation, and exact track-composition helpers for Lottie shape items.

use std::f32::consts::PI;

use rune_core::color::Color;
use rune_shape::{DEFAULT_MITER_LIMIT, Gradient as ShapeGradient, LineCap, LineJoin, Path};

use crate::lottie::anim::{
    LowerCtx, TimeMap, parse_color_track, parse_scalar_track, parse_vec2_track, path_vertex_count,
};
use crate::lottie::compose::parse_gradient_track;
use crate::lottie::limits::LottieError;
use crate::lottie::parse::{JsonObj, field_array, field_f32, field_i64, field_str, obj_get};
use crate::scene::ext::{PolyStarSpec, TrimTracks, build_polystar_path};
use crate::style::VectorStroke;
use crate::track::Track;
use crate::track::eval::{
    min_max_track, rect_origin_track, translate_rotate_track, uniform_radii_track,
};
use crate::transform::Transform2D;

use super::{AreaCache, ShapeGeom};

const MAX_DASH_ARRAY_LEN: usize = 256;

#[derive(Clone)]
pub(in crate::lottie) struct TrimSpec {
    pub(super) start: Track<f32>,
    pub(super) end: Track<f32>,
    pub(super) offset: Track<f32>,
    /// `true` for `m: 1` (Simultaneously, default); `false` for `m: 2` (Individually / in turn).
    pub(super) simultaneous: bool,
}

impl TrimSpec {
    pub(super) fn to_tracks(&self) -> TrimTracks {
        TrimTracks {
            start: self.start.clone(),
            end: self.end.clone(),
            offset: self.offset.clone(),
            simultaneous: self.simultaneous,
        }
    }
}

#[derive(Clone)]
pub(super) struct ParsedStroke {
    pub(super) stroke: VectorStroke,
    pub(super) gradient: Option<Track<ShapeGradient>>,
    pub(super) dash_tracks: Vec<Track<f32>>,
    pub(super) trim_simultaneous: bool,
}

pub(super) fn parse_trim(
    item: &JsonObj,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<TrimSpec, LottieError> {
    let raw_s = parse_scalar_track(obj_get(item, "s"), 0.0, 0.01, time, ctx)?;
    let raw_e = parse_scalar_track(obj_get(item, "e"), 100.0, 0.01, time, ctx)?;
    let offset = parse_scalar_track(obj_get(item, "o"), 0.0, 1.0 / 360.0, time, ctx)?;
    let simultaneous = field_i64(item, "m").unwrap_or(1) != 2;

    if raw_s.is_constant() && raw_e.is_constant() {
        let (a, b) = (raw_s.sample(0.0), raw_e.sample(0.0));
        return Ok(TrimSpec {
            start: Track::constant(a.min(b)),
            end: Track::constant(a.max(b)),
            offset,
            simultaneous,
        });
    }
    // Always evaluate min/max at sample time when `start` can exceed `end`, preserving both
    // channels' exact easings and any mid-span crossings.
    let mut times = Vec::new();
    raw_s.collect_key_times(&mut times);
    raw_e.collect_key_times(&mut times);
    let may_swap = raw_s.sample(0.0) > raw_e.sample(0.0)
        || times.iter().any(|&t| raw_s.sample(t as f64) > raw_e.sample(t as f64));
    if !may_swap && !raw_s.is_eval() && !raw_e.is_eval() {
        // Still guard against different easings crossing strictly between keyframes.
        let s_lin = raw_s.iter_keys().all(|k| matches!(k.easing, crate::TrackEasing::Linear | crate::TrackEasing::Hold));
        let e_lin = raw_e.iter_keys().all(|k| matches!(k.easing, crate::TrackEasing::Linear | crate::TrackEasing::Hold));
        if s_lin && e_lin {
            return Ok(TrimSpec { start: raw_s, end: raw_e, offset, simultaneous });
        }
    }
    let start = min_max_track(raw_s.clone(), raw_e.clone(), false);
    let end = min_max_track(raw_s, raw_e, true);
    Ok(TrimSpec { start, end, offset, simultaneous })
}

pub(super) fn parse_stroke(
    item: &JsonObj,
    is_gradient: bool,
    trim: Option<&TrimSpec>,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<ParsedStroke, LottieError> {
    let (color, gradient) = if is_gradient {
        let g = parse_gradient_track(item, time, ctx)?;
        let fallback = Track::constant(g.sample(0.0).sample(0.5));
        (fallback, Some(g))
    } else {
        (parse_color_track(obj_get(item, "c"), Color::WHITE, time, ctx)?, None)
    };
    let width = parse_scalar_track(obj_get(item, "w"), 1.0, 1.0, time, ctx)?;
    let opacity = parse_scalar_track(obj_get(item, "o"), 100.0, 0.01, time, ctx)?;
    let cap = match field_i64(item, "lc").unwrap_or(2) {
        1 => LineCap::Butt,
        3 => LineCap::Square,
        _ => LineCap::Round,
    };
    let join = match field_i64(item, "lj").unwrap_or(2) {
        1 => LineJoin::Miter,
        3 => LineJoin::Bevel,
        _ => LineJoin::Round,
    };
    let miter = field_f32(item, "ml").unwrap_or(DEFAULT_MITER_LIMIT);

    let mut stroke = VectorStroke::new(color, width)
        .cap(cap)
        .join(join)
        .miter_limit(miter)
        .opacity(opacity);

    let mut anim_dashes: Vec<Track<f32>> = Vec::new();
    if let Some(dashes) = field_array(item, "d") {
        ctx.count_walk_steps(dashes.len())?;
        let mut dash_array = Vec::new();
        let mut dash_tracks = Vec::new();
        let mut any_anim = false;
        let mut dash_offset: Option<Track<f32>> = None;
        for dv in dashes {
            let Some(dobj) = dv.as_object() else { continue };
            match field_str(dobj, "n").unwrap_or("") {
                "o" => {
                    dash_offset = Some(parse_scalar_track(obj_get(dobj, "v"), 0.0, 1.0, time, ctx)?);
                }
                "d" | "g" => {
                    let v = parse_scalar_track(obj_get(dobj, "v"), 0.0, 1.0, time, ctx)?;
                    if dash_array.len() < MAX_DASH_ARRAY_LEN {
                        if !v.is_constant() {
                            any_anim = true;
                        }
                        dash_array.push(v.sample(0.0).max(0.0));
                        dash_tracks.push(v);
                    }
                }
                _ => {}
            }
        }
        if !dash_array.is_empty() {
            let dash_units = dash_array.len() / 16;
            if dash_units > 0 {
                ctx.count_keyframes(dash_units)?;
            }
            stroke = stroke.dash_array(dash_array);
            if let Some(off) = dash_offset {
                stroke = stroke.dash_offset(off);
            }
            if any_anim {
                anim_dashes = dash_tracks;
            }
        }
    }

    let mut trim_simultaneous = true;
    if let Some(tr) = trim {
        stroke = stroke
            .trim(tr.start.clone(), tr.end.clone())
            .trim_offset(tr.offset.clone());
        trim_simultaneous = tr.simultaneous;
    }
    Ok(ParsedStroke { stroke, gradient, dash_tracks: anim_dashes, trim_simultaneous })
}

pub(super) fn parse_polystar(
    item: &JsonObj,
    round_radius: Option<&Track<f32>>,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<(ShapeGeom, bool), LottieError> {
    let is_star = field_i64(item, "sy").unwrap_or(1) == 1;
    let pts_t = parse_scalar_track(obj_get(item, "pt"), 5.0, 1.0, time, ctx)?;
    let or_t = parse_scalar_track(obj_get(item, "or"), 20.0, 1.0, time, ctx)?;
    let ir_t = parse_scalar_track(obj_get(item, "ir"), 10.0, 1.0, time, ctx)?;
    let os_t = parse_scalar_track(obj_get(item, "os"), 0.0, 0.01, time, ctx)?;
    let is_t = parse_scalar_track(obj_get(item, "is"), 0.0, 0.01, time, ctx)?;
    let center = parse_vec2_track(obj_get(item, "p"), [0.0, 0.0], 1.0, time, ctx)?;
    let rotate = parse_scalar_track(obj_get(item, "r"), 0.0, PI / 180.0, time, ctx)?;
    let rev = field_i64(item, "d").unwrap_or(1) == 3;
    let rc_const = round_radius.is_none_or(Track::is_constant);
    let shape_const = pts_t.is_constant()
        && or_t.is_constant()
        && ir_t.is_constant()
        && os_t.is_constant()
        && is_t.is_constant()
        && rc_const;
    let sc = ctx.flatten_scale.clamp(1.0, 256.0);
    if shape_const {
        let rc = round_radius.map_or(0.0, |r| r.sample(0.0).max(0.0));
        let path = build_polystar_path(
            is_star,
            pts_t.sample(0.0),
            or_t.sample(0.0),
            ir_t.sample(0.0),
            os_t.sample(0.0),
            is_t.sample(0.0),
            rc,
            false,
            sc,
        );
        let vertices = path_vertex_count(&path);
        ctx.count_vertices(vertices)?;
        return Ok((
            ShapeGeom::PolyStar {
                path,
                center,
                rotate,
                anim: None,
                areas: AreaCache::default(),
                vertices,
            },
            rev,
        ));
    }
    let spec = PolyStarSpec {
        is_star,
        points: pts_t,
        outer_radius: or_t,
        inner_radius: ir_t,
        outer_round: os_t,
        inner_round: is_t,
        round_corners: round_radius.cloned(),
        reverse: rev,
        flatten_scale: sc,
    };
    let sample0 = spec.sample_path(0.0, sc);
    let vertices = path_vertex_count(&sample0).max(6);
    ctx.count_vertices(vertices)?;
    Ok((
        ShapeGeom::PolyStar {
            path: Path::new(),
            center,
            rotate,
            anim: Some(Box::new(spec)),
            areas: AreaCache::default(),
            vertices,
        },
        false,
    ))
}

pub(super) fn build_rect_origin_track(
    center: &Track<[f32; 2]>,
    size: &Track<[f32; 2]>,
) -> Track<[f32; 2]> {
    if center.is_constant() && size.is_constant() {
        let (c, s) = (center.sample(0.0), size.sample(0.0));
        return Track::constant([c[0] - s[0] * 0.5, c[1] - s[1] * 0.5]);
    }
    rect_origin_track(center.clone(), size.clone())
}

pub(super) fn build_uniform_radii_track(radius: &Track<f32>) -> Track<[f32; 4]> {
    if radius.is_constant() {
        return Track::constant([radius.sample(0.0).max(0.0); 4]);
    }
    uniform_radii_track(radius.clone())
}

pub(super) fn build_translate_rotate_track(
    center: &Track<[f32; 2]>,
    rotate: &Track<f32>,
) -> Track<Transform2D> {
    if center.is_constant() && rotate.is_constant() {
        return Track::constant(
            Transform2D::new()
                .translated(center.sample(0.0))
                .rotated(rotate.sample(0.0)),
        );
    }
    translate_rotate_track(center.clone(), rotate.clone())
}