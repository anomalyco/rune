//! Evidence for a finding: a high-precision dump of tracks, viewport history, and frame wake
//! state around it, plus a contact strip of its frames.

use std::fmt::Write as _;

use super::paint::{self, CHANNELS, Paint};
use super::Recording;
#[cfg(feature = "png")]
use super::Snap;

fn paint_line(p: &Paint) -> String {
    let mut out = String::new();
    for ch in CHANNELS {
        let v = paint::value(p, ch.name);
        let quiet = matches!(v.as_str(), "none" | "0.0" | "#00000000") || v.ends_with("00") && v.len() == 9;
        if !quiet {
            write!(out, " {}={v}", ch.name).ok();
        }
    }
    write!(out, " z={}", p.rank).ok();
    if p.intent != 0 {
        write!(out, " intent={:#x}", p.intent).ok();
    }
    if p.own_intent != 0 {
        write!(out, " own_intent={:#x}", p.own_intent).ok();
    }
    if p.instant {
        out += " instant";
    }
    out
}

/// Frames `from..to` of every track (and viewport) whose path contains `filter`, one line per
/// frame with 3-decimal coordinates, ancestor clip, effective opacity, draw order, velocity/epoch,
/// preserved clip/unmount losses, and post-keep scroll viewport state.
pub fn dump(rec: &Recording, filter: &str, from: usize, to: usize) -> String {
    let mut out = String::new();
    if !rec.frame_meta.is_empty() && filter.is_empty() {
        writeln!(out, "# frames").ok();
        let end = to.min(rec.frames);
        for k in from.min(end)..end {
            if let Some(m) = rec.frame_meta.get(k) {
                write!(
                    out,
                    "  {k:4} t={:.4}s scale={:.2} awake={} anim={}",
                    m.timestamp_s,
                    m.scale,
                    u8::from(rec.awake.get(k).copied().unwrap_or(false)),
                    u8::from(m.animating),
                )
                .ok();
                if let Some(step) = &m.script_step {
                    write!(out, " step={step:?}").ok();
                }
                if let Some(why) = &m.wake_reason {
                    write!(out, " wake_why={why}").ok();
                }
                if let Some(dl) = m.wake_deadline_s {
                    write!(out, " deadline={dl:.4}s").ok();
                }
                out.push('\n');
            }
        }
    }

    let mut vp_paths: Vec<&str> = rec
        .scroll_tracks
        .iter()
        .flatten()
        .map(|s| s.path.as_str())
        .filter(|p| p.contains(filter))
        .collect();
    vp_paths.sort_unstable();
    vp_paths.dedup();
    for vp in vp_paths {
        writeln!(out, "viewport {vp}").ok();
        let end = to.min(rec.scroll_tracks.len());
        for k in from.min(end)..end {
            if let Some(s) = rec.scroll_tracks[k].iter().find(|s| s.path == vp) {
                write!(
                    out,
                    "  {k:4} off={:.3} raw={:.3} max={:.3} pinned={} slack={:.3} keep={:+.3} in={:+.3}",
                    s.offset_y,
                    s.raw_offset_y,
                    s.max_y,
                    u8::from(s.pinned),
                    s.slack_y,
                    s.committed_keep_y,
                    s.input_delta_y,
                )
                .ok();
                if let Some(th) = s.painted_thumb {
                    write!(out, " thumb=[{:.3} {:.3} {:.3} {:.3}]", th[0], th[1], th[2], th[3]).ok();
                }
                out.push('\n');
            }
        }
    }

    for t in rec.tracks.iter().filter(|t| t.path.contains(filter) || t.semantic_id.contains(filter)) {
        writeln!(out, "{} (id={})", t.path, t.semantic_id).ok();
        for (j, (k, s)) in t.frames.iter().enumerate().filter(|(_, f)| f.0 >= from && f.0 < to) {
            write!(
                out,
                "  {k:4} [{:8.3} {:8.3} {:7.3} {:7.3}] vis [{:8.3} {:8.3} {:7.3} {:7.3}] op {:.4} eff {:.4} sc {:.3} {:02b}",
                s.rect[0], s.rect[1], s.rect[2], s.rect[3],
                s.vis[0], s.vis[1], s.vis[2], s.vis[3],
                s.op, s.effective_op(), s.scale, s.flags,
            )
            .ok();
            if !s.clip[0].is_nan() {
                write!(out, " clip=[{:.3} {:.3} {:.3} {:.3}]", s.clip[0], s.clip[1], s.clip[2], s.clip[3]).ok();
            }
            if rec.instant.get(*k) == Some(&true) {
                out += " INSTANT";
            }
            if let Some(pose) = t.poses.get(j).and_then(Option::as_ref)
                && (pose.spring_id != 0 || pose.transition_epoch != 0)
            {
                write!(out, " vy={:+.2} ep={}", pose.velocity[1], pose.transition_epoch).ok();
            }
            if let Some(p) = t.paint.get(j).and_then(Option::as_ref) {
                out += &paint_line(p);
            } else if s.draw_order != 0 {
                write!(out, " z={}", s.draw_order).ok();
            }
            out.push('\n');
        }
        for &(lk, prev) in t.lost_samples.iter().filter(|(lk, _)| *lk >= from && *lk < to) {
            if t.at(lk).is_none() {
                writeln!(
                    out,
                    "  {lk:4} <unmounted; last live @{}: [{:.3} {:.3} {:.3} {:.3}] vis [{:.3} {:.3} {:.3} {:.3}] eff {:.4}>",
                    lk.saturating_sub(1),
                    prev.rect[0], prev.rect[1], prev.rect[2], prev.rect[3],
                    prev.vis[0], prev.vis[1], prev.vis[2], prev.vis[3],
                    prev.effective_op(),
                )
                .ok();
            }
        }
    }
    out
}

