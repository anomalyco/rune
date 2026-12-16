//! Inline single-leaf circular cutout rasterization (`Show::InlineCutout`) without scratch tiles.

use super::super::bin::Show;
use super::super::shade::{self, Clip, PreparedImage};
use super::segments::row_segments;
use super::{Painter, hole_alpha};
use crate::render::{Kind, NO_CLIP};

#[inline]
fn holes_alpha(p: [f32; 2], holes: &[[f32; 4]]) -> f32 {
    let mut a = 1.0f32;
    for &h in holes {
        a *= hole_alpha(p, h);
    }
    a
}

impl Painter<'_, '_> {
    /// Rasterizes a single-leaf `Kind::Rect` or `Kind::Image` cutout scope directly into the
    /// active target (window surface or enclosing parent layer) without opening a scratch tile.
    pub(super) fn inline_cutout(&mut self, plan: usize, r: [u32; 4]) {
        let l = self.bins.layers[plan];
        let Show::InlineCutout(slot) = l.show else {
            return;
        };
        let Some(spec) = self.bins.inline_cutouts.get(slot as usize) else {
            return;
        };
        let Some(leaf) = self.scene.instances.get(spec.leaf as usize) else {
            return;
        };
        let begin = &self.scene.instances[l.begin as usize];
        let outer_clip = Clip::of_stops(begin, self.scene.fade_stops);
        let leaf_clip = (!(leaf.clip == NO_CLIP && leaf.fade == [0; 4]))
            .then(|| Clip::of_stops(leaf, self.scene.fade_stops));
        let holes = &spec.holes[..usize::from(spec.hole_count).min(spec.holes.len())];
        match leaf.kind() {
            Some(Kind::Rect) => {
                let segs = self.segments(r, None, &outer_clip);
                for (y, seg) in row_segments(&segs, r[1]..r[3]) {
                    if seg.vis.is_empty() {
                        continue;
                    }
                    let py = y as f32 + 0.5;
                    let row_alpha = seg.row_alpha(&outer_clip, py);
                    if row_alpha <= 0.0 {
                        continue;
                    }
                    let whole = seg.whole;
                    for (va, vb) in seg.vis.iter() {
                        for x in va..vb {
                            let px = x as f32 + 0.5;
                            let h = holes_alpha([px, py], holes);
                            if h <= 0.0 {
                                continue;
                            }
                            let c = shade::boxes(leaf, Kind::Rect, [px, py], false, self.scene.srgb_blend);
                            if c == [0.0; 4] {
                                continue;
                            }
                            let oa = if px >= whole.0 && px <= whole.1 {
                                row_alpha
                            } else {
                                outer_clip.alpha([px, py])
                            };
                            let la = leaf_clip.map_or(1.0, |lc| lc.alpha([px, py]));
                            let a = oa * la * h;
                            self.stats.shaded_px += 1;
                            if a > 0.0 {
                                self.put(x, y, c.map(|v| v * a));
                            }
                        }
                    }
                }
                self.segs = segs;
            }
            Some(Kind::Image) => {
                let Some(page) = self.scene.images.get(leaf.params[0] as usize) else {
                    return;
                };
                let Some(prep) = PreparedImage::new(leaf, page) else {
                    return;
                };
                let segs = self.segments(r, None, &outer_clip);
                for (y, seg) in row_segments(&segs, r[1]..r[3]) {
                    if seg.vis.is_empty() {
                        continue;
                    }
                    let py = y as f32 + 0.5;
                    let row_alpha = seg.row_alpha(&outer_clip, py);
                    if row_alpha <= 0.0 {
                        continue;
                    }
                    let Some(row) = prep.prepare_row(y) else {
                        continue;
                    };
                    let whole = seg.whole;
                    for (va, vb) in seg.vis.iter() {
                        for x in va..vb {
                            let px = x as f32 + 0.5;
                            let h = holes_alpha([px, py], holes);
                            if h <= 0.0 {
                                continue;
                            }
                            let c = row.sample_edge(&prep, px);
                            if c == [0.0; 4] {
                                continue;
                            }
                            let oa = if px >= whole.0 && px <= whole.1 {
                                row_alpha
                            } else {
                                outer_clip.alpha([px, py])
                            };
                            let la = leaf_clip.map_or(1.0, |lc| lc.alpha([px, py]));
                            let a = oa * la * h;
                            self.stats.shaded_px += 1;
                            if a > 0.0 {
                                self.put(x, y, c.map(|v| v * a));
                            }
                        }
                    }
                }
                self.segs = segs;
            }
            _ => {}
        }
    }
}