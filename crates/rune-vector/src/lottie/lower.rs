//! Lowering a bounded Bodymovin / Lottie JSON AST into a retained [`VectorScene`].

mod effects;
mod layers;
pub(super) mod masks;

use std::collections::HashMap;
use std::sync::Arc;

use rune_json::Value;

use super::anim::{LowerCtx, TimeMap};
use super::compose::{identity_lottie_transform, parse_lottie_transform};
use super::dotlottie::{DotLottieLimits, LottieImageAsset, decode_data_uri_image, strip_utf8_bom};
use super::limits::{LottieAnimation, LottieError, LottieLimits, LottieMarker};
use super::parse::{JsonObj, field_array, field_bool, field_f32, field_f64, field_i64, field_str, obj_get, parse_bounded_json};
use super::shapes::estimate_nodes_bytes;
use crate::scene::ext::LottieTransform;
use crate::{Track, VectorScene};

const MAX_FRAME_RATE: f64 = 1_000.0;

/// Entry point for parsing and lowering Bodymovin JSON bytes into [`LottieAnimation`].
pub(super) fn parse_lottie_slice(
    bytes: &[u8],
    limits: &LottieLimits,
) -> Result<LottieAnimation, LottieError> {
    let defaults = DotLottieLimits::default();
    parse_lottie_slice_inner(
        bytes,
        limits,
        defaults.max_image_assets,
        defaults.max_image_bytes,
        defaults.max_total_decompressed_bytes,
        &mut |_| None,
    )
}

/// Entry point for parsing and lowering Bodymovin JSON bytes while resolving image assets.
#[inline]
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
    parse_lottie_slice_inner(
        bytes,
        limits,
        max_image_assets,
        max_image_bytes,
        max_total_image_bytes,
        &mut resolver,
    )
}

fn parse_lottie_slice_inner(
    bytes: &[u8],
    limits: &LottieLimits,
    max_image_assets: usize,
    max_image_bytes: usize,
    max_total_image_bytes: usize,
    resolver: &mut dyn FnMut(&LottieImageAsset) -> Option<Arc<[u8]>>,
) -> Result<LottieAnimation, LottieError> {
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

    let mut precomps: HashMap<&str, &JsonObj> = HashMap::new();
    let mut image_assets: Vec<LottieImageAsset> = Vec::new();
    let mut total_image_bytes: usize = 0;
    if let Some(assets) = field_array(root, "assets") {
        for asset in assets {
            let Some(obj) = asset.as_object() else { continue };
            let Some(id) = field_str(obj, "id") else { continue };
            if obj_get(obj, "layers").and_then(Value::as_array).is_some() {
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
        let nodes = layers::lower_layers(
            layers,
            in_frame,
            out_frame,
            comp_dur,
            time,
            &precomps,
            &image_assets,
            &mut precomp_stack,
            0,
            &mut ctx,
        )?;
        for node in nodes {
            scene = scene.node(node);
        }
    }

    let (warnings, drawable_image_ids) = ctx.into_parts();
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
        drawable_image_ids,
        estimated_bytes,
    })
}

pub(super) fn find_group_transform(
    items: &[Value],
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<(LottieTransform, Track<f32>), LottieError> {
    ctx.count_walk_steps(items.len())?;
    for iv in items {
        if let Some(obj) = iv.as_object()
            && field_str(obj, "ty") == Some("tr")
        {
            return parse_lottie_transform(Some(iv), false, false, time, ctx);
        }
    }
    Ok((identity_lottie_transform(), Track::constant(1.0)))
}
