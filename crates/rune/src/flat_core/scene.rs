#![forbid(unsafe_code)]
//! Reusable pre-order SoA element tree with FNV-1a keys, hit testing, focus, and springs.

use std::ops::Range;

use rune_core::Color;
use rune_core::cold::SharedBox;
use rune_el::el::{ClipAxes, ElFlags, PressFn, TextSpec};
use rune_el::{El, Shadow, Spring};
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

fn explicit_key_hash(parent_sep_hash: u64, key: &str) -> u64 {
    fnv(fnv(parent_sep_hash, &[1]), key.as_bytes()).max(1)
}

/// Hashes `{key}#dup{n}` without heap allocation, matching `crates/rune-el/src/el.rs:679-681`.
fn dup_key_hash(parent_sep_hash: u64, key: &str, mut n: usize) -> u64 {
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    let h = fnv(fnv(parent_sep_hash, &[1]), key.as_bytes());
    fnv(fnv(h, b"#dup"), &buf[i..]).max(1)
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
    /// Axis-specific clip mode (`None` when unclipped).
    pub(crate) clip_axes: Option<ClipAxes>,
    pub(crate) inert: bool,
    /// True when this node or an ancestor disables press activation (`node_press_disabled`).
    pub(crate) disabled: bool,
    /// True under `El::instant_changes` (unless reset by `El::animated_changes`): snaps geometry
    /// while preserving color springs.
    pub(crate) instant_geom: bool,
    pub(crate) focusable: bool,
}

#[derive(Clone, Copy)]
struct Inh {
    parent: u32,
    parent_hash: u64,
    ord: u32,
    key_hash: u64,
    opacity: f32,
    inert: bool,
    disabled: bool,
    instant_geom: bool,
    motion: Option<SpringParams>,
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
    key_scratch: Vec<u64>,
}

impl FlatScene {
    pub(crate) fn len(&self) -> usize {
        self.key_hash.len()
    }

    /// Replaces scene contents with a pre-order flattening of `root`, retaining capacities.
    pub(crate) fn flatten(&mut self, root: El) {
        self.key_hash.clear();
        self.parent.clear();
        self.links.clear();
        self.style.clear();
        self.local_rect.clear();
        self.world_rect.clear();
        self.clip_rect.clear();
        self.painted_fill.clear();
        self.paint.clear();
        self.on_press.clear();
        self.text.clear();
        self.shadows.clear();
        self.key_scratch.clear();
        self.push_el(
            root,
            Inh {
                parent: NO_NODE,
                parent_hash: FNV_OFFSET,
                ord: 0,
                key_hash: 0,
                opacity: 1.0,
                inert: false,
                disabled: false,
                instant_geom: false,
                motion: None,
            },
        );
    }

    fn push_el(&mut self, mut el: El, inh: Inh) -> u32 {
        let hash = if inh.key_hash != 0 {
            inh.key_hash
        } else {
            let h0 = fnv(inh.parent_hash, &[0xff]);
            match el.key_ref() {
                Some(k) => explicit_key_hash(h0, k),
                None => fnv(
                    fnv(fnv(h0, &[0]), el.role_name().as_bytes()),
                    &inh.ord.to_le_bytes(),
                )
                .max(1),
            }
        };

        let (vc, vr) = (el.vis.cold.get(), el.vis.cold.rare_get());
        let (ec, er) = (el.cold.get(), el.cold.rare_get());
        let focus = ec.and_then(|c| c.focus.get());

        let inert = inh.inert || el.flags.has(ElFlags::INERT);
        // Matches `node_press_disabled` (`crates/rune/src/runtime/input/focus/query.rs:325-329`).
        let self_disabled = focus.is_some_and(|f| f.disabled)
            || ec.is_some_and(|c| c.a11y.disabled && !c.a11y.disabled_pressable());
        let disabled = inh.disabled || self_disabled;

        // Matches `El::instant_changes` / `El::animated_changes` (`flatten.rs:226-231`,
        // `motion.rs:406-423`): propagates to descendants' geometry even if they set explicit
        // motion, while color springs keep their resolved `motion` spring.
        let animated_changes = er.is_some_and(|r| r.animated_changes);
        let instant_geom =
            el.flags.has(ElFlags::INSTANT_CHANGES) || (inh.instant_geom && !animated_changes);
        let motion = match er.and_then(|r| r.motion) {
            Some(s) if s == Spring::NONE => None,
            Some(s) => Some(SpringParams {
                duration: s.duration,
                bounce: s.bounce,
            }),
            None => inh.motion,
        };

        let clip_axes = if vc.is_some_and(|c| c.clip_radius.is_some())
            || vr.is_some_and(|r| r.clip_corners.is_some())
            || ec.is_some_and(|c| c.scroll.is_some())
        {
            Some(ClipAxes::Both)
        } else {
            vc.and_then(|c| c.clip.map(|_| c.clip_axes))
        };

        let o = el.vis.opacity;
        let opacity = inh.opacity * if o.is_finite() { o } else { 1.0 }.clamp(0.0, 1.0);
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
            clip_axes,
            inert,
            disabled,
            instant_geom,
            focusable: !inert && focus.is_some_and(|f| f.enabled && !f.disabled),
        };
        let on_press = el.handlers.get().and_then(|hd| hd.on_press.clone());
        let idx = self.key_hash.len() as u32;
        self.key_hash.push(hash);
        self.parent.push(inh.parent);
        self.links.push([NO_NODE; 2]);
        self.local_rect.push([0.0; 4]);
        self.world_rect.push([0.0; 4]);
        self.clip_rect.push(UNCLIPPED);
        self.painted_fill.push(el.vis.fill);
        self.paint.push(np);
        self.on_press.push(on_press);
        self.style.push(core::mem::take(&mut el.style));
        self.text.push(el.text.take());

