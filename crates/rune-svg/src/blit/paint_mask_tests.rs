//! Bit-exact parity and edge-case tests for batched 8-pixel solid/pattern compositing,
//! `apply_clip_plan` mask word skips, `clip_axis_range` hoisting, and `div255_u32` luminance.

use crate::aaa::{Rule, Scratch};
use crate::blit::gradient::GradientLut;
use crate::blit::mask::{
    apply_clip_plan, apply_rendered_mask, clip_axis_range, div255_u32, rasterize_path_mask_bounded,
};
use crate::blit::pattern::{PatternSampler, PreparedPattern};
use crate::blit::pixmap::{Pixmap, mul255, premul_rgba, scale_premul, src_over_pixel};
use crate::compile::defs::{MaskType, Units};
use crate::compile::shapes::{concat_tf, transform_rect_aabb};
use crate::compile::{ClipPlan, ClipShape, Paint, PatternPlan};
use crate::geom::Transform;
use crate::limits::CompileBudget;
use crate::path_stroke::geom::transform_is_identity;
use crate::path_stroke::{PathBuf, PathBuilder};

use super::{composite_or_spawn_pattern, composite_pattern_mask};

struct Rng(u64);

impl Rng {
    fn next_u32(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        (x >> 32) as u32
    }

    fn next_u8(&mut self) -> u8 {
        self.next_u32() as u8
    }
}

fn make_rect(x0: f32, y0: f32, x1: f32, y1: f32) -> PathBuf {
    let mut pb = PathBuilder::new();
    pb.move_to(x0, y0);
    pb.line_to(x1, y0);
    pb.line_to(x1, y1);
    pb.line_to(x0, y1);
    pb.close();
    pb.finish().expect("rect path")
}

fn make_mask(rng: &mut Rng, len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    let (chunks, rem) = out.as_chunks_mut::<8>();
    for chunk in chunks {
        match rng.next_u8() & 3 {
            0 => chunk.fill(0),
            1 => chunk.fill(255),
            _ => {
                for b in chunk {
                    *b = match rng.next_u8() & 3 {
                        0 => 0,
                        1 => 255,
                        _ => rng.next_u8(),
                    };
                }
            }
        }
    }
    for b in rem {
        *b = match rng.next_u8() & 3 {
            0 => 0,
            1 => 255,
            _ => rng.next_u8(),
        };
    }
    out
}

fn make_pixmap(rng: &mut Rng, w: u32, h: u32) -> Pixmap {
    let mut pm = Pixmap::new(w, h).expect("pixmap");
    for px in pm.data_mut().as_chunks_mut::<4>().0 {
        let a = match rng.next_u8() & 3 {
            0 => 0,
            1 => 255,
            _ => rng.next_u8(),
        };
        *px = premul_rgba(rng.next_u8(), rng.next_u8(), rng.next_u8(), a);
    }
    pm
}

fn ref_axis_range(c0: f32, c1: f32, len: u32) -> (usize, usize) {
    let mut first = None;
    let mut last = 0usize;
    for i in 0..len {
        let xf = i as f32 + 0.5;
        if xf >= c0 && xf < c1 {
            let idx = i as usize;
            if first.is_none() {
                first = Some(idx);
            }
            last = idx + 1;
        }
    }
    first.map_or((0, 0), |lo| (lo, last))
}

fn ref_solid(pm: &mut Pixmap, mask: &[u8], rect: [u32; 4], mut col: [u8; 4], opacity: f32) {
    let (w, h) = (pm.width(), pm.height());
    let (x0, y0, x1, y1) = (rect[0].min(w), rect[1].min(h), rect[2].min(w), rect[3].min(h));
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let op_u8 = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    if op_u8 == 0 {
        return;
    }
    if op_u8 < 255 {
        col[3] = mul255(col[3], u16::from(op_u8));
    }
    if col[3] == 0 {
        return;
    }
    let premul = premul_rgba(col[0], col[1], col[2], col[3]);
    let stride = (rect[2] - rect[0]) as usize;
    let w_u = w as usize;
    let data = pm.data_mut();
    for y in y0..y1 {
        let row = y as usize * w_u;
        let src_row = (y - y0) as usize * stride;
        for x in x0..x1 {
            let cov = mask[src_row + (x - x0) as usize];
            if cov == 0 {
                continue;
            }
            let idx = (row + x as usize) * 4;
            if premul[3] == 255 && cov == 255 {
                data[idx..idx + 4].copy_from_slice(&premul);
            } else {
                src_over_pixel(&mut data[idx..idx + 4], scale_premul(premul, cov));
            }
        }
    }
}

