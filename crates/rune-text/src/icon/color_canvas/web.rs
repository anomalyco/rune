#![forbid(unsafe_code)]
//! Synchronous browser Canvas 2D executor for [`super::ColorIconPlan`].

use std::cell::RefCell;

use wasm_bindgen::{JsCast, JsValue};

use super::{
    ColorIconPlan, FillRule, GradientStop, LineCap, LineJoin, PaintStyle, compile_color_icon,
};
use crate::icon::dynamic::IconData;

enum ScratchCanvas {
    Offscreen(
        web_sys::OffscreenCanvas,
        web_sys::OffscreenCanvasRenderingContext2d,
    ),
    Html(
        web_sys::HtmlCanvasElement,
        web_sys::CanvasRenderingContext2d,
    ),
}

thread_local! {
    static SCRATCH: RefCell<Option<ScratchCanvas>> = const { RefCell::new(None) };
}

fn create_scratch(px: u32) -> Option<ScratchCanvas> {
    let opts = js_sys::Object::new();
    js_sys::Reflect::set(
        &opts,
        &JsValue::from_str("willReadFrequently"),
        &JsValue::TRUE,
    )
    .ok();

    if let Ok(canvas) = web_sys::OffscreenCanvas::new(px, px)
        && let Ok(Some(ctx_obj)) = canvas.get_context_with_context_options("2d", opts.as_ref())
        && let Ok(ctx) = ctx_obj.dyn_into::<web_sys::OffscreenCanvasRenderingContext2d>()
    {
        return Some(ScratchCanvas::Offscreen(canvas, ctx));
    }

    let document = web_sys::window()?.document()?;
    let canvas: web_sys::HtmlCanvasElement =
        document.create_element("canvas").ok()?.dyn_into().ok()?;
    canvas.set_width(px);
    canvas.set_height(px);
    let ctx: web_sys::CanvasRenderingContext2d = canvas
        .get_context_with_context_options("2d", opts.as_ref())
        .ok()??
        .dyn_into()
        .ok()?;
    Some(ScratchCanvas::Html(canvas, ctx))
}

fn cap_str(cap: LineCap) -> &'static str {
    match cap {
        LineCap::Butt => "butt",
        LineCap::Round => "round",
        LineCap::Square => "square",
    }
}

fn join_str(join: LineJoin) -> &'static str {
    match join {
        LineJoin::Miter => "miter",
        LineJoin::Round => "round",
        LineJoin::Bevel => "bevel",
    }
}

fn add_stops(grad: &web_sys::CanvasGradient, stops: &[GradientStop]) {
    for stop in stops {
        grad.add_color_stop(stop.offset, &stop.color).ok();
    }
}

