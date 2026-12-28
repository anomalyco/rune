//! Non-blocking GPU offscreen rendering and async staging readback for isolated element
//! subtrees (`Tx::capture_subtree` and `Tx::capture_subtree_with`).

use std::sync::{Arc, Mutex};

#[doc(hidden)] pub type SubtreeCapture = rune_runtime::render::SubtreeCapture;

use super::{Gpu, Renderer};

/// A completed or immediately failed subtree capture paired with its runtime-owned request ID.
#[doc(hidden)] pub type SubtreeReadbackResult = (u64, Result<crate::Pixels, String>);

/// One prepared subtree capture ready for [`SubtreeReadbackQueue::submit_prepared`]:
/// `(id, capture, max_bytes, allow_tiling)`.
#[doc(hidden)] pub type PreparedSubtreeReadback = (u64, SubtreeCapture, u64, bool);

type MapStatus = Arc<Mutex<Option<Result<(), String>>>>;

#[cold]
#[inline(never)]
fn oversize(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

/// Shifts a `SubtreeCapture` containing native surfaces onto `tile` without culling instances so
/// every `SurfaceDraw::before_instance` index stays aligned with the instance stream.
#[cfg(feature = "native-surface")]
fn shifted_tile_with_surfaces(
    capture: &SubtreeCapture,
    tile: rune_paint::CaptureTile,
) -> SubtreeCapture {
    let mut out = capture.clone();
    out.paint.size = (tile.width, tile.height);
    if tile.x == 0 && tile.y == 0 {
        return out;
    }
    let (dx, dy) = (-(tile.x as f32), -(tile.y as f32));
    for inst in &mut out.paint.instances {
        inst.translate(dx, dy);
    }
    for surf in &mut out.surfaces {
        surf.rect[0] += dx;
        surf.rect[1] += dy;
        for (edge, d) in surf.clip.iter_mut().zip([dx, dy, dx, dy]) {
            if edge.is_finite() {
                *edge += d;
            }
        }
    }
    macro_rules! shift_draws {
        ($draws:expr) => {
            for d in &mut $draws {
                d.translate(dx, dy);
                if let Some(inst) = out.paint.instances.get_mut(d.layer_instance as usize) {
                    inst.uv = rune_render_core::pack_u64_f32(d.state_hash);
                }
            }
        };
    }
    shift_draws!(out.paint.element_shaders);
    shift_draws!(out.paint.layer_masks);
    shift_draws!(out.paint.layer_motion_blurs);
    shift_draws!(out.paint.layer_scroll_fade_blurs);
    shift_draws!(out.paint.layer_drop_shadows);
    shift_draws!(out.paint.layer_render_effects);
    for d in &mut out.paint.effect_backdrops {
        d.translate(dx, dy);
    }
    out
}

/// Resolves a pending `map_async` slot with `Err` and wakes the host if the GPU backend drops the
/// callback without invoking it (for example on device loss, shutdown, or cancellation).
struct MapCallbackGuard<W: Fn() + Send + Sync + 'static> {
    slot: MapStatus,
    wake: W,
    completed: bool,
}

impl<W: Fn() + Send + Sync + 'static> MapCallbackGuard<W> {
    fn new(slot: MapStatus, wake: W) -> Self {
        Self { slot, wake, completed: false }
    }

    fn finish(mut self, outcome: Result<(), String>) {
        self.completed = true;
        *crate::sync::lock_unpoisoned(&self.slot) = Some(outcome);
        (self.wake)();
    }
}

impl<W: Fn() + Send + Sync + 'static> Drop for MapCallbackGuard<W> {
    fn drop(&mut self) {
        if self.completed || Arc::get_mut(&mut self.slot).is_some() {
            return;
        }
        let should_wake = {
            let mut guard = crate::sync::lock_unpoisoned(&self.slot);
            if guard.is_none() {
                *guard = Some(Err("GPU readback callback was dropped without firing".into()));
                true
            } else {
                false
            }
        };
        if should_wake {
            (self.wake)();
        }
    }
}

fn enqueue_readback_map(
    readback: &rune_staging::Readback,
    wake: impl Fn() + Send + Sync + 'static,
) -> MapStatus {
    let status: MapStatus = Arc::new(Mutex::new(None));
    let guard = MapCallbackGuard::new(status.clone(), wake);
    readback
        .buffer()
        .slice(..)
        .map_async(rune_gpu::MapMode::Read, move |res| {
            guard.finish(res.map_err(|e| format!("GPU readback failed: {e}")));
        });
    status
}

