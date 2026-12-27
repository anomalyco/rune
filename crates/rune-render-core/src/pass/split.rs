//! Ending the frame pass mid-frame to copy its target into a pooled backdrop, then re-opening it.

use super::*;

/// Why [`ActivePass::split`] could not copy the active render target into a pooled backdrop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SplitFailure {
    /// No pooled [`Backdrop`] exists for the pass's `format`.
    NoPooledBackdrop,
    /// The pass is caller-owned (`ActivePass::Borrowed`) and carries no command encoder.
    BorrowedPass,
    /// The pass is transiently parked (`ActivePass::Parked`) with no active render pass.
    ParkedPass,
    /// The source texture exposes neither a usable render-pass blit nor `TextureUsages::COPY_SRC`.
    UnsupportedCopyPath {
        src_format: rune_gpu::TextureFormat,
        src_usage: rune_gpu::TextureUsages,
        prefer_blit: bool,
    },
    /// Render-pass blit offsets exceeded packable bounds and `TextureUsages::COPY_SRC` was absent.
    UnpackableBlitOffset {
        src_format: rune_gpu::TextureFormat,
        src_usage: rune_gpu::TextureUsages,
    },
}

impl SplitFailure {
    /// Whether this failure stems from the render target texture missing
    /// `wgpu::TextureUsages::COPY_SRC` (or, on Metal, `wgpu::TextureUsages::TEXTURE_BINDING`)
    /// rather than a caller-owned pass, unallocated backdrop pool, or parked pass.
    #[inline]
    pub const fn is_missing_target_copy_usage(self) -> bool {
        matches!(
            self,
            Self::UnsupportedCopyPath { .. } | Self::UnpackableBlitOffset { .. }
        )
    }

    /// Formats a single-line diagnostic summary describing why `ActivePass::split` returned `None`.
    pub fn describe(
        self,
        format: rune_gpu::TextureFormat,
        in_layer: bool,
        pool_formats: &[rune_gpu::TextureFormat],
    ) -> String {
        match self {
            Self::NoPooledBackdrop => format!(
                "no pooled backdrop for {format:?} (in_layer={in_layer}, pool={pool_formats:?})"
            ),
            Self::BorrowedPass => format!(
                "borrowed pass cannot split (format={format:?}, in_layer={in_layer}, pool={pool_formats:?})"
            ),
            Self::ParkedPass => format!(
                "parked pass cannot split (format={format:?}, in_layer={in_layer}, pool={pool_formats:?})"
            ),
            Self::UnsupportedCopyPath { src_format, src_usage, prefer_blit } => format!(
                "no supported copy path (target_format={format:?}, in_layer={in_layer}, src_format={src_format:?}, src_usage={src_usage:?}, prefer_blit={prefer_blit}, pool={pool_formats:?})"
            ),
            Self::UnpackableBlitOffset { src_format, src_usage } => format!(
                "unpackable blit offset without COPY_SRC (target_format={format:?}, in_layer={in_layer}, src_format={src_format:?}, src_usage={src_usage:?}, pool={pool_formats:?})"
            ),
        }
    }
}

/// Computes the scissor rect `finish_split` applies to the freshly re-opened render pass
/// (and seeds into its fresh [`PassRenderState`]), or `None` when `src_size` is empty.
#[inline]
pub(super) fn reopen_scissor(scissor: Option<[u32; 4]>, src_size: [u32; 2]) -> Option<[u32; 4]> {
    let [vw, vh] = src_size;
    (vw > 0 && vh > 0).then(|| scissor.unwrap_or([0, 0, vw, vh]))
}

#[derive(Clone, Copy)]
struct SplitTarget {
    format: rune_gpu::TextureFormat,
    origin: [f32; 2],
    size: [u32; 2],
    in_layer: bool,
}

struct SplitPlan<'r, 'c> {
    bd: &'r Backdrop,
    bd_size: [u32; 2],
    src_size: [u32; 2],
    size: [u32; 2],
    plan: blit::CopyPlan<'c>,
    path: blit::BackdropCopyPath,
}

#[cold]
#[inline(never)]
fn claim_missing_copy_console_warning(fingerprint: u64) -> bool {
    use std::sync::{Mutex, OnceLock};

    use rune_core::fx::FxHashSet;

    const MAX_WARNED_KEYS: usize = 256;
    static WARNED: OnceLock<Mutex<FxHashSet<u64>>> = OnceLock::new();

    let warned = WARNED.get_or_init(|| Mutex::new(FxHashSet::default()));
    let mut guard = warned.lock().unwrap_or_else(|e| e.into_inner());
    guard.len() < MAX_WARNED_KEYS && guard.insert(fingerprint)
}

