//! Lower composition layers, parent chains, precomps, image layers, masks, effects, and
//! rendered-layer alpha track mattes into retained groups.

use std::collections::HashMap;
use std::sync::Arc;

use rune_core::color::Color;
use rune_core::fx::FxHashMap;
use rune_json::Value;
use rune_shape::{Area, FillRule, Path};

use crate::lottie::anim::{LowerCtx, TimeMap, parse_scalar_track};
use crate::lottie::compose::{
    estimate_lottie_max_scale, lottie_transform_to_track, needs_exact_lottie_xform,
    parse_lottie_transform,
};
use crate::lottie::dotlottie::LottieImageAsset;
use crate::lottie::limits::{LottieError, LottieWarningKind};
use crate::lottie::parse::{
    JsonObj, field_array, field_bool, field_f32, field_f64, field_i64, field_str, obj_get,
    parse_hex_color,
};
use crate::lottie::shapes::lower_shape_items;
use crate::scene::ext::{
    GroupExt, ImageLeaf, LayerMatte, LottieTransform, ShapeExt, TransformChain,
};
use crate::{MAX_GROUP_DEPTH, VectorGroup, VectorNode, VectorShape};

use super::effects::parse_layer_effects;
use super::masks::extract_layer_masks;

const MAX_PARENT_HOPS: usize = MAX_GROUP_DEPTH / 2;
const MAX_MATTE_DEPTH: usize = 4;

struct CompEnv<'a, 'b> {
    layers: &'a [Value],
    by_ind: FxHashMap<i64, usize>,
    comp_ip: f64,
    comp_op: f64,
    comp_dur: f32,
    time: TimeMap,
    precomps: &'b HashMap<&'a str, &'a JsonObj>,
    image_assets: &'b [LottieImageAsset],
    depth: usize,
    parent_cache: FxHashMap<usize, (Arc<LottieTransform>, usize)>,
    matte_cache: FxHashMap<usize, Option<Arc<VectorGroup>>>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn lower_layers<'a>(
    layers: &'a [Value],
    comp_ip: f64,
    comp_op: f64,
    comp_dur: f32,
    time: TimeMap,
    precomps: &HashMap<&'a str, &'a JsonObj>,
    image_assets: &[LottieImageAsset],
    precomp_stack: &mut Vec<&'a str>,
    depth: usize,
    ctx: &mut LowerCtx<'_>,
) -> Result<Vec<VectorNode>, LottieError> {
    ctx.count_layers(layers.len())?;
    ctx.count_walk_steps(layers.len().max(1))?;

    let mut by_ind: FxHashMap<i64, usize> =
        FxHashMap::with_capacity_and_hasher(layers.len(), Default::default());
    let mut matte_sources = vec![false; layers.len()];

    for (idx, lv) in layers.iter().enumerate() {
        let Some(layer) = lv.as_object() else { continue };
        if let Some(ind) = field_i64(layer, "ind") {
            by_ind.insert(ind, idx);
        }
        if field_bool(layer, "td") {
            matte_sources[idx] = true;
        }
    }

    for (idx, lv) in layers.iter().enumerate() {
        let Some(layer) = lv.as_object() else { continue };
        let tt = field_i64(layer, "tt").unwrap_or(0);
        if (1..=4).contains(&tt) {
            if let Some(tp) = field_i64(layer, "tp") {
                if let Some(&src) = by_ind.get(&tp) {
                    matte_sources[src] = true;
                }
            } else if idx > 0 {
                matte_sources[idx - 1] = true;
            }
        }
    }

    let mut env = CompEnv {
        layers,
        by_ind,
        comp_ip,
        comp_op,
        comp_dur,
        time,
        precomps,
        image_assets,
        depth,
        parent_cache: FxHashMap::default(),
        matte_cache: FxHashMap::default(),
    };
    let mut matte_stack = Vec::new();
    let mut out = Vec::new();
    for idx in (0..layers.len()).rev() {
        if matte_sources[idx] {
            continue;
        }
        if let Some(group) = lower_single_layer(idx, false, &mut env, precomp_stack, &mut matte_stack, ctx)? {
            out.push(VectorNode::Group(group));
        }
    }
    Ok(out)
}

