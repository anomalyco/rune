//! The frame pass a renderer records into, and how it splits at a backdrop slot: the pass
//! ends, its target is copied into a pooled texture (via an exact-texel `textureLoad` render
//! pass on Metal when the target exposes `TEXTURE_BINDING`, otherwise `copy_texture_to_texture`),
//! and a new pass re-opens with `LoadOp::Load`.
pub mod blit;
mod copy_rect;
mod retention;
mod split;

#[cfg(any(test, feature = "test-hooks"))]
pub use blit::BACKDROP_BLIT_WGSL;
use super::*;

pub use copy_rect::{CopyRect, clamp_copy_rect};
pub use retention::{BACKDROP_IDLE_FRAMES, BackdropRetention, BackdropRetentionEffect, BackdropRetentionEvent};
pub use split::SplitFailure;
#[cfg(any(feature = "layer-effects", test))]
pub(crate) use split::report_missing_backdrop_copy_usage;

pub struct Backdrop {
    pub format: rune_gpu::TextureFormat,
    pub texture: rune_staging::OwnedTexture,
    pub view: rune_gpu::TextureView,
    /// Where its first texel sits in the window, in device pixels: `[0, 0]` for a copy of the
    /// whole target, the corner of the frame's blurred regions for one that holds only those.
    pub origin: [u32; 2],
    /// Tracks whether this format's backdrop copy was needed on recent frames.
    pub retention: BackdropRetention,
    /// Explicit backend copy mode: direct `copy_texture_to_texture` off Metal, or an exact-texel
    /// `textureLoad` render pass on Metal when the source exposes `TEXTURE_BINDING`.
    pub copy: blit::BackdropCopyMode,
    /// Zero-sized outside tests; records the most recent copy path taken by `ActivePass::split`.
    pub last_copy: blit::CopyRecord,
}

impl Backdrop {
    fn select_copy_path(&self, src_tex: &rune_gpu::Texture) -> Option<blit::BackdropCopyPath> {
        match &self.copy {
            blit::BackdropCopyMode::PreferBlit(_) => blit::backdrop_copy_path(
                src_tex.usage(),
                rune_gpu::Backend::Metal,
                blit::is_sampleable_d2_source(src_tex, self.format),
            ),
            blit::BackdropCopyMode::CopyTexture => {
                src_tex.usage().contains(rune_gpu::TextureUsages::COPY_SRC).then_some(blit::BackdropCopyPath::CopyTexture)
            }
        }
    }
}

/// A backdrop that holds only blurred regions is sized in these steps, so a region that grows or
/// moves by a few pixels makes no texture.
pub const BACKDROP_STEP: u32 = 64;

/// Pass-wide GPU render-state shadow deduplicating redundant scissor, pipeline, bind-group,
/// vertex-buffer, and compact-glyph dynamic-offset calls across `draw_instances_inner` entries.
///
/// Every binding key pairs the owning renderer's monotonic ID (`u64`) with the bound handle's
/// pointer address (plus dynamic style-block index for group 1), so alternating renderers on one
/// `ActivePass` always rebind cleanly. Automatically cleared whenever `ActivePass` is dereferenced
/// mutably to `&mut wgpu::RenderPass` (or via [`ActivePass::reset_render_state`]), so external
/// hooks and layer-composite helpers that touch the raw pass can never cause state drift.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PassRenderState {
    pub applied_scissor: Option<[u32; 4]>,
    pub bound_pipeline: Option<(u64, usize)>,
    pub bound_group0: Option<(u64, usize)>,
    pub bound_vertex: Option<(u64, usize)>,
    pub bound_style_block: Option<(u64, usize, u32)>,
}

impl PassRenderState {
    #[inline]
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    #[inline]
    pub fn set_scissor(&mut self, rect: [u32; 4]) -> bool {
        if self.applied_scissor == Some(rect) {
            return false;
        }
        self.applied_scissor = Some(rect);
        true
    }

