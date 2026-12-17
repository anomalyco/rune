//! Per-node shutter motion-blur resolution (`El::motion_blur`, `El::live_motion_blur`,
//! `El::live_motion_blur_affine`).

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use rune_motion::prop;

use crate::runtime::RuntimeCore;
use crate::runtime::motion::props::{P_MOTION_BLUR, P_MOTION_BLUR_AFFINE, P_SCALE};
use crate::runtime::types::Node;

impl PaintBuildLayersMotionBlurCoreExt for RuntimeCore {
    #[inline]
    fn resolve_node_motion_blur(
        &self,
        n: &Node,
        layer_instance: u32,
        box_rect: [f32; 4],
        eff_scale: f32,
    ) -> Option<crate::render::LayerMotionBlurDraw> {
        if self.reduced_motion {
            return None;
        }
        let cfg = n.vis.cold.get().and_then(|vc| vc.motion_blur.as_deref()).copied();
        let (has_live_xy, has_live_affine) = n.cold.get().map_or((false, false), |c| {
            let mut xy = false;
            let mut aff = false;
            for b in &c.live {
                match b.property {
                    crate::live::Property::MotionBlur => xy = true,
                    crate::live::Property::MotionBlurAffine => aff = true,
                    _ => {}
                }
            }
            (xy, aff)
        });
        if cfg.is_none() && !has_live_xy && !has_live_affine {
            return None;
        }
        self.compute_node_motion_blur_cold(
            n,
            cfg,
            (has_live_xy, has_live_affine),
            layer_instance,
            box_rect,
            eff_scale,
        )
    }

    #[cold]
    #[inline(never)]
    fn compute_node_motion_blur_cold(
        &self,
        n: &Node,
        cfg: Option<crate::el::motion::MotionBlur>,
        (has_live_xy, has_live_affine): (bool, bool),
        layer_instance: u32,
        box_rect: [f32; 4],
        eff_scale: f32,
    ) -> Option<crate::render::LayerMotionBlurDraw> {
        let spec = cfg.unwrap_or(crate::el::motion::MotionBlur::NONE);
        let exposure = spec.exposure();
        let max_radius_px = spec.max_radius() * eff_scale;
        if exposure <= 0.0 || max_radius_px < crate::render::layers::motion_blur::MIN_MOTION_BLUR_PX {
            return None;
        }
        let mut disp_pt = [0.0f32; 2];
        let mut d_angle = 0.0f32;
        let mut d_scale = 0.0f32;
        let mut lin_resize = [0.0f32; 2];
        if has_live_xy && let Some(v) = self.scene.get(n.id, P_MOTION_BLUR) {
            disp_pt[0] += v.x * exposure;
            disp_pt[1] += v.y * exposure;
        }
        if has_live_affine && let Some(c) = self.scene.get(n.id, P_MOTION_BLUR_AFFINE) {
            disp_pt[0] += c.0[0] * exposure;
            disp_pt[1] += c.0[1] * exposure;
            d_angle += c.0[2] * exposure;
            d_scale += c.0[3] * exposure;
        }
        let [ox, oy] = n.vis.origin.unwrap_or([0.5, 0.5]);
        if let Some(c) = cfg {
            let [dx, dy] = c.displacement();
            disp_pt[0] += dx;
            disp_pt[1] += dy;
            d_angle += c.angular_displacement();
            d_scale += c.scale_displacement();
            if c.tracks_auto() {
                let store = self.scene.store();
                if store.is_animating(n.id, prop::FRAME)
                    && let Some(vf) = store.velocity::<rune_motion::Rect>(n.id, prop::FRAME)
                {
                    disp_pt[0] += (vf.x + ox * vf.w) * exposure;
                    disp_pt[1] += (vf.y + oy * vf.h) * exposure;
                    let bw_pt = (box_rect[2] / eff_scale.max(1e-4)).max(0.0);
                    let bh_pt = (box_rect[3] / eff_scale.max(1e-4)).max(0.0);
                    if bw_pt > 1e-3 {
                        lin_resize[0] += (vf.w / bw_pt) * exposure;
                    }
                    if bh_pt > 1e-3 {
                        lin_resize[1] += (vf.h / bh_pt) * exposure;
                    }
                }
                if store.is_animating(n.id, prop::OFFSET)
                    && let Some(vo) = store.velocity::<rune_motion::Vec2>(n.id, prop::OFFSET)
                {
                    disp_pt[0] += vo.x * exposure;
                    disp_pt[1] += vo.y * exposure;
                }
                if store.is_animating(n.id, prop::ROTATION)
                    && let Some(vr) = store.velocity::<f32>(n.id, prop::ROTATION)
                {
                    d_angle += vr * exposure;
                }
                if store.is_animating(n.id, prop::SCALE)
                    && let Some(vs) = store.velocity::<f32>(n.id, prop::SCALE)
                {
                    let cur = self.scene.get(n.id, prop::SCALE).unwrap_or(1.0).abs().max(1e-3);
                    d_scale += (vs / cur) * exposure;
                }
                if store.is_animating(n.id, P_SCALE)
                    && let Some(vs) = store.velocity::<f32>(n.id, P_SCALE)
                {
                    let cur = self.scene.get(n.id, P_SCALE).unwrap_or(1.0).abs().max(1e-3);
                    d_scale += (vs / cur) * exposure;
                }
            }
        }
        let pivot = [box_rect[0] + ox * box_rect[2], box_rect[1] + oy * box_rect[3]];
        let offset_px = [disp_pt[0] * eff_scale, disp_pt[1] * eff_scale];
        let linear = [d_scale + lin_resize[0], -d_angle, d_angle, d_scale + lin_resize[1]];
        crate::render::LayerMotionBlurDraw::new(
            layer_instance,
            box_rect,
            pivot,
            offset_px,
            linear,
            max_radius_px,
            spec.smooth_shutter(),
        )
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildLayersMotionBlurCoreExt {
    fn resolve_node_motion_blur(&self, n: &Node, layer_instance: u32, box_rect: [f32; 4], eff_scale: f32) -> Option<crate::render::LayerMotionBlurDraw>;
    fn compute_node_motion_blur_cold(&self, n: &Node, cfg: Option<crate::el::motion::MotionBlur>, arg0: (bool, bool), layer_instance: u32, box_rect: [f32; 4], eff_scale: f32) -> Option<crate::render::LayerMotionBlurDraw>;
}