pub(super) const MAX_THREAD_DEDUP_KEYS: usize = 64;

#[cold]
#[inline(never)]
pub(crate) fn should_emit_diagnostic_for_epoch(fingerprint: u64, epoch: u64) -> bool {
    use std::cell::RefCell;

    rune_core::tls::thread_local! {
        static SEEN_DIAG: RefCell<Vec<(u64, u64)>> = const { RefCell::new(Vec::new()) };
    }

    if epoch == 0 {
        return false;
    }
    SEEN_DIAG.with(|cell| {
        let mut seen = cell.borrow_mut();
        if let Some((_, prev_epoch)) = seen.iter_mut().find(|(fp, _)| *fp == fingerprint) {
            if *prev_epoch == epoch {
                return false;
            }
            *prev_epoch = epoch;
            return true;
        }
        if seen.len() >= MAX_THREAD_DEDUP_KEYS {
            seen.retain(|&(_, e)| e == epoch);
            if seen.len() >= MAX_THREAD_DEDUP_KEYS {
                return false;
            }
        }
        seen.push((fingerprint, epoch));
        true
    })
}

/// Surfaces a missing target copy usage (`COPY_SRC`, or `TEXTURE_BINDING` on Metal) during a
/// backdrop pass split via a bounded one-time console warning and a per-listener-epoch
/// `DiagnosticCode::SurfaceFeatureFallback` diagnostic with zero steady-state allocations.
#[cold]
#[inline(never)]
#[doc(hidden)]
pub fn report_missing_backdrop_copy_usage(
    what: &'static str,
    err: SplitFailure,
    format: rune_gpu::TextureFormat,
    in_layer: bool,
    backdrops: &[Backdrop],
) {
    if !err.is_missing_target_copy_usage() {
        return;
    }
    let fingerprint = {
        use std::hash::{Hash, Hasher};

        use rune_core::fx::FxHasher;

        let mut hasher = FxHasher::default();
        (what, err, format, in_layer).hash(&mut hasher);
        hasher.finish()
    };
    let emit_console = claim_missing_copy_console_warning(fingerprint);
    let emit_diag =
        should_emit_diagnostic_for_epoch(fingerprint, rune_core::diagnostic::listener_epoch());
    if !emit_console && !emit_diag {
        return;
    }
    let pool: Vec<rune_gpu::TextureFormat> = backdrops.iter().map(|b| b.format).collect();
    let detail = err.describe(format, in_layer, &pool);
    let hint = match err {
        SplitFailure::UnsupportedCopyPath { prefer_blit: true, .. } => {
            "include wgpu::TextureUsages::COPY_SRC or TEXTURE_BINDING on the render target texture"
        }
        _ => "include wgpu::TextureUsages::COPY_SRC on the render target texture",
    };
    let msg = format!(
        "{what}: backdrop copy skipped because render target lacks required copy usage ({detail}); {hint}"
    );
    if emit_console {
        #[cfg(not(target_arch = "wasm32"))]
        rune_core::eprintln_lossy!("rune: {msg} (further identical warnings suppressed)");
        #[cfg(target_arch = "wasm32")]
        web_sys::console::warn_1(
            &format!("rune: {msg} (further identical warnings suppressed)").into(),
        );
    }
    if emit_diag {
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Surface,
            rune_core::diagnostic::DiagnosticSeverity::Degraded,
            rune_core::diagnostic::DiagnosticCode::SurfaceFeatureFallback,
            None,
            &msg,
        );
    }
}

#[cold]
#[inline(never)]
fn log_split_fallback(
    err: SplitFailure,
    format: rune_gpu::TextureFormat,
    in_layer: bool,
    backdrops: &[Backdrop],
) {
    crate::gpu_log_fallback_once(("ActivePass::split", err, format, in_layer), || {
        let pool: Vec<rune_gpu::TextureFormat> = backdrops.iter().map(|b| b.format).collect();
        format!("rune: ActivePass::split skipped: {}", err.describe(format, in_layer, &pool))
    });
}