    #[inline]
    pub fn set_pipeline(&mut self, renderer_id: u64, pipeline_addr: usize) -> bool {
        let key = (renderer_id, pipeline_addr);
        if self.bound_pipeline == Some(key) {
            return false;
        }
        self.bound_pipeline = Some(key);
        self.bound_style_block = None;
        true
    }

    #[inline]
    pub fn set_group0(&mut self, renderer_id: u64, group0_addr: usize) -> bool {
        let key = (renderer_id, group0_addr);
        if self.bound_group0 == Some(key) {
            return false;
        }
        self.bound_group0 = Some(key);
        true
    }

    #[inline]
    pub fn set_vertex(&mut self, renderer_id: u64, buffer_addr: usize) -> bool {
        let key = (renderer_id, buffer_addr);
        if self.bound_vertex == Some(key) {
            return false;
        }
        self.bound_vertex = Some(key);
        true
    }

    #[inline]
    pub fn set_style_block(&mut self, renderer_id: u64, bind_group_addr: usize, block: u32) -> bool {
        let key = (renderer_id, bind_group_addr, block);
        if self.bound_style_block == Some(key) {
            return false;
        }
        self.bound_style_block = Some(key);
        true
    }
}

/// Clamps scissor `rect` (`[x, y, width, height]`) to `bound`, saturating against overflow.
#[inline]
pub(crate) fn clamp_scissor(rect: [u32; 4], bound: Option<[u32; 4]>) -> [u32; 4] {
    let [x, y, w, h] = rect;
    match bound {
        Some([bx, by, bw, bh]) => {
            let (x0, y0) = (x.max(bx), y.max(by));
            let x1 = x.saturating_add(w).min(bx.saturating_add(bw)).max(x0);
            let y1 = y.saturating_add(h).min(by.saturating_add(bh)).max(y0);
            [x0, y0, x1 - x0, y1 - y0]
        }
        None => [x, y, w, h],
    }
}

/// Opaque state for a caller-owned render pass ([`ActivePass::Borrowed`]).
///
/// All fields stay private to `pass` so callers must mutate the underlying `wgpu::RenderPass`
/// through `ActivePass`'s `DerefMut` (which clears cached render state automatically) or through
/// `ActivePass`'s deduplicating helpers.
pub struct BorrowedPass<'a, 'p> {
    pass: &'a mut rune_gpu::RenderPass<'p>,
    /// The scissor a scope set (`None`: the whole target), restored after a nested scope.
    scissor: Option<[u32; 4]>,
    /// What every scissor stays inside: the part of the target a frame redraws
    /// (`Renderer::draw_damaged`).
    bound: Option<[u32; 4]>,
    /// Whether every destination pixel inside `bound` is guaranteed to have `alpha == 1.0`.
    opaque: bool,
    /// Whether this pass's backing `CommandEncoder` is tracked by `Renderer::flush_uploads`.
    #[cfg_attr(not(any(feature = "layer-effects", test)), allow(dead_code))]
    tracked_encoder: bool,
    /// Whether this pass has a verified 1:1 zero-offset unscaled viewport matching the
    /// prepared target size (required for write-only `PINNED_SLOT_RECT_OPAQUE`).
    unscaled_viewport: bool,
    /// Non-zero pyramid epoch that `draw_backdrop_blur` may composite directly inside this
    /// partial-damage pass without splitting (`ActivePass::split`).
    cached_blur_epoch: Option<u64>,
    /// Set once any `draw_backdrop_blur` in this pass sampled the cached pyramid directly.
    reused_blur: bool,
    /// Set once any `Disposition::Tiled` composite in this pass bound a cached tile texture.
    read_tiled: bool,
    /// Tracked GPU bindings and last applied scissor for pass-wide deduplication.
    render_state: PassRenderState,
}

