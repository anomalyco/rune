//! `--strip`: frames, or their `--crop` rects, tiled into one image.

use super::*;

/// `--strip`'s `--crop` point rects as pixels, each checked into the `w` by `h` frame. A rect
/// that is not finite, negative, empty, or reaches past the frame is an error naming it, never
/// a saturated `u32` that wraps the tile arithmetic or slices past the pixels.
#[doc(hidden)] pub fn crops_px(crops: &[[f32; 4]], scale: f32, (w, h): (u32, u32)) -> Result<Vec<[u32; 4]>, String> {
    let whole = |v: f32, max: u32| {
        let px = (f64::from(v) * f64::from(scale)).round();
        (px.is_finite() && px >= 0.0 && px <= f64::from(max)).then_some(px as u32)
    };
    crops.iter().map(|c| {
        let [x, y, cw, ch] = *c;
        let outside = || format!("--crop {x},{y},{cw},{ch} is outside the {w}x{h} frame");
        let (x, y) = (whole(x, w).ok_or_else(outside)?, whole(y, h).ok_or_else(outside)?);
        let (cw, ch) = (whole(cw, w).ok_or_else(outside)?, whole(ch, h).ok_or_else(outside)?);
        let fits = cw > 0 && ch > 0
            && x.checked_add(cw).is_some_and(|right| right <= w)
            && y.checked_add(ch).is_some_and(|bottom| bottom <= h);
        fits.then_some([x, y, cw, ch]).ok_or_else(outside)
    }).collect()
}

/// Tiles `--strip`'s frames, `cols` to a row, into one PNG.
#[doc(hidden)] pub fn write_strip(p: &std::path::Path, strip: &[Vec<u8>], (wp, hp): (u32, u32), crops_px: &[[u32; 4]], gap: u32, cols: usize) -> Result<(), String> {
    if strip.is_empty() { return Ok(()); }
    let Some((sw, sh, img)) = tiled_strip(strip, (wp, hp), crops_px, gap, cols) else {
        return Err(path_error(p, &"the strip is too large to build"));
    };
    write_png(p, sw, sh, &img).map_err(|e| path_error(p, &e))
}

/// `"<path>: <detail>"`, outlined off `write_strip`'s success path.
#[cold]
#[inline(never)]
fn path_error(p: &std::path::Path, detail: &dyn std::fmt::Display) -> String {
    format!("{}: {detail}", p.display())
}

/// The whole strip's pixels, or None when its size or an offset cannot be held: every product
/// and sum is checked, so an absurd `--cols`, frame count or crop cannot wrap and slice
/// somewhere else.
fn tiled_strip(strip: &[Vec<u8>], (wp, hp): (u32, u32), crops_px: &[[u32; 4]], gap: u32, cols: usize) -> Option<(u32, u32, Vec<u8>)> {
    let (cw, ch) = tile_size(wp, hp, crops_px, gap);
    let cols = u64::try_from(strip.len().min(cols.max(1))).ok()?;
    let rows = u64::try_from(strip.len()).ok()?.div_ceil(cols);
    let gap = u64::from(gap);
    let sw = cols.checked_mul(u64::from(cw))?.checked_add(cols.saturating_sub(1).checked_mul(gap)?)?;
    let sh = rows.checked_mul(u64::from(ch))?.checked_add(rows.saturating_sub(1).checked_mul(gap)?)?;
    let (sw, sh) = (u32::try_from(sw).ok()?, u32::try_from(sh).ok()?);
    let mut img: Vec<u8> = [128, 128, 128, 255].repeat((sw as usize).checked_mul(sh as usize)?);
    for (i, f) in strip.iter().enumerate() {
        let i = u64::try_from(i).ok()?;
        let (cx, cy) = ((i % cols).checked_mul(u64::from(cw).checked_add(gap)?)?, (i / cols).checked_mul(u64::from(ch).checked_add(gap)?)?);
        for y in 0..u64::from(ch) {
            let dst = usize::try_from(cy.checked_add(y)?.checked_mul(u64::from(sw))?.checked_add(cx)?).ok()?.checked_mul(4)?;
            let src = usize::try_from(y.checked_mul(u64::from(cw))?).ok()?.checked_mul(4)?;
            let row = usize::try_from(u64::from(cw)).ok()?.checked_mul(4)?;
            img.get_mut(dst..dst.checked_add(row)?)?.copy_from_slice(f.get(src..src.checked_add(row)?)?);
        }
    }
    Some((sw, sh, img))
}

#[doc(hidden)] pub fn tile_size(w: u32, h: u32, crops: &[[u32; 4]], gap: u32) -> (u32, u32) {
    if crops.is_empty() {
        return (w, h);
    }
    let cw = crops.iter().map(|c| c[2]).max().unwrap_or(w);
    let ch = crops.iter().fold(0u32, |sum, c| sum.saturating_add(c[3]))
        .saturating_add(gap.saturating_mul(u32::try_from(crops.len().saturating_sub(1)).unwrap_or(u32::MAX)));
    (cw, ch)
}

/// The crops of one frame stacked vertically (the whole frame when there are none).
#[doc(hidden)] pub fn tile(px: &[u8], w: u32, h: u32, crops: &[[u32; 4]], gap: u32) -> Vec<u8> {
    if crops.is_empty() {
        return px.to_vec();
    }
    tiled(px, w, h, crops, gap).unwrap_or_default()
}

/// One frame's crops, or None when a rect does not fit or an offset cannot be held. `--crop`
/// is checked before this, and a caller that hands over a bad rect gets an empty tile, not a
/// bare `assert!` in release or a wrap in debug.
fn tiled(px: &[u8], w: u32, h: u32, crops: &[[u32; 4]], gap: u32) -> Option<Vec<u8>> {
    // Every rect is checked before the tile is sized, so a bad one costs nothing to reject.
    for &[x, y, cw, ch] in crops {
        let fits = cw > 0 && ch > 0
            && x.checked_add(cw).is_some_and(|right| right <= w)
            && y.checked_add(ch).is_some_and(|bottom| bottom <= h);
        if !fits { return None; }
    }
    let (tw, th) = tile_size(w, h, crops, gap);
    let mut out: Vec<u8> = [128, 128, 128, 255].repeat((tw as usize).checked_mul(th as usize)?);
    let (wu, twu, gapu) = (w as usize, tw as usize, gap as usize);
    let mut oy = 0usize;
    for &[x, y, cw, ch] in crops {
        let (x, y, cw, ch) = (x as usize, y as usize, cw as usize, ch as usize);
        let row = cw.checked_mul(4)?;
        for r in 0..ch {
            let src = y.checked_add(r)?.checked_mul(wu)?.checked_add(x)?.checked_mul(4)?;
            let dst = oy.checked_add(r)?.checked_mul(twu)?.checked_mul(4)?;
            out.get_mut(dst..dst.checked_add(row)?)?.copy_from_slice(px.get(src..src.checked_add(row)?)?);
        }
        oy = oy.checked_add(ch)?.checked_add(gapu)?;
    }
    Some(out)
}
