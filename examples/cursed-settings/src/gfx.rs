//! The compositor: Rune builds the settings window as usual; this draws it into one HDR frame
//! with the gags' effect layers slotted under or over the elements they belong to (by mark),
//! lights the whole window with rune-light when a gag needs the lights, and resolves once with
//! dither. With nothing burning it draws the plain UI and asks for no frames.

#[cfg(test)]
#[path = "gfx_tests.rs"]
mod tests;

use std::collections::HashMap;
use std::hash::BuildHasherDefault;

use rune::compose::{Compositor, Frame, is_glyph};
use rune::render::{Instance, KIND_LAYER, KIND_LAYER_END, KIND_RECT};
use rune_fx::{Fx, FxFrame, FxLayer, Rect, Shape};
use rune_light::{Light, LightRenderer, Prim, Scene as LightScene};

use crate::Cursed;
use crate::gags::{Anchor, FLUSH_SECONDS, Gags, In, SRC_NODE, Targets};
use crate::ui::{mark_material, mark_node, mat, node};

mod gpu;
use gpu::{HDR, Res, Timer, pass};

/// Fast unkeyed hashing for the per-frame anchor maps: internal node ids, never input.
type FxMap<K, V> = HashMap<K, V, BuildHasherDefault<rune_motion::Fx>>;

// ---------------------------------------------------------------- the compositor

#[derive(Default)]
pub struct Gfx {
    res: Option<Res>,
    gags: Gags,
    animating: bool,
    view_pending: bool,
    total_gpu: (f64, u32),
    frames: u32,
    lit_frames: u32,
    max_layers: usize,
}

/// Applies flattened `KIND_LAYER` opacity to `ins` without corrupting non-colour `border` payloads
/// (Windfoil outline glyphs store their GPU outline record metadata in `border`, wrapped images
/// store their placed rect in `border`, and layer headers store rotation/pivot in `border`).
fn apply_opacity(ins: &Instance, opacity: f32) -> Instance {
    let mut out = *ins;
    out.scale_opacity(opacity);
    out
}

/// How a marked rect stands on the UI plane (device px).
fn prim(ins: &Instance, material: u8, s: f32) -> Option<Prim> {
    if ins.fill[3] < 0.02 {
        return None;
    }
    let a = ins.fill[3].max(1e-4);
    let p = Prim::from_rune(ins.rect, ins.radii).albedo([ins.fill[0] / a, ins.fill[1] / a, ins.fill[2] / a]);
    Some(match material {
        mat::CARD => p.raised(5.0 * s).bevel(5.0 * s, 1.5 * s).gloss(0.45, 0.45),
        mat::CONTROL => p.on(5.0 * s).raised(2.5 * s).bevel(4.0 * s, 1.2 * s).gloss(0.6, 0.35),
        mat::SEL => p.raised(1.5 * s).bevel(4.0 * s, 0.8 * s).gloss(0.5, 0.4),
        _ => return None,
    })
}

impl Compositor<Cursed> for Gfx {
    fn features(&self) -> rune_gpu::Features {
        rune_gpu::Features::TIMESTAMP_QUERY
    }

    fn animating(&self) -> bool {
        self.animating || self.view_pending
    }

    fn release_gpu(&mut self) {
        self.res = None;
    }

    fn summary(&mut self, _device: &rune_gpu::Device) -> Option<String> {
        let (sum, n) = self.total_gpu;
        let gpu = if n > 0 { format!("gpu frame mean {:.3} ms over {n} timed frames", sum / n as f64) } else { "no GPU timestamps".to_owned() };
        Some(format!("cursed-settings: {gpu}; {} frames, {} lit, at most {} effect layers", self.frames, self.lit_frames, self.max_layers))
    }

