//! `--crop KEY` and `--playground`'s stage: a `--snap` cropped to one element's rect.

use super::*;

/// The pixel rect `[x, y, w, h]` `--snap` keeps, or None for the whole frame: `--crop KEY`'s
/// element, else the playground's stage when `--playground` opened it without
/// `--whole-window`. On the stage, `KEY` is looked up there only. Rounded out to whole pixels
/// and clipped to the `w` by `h` frame.
#[doc(hidden)] pub fn snap_rect(rt: &crate::runtime::RuntimeCore, args: &Args, scale: f32, size: (u32, u32)) -> Result<Option<[u32; 4]>, String> {
    snap_rect_for(rt, args.playground.is_some(), args.whole_window, args.crop_key.as_deref(), scale, size)
}

/// Shared implementation for [`snap_rect`] and headless `--plan` batch shots.
#[doc(hidden)] pub fn snap_rect_for(
    rt: &crate::runtime::RuntimeCore,
    playground: bool,
    whole_window: bool,
    crop_key: Option<&str>,
    scale: f32,
    (w, h): (u32, u32),
) -> Result<Option<[u32; 4]>, String> {
    let all = rt.elements();
    let stage = if playground && !whole_window {
        all.iter().position(|e| !e.exiting && e.key.as_deref().is_some_and(crate::playground::is_stage))
    } else {
        None
    };
    let pixels = |i: usize| {
        let [x, y, rw, rh] = all[i].rect;
        let px = |v: f32, max: u32, round: fn(f32) -> f32| (round(v * scale).max(0.0) as u32).min(max);
        let (x0, y0, x1, y1) = (px(x, w, f32::floor), px(y, h, f32::floor), px(x + rw, w, f32::ceil), px(y + rh, h, f32::ceil));
        (x1 > x0 && y1 > y0).then(|| [x0, y0, x1 - x0, y1 - y0])
    };
    let Some(key) = crop_key else {
        // A window too narrow for a stage snaps whole.
        return Ok(stage.and_then(pixels));
    };
    let found = match stage {
        Some(_) => crate::playground::stage_element(&all, key).ok_or_else(|| {
            format!("--crop {key}: no element on the playground's stage has that key or path; --whole-window searches the whole window")
        })?,
        None => {
            let named = |i: &usize| !all[*i].exiting && (all[*i].key.as_deref() == Some(key) || all[*i].path == key);
            (0..all.len()).find(named).ok_or_else(|| format!("--crop {key}: no element has that key or path"))?
        }
    };
    let rect = pixels(found).ok_or_else(|| format!("--crop {key}: the element is empty or outside the frame"))?;
    Ok(Some(rect))
}

/// The `rect` of an RGBA frame `w` pixels wide.
#[doc(hidden)] pub fn crop(px: &[u8], w: u32, [x, y, cw, ch]: [u32; 4]) -> Vec<u8> {
    let row = |r: u32| {
        let start = ((y + r) * w + x) as usize * 4;
        &px[start..start + cw as usize * 4]
    };
    (0..ch).flat_map(row).copied().collect()
}

/// A clip crop is fixed after the first layout. Playground videos remain whole-window
/// unless explicitly cropped. Pad the right/bottom by a pixel for 4:2:0 codecs.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn clip_rect(rt: &crate::runtime::RuntimeCore, args: &Args, scale: f32, size: (u32, u32)) -> Result<Option<[u32; 4]>, String> {
    clip_rect_for(rt, args, scale, size, false)
}

#[doc(hidden)] pub fn clip_rect_for(rt: &crate::runtime::RuntimeCore, args: &Args, scale: f32, size: (u32, u32), has_sink: bool) -> Result<Option<[u32; 4]>, String> {
    if !args.capture_crop_requested() || (!has_sink && args.video.is_none() && args.out.is_none() && args.strip.is_none()) { return Ok(None); }
    Ok(snap_rect(rt, args, scale, size)?.map(even))
}

#[doc(hidden)] pub fn even([x, y, w, h]: [u32; 4]) -> [u32; 4] {
    [x, y, w + w % 2, h + h % 2]
}

/// Keeps the locked clip rectangle through resizes, padding any pixels outside the frame.
#[doc(hidden)] pub fn padded(px: &[u8], size: (u32, u32), rect: [u32; 4]) -> Vec<u8> {
    padded_bpp(px, size, rect, 4)
}

/// Same as [`padded`], parameterized by bytes per pixel (`4` for RGBA8, `8` for `rgba64le`).
#[doc(hidden)] pub fn padded_bpp(px: &[u8], size: (u32, u32), [x, y, w, h]: [u32; 4], bpp: usize) -> Vec<u8> {
    let mut out = vec![0; w as usize * h as usize * bpp];
    let width = w.min(size.0.saturating_sub(x)) as usize * bpp;
    for row in 0..h.min(size.1.saturating_sub(y)) {
        if width == 0 { break; }
        let src = ((y + row) as usize * size.0 as usize + x as usize) * bpp;
        let dst = row as usize * w as usize * bpp;
        out[dst..dst + width].copy_from_slice(&px[src..src + width]);
    }
    out
}