#[cfg(feature = "png")]
const Z: f32 = 0.25;
#[cfg(feature = "png")]
const SWATCH: u32 = 10;

/// RGB8 contact-sheet image returned by [`sheet`].
#[cfg(feature = "png")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SheetImage {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

#[cfg(feature = "png")]
impl SheetImage {
    fn from_pixel(width: u32, height: u32, rgb: [u8; 3]) -> Self {
        let len = (width as usize).saturating_mul(height as usize).saturating_mul(3);
        let mut data = vec![0u8; len];
        for px in data.as_chunks_mut::<3>().0 {
            *px = rgb;
        }
        Self { width, height, data }
    }

    #[inline]
    pub fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    pub fn height(&self) -> u32 {
        self.height
    }

    #[inline]
    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    #[inline]
    pub fn as_raw(&self) -> &[u8] {
        &self.data
    }

    #[inline]
    pub fn into_raw(self) -> Vec<u8> {
        self.data
    }

    #[inline]
    pub fn get_pixel(&self, x: u32, y: u32) -> [u8; 3] {
        let off = ((y as usize) * (self.width as usize) + (x as usize)) * 3;
        [self.data[off], self.data[off + 1], self.data[off + 2]]
    }

    #[inline]
    fn put_pixel(&mut self, x: u32, y: u32, rgb: [u8; 3]) {
        let off = ((y as usize) * (self.width as usize) + (x as usize)) * 3;
        self.data[off..off + 3].copy_from_slice(&rgb);
    }

    #[inline]
    fn get_pixel_mut(&mut self, x: u32, y: u32) -> &mut [u8] {
        let off = ((y as usize) * (self.width as usize) + (x as usize)) * 3;
        &mut self.data[off..off + 3]
    }

    /// Writes this contact sheet as an 8-bit sRGB PNG to `path`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn save(&self, path: impl AsRef<std::path::Path>) -> std::io::Result<()> {
        let path = path.as_ref();
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        let file = std::io::BufWriter::new(std::fs::File::create(path)?);
        let mut enc = png::Encoder::new(file, self.width, self.height);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
        let mut writer = enc.write_header().map_err(std::io::Error::other)?;
        writer.write_image_data(&self.data).map_err(std::io::Error::other)?;
        writer.finish().map_err(std::io::Error::other)?;
        Ok(())
    }
}

