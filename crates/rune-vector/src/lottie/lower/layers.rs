//! Lower composition layers and their parent chains into retained groups.

use std::collections::HashMap;

use rune_core::fx::FxHashMap;
use rune_json::Value;

use rune_core::color::Color;
use rune_shape::{Area, FillRule, Path};
use crate::{
    MAX_GROUP_DEPTH, Track, Transform2D, VectorGroup, VectorMatte, VectorMatteMode, VectorNode,
    VectorShape,
};
use crate::lottie::anim::{LowerCtx, TimeMap, path_track_vertex_count};
use crate::lottie::compose::parse_transform;
use crate::lottie::limits::{LottieError, LottieWarningKind};
use crate::lottie::parse::{JsonObj, field_array, field_bool, field_f32, field_f64, field_i64, field_str, obj_get, parse_hex_color};
use crate::lottie::shapes::lower_shape_items;

use super::masks::{extract_layer_mask, extract_matte_path, transform_path_track};

const MAX_PARENT_HOPS: usize = MAX_GROUP_DEPTH / 2;

#[allow(clippy::too_many_arguments)]
pub(super) fn lower_layers<'a>(
    layers: &'a [Value],
    comp_ip: f64,
    comp_op: f64,
    comp_dur: f32,
    time: TimeMap,
    precomps: &HashMap<&'a str, &'a JsonObj>,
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

    let mut matte_cache: FxHashMap<usize, Option<Track<Path>>> = FxHashMap::default();
    let mut parent_cache: FxHashMap<usize, (Track<Transform2D>, usize)> = FxHashMap::default();
    let mut out = Vec::new();
    for idx in (0..layers.len()).rev() {
        if matte_sources[idx] {
            continue;
        }
        let Some(layer) = layers[idx].as_object() else { continue };
        if field_bool(layer, "hd") {
            continue;
        }

        if field_bool(layer, "ddd") {
            ctx.warn(LottieWarningKind::ThreeDLayerFlattened, "3D layers are flattened to 2D");
        }
        if field_i64(layer, "bm").is_some_and(|bm| bm != 0) {
            ctx.warn(
                LottieWarningKind::UnsupportedBlendMode,
                "non-normal blend modes degrade to source-over",
            );
        }
        if field_array(layer, "ef").is_some_and(|ef| !ef.is_empty()) {
            ctx.warn(LottieWarningKind::UnsupportedEffect, "layer effects are ignored");
        }

        let ty = field_i64(layer, "ty").unwrap_or(-1);
        if ty == 3 {
            continue;
        }
        if ty == 2 {
            ctx.warn(LottieWarningKind::ImageLayerSkipped, "image layers are skipped");
            continue;
        }
        if ty == 5 {
            ctx.warn(LottieWarningKind::TextLayerSkipped, "text layers are skipped");
            continue;
        }
        if !matches!(ty, 0 | 1 | 4) {
            ctx.warn(LottieWarningKind::UnsupportedLayerType, "unsupported layer type skipped");
            continue;
        }

        let l_ip = field_f64(layer, "ip").unwrap_or(comp_ip);
        let l_op = field_f64(layer, "op").unwrap_or(comp_op);
        let start_s = time.frame_to_raw_secs(l_ip).max(0.0) as f32;
        let end_s = time.frame_to_raw_secs(l_op).max(0.0) as f32;
        if end_s <= start_s + 1e-6 {
            continue;
        }

        let children = match ty {
            4 => {
                if let Some(shapes) = field_array(layer, "shapes") {
                    lower_shape_items(shapes, time, None, depth + 1, ctx)?
                } else {
                    Vec::new()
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
                    vec![VectorNode::Shape(VectorShape::area(area).fill_color(sc))]
                } else {
                    Vec::new()
                }
            }
            0 => {
                let Some(ref_id) = field_str(layer, "refId") else {
                    ctx.warn(LottieWarningKind::MissingPrecompAsset, "precomp layer missing refId");
                    continue;
                };
                if precomp_stack.contains(&ref_id) || precomp_stack.len() >= ctx.limits.max_precomp_depth {
                    return Err(LottieError::PrecompDepthExceeded {
                        max: ctx.limits.max_precomp_depth,
                    });
                }
                let Some(asset) = precomps.get(ref_id) else {
                    ctx.warn(LottieWarningKind::MissingPrecompAsset, "precomp asset not found");
                    continue;
                };
                let st = field_f64(layer, "st").unwrap_or(0.0);
                let sr = field_f64(layer, "sr").unwrap_or(1.0);
                let child_time = time.child(st, sr);
                precomp_stack.push(ref_id);
                let res = if let Some(sub_layers) = field_array(asset, "layers") {
                    lower_layers(
                        sub_layers,
                        comp_ip,
                        comp_op,
                        comp_dur,
                        child_time,
                        precomps,
                        precomp_stack,
                        depth + 1,
                        ctx,
                    )
                } else {
                    Ok(Vec::new())
                };
                precomp_stack.pop();
                res?
            }
            _ => Vec::new(),
        };

        if children.is_empty() {
            continue;
        }

        let (xform, opacity) = parse_transform(obj_get(layer, "ks"), time, ctx)?;
        let mut group = VectorGroup::new().transform(xform).opacity(opacity);
        if let Some(nm) = field_str(layer, "nm") {
            group = group.name(nm);
        }
        if start_s > 1e-4 || (comp_dur > 0.0 && end_s + 1e-4 < comp_dur) {
            group = group.time_range(start_s, end_s);
        }
        if let Some(clip) = extract_layer_mask(layer, time, ctx)? {
            group = group.clip(clip);
        }
        for child in children {
            group.push(child);
        }

        // Apply ancestor parent transform chain first (transforms only, matching After Effects) so
        // both the layer and its track matte meet in composition space with independent parents.
        let mut wrapped =
            wrap_with_parents(layer, group, layers, &by_ind, time, &mut parent_cache, ctx)?;

        let tt = field_i64(layer, "tt").unwrap_or(0);
        if (1..=4).contains(&tt) {
            let mode = match tt {
                1 => VectorMatteMode::Alpha,
                2 => VectorMatteMode::AlphaInverted,
                3 => VectorMatteMode::Luma,
                _ => VectorMatteMode::LumaInverted,
            };
            if matches!(mode, VectorMatteMode::Luma | VectorMatteMode::LumaInverted) {
                ctx.warn(
                    LottieWarningKind::UnsupportedMatteMode,
                    "luma track mattes degrade on the shape backend",
                );
            }
            let src_idx = if let Some(tp) = field_i64(layer, "tp") {
                by_ind.get(&tp).copied()
            } else {
                idx.checked_sub(1)
            };
            if let Some(s_idx) = src_idx {
                let matte_path = if let Some(cached) = matte_cache.get(&s_idx) {
                    if let Some(path) = cached {
                        let verts = path_track_vertex_count(path);
                        if verts > 0 {
                            ctx.count_vertices(verts)?;
                        }
                        let keys = path.key_count();
                        if keys > 0 {
                            ctx.count_keyframes(keys)?;
                        }
                    }
                    cached.clone()
                } else {
                    let extracted = match layers[s_idx].as_object() {
                        Some(src_layer) => match extract_matte_path(src_layer, time, ctx)? {
                            Some(mut path) => {
                                for_each_parent_transform(
                                    src_layer,
                                    layers,
                                    &by_ind,
                                    time,
                                    &mut parent_cache,
                                    ctx,
                                    |p_xform, ctx| {
                                        path = transform_path_track(&path, &p_xform, ctx)?;
                                        Ok(())
                                    },
                                )?;
                                Some(path)
                            }
                            None => None,
                        },
                        None => None,
                    };
                    matte_cache.insert(s_idx, extracted.clone());
                    extracted
                };
                if let Some(matte_path) = matte_path {
                    wrapped = VectorGroup::new()
                        .matte(VectorMatte::new(mode, matte_path))
                        .group(wrapped);
                }
            }
        }

        out.push(VectorNode::Group(wrapped));
    }

    Ok(out)
}

