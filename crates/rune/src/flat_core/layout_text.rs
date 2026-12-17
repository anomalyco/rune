#![forbid(unsafe_code)]
//! Retained layout, `2048 × rows` `R8Unorm` glyph shelf atlas, and flat-core draw-list emission.

use std::ops::Range;

use rune_core::Color;
#[cfg(any(feature = "text-system", feature = "text-system-core"))]
use rune_core::tok::{Family, TextStyle};
#[cfg(any(feature = "text-system", feature = "text-system-core"))]
use rune_el::Align;
#[cfg(any(feature = "text-system", feature = "text-system-core"))]
use rune_el::el::TextSpec;
use rune_layout::{AvailableSpace, LayoutStore, Size, SlotId, compute_leaf_layout};
use rune_paint::{Instance, KIND_RECT, NO_CLIP};
#[cfg(any(feature = "text-system", feature = "text-system-core"))]
use rune_text::{ShapedLine, SystemFontFamily, SystemFontStyle, SystemTextEngine};

#[cfg(any(feature = "text-system", feature = "text-system-core"))]
use super::scene::{FNV_OFFSET, fnv};
use super::scene::{FlatScene, NO_NODE};

pub(crate) const ATLAS_W: u32 = 2048;
pub(crate) const ATLAS_INIT_ROWS: u32 = 256;
pub(crate) const ATLAS_MAX_ROWS: u32 = 2048;
pub(crate) const STYLE_BLOCK_LEN: usize = 64;
pub(crate) type RawCompactGlyph = [u32; 6];
pub(crate) type RawCompactStyle = [u32; 16];