fn resolve_matte_layer<'a>(
    src_idx: usize,
    env: &mut CompEnv<'a, '_>,
    precomp_stack: &mut Vec<&'a str>,
    matte_stack: &mut Vec<usize>,
    ctx: &mut LowerCtx<'_>,
) -> Result<Option<Arc<VectorGroup>>, LottieError> {
    if matte_stack.len() >= MAX_MATTE_DEPTH || matte_stack.contains(&src_idx) {
        return Ok(None);
    }
    if let Some(cached) = env.matte_cache.get(&src_idx) {
        ctx.count_walk_steps(1)?;
        return Ok(cached.clone());
    }
    matte_stack.push(src_idx);
    let lowered = lower_single_layer(src_idx, true, env, precomp_stack, matte_stack, ctx);
    matte_stack.pop();
    let arc = lowered?.map(Arc::new);
    env.matte_cache.insert(src_idx, arc.clone());
    Ok(arc)
}

fn lower_single_layer<'a>(
    idx: usize,
    as_matte: bool,
    env: &mut CompEnv<'a, '_>,
    precomp_stack: &mut Vec<&'a str>,
    matte_stack: &mut Vec<usize>,
    ctx: &mut LowerCtx<'_>,
) -> Result<Option<VectorGroup>, LottieError> {
    let Some(layer) = env.layers.get(idx).and_then(Value::as_object) else {
        return Ok(None);
    };
    if !as_matte && field_bool(layer, "hd") {
        return Ok(None);
    }
    if !as_matte && field_i64(layer, "bm").is_some_and(|bm| bm != 0) {
        ctx.warn(
            LottieWarningKind::UnsupportedBlendMode,
            "non-normal blend modes degrade to source-over",
        );
    }

    let ty = field_i64(layer, "ty").unwrap_or(-1);
    if ty == 3 {
        return Ok(None);
    }
    if ty == 5 {
        if !as_matte {
            ctx.warn(LottieWarningKind::TextLayerSkipped, "text layers are skipped");
        }
        return Ok(None);
    }
    if !matches!(ty, 0 | 1 | 2 | 4) {
        if !as_matte {
            ctx.warn(LottieWarningKind::UnsupportedLayerType, "unsupported layer type skipped");
        }
        return Ok(None);
    }

    let l_ip = field_f64(layer, "ip").unwrap_or(env.comp_ip);
    let l_op = field_f64(layer, "op").unwrap_or(env.comp_op);
    let start_s = env.time.frame_to_raw_secs(l_ip).max(0.0) as f32;
    let end_s = env.time.frame_to_raw_secs(l_op).max(0.0) as f32;
    if end_s <= start_s + 1e-6 {
        return Ok(None);
    }

    let is_3d = field_bool(layer, "ddd");
    let auto_orient = field_bool(layer, "ao");
    let (lt, opacity) = parse_lottie_transform(obj_get(layer, "ks"), is_3d, auto_orient, env.time, ctx)?;
    let parents = collect_parent_transforms(layer, env, ctx)?;
    let mut local_scale = estimate_lottie_max_scale(&lt);
    for p in &parents {
        local_scale = (local_scale * estimate_lottie_max_scale(p)).min(256.0);
    }
    let saved_scale = ctx.flatten_scale;
    ctx.flatten_scale = (saved_scale * local_scale).clamp(1.0, 256.0);

    let mut precomp_clip: Option<[f32; 4]> = None;
    let mut time_remap = None;
    let children_res: Result<Vec<VectorNode>, LottieError> = match ty {
        4 => {
            if let Some(shapes) = field_array(layer, "shapes") {
                lower_shape_items(shapes, env.time, None, env.depth + 1, ctx)
            } else {
                Ok(Vec::new())
            }
        }
        1 => {
            let sw = field_f32(layer, "sw").unwrap_or(0.0);
            let sh = field_f32(layer, "sh").unwrap_or(0.0);
            let sc = field_str(layer, "sc").and_then(parse_hex_color).unwrap_or(Color::BLACK);
            if sw > 0.0 && sh > 0.0 {
                ctx.count_shape()?;
                ctx.count_vertices(4)?;
                let area = Area::from_rounded_rect([0.0, 0.0, sw, sh], [0.0; 4], FillRule::NonZero);
                Ok(vec![VectorNode::Shape(VectorShape::area(area).fill_color(sc))])
            } else {
                Ok(Vec::new())
            }
        }
        2 => {
            let asset = field_str(layer, "refId")
                .and_then(|id| env.image_assets.iter().find(|a| a.id == id));
            if let Some(asset) = asset
                && let Some(bytes) = &asset.bytes
                && !bytes.is_empty()
            {
                ctx.count_shape()?;
                ctx.record_drawable_image(&asset.id);
                let mut shape = VectorShape::path(Path::new());
                shape.ext = Some(Box::new(ShapeExt {
                    image: Some(ImageLeaf {
                        bytes: Arc::clone(bytes),
                        size: [asset.width as f32, asset.height as f32],
                    }),
                    ..Default::default()
                }));
                Ok(vec![VectorNode::Shape(shape)])
            } else {
                ctx.warn(LottieWarningKind::ImageLayerSkipped, "image layer has no resolved raster bytes");
                Ok(Vec::new())
            }
        }
        0 => {
            let pw = field_f32(layer, "w");
            let ph = field_f32(layer, "h");
            if pw.is_some_and(|v| v <= 0.0) || ph.is_some_and(|v| v <= 0.0) {
                Ok(Vec::new())
            } else if let Some(ref_id) = field_str(layer, "refId") {
                if precomp_stack.contains(&ref_id) || precomp_stack.len() >= ctx.limits.max_precomp_depth {
                    ctx.flatten_scale = saved_scale;
                    return Err(LottieError::PrecompDepthExceeded { max: ctx.limits.max_precomp_depth });
                }
                if let Some(asset) = env.precomps.get(ref_id) {
                    if let (Some(w), Some(h)) = (pw, ph) {
                        precomp_clip = Some([0.0, 0.0, w, h]);
                    }
                    let (child_time, child_dur) = if let Some(tm_val) = obj_get(layer, "tm") {
                        let tm = parse_scalar_track(Some(tm_val), 0.0, 1.0, env.time, ctx)?;
                        time_remap = Some(tm);
                        (
                            TimeMap {
                                comp_ip: 0.0,
                                frame_rate: env.time.frame_rate,
                                offset_frames: 0.0,
                                stretch: 1.0,
                            },
                            f32::MAX,
                        )
                    } else {
                        let st = field_f64(layer, "st").unwrap_or(0.0);
                        let sr = field_f64(layer, "sr").unwrap_or(1.0);
                        (env.time.child(st, sr), env.comp_dur)
                    };
                    precomp_stack.push(ref_id);
                    let res = if let Some(sub_layers) = field_array(asset, "layers") {
                        lower_layers(
                            sub_layers,
                            env.comp_ip,
                            env.comp_op,
                            child_dur,
                            child_time,
                            env.precomps,
                            env.image_assets,
                            precomp_stack,
                            env.depth + 1,
                            ctx,
                        )
                    } else {
                        Ok(Vec::new())
                    };
                    precomp_stack.pop();
                    res
                } else {
                    ctx.warn(LottieWarningKind::MissingPrecompAsset, "precomp asset not found");
                    Ok(Vec::new())
                }
            } else {
                ctx.warn(LottieWarningKind::MissingPrecompAsset, "precomp layer missing refId");
                Ok(Vec::new())
            }
        }
        _ => Ok(Vec::new()),
    };
    let mut children = match children_res {
        Ok(c) => c,
        Err(e) => {
            ctx.flatten_scale = saved_scale;
            return Err(e);
        }
    };
    let masks_res = if children.is_empty() {
        Ok(Vec::new())
    } else {
        extract_layer_masks(layer, env.time, ctx)
    };
    ctx.flatten_scale = saved_scale;
    let masks = masks_res?;

    if children.is_empty() {
        return Ok(None);
    }

    let parsed_ef = parse_layer_effects(layer, env.time, ctx)?;
    for (ef_lt, ef_op) in parsed_ef.transforms {
        let mut eg = VectorGroup::new().opacity(ef_op);
        eg.ext = Some(Box::new(GroupExt {
            xform: Some(TransformChain(vec![Arc::new(ef_lt)])),
            ..Default::default()
        }));
        for c in children {
            eg.push(c);
        }
        children = vec![VectorNode::Group(eg)];
    }

    let any_exact = needs_exact_lottie_xform(&lt) || parents.iter().any(|p| needs_exact_lottie_xform(p));
    let mut group = VectorGroup::new().opacity(opacity);
    if !any_exact {
        group = group.transform(lottie_transform_to_track(&lt));
    }
    if let Some(nm) = field_str(layer, "nm") {
        group = group.name(nm);
    }
    if start_s > 1e-4 || (env.comp_dur > 0.0 && end_s + 1e-4 < env.comp_dur) {
        group = group.time_range(start_s, end_s);
    }
    let has_ext = any_exact
        || time_remap.is_some()
        || precomp_clip.is_some()
        || !masks.is_empty()
        || !parsed_ef.effects.is_empty();
    if has_ext {
        let xform = any_exact.then(|| {
            let mut chain = Vec::with_capacity(1 + parents.len());
            chain.push(Arc::new(lt));
            chain.extend(parents.iter().cloned());
            TransformChain(chain)
        });
        group.ext = Some(Box::new(GroupExt {
            xform,
            time_remap,
            clip_rect: precomp_clip,
            masks,
            effects: parsed_ef.effects,
            mattes: Vec::new(),
        }));
    }
    for child in children {
        group.push(child);
    }

    // Apply 2D parent chain when not already folded into `TransformChain`.
    let mut wrapped = group;
    if !any_exact {
        for p in &parents {
            let inner = std::mem::take(&mut wrapped);
            wrapped = VectorGroup::new().transform(lottie_transform_to_track(p)).group(inner);
        }
    }

    // Collect composition-space mattes: Set Matte (`ty: 28`) effects and track matte (`tt`).
    let mut mattes: Vec<LayerMatte> = Vec::new();
    for (src_ind, inverted) in parsed_ef.set_mattes {
        if let Some(&s_idx) = env.by_ind.get(&src_ind)
            && s_idx != idx
        {
            let src = resolve_matte_layer(s_idx, env, precomp_stack, matte_stack, ctx)?;
            mattes.push(LayerMatte { inverted, layer: src });
        }
    }

    let tt = field_i64(layer, "tt").unwrap_or(0);
    if (1..=4).contains(&tt) {
        if tt == 3 || tt == 4 {
            ctx.warn(
                LottieWarningKind::UnsupportedMatteMode,
                "luma track mattes degrade on the shape backend",
            );
        } else {
            let src_idx = if let Some(tp) = field_i64(layer, "tp") {
                env.by_ind.get(&tp).copied()
            } else {
                idx.checked_sub(1)
            };
            let inverted = tt == 2;
            let src = match src_idx {
                Some(s_idx) if s_idx != idx => {
                    resolve_matte_layer(s_idx, env, precomp_stack, matte_stack, ctx)?
                }
                _ => None,
            };
            mattes.push(LayerMatte { inverted, layer: src });
        }
    }

    if !mattes.is_empty() {
        let mut outer = VectorGroup::new().group(wrapped);
        outer.ext = Some(Box::new(GroupExt { mattes, ..Default::default() }));
        wrapped = outer;
    }

    Ok(Some(wrapped))
}

