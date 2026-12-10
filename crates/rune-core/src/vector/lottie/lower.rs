//! Lowering a bounded Bodymovin / Lottie JSON AST into a retained [`VectorScene`].

use std::collections::HashMap;
use std::sync::Arc;

use rustc_hash::FxHashMap;
use serde_json::{Map, Value};

use crate::color::Color;
use crate::shape::Path;

use super::anim::{
    LowerCtx, TimeMap, parse_path_track, parse_scalar_track, parse_vec2_track,
    path_track_vertex_count, path_vertex_count,
};
use super::compose::parse_transform;
use super::dotlottie::{DotLottieLimits, LottieImageAsset, decode_data_uri_image, strip_utf8_bom};
use super::shapes::{estimate_nodes_bytes, lower_shape_items};
use super::limits::{
    LottieAnimation, LottieError, LottieLimits, LottieMarker, LottieWarningKind,
};
use super::parse::{
    field_array, field_bool, field_f32, field_f64, field_i64, field_str,
    parse_bounded_json, parse_hex_color,
};
use super::super::item::VectorShape;
use super::super::morph::{ellipse_path, rounded_rect_path, transform_path};
use super::super::scene::{MAX_GROUP_DEPTH, VectorClip, VectorGroup, VectorMatte, VectorNode, VectorScene};
use super::super::sink::VectorMatteMode;
use super::super::track::{Track, TrackKey};
use super::super::transform::Transform2D;

const MAX_FRAME_RATE: f64 = 1_000.0;

/// Entry point for parsing and lowering Bodymovin JSON bytes into [`LottieAnimation`].
pub(super) fn parse_lottie_slice(
    bytes: &[u8],
    limits: &LottieLimits,
) -> Result<LottieAnimation, LottieError> {
    let defaults = DotLottieLimits::default();
    parse_lottie_slice_with_resolver(
        bytes,
        limits,
        defaults.max_image_assets,
        defaults.max_image_bytes,
        defaults.max_total_decompressed_bytes,
        |_| None,
    )
}