/// The pass a frame records into. Only a pass the renderer opened itself can end mid-frame
/// (`split`): the caller's own `draw_range` pass has no encoder to copy its target and re-open it.
#[allow(clippy::large_enum_variant, reason = "one pass per scope, opened and ended in the same frame; boxing would put the pass behind a pointer on the hot path")]
pub enum ActivePass<'a, 'p> {
    /// A pass the caller opened and will end: it carries no encoder.
    Borrowed {
        state: BorrowedPass<'a, 'p>,
    },
    /// A pass this renderer opened along with its encoder and target.
    Owned(OpenPass<'a, 'p>),
    /// Held only between `split` ending the pass and re-opening it, while the encoder copies the
    /// target and runs the hook.
    Parked,
}

/// An owned pass, with everything a re-opened pass restores.
pub struct OpenPass<'a, 'p> {
    pass: rune_gpu::RenderPass<'p>,
    pub encoder: &'a mut rune_gpu::CommandEncoder,
    pub view: &'a rune_gpu::TextureView,
    /// The scissor a scope set (`None`: the whole target), restored when the pass re-opens.
    pub scissor: Option<[u32; 4]>,
    /// The frame pass's timestamp writes: a re-opened pass writes the end index again.
    pub timestamps: Option<rune_gpu::RenderPassTimestampWrites<'a>>,
    /// Whether every destination pixel in `view` is guaranteed to have `alpha == 1.0`.
    pub opaque: bool,
    /// Whether this pass has a verified 1:1 zero-offset unscaled viewport matching the prepared
    /// target size (required for write-only `PINNED_SLOT_RECT_OPAQUE`).
    pub unscaled_viewport: bool,
    /// ID of the `backdrop_blur` batch whose shared pyramid was most recently encoded in this
    /// pass. Cleared whenever the pass splits again (for another blur batch or an effect hook).
    pub blur_batch: Option<u32>,
    /// Non-zero pyramid epoch that `draw_backdrop_blur` may composite directly inside this
    /// whole-frame pass without splitting (`ActivePass::split`).
    pub cached_blur_epoch: Option<u64>,
    /// Canonicalized `LoadOp::Clear` color bits for an unsplit whole-frame root pass.
    pub root_clear_bits: Option<[u64; 4]>,
    /// Set once any `draw_backdrop_blur` in this pass sampled the cached pyramid directly.
    pub reused_blur: bool,
    /// Set once any `Disposition::Tiled` composite in this pass bound a cached tile texture.
    pub(crate) read_tiled: bool,
    /// Tracked GPU bindings and last applied scissor for pass-wide deduplication.
    render_state: PassRenderState,
}

impl<'a, 'p> ActivePass<'a, 'p> {
    pub fn borrowed(pass: &'a mut rune_gpu::RenderPass<'p>) -> Self {
        ActivePass::Borrowed {
            state: BorrowedPass {
                pass,
                scissor: None,
                bound: None,
                opaque: false,
                tracked_encoder: false,
                unscaled_viewport: false,
                cached_blur_epoch: None,
                reused_blur: false,
                read_tiled: false,
                render_state: PassRenderState::default(),
            },
        }
    }

    /// A caller's pass whose scissors all stay inside `bound` (`[x, y, width, height]`).
    pub fn borrowed_within(pass: &'a mut rune_gpu::RenderPass<'p>, bound: [u32; 4]) -> Self {
        ActivePass::Borrowed {
            state: BorrowedPass {
                pass,
                scissor: None,
                bound: Some(bound),
                opaque: false,
                tracked_encoder: false,
                unscaled_viewport: false,
                cached_blur_epoch: None,
                reused_blur: false,
                read_tiled: false,
                render_state: PassRenderState::default(),
            },
        }
    }

    pub fn owned(
        pass: rune_gpu::RenderPass<'p>,
        encoder: &'a mut rune_gpu::CommandEncoder,
        view: &'a rune_gpu::TextureView,
    ) -> Self {
        Self::owned_timed(pass, encoder, view, None)
    }

