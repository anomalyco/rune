//! `RUNE_LOOP_CHECK=2` (desktop): a loop-only frame's picture against the whole frame's. After a
//! loop-only frame redraws its rectangles into the kept texture (`draw_armed`), the same instances
//! are drawn whole into a scratch texture in the same encoder and both are copied out; the next
//! frame of any kind (`damage_drawn`, once the encoding frame was submitted), or the next loop-only
//! frame (`arm_loop`), or the renderer going away, reads them back and compares every pixel, so the
//! last check of a run is compared too. This reaches what the
//! instance comparison (`RUNE_LOOP_CHECK=1`) can't: `arm_loop`'s rectangles, the culled redraw
//! inside them, and so the present rectangles, which are the same rectangles. Stalls on the
//! readback; a diagnostic only. Unset, it costs one `OnceLock` read per loop-only frame.
//!
//! Each check prints a line when any pixel differs (how many, by more than 2 of 255 in a channel,
//! their bounds, and the frame's rectangles), and every 240 checks a running count. A differing check
//! is noted for the whole process (`failed`): the process then ends with exit code 3, whether it
//! exits fast or in order (`quit::end_process`, `event_loop::run_configured`).

use super::*;

/// A check found a differing picture, in any window, at any time in this process.
static FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `RUNE_LOOP_CHECK=2` is set and a check found a differing picture: the process's exit code is 3.
pub fn failed() -> bool { on() && FAILED.load(std::sync::atomic::Ordering::Relaxed) }

/// frame-profile, `RUNE_LOOP_CHECK_SPOIL=1`: loop-only frames skip their redraw (`draw_armed`).
#[cfg(feature = "frame-profile")]
pub fn spoiled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUNE_LOOP_CHECK_SPOIL").is_some_and(|v| v == "1"))
}

pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUNE_LOOP_CHECK").is_some_and(|v| v == "2"))
}

/// The scratch target, the two readback buffers, and what the last encode left in them.
pub struct Check {
    device: rune_gpu::Device,
    size: (u32, u32),
    format: rune_gpu::TextureFormat,
    texture: rune_staging::OwnedTexture,
    view: rune_gpu::TextureView,
    kept: rune_staging::Readback,
    whole: rune_staging::Readback,
    /// The rectangles of the frame whose pictures the buffers hold, and how many frames have ended
    /// since it encoded them (1: its own, not yet submitted; 2: submitted).
    pending: Option<(Vec<[u32; 4]>, u8)>,
    checks: u64,
    differ: u64,
}

impl Check {
    fn new(device: &rune_gpu::Device, size: (u32, u32), format: rune_gpu::TextureFormat, view_format: rune_gpu::TextureFormat) -> Check {
        let texture = rune_staging::OwnedTexture::from(device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("loop pixel check"),
            size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
            view_formats: &[view_format],
        }));
        let view = texture.create_view(&rune_gpu::TextureViewDescriptor { format: Some(view_format), ..Default::default() });
        let kept = rune_staging::Readback::new(device, "loop pixel check: kept", size.0, size.1, 4);
        let whole = rune_staging::Readback::new(device, "loop pixel check: whole", size.0, size.1, 4);
        Check { device: device.clone(), size, format, texture, view, kept, whole, pending: None, checks: 0, differ: 0 }
    }

    /// Reads back and compares what the last loop-only frame left, if anything.
    fn resolve(&mut self) {
        let Some((rects, _)) = self.pending.take() else { return };
        let device = self.device.clone();
        let (a, b) = (self.kept.buffer().slice(..), self.whole.buffer().slice(..));
        a.map_async(rune_gpu::MapMode::Read, |_| {});
        b.map_async(rune_gpu::MapMode::Read, |_| {});
        if rune_gpu::health::poll(&device, rune_gpu::PollType::wait_indefinitely()).is_err() { return; }
        let row = self.kept.padded_row();
        let row_bytes = self.kept.row_bytes();
        let width_bytes = self.size.0 as usize * 4;
        let (mut any, mut far, mut bounds) = (0u64, 0u64, [u32::MAX, u32::MAX, 0, 0]);
        {
            let (Ok(ka), Ok(wb)) = (a.get_mapped_range(), b.get_mapped_range()) else {
                self.kept.buffer().unmap();
                self.whole.buffer().unmap();
                return;
            };
            for y in 0..self.size.1 {
                let at = (y * row) as usize;
                let (kr, wr) = (&ka[at..at + row_bytes], &wb[at..at + row_bytes]);
                if kr == wr { continue; }
                // Whole `[u8; 4]` pixels: no per-channel slice bounds checks in the per-pixel loop.
                let kp = kr[..width_bytes].as_chunks::<4>().0;
                let wp = wr[..width_bytes].as_chunks::<4>().0;
                for (x, (p, q)) in kp.iter().zip(wp).enumerate() {
                    if p == q { continue; }
                    any += 1;
                    if p.iter().zip(q).any(|(u, v)| u.abs_diff(*v) > 2) {
                        far += 1;
                        let x = x as u32;
                        bounds = [bounds[0].min(x), bounds[1].min(y), bounds[2].max(x + 1), bounds[3].max(y + 1)];
                    }
                }
            }
        }
        self.kept.buffer().unmap();
        self.whole.buffer().unmap();
        self.checks += 1;
        if any > 0 {
            self.differ += 1;
            FAILED.store(true, std::sync::atomic::Ordering::Relaxed);
            rune_core::eprintln_lossy!("rune: loop pixel check: {any} pixels differ from the whole frame, {far} by more than 2/255{}; the frame's rectangles {rects:?}",
                if far > 0 { format!(" within {bounds:?}") } else { String::new() });
        }
        if self.checks.is_multiple_of(240) { rune_core::eprintln_lossy!("rune: loop pixel check: {} loop-only frames compared with whole frames, {} differ", self.checks, self.differ); }
    }
}