/// Entry point for parsing and lowering Bodymovin JSON bytes while resolving image assets.
pub(super) fn parse_lottie_slice_with_resolver<F>(
    bytes: &[u8],
    limits: &LottieLimits,
    max_image_assets: usize,
    max_image_bytes: usize,
    max_total_image_bytes: usize,
    mut resolver: F,
) -> Result<LottieAnimation, LottieError>
where
    F: FnMut(&LottieImageAsset) -> Option<Arc<[u8]>>,
{
    let clean_bytes = strip_utf8_bom(bytes);
    let root_val = parse_bounded_json(clean_bytes, limits)?;
    let root = root_val
        .as_object()
        .ok_or(LottieError::InvalidDocument("root must be a JSON object"))?;

    let width = field_f32(root, "w")
        .ok_or(LottieError::InvalidDocument("missing or invalid canvas width `w`"))?;
    let height = field_f32(root, "h")
        .ok_or(LottieError::InvalidDocument("missing or invalid canvas height `h`"))?;
    if !width.is_finite()
        || !height.is_finite()
        || width <= 0.0
        || height <= 0.0
        || width > limits.max_dimension
        || height > limits.max_dimension
    {
        return Err(LottieError::DimensionOutOfBounds {
            width,
            height,
            max: limits.max_dimension,
        });
    }

    let frame_rate = field_f64(root, "fr")
        .ok_or(LottieError::InvalidDocument("missing or invalid frame rate `fr`"))?;
    if !frame_rate.is_finite() || frame_rate <= 0.0 || frame_rate > MAX_FRAME_RATE {
        return Err(LottieError::InvalidFrameRate(frame_rate));
    }

    let in_frame = field_f64(root, "ip")
        .ok_or(LottieError::InvalidDocument("missing or invalid in-point `ip`"))?;
    let out_frame = field_f64(root, "op")
        .ok_or(LottieError::InvalidDocument("missing or invalid out-point `op`"))?;
    let frame_span = out_frame - in_frame;
    let duration_f64 = frame_span / frame_rate;
    let comp_dur = duration_f64.max(0.0) as f32;
    if !in_frame.is_finite()
        || !out_frame.is_finite()
        || out_frame < in_frame
        || !frame_span.is_finite()
        || !duration_f64.is_finite()
        || !comp_dur.is_finite()
    {
        return Err(LottieError::InvalidFrameRange { in_frame, out_frame });
    }

    let name = field_str(root, "nm")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let mut precomps: HashMap<&str, &Map<String, Value>> = HashMap::new();
    let mut image_assets: Vec<LottieImageAsset> = Vec::new();
    let mut total_image_bytes: usize = 0;
    if let Some(assets) = field_array(root, "assets") {
        for asset in assets {
            let Some(obj) = asset.as_object() else { continue };
            let Some(id) = field_str(obj, "id") else { continue };
            if obj.get("layers").and_then(Value::as_array).is_some() {
                precomps.insert(id, obj);
            } else if let Some(p) = field_str(obj, "p") {
                if image_assets.len() >= max_image_assets {
                    return Err(LottieError::ImageAssetLimitExceeded { max: max_image_assets });
                }
                let dir = field_str(obj, "u").unwrap_or("").to_owned();
                let w = field_i64(obj, "w")
                    .filter(|&v| v > 0)
                    .map_or(0, |v| v.min(i64::from(u32::MAX)) as u32);
                let h = field_i64(obj, "h")
                    .filter(|&v| v > 0)
                    .map_or(0, |v| v.min(i64::from(u32::MAX)) as u32);
                let embedded_flag = field_bool(obj, "e");
                let trimmed = p.trim();
                let is_data_uri =
                    trimmed.as_bytes().get(..5).is_some_and(|b| b.eq_ignore_ascii_case(b"data:"));
                let mut entry = LottieImageAsset {
                    id: id.to_owned(),
                    width: w,
                    height: h,
                    dir,
                    path: p.to_owned(),
                    embedded: embedded_flag || is_data_uri,
                    mime: None,
                    bytes: None,
                };
                if is_data_uri {
                    let remaining = max_total_image_bytes.saturating_sub(total_image_bytes);
                    let asset_cap = max_image_bytes.min(remaining);
                    if let Some((mime, decoded)) = decode_data_uri_image(p, asset_cap)? {
                        total_image_bytes = total_image_bytes.saturating_add(decoded.len());
                        entry.mime = Some(mime);
                        entry.bytes = Some(decoded);
                    }
                } else if let Some(resolved) = resolver(&entry) {
                    if resolved.len() > max_image_bytes {
                        return Err(LottieError::ImageAssetLimitExceeded { max: max_image_bytes });
                    }
                    total_image_bytes = total_image_bytes
                        .checked_add(resolved.len())
                        .filter(|&n| n <= max_total_image_bytes)
                        .ok_or(LottieError::ImageAssetLimitExceeded { max: max_total_image_bytes })?;
                    entry.bytes = Some(resolved);
                }
                image_assets.push(entry);
            }
        }
    }

    let mut markers = Vec::new();
    if let Some(raw_markers) = field_array(root, "markers") {
        for entry in raw_markers.iter().take(limits.max_markers) {
            let Some(obj) = entry.as_object() else { continue };
            let Some(cm) = field_str(obj, "cm").map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            let Some(tm) = field_f64(obj, "tm") else { continue };
            let dr = field_f64(obj, "dr").unwrap_or(0.0).max(0.0);
            markers.push(LottieMarker {
                name: cm.to_owned(),
                frame: tm,
                duration_frames: dr,
            });
        }
    }

    let time = TimeMap { comp_ip: in_frame, frame_rate, offset_frames: 0.0, stretch: 1.0 };
    let mut ctx = LowerCtx::new(limits);
    let mut precomp_stack: Vec<&str> = Vec::new();

    let mut scene = VectorScene::new(width, height).duration_secs(comp_dur);
    if let Some(layers) = field_array(root, "layers") {
        let nodes = lower_layers(
            layers,
            in_frame,
            out_frame,
            comp_dur,
            time,
            &precomps,
            &mut precomp_stack,
            0,
            &mut ctx,
        )?;
        for node in nodes {
            scene = scene.node(node);
        }
    }

    let warnings = ctx.into_warnings();
    let asset_bytes: usize = image_assets
        .iter()
        .map(|a| {
            std::mem::size_of::<LottieImageAsset>()
                .saturating_add(a.id.len())
                .saturating_add(a.dir.len())
                .saturating_add(a.path.len())
                .saturating_add(a.bytes.as_ref().map_or(0, |b| b.len()))
        })
        .sum();
    let meta_bytes: usize = name
        .as_ref()
        .map_or(0, String::len)
        .saturating_add(
            markers
                .iter()
                .map(|m| std::mem::size_of::<LottieMarker>() + m.name.len())
                .sum::<usize>(),
        )
        .saturating_add(
            warnings
                .iter()
                .map(|w| std::mem::size_of::<super::limits::LottieWarning>() + w.detail.len())
                .sum::<usize>(),
        );
    let scene_bytes = std::mem::size_of::<LottieAnimation>()
        .saturating_add(std::mem::size_of::<VectorScene>())
        .saturating_add(estimate_nodes_bytes(scene.nodes(), 0));
    let estimated_bytes = scene_bytes
        .saturating_add(asset_bytes)
        .saturating_add(meta_bytes);

    Ok(LottieAnimation {
        name,
        frame_rate,
        in_frame,
        out_frame,
        scene: Arc::new(scene),
        markers,
        warnings,
        image_assets,
        estimated_bytes,
    })
}