fn ref_pattern(pm: &mut Pixmap, mask: &[u8], rect: [u32; 4], sampler: &PatternSampler) {
    let (w, h) = (pm.width(), pm.height());
    let (x0, y0, x1, y1) = (rect[0].min(w), rect[1].min(h), rect[2].min(w), rect[3].min(h));
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let stride = (rect[2] - rect[0]) as usize;
    let needed = (y1 - y0 - 1) as usize * stride + (x1 - x0) as usize;
    if mask.len() < needed {
        return;
    }
    let w_u = w as usize;
    let data = pm.data_mut();
    for y in y0..y1 {
        let row = y as usize * w_u;
        let src_row = (y - y0) as usize * stride;
        for x in x0..x1 {
            let cov = mask[src_row + (x - x0) as usize];
            if cov != 0 {
                let idx = (row + x as usize) * 4;
                src_over_pixel(&mut data[idx..idx + 4], scale_premul(sampler.sample(x, y), cov));
            }
        }
    }
}

fn ref_eval_clip(
    clip: &ClipPlan,
    w: usize,
    h: usize,
    scratch: &mut Scratch,
    dev_path: &mut PathBuf,
) -> Vec<u8> {
    let mut level = vec![0u8; w * h];
    for sh in &clip.shapes {
        let p: &PathBuf = if transform_is_identity(&sh.ctm) {
            &sh.path
        } else {
            dev_path.copy_from(&sh.path);
            if !dev_path.transform_in_place(sh.ctm) {
                continue;
            }
            dev_path
        };
        let mut shape_mask = vec![0u8; w * h];
        if rasterize_path_mask_bounded(p, sh.rule, w, h, false, scratch, &mut shape_mask).is_none()
        {
            continue;
        }
        if let Some(sub_clip) = sh.child_clip.as_deref() {
            let sub = ref_eval_clip(sub_clip, w, h, scratch, dev_path);
            for ((d, &sm), &sa) in level.iter_mut().zip(&shape_mask).zip(&sub) {
                let clipped = mul255(sm, u16::from(sa));
                if clipped > *d {
                    *d = clipped;
                }
            }
        } else {
            for (d, &s) in level.iter_mut().zip(&shape_mask) {
                if s > *d {
                    *d = s;
                }
            }
        }
    }
    if let Some(parent_clip) = clip.parent_clip.as_deref() {
        let parent = ref_eval_clip(parent_clip, w, h, scratch, dev_path);
        for (d, &s) in level.iter_mut().zip(&parent) {
            *d = mul255(*d, u16::from(s));
        }
    }
    level
}

fn ref_rendered_mask(
    layer: &mut Pixmap,
    mask_pm: &Pixmap,
    mask_type: MaskType,
    rect_user: Option<[f32; 4]>,
    owner_ctm: Transform,
    layer_tf: Transform,
) {
    let (w, h) = (layer.width(), layer.height());
    let clip_px = match rect_user {
        Some([rx, ry, rw, rh]) => {
            if !(rx.is_finite()
                && ry.is_finite()
                && rw.is_finite()
                && rh.is_finite()
                && (rx + rw).is_finite()
                && (ry + rh).is_finite()
                && rw > 0.0
                && rh > 0.0)
            {
                layer.clear();
                return;
            }
            let aabb = transform_rect_aabb(concat_tf(layer_tf, owner_ctm), [rx, ry, rx + rw, ry + rh]);
            if !aabb.iter().all(|v| v.is_finite()) || aabb[2] <= aabb[0] || aabb[3] <= aabb[1] {
                layer.clear();
                return;
            }
            Some(aabb)
        }
        None => None,
    };
    for y in 0..h {
        let yf = y as f32 + 0.5;
        for x in 0..w {
            let xf = x as f32 + 0.5;
            let idx = (y as usize * w as usize + x as usize) * 4;
            let inside = clip_px.is_none_or(|[x0, y0, x1, y1]| xf >= x0 && xf < x1 && yf >= y0 && yf < y1);
            if !inside {
                layer.data_mut()[idx..idx + 4].fill(0);
                continue;
            }
            let mp = &mask_pm.data()[idx..idx + 4];
            let factor = match mask_type {
                MaskType::Alpha => mp[3],
                MaskType::Luminance => {
                    ((54 * u32::from(mp[0]) + 183 * u32::from(mp[1]) + 18 * u32::from(mp[2]) + 127)
                        / 255)
                        .min(255) as u8
                }
            };
            let px = &mut layer.data_mut()[idx..idx + 4];
            if factor == 0 {
                px.fill(0);
            } else if factor < 255 {
                let k = u16::from(factor);
                for ch in px {
                    *ch = mul255(*ch, k);
                }
            }
        }
    }
}

