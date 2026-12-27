#![forbid(unsafe_code)]
//! Synchronous browser Canvas 2D executor for [`rune_svg::CanvasIconPlan`], driven directly by
//! [`rune_svg::compile_icon_plan`] when `rune-text` is built on browser `wasm32` with
//! `web-browser` enabled and `svg` disabled.

use std::cell::RefCell;

use rune_svg::aaa::Rule;
use rune_svg::{CanvasGradientStop, CanvasIconPlan, CanvasPaint, compile_icon_plan};
use wasm_bindgen::{JsCast, JsValue};
use rune_svg::{Cap, Join};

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

fn cap_str(cap: Cap) -> &'static str {
    match cap {
        Cap::Butt => "butt",
        Cap::Round => "round",
        Cap::Square => "square",
    }
}

fn join_str(join: Join) -> &'static str {
    match join {
        Join::Miter => "miter",
        Join::Round => "round",
        Join::Bevel => "bevel",
    }
}

fn add_stops(grad: &web_sys::CanvasGradient, stops: &[CanvasGradientStop]) {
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
                                Rule::NonZero => ctx.clip_with_path_2d(&clip_path),
                                Rule::EvenOdd => ctx.clip_with_path_2d_and_winding(
                                    &clip_path,
                                    web_sys::CanvasWindingRule::Evenodd,
                                ),
                                Rule::InverseNonZero | Rule::InverseEvenOdd => {
                                    clipped_ok = false;
                                    break;
                                }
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
                        CanvasPaint::Color(color) => {
                            ctx.set_fill_style_str(color);
                            true
                        }
                        CanvasPaint::LinearGradient(g) => {
                            let grad = ctx.create_linear_gradient(g.x0, g.y0, g.x1, g.y1);
                            add_stops(&grad, &g.stops);
                            ctx.set_fill_style_canvas_gradient(&grad);
                            true
                        }
                        CanvasPaint::RadialGradient(g) => {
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
                            Rule::NonZero => ctx.fill_with_path_2d(&path),
                            Rule::EvenOdd => ctx.fill_with_path_2d_and_winding(
                                &path,
                                web_sys::CanvasWindingRule::Evenodd,
                            ),
                            Rule::InverseNonZero | Rule::InverseEvenOdd => {}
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
                            CanvasPaint::Color(color) => {
                                ctx.set_stroke_style_str(color);
                                true
                            }
                            CanvasPaint::LinearGradient(g) => {
                                let grad = ctx.create_linear_gradient(g.x0, g.y0, g.x1, g.y1);
                                add_stops(&grad, &g.stops);
                                ctx.set_stroke_style_canvas_gradient(&grad);
                                true
                            }
                            CanvasPaint::RadialGradient(g) => {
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

fn execute_plan(plan: &CanvasIconPlan) -> Option<Vec<u8>> {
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

pub fn rasterize_web(
    icon: IconData<'_>,
    px: u32,
    current_rgba: [u8; 4],
    stroke_scale: f32,
) -> Option<Vec<u8>> {
    let vb = icon.view_box()?;
    let plan = compile_icon_plan(icon.body, vb, px, current_rgba, stroke_scale).ok()?;
    let canvas_plan = plan.to_canvas_ops()?;
    execute_plan(&canvas_plan)
}