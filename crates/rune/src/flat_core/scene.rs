#![forbid(unsafe_code)]
//! Reusable pre-order SoA element tree with FNV-1a keys, hit testing, focus, and springs.

use std::ops::Range;

use rune_core::Color;
use rune_core::cold::SharedBox;
use rune_el::el::{ElFlags, PressFn};
use rune_el::{El, Shadow, TextSpec};
use rune_layout::CompactStyle;

use super::spring::{Prop, SpringParams, SpringTable};

pub(crate) const NO_NODE: u32 = u32::MAX;
pub(crate) const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const UNCLIPPED: [f32; 4] = [-1e6, -1e6, 1e6, 1e6];

pub(crate) fn fnv(h: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(h, |a, &b| {
        (a ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

fn over(top: Color, bot: Color) -> Color {
    let a = top.a.clamp(0.0, 1.0);
    let (inv, oa) = (1.0 - a, a + bot.a * (1.0 - a));
    if a <= 0.0 {
        return bot;
    }
    if oa <= 0.0 {
        return Color::TRANSPARENT;
    }
    let ch = |t, b| (t * a + b * bot.a * inv) / oa;
    let (r, g, b) = (ch(top.r, bot.r), ch(top.g, bot.g), ch(top.b, bot.b));
    Color { r, g, b, a: oa }
}

/// Per-node visual/interaction metadata stored beside hot SoA geometry columns.
#[derive(Clone)]
pub(crate) struct NodePaint {
    pub(crate) fill: Color,
    pub(crate) hover: Color,
    pub(crate) hover_fill: Option<Color>,
    pub(crate) focus_fill: Option<Color>,
    pub(crate) border: Color,
    pub(crate) border_w: f32,
    pub(crate) radii: [f32; 4],
    pub(crate) opacity: f32,
    pub(crate) motion: Option<SpringParams>,
    pub(crate) shadows: Range<u32>,
    pub(crate) clips: bool,
    pub(crate) inert: bool,
    pub(crate) focusable: bool,
}

/// Flattened pre-order (painter-order) SoA scene reused across frames.
#[derive(Default)]
pub(crate) struct FlatScene {
    pub(crate) key_hash: Vec<u64>,
    pub(crate) parent: Vec<u32>,
    /// `[first_child, next_sibling]` indices (`NO_NODE` when absent).
    pub(crate) links: Vec<[u32; 2]>,
    pub(crate) style: Vec<CompactStyle>,
    pub(crate) local_rect: Vec<[f32; 4]>,
    pub(crate) world_rect: Vec<[f32; 4]>,
    pub(crate) clip_rect: Vec<[f32; 4]>,
    pub(crate) painted_fill: Vec<Color>,
    pub(crate) paint: Vec<NodePaint>,
    pub(crate) on_press: Vec<Option<PressFn>>,
    pub(crate) text: Vec<Option<SharedBox<TextSpec>>>,
    pub(crate) shadows: Vec<Shadow>,
}

impl FlatScene {
    pub(crate) fn len(&self) -> usize {
        self.key_hash.len()
    }

    /// Replaces scene contents with a pre-order flattening of `root`, retaining capacities.
    pub(crate) fn flatten(&mut self, root: El) {
        macro_rules! clr { ($($f:ident),*) => { $(self.$f.clear();)* }; }
        clr!(key_hash, parent, links, style, local_rect, world_rect);
        clr!(clip_rect, painted_fill, paint, on_press, text, shadows);
        self.push_el(root, (NO_NODE, FNV_OFFSET, 0, 1.0, false, None));
    }

    fn push_el(
        &mut self,
        mut el: El,
        inh: (u32, u64, u32, f32, bool, Option<SpringParams>),
    ) -> u32 {
        let (par, ph, ord, pop, pinert, imot) = inh;
        let h0 = fnv(ph, &[0xff]);
        let hash = match el.key_ref() {
            Some(k) => fnv(fnv(h0, &[1]), k.as_bytes()),
            None => fnv(
                fnv(fnv(h0, &[0]), el.role_name().as_bytes()),
                &ord.to_le_bytes(),
            ),
        }
        .max(1);
        let inert = pinert || el.flags.has(ElFlags::INERT);
        let o = el.vis.opacity;
        let opacity = pop * if o.is_finite() { o } else { 1.0 }.clamp(0.0, 1.0);
        let (vc, vr) = (el.vis.cold.get(), el.vis.cold.rare_get());
        let focus = el.cold.get().and_then(|c| c.focus.get());
        let motion = if el.flags.has(ElFlags::INSTANT_CHANGES) {
            None
        } else if let Some(s) = el.cold.rare_get().and_then(|r| r.motion) {
            let (duration, bounce) = (s.duration, s.bounce);
            (duration.is_finite() && duration > 1e-4).then_some(SpringParams { duration, bounce })
        } else {
            imot
        };
        let sh0 = self.shadows.len() as u32;
        if let Some(r) = vr {
            self.shadows.extend(r.shadows.iter().copied());
        }
        let np = NodePaint {
            fill: el.vis.fill,
            hover: el.vis.hover(),
            hover_fill: vc.and_then(|c| c.hover_fill),
            focus_fill: focus.and_then(|f| f.fill),
            border: el.vis.border(),
            border_w: el.vis.border_width(),
            radii: el.vis.radii(),
            opacity,
            motion,
            shadows: sh0..self.shadows.len() as u32,
            clips: vc.is_some_and(|c| c.clip.is_some() || c.clip_radius.is_some()),
            inert,
            focusable: !inert && focus.is_some_and(|f| f.enabled && !f.disabled),
        };
        let on_press = el.handlers.get().and_then(|hd| hd.on_press.clone());
        let idx = self.key_hash.len() as u32;
        macro_rules! p { ($($f:ident : $v:expr),*) => { $(self.$f.push($v);)* }; }
        p!(key_hash: hash, parent: par, links: [NO_NODE; 2], paint: np);
        p!(local_rect: [0.0; 4], world_rect: [0.0; 4], clip_rect: UNCLIPPED);
        p!(painted_fill: el.vis.fill, on_press: on_press);
        p!(style: core::mem::take(&mut el.style), text: el.text.take());
        let mut prev = NO_NODE;
        for (i, ch) in el.children.drain(..).enumerate() {
            let ci = self.push_el(ch, (idx, hash, i as u32, opacity, inert, motion));
            let (owner, slot) = if prev == NO_NODE { (idx, 0) } else { (prev, 1) };
            self.links[owner as usize][slot] = ci;
            prev = ci;
        }
        idx
    }

    /// Topmost non-inert node containing `pt` (logical points) in reverse painter order.
    pub(crate) fn hit_test(&self, pt: [f32; 2]) -> Option<u32> {
        (0..self.len()).rev().find_map(|i| {
            let (np, [x0, y0, x1, y1]) = (&self.paint[i], self.clip_rect[i]);
            let vis = !np.inert && pt[0] >= x0 && pt[0] <= x1 && pt[1] >= y0 && pt[1] <= y1;
            (vis && in_rrect(pt, self.world_rect[i], np.radii)).then_some(i as u32)
        })
    }

    /// Hit-tests `pt` and bubbles up `parent` to the nearest non-inert pressable node.
    pub(crate) fn hit_pressable(&self, pt: [f32; 2]) -> Option<u32> {
        let mut cur = self.hit_test(pt)?;
        while cur != NO_NODE {
            let i = cur as usize;
            if !self.paint[i].inert && self.on_press[i].is_some() {
                return Some(cur);
            }
            cur = self.parent[i];
        }
        None
    }

    /// Next (or previous when `backwards`) focusable `key_hash` in document order.
    pub(crate) fn cycle_focus(&self, current: Option<u64>, backwards: bool) -> Option<u64> {
        let (mut first, mut last, mut prev, mut next, mut seen) = (None, None, None, None, false);
        for i in 0..self.len() {
            if self.paint[i].inert || !self.paint[i].focusable {
                continue;
            }
            let k = self.key_hash[i];
            first.get_or_insert(k);
            if seen {
                next.get_or_insert(k);
            }
            if !seen && current == Some(k) {
                (prev, seen) = (last, true);
            }
            last = Some(k);
        }
        let (b, f) = (prev.or(last), next.or(first));
        if backwards { b } else { f }
    }

    /// Resolves hover/focus target fills and syncs all animated lanes into `springs`.
    pub(crate) fn sync_springs(
        &mut self,
        sp: &mut SpringTable,
        hov: Option<u64>,
        foc: Option<u64>,
    ) {
        use Prop::*;
        sp.begin_frame();
        for i in 0..self.len() {
            let (id, np) = (self.key_hash[i], &self.paint[i]);
            let is_hov = hov == Some(id);
            let hf = np.hover_fill.unwrap_or(np.fill);
            let mut c = if is_hov { hf } else { np.fill };
            if foc == Some(id)
                && let Some(fc) = np.focus_fill
            {
                c = over(fc, c);
            }
            if is_hov && np.hover.a > 0.0 {
                c = over(np.hover, c);
            }
            self.painted_fill[i] = c;
            if let Some(mp) = np.motion {
                let [x, y, w, h] = self.local_rect[i];
                let ps = [X, Y, W, H, FillR, FillG, FillB, FillA];
                let vs = [x, y, w, h, c.r, c.g, c.b, c.a];
                for (k, p) in ps.into_iter().enumerate() {
                    sp.set_target(id, p, vs[k], mp);
                }
            }
        }
        sp.gc();
    }

    /// Samples animated local rects/fills from `springs` and updates `world_rect` / `clip_rect`.
    pub(crate) fn apply_world_rects(&mut self, sp: &SpringTable) {
        use Prop::*;
        for i in 0..self.len() {
            let [mut x, mut y, mut w, mut h] = self.local_rect[i];
            if self.paint[i].motion.is_some() {
                let (id, c) = (self.key_hash[i], &mut self.painted_fill[i]);
                let g = |p, d| sp.get(id, p).unwrap_or(d);
                (x, y, w, h) = (g(X, x), g(Y, y), g(W, w).max(0.0), g(H, h).max(0.0));
                (c.r, c.g, c.b) = (g(FillR, c.r), g(FillG, c.g), g(FillB, c.b));
                c.a = g(FillA, c.a).clamp(0.0, 1.0);
            }
            let p = self.parent[i];
            let (ox, oy, mut cl) = if p == NO_NODE {
                (0.0, 0.0, UNCLIPPED)
            } else {
                let pr = self.world_rect[p as usize];
                (pr[0], pr[1], self.clip_rect[p as usize])
            };
            let (wx, wy) = (ox + x, oy + y);
            self.world_rect[i] = [wx, wy, w, h];
            if self.paint[i].clips {
                let (rx, by) = (wx + w, wy + h);
                cl = [cl[0].max(wx), cl[1].max(wy), cl[2].min(rx), cl[3].min(by)];
            }
            self.clip_rect[i] = cl;
        }
    }
}

fn in_rrect(pt: [f32; 2], [x, y, w, h]: [f32; 4], radii: [f32; 4]) -> bool {
    let (hx, hy) = (w * 0.5, h * 0.5);
    let (px, py) = (pt[0] - x - hx, pt[1] - y - hy);
    if w <= 0.0 || h <= 0.0 || px.abs() > hx || py.abs() > hy {
        return false;
    }
    let raw = radii[(px > 0.0) as usize ^ ((py > 0.0) as usize * 3)];
    let r = if raw.is_finite() { raw.abs() } else { 0.0 }
        .min(hx)
        .min(hy);
    let (qx, qy) = (px.abs() - (hx - r), py.abs() - (hy - r));
    qx <= 0.0 || qy <= 0.0 || qx * qx + qy * qy <= r * r
}
