//! Non-blocking GPU offscreen rendering and async staging readback for isolated element
//! subtrees (`Tx::capture_subtree`).

use std::sync::{Arc, Mutex};

#[doc(hidden)] pub type SubtreeCapture = rune_render_core::SubtreeCapture<crate::text::FontSmoothing>;

use super::{Gpu, Renderer};

/// A completed or immediately failed subtree capture paired with its runtime-owned request ID.
#[doc(hidden)] pub type SubtreeReadbackResult = (u64, Result<crate::Pixels, String>);

#[cold]
#[inline(never)]
fn oversize(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

/// One GPU subtree capture awaiting its non-blocking `map_async` readback completion.
#[doc(hidden)] pub struct InFlightCapture {
    id: u64,
    readback: rune_staging::Readback,
    bgra: bool,
    srgb_target: bool,
    status: Arc<Mutex<Option<Result<(), String>>>>,
}

/// Non-blocking queue of in-flight GPU subtree captures owned by a live host (window, overlay, or
/// web GPU canvas).
#[derive(Default)]
#[doc(hidden)] pub struct SubtreeReadbackQueue {
    in_flight: Vec<InFlightCapture>,
}

impl SubtreeReadbackQueue {
    #[inline]
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.in_flight.is_empty()
    }

    #[must_use]
    #[doc(hidden)] pub fn submit(
        &mut self,
        gpu: &Gpu,
        renderer: &mut Renderer,
        images: &mut crate::pixels::ImageAtlas,
        atlas: &mut crate::text::Atlas,
        prepared: &[(u64, SubtreeCapture)],
        wake: impl Fn() + Send + Sync + Clone + 'static,
    ) -> Vec<SubtreeReadbackResult> {
        let mut immediate = Vec::new();
        let max_dim = renderer.max_texture_dim();
        for (id, capture) in prepared {
            if gpu.is_lost() {
                immediate.push((*id, Err("GPU device lost".into())));
                continue;
            }
            let (w, h) = capture.size;
            if w == 0 || h == 0 {
                immediate.push((*id, Err("subtree capture has zero size".into())));
                continue;
            }
            if w > max_dim || h > max_dim {
                immediate.push((
                    *id,
                    Err(oversize(format_args!(
                        "subtree capture ({w}x{h}) exceeds GPU max texture size {max_dim}"
                    ))),
                ));
                continue;
            }
            let target_format = renderer.subtree_target_format(capture.srgb_blend);
            let bgra = matches!(
                target_format,
                rune_gpu::TextureFormat::Bgra8Unorm | rune_gpu::TextureFormat::Bgra8UnormSrgb
            );
            let srgb_target = target_format.is_srgb();
            let readback = renderer.render_subtree_to_readback(
                &gpu.device,
                &gpu.queue,
                images,
                atlas,
                capture,
                target_format,
            );
            let status: Arc<Mutex<Option<Result<(), String>>>> = Arc::new(Mutex::new(None));
            let slot = status.clone();
            let wake_map = wake.clone();
            readback
                .buffer()
                .slice(..)
                .map_async(rune_gpu::MapMode::Read, move |res| {
                    let outcome = res.map_err(|e| format!("GPU readback failed: {e}"));
                    *crate::sync::lock_unpoisoned(&slot) = Some(outcome);
                    wake_map();
                });
            let wake_done = wake.clone();
            gpu.queue.on_submitted_work_done(wake_done);
            self.in_flight.push(InFlightCapture {
                id: *id,
                readback,
                bgra,
                srgb_target,
                status,
            });
        }
        immediate
    }

    #[must_use]
    #[doc(hidden)] pub fn poll(
        &mut self,
        device: Option<&rune_gpu::Device>,
        gpu_lost: bool,
    ) -> Vec<SubtreeReadbackResult> {
        if self.in_flight.is_empty() {
            return Vec::new();
        }
        if gpu_lost
            || device.is_some_and(|device| {
                matches!(
                    rune_gpu::health::poll(device, rune_gpu::PollType::Poll),
                    Err(rune_gpu::health::PollFailed::Lost)
                )
            })
        {
            return self
                .in_flight
                .drain(..)
                .map(|item| (item.id, Err("GPU device lost".into())))
                .collect();
        }
        let mut completed = Vec::new();
        let mut i = 0;
        while i < self.in_flight.len() {
            let ready = crate::sync::lock_unpoisoned(&self.in_flight[i].status).take();
            let Some(res) = ready else {
                i += 1;
                continue;
            };
            let item = self.in_flight.remove(i);
            let outcome = match res {
                Ok(()) => match item.readback.try_take_mapped() {
                    Some(mut rgba) => {
                        super::surface_alpha::premul_to_straight_rgba(
                            &mut rgba,
                            item.bgra,
                            item.srgb_target,
                        );
                        let pixels = crate::Pixels::new();
                        pixels.set(item.readback.width(), item.readback.height(), rgba);
                        Ok(pixels)
                    }
                    None => Err("GPU readback buffer was not mapped".into()),
                },
                Err(err) => Err(err),
            };
            completed.push((item.id, outcome));
        }
        completed
    }

    #[must_use]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn fail_all(&mut self, reason: &str) -> Vec<SubtreeReadbackResult> {
        self.in_flight
            .drain(..)
            .map(|item| (item.id, Err(reason.to_owned())))
            .collect()
    }
}