#[test]
fn div255_u32_matches_exact_division_over_u16_range() {
    for sum in 0..=65_535u32 {
        assert_eq!(div255_u32(sum), sum / 255, "mismatch at sum={sum}");
    }
    let max_luma = 54 * 255 + 183 * 255 + 18 * 255 + 127;
    assert_eq!(max_luma, 65_152);
    assert_eq!(div255_u32(max_luma), 255);
}

#[test]
fn clip_axis_range_matches_pixel_center_predicate_edges() {
    let half_down = f32::from_bits(0.5_f32.to_bits() - 1);
    let half_up = f32::from_bits(0.5_f32.to_bits() + 1);
    let one_half_down = f32::from_bits(1.5_f32.to_bits() - 1);
    let one_half_up = f32::from_bits(1.5_f32.to_bits() + 1);
    let edges = [
        f32::NAN,
        f32::NEG_INFINITY,
        f32::INFINITY,
        -f32::MAX,
        -1e10,
        -2.0,
        -0.5,
        -0.0,
        0.0,
        f32::MIN_POSITIVE,
        half_down,
        0.5,
        half_up,
        1.0,
        one_half_down,
        1.5,
        one_half_up,
        2.0,
        7.5,
        8.0,
        15.5,
        16.0,
        72.5,
        73.0,
        1e10,
        f32::MAX,
    ];
    for len in [0u32, 1, 2, 7, 8, 9, 16, 73] {
        for &c0 in &edges {
            for &c1 in &edges {
                assert_eq!(
                    clip_axis_range(c0, c1, len),
                    ref_axis_range(c0, c1, len),
                    "c0={c0:?} c1={c1:?} len={len}"
                );
            }
        }
    }
    // Verify `len > 2^23` round-to-even boundary partitioning.
    assert_eq!(clip_axis_range(16_777_215.0, 16_777_216.0, (1 << 24) + 8), (0, 0));
    assert_eq!(clip_axis_range(0.0, 16_777_216.0, (1 << 24) + 8), (0, 16_777_215));
    for len in [1u32 << 23, (1u32 << 23) + 8, (1u32 << 24) + 8, u32::MAX] {
        for (c0, c1) in [
            (f32::NAN, 1.0),
            (0.0, f32::NAN),
            (f32::NEG_INFINITY, f32::INFINITY),
            (8_388_608.0, 8_388_612.0),
            (16_777_216.0, 16_777_220.0),
            (-f32::MAX, f32::MAX),
            (f32::MAX, f32::MAX),
        ] {
            let (lo, hi) = clip_axis_range(c0, c1, len);
            assert!(lo <= hi && hi <= len as usize);
            if lo < hi {
                let (lo32, hi32) = (lo as u32, hi as u32);
                assert!(lo32 as f32 + 0.5 >= c0 && (hi32 - 1) as f32 + 0.5 < c1);
                if lo32 > 0 {
                    assert!((lo32 - 1) as f32 + 0.5 < c0);
                }
                if hi32 < len {
                    assert!(hi32 as f32 + 0.5 >= c1);
                }
            }
        }
    }
}