const _: () = {
    assert!(size_of::<RawCompactGlyph>() == 24 && size_of::<RawCompactStyle>() == 64);
    assert!(STYLE_BLOCK_LEN * 64 == 4096 && size_of::<Instance>() == 128);
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DrawCmd {
    RectRange(Range<u32>),
    GlyphRange {
        glyphs: Range<u32>,
        style_block: u32,
    },
}

#[derive(Default)]
pub(crate) struct DrawList {
    pub(crate) rects: Vec<Instance>,
    pub(crate) glyphs: Vec<RawCompactGlyph>,
    pub(crate) styles: Vec<RawCompactStyle>,
    pub(crate) cmds: Vec<DrawCmd>,
    #[cfg(any(feature = "text-system", feature = "text-system-core"))]
    block_len: usize,
}

impl DrawList {
    pub(crate) fn clear(&mut self) {
        self.rects.clear();
        self.glyphs.clear();
        self.styles.clear();
        self.cmds.clear();
        #[cfg(any(feature = "text-system", feature = "text-system-core"))]
        {
            self.block_len = 0;
        }
    }

    fn push_rect(&mut self, inst: Instance) {
        let i = self.rects.len() as u32;
        self.rects.push(inst);
        if let Some(DrawCmd::RectRange(r)) = self.cmds.last_mut() {
            if r.end == i {
                r.end = i + 1;
                return;
            }
        }
        self.cmds.push(DrawCmd::RectRange(i..i + 1));
    }

    #[cfg(any(feature = "text-system", feature = "text-system-core"))]
    fn intern_style(&mut self, st: RawCompactStyle) -> (u32, u32) {
        let blks = self.styles.len() / STYLE_BLOCK_LEN;
        if blks > 0 {
            let (blk, base) = ((blks - 1) as u32, (blks - 1) * STYLE_BLOCK_LEN);
            let used = &self.styles[base..base + self.block_len];
            if let Some(p) = used.iter().position(|s| *s == st) {
                return (blk, p as u32);
            }
            if self.block_len < STYLE_BLOCK_LEN {
                let slot = self.block_len;
                self.styles[base + slot] = st;
                self.block_len += 1;
                return (blk, slot as u32);
            }
        }
        let base = self.styles.len();
        self.styles.resize(base + STYLE_BLOCK_LEN, [0; 16]);
        self.styles[base] = st;
        self.block_len = 1;
        (blks as u32, 0)
    }

    #[cfg(any(feature = "text-system", feature = "text-system-core"))]
    fn push_glyph(&mut self, g: RawCompactGlyph, style_block: u32) {
        let i = self.glyphs.len() as u32;
        self.glyphs.push(g);
        if let Some(DrawCmd::GlyphRange {
            glyphs,
            style_block: b,
        }) = self.cmds.last_mut()
        {
            if *b == style_block && glyphs.end == i {
                glyphs.end = i + 1;
                return;
            }
        }
        self.cmds.push(DrawCmd::GlyphRange {
            glyphs: i..i + 1,
            style_block,
        });
    }
}

/// Single-page `2048 × rows` `R8Unorm` shelf-packed glyph atlas with a 1-texel zeroed gutter.
pub(crate) struct ShelfAtlas {
    pub(crate) pixels: Vec<u8>,
    pub(crate) rows: u32,
    cur: [u32; 3],
    dirty_rect: Option<[u32; 4]>,
}

impl Default for ShelfAtlas {
    fn default() -> Self {
        let pixels = vec![0; (ATLAS_W * ATLAS_INIT_ROWS) as usize];
        Self {
            pixels,
            rows: ATLAS_INIT_ROWS,
            cur: [1, 1, 0],
            dirty_rect: None,
        }
    }
}

impl ShelfAtlas {
    pub(crate) fn alloc(&mut self, w: u32, h: u32, src: &[u8]) -> Option<[u16; 2]> {
        if w == 0 || h == 0 {
            return Some([0, 0]);
        }
        let (pw, ph) = (w.checked_add(1)?, h.checked_add(1)?);
        let [mut x, mut y, mut sh] = self.cur;
        if x.checked_add(pw)? > ATLAS_W {
            (x, y, sh) = (1, y.checked_add(sh)?, 0);
        }
        if pw >= ATLAS_W
            || ph >= ATLAS_MAX_ROWS
            || src.len() < (w as usize).checked_mul(h as usize)?
        {
            return None;
        }
        while y.checked_add(ph)? > self.rows {
            if self.rows >= ATLAS_MAX_ROWS {
                return None;
            }
            self.rows = (self.rows * 2).min(ATLAS_MAX_ROWS);
            self.pixels.resize((ATLAS_W * self.rows) as usize, 0);
            self.dirty_rect = Some([0, 0, ATLAS_W, self.rows]);
        }
        let uw = w as usize;
        for r in 0..h as usize {
            let d = (y as usize + r) * ATLAS_W as usize + x as usize;
            self.pixels[d..d + uw].copy_from_slice(&src[r * uw..r * uw + uw]);
        }
        self.cur = [x + pw, y, sh.max(ph)];
        let d = self.dirty_rect.unwrap_or([x, y, x + w, y + h]);
        self.dirty_rect = Some([d[0].min(x), d[1].min(y), d[2].max(x + w), d[3].max(y + h)]);
        Some([x as u16, y as u16])
    }

    pub(crate) fn clear(&mut self) {
        self.pixels.fill(0);
        self.cur = [1, 1, 0];
        self.dirty_rect = Some([0, 0, ATLAS_W, self.rows]);
    }

    /// Returns and clears the union dirty texel rect `[x0, y0, x1, y1]` (inclusive-exclusive).
    pub(crate) fn take_dirty_rect(&mut self) -> Option<[u32; 4]> {
        self.dirty_rect.take()
    }
}

#[derive(Default)]
pub(crate) struct FlatLayoutText {
    store: LayoutStore,
    slots: Vec<SlotId>,
    child_buf: Vec<SlotId>,
    #[cfg(any(feature = "text-system", feature = "text-system-core"))]
    insets: Vec<[f32; 4]>,
    #[cfg(any(feature = "text-system", feature = "text-system-core"))]
    text: TextState,
    pub(crate) atlas: ShelfAtlas,
}

impl FlatLayoutText {
    pub(crate) fn layout(&mut self, scene: &mut FlatScene, vp: [f32; 2], scale: f32) {
        let sc = pos(scale, 1.0);
        if scene.len() == 0 {
            return;
        }
        self.slots.resize(scene.len(), SlotId(0));
        self.store.begin_commit();
        let (root, _) = self.sync_node(scene, 0, sc);
        self.store.finish_flatten();
        let def = |v: f32| AvailableSpace::Definite(v.max(0.0));
        let avail = Size::new(def(vp[0]), def(vp[1]));
        let store = &mut self.store;
        #[cfg(any(feature = "text-system", feature = "text-system-core"))]
        let text = &mut self.text;
        store.compute_layout_with_measure(root, avail, &mut |inp, ctx, st| {
            compute_leaf_layout(inp, st, |_, sp| {
                #[cfg(any(feature = "text-system", feature = "text-system-core"))]
                if let Some(i) = ctx {
                    if let Some(spec) = scene.text[i].as_deref() {
                        return text.measure(scene.key_hash[i], spec, sc, sp.width);
                    }
                }
                let _ = (ctx, sp);
                Size::ZERO
            })
        });
        #[cfg(any(feature = "text-system", feature = "text-system-core"))]
        text.shaped.retain(|(k, _, _)| scene.key_hash.contains(k));
        #[cfg(any(feature = "text-system", feature = "text-system-core"))]
        self.insets.resize(scene.len(), [0.0; 4]);
        for i in 0..scene.len() {
            let b = self.store.box_layout(self.slots[i]);
            scene.local_rect[i] = [b.x, b.y, b.w, b.h];
            #[cfg(any(feature = "text-system", feature = "text-system-core"))]
            {
                self.insets[i] = b.inset;
            }
        }
    }

    fn sync_node(&mut self, scene: &FlatScene, idx: u32, sc: f32) -> (SlotId, bool) {
        let (i, base, mut dirty) = (idx as usize, self.child_buf.len(), false);
        let mut ch = scene.links[i][0];
        while ch != NO_NODE {
            let (s, d) = self.sync_node(scene, ch, sc);
            self.child_buf.push(s);
            dirty |= d;
            ch = scene.links[ch as usize][1];
        }
        // `child_scratch` is truncated to `mark` by `sync_node`; push direct children here.
        let mark = self.store.begin_children();
        for &s in &self.child_buf[base..] {
            self.store.push_child(s);
        }
        self.child_buf.truncate(base);
        #[cfg(any(feature = "text-system", feature = "text-system-core"))]
        let m = (scene.links[i][0] == NO_NODE)
            .then(|| scene.text[i].as_deref().map(|t| spec_hash(t, sc)))
            .flatten();
        #[cfg(not(any(feature = "text-system", feature = "text-system-core")))]
        let m = {
            let _ = sc;
            None
        };
        let (key, style) = (scene.key_hash[i], scene.style[i].clone());
        let res = self.store.sync_node(key, idx, style, m, false, mark, dirty);
        self.slots[i] = res.0;
        res
    }

    pub(crate) fn build_draw_list(
        &mut self,
        scene: &FlatScene,
        scale: f32,
        srgb: bool,
        out: &mut DrawList,
    ) {
        let sc = pos(scale, 1.0);
        // Restart once against a cleared atlas on mid-frame overflow so earlier emitted glyph UVs
        // are never invalidated in place; a second overflow skips further uncached glyphs.
        if !self.emit_pass(scene, sc, srgb, out, true) {
            self.atlas.clear();
            #[cfg(any(feature = "text-system", feature = "text-system-core"))]
            self.text.glyphs.clear();
            self.emit_pass(scene, sc, srgb, out, false);
        }
    }

    fn emit_pass(
        &mut self,
        scene: &FlatScene,
        sc: f32,
        srgb: bool,
        out: &mut DrawList,
        allow_retry: bool,
    ) -> bool {
        out.clear();
        #[cfg(not(any(feature = "text-system", feature = "text-system-core")))]
        let _ = allow_retry;
        let pm = |c: Color, o: f32| if srgb { c.premul_srgb(o) } else { c.premul(o) };
        let sclip = |c: [f32; 4]| {
            if c[0] <= NO_CLIP[0] && c[1] <= NO_CLIP[1] && c[2] >= NO_CLIP[2] && c[3] >= NO_CLIP[3]
            {
                NO_CLIP
            } else {
                c.map(|v| v * sc)
            }
        };
        for i in 0..scene.len() {
            let np = &scene.paint[i];
            let op = np.opacity;
            if op <= 0.0 {
                continue;
            }
            let r = scene.world_rect[i].map(|v| v * sc);
            let rad = np
                .radii
                .map(|v| if v.is_finite() { v.abs() * sc } else { 0.0 });
            let p = scene.parent[i];
            let oc = sclip(if p == NO_NODE {
                NO_CLIP
            } else {
                scene.clip_rect[p as usize]
            });
            if oc[2] > oc[0] && oc[3] > oc[1] {
                let shs = &scene.shadows[np.shadows.start as usize..np.shadows.end as usize];
                for sh in shs {
                    if sh.inset || sh.color.a * op <= 0.0 {
                        continue;
                    }
                    let sp = if sh.spread.is_finite() {
                        sh.spread * sc
                    } else {
                        0.0
                    };
                    let sig = pos(sh.blur, 0.0) * sc * 0.5;
                    let (os, fe) = if sig > 0.0 {
                        (sig * 0.5, (sig * 2.0).max(0.5))
                    } else {
                        (0.0, 0.0)
                    };
                    let pad = sp + os;
                    let sr = [
                        r[0] + sh.x * sc - pad,
                        r[1] + sh.y * sc - pad,
                        r[2] + pad * 2.0,
                        r[3] + pad * 2.0,
                    ];
                    if sr[2] > 0.0 && sr[3] > 0.0 {
                        let srad = rad.map(|v| (if v > 0.0 { v + sp } else { 0.0 }).max(0.0) + os);
                        let mut inst = rect_inst(sr, srad, pm(sh.color, op), oc);
                        inst.params[2] = fe;
                        out.push_rect(inst);
                    }
                }
                let bw = pos(np.border_w, 0.0) * sc;
                let hb = bw > 0.0 && np.border.a * op > 0.0;
                if r[2] > 0.0 && r[3] > 0.0 && (scene.painted_fill[i].a * op > 0.0 || hb) {
                    let mut inst = rect_inst(r, rad, pm(scene.painted_fill[i], op), oc);
                    inst.border = if hb { pm(np.border, op) } else { [0.0; 4] };
                    (inst.params[0], inst.params[3]) = (bw, op.max(1e-6));
                    out.push_rect(inst);
                }
            }
            #[cfg(any(feature = "text-system", feature = "text-system-core"))]
            if let Some(spec) = scene.text[i].as_deref() {
                let ic = sclip(scene.clip_rect[i]);
                if ic[2] > ic[0] && ic[3] > ic[1] && spec.color.a * op > 0.0 {
                    let inset = self.insets.get(i).copied().unwrap_or([0.0; 4]);
                    let wr = scene.world_rect[i];
                    let inner_w_pt = (wr[2] - inset[0] - inset[2]).max(0.0);
                    let eb = EmitBox {
                        origin_px: [(wr[0] + inset[0]) * sc, (wr[1] + inset[1]) * sc],
                        width_px: inner_w_pt * sc,
                        clip_px: ic,
                        fill: pm(spec.color, op),
                        scale: sc,
                        allow_overflow: allow_retry,
                    };
                    let mw = spec.wrap.then_some(inner_w_pt);
                    if !self
                        .text
                        .emit(scene.key_hash[i], spec, mw, eb, &mut self.atlas, out)
                    {
                        return false;
                    }
                }
            }
        }
        true
    }
}

fn pos(v: f32, d: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { d }
}

fn rect_inst(rect: [f32; 4], radii: [f32; 4], fill: [f32; 4], clip: [f32; 4]) -> Instance {
    Instance {
        rect,
        radii,
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip,
        fade: [0; 4],
    }
}

#[cfg(any(feature = "text-system", feature = "text-system-core"))]
struct EmitBox {
    origin_px: [f32; 2],
    width_px: f32,
    clip_px: [f32; 4],
    fill: [f32; 4],
    scale: f32,
    allow_overflow: bool,
}

#[cfg(any(feature = "text-system", feature = "text-system-core"))]
fn line_height_and_baseline(sl: &ShapedLine, ts: TextStyle, size_px: f32, sc: f32) -> (f32, f32) {
    // Matches `crates/rune-text/src/lite_api/shaping.rs:64-78`.
    let fallback_lh = (ts.line_px() * sc).max(size_px);
    let lh = if ts.line_height.is_finite() && ts.line_height > 0.0 {
        ts.line_height * sc
    } else if sl.line_height > 0.0 {
        sl.line_height
    } else {
        (sl.ascent + sl.descent).max(fallback_lh)
    };
    let ascent = if sl.ascent > 0.0 {
        sl.ascent
    } else {
        size_px * 0.8
    };
    let descent = if sl.descent > 0.0 {
        sl.descent
    } else {
        size_px * 0.2
    };
    let leading = (lh - (ascent + descent)).max(0.0);
    (lh, leading * 0.5 + ascent)
}

#[cfg(any(feature = "text-system", feature = "text-system-core"))]
struct TextState {
    engine: Option<SystemTextEngine>,
    shaped: Vec<(u64, u64, Vec<ShapedLine>)>,
    glyphs: Vec<((u32, u16, u32), [u16; 4], [i16; 2])>,
}

#[cfg(any(feature = "text-system", feature = "text-system-core"))]
impl Default for TextState {
    fn default() -> Self {
        Self {
            engine: SystemTextEngine::new(),
            shaped: Vec::new(),
            glyphs: Vec::new(),
        }
    }
}

#[cfg(any(feature = "text-system", feature = "text-system-core"))]
fn spec_hash(spec: &TextSpec, sc: f32) -> u64 {
    let ts = spec.style;
    let mut h = fnv(FNV_OFFSET, spec.content.as_str().as_bytes());
    for v in [ts.size, ts.weight, ts.line_height, sc] {
        h = fnv(h, &v.to_bits().to_le_bytes());
    }
    h = fnv(
        fnv(h, &[ts.italic as u8, spec.wrap as u8]),
        &spec.max_lines.to_le_bytes(),
    );
    match ts.family {
        Family::Sans => fnv(h, &[0]),
        Family::Mono | Family::SystemMono => fnv(h, &[1]),
        Family::Named(n) => fnv(fnv(h, &[2]), n.as_bytes()),
    }
}

#[cfg(any(feature = "text-system", feature = "text-system-core"))]
impl TextState {
    fn shape(&mut self, key: u64, spec: &TextSpec, sc: f32, mw: Option<f32>) -> usize {
        let tag = [u8::from(mw.is_some())];
        let st = fnv(spec_hash(spec, sc), &tag) ^ u64::from(mw.map_or(0, f32::to_bits));
        if let Some(p) = self.shaped.iter().position(|e| e.0 == key) {
            if self.shaped[p].1 == st {
                return p;
            }
        }
        let (txt, ts) = (spec.content.as_str(), spec.style);
        let family = match ts.family {
            Family::Sans => SystemFontFamily::Sans,
            Family::Mono | Family::SystemMono => SystemFontFamily::Monospace,
            Family::Named(n) => SystemFontFamily::Named(n),
        };
        let fs = SystemFontStyle {
            family,
            size_px: (pos(ts.size, 14.0) * sc).max(1.0),
            weight: pos(ts.weight, 400.0).clamp(100.0, 999.0).round() as u16,
            italic: ts.italic,
        };
        let lim = mw.map(|w| (w * sc).max(0.0));
        let eng = self.engine.as_mut().filter(|_| !txt.is_empty());
        let mut lines = eng
            .and_then(|e| e.shape_lines(txt, fs, lim))
            .unwrap_or_default();
        if spec.max_lines > 0 {
            lines.truncate(spec.max_lines as usize);
        }
        if let Some(p) = self.shaped.iter().position(|e| e.0 == key) {
            self.shaped[p] = (key, st, lines);
            p
        } else {
            self.shaped.push((key, st, lines));
            self.shaped.len() - 1
        }
    }

    fn measure(&mut self, k: u64, spec: &TextSpec, sc: f32, aw: AvailableSpace) -> Size<f32> {
        // `avail` is already the content box; wrap against it (matching `leaf_measure.rs:285-297`).
        let mw = if spec.wrap {
            match aw {
                AvailableSpace::Definite(w) => Some(w.max(0.0)),
                AvailableSpace::MinContent => Some(0.0),
                AvailableSpace::MaxContent => None,
            }
        } else {
            None
        };
        let p = self.shape(k, spec, sc, mw);
        let px = (pos(spec.style.size, 14.0) * sc).max(1.0);
        let (w, h) = self.shaped[p].2.iter().fold((0.0f32, 0.0f32), |(w, h), l| {
            let (lh, _) = line_height_and_baseline(l, spec.style, px, sc);
            (w.max(l.width), h + lh)
        });
        Size::new(
            (w - 1e-3).max(0.0).ceil() / sc,
            (h - 1e-3).max(0.0).ceil() / sc,
        )
    }

    fn emit(
        &mut self,
        key: u64,
        spec: &TextSpec,
        mw: Option<f32>,
        eb: EmitBox,
        atlas: &mut ShelfAtlas,
        out: &mut DrawList,
    ) -> bool {
        let p = self.shape(key, spec, eb.scale, mw);
        let lines = core::mem::take(&mut self.shaped[p].2);
        if !lines.is_empty() {
            let mut st = [0u32; 16];
            st[..4].copy_from_slice(&eb.fill.map(f32::to_bits));
            st[4..8].copy_from_slice(&eb.clip_px.map(f32::to_bits));
            st[12] = 1.0f32.to_bits();
            let (blk, si) = out.intern_style(st);
            let px = (pos(spec.style.size, 14.0) * eb.scale).max(1.0);
            let mut line_y = 0.0f32;
            for l in &lines {
                let (lh, base_off) = line_height_and_baseline(l, spec.style, px, eb.scale);
                let base_y = eb.origin_px[1] + line_y + base_off;
                let line_base = l.baseline_y;
                line_y += lh;
                let dx = match spec.align {
                    Align::Start => 0.0,
                    Align::Center => ((eb.width_px - l.width) * 0.5).max(0.0),
                    Align::End => (eb.width_px - l.width).max(0.0),
                };
                let line_x = eb.origin_px[0] + dx;
                for g in &l.glyphs {
                    let gk = (g.font_id, g.glyph_id, pos(g.em_size, px).to_bits());
                    let hit = self
                        .glyphs
                        .iter()
                        .find_map(|e| (e.0 == gk).then_some((e.1, e.2)));
                    let (uvwh, lt) = match hit {
                        Some(x) => x,
                        None => {
                            let Some(m) = self
                                .engine
                                .as_mut()
                                .and_then(|e| e.rasterize_placement(g, px))
                            else {
                                continue;
                            };
                            let uv = if m.width == 0 || m.height == 0 {
                                [0, 0]
                            } else if let Some(u) = atlas.alloc(m.width, m.height, &m.pixels) {
                                u
                            } else {
                                let fits_empty =
                                    m.width.checked_add(1).is_some_and(|pw| pw < ATLAS_W)
                                        && m.height
                                            .checked_add(1)
                                            .is_some_and(|ph| ph < ATLAS_MAX_ROWS)
                                        && (m.width as usize)
                                            .checked_mul(m.height as usize)
                                            .is_some_and(|n| m.pixels.len() >= n);
                                if fits_empty && eb.allow_overflow {
                                    self.shaped[p].2 = lines;
                                    return false;
                                }
                                continue;
                            };
                            let rec = (
                                [uv[0], uv[1], m.width as u16, m.height as u16],
                                [m.left as i16, m.top as i16],
                            );
                            self.glyphs.push((gk, rec.0, rec.1));
                            rec
                        }
                    };
                    if uvwh[2] == 0 || uvwh[3] == 0 {
                        continue;
                    }
                    let ([u0, u1], [v0, v1]) = (uvwh[0].to_ne_bytes(), uvwh[1].to_ne_bytes());
                    // Matches `crates/rune-text/src/lite_api/emit.rs:94-103`.
                    let fx = (line_x + g.x).round();
                    let dy = if g.y.is_finite() && line_base.is_finite() {
                        g.y - line_base
                    } else {
                        0.0
                    };
                    let fy = (base_y + dy).round();
                    let x = fx + f32::from(lt[0]);
                    let y = fy - f32::from(lt[1]);
                    let q = [x, y, f32::from(uvwh[2]), f32::from(uvwh[3])].map(f32::to_bits);
                    let uv = u32::from_ne_bytes([u0, u1, v0, v1]);
                    out.push_glyph([q[0], q[1], q[2], q[3], uv, si], blk);
                }
            }
        }
        self.shaped[p].2 = lines;
        true
    }
}
