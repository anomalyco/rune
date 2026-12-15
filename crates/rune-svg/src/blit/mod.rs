//! Strictly iterative (`Vec<LayerFrame>`) software SVG rasterizer and compositor.

pub mod pixmap;

#[cfg(feature = "svg")]
pub(crate) mod gradient;
#[cfg(feature = "svg")]
mod layer;
#[cfg(feature = "svg")]
pub(crate) mod mask;
#[cfg(feature = "svg")]
pub(crate) mod pattern;

#[cfg(feature = "svg")]
mod exec {
    use zeno::{Scratch, Transform};

    use crate::blit::gradient::GradientSampler;
    use crate::blit::mask::{apply_mask_plan, rasterize_clip_plan, rasterize_path_mask};
    use crate::blit::pattern::PatternSampler;
    use crate::blit::layer::{apply_rect_clip, compute_layer_rect, draw_image};
    use crate::blit::pixmap::{BlendMode, Pixmap, mul255, premul_rgba, scale_premul, src_over_pixel};
    use crate::compile::shapes::concat_tf;
    use crate::compile::{
        ClipPlan, CompiledSvg, DrawCmd, FillStyle, FilterPlan, MaskPlan, Paint, StrokeStyle,
    };
    use crate::limits::{CompileBudget, SvgError};
    use crate::path_stroke::dash::{DashScratch, EmitDashResult, emit_dashed, measure_contours};
    use crate::path_stroke::{PathBuf, PathStroker, Stroke, compute_resolution_scale};

    /// One isolated compositing layer on the iterative blitter's explicit heap stack.
    struct LayerFrame {
        pixmap: Option<Pixmap>,
        origin: [i32; 2],
        layer_tf: Transform,
        opacity: f32,
        blend_mode: BlendMode,
        rect_clip: Option<([f32; 4], Transform)>,
        clip: Option<Box<ClipPlan>>,
        mask: Option<Box<MaskPlan>>,
        filter: Option<Box<FilterPlan>>,
        skipped: bool,
    }

    /// Renders a compiled SVG document into a `width x height` premultiplied RGBA8 [`Pixmap`].
    pub(crate) fn render_compiled(
        compiled: &CompiledSvg,
        width: u32,
        height: u32,
        root_tf: Transform,
        current_color: [u8; 4],
        stroke_scale: f32,
        budget: &mut CompileBudget,
    ) -> Result<Pixmap, SvgError> {
        if !budget.fits_surface(width, height) {
            return Err(SvgError::new("SVG exceeds decoded pixel budget"));
        }
        budget.charge_pixmap(width, height)?;
        render_commands_into_pixmap(
            &compiled.cmds,
            width,
            height,
            root_tf,
            compiled.intrinsic,
            current_color,
            stroke_scale,
            budget,
        )
    }