    pub fn owned_timed(
        pass: rune_gpu::RenderPass<'p>,
        encoder: &'a mut rune_gpu::CommandEncoder,
        view: &'a rune_gpu::TextureView,
        timestamps: Option<rune_gpu::RenderPassTimestampWrites<'a>>,
    ) -> Self {
        ActivePass::Owned(OpenPass {
            pass,
            encoder,
            view,
            scissor: None,
            timestamps,
            opaque: false,
            unscaled_viewport: false,
            blur_batch: None,
            cached_blur_epoch: None,
            root_clear_bits: None,
            reused_blur: false,
            read_tiled: false,
            render_state: PassRenderState::default(),
        })
    }

    /// ID of the `backdrop_blur` batch currently live in the renderer's shared pyramid for this pass.
    pub fn blur_batch(&self) -> Option<u32> {
        match self {
            ActivePass::Owned(owned) => owned.blur_batch,
            ActivePass::Borrowed { .. } | ActivePass::Parked => None,
        }
    }

    /// Records which `backdrop_blur` batch was just encoded into the renderer's shared pyramid.
    pub fn set_blur_batch(&mut self, batch: Option<u32>) {
        if let ActivePass::Owned(owned) = self { owned.blur_batch = batch; }
    }

    /// Marks whether every destination pixel already in the pass's target has `alpha == 1.0`.
    pub fn with_opaque(mut self, opaque: bool) -> Self {
        match &mut self {
            ActivePass::Owned(owned) => owned.opaque = opaque,
            ActivePass::Borrowed { state } => state.opaque = opaque,
            ActivePass::Parked => {}
        }
        self
    }

    /// Marks whether this pass has a verified 1:1 zero-offset unscaled viewport matching the
    /// prepared target size (enabling write-only `PINNED_SLOT_RECT_OPAQUE`).
    pub fn with_unscaled_viewport(mut self, unscaled: bool) -> Self {
        match &mut self {
            ActivePass::Owned(owned) => owned.unscaled_viewport = unscaled,
            ActivePass::Borrowed { state } => state.unscaled_viewport = unscaled,
            ActivePass::Parked => {}
        }
        self
    }

    /// Marks whether the `CommandEncoder` backing a [`ActivePass::Borrowed`] pass is tracked by
    /// `Renderer::flush_uploads` (internal draw, damage, and pose passes). External passes
    /// (`Renderer::draw_range`) default to `false` so caches fail closed even while an unrelated
    /// internal encoder is outstanding.
    #[inline]
    pub(crate) fn with_tracked_encoder(mut self, tracked: bool) -> Self {
        if let ActivePass::Borrowed { state } = &mut self { state.tracked_encoder = tracked; }
        self
    }

    /// Whether this pass's backing `CommandEncoder` is known to be tracked by this renderer.
    #[cfg(any(feature = "layer-effects", test))]
    #[inline]
    pub(crate) fn has_tracked_encoder(&self) -> bool {
        match self {
            ActivePass::Borrowed { state } => state.tracked_encoder,
            ActivePass::Owned(_) => true,
            ActivePass::Parked => false,
        }
    }

    /// Whether this pass has a verified 1:1 zero-offset unscaled viewport matching prepared size.
    pub fn is_unscaled_viewport(&self) -> bool {
        match self {
            ActivePass::Owned(owned) => owned.unscaled_viewport,
            ActivePass::Borrowed { state } => state.unscaled_viewport,
            ActivePass::Parked => false,
        }
    }

    /// Allows a `Borrowed` partial-damage pass or an `Owned` whole-frame pass to composite
    /// cached `BackdropBlur` tiles matching `epoch` directly without splitting.
    pub fn with_cached_blur_epoch(mut self, epoch: Option<u64>) -> Self {
        match &mut self {
            ActivePass::Borrowed { state } => state.cached_blur_epoch = epoch,
            ActivePass::Owned(owned) => owned.cached_blur_epoch = epoch,
            ActivePass::Parked => {}
        }
        self
    }