struct InFlightTile {
    tile: rune_paint::CaptureTile,
    readback: rune_staging::Readback,
    status: MapStatus,
}

enum InFlightKind {
    Single {
        id: u64,
        readback: rune_staging::Readback,
        bgra: bool,
        srgb_target: bool,
        status: MapStatus,
    },
    Tiled {
        id: u64,
        width: u32,
        height: u32,
        bgra: bool,
        srgb_target: bool,
        remaining: usize,
        stitched: Vec<u8>,
        tiles: Vec<Option<InFlightTile>>,
    },
}

/// One GPU subtree capture awaiting its non-blocking `map_async` readback completion.
#[doc(hidden)] pub struct InFlightCapture(InFlightKind);

impl InFlightCapture {
    fn id(&self) -> u64 {
        match &self.0 {
            InFlightKind::Single { id, .. } | InFlightKind::Tiled { id, .. } => *id,
        }
    }
}

struct SubmitTarget<'a> {
    gpu: &'a Gpu,
    renderer: &'a mut Renderer,
    images: &'a mut crate::pixels::ImageAtlas,
    atlas: &'a mut crate::text::Atlas,
}

struct SubmitRequest<'a> {
    id: u64,
    capture: &'a SubtreeCapture,
    max_bytes: u64,
    allow_tiling: bool,
    max_dim: u32,
}

