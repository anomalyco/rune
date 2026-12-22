//! Strictly iterative (`Vec<RenderSession>` + `Vec<LayerFrame>`) software SVG rasterizer and
//! compositor with zero call-stack recursion across layers, clips, masks, patterns, and `<feImage>`.

pub mod pixmap;

#[cfg(feature = "svg")]
pub(crate) mod gradient;
#[cfg(feature = "svg")]
mod layer;
#[cfg(feature = "svg")]
pub(crate) mod mask;
#[cfg(feature = "svg")]
mod paint;
#[cfg(feature = "svg")]
pub(crate) mod pattern;

#[cfg(feature = "svg")]
pub(super) mod exec {
    use std::cell::{Cell, RefCell};

    use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};

    use crate::aaa::Scratch;
use crate::geom::Transform;

    use crate::blit::gradient::GradientLut;
    use crate::blit::layer::{apply_rect_clip, compute_layer_rect, draw_image};
    use crate::blit::mask::{apply_clip_plan, apply_rendered_mask};
    use crate::blit::paint::{composite_pattern_mask, run_fill_or_spawn, run_stroke_or_spawn};
    use crate::blit::pattern::{PatternSampler, PreparedPattern};
    use crate::blit::pixmap::{BlendMode, Pixmap};
    use crate::compile::shapes::concat_tf;
    use crate::compile::{ClipPlan, CompiledSvg, DrawCmd, FillStyle, FilterPlan, MaskPlan, StrokeStyle};
    use crate::filter::blur::try_new_pixmap;
    use crate::filter::{FilterExecState, FilterStep};
    use crate::limits::{CompileBudget, SvgError};
    use crate::path_stroke::dash::DashScratch;
    use crate::path_stroke::{PathBuf, PathBuilder, PathStroker};

    pub(super) struct LayerFrame<'a> {
        pub(super) pixmap: Pixmap,
        pub(super) charged_bytes: u64,
        pub(super) origin: [i32; 2],
        pub(super) layer_tf: Transform,
        pub(super) opacity: f32,
        pub(super) blend_mode: BlendMode,
        pub(super) rect_clip: Option<([f32; 4], Transform)>,
        pub(super) clip: Option<&'a ClipPlan>,
        pub(super) mask: Option<&'a MaskPlan>,
        pub(super) filter: Option<&'a FilterPlan>,
    }

    /// Pending layer-pop continuation paused while rendering a `<feImage>` or `<mask>` child session.
    pub(super) struct PendingPop<'a> {
        pm: Pixmap,
        charged_bytes: u64,
        origin: [i32; 2],
        layer_tf: Transform,
        opacity: f32,
        blend_mode: BlendMode,
        clip: Option<&'a ClipPlan>,
        mask: Option<&'a MaskPlan>,
        mask_depth: usize,
        filter_state: Option<Box<FilterExecState<'a>>>,
    }

    /// Pending `DrawPath` continuation paused while rendering a `<pattern>` tile child session.
    pub(super) struct PendingPatternDraw<'a> {
        pub(super) prepared: PreparedPattern,
        pub(super) mask: Vec<u8>,
        pub(super) mask_bytes: u64,
        pub(super) rect: [u32; 4],
        /// If `Some`, the second pass of `DrawPath` (either stroke after fill, or fill after stroke)
        /// still needs to run once the pattern pass completes.
        pub(super) second_pass: Option<SecondPass<'a>>,
    }

    pub(super) enum SecondPass<'a> {
        Fill(&'a PathBuf, Transform, [f32; 4], &'a FillStyle, bool),
        Stroke(&'a PathBuf, Transform, [f32; 4], &'a StrokeStyle, bool),
    }

    /// Continuation executed when a child [`RenderSession`] finishes and pops off `sessions`.
    pub(super) enum SessionCont<'a> {
        Root,
        FinishPattern(PendingPatternDraw<'a>),
        FinishFilterImage(PendingPop<'a>),
        FinishMask {
            pop: PendingPop<'a>,
            active_mask: &'a MaskPlan,
        },
    }

    pub(super) struct RenderSession<'a> {
        pub(super) cmds: &'a [DrawCmd],
        pub(super) pc: usize,
        pub(super) root_tf: Transform,
        pub(super) vp: [f32; 2],
        pub(super) stack: Vec<LayerFrame<'a>>,
        pub(super) skip_depth: usize,
        pub(super) cont: SessionCont<'a>,
    }

    pub(super) struct ScratchPools {
        pub(super) scratch: Scratch,
        pub(super) stroker: PathStroker,
        pub(super) dash_scratch: DashScratch,
        pub(super) dash_intervals: Vec<f32>,
        pub(super) mask_buf: Vec<u8>,
        pub(super) dev_path: PathBuf,
        pub(super) path_builder: PathBuilder,
        pub(super) stroke_out: PathBuf,
        pub(super) dashed_out: PathBuf,
        pub(super) grad_lut: Option<Box<GradientLut>>,
    }

    impl ScratchPools {
        fn new() -> Self {
            Self {
                scratch: Scratch::new(),
                stroker: PathStroker::new(),
                dash_scratch: DashScratch::default(),
                dash_intervals: Vec::new(),
                mask_buf: Vec::new(),
                dev_path: PathBuf::new(),
                path_builder: PathBuilder::new(),
                stroke_out: PathBuf::new(),
                dashed_out: PathBuf::new(),
                grad_lut: None,
            }
        }

        /// Clears pooled scratch lengths and releases oversized buffers, keeping `grad_lut` warm.
        pub(super) fn clear_and_cap(&mut self, max_bytes: usize) {
            self.scratch.clear();
            self.scratch.shrink_to_cap(max_bytes);
            if self.mask_buf.capacity() > max_bytes {
                self.mask_buf = Vec::new();
            } else {
                self.mask_buf.clear();
            }
            let path_cap = (max_bytes / 16).min(MAX_POOLED_PATH_CAP);
            for path in [&mut self.dev_path, &mut self.stroke_out, &mut self.dashed_out] {
                path.clear();
                path.shrink_scratch(path_cap);
            }
            self.path_builder.clear();
            self.path_builder.shrink_scratch(path_cap);
            self.stroker.clear_scratch();
            self.stroker.shrink_scratch(path_cap);
            self.dash_scratch.clear();
            self.dash_scratch.shrink_scratch(path_cap);
            let dash_cap = (max_bytes / std::mem::size_of::<f32>()).min(MAX_POOLED_DASH_INTERVALS);
            if self.dash_intervals.capacity() > dash_cap {
                self.dash_intervals = Vec::new();
            } else {
                self.dash_intervals.clear();
            }
        }
    }

    /// Maximum retained byte capacity for pooled `Scratch` and `mask_buf` between renders.
    pub(super) const MAX_POOLED_SCRATCH_BYTES: usize = 256 * 1024;
    const MAX_POOLED_PATH_CAP: usize = 4096;
    const MAX_POOLED_DASH_INTERVALS: usize = 1024;

    rune_core::tls::thread_local! {
        pub(super) static BLIT_POOLS: RefCell<Option<ScratchPools>> = const { RefCell::new(None) };
        pub(super) static BLIT_REST_GEN: Cell<u64> = const { Cell::new(0) };
        pub(super) static BLIT_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
    }

    fn take_blit_pools(cell: &RefCell<Option<ScratchPools>>) -> Option<ScratchPools> {
        cell.try_borrow_mut().ok().and_then(|mut slot| slot.take())
    }

    fn ensure_blit_hooks_registered() -> bool {
        let Ok(seen) = BLIT_HOOKS_REGISTERED.try_with(|flag| flag.replace(true)) else {
            return false;
        };
        if !seen {
            register_thread_rest_hook(release_blit_pools);
            register_thread_trim_hook(release_blit_pools);
        }
        true
    }

    fn release_blit_pools() {
        BLIT_REST_GEN.try_with(|epoch| epoch.set(epoch.get().wrapping_add(1))).ok();
        drop(BLIT_POOLS.try_with(take_blit_pools).ok().flatten());
    }

    /// RAII checkout guard for the calling thread's pooled [`ScratchPools`].
    ///
    /// Falls back to a fresh pool on re-entrancy or TLS teardown and skips put-back on drop if a
    /// thread trim/rest hook incremented `BLIT_REST_GEN` while the pool was checked out.
    pub(super) struct BlitPoolsGuard {
        pools: Option<ScratchPools>,
        rest_gen: Option<u64>,
    }

    impl BlitPoolsGuard {
        pub(super) fn acquire() -> Self {
            let unpooled = || Self { pools: Some(ScratchPools::new()), rest_gen: None };
            if !ensure_blit_hooks_registered() {
                return unpooled();
            }
            let Ok(rest_gen) = BLIT_REST_GEN.try_with(Cell::get) else { return unpooled() };
            let Ok(pooled) = BLIT_POOLS.try_with(take_blit_pools) else { return unpooled() };
            Self { pools: Some(pooled.unwrap_or_else(ScratchPools::new)), rest_gen: Some(rest_gen) }
        }

        #[inline]
        pub(super) fn pools_mut(&mut self) -> &mut ScratchPools {
            self.pools.as_mut().expect("blit pools present until drop")
        }
    }

    impl Drop for BlitPoolsGuard {
        fn drop(&mut self) {
            let mut incoming = self.pools.take();
            let (Some(pools), Some(rest_gen)) = (incoming.as_mut(), self.rest_gen) else { return };
            if BLIT_REST_GEN.try_with(Cell::get).ok() != Some(rest_gen) {
                return;
            }
            pools.clear_and_cap(MAX_POOLED_SCRATCH_BYTES);
            BLIT_POOLS
                .try_with(|cell| {
                    if let Ok(mut slot) = cell.try_borrow_mut() {
                        std::mem::swap(&mut *slot, &mut incoming);
                    }
                })
                .ok();
            drop(incoming);
        }
    }

    /// Renders a compiled SVG document into a `width x height` premultiplied RGBA8 [`Pixmap`]
    /// using strictly iterative heap worklists (zero Rust call-stack recursion).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_compiled(
        compiled: &CompiledSvg,
        width: u32,
        height: u32,
        root_tf: Transform,
        vp: [f32; 2],
        current_color: [u8; 4],
        stroke_scale: f32,
        budget: &mut CompileBudget,
    ) -> Result<Pixmap, SvgError> {
        if !budget.fits_surface(width, height) {
            return Err(SvgError::new("SVG exceeds decoded pixel budget"));
        }
        let root_charge = budget.charge_pixmap(width, height)?;
        let root_pm = Pixmap::new(width, height).ok_or_else(|| {
            budget.release_bytes(root_charge);
            SvgError::new("empty SVG")
        })?;

        let mut sessions: Vec<RenderSession<'_>> = vec![RenderSession {
            cmds: &compiled.cmds,
            pc: 0,
            root_tf,
            vp,
            stack: vec![LayerFrame {
                pixmap: root_pm,
                charged_bytes: root_charge,
                origin: [0, 0],
                layer_tf: root_tf,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                rect_clip: None,
                clip: None,
                mask: None,
                filter: None,
            }],
            skip_depth: 0,
            cont: SessionCont::Root,
        }];
        let mut pools_guard = BlitPoolsGuard::acquire();
        let pools = pools_guard.pools_mut();

        loop {
            let cur = sessions.last_mut().expect("session stack non-empty");
            if cur.pc >= cur.cmds.len() {
                let finished = sessions.pop().expect("session exists");
                let frame = finished
                    .stack
                    .into_iter()
                    .next()
                    .ok_or_else(|| SvgError::new("empty SVG"))?;
                let result_pm = frame.pixmap;
                let result_charge = frame.charged_bytes;

                match finished.cont {
                    SessionCont::Root => return Ok(result_pm),
                    SessionCont::FinishPattern(pending) => {
                        let sampler = PatternSampler::from_tile(pending.prepared, result_pm);
                        let parent = sessions.last_mut().expect("parent session");
                        let layer = parent.stack.last_mut().expect("active layer");
                        composite_pattern_mask(&mut layer.pixmap, &pending.mask, pending.rect, &sampler);
                        drop(sampler);
                        budget.release_bytes(result_charge);
                        drop(pending.mask);
                        budget.release_bytes(pending.mask_bytes);

                        if let Some(second) = pending.second_pass {
                            let child = match second {
                                SecondPass::Fill(path, dev_ctm, bbox, fl, crisp) => {
                                    run_fill_or_spawn(
                                        &mut layer.pixmap,
                                        path,
                                        dev_ctm,
                                        bbox,
                                        fl,
                                        crisp,
                                        parent.vp,
                                        current_color,
                                        None,
                                        pools,
                                        budget,
                                    )?
                                }
                                SecondPass::Stroke(path, dev_ctm, bbox, st, crisp) => {
                                    run_stroke_or_spawn(
                                        &mut layer.pixmap,
                                        path,
                                        dev_ctm,
                                        bbox,
                                        st,
                                        crisp,
                                        parent.vp,
                                        current_color,
                                        stroke_scale,
                                        None,
                                        pools,
                                        budget,
                                    )?
                                }
                            };
                            if let Some(sub) = child {
                                sessions.push(sub);
                            }
                        }
                    }
                    SessionCont::FinishFilterImage(mut pop) => {
                        let mut fs = pop.filter_state.take().expect("filter state present");
                        fs.supply_sub_render(result_pm, result_charge, budget)?;
                        pop.filter_state = Some(fs);
                        let parent = sessions.last_mut().expect("parent session");
                        if let Some(sub) =
                            advance_pop_layer(pop, parent, pools, budget)?
                        {
                            sessions.push(sub);
                        }
                    }
                    SessionCont::FinishMask {
                        mut pop,
                        active_mask,
                    } => {
                        apply_rendered_mask(
                            &mut pop.pm,
                            &result_pm,
                            active_mask.mask_type,
                            active_mask.rect_user,
                            active_mask.owner_ctm,
                            pop.layer_tf,
                        );
                        drop(result_pm);
                        budget.release_bytes(result_charge);
                        pop.mask = active_mask.parent_mask.as_deref();
                        let parent = sessions.last_mut().expect("parent session");
                        if let Some(sub) =
                            advance_pop_layer(pop, parent, pools, budget)?
                        {
                            sessions.push(sub);
                        }
                    }
                }
                continue;
            }

            let cmd = &cur.cmds[cur.pc];
            cur.pc += 1;

            if cur.skip_depth > 0 {
                match cmd {
                    DrawCmd::PushLayer { .. } => cur.skip_depth += 1,
                    DrawCmd::PopLayer => cur.skip_depth -= 1,
                    _ => {}
                }
                continue;
            }

            match cmd {
                DrawCmd::PushLayer {
                    opacity,
                    blend_mode,
                    rect_clip,
                    clip,
                    mask,
                    filter,
                    layer_bbox_root,
                } => {
                    let parent = cur.stack.last().expect("active layer");
                    let layer_rect = compute_layer_rect(
                        *layer_bbox_root,
                        cur.root_tf,
                        parent.origin,
                        parent.pixmap.width(),
                        parent.pixmap.height(),
                        filter.as_deref(),
                        budget,
                    )?;
                    let Some([lx0, ly0, lw_i, lh_i]) = layer_rect else {
                        cur.skip_depth = 1;
                        continue;
                    };
                    if lw_i <= 0 || lh_i <= 0 {
                        cur.skip_depth = 1;
                        continue;
                    }
                    let (lw, lh) = (lw_i as u32, lh_i as u32);
                    if lw > budget.max_side || lh > budget.max_side {
                        return Err(SvgError::new("SVG layer exceeds maximum side"));
                    }
                    let charge = budget.charge_pixmap(lw, lh)?;
                    let Some(pm) = Pixmap::new(lw, lh) else {
                        budget.release_bytes(charge);
                        cur.skip_depth = 1;
                        continue;
                    };
                    let layer_tf = concat_tf(
                        Transform::new(1.0, 0.0, 0.0, 1.0, -(lx0 as f32), -(ly0 as f32)),
                        cur.root_tf,
                    );
                    cur.stack.push(LayerFrame {
                        pixmap: pm,
                        charged_bytes: charge,
                        origin: [lx0, ly0],
                        layer_tf,
                        opacity: *opacity,
                        blend_mode: *blend_mode,
                        rect_clip: *rect_clip,
                        clip: clip.as_deref(),
                        mask: mask.as_deref(),
                        filter: filter.as_deref(),
                    });
                }
                DrawCmd::PopLayer => {
                    if cur.stack.len() <= 1 {
                        continue;
                    }
                    let mut frame = cur.stack.pop().expect("len > 1");
                    let cur_vp = cur.vp;
                    if let Some((rc, rtf)) = frame.rect_clip {
                        apply_rect_clip(
                            &mut frame.pixmap,
                            rc,
                            concat_tf(frame.layer_tf, rtf),
                            &mut pools.scratch,
                            &mut pools.mask_buf,
                            &mut pools.path_builder,
                            &mut pools.dev_path,
                        );
                    }
                    // Spec order (SVG 1.1 / Filter Effects): Filter -> ClipPath -> Mask -> Composite!
                    let pop = if let Some(fp) = frame.filter {
                        let mut fs = Box::new(FilterExecState::new(
                            frame.pixmap,
                            fp,
                            frame.layer_tf,
                            cur_vp,
                        ));
                        fs.set_parent_saved_live(suspended_filter_saved_live(&sessions));
                        // Placeholder 1x1 pm swapped out when filter finishes.
                        PendingPop {
                            pm: Pixmap::new(1, 1).expect("1x1"),
                            charged_bytes: frame.charged_bytes,
                            origin: frame.origin,
                            layer_tf: frame.layer_tf,
                            opacity: frame.opacity,
                            blend_mode: frame.blend_mode,
                            clip: frame.clip,
                            mask: frame.mask,
                            mask_depth: 0,
                            filter_state: Some(fs),
                        }
                    } else {
                        PendingPop {
                            pm: frame.pixmap,
                            charged_bytes: frame.charged_bytes,
                            origin: frame.origin,
                            layer_tf: frame.layer_tf,
                            opacity: frame.opacity,
                            blend_mode: frame.blend_mode,
                            clip: frame.clip,
                            mask: frame.mask,
                            mask_depth: 0,
                            filter_state: None,
                        }
                    };
                    if let Some(cur) = sessions.last_mut() {
                        if let Some(sub) = advance_pop_layer(pop, cur, pools, budget)? {
                            sessions.push(sub);
                        }
                    }
                }
                DrawCmd::DrawPath {
                    path,
                    ctm,
                    fill,
                    stroke,
                    stroke_first,
                    crisp_edges,
                    object_bbox,
                } => {
                    let vp = cur.vp;
                    let layer = cur.stack.last_mut().expect("active layer");
                    let dev_ctm = concat_tf(layer.layer_tf, *ctm);
                    let child = if *stroke_first {
                        let second = fill
                            .as_ref()
                            .map(|fl| SecondPass::Fill(path, dev_ctm, *object_bbox, fl, *crisp_edges));
                        if let Some(st) = stroke {
                            match run_stroke_or_spawn(
                                &mut layer.pixmap,
                                path,
                                dev_ctm,
                                *object_bbox,
                                st,
                                *crisp_edges,
                                vp,
                                current_color,
                                stroke_scale,
                                second,
                                pools,
                                budget,
                            )? {
                                Some(sub) => Some(sub),
                                None => match fill {
                                    Some(fl) => run_fill_or_spawn(
                                        &mut layer.pixmap,
                                        path,
                                        dev_ctm,
                                        *object_bbox,
                                        fl,
                                        *crisp_edges,
                                        vp,
                                        current_color,
                                        None,
                                        pools,
                                        budget,
                                    )?,
                                    None => None,
                                },
                            }
                        } else if let Some(fl) = fill {
                            run_fill_or_spawn(
                                &mut layer.pixmap,
                                path,
                                dev_ctm,
                                *object_bbox,
                                fl,
                                *crisp_edges,
                                vp,
                                current_color,
                                None,
                                pools,
                                budget,
                            )?
                        } else {
                            None
                        }
                    } else {
                        let second = stroke
                            .as_ref()
                            .map(|st| SecondPass::Stroke(path, dev_ctm, *object_bbox, st, *crisp_edges));
                        if let Some(fl) = fill {
                            match run_fill_or_spawn(
                                &mut layer.pixmap,
                                path,
                                dev_ctm,
                                *object_bbox,
                                fl,
                                *crisp_edges,
                                vp,
                                current_color,
                                second,
                                pools,
                                budget,
                            )? {
                                Some(sub) => Some(sub),
                                None => match stroke {
                                    Some(st) => run_stroke_or_spawn(
                                        &mut layer.pixmap,
                                        path,
                                        dev_ctm,
                                        *object_bbox,
                                        st,
                                        *crisp_edges,
                                        vp,
                                        current_color,
                                        stroke_scale,
                                        None,
                                        pools,
                                        budget,
                                    )?,
                                    None => None,
                                },
                            }
                        } else if let Some(st) = stroke {
                            run_stroke_or_spawn(
                                &mut layer.pixmap,
                                path,
                                dev_ctm,
                                *object_bbox,
                                st,
                                *crisp_edges,
                                vp,
                                current_color,
                                stroke_scale,
                                None,
                                pools,
                                budget,
                            )?
                        } else {
                            None
                        }
                    };
                    if let Some(sub) = child {
                        sessions.push(sub);
                    }
                }
                DrawCmd::DrawImage {
                    pixmap,
                    dst_rect,
                    ctm,
                    opacity,
                    par,
                } => {
                    let layer = cur.stack.last_mut().expect("active layer");
                    let dev_ctm = concat_tf(layer.layer_tf, *ctm);
                    draw_image(&mut layer.pixmap, pixmap, *dst_rect, dev_ctm, *opacity, *par);
                }
            }
        }
    }

    fn suspended_filter_saved_live(sessions: &[RenderSession<'_>]) -> u64 {
        sessions
            .iter()
            .filter_map(|s| match &s.cont {
                SessionCont::FinishFilterImage(p) | SessionCont::FinishMask { pop: p, .. } => {
                    p.filter_state.as_deref().map(FilterExecState::suspended_saved_live)
                }
                SessionCont::Root | SessionCont::FinishPattern(_) => None,
            })
            .fold(0u64, u64::saturating_add)
    }

    /// Advances a popped layer strictly through `Filter -> ClipPath -> Mask -> Composite` without recursion.
    fn advance_pop_layer<'a>(
        mut pop: PendingPop<'a>,
        parent_session: &mut RenderSession<'a>,
        pools: &mut ScratchPools,
        budget: &mut CompileBudget,
    ) -> Result<Option<RenderSession<'a>>, SvgError> {
        // 1. Filter stage (runs BEFORE ClipPath and Mask per SVG 1.1 / Filter Effects spec).
        if let Some(fs) = pop.filter_state.take() {
            match fs.step(budget)? {
                Ok(filtered_pm) => {
                    pop.pm = filtered_pm;
                }
                Err((mut paused_fs, FilterStep::NeedSubRender { cmds, width, height, layer_tf, vp })) => {
                    let charge = match budget.charge_pixmap(width, height) {
                        Ok(charge) => charge,
                        Err(e) => {
                            paused_fs.release_all_extra(budget);
                            drop(paused_fs);
                            budget.release_bytes(pop.charged_bytes);
                            return Err(e);
                        }
                    };
                    let pm = match try_new_pixmap(width, height) {
                        Ok(pm) => pm,
                        Err(e) => {
                            paused_fs.release_all_extra(budget);
                            drop(paused_fs);
                            budget.release_bytes(charge);
                            budget.release_bytes(pop.charged_bytes);
                            return Err(e);
                        }
                    };
                    pop.filter_state = Some(paused_fs);
                    return Ok(Some(RenderSession {
                        cmds,
                        pc: 0,
                        root_tf: layer_tf,
                        vp,
                        stack: vec![LayerFrame {
                            pixmap: pm,
                            charged_bytes: charge,
                            origin: [0, 0],
                            layer_tf,
                            opacity: 1.0,
                            blend_mode: BlendMode::Normal,
                            rect_clip: None,
                            clip: None,
                            mask: None,
                            filter: None,
                        }],
                        skip_depth: 0,
                        cont: SessionCont::FinishFilterImage(pop),
                    }));
                }

            }
        }

        // 2. ClipPath stage.
        if let Some(clip_plan) = pop.clip.take() {
            apply_clip_plan(
                &mut pop.pm,
                clip_plan,
                pop.layer_tf,
                &mut pools.scratch,
                &mut pools.dev_path,
                &mut pools.mask_buf,
                budget,
            )?;
        }

        // 3. Mask stage (iteratively spawns child RenderSession per mask level).
        if let Some(active_mask) = pop.mask.take() {
            pop.mask_depth += 1;
            if pop.mask_depth > budget.max_xml_depth {
                budget.release_bytes(pop.charged_bytes);
                return Err(SvgError::new("SVG mask nesting is too deep"));
            }
            let mw = pop.pm.width();
            let mh = pop.pm.height();
            let mcharge = budget.charge_pixmap(mw, mh)?;
            let Ok(mpm) = try_new_pixmap(mw, mh) else {
                budget.release_bytes(mcharge);
                budget.release_bytes(pop.charged_bytes);
                return Err(SvgError::new("SVG mask buffer allocation failed"));
            };
            let mtf = pop.layer_tf;
            let mvp = parent_session.vp;
            return Ok(Some(RenderSession {
                cmds: &active_mask.cmds,
                pc: 0,
                root_tf: mtf,
                vp: mvp,
                stack: vec![LayerFrame {
                    pixmap: mpm,
                    charged_bytes: mcharge,
                    origin: [0, 0],
                    layer_tf: mtf,
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    rect_clip: None,
                    clip: None,
                    mask: None,
                    filter: None,
                }],
                skip_depth: 0,
                cont: SessionCont::FinishMask { pop, active_mask },
            }));
        }

        // 4. Composite onto parent layer and release temporary layer buffer charge.
        let dst = parent_session.stack.last_mut().expect("parent layer");
        dst.pixmap.composite_pixmap(
            &pop.pm,
            pop.origin[0] - dst.origin[0],
            pop.origin[1] - dst.origin[1],
            pop.opacity,
            pop.blend_mode,
        );
        drop(pop.pm);
        budget.release_bytes(pop.charged_bytes);
        Ok(None)
    }
}

#[cfg(feature = "svg")]
pub(crate) use exec::render_compiled;

#[cfg(test)]
mod blit_fast_tests;
#[cfg(all(test, feature = "svg"))]
mod scratch_tests;
#[cfg(all(test, feature = "svg"))]
mod tests;