/// A contact strip of frames `at-4..=at+4`: the composited window (see `raster`), every
/// element's visible rect as an outline over it, as strong as its opacity, `focus`'s in red.
/// Under each frame, a swatch per colour `focus` paints (fill, border, text, shadow, gradient,
/// outline), so the colour that broke shows frame by frame. Secondary evidence: the findings are
/// the gate.
#[cfg(feature = "png")]
pub fn sheet(rec: &Recording, at: usize, focus: &str) -> SheetImage {
    let (w, h) = ((rec.size.0 * Z) as u32, (rec.size.1 * Z) as u32);
    let frames: Vec<usize> = (at.saturating_sub(4)..=at + 4).filter(|&k| k < rec.frames).collect();
    let gap = 6;
    let hot = |path: &str| !focus.is_empty() && path.contains(focus);
    let used: Vec<usize> = (0..paint::COLORS)
        .filter(|&c| {
            rec.tracks.iter().filter(|t| hot(&t.path)).any(|t| {
                frames
                    .iter()
                    .any(|&k| t.paint_at(k).is_some_and(|p| p.colors[c].a > 0.02))
            })
        })
        .collect();
    let strip = used.len() as u32 * (SWATCH + 2);
    let bg = [16, 18, 22];
    let mut img = SheetImage::from_pixel((w + gap) * frames.len() as u32, h + strip + 4, bg);
    let srgb = |c: crate::color::Color| {
        [c.r, c.g, c.b].map(|v| (crate::color::srgb_encode(v.clamp(0.0, 1.0)) * 255.0).round() as u8)
    };
    for (col, &k) in frames.iter().enumerate() {
        let x0 = col as u32 * (w + gap);
        if let Some(g) = rec.grids.get(k).and_then(|g| g.as_deref()) {
            for py in 0..h {
                for px in 0..w {
                    let (cx, cy) = (
                        ((px as f32 / Z) / super::raster::CELL) as usize,
                        ((py as f32 / Z) / super::raster::CELL) as usize,
                    );
                    if cx < g.w && cy < g.h {
                        img.put_pixel(x0 + px, py, srgb(g.color(cy * g.w + cx)));
                    }
                }
            }
        }
        if k == at {
            for x in x0..x0 + w {
                img.put_pixel(x, 0, [255, 210, 80]);
            }
        }
        for t in &rec.tracks {
            let Some(s) = t.at(k) else { continue };
            outline(&mut img, x0, (w, h), s, hot(&t.path));
        }
        let focus_paint = rec.tracks.iter().filter(|t| hot(&t.path)).find_map(|t| t.paint_at(k));
        for (row, &c) in used.iter().enumerate() {
            let Some(p) = focus_paint else { continue };
            let y = h + 4 + row as u32 * (SWATCH + 2);
            for py in 0..SWATCH {
                for px in 0..w.min(80) {
                    let under = if (px / 5 + py / 5) % 2 == 0 {
                        crate::color::Color::BLACK
                    } else {
                        crate::color::Color::WHITE
                    };
                    let [r, g, b, _] = crate::color::over(p.colors[c].premul(1.0), under.premul(1.0));
                    img.put_pixel(x0 + px, y + py, srgb(crate::color::Color { r, g, b, a: 1.0 }));
                }
            }
        }
    }
    img
}

#[cfg(feature = "png")]
fn outline(img: &mut SheetImage, x0: u32, (w, h): (u32, u32), s: &Snap, hot: bool) {
    let a = s.effective_op().clamp(0.0, 1.0) * if hot { 1.0 } else { 0.5 };
    let ink = if hot { [255.0, 70.0, 70.0] } else { [200.0, 205.0, 215.0] };
    let [x, y, rw, rh] = s.vis.map(|v| v * Z);
    if rw < 1.0 || rh < 1.0 {
        return;
    }
    let mut plot = |px: f32, py: f32| {
        let (px, py) = (px as u32, py as u32);
        if px >= w || py >= h {
            return;
        }
        let p = img.get_pixel_mut(x0 + px, py);
        for (px, c) in p.iter_mut().zip(ink) {
            *px = (*px as f32 * (1.0 - a) + c * a) as u8;
        }
    };
    for i in 0..rw as u32 {
        plot(x + i as f32, y);
        plot(x + i as f32, y + rh - 1.0);
    }
    for i in 0..rh as u32 {
        plot(x, y + i as f32);
        plot(x + rw - 1.0, y + i as f32);
    }
}