#[test]
fn solid_composite_bit_exact_across_widths_1_to_73() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut grad_lut: Option<Box<GradientLut>> = None;
    let mut budget = CompileBudget::root();
    let current = [40, 200, 120, 255];
    let h = 3u32;
    for w in 1..=73u32 {
        let cases = [
            (Paint::Solid([rng.next_u8(), rng.next_u8(), rng.next_u8(), 255]), 1.0f32),
            (Paint::Solid([rng.next_u8(), rng.next_u8(), rng.next_u8(), 173]), 1.0),
            (Paint::Solid([rng.next_u8(), rng.next_u8(), rng.next_u8(), 255]), 0.6),
            (Paint::Solid([rng.next_u8(), rng.next_u8(), rng.next_u8(), 0]), 1.0),
            (Paint::CurrentColor, 0.5),
            (Paint::CurrentColor, 0.0),
        ];
        let x0 = if w >= 3 { 1 } else { 0 };
        let rects = [[0, 0, w, h], [x0, 0, w + 5, h + 1], [x0, 1, w, h]];
        for rect in rects {
            let mask = make_mask(&mut rng, ((rect[2] - rect[0]) * (rect[3] - rect[1])) as usize);
            for (paint, opacity) in &cases {
                let mut actual = make_pixmap(&mut rng, w, h);
                let mut expected = actual.clone();
                let res = composite_or_spawn_pattern(
                    &mut actual,
                    &mask,
                    rect,
                    paint,
                    *opacity,
                    [0.0, 0.0, w as f32, h as f32],
                    Transform::IDENTITY,
                    [w as f32, h as f32],
                    current,
                    None,
                    &mut grad_lut,
                    &mut budget,
                )
                .expect("solid composite");
                assert!(res.is_none());
                let resolved = match paint {
                    Paint::CurrentColor => current,
                    Paint::Solid(c) => *c,
                    _ => unreachable!(),
                };
                ref_solid(&mut expected, &mask, rect, resolved, *opacity);
                assert_eq!(actual.data(), expected.data(), "w={w} rect={rect:?} op={opacity}");
            }
        }
    }
}

#[test]
fn pattern_composite_bit_exact_across_widths_1_to_73() {
    let mut rng = Rng(0xD1B5_4A32_D192_ED03);
    let plan = PatternPlan {
        tile_rect: [0.0, 0.0, 4.0, 4.0],
        pattern_tf: Transform::IDENTITY,
        cmds: Vec::new(),
    };
    let h = 3u32;
    for opacity in [1.0f32, 0.75] {
        let mut budget = CompileBudget::root();
        let prep = PreparedPattern::prepare(&plan, Transform::IDENTITY, opacity, &mut budget)
            .expect("prepare")
            .expect("valid pattern");
        let tile = make_pixmap(&mut rng, prep.pw, prep.ph);
        let sampler = PatternSampler::from_tile(prep, tile);
        for w in 1..=73u32 {
            let x0 = if w >= 4 { 3 } else { 0 };
            for rect in [[0, 0, w, h], [x0, 0, w + 3, h]] {
                let mask =
                    make_mask(&mut rng, ((rect[2] - rect[0]) * (rect[3] - rect[1])) as usize);
                let mut actual = make_pixmap(&mut rng, w, h);
                let mut expected = actual.clone();
                composite_pattern_mask(&mut actual, &mask, rect, &sampler);
                ref_pattern(&mut expected, &mask, rect, &sampler);
                assert_eq!(actual.data(), expected.data(), "w={w} rect={rect:?} op={opacity}");
            }
        }
        // Short mask guard leaves destination untouched.
        let mut guard_pm = make_pixmap(&mut rng, 17, 2);
        let before = guard_pm.data().to_vec();
        composite_pattern_mask(&mut guard_pm, &[255u8; 10], [0, 0, 17, 2], &sampler);
        assert_eq!(guard_pm.data(), before.as_slice());
    }
}