impl<'a, 'p> ActivePass<'a, 'p> {
    #[allow(clippy::too_many_arguments)]
    pub fn split_for_backdrop<'r>(
        &mut self,
        renderer: &'r Renderer,
        at: u32,
        instance: &Instance,
        format: rune_gpu::TextureFormat,
        origin: [f32; 2],
        size: [u32; 2],
        in_layer: bool,
        scissor: [u32; 4],
        copy: Option<&[[f32; 4]]>,
        hook: &mut EffectBackdropHook<'_>,
    ) -> Option<&'r rune_gpu::TextureView> {
        self.split_for_backdrop_batch(
            renderer,
            &[(at, instance, scissor)],
            format,
            origin,
            size,
            in_layer,
            copy,
            hook,
        )
    }

    /// Ends the pass once, copies `copy` (or the full target when `None`) into the pooled
    /// backdrop of `format`, invokes `EffectPhase::Backdrop(encoder)` for every slot in `slots`
    /// in painter order, and re-opens the pass with `LoadOp::Load`.
    #[allow(clippy::too_many_arguments)]
    pub fn split_for_backdrop_batch<'r>(
        &mut self,
        renderer: &'r Renderer,
        slots: &[(u32, &Instance, [u32; 4])],
        format: rune_gpu::TextureFormat,
        origin: [f32; 2],
        size: [u32; 2],
        in_layer: bool,
        copy: Option<&[[f32; 4]]>,
        hook: &mut EffectBackdropHook<'_>,
    ) -> Option<&'r rune_gpu::TextureView> {
        let bd = self.split(renderer, format, origin, size, in_layer, copy, |encoder, bd| {
            for &(at, instance, scissor) in slots {
                let site = EffectSite {
                    index: at,
                    instance,
                    mark: crate::effect_mark(instance),
                    data: instance.uv,
                    scale: instance.params[3],
                    opacity: instance.fill[3],
                    slant: instance.border[2],
                    format,
                    origin,
                    size,
                    scissor,
                    in_layer,
                    srgb_blend: renderer.srgb_blend,
                    backdrop: Some(&bd.view),
                    fade_stops: renderer.fade_stops,
                };
                hook(EffectPhase::Backdrop(encoder), &site);
            }
        })?;
        Some(&bd.view)
    }

    /// Ends the pass, copies its target into the pooled backdrop of `format` (all of it, or
    /// only `copy`, window device-pixel rects `[x0, y0, x1, y1]` merged into one union copy when
    /// compact), runs `then` on the encoder, and re-opens the pass with `LoadOp::Load`.
    ///
    /// On `wgpu::Backend::Metal`, targets exposing `TEXTURE_BINDING` copy through an exact-texel
    /// `textureLoad` render pass instead of `copy_texture_to_texture` so no `MTLBlitCommandEncoder`
    /// is opened (avoiding Apple Silicon's AGX blit-encoder driver memory pool, #4136 / #4145).
    /// Returns `None` when the pass is borrowed, no backdrop of `format` is pooled, or the target
    /// exposes neither a usable render-pass blit nor `COPY_SRC`.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub fn split<'r>(
        &mut self,
        renderer: &'r Renderer,
        format: rune_gpu::TextureFormat,
        origin: [f32; 2],
        size: [u32; 2],
        in_layer: bool,
        copy: Option<&[[f32; 4]]>,
        then: impl FnOnce(&mut rune_gpu::CommandEncoder, &'r Backdrop),
    ) -> Option<&'r Backdrop> {
        let target = SplitTarget { format, origin, size, in_layer };
        let mut then = Some(then);
        let bd = self.split_raw_dyn(renderer, target, copy, &mut |encoder: &mut rune_gpu::CommandEncoder, bd: &'r Backdrop| {
            if let Some(f) = then.take() { f(encoder, bd); }
        });
        drop(then);
        if bd.is_none() {
            self.report_split_failure(renderer, target, copy);
        }
        bd
    }

    /// Like [`Self::split`], returning the structured [`SplitFailure`] when the pass cannot be
    /// split so callers can inspect or log the exact reason.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub fn split_checked<'r>(
        &mut self,
        renderer: &'r Renderer,
        format: rune_gpu::TextureFormat,
        origin: [f32; 2],
        size: [u32; 2],
        in_layer: bool,
        copy: Option<&[[f32; 4]]>,
        then: impl FnOnce(&mut rune_gpu::CommandEncoder, &'r Backdrop),
    ) -> Result<&'r Backdrop, SplitFailure> {
        let target = SplitTarget { format, origin, size, in_layer };
        let mut then = Some(then);
        let bd = self.split_raw_dyn(renderer, target, copy, &mut |encoder: &mut rune_gpu::CommandEncoder, bd: &'r Backdrop| {
            if let Some(f) = then.take() { f(encoder, bd); }
        });
        drop(then);
        bd.ok_or_else(|| self.diagnose_split_failure(renderer, format, origin, size, copy))
    }

    /// Fast path for [`Self::split`] that avoids collecting [`SplitFailure`] diagnostic metadata
    /// unless a caller explicitly requests it (e.g. under `RUNE_GPU_LOG=1`).
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    #[inline]
    pub fn split_raw<'r>(
        &mut self,
        renderer: &'r Renderer,
        format: rune_gpu::TextureFormat,
        origin: [f32; 2],
        size: [u32; 2],
        in_layer: bool,
        copy: Option<&[[f32; 4]]>,
        then: impl FnOnce(&mut rune_gpu::CommandEncoder, &'r Backdrop),
    ) -> Option<&'r Backdrop> {
        let mut then = Some(then);
        self.split_raw_dyn(
            renderer,
            SplitTarget { format, origin, size, in_layer },
            copy,
            &mut |encoder: &mut rune_gpu::CommandEncoder, bd: &'r Backdrop| {
                if let Some(f) = then.take() { f(encoder, bd); }
            },
        )
    }

    fn split_raw_dyn<'r>(
        &mut self,
        renderer: &'r Renderer,
        target: SplitTarget,
        copy: Option<&[[f32; 4]]>,
        then: &mut dyn FnMut(&mut rune_gpu::CommandEncoder, &'r Backdrop),
    ) -> Option<&'r Backdrop> {
        let split = self.try_plan_split(renderer, target.format, target.origin, target.size, copy)?;
        let open = self.take()?;
        Some(self.finish_split(renderer, split, open, target.origin, target.in_layer, then))
    }

    #[cold]
    #[inline(never)]
    fn report_split_failure(
        &self,
        renderer: &Renderer,
        target: SplitTarget,
        copy: Option<&[[f32; 4]]>,
    ) {
        let err = self.diagnose_split_failure(renderer, target.format, target.origin, target.size, copy);
        if err.is_missing_target_copy_usage() {
            report_missing_backdrop_copy_usage(
                "ActivePass::split",
                err,
                target.format,
                target.in_layer,
                &renderer.backdrops,
            );
        } else if crate::gpu_log_enabled() {
            log_split_fallback(err, target.format, target.in_layer, &renderer.backdrops);
        }
    }

    fn try_plan_split<'r, 'c>(
        &self,
        renderer: &'r Renderer,
        format: rune_gpu::TextureFormat,
        origin: [f32; 2],
        size: [u32; 2],
        copy: Option<&'c [[f32; 4]]>,
    ) -> Option<SplitPlan<'r, 'c>> {
        let bd = renderer.backdrops.iter().find(|b| b.format == format)?;
        let ActivePass::Owned(owned) = self else { return None };
        let src_tex = owned.view.texture();
        let bd_size = [bd.texture.width(), bd.texture.height()];
        let src_size = [size[0].min(src_tex.width()), size[1].min(src_tex.height())];
        let plan = blit::plan_copy(copy, origin, src_size, bd.origin, bd_size);
        let mut path = bd.select_copy_path(src_tex)?;
        if path == blit::BackdropCopyPath::RenderPassBlit
            && !plan.all_offsets_packable(origin, src_size, bd.origin, bd_size)
        {
            if src_tex.usage().contains(rune_gpu::TextureUsages::COPY_SRC) {
                path = blit::BackdropCopyPath::CopyTexture;
            } else {
                return None;
            }
        }
        Some(SplitPlan { bd, bd_size, src_size, size, plan, path })
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn diagnose_split_failure(
        &self,
        renderer: &Renderer,
        format: rune_gpu::TextureFormat,
        origin: [f32; 2],
        size: [u32; 2],
        copy: Option<&[[f32; 4]]>,
    ) -> SplitFailure {
        let Some(bd) = renderer.backdrops.iter().find(|b| b.format == format) else {
            return SplitFailure::NoPooledBackdrop;
        };
        let ActivePass::Owned(owned) = self else {
            return match self {
                ActivePass::Borrowed { .. } => SplitFailure::BorrowedPass,
                ActivePass::Parked => SplitFailure::ParkedPass,
                ActivePass::Owned(_) => unreachable!(),
            };
        };
        let src_tex = owned.view.texture();
        let bd_size = [bd.texture.width(), bd.texture.height()];
        let src_size = [size[0].min(src_tex.width()), size[1].min(src_tex.height())];
        let plan = blit::plan_copy(copy, origin, src_size, bd.origin, bd_size);
        let Some(path) = bd.select_copy_path(src_tex) else {
            return SplitFailure::UnsupportedCopyPath {
                src_format: src_tex.format(),
                src_usage: src_tex.usage(),
                prefer_blit: matches!(bd.copy, blit::BackdropCopyMode::PreferBlit(_)),
            };
        };
        if path == blit::BackdropCopyPath::RenderPassBlit
            && !plan.all_offsets_packable(origin, src_size, bd.origin, bd_size)
            && !src_tex.usage().contains(rune_gpu::TextureUsages::COPY_SRC)
        {
            return SplitFailure::UnpackableBlitOffset {
                src_format: src_tex.format(),
                src_usage: src_tex.usage(),
            };
        }
        SplitFailure::ParkedPass
    }

    fn finish_split<'r>(
        &mut self,
        renderer: &'r Renderer,
        split: SplitPlan<'r, '_>,
        open: OpenPass<'a, 'p>,
        origin: [f32; 2],
        in_layer: bool,
        then: &mut dyn FnMut(&mut rune_gpu::CommandEncoder, &'r Backdrop),
    ) -> &'r Backdrop {
        let SplitPlan { bd, bd_size, src_size, size, plan, path } = split;
        let OpenPass {
            pass,
            encoder,
            view,
            scissor,
            timestamps,
            opaque,
            unscaled_viewport,
            blur_batch: _,
            cached_blur_epoch: _,
            root_clear_bits: _,
            reused_blur,
            read_tiled,
            render_state: _,
        } = open;
        // The pass ends here: the encoder is free until it re-opens below.
        drop(pass);
        let src_tex = view.texture();
        match path {
            blit::BackdropCopyPath::RenderPassBlit => {
                if let blit::BackdropCopyMode::PreferBlit(blit) = &bd.copy {
                    blit.encode(encoder, src_tex, bd.format, &bd.view, bd_size, in_layer, plan, origin, src_size, bd.origin);
                }
            }
            blit::BackdropCopyPath::CopyTexture => {
                if in_layer {
                    let _clear = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                        label: Some("backdrop clear"),
                        color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                            view: &bd.view,
                            depth_slice: None,
                            resolve_target: None,
                            ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store },
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                }
                plan.for_each_rect(origin, src_size, bd.origin, bd_size, |c| {
                    encoder.copy_texture_to_texture(
                        rune_gpu::TexelCopyTextureInfo {
                            texture: src_tex,
                            mip_level: 0,
                            origin: rune_gpu::Origin3d { x: c.src_x, y: c.src_y, z: 0 },
                            aspect: rune_gpu::TextureAspect::All,
                        },
                        rune_gpu::TexelCopyTextureInfo {
                            texture: &bd.texture,
                            mip_level: 0,
                            origin: rune_gpu::Origin3d { x: c.dst_x, y: c.dst_y, z: 0 },
                            aspect: rune_gpu::TextureAspect::All,
                        },
                        rune_gpu::Extent3d { width: c.w, height: c.h, depth_or_array_layers: 1 },
                    );
                });
            }
        }
        bd.last_copy.record(path);
        then(&mut *encoder, bd);
        renderer.frame_draw_counters.add_pass();
        let mut next = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some(if in_layer { "isolated group" } else { "frame" }),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Load, store: rune_gpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: timestamps.as_ref().filter(|t| t.end_of_pass_write_index.is_some()).map(|t| rune_gpu::RenderPassTimestampWrites {
                query_set: t.query_set,
                beginning_of_pass_write_index: None,
                end_of_pass_write_index: t.end_of_pass_write_index,
            }),
            occlusion_query_set: None,
            multiview_mask: None,
        }).forget_lifetime();
        let [vw, vh] = src_size;
        let mut render_state = PassRenderState::default();
        if let Some(applied) = reopen_scissor(scissor, src_size) {
            next.set_viewport(0.0, 0.0, vw as f32, vh as f32, 0.0, 1.0);
            next.set_scissor_rect(applied[0], applied[1], applied[2], applied[3]);
            render_state.set_scissor(applied);
        }
        let unscaled_viewport = unscaled_viewport && src_size == size && size[0] > 0 && size[1] > 0;
        *self = ActivePass::Owned(OpenPass {
            pass: next,
            encoder,
            view,
            scissor,
            timestamps,
            opaque,
            unscaled_viewport,
            blur_batch: None,
            cached_blur_epoch: None,
            root_clear_bits: None,
            reused_blur,
            read_tiled,
            render_state,
        });
        bd
    }
}