    fn render(&mut self, f: &mut Frame<'_, Cursed>) {
        let device_key = f.device_key();
        if self.res.as_ref().is_none_or(|r| r.device_key != device_key || r.size != f.size || r.format != f.format) {
            self.res = None;
            self.res = Some(Res::new(f.device, f.queue, device_key, f.size, f.format, f.ui));
        }
        self.view_pending = false;
        f.device.poll(rune_gpu::PollType::Poll).ok();
        let res = self.res.as_mut().unwrap();
        let gpu_ms = res.timer.as_mut().and_then(|t| t.begin(f.encoder));
        let rt = &mut *f.rt;
        let scale = rt.env().scale;
        let now = rt.t;
        let t = now as f32;
        let (w, h) = f.size;
        let vp = Rect::new(0.0, 0.0, w as f32 / scale, h as f32 / scale);
        let pointer = rt.pointer().map(|p| [p.0, p.1]);

        // ---- state the compositor owns: the clock, flush timing, the demo pointer
        let mut dirty = false;
        {
            let st = &mut rt.state;
            st.now = now;
            if st.flush_requested {
                st.flush_requested = false;
                st.flush_t0 = Some(t);
                dirty = true;
            }
            if st.flush_t0.is_some_and(|t0| t > t0 + FLUSH_SECONDS + 0.4) {
                st.flush_t0 = None;
                dirty = true;
            }
            if st.show_cursor && st.cursor != pointer {
                st.cursor = pointer;
                dirty = true;
            }
        }
        if dirty {
            rt.invalidate();
            self.view_pending = true;
        }

        // ---- the gags
        let rect = |k: &str| rt.presented(k).filter(|(r, _)| r[2] > 0.0 && r[3] > 0.0).map(|(r, a)| (Rect::new(r[0], r[1], r[2], r[3]), a));
        let targets = Targets {
            fast: rect("fast-switch"),
            search: rect("search"),
            firewall: rect("firewall-switch"),
            allowed: rect("allowed-card"),
            ip: rect("ip-field"),
            fence: rect("fence-switch"),
            perimeter: rect("perimeter-card"),
            reload: rect("reload-btn"),
            cache: rect("cache-card"),
            sel: rect("nav-sel"),
        };
        let dark_theme = crate::ui::dark_theme(&rt.state, rt.env().system_dark);
        let tint = rune_theme_opencode::kit(dark_theme).c.layer_03;
        let out = self.gags.frame(&In {
            s: &rt.state,
            t,
            now,
            scale,
            vp,
            pointer,
            dark_theme,
            glass_tint: [tint.r, tint.g, tint.b],
            targets,
        });
        let mut anim = out.anim;
        let lit_on = out.lit > 0.002;
        let flushing = out.flush.is_some();

        // ---- partition Rune's instances
        let clear = rt.clear_color();
        let paint = rt.paint_buffers_mut();
        let inst = paint.instances;
        let marks = paint.marks;
        let mut main: Vec<Instance> = Vec::with_capacity(inst.len());
        let (mut base, mut text, mut nodel, mut top) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut prims: Vec<Prim> = Vec::new();
        // Hashed once or twice per instance per frame on small internal keys no input picks.
        let mut first: FxMap<u16, usize> = FxMap::default();
        let mut last: FxMap<u16, usize> = FxMap::default();
        // This demo owns a different effect graph: it splits glyphs from their backgrounds
        // and inserts effects between individual nodes. Preserve its existing flattened
        // opacity semantics until that graph can composite an entire scope after lighting.
        // Ordinary Rune compositors instead preserve scopes and call encode_layers (or paint
        // into `El::effect` slots with `Renderer::draw_with`).
        let mut opacity = 1.0f32;
        let mut opacity_stack = Vec::new();
        for (i, ins) in inst.iter().enumerate() {
            if ins.params[1] == KIND_LAYER {
                opacity_stack.push(opacity);
                let layer_opacity = if ins.fill[3].is_finite() { ins.fill[3].clamp(0.0, 1.0) } else { 1.0 };
                opacity *= layer_opacity;
                continue;
            }
            if ins.params[1] == KIND_LAYER_END {
                opacity = opacity_stack.pop().unwrap_or(1.0);
                continue;
            }
            let flattened = apply_opacity(ins, opacity);
            let ins = &flattened;
            let m = marks.get(i).copied().unwrap_or(0);
            let nd = mark_node(m);
            if nd == node::CURSOR {
                top.push(*ins);
                continue;
            }
            first.entry(nd).or_insert(main.len());
            if flushing && nd == node::CACHE {
                nodel.push(*ins);
            } else {
                main.push(*ins);
                if lit_on {
                    if is_glyph(ins) {
                        text.push(*ins);
                    } else {
                        base.push(*ins);
                        if ins.params[1] == KIND_RECT
                            && let Some(p) = prim(ins, mark_material(m), scale)
                        {
                            prims.push(p);
                        }
                    }
                }
            }
            last.insert(nd, main.len());
        }

        // ---- where each effect layer goes in the main list
        enum Op {
            Blit,
            Fx(usize),
        }
        let end = main.len();
        let mut ops: Vec<(usize, Op)> = Vec::new();
        if lit_on {
            ops.push((end, Op::Blit));
        }
        let mut lays = out.lays;
        if let Some((p, samples, rest)) = out.flush {
            let layer = Fx::motion_blur(p, samples).on(Shape::rounded(rest.x, rest.y, rest.w, rest.h, 8.0)).source(SRC_NODE, vp).at(t);
            lays.push(crate::gags::Lay { layer, anchor: Anchor::Over(node::CACHE) });
        }
        let mut layers: Vec<FxLayer> = Vec::new();
        let mut needs_bd: Vec<bool> = Vec::new();
        for l in lays {
            anim |= l.layer.is_animating();
            let pos = match l.anchor {
                Anchor::Under(n) => first.get(&n).copied(),
                Anchor::Over(n) => last.get(&n).copied(),
                Anchor::Top => Some(end),
            };
            let Some(pos) = pos else { continue };
            // Lit, the window is one image: effects go on top of it.
            let pos = if lit_on { end } else { pos };
            needs_bd.push(l.layer.fx.needs_backdrop());
            ops.push((pos, Op::Fx(layers.len())));
            layers.push(l.layer);
        }
        // `Blit` is pushed before every `Fx(i)`, and those in rising `i`: ranking them in that
        // push order makes the unstable sort match the stable one exactly.
        let rank = |op: &Op| match *op {
            Op::Fx(i) => i + 1,
            Op::Blit => 0,
        };
        ops.sort_unstable_by_key(|o| (o.0, rank(&o.1)));
        self.max_layers = self.max_layers.max(layers.len());

        // ---- upload and draw
        let ranges = f.ui.prepare_lists(f.device, f.queue, paint.atlas, &[&main, &base, &text, &nodel, &top], f.size);
        let sources = [&res.node.view];
        res.fx.prepare_with_encoder(
            f.device, f.queue, &mut *f.encoder,
            &FxFrame { viewport: [w, h], scale, layers: &layers, backdrop: Some(&res.backdrop.view), sources: &sources },
            &[],
        );
        let enc = &mut *f.encoder;
        let tq = res.timer.as_ref().and_then(Timer::query);
        let mut began = false;
        let mut stamp = |end: bool| {
            let first = !std::mem::replace(&mut began, true);
            tq.as_ref().filter(|_| first || end).map(|q| rune_gpu::RenderPassTimestampWrites {
                query_set: q,
                beginning_of_pass_write_index: first.then_some(0),
                end_of_pass_write_index: end.then_some(1),
            })
        };
        if !nodel.is_empty() {
            let mut p = pass(enc, &res.node.view, Some([0.0; 4]), stamp(false));
            f.ui.draw_range(&mut p, HDR, ranges[3].clone());
        }
        let mut lit_drawn = false;
        if lit_on {
            let a = clear[3].max(1e-4);
            {
                let mut p = pass(enc, &res.base.view, Some([clear[0] / a, clear[1] / a, clear[2] / a, 1.0]), stamp(false));
                f.ui.draw_range(&mut p, HDR, ranges[1].clone());
            }
            {
                let mut p = pass(enc, &res.text.view, Some([0.0; 4]), None);
                f.ui.draw_range(&mut p, HDR, ranges[2].clone());
            }
            let mut lights: Vec<Light> = out.lights;
            if lights.is_empty() {
                // Ambient only (the brightness slider): one dark light keeps the pass running.
                lights.push(Light::point(0.0, 0.0, 1.0).intensity(0.0));
            }
            let mut st = out.settings;
            st.time = t;
            let light = res.light.get_or_insert_with(|| LightRenderer::new(f.device, f.queue, w, h, HDR));
            lit_drawn = light.render(f.device, f.queue, enc, &LightScene { prims: &prims, lights: &lights, settings: st, emission: None }, &res.base.view, &res.text.view, &res.lit.view);
            f.queue.write_buffer(&res.blit_alpha, 0, bytemuck::cast_slice(&[out.lit, 0.0, 0.0, 0.0]));
            self.lit_frames += 1;
        }
        let mut cursor = 0usize;
        let mut rp = pass(enc, &res.scene.view, Some(clear), stamp(false)).forget_lifetime();
        let main_range = ranges[0].clone();
        for (pos, op) in ops {
            if pos > cursor {
                f.ui.draw_range(&mut rp, HDR, main_range.start + cursor as u32..main_range.start + pos as u32);
                cursor = pos;
            }
            match op {
                Op::Blit => {
                    if lit_drawn {
                        rp.set_pipeline(&res.blit.pipeline);
                        rp.set_bind_group(0, &res.blit_bg, &[]);
                        rp.draw(0..3, 0..1);
                    }
                }
                Op::Fx(i) => {
                    if needs_bd[i] {
                        drop(rp);
                        enc.copy_texture_to_texture(
                            rune_gpu::TexelCopyTextureInfo { texture: &res.scene.tex, mip_level: 0, origin: rune_gpu::Origin3d::ZERO, aspect: rune_gpu::TextureAspect::All },
                            rune_gpu::TexelCopyTextureInfo { texture: &res.backdrop.tex, mip_level: 0, origin: rune_gpu::Origin3d::ZERO, aspect: rune_gpu::TextureAspect::All },
                            rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                        );
                        rp = pass(enc, &res.scene.view, None, None).forget_lifetime();
                    }
                    res.fx.draw_layer(&mut rp, i);
                }
            }
        }
        if cursor < end {
            f.ui.draw_range(&mut rp, HDR, main_range.start + cursor as u32..main_range.end);
        }
        f.ui.draw_range(&mut rp, HDR, ranges[4].clone());
        drop(rp);
        {
            let mut p = pass(enc, f.target, Some([0.0, 0.0, 0.0, 1.0]), stamp(true));
            p.set_pipeline(&res.resolve.pipeline);
            p.set_bind_group(0, &res.resolve_bg, &[]);
            p.draw(0..3, 0..1);
        }
        if let Some(tm) = res.timer.as_mut() {
            tm.end();
        }
        if let Some(g) = gpu_ms {
            self.total_gpu.0 += g as f64;
            self.total_gpu.1 += 1;
        }
        self.frames += 1;
        self.animating = anim;
    }
}