#[allow(clippy::too_many_arguments)]
fn lower_layers<'a>(
    layers: &'a [Value],
    comp_ip: f64,
    comp_op: f64,
    comp_dur: f32,
    time: TimeMap,
    precomps: &HashMap<&'a str, &'a Map<String, Value>>,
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
                    vec![VectorNode::Shape(VectorShape::rect([0.0, 0.0, sw, sh]).fill_color(sc))]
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

        let (xform, opacity) = parse_transform(layer.get("ks"), time, ctx)?;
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

        // Track matte operates in the layer's parent coordinate space.
        let mut wrapped = group;
        let tt = field_i64(layer, "tt").unwrap_or(0);
        if (1..=4).contains(&tt) {
            let mode = match tt {
                1 => VectorMatteMode::Alpha,
                2 => VectorMatteMode::AlphaInverted,
                3 => VectorMatteMode::Luma,
                _ => VectorMatteMode::LumaInverted,
            };
            if mode != VectorMatteMode::Alpha {
                ctx.warn(
                    LottieWarningKind::UnsupportedMatteMode,
                    "inverted and luma track mattes degrade on the shape backend",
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
                        Some(src_layer) => extract_matte_path(src_layer, time, ctx)?,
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

        // Apply ancestor parent transform chain (transforms only, matching After Effects).
        let final_group = wrap_with_parents(layer, wrapped, layers, &by_ind, time, ctx)?;
        out.push(VectorNode::Group(final_group));
    }

    Ok(out)
}

fn wrap_with_parents(
    layer: &Map<String, Value>,
    mut group: VectorGroup,
    layers: &[Value],
    by_ind: &FxHashMap<i64, usize>,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<VectorGroup, LottieError> {
    let mut visited: Vec<i64> = Vec::new();
    if let Some(ind) = field_i64(layer, "ind") {
        visited.push(ind);
    }
    let mut cur_parent = field_i64(layer, "parent");
    let mut hops = 0usize;
    while let Some(pid) = cur_parent {
        if hops >= MAX_GROUP_DEPTH / 2 || visited.contains(&pid) {
            ctx.warn(LottieWarningKind::ParentCycleBroken, "cyclic layer parent chain broken");
            break;
        }
        visited.push(pid);
        hops += 1;
        let Some(&p_idx) = by_ind.get(&pid) else { break };
        let Some(p_layer) = layers[p_idx].as_object() else { break };
        let (p_xform, _) = parse_transform(p_layer.get("ks"), time, ctx)?;
        group = VectorGroup::new().transform(p_xform).group(group);
        cur_parent = field_i64(p_layer, "parent");
    }
    Ok(group)
}

fn extract_layer_mask(
    layer: &Map<String, Value>,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<Option<VectorClip>, LottieError> {
    let Some(masks) = field_array(layer, "masksProperties") else {
        return Ok(None);
    };
    ctx.count_walk_steps(masks.len())?;
    let mut first_clip: Option<VectorClip> = None;
    for mv in masks {
        let Some(m) = mv.as_object() else { continue };
        let mode = field_str(m, "mode").unwrap_or("a");
        if mode == "n" {
            continue;
        }
        let inv = field_bool(m, "inv");
        if mode == "a" && !inv && first_clip.is_none() {
            let path = parse_path_track(m.get("pt"), false, time, ctx)?;
            first_clip = Some(VectorClip::new(path));
        } else {
            ctx.warn(
                LottieWarningKind::UnsupportedMaskMode,
                "non-additive, inverted, or stacked masks degrade to primary additive clip",
            );
        }
    }
    Ok(first_clip)
}

/// Extracts a primary path from a track-matte source layer transformed into parent space.
fn extract_matte_path(
    matte_layer: &Map<String, Value>,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<Option<Track<Path>>, LottieError> {
    let (matte_xform, _) = parse_transform(matte_layer.get("ks"), time, ctx)?;
    let ty = field_i64(matte_layer, "ty").unwrap_or(-1);
    let local_path: Option<Track<Path>> = match ty {
        1 => {
            let sw = field_f32(matte_layer, "sw").unwrap_or(0.0);
            let sh = field_f32(matte_layer, "sh").unwrap_or(0.0);
            if sw > 0.0 && sh > 0.0 {
                Some(Track::constant(rounded_rect_path([0.0, 0.0, sw, sh], [0.0; 4])))
            } else {
                None
            }
        }
        4 => {
            if let Some(shapes) = field_array(matte_layer, "shapes") {
                extract_first_shape_path(shapes, time, 0, ctx)?
            } else {
                None
            }
        }
        _ => None,
    };
    let Some(local) = local_path else {
        return Ok(None);
    };
    Ok(Some(transform_path_track(&local, &matte_xform, ctx)?))
}

fn extract_first_shape_path(
    items: &[Value],
    time: TimeMap,
    depth: usize,
    ctx: &mut LowerCtx<'_>,
) -> Result<Option<Track<Path>>, LottieError> {
    if depth >= MAX_GROUP_DEPTH / 2 {
        return Ok(None);
    }
    ctx.count_walk_steps(items.len())?;
    for iv in items {
        let Some(item) = iv.as_object() else { continue };
        if field_bool(item, "hd") {
            continue;
        }
        match field_str(item, "ty").unwrap_or("") {
            "sh" => {
                let rev = field_i64(item, "d").unwrap_or(1) == 3;
                return Ok(Some(parse_path_track(item.get("ks"), rev, time, ctx)?));
            }
            "rc" => {
                let c = parse_vec2_track(item.get("p"), [0.0, 0.0], 1.0, time, ctx)?;
                let s = parse_vec2_track(item.get("s"), [0.0, 0.0], 1.0, time, ctx)?;
                let r = parse_scalar_track(item.get("r"), 0.0, 1.0, time, ctx)?;
                let p = sample_rect_to_path(&c, &s, &r, ctx)?;
                return Ok(Some(p));
            }
            "el" => {
                let c = parse_vec2_track(item.get("p"), [0.0, 0.0], 1.0, time, ctx)?;
                let r = parse_vec2_track(item.get("s"), [0.0, 0.0], 0.5, time, ctx)?;
                let p = sample_ellipse_to_path(&c, &r, ctx)?;
                return Ok(Some(p));
            }
            "gr" => {
                if let Some(sub) = field_array(item, "it") {
                    let group_xform = find_group_transform(sub, time, ctx)?.0;
                    if let Some(inner) = extract_first_shape_path(sub, time, depth + 1, ctx)? {
                        return Ok(Some(transform_path_track(&inner, &group_xform, ctx)?));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(None)
}

fn sample_rect_to_path(
    center: &Track<[f32; 2]>,
    size: &Track<[f32; 2]>,
    radius: &Track<f32>,
    ctx: &mut LowerCtx<'_>,
) -> Result<Track<Path>, LottieError> {
    let eval = |t: f64| {
        let c = center.sample(t);
        let s = size.sample(t);
        let r = radius.sample(t).max(0.0);
        rounded_rect_path([c[0] - s[0] * 0.5, c[1] - s[1] * 0.5, s[0], s[1]], [r; 4])
    };
    if center.is_constant() && size.is_constant() && radius.is_constant() {
        let p = eval(0.0);
        ctx.count_vertices(path_vertex_count(&p))?;
        return Ok(Track::constant(p));
    }
    let mut times: Vec<f32> = center
        .iter_keys()
        .map(|k| k.time)
        .chain(size.iter_keys().map(|k| k.time))
        .chain(radius.iter_keys().map(|k| k.time))
        .collect();
    times.sort_unstable_by(f32::total_cmp);
    times.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
    times.truncate(ctx.limits.max_keyframes);
    let mut keys: Vec<TrackKey<Path>> = Vec::with_capacity(times.len());
    for t in times {
        let p = eval(t as f64);
        ctx.count_vertices(path_vertex_count(&p))?;
        keys.push(TrackKey::new(t, p));
    }
    Ok(Track::try_from_keys(keys).unwrap_or_else(|| Track::constant(eval(0.0))))
}

fn sample_ellipse_to_path(
    center: &Track<[f32; 2]>,
    radius: &Track<[f32; 2]>,
    ctx: &mut LowerCtx<'_>,
) -> Result<Track<Path>, LottieError> {
    let eval = |t: f64| ellipse_path(center.sample(t), radius.sample(t));
    if center.is_constant() && radius.is_constant() {
        let p = eval(0.0);
        ctx.count_vertices(path_vertex_count(&p))?;
        return Ok(Track::constant(p));
    }
    let mut times: Vec<f32> = center
        .iter_keys()
        .map(|k| k.time)
        .chain(radius.iter_keys().map(|k| k.time))
        .collect();
    times.sort_unstable_by(f32::total_cmp);
    times.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
    times.truncate(ctx.limits.max_keyframes);
    let mut keys: Vec<TrackKey<Path>> = Vec::with_capacity(times.len());
    for t in times {
        let p = eval(t as f64);
        ctx.count_vertices(path_vertex_count(&p))?;
        keys.push(TrackKey::new(t, p));
    }
    Ok(Track::try_from_keys(keys).unwrap_or_else(|| Track::constant(eval(0.0))))
}

fn transform_path_track(
    path: &Track<Path>,
    xform: &Track<Transform2D>,
    ctx: &mut LowerCtx<'_>,
) -> Result<Track<Path>, LottieError> {
    if path.is_constant() && xform.is_constant() {
        return Ok(Track::constant(transform_path(
            &path.sample(0.0),
            xform.sample(0.0).to_affine(),
        )));
    }
    let mut times: Vec<f32> = path
        .iter_keys()
        .map(|k| k.time)
        .chain(xform.iter_keys().map(|k| k.time))
        .collect();
    if times.is_empty() {
        times.push(0.0);
    }
    times.sort_unstable_by(f32::total_cmp);
    times.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
    times.truncate(ctx.limits.max_keyframes);
    let extra_keys = times.len().saturating_sub(path.key_count() + xform.key_count());
    if extra_keys > 0 {
        ctx.count_keyframes(extra_keys)?;
    }
    let mut keys: Vec<TrackKey<Path>> = Vec::with_capacity(times.len());
    for (idx, t) in times.into_iter().enumerate() {
        let p = path.sample(t as f64);
        if idx > 0 {
            ctx.count_vertices(path_vertex_count(&p))?;
        }
        let m = xform.sample(t as f64).to_affine();
        keys.push(TrackKey::new(t, transform_path(&p, m)));
    }
    Ok(Track::try_from_keys(keys).unwrap_or_else(|| {
        Track::constant(transform_path(&path.sample(0.0), xform.sample(0.0).to_affine()))
    }))
}

pub(super) fn find_group_transform(
    items: &[Value],
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<(Track<Transform2D>, Track<f32>), LottieError> {
    ctx.count_walk_steps(items.len())?;
    for iv in items {
        if let Some(obj) = iv.as_object()
            && field_str(obj, "ty") == Some("tr")
        {
            return parse_transform(Some(iv), time, ctx);
        }
    }
    Ok((Track::constant(Transform2D::IDENTITY), Track::constant(1.0)))
}