    /// Cached `BackdropBlur` pyramid epoch reusable inside this pass, if any.
    pub fn cached_blur_epoch(&self) -> Option<u64> {
        match self {
            ActivePass::Borrowed { state } => state.cached_blur_epoch,
            ActivePass::Owned(owned) => owned.cached_blur_epoch,
            ActivePass::Parked => None,
        }
    }

    /// Records the canonicalized `LoadOp::Clear` color bits for an unsplit whole-frame `Owned` pass.
    pub fn with_root_clear_bits(mut self, clear_bits: Option<[u64; 4]>) -> Self {
        if let ActivePass::Owned(owned) = &mut self {
            owned.root_clear_bits = clear_bits;
        }
        self
    }

    /// Canonicalized `LoadOp::Clear` color bits for an unsplit whole-frame `Owned` pass, if any.
    pub fn root_clear_bits(&self) -> Option<[u64; 4]> {
        match self {
            ActivePass::Owned(owned) => owned.root_clear_bits,
            ActivePass::Borrowed { .. } | ActivePass::Parked => None,
        }
    }

    /// Whether this pass is renderer-owned (`ActivePass::Owned`) and can split if needed.
    #[inline]
    pub fn is_owned(&self) -> bool {
        matches!(self, ActivePass::Owned(_))
    }

    /// Notes that this pass sampled the resident backdrop-blur pyramid without re-encoding it.
    #[inline]
    pub fn mark_reused_blur(&mut self) {
        match self {
            ActivePass::Owned(owned) => owned.reused_blur = true,
            ActivePass::Borrowed { state } => state.reused_blur = true,
            ActivePass::Parked => {}
        }
    }

    /// Whether any draw in this pass sampled the resident backdrop-blur pyramid without encoding it.
    #[inline]
    pub fn reused_blur(&self) -> bool {
        match self {
            ActivePass::Owned(owned) => owned.reused_blur,
            ActivePass::Borrowed { state } => state.reused_blur,
            ActivePass::Parked => false,
        }
    }

    /// Notes that this pass bound and drew a cached tiled `El::cache` texture.
    #[cfg(any(feature = "layer-effects", test))]
    #[inline]
    pub(crate) fn mark_read_tiled(&mut self) {
        match self {
            ActivePass::Owned(owned) => owned.read_tiled = true,
            ActivePass::Borrowed { state } => state.read_tiled = true,
            ActivePass::Parked => {}
        }
    }

    /// Whether any draw in this pass bound a cached tiled `El::cache` texture.
    #[inline]
    pub(crate) fn read_tiled(&self) -> bool {
        match self {
            ActivePass::Owned(owned) => owned.read_tiled,
            ActivePass::Borrowed { state } => state.read_tiled,
            ActivePass::Parked => false,
        }
    }

    /// Whether every destination pixel in the target is still guaranteed to have `alpha == 1.0`.
    pub fn is_opaque(&self) -> bool {
        match self {
            ActivePass::Owned(owned) => owned.opaque,
            ActivePass::Borrowed { state } => state.opaque,
            ActivePass::Parked => false,
        }
    }

    /// Clears the opaque guarantee and cached backdrop-blur reuse state after an external effect
    /// hook draws into the target.
    pub fn mark_translucent(&mut self) {
        match self {
            ActivePass::Owned(owned) => {
                owned.opaque = false;
                owned.cached_blur_epoch = None;
                owned.root_clear_bits = None;
            }
            ActivePass::Borrowed { state } => {
                state.opaque = false;
                state.cached_blur_epoch = None;
            }
            ActivePass::Parked => {}
        }
    }