impl Check {
    /// A frame ended (`damage_drawn`, before its submit): the pictures the frame before it copied
    /// out are on the GPU's queue by now, and are compared.
    pub fn frame_ended(&mut self) {
        let Some((_, age)) = self.pending.as_mut() else { return };
        *age += 1;
        if *age >= 2 { self.resolve(); }
    }
}

impl Drop for Check {
    fn drop(&mut self) {
        self.resolve();
        if self.checks > 0 { rune_core::eprintln_lossy!("rune: loop pixel check: {} loop-only frames compared with whole frames, {} differ (at the end)", self.checks, self.differ); }
    }
}

impl Renderer {
    /// `arm_loop`'s part: compares the last loop-only frame's pictures, and has a scratch target
    /// for this frame's.
    pub fn pixel_check_arm(&self, device: &rune_gpu::Device, size: (u32, u32), format: rune_gpu::TextureFormat) {
        // Resolving waits on the GPU and `Check::new` creates textures: never hold the damage lock.
        let mut pixel = self.lock_damage().pixel.take();
        if let Some(c) = pixel.as_mut() {
            c.resolve();
        }
        if pixel.as_ref().is_none_or(|c| c.size != size || c.format != format) {
            drop(pixel);
            pixel = Some(Check::new(device, size, format, self.format));
        }
        let stale = {
            let mut d = self.lock_damage();
            d.looped = true;
            if d.pixel.as_ref().is_none_or(|c| c.size != size || c.format != format) {
                d.pixel.replace(pixel.expect("fresh or matching Check"))
            } else {
                pixel
            }
        };
        drop(stale);
    }

    /// `draw_armed`'s part, after a loop-only frame redrew `kept`: the whole frame into the scratch
    /// target, and both copied out for the next `pixel_check_arm`.
    /// `hook`: an opted-in compositor's (`Compositor::partial_frames`), whose effect slots the
    /// whole frame paints as its partial one did.
    pub fn pixel_check_encode(&self, encoder: &mut rune_gpu::CommandEncoder, c: &mut Check, kept: &rune_gpu::Texture, clear: [f32; 4], rects: &[[u32; 4]], hook: Option<&mut EffectBackdropHook<'_>>) {
        if (kept.width(), kept.height()) != c.size { return; }
        let clear = rune_gpu::Color { r: clear[0] as f64, g: clear[1] as f64, b: clear[2] as f64, a: clear[3] as f64 };
        match hook {
            Some(hook) => {
                self.encode_layers_with_backdrop(encoder, hook);
                let _ = self.draw_target_range_with_timed(encoder, &c.view, self.format, rune_gpu::LoadOp::Clear(clear), 0..self.count, hook, None, false, false);
            }
            None => {
                let _ = self.draw_load_inner(encoder, &c.view, rune_gpu::LoadOp::Clear(clear), None, false, false);
            }
        }
        c.kept.copy_from(encoder, kept);
        c.whole.copy_from(encoder, &c.texture);
        c.pending = Some((rects.to_vec(), 0));
    }
}