    /// Executes a flat slice of [`DrawCmd`]s iteratively into a fresh `width x height` [`Pixmap`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_commands_into_pixmap(
        cmds: &[DrawCmd],
        width: u32,
        height: u32,
        root_tf: Transform,
        vp: [f32; 2],
        current_color: [u8; 4],
        stroke_scale: f32,
        budget: &mut CompileBudget,
    ) -> Result<Pixmap, SvgError> {
        let root_pm =
            Pixmap::new(width, height).ok_or_else(|| SvgError::new("empty SVG"))?;

        let mut stack: Vec<LayerFrame> = vec![LayerFrame {
            pixmap: Some(root_pm),
            origin: [0, 0],
            layer_tf: root_tf,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            rect_clip: None,
            clip: None,
            mask: None,
            filter: None,
            skipped: false,
        }];

        let mut scratch = Scratch::new();
        let mut stroker = PathStroker::new();
        let mut dash_scratch = DashScratch::default();
        let mut mask_buf: Vec<u8> = Vec::new();
        let mut stroke_out = PathBuf::new();
        let mut dashed_out = PathBuf::new();
        let mut skip_depth = 0usize;

        for cmd in cmds {
            if skip_depth > 0 {
                match cmd {
                    DrawCmd::PushLayer { .. } => skip_depth += 1,
                    DrawCmd::PopLayer => skip_depth -= 1,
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
                    let parent = stack.last().expect("layer stack always has root");
                    let parent_pm = parent.pixmap.as_ref().expect("active layer has pixmap");
                    let pw = parent_pm.width();
                    let ph = parent_pm.height();

                    let layer_rect = compute_layer_rect(
                        *layer_bbox_root,
                        root_tf,
                        parent.origin,
                        pw,
                        ph,
                        filter.as_deref(),
                        budget,
                    )?;

                    let Some([lx0, ly0, lw_i, lh_i]) = layer_rect else {
                        skip_depth = 1;
                        continue;
                    };
                    if lw_i <= 0 || lh_i <= 0 {
                        skip_depth = 1;
                        continue;
                    }
                    let (lw, lh) = (lw_i as u32, lh_i as u32);
                    if lw > budget.max_side || lh > budget.max_side {
                        return Err(SvgError::new("SVG layer exceeds maximum side"));
                    }
                    budget.charge_pixmap(lw, lh)?;
                    let Some(pm) = Pixmap::new(lw, lh) else {
                        skip_depth = 1;
                        continue;
                    };
                    let layer_tf = concat_tf(
                        Transform::new(1.0, 0.0, 0.0, 1.0, -(lx0 as f32), -(ly0 as f32)),
                        root_tf,
                    );
                    stack.push(LayerFrame {
                        pixmap: Some(pm),
                        origin: [lx0, ly0],
                        layer_tf,
                        opacity: *opacity,
                        blend_mode: *blend_mode,
                        rect_clip: *rect_clip,
                        clip: clip.clone(),
                        mask: mask.clone(),
                        filter: filter.clone(),
                        skipped: false,
                    });
                }
                DrawCmd::PopLayer => {
                    if stack.len() <= 1 {
                        continue;
                    }
                    let frame = stack.pop().expect("checked len > 1");
                    if frame.skipped {
                        continue;
                    }
                    let Some(mut pm) = frame.pixmap else {
                        continue;
                    };
                    let lw = pm.width() as usize;
                    let lh = pm.height() as usize;

                    if let Some((rc, rtf)) = frame.rect_clip {
                        apply_rect_clip(&mut pm, rc, concat_tf(frame.layer_tf, rtf), &mut scratch);
                    }
                    if let Some(ref clip_plan) = frame.clip {
                        let cmask = rasterize_clip_plan(
                            clip_plan,
                            frame.layer_tf,
                            lw,
                            lh,
                            &mut scratch,
                            budget,
                        )?;
                        pm.apply_alpha_mask(&cmask);
                    }
                    if let Some(ref filter_plan) = frame.filter {
                        pm = crate::filter::apply_filter(
                            &pm,
                            filter_plan,
                            frame.layer_tf,
                            vp,
                            current_color,
                            stroke_scale,
                            budget,
                        )?;
                    }
                    if let Some(ref mask_plan) = frame.mask {
                        apply_mask_plan(
                            &mut pm,
                            mask_plan,
                            frame.layer_tf,
                            vp,
                            current_color,
                            stroke_scale,
                            budget,
                        )?;
                    }

                    let parent = stack.last_mut().expect("parent layer exists");
                    if let Some(ref mut dst) = parent.pixmap {
                        dst.composite_pixmap(
                            &pm,
                            frame.origin[0] - parent.origin[0],
                            frame.origin[1] - parent.origin[1],
                            frame.opacity,
                            frame.blend_mode,
                        );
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
                    let frame = stack.last_mut().expect("active layer exists");
                    let Some(ref mut pm) = frame.pixmap else {
                        continue;
                    };
                    let dev_ctm = concat_tf(frame.layer_tf, *ctm);

                    if *stroke_first {
                        if let Some(st) = stroke {
                            draw_stroke(
                                pm,
                                path,
                                dev_ctm,
                                *object_bbox,
                                st,
                                *crisp_edges,
                                vp,
                                current_color,
                                stroke_scale,
                                &mut scratch,
                                &mut stroker,
                                &mut dash_scratch,
                                &mut dashed_out,
                                &mut stroke_out,
                                &mut mask_buf,
                                budget,
                            )?;
                        }
                        if let Some(fl) = fill {
                            draw_fill(
                                pm,
                                path,
                                dev_ctm,
                                *object_bbox,
                                fl,
                                *crisp_edges,
                                vp,
                                current_color,
                                stroke_scale,
                                &mut scratch,
                                &mut mask_buf,
                                budget,
                            )?;
                        }
                    } else {
                        if let Some(fl) = fill {
                            draw_fill(
                                pm,
                                path,
                                dev_ctm,
                                *object_bbox,
                                fl,
                                *crisp_edges,
                                vp,
                                current_color,
                                stroke_scale,
                                &mut scratch,
                                &mut mask_buf,
                                budget,
                            )?;
                        }
                        if let Some(st) = stroke {
                            draw_stroke(
                                pm,
                                path,
                                dev_ctm,
                                *object_bbox,
                                st,
                                *crisp_edges,
                                vp,
                                current_color,
                                stroke_scale,
                                &mut scratch,
                                &mut stroker,
                                &mut dash_scratch,
                                &mut dashed_out,
                                &mut stroke_out,
                                &mut mask_buf,
                                budget,
                            )?;
                        }
                    }
                }
                DrawCmd::DrawImage {
                    pixmap,
                    dst_rect,
                    ctm,
                    opacity,
                    par,
                } => {
                    let frame = stack.last_mut().expect("active layer exists");
                    let Some(ref mut pm) = frame.pixmap else {
                        continue;
                    };
                    let dev_ctm = concat_tf(frame.layer_tf, *ctm);
                    draw_image(pm, pixmap, *dst_rect, dev_ctm, *opacity, *par);
                }
            }
        }

        let root = stack.into_iter().next().expect("root frame");
        root.pixmap
            .ok_or_else(|| SvgError::new("empty SVG"))
    }

    fn draw_fill(
        pm: &mut Pixmap,
        path: &PathBuf,
        dev_ctm: Transform,
        object_bbox: [f32; 4],
        fill: &FillStyle,
        crisp_edges: bool,
        vp: [f32; 2],
        current_color: [u8; 4],
        stroke_scale: f32,
        scratch: &mut Scratch,
        mask_buf: &mut Vec<u8>,
        budget: &mut CompileBudget,
    ) -> Result<(), SvgError> {
        let mut dev_path = path.clone();
        if !dev_path.transform_in_place(dev_ctm) {
            return Ok(());
        }
        let w = pm.width() as usize;
        let h = pm.height() as usize;
        mask_buf.resize(w * h, 0);
        rasterize_path_mask(&dev_path, fill.rule, w, h, crisp_edges, scratch, mask_buf);
        composite_paint_with_mask(
            pm,
            mask_buf,
            &fill.paint,
            fill.opacity,
            object_bbox,
            dev_ctm,
            vp,
            current_color,
            stroke_scale,
            budget,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_stroke(
        pm: &mut Pixmap,
        path: &PathBuf,
        dev_ctm: Transform,
        object_bbox: [f32; 4],
        st: &StrokeStyle,
        crisp_edges: bool,
        vp: [f32; 2],
        current_color: [u8; 4],
        stroke_scale: f32,
        scratch: &mut Scratch,
        stroker: &mut PathStroker,
        dash_scratch: &mut DashScratch,
        dashed_out: &mut PathBuf,
        stroke_out: &mut PathBuf,
        mask_buf: &mut Vec<u8>,
        budget: &mut CompileBudget,
    ) -> Result<(), SvgError> {
        let effective_width = if st.non_scaling {
            st.width
        } else {
            st.width * stroke_scale
        };
        if !effective_width.is_finite() || effective_width <= 0.0 {
            return Ok(());
        }

        let stroke_spec = Stroke {
            width: effective_width,
            miter_limit: st.miter_limit,
            cap: st.cap,
            join: st.join,
        };

        let mut work_path;
        let (src_path, res_scale, post_tf) = if st.non_scaling {
            work_path = path.clone();
            if !work_path.transform_in_place(dev_ctm) {
                return Ok(());
            }
            (&work_path, 1.0f32, Transform::IDENTITY)
        } else {
            let rs = compute_resolution_scale(&dev_ctm);
            (path, rs, dev_ctm)
        };

        let to_stroke: &PathBuf = if !st.dasharray.is_empty() {
            let mut intervals = st.dasharray.clone();
            if intervals.len() % 2 == 1 {
                intervals.extend_from_within(..);
            }
            let mut seg_budget = 65_536usize;
            if measure_contours(src_path, res_scale, &mut seg_budget, dash_scratch).is_some() {
                match emit_dashed(dash_scratch, &intervals, st.dashoffset, 65_536, dashed_out) {
                    EmitDashResult::Dashed => dashed_out,
                    EmitDashResult::Empty | EmitDashResult::BudgetExceeded => return Ok(()),
                }
            } else {
                src_path
            }
        } else {
            src_path
        };

        if !stroker.stroke_into(to_stroke, &stroke_spec, res_scale, stroke_out) {
            return Ok(());
        }
        if !stroke_out.transform_in_place(post_tf) {
            return Ok(());
        }

        let w = pm.width() as usize;
        let h = pm.height() as usize;
        mask_buf.resize(w * h, 0);
        rasterize_path_mask(
            stroke_out,
            crate::aaa::Rule::NonZero,
            w,
            h,
            crisp_edges,
            scratch,
            mask_buf,
        );
        composite_paint_with_mask(
            pm,
            mask_buf,
            &st.paint,
            st.opacity,
            object_bbox,
            dev_ctm,
            vp,
            current_color,
            stroke_scale,
            budget,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn composite_paint_with_mask(
        pm: &mut Pixmap,
        mask: &[u8],
        paint: &Paint,
        opacity: f32,
        object_bbox: [f32; 4],
        dev_ctm: Transform,
        vp: [f32; 2],
        current_color: [u8; 4],
        stroke_scale: f32,
        budget: &mut CompileBudget,
    ) -> Result<(), SvgError> {
        let w = pm.width();
        let h = pm.height();
        let op_u8 = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        if op_u8 == 0 {
            return Ok(());
        }

        match paint {
            Paint::CurrentColor | Paint::Solid(_) => {
                let mut col = match paint {
                    Paint::CurrentColor => current_color,
                    Paint::Solid(c) => *c,
                    _ => unreachable!(),
                };
                if op_u8 < 255 {
                    col[3] = mul255(col[3], u16::from(op_u8));
                }
                if col[3] == 0 {
                    return Ok(());
                }
                let premul = premul_rgba(col[0], col[1], col[2], col[3]);
                for (dst, &cov) in pm.data_mut().chunks_exact_mut(4).zip(mask.iter()) {
                    if cov == 0 {
                        continue;
                    }
                    src_over_pixel(dst, scale_premul(premul, cov));
                }
            }
            Paint::Gradient(gdef) => {
                let Some(sampler) =
                    GradientSampler::new(gdef, object_bbox, dev_ctm, opacity, current_color, vp)
                else {
                    return Ok(());
                };
                for y in 0..h {
                    let row = (y as usize) * (w as usize);
                    for x in 0..w {
                        let cov = mask[row + x as usize];
                        if cov == 0 {
                            continue;
                        }
                        let sp = scale_premul(sampler.sample(x, y), cov);
                        let idx = (row + x as usize) * 4;
                        src_over_pixel(&mut pm.data_mut()[idx..idx + 4], sp);
                    }
                }
            }
            Paint::Pattern(pat) => {
                let Some(sampler) = PatternSampler::build(
                    pat,
                    dev_ctm,
                    opacity,
                    current_color,
                    stroke_scale,
                    budget,
                )?
                else {
                    return Ok(());
                };
                for y in 0..h {
                    let row = (y as usize) * (w as usize);
                    for x in 0..w {
                        let cov = mask[row + x as usize];
                        if cov == 0 {
                            continue;
                        }
                        let sp = scale_premul(sampler.sample(x, y), cov);
                        let idx = (row + x as usize) * 4;
                        src_over_pixel(&mut pm.data_mut()[idx..idx + 4], sp);
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(feature = "svg")]
pub(crate) use exec::{render_commands_into_pixmap, render_compiled};