    /// Clears cached pipeline, bind-group, vertex-buffer, style-block, and scissor state.
    ///
    /// Called automatically by `DerefMut` whenever a caller mutates the underlying
    /// `wgpu::RenderPass` directly, and exposed explicitly for external/layer-composite helpers.
    #[inline]
    pub fn reset_render_state(&mut self) {
        match self {
            ActivePass::Borrowed { state } => state.render_state.reset(),
            ActivePass::Owned(owned) => owned.render_state.reset(),
            ActivePass::Parked => {}
        }
    }

    /// Borrows the underlying `wgpu::RenderPass` alongside its tracked render state without
    /// invalidating cached bindings (unlike `DerefMut`).
    #[inline]
    pub(crate) fn pass_and_state<'s>(
        &'s mut self,
    ) -> (&'s mut rune_gpu::RenderPass<'p>, &'s mut PassRenderState) {
        match self {
            ActivePass::Borrowed { state } => (&mut *state.pass, &mut state.render_state),
            ActivePass::Owned(owned) => (&mut owned.pass, &mut owned.render_state),
            ActivePass::Parked => parked_pass(),
        }
    }

    /// Sets the scissor to `rect` (`[x, y, width, height]`), or to the whole `size` target.
    pub fn set_scissor(&mut self, rect: Option<[u32; 4]>, size: [u32; 2]) {
        let raw = rect.unwrap_or([0, 0, size[0], size[1]]);
        match self {
            ActivePass::Borrowed { state } => {
                state.scissor = rect;
                let applied = clamp_scissor(raw, state.bound);
                if state.render_state.set_scissor(applied) {
                    state.pass.set_scissor_rect(applied[0], applied[1], applied[2], applied[3]);
                }
            }
            ActivePass::Owned(owned) => {
                owned.scissor = rect;
                if owned.render_state.set_scissor(raw) {
                    owned.pass.set_scissor_rect(raw[0], raw[1], raw[2], raw[3]);
                }
            }
            ActivePass::Parked => parked_pass(),
        }
    }

    /// The rectangle every scissor stays inside (`borrowed_within`), if any.
    pub fn bound(&self) -> Option<[u32; 4]> {
        match self {
            ActivePass::Borrowed { state } => state.bound,
            ActivePass::Owned(_) | ActivePass::Parked => None,
        }
    }

    pub fn scissor(&self) -> Option<[u32; 4]> {
        match self {
            ActivePass::Borrowed { state } => state.scissor,
            ActivePass::Owned(owned) => owned.scissor,
            ActivePass::Parked => None,
        }
    }

    /// Takes the owned pass out of `self`, leaving it `Parked`; puts a borrowed pass back and
    /// returns `None` for it.
    fn take(&mut self) -> Option<OpenPass<'a, 'p>> {
        match std::mem::replace(self, ActivePass::Parked) {
            ActivePass::Owned(owned) => Some(owned),
            other => {
                *self = other;
                None
            }
        }
    }
}

/// Shared by `Deref` and `DerefMut`, out of line of every pass access.
#[cold]
#[inline(never)]
#[track_caller]
fn parked_pass() -> ! {
    panic!("no active pass: split ended the pass")
}

impl<'p> std::ops::Deref for ActivePass<'_, 'p> {
    type Target = rune_gpu::RenderPass<'p>;
    fn deref(&self) -> &Self::Target {
        match self {
            ActivePass::Borrowed { state } => state.pass,
            ActivePass::Owned(owned) => &owned.pass,
            ActivePass::Parked => parked_pass(),
        }
    }
}

impl<'p> std::ops::DerefMut for ActivePass<'_, 'p> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            ActivePass::Borrowed { state } => {
                state.render_state.reset();
                state.pass
            }
            ActivePass::Owned(owned) => {
                owned.render_state.reset();
                &mut owned.pass
            }
            ActivePass::Parked => parked_pass(),
        }
    }
}