        // Disambiguate duplicate explicit sibling keys as `key#dup1`, `key#dup2`, ... skipping
        // any key already taken by another sibling (matching `key_diagnostics::rename_duplicates`).
        let n_children = el.children.len();
        let key_base = self.key_scratch.len();
        if n_children >= 2 {
            let ch0 = fnv(hash, &[0xff]);
            for ch in &el.children {
                self.key_scratch
                    .push(ch.key_ref().map_or(0, |k| explicit_key_hash(ch0, k)));
            }
            let slice = &mut self.key_scratch[key_base..key_base + n_children];
            for i in 1..n_children {
                let raw = slice[i];
                if raw == 0 || !slice[..i].contains(&raw) {
                    continue;
                }
                let key = el.children[i].key_ref().unwrap_or("");
                let mut d = 1usize;
                loop {
                    let cand = dup_key_hash(ch0, key, d);
                    if !slice.contains(&cand) {
                        slice[i] = cand;
                        break;
                    }
                    d += 1;
                }
            }
        }

        let mut prev = NO_NODE;
        for (i, ch) in el.children.drain(..).enumerate() {
            let kh = if n_children >= 2 {
                self.key_scratch[key_base + i]
            } else {
                0
            };
            let ci = self.push_el(
                ch,
                Inh {
                    parent: idx,
                    parent_hash: hash,
                    ord: i as u32,
                    key_hash: kh,
                    opacity,
                    inert,
                    disabled,
                    instant_geom,
                    motion,
                },
            );
            let (owner, slot) = if prev == NO_NODE { (idx, 0) } else { (prev, 1) };
            self.links[owner as usize][slot] = ci;
            prev = ci;
        }
        self.key_scratch.truncate(key_base);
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

    /// Hit-tests `pt` and bubbles up `parent` to the nearest actionable pressable node, stopping
    /// on inert or press-disabled controls and descendants of disabled ancestors.
    pub(crate) fn hit_pressable(&self, pt: [f32; 2]) -> Option<u32> {
        let mut cur = self.hit_test(pt)?;
        while cur != NO_NODE {
            let i = cur as usize;
            let np = &self.paint[i];
            if np.inert || np.disabled {
                return None;
            }
            if self.on_press[i].is_some() {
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
                if !np.instant_geom {
                    let [x, y, w, h] = self.local_rect[i];
                    for (p, v) in [(X, x), (Y, y), (W, w), (H, h)] {
                        sp.set_target(id, p, v, mp);
                    }
                }
                for (p, v) in [(FillR, c.r), (FillG, c.g), (FillB, c.b), (FillA, c.a)] {
                    sp.set_target(id, p, v, mp);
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
            let np = &self.paint[i];
            if np.motion.is_some() {
                let (id, c) = (self.key_hash[i], &mut self.painted_fill[i]);
                let g = |p, d| sp.get(id, p).unwrap_or(d);
                if !np.instant_geom {
                    (x, y, w, h) = (g(X, x), g(Y, y), g(W, w).max(0.0), g(H, h).max(0.0));
                }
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
            if let Some(axes) = self.paint[i].clip_axes {
                cl = axes.intersect(cl, [wx, wy, wx + w, wy + h]);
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