#[test]
fn clip_plan_bit_exact_across_widths_1_to_73() {
    let mut rng = Rng(0x94D0_49BB_1331_11EB);
    let mut scratch = Scratch::new();
    let mut dev_path = PathBuf::new();
    let mut tmp_mask = Vec::new();
    let mut budget = CompileBudget::root();
    let h = 4u32;
    for w in 1..=73u32 {
        let wf = w as f32;
        let child_clip = ClipPlan {
            shapes: vec![ClipShape {
                path: make_rect(1.25, 0.25, (wf * 0.6).max(2.0), 3.75),
                ctm: Transform::IDENTITY,
                rule: Rule::NonZero,
                child_clip: None,
            }],
            units: Units::UserSpaceOnUse,
            clip_tf: Transform::IDENTITY,
            owner_ctm: Transform::IDENTITY,
            owner_bbox: None,
            parent_clip: None,
        };
        let parent_clip = ClipPlan {
            shapes: vec![ClipShape {
                path: make_rect(0.5, 0.0, (wf - 0.5).max(1.0), 3.5),
                ctm: Transform::IDENTITY,
                rule: Rule::EvenOdd,
                child_clip: None,
            }],
            units: Units::UserSpaceOnUse,
            clip_tf: Transform::IDENTITY,
            owner_ctm: Transform::IDENTITY,
            owner_bbox: None,
            parent_clip: None,
        };
        let clip = ClipPlan {
            shapes: vec![
                ClipShape {
                    path: make_rect(0.0, 0.0, wf * 0.4 + 0.5, 4.0),
                    ctm: Transform::IDENTITY,
                    rule: Rule::NonZero,
                    child_clip: None,
                },
                ClipShape {
                    path: make_rect(wf * 0.5, 0.5, wf, 3.5),
                    ctm: Transform::translation(0.25, -0.25),
                    rule: Rule::NonZero,
                    child_clip: None,
                },
                ClipShape {
                    path: make_rect(0.0, 0.5, wf, 3.5),
                    ctm: Transform::IDENTITY,
                    rule: Rule::NonZero,
                    child_clip: Some(Box::new(child_clip)),
                },
            ],
            units: Units::UserSpaceOnUse,
            clip_tf: Transform::IDENTITY,
            owner_ctm: Transform::IDENTITY,
            owner_bbox: None,
            parent_clip: Some(Box::new(parent_clip)),
        };
        let mut actual = make_pixmap(&mut rng, w, h);
        let mut expected = actual.clone();
        apply_clip_plan(
            &mut actual,
            &clip,
            Transform::IDENTITY,
            &mut scratch,
            &mut dev_path,
            &mut tmp_mask,
            &mut budget,
        )
        .expect("apply clip plan");
        let ref_mask = ref_eval_clip(&clip, w as usize, h as usize, &mut scratch, &mut dev_path);
        expected.apply_alpha_mask(&ref_mask);
        assert_eq!(actual.data(), expected.data(), "clip w={w}");
    }
}

#[test]
fn rendered_mask_bit_exact_across_widths_1_to_73() {
    let mut rng = Rng(0xBF58_476D_1CE4_E5B9);
    let half_up = f32::from_bits(0.5_f32.to_bits() + 1);
    let h = 5u32;
    let transforms = [
        (Transform::IDENTITY, Transform::IDENTITY),
        (Transform::translation(0.25, -0.25), Transform::scale(1.5, 0.75)),
    ];
    for w in 1..=73u32 {
        let wf = w as f32;
        let rects = [
            None,
            Some([0.5, 0.5, wf - 1.0, h as f32 - 1.0]),
            Some([1.25, 0.75, (wf * 0.6).max(0.5), 2.5]),
            Some([half_up, 0.5, 0.5, 0.5]),
            Some([-10.0, -10.0, 200.0, 200.0]),
            Some([100.0, 100.0, 5.0, 5.0]),
            Some([f32::NAN, 0.0, 4.0, 4.0]),
            Some([f32::INFINITY, 0.0, 4.0, 4.0]),
            Some([0.0, 0.0, 0.0, 4.0]),
        ];
        let mut mask_pm = make_pixmap(&mut rng, w, h);
        // Exercise max luminance `[255; 4]` and non-zero RGB with zero alpha.
        mask_pm.data_mut()[0..4].copy_from_slice(&[255, 255, 255, 255]);
        mask_pm.data_mut()[4..8].copy_from_slice(&[200, 150, 100, 0]);
        for rect_user in rects {
            for (owner_ctm, layer_tf) in transforms {
                for mask_type in [MaskType::Alpha, MaskType::Luminance] {
                    let mut actual = make_pixmap(&mut rng, w, h);
                    actual.data_mut()[0..4].copy_from_slice(&[12, 34, 56, 0]);
                    let mut expected = actual.clone();
                    apply_rendered_mask(
                        &mut actual,
                        &mask_pm,
                        mask_type,
                        rect_user,
                        owner_ctm,
                        layer_tf,
                    );
                    ref_rendered_mask(
                        &mut expected,
                        &mask_pm,
                        mask_type,
                        rect_user,
                        owner_ctm,
                        layer_tf,
                    );
                    assert_eq!(
                        actual.data(),
                        expected.data(),
                        "mask w={w} type={mask_type:?} rect={rect_user:?}"
                    );
                }
            }
        }
    }
}