impl Renderer {
    /// Effect slots prepared for this frame (`El::effect`), with each slot's resolved pass
    /// `origin`, `size`, `format`, `in_layer`, `scale`, `mark`, and `data` available after
    /// `prepare` and before opening any render pass (`draw_with` / `encode_layers_with`).
    ///
    /// Use this when a compositor runs compute or offscreen passes before `draw_with` and needs
    /// to know whether a slot sits inside an isolated layer (and that layer's window-pixel
    /// `origin` and `size`) without requesting `El::effect_backdrop(true)`. Slots inside
    /// skipped or cached layers, internal backdrop-blur records, and slots clipped empty are
    /// omitted, matching the slots `encode_layers_with` and `draw_with` will visit.
    /// `EffectSite::backdrop` is always `None` here.
    pub fn effect_sites(&self) -> Vec<EffectSite<'_>> {
        let non_bb = self.effects.iter().filter(|(_, inst)| inst.kind() != Some(Kind::BackdropBlur)).count();
        if non_bb == 0 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(non_bb);
        let edge = |v: f32, o: f32, max: u32| ((v - o).clamp(0.0, max as f32) as u32).min(max);
        for (at, instance) in &self.effects {
            if instance.kind() == Some(Kind::BackdropBlur) {
                continue;
            }
            let Some((target, inline_clip)) = self.effect_target(*at) else { continue };
            let (origin, size) = self.target_frame(target);
            if !instance.clip.iter().all(|v| v.is_finite()) || !origin.iter().all(|v| v.is_finite()) {
                continue;
            }
            let outer = if let Some(ic) = inline_clip {
                if !ic.iter().all(|v| v.is_finite()) {
                    continue;
                }
                let (ix0, iy0) = (edge(ic[0].floor(), origin[0], size[0]), edge(ic[1].floor(), origin[1], size[1]));
                let (ix1, iy1) = (edge(ic[2].ceil(), origin[0], size[0]), edge(ic[3].ceil(), origin[1], size[1]));
                if ix1 <= ix0 || iy1 <= iy0 { continue; }
                Some([ix0, iy0, ix1 - ix0, iy1 - iy0])
            } else {
                None
            };
            let Some((scissor, _)) = effect_backdrop::slot_scissor(instance, self.effect_backdrop_at(*at), origin, size, outer, None) else {
                continue;
            };
            let format = if target.is_some() { self.layer_format() } else { self.format };
            out.push(EffectSite {
                index: *at,
                instance,
                mark: super::effect_mark(instance),
                data: instance.uv,
                scale: instance.params[3],
                opacity: instance.fill[3],
                slant: instance.border[2],
                format,
                origin,
                size,
                scissor,
                in_layer: target.is_some(),
                srgb_blend: self.srgb_blend,
                backdrop: None,
                fade_stops: self.fade_stops,
            });
        }
        out
    }

    /// The pooled backdrop of `format` sits at `origin` in the window and is `size` device
    /// pixels (`Renderer::backdrop_frame`): kept when it has that size, made again otherwise.
    pub fn ensure_backdrop(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat, origin: [u32; 2], size: [u32; 2]) {
        if let Some(b) = self.backdrops.iter_mut().find(|b| b.format == format)
            && [b.texture.width(), b.texture.height()] == size
        {
            b.origin = origin;
            let _ = b.retention.step(BackdropRetentionEvent::Used);
            if let Some(blur) = &mut self.backdrop_blur
                && !blur.first.iter().any(|(f, _)| *f == format)
            {
                super::backdrop_blur::hooks::bind_backdrop(blur, device, format, &b.view);
            }
            return;
        }
        let existing_copy = self
            .backdrops
            .iter_mut()
            .find(|b| b.format == format)
            .map(|b| std::mem::replace(&mut b.copy, blit::BackdropCopyMode::CopyTexture));
        let copy = match existing_copy {
            Some(mode @ blit::BackdropCopyMode::PreferBlit(_)) => mode,
            _ if self.prefer_backdrop_blit && blit::supports_render_pass_blit(format) => {
                blit::BackdropCopyMode::PreferBlit(blit::BackdropBlit::new(device, format))
            }
            _ => blit::BackdropCopyMode::CopyTexture,
        };
        let (width, height) = (size[0].max(1), size[1].max(1));
        let texture = rune_staging::OwnedTexture::from(device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("effect backdrop"),
            size: rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format,
            usage: rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_DST | rune_gpu::TextureUsages::COPY_SRC | rune_gpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        }));
        let view = texture.create_view(&Default::default());
        if let Some(blur) = &mut self.backdrop_blur {
            super::backdrop_blur::hooks::bind_backdrop(blur, device, format, &view);
        }
        let entry = Backdrop {
            format,
            texture,
            view,
            origin,
            retention: BackdropRetention::Active,
            copy,
            last_copy: blit::CopyRecord::default(),
        };
        if let Some(b) = self.backdrops.iter_mut().find(|b| b.format == format) {
            *b = entry;
        } else {
            self.backdrops.push(entry);
        }
    }
}