fn collect_parent_transforms(
    layer: &JsonObj,
    env: &mut CompEnv<'_, '_>,
    ctx: &mut LowerCtx<'_>,
) -> Result<Vec<Arc<LottieTransform>>, LottieError> {
    let mut cur_parent = field_i64(layer, "parent");
    if cur_parent.is_none() {
        return Ok(Vec::new());
    }
    let mut visited = [0i64; MAX_PARENT_HOPS + 1];
    let mut visited_len = 0usize;
    if let Some(ind) = field_i64(layer, "ind") {
        visited[0] = ind;
        visited_len = 1;
    }
    let mut out = Vec::new();
    let mut hops = 0usize;
    while let Some(pid) = cur_parent {
        if hops >= MAX_PARENT_HOPS || visited[..visited_len].contains(&pid) {
            ctx.warn(LottieWarningKind::ParentCycleBroken, "cyclic layer parent chain broken");
            break;
        }
        visited[visited_len] = pid;
        visited_len += 1;
        hops += 1;
        let Some(&p_idx) = env.by_ind.get(&pid) else { break };
        let Some(p_layer) = env.layers[p_idx].as_object() else { break };
        let p_lt = if let Some((cached, charged)) = env.parent_cache.get(&p_idx) {
            if *charged > 0 {
                ctx.count_keyframes(*charged)?;
            }
            Arc::clone(cached)
        } else {
            let before = ctx.keys_seen;
            let p_3d = field_bool(p_layer, "ddd");
            let p_ao = field_bool(p_layer, "ao");
            let (lt, _) = parse_lottie_transform(obj_get(p_layer, "ks"), p_3d, p_ao, env.time, ctx)?;
            let charged = ctx.keys_seen.saturating_sub(before);
            let arc = Arc::new(lt);
            env.parent_cache.insert(p_idx, (Arc::clone(&arc), charged));
            arc
        };
        out.push(p_lt);
        cur_parent = field_i64(p_layer, "parent");
    }
    Ok(out)
}