macro_rules! render_plan_on {
    ($ctx:expr, $plan:expr) => {{
        let ctx = $ctx;
        let px = $plan.px;
        let px_f = f64::from(px);
        ctx.set_transform(1.0, 0.0, 0.0, 1.0, 0.0, 0.0).ok()?;
        ctx.set_global_alpha(1.0);
        ctx.clear_rect(0.0, 0.0, px_f, px_f);

        for op in &$plan.ops {
            let Ok(path) = web_sys::Path2d::new_with_path_string(&op.path) else {
                continue;
            };
            ctx.save();

            // Apply inherited group and element <clipPath>/<mask> regions in device space first.
            let mut clipped_ok = true;
            if !op.clips.is_empty() {
                if ctx.set_transform(1.0, 0.0, 0.0, 1.0, 0.0, 0.0).is_ok() {
                    for clip_op in &op.clips {
                        if let Ok(clip_path) = web_sys::Path2d::new_with_path_string(&clip_op.path)
                        {
                            match clip_op.rule {
                                FillRule::NonZero => ctx.clip_with_path_2d(&clip_path),
                                FillRule::EvenOdd => ctx.clip_with_path_2d_and_winding(
                                    &clip_path,
                                    web_sys::CanvasWindingRule::Evenodd,
                                ),
                            }
                        } else {
                            clipped_ok = false;
                            break;
                        }
                    }
                } else {
                    clipped_ok = false;
                }
            }

            let [a, b, c, d, e, f] = op.ctm;
            if clipped_ok && ctx.set_transform(a, b, c, d, e, f).is_ok() {
                if let Some(fill) = &op.fill {
                    ctx.set_global_alpha(fill.alpha);
                    let applied = match &fill.paint {
                        PaintStyle::Color(color) => {
                            ctx.set_fill_style_str(color);
                            true
                        }
                        PaintStyle::LinearGradient(g) => {
                            let grad = ctx.create_linear_gradient(g.x0, g.y0, g.x1, g.y1);
                            add_stops(&grad, &g.stops);
                            ctx.set_fill_style_canvas_gradient(&grad);
                            true
                        }
                        PaintStyle::RadialGradient(g) => {
                            if let Ok(grad) =
                                ctx.create_radial_gradient(g.x0, g.y0, g.r0, g.x1, g.y1, g.r1)
                            {
                                add_stops(&grad, &g.stops);
                                ctx.set_fill_style_canvas_gradient(&grad);
                                true
                            } else {
                                false
                            }
                        }
                    };
                    if applied {
                        match fill.rule {
                            FillRule::NonZero => ctx.fill_with_path_2d(&path),
                            FillRule::EvenOdd => ctx.fill_with_path_2d_and_winding(
                                &path,
                                web_sys::CanvasWindingRule::Evenodd,
                            ),
                        }
                    }
                }

                if let Some(stroke) = &op.stroke {
                    let stroke_path = match &stroke.non_scaling_path {
                        Some(ns_d) => {
                            if ctx.set_transform(1.0, 0.0, 0.0, 1.0, 0.0, 0.0).is_ok() {
                                web_sys::Path2d::new_with_path_string(ns_d).ok()
                            } else {
                                None
                            }
                        }
                        None => Some(path.clone()),
                    };
                    if let Some(stroke_path) = stroke_path {
                        ctx.set_global_alpha(stroke.alpha);
                        let applied = match &stroke.paint {
                            PaintStyle::Color(color) => {
                                ctx.set_stroke_style_str(color);
                                true
                            }
                            PaintStyle::LinearGradient(g) => {
                                let grad = ctx.create_linear_gradient(g.x0, g.y0, g.x1, g.y1);
                                add_stops(&grad, &g.stops);
                                ctx.set_stroke_style_canvas_gradient(&grad);
                                true
                            }
                            PaintStyle::RadialGradient(g) => {
                                if let Ok(grad) =
                                    ctx.create_radial_gradient(g.x0, g.y0, g.r0, g.x1, g.y1, g.r1)
                                {
                                    add_stops(&grad, &g.stops);
                                    ctx.set_stroke_style_canvas_gradient(&grad);
                                    true
                                } else {
                                    false
                                }
                            }
                        };
                        if applied {
                            ctx.set_line_width(stroke.width);
                            ctx.set_line_cap(cap_str(stroke.cap));
                            ctx.set_line_join(join_str(stroke.join));
                            ctx.set_miter_limit(stroke.miter_limit);
                            if !stroke.dash.is_empty() {
                                let arr = js_sys::Array::new();
                                for &seg in &stroke.dash {
                                    arr.push(&JsValue::from_f64(seg));
                                }
                                ctx.set_line_dash(arr.as_ref()).ok();
                                ctx.set_line_dash_offset(stroke.dash_offset);
                            }
                            ctx.stroke_with_path(&stroke_path);
                        }
                    }
                }
            }
            ctx.restore();
        }

        let image = ctx.get_image_data(0.0, 0.0, px_f, px_f).ok()?;
        let rgba = image.data().0;
        let expected = (px as usize).checked_mul(px as usize)?.checked_mul(4)?;
        (rgba.len() == expected).then_some(rgba)
    }};
}

fn execute_plan(plan: &ColorIconPlan) -> Option<Vec<u8>> {
    let px = plan.px;
    SCRATCH
        .try_with(|cell| {
            let mut slot = cell.try_borrow_mut().ok()?;
            if slot.is_none() {
                *slot = create_scratch(px);
            }
            let scratch = slot.as_mut()?;
            match scratch {
                ScratchCanvas::Offscreen(canvas, ctx) => {
                    let (w, h) = (canvas.width(), canvas.height());
                    if w < px || h < px || w > px.max(128) || h > px.max(128) {
                        canvas.set_width(px);
                        canvas.set_height(px);
                    }
                    render_plan_on!(ctx, plan)
                }
                ScratchCanvas::Html(canvas, ctx) => {
                    let (w, h) = (canvas.width(), canvas.height());
                    if w < px || h < px || w > px.max(128) || h > px.max(128) {
                        canvas.set_width(px);
                        canvas.set_height(px);
                    }
                    render_plan_on!(ctx, plan)
                }
            }
        })
        .ok()
        .flatten()
}

pub(super) fn rasterize(
    icon: IconData<'_>,
    px: u32,
    current: &str,
    stroke_scale: f32,
) -> Option<Vec<u8>> {
    let plan = compile_color_icon(icon, px, current, stroke_scale)?;
    execute_plan(&plan)
}