struct WakeHooks<'a> {
    enqueue_map: &'a mut dyn FnMut(&rune_staging::Readback) -> MapStatus,
    on_work_done: &'a mut dyn FnMut(&rune_gpu::Queue),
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
    #[inline]
    #[doc(hidden)] pub fn submit(
        &mut self,
        gpu: &Gpu,
        renderer: &mut Renderer,
        images: &mut crate::pixels::ImageAtlas,
        atlas: &mut crate::text::Atlas,
        prepared: &[(u64, SubtreeCapture)],
        wake: impl Fn() + Send + Sync + Clone + 'static,
    ) -> Vec<SubtreeReadbackResult> {
        let mut target = SubmitTarget { gpu, renderer, images, atlas };
        let mut hooks = WakeHooks {
            enqueue_map: &mut |readback| enqueue_readback_map(readback, wake.clone()),
            on_work_done: &mut |queue| queue.on_submitted_work_done(wake.clone()),
        };
        self.submit_dyn(&mut target, prepared, &mut hooks)
    }

    #[must_use]
    #[inline]
    #[doc(hidden)] pub fn submit_prepared(
        &mut self,
        gpu: &Gpu,
        renderer: &mut Renderer,
        images: &mut crate::pixels::ImageAtlas,
        atlas: &mut crate::text::Atlas,
        prepared: &[PreparedSubtreeReadback],
        wake: impl Fn() + Send + Sync + Clone + 'static,
    ) -> Vec<SubtreeReadbackResult> {
        let max_dim = renderer.max_texture_dim();
        self.submit_prepared_with_max_dim(gpu, renderer, images, atlas, prepared, max_dim, wake)
    }

    #[must_use]
    #[inline]
    #[doc(hidden)] pub fn submit_prepared_with_max_dim(
        &mut self,
        gpu: &Gpu,
        renderer: &mut Renderer,
        images: &mut crate::pixels::ImageAtlas,
        atlas: &mut crate::text::Atlas,
        prepared: &[PreparedSubtreeReadback],
        max_dim: u32,
        wake: impl Fn() + Send + Sync + Clone + 'static,
    ) -> Vec<SubtreeReadbackResult> {
        let mut target = SubmitTarget { gpu, renderer, images, atlas };
        let mut hooks = WakeHooks {
            enqueue_map: &mut |readback| enqueue_readback_map(readback, wake.clone()),
            on_work_done: &mut |queue| queue.on_submitted_work_done(wake.clone()),
        };
        self.submit_prepared_dyn(&mut target, prepared, max_dim, &mut hooks)
    }

    #[inline(never)]
    fn submit_dyn(
        &mut self,
        target: &mut SubmitTarget<'_>,
        prepared: &[(u64, SubtreeCapture)],
        hooks: &mut WakeHooks<'_>,
    ) -> Vec<SubtreeReadbackResult> {
        let mut immediate = Vec::new();
        let max_dim = target.renderer.max_texture_dim().max(1);
        for (id, capture) in prepared {
            let req = SubmitRequest {
                id: *id,
                capture,
                max_bytes: rune_paint::MAX_SUBTREE_CAPTURE_BYTES,
                allow_tiling: false,
                max_dim,
            };
            if let Some(err) = self.submit_one_dyn(target, req, hooks) {
                immediate.push((*id, Err(err)));
            }
        }
        immediate
    }

    #[inline(never)]
    fn submit_prepared_dyn(
        &mut self,
        target: &mut SubmitTarget<'_>,
        prepared: &[PreparedSubtreeReadback],
        max_dim: u32,
        hooks: &mut WakeHooks<'_>,
    ) -> Vec<SubtreeReadbackResult> {
        let mut immediate = Vec::new();
        let tile_dim = max_dim.min(target.renderer.max_texture_dim()).max(1);
        for (id, capture, max_bytes, allow_tiling) in prepared {
            let req = SubmitRequest {
                id: *id,
                capture,
                max_bytes: *max_bytes,
                allow_tiling: *allow_tiling,
                max_dim: tile_dim,
            };
            if let Some(err) = self.submit_one_dyn(target, req, hooks) {
                immediate.push((*id, Err(err)));
            }
        }
        immediate
    }

    #[inline(never)]
    fn submit_one_dyn(
        &mut self,
        target: &mut SubmitTarget<'_>,
        req: SubmitRequest<'_>,
        hooks: &mut WakeHooks<'_>,
    ) -> Option<String> {
        if target.gpu.is_lost() {
            return Some("GPU device lost".into());
        }
        let (w, h) = req.capture.size;
        if w == 0 || h == 0 {
            return Some("subtree capture has zero size".into());
        }
        let cap = req.max_bytes.min(rune_paint::MAX_SUBTREE_CAPTURE_BYTES);
        if rune_paint::checked_capture_bytes(w, h, cap).is_none() {
            return Some(oversize(format_args!(
                "subtree capture ({w}x{h}) exceeds capture byte limit {cap}"
            )));
        }
        let target_format = target.renderer.subtree_target_format(req.capture.srgb_blend);
        let bgra = matches!(
            target_format,
            rune_gpu::TextureFormat::Bgra8Unorm | rune_gpu::TextureFormat::Bgra8UnormSrgb
        );
        let srgb_target = target_format.is_srgb();

        if w <= req.max_dim && h <= req.max_dim {
            let readback = target.renderer.render_subtree_paint_to_readback(
                &target.gpu.device,
                &target.gpu.queue,
                target.images,
                target.atlas,
                req.capture,
                target_format,
            );
            let status = (hooks.enqueue_map)(&readback);
            (hooks.on_work_done)(&target.gpu.queue);
            self.in_flight.push(InFlightCapture(InFlightKind::Single {
                id: req.id,
                readback,
                bgra,
                srgb_target,
                status,
            }));
            return None;
        }

        if !req.allow_tiling {
            let max_dim = req.max_dim;
            return Some(oversize(format_args!(
                "subtree capture ({w}x{h}) exceeds GPU max texture size {max_dim}"
            )));
        }

        let (planned, total_bytes) = match rune_paint::plan_capture_tiles(w, h, req.max_dim, cap) {
            Ok(plan) => plan,
            Err(err) => return Some(err),
        };
        let stitched = match rune_paint::try_alloc_capture_rgba(total_bytes) {
            Ok(buf) => buf,
            Err(err) => return Some(err),
        };
        #[cfg(feature = "native-surface")]
        let culler = req.capture.surfaces.is_empty().then(|| req.capture.tile_culler());
        #[cfg(not(feature = "native-surface"))]
        let culler = req.capture.tile_culler();
        let mut tiles = Vec::with_capacity(planned.len());
        for tile in planned {
            if target.gpu.is_lost() {
                return Some("GPU device lost".into());
            }
            #[cfg(feature = "native-surface")]
            let readback = if let Some(culler) = &culler {
                let tile_capture = culler.shifted_tile(tile.x, tile.y, tile.width, tile.height);
                target.renderer.render_subtree_to_readback(
                    &target.gpu.device,
                    &target.gpu.queue,
                    target.images,
                    target.atlas,
                    &tile_capture,
                    target_format,
                )
            } else {
                let tile_capture = shifted_tile_with_surfaces(req.capture, tile);
                target.renderer.render_subtree_paint_to_readback(
                    &target.gpu.device,
                    &target.gpu.queue,
                    target.images,
                    target.atlas,
                    &tile_capture,
                    target_format,
                )
            };
            #[cfg(not(feature = "native-surface"))]
            let readback = {
                let tile_capture = culler.shifted_tile(tile.x, tile.y, tile.width, tile.height);
                target.renderer.render_subtree_to_readback(
                    &target.gpu.device,
                    &target.gpu.queue,
                    target.images,
                    target.atlas,
                    &tile_capture,
                    target_format,
                )
            };
            let status = (hooks.enqueue_map)(&readback);
            tiles.push(Some(InFlightTile { tile, readback, status }));
        }
        (hooks.on_work_done)(&target.gpu.queue);
        let remaining = tiles.len();
        self.in_flight.push(InFlightCapture(InFlightKind::Tiled {
            id: req.id,
            width: w,
            height: h,
            bgra,
            srgb_target,
            remaining,
            stitched,
            tiles,
        }));
        None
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
                .map(|item| (item.id(), Err("GPU device lost".into())))
                .collect();
        }
        let mut completed = Vec::new();
        let mut i = 0;
        while i < self.in_flight.len() {
            match &mut self.in_flight[i].0 {
                InFlightKind::Single { status, .. } => {
                    let Some(res) = crate::sync::lock_unpoisoned(status).take() else {
                        i += 1;
                        continue;
                    };
                    let InFlightKind::Single { id, readback, bgra, srgb_target, .. } =
                        self.in_flight.remove(i).0
                    else {
                        unreachable!()
                    };
                    let outcome = match res {
                        Ok(()) => match readback.try_take_mapped_fallible() {
                            Ok(mut rgba) => {
                                super::surface_alpha::premul_to_straight_rgba(
                                    &mut rgba,
                                    bgra,
                                    srgb_target,
                                );
                                let pixels = crate::Pixels::new();
                                pixels.set(readback.width(), readback.height(), rgba);
                                Ok(pixels)
                            }
                            Err(err) => Err(err.into()),
                        },
                        Err(err) => Err(err),
                    };
                    completed.push((id, outcome));
                }
                InFlightKind::Tiled {
                    width,
                    height,
                    bgra,
                    srgb_target,
                    remaining,
                    stitched,
                    tiles,
                    ..
                } => {
                    let mut failed: Option<String> = None;
                    for slot in tiles.iter_mut() {
                        let ready = slot
                            .as_ref()
                            .and_then(|t| crate::sync::lock_unpoisoned(&t.status).take());
                        let Some(res) = ready else { continue };
                        let tile_item = slot.take().expect("tile slot present");
                        match res {
                            Ok(()) => match tile_item.readback.try_take_mapped_fallible() {
                                Ok(mut rgba) => {
                                    super::surface_alpha::premul_to_straight_rgba(
                                        &mut rgba,
                                        *bgra,
                                        *srgb_target,
                                    );
                                    if !rune_paint::blit_capture_tile(
                                        stitched,
                                        *width,
                                        *height,
                                        tile_item.tile,
                                        &rgba,
                                    ) {
                                        failed =
                                            Some("GPU readback tile dimensions mismatched".into());
                                        break;
                                    }
                                    *remaining -= 1;
                                }
                                Err(err) => {
                                    failed = Some(err.into());
                                    break;
                                }
                            },
                            Err(err) => {
                                failed = Some(err);
                                break;
                            }
                        }
                    }
                    if let Some(err) = failed {
                        let item = self.in_flight.remove(i);
                        completed.push((item.id(), Err(err)));
                    } else if *remaining == 0 {
                        let InFlightKind::Tiled { id, width, height, stitched, .. } =
                            self.in_flight.remove(i).0
                        else {
                            unreachable!()
                        };
                        let pixels = crate::Pixels::new();
                        pixels.set(width, height, stitched);
                        completed.push((id, Ok(pixels)));
                    } else {
                        i += 1;
                    }
                }
            }
        }
        completed
    }

    #[must_use]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn fail_all(&mut self, reason: &str) -> Vec<SubtreeReadbackResult> {
        self.in_flight
            .drain(..)
            .map(|item| (item.id(), Err(reason.to_owned())))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn dropped_map_callback_guard_resolves_slot_with_err_and_wakes() {
        let status: MapStatus = Arc::new(Mutex::new(None));
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_cb = Arc::clone(&wakes);
        let guard = MapCallbackGuard::new(Arc::clone(&status), move || {
            wakes_cb.fetch_add(1, Ordering::SeqCst);
        });
        drop(guard);
        let res = crate::sync::lock_unpoisoned(&status).take();
        assert!(matches!(res, Some(Err(msg)) if msg.contains("dropped")));
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn finished_map_callback_guard_unlocks_before_wake_and_does_not_refill_on_drop() {
        let status: MapStatus = Arc::new(Mutex::new(None));
        let wakes = Arc::new(AtomicUsize::new(0));
        let status_cb = Arc::clone(&status);
        let wakes_cb = Arc::clone(&wakes);
        let guard = MapCallbackGuard::new(Arc::clone(&status), move || {
            assert!(matches!(crate::sync::lock_unpoisoned(&status_cb).take(), Some(Ok(()))));
            wakes_cb.fetch_add(1, Ordering::SeqCst);
        });
        guard.finish(Ok(()));
        assert!(crate::sync::lock_unpoisoned(&status).is_none());
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn dropped_map_callback_guard_skips_wake_when_receiver_gone() {
        let status: MapStatus = Arc::new(Mutex::new(None));
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_cb = Arc::clone(&wakes);
        let guard = MapCallbackGuard::new(status, move || {
            wakes_cb.fetch_add(1, Ordering::SeqCst);
        });
        drop(guard);
        assert_eq!(wakes.load(Ordering::SeqCst), 0);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn poll_resolves_pending_captures_with_err_when_callback_drops() {
        let Some(gpu) = Gpu::test_headless_or_noop() else { return };
        let wakes = Arc::new(AtomicUsize::new(0));
        let make_slot = || {
            let status: MapStatus = Arc::new(Mutex::new(None));
            let w = Arc::clone(&wakes);
            let guard = MapCallbackGuard::new(Arc::clone(&status), move || {
                w.fetch_add(1, Ordering::SeqCst);
            });
            (status, guard)
        };
        let (single_status, single_guard) = make_slot();
        let (tile0_status, tile0_guard) = make_slot();
        let (tile1_status, tile1_guard) = make_slot();
        let mut queue = SubtreeReadbackQueue {
            in_flight: vec![
                InFlightCapture(InFlightKind::Single {
                    id: 7,
                    readback: rune_staging::Readback::new(&gpu.device, "test single", 4, 4, 4),
                    bgra: false,
                    srgb_target: true,
                    status: single_status,
                }),
                InFlightCapture(InFlightKind::Tiled {
                    id: 9,
                    width: 4,
                    height: 8,
                    bgra: false,
                    srgb_target: true,
                    remaining: 2,
                    stitched: vec![0u8; 4 * 8 * 4],
                    tiles: vec![
                        Some(InFlightTile {
                            tile: rune_paint::CaptureTile { x: 0, y: 0, width: 4, height: 4 },
                            readback: rune_staging::Readback::new(&gpu.device, "test t0", 4, 4, 4),
                            status: tile0_status,
                        }),
                        Some(InFlightTile {
                            tile: rune_paint::CaptureTile { x: 0, y: 4, width: 4, height: 4 },
                            readback: rune_staging::Readback::new(&gpu.device, "test t1", 4, 4, 4),
                            status: tile1_status,
                        }),
                    ],
                }),
            ],
        };
        assert!(queue.poll(None, false).is_empty());
        drop(single_guard);
        drop(tile0_guard);
        let done = queue.poll(None, false);
        assert!(queue.is_empty());
        assert_eq!(done.len(), 2);
        assert_eq!(done[0].0, 7);
        assert!(matches!(&done[0].1, Err(msg) if msg.contains("dropped")));
        assert_eq!(done[1].0, 9);
        assert!(matches!(&done[1].1, Err(msg) if msg.contains("dropped")));
        drop(tile1_guard);
        assert_eq!(wakes.load(Ordering::SeqCst), 2);
    }
}