/// Restricts a root render pass to the top-left `viewport` sub-rectangle when rendering into a
/// larger capacited target texture (such as the Windows drag-resize shared texture ring). No-op
/// when the target texture matches `viewport`.
///
/// Returns `true` iff the resulting hardware viewport is an exact 1:1 zero-offset unscaled match
/// to the prepared `viewport` (`vw > 0 && vh > 0 && tex.width() >= vw && tex.height() >= vh`).
/// Returns `false` when the target texture is smaller than `viewport` (clamping and scaling NDC)
/// or `viewport` is empty.
pub fn apply_subrect_viewport(
    pass: &mut rune_gpu::RenderPass<'_>,
    view: &rune_gpu::TextureView,
    viewport: [u32; 2],
) -> bool {
    let [vw, vh] = viewport;
    if vw == 0 || vh == 0 {
        return false;
    }
    let tex = view.texture();
    let (tw, th) = (tex.width(), tex.height());
    let verified_mip0 = tex.mip_level_count() == 1;
    if vw != tw || vh != th {
        let cw = vw.min(tw);
        let ch = vh.min(th);
        pass.set_viewport(0.0, 0.0, cw as f32, ch as f32, 0.0, 1.0);
        pass.set_scissor_rect(0, 0, cw, ch);
        return verified_mip0 && cw == vw && ch == vh;
    }
    verified_mip0
}

impl Renderer {
    /// Whether this frame contains at least one active, non-occluded `Kind::BackdropBlur`.
    #[inline]
    pub(crate) fn has_active_backdrop_blur(&self, viewport: (u32, u32), cull_root_blurs: bool) -> bool {
        if let Some(h) = backdrop_blur::hooks::get() {
            (h.has_active_backdrop_blur)(self, viewport, cull_root_blurs)
        } else {
            debug_assert!(
                !self.effects.iter().any(|(_, i)| i.kind() == Some(Kind::BackdropBlur)),
                "Kind::BackdropBlur queried without BACKDROP_BLUR_HOOK registered"
            );
            false
        }
    }

    #[cfg(any(feature = "layer-effects", test))]
    pub(crate) fn has_active_backdrop_blur_impl(&self, (vw, vh): (u32, u32), cull_root_blurs: bool) -> bool {
        vw > 0
            && vh > 0
            && self.effects.iter().any(|(at, i)| {
                i.kind() == Some(Kind::BackdropBlur)
                    && self.effect_target(*at).is_some_and(|(target, _)| {
                        !(target.is_none() && self.root_blur_occluded(*at, cull_root_blurs))
                    })
                    && backdrop_blur::plan_region(i, (vw, vh)).is_some()
            })
    }
}

#[cfg(test)]
#[path = "pass_tests.rs"]
mod pass_tests;