fn for_each_parent_transform(
    layer: &JsonObj,
    layers: &[Value],
    by_ind: &FxHashMap<i64, usize>,
    time: TimeMap,
    parent_cache: &mut FxHashMap<usize, (Track<Transform2D>, usize)>,
    ctx: &mut LowerCtx<'_>,
    mut visit: impl FnMut(Track<Transform2D>, &mut LowerCtx<'_>) -> Result<(), LottieError>,
) -> Result<(), LottieError> {
    let mut cur_parent = field_i64(layer, "parent");
    if cur_parent.is_none() {
        return Ok(());
    }
    // Capacity accounts for the layer's own `ind` plus up to `MAX_PARENT_HOPS` ancestor `ind`s.
    let mut visited = [0i64; MAX_PARENT_HOPS + 1];
    let mut visited_len = 0usize;
    if let Some(ind) = field_i64(layer, "ind") {
        visited[0] = ind;
        visited_len = 1;
    }
    let mut hops = 0usize;
    while let Some(pid) = cur_parent {
        if hops >= MAX_PARENT_HOPS || visited[..visited_len].contains(&pid) {
            ctx.warn(LottieWarningKind::ParentCycleBroken, "cyclic layer parent chain broken");
            break;
        }
        visited[visited_len] = pid;
        visited_len += 1;
        hops += 1;
        let Some(&p_idx) = by_ind.get(&pid) else { break };
        let Some(p_layer) = layers[p_idx].as_object() else { break };
        let p_xform = if let Some((cached, charged)) = parent_cache.get(&p_idx) {
            if *charged > 0 {
                ctx.count_keyframes(*charged)?;
            }
            cached.clone()
        } else {
            let before = ctx.keys_seen;
            let (xform, _) = parse_transform(obj_get(p_layer, "ks"), time, ctx)?;
            let charged = ctx.keys_seen.saturating_sub(before);
            parent_cache.insert(p_idx, (xform.clone(), charged));
            xform
        };
        visit(p_xform, ctx)?;
        cur_parent = field_i64(p_layer, "parent");
    }
    Ok(())
}

fn wrap_with_parents(
    layer: &JsonObj,
    mut group: VectorGroup,
    layers: &[Value],
    by_ind: &FxHashMap<i64, usize>,
    time: TimeMap,
    parent_cache: &mut FxHashMap<usize, (Track<Transform2D>, usize)>,
    ctx: &mut LowerCtx<'_>,
) -> Result<VectorGroup, LottieError> {
    for_each_parent_transform(layer, layers, by_ind, time, parent_cache, ctx, |p_xform, _| {
        let inner = std::mem::take(&mut group);
        group = VectorGroup::new().transform(p_xform).group(inner);
        Ok(())
    })?;
    Ok(group)
}
