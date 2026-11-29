use std::hash::Hasher;

use bytemuck::Zeroable;

use super::Points;
use crate::render::LayerSpec;
use crate::render::instance::{
    INSTANCE_WORDS, Instance, KIND_BACKDROP_BLUR, KIND_EFFECT, KIND_GLYPH, KIND_IMAGE, KIND_LAYER, KIND_RECT, KIND_SEGMENT,
    KIND_SHADOW, KIND_TRIANGLE, NO_CLIP, pack_fade, pack_u64_f32,
};

fn base(kind: f32) -> Instance {
    Instance {
        rect: [10.25, 20.5, 30.0, 40.0],
        fill: [0.5, 0.25, 0.125, 1.0],
        params: [0.0, kind, 0.0, 0.0],
        clip: [5.0, 6.0, 100.0, 200.0],
        fade: pack_fade([4.0, 0.0, 0.0, 6.0], [5.0, 6.0, 100.0, 200.0], [9.0, 6.0, 100.0, 194.0]),
        ..Instance::zeroed()
    }
}

/// One of every way an instance keeps (or doesn't keep) points, by name.
fn samples() -> Vec<(&'static str, Instance)> {
    let rect = Instance { radii: [2.0, 3.0, 4.0, 5.0], border: [0.1, 0.2, 0.3, 0.4], params: [1.0, KIND_RECT, 0.5, 1.0], ..base(KIND_RECT) };
    let band = Instance { radii: [6.0; 4], uv: [-2.0, -3.0, -50.0, 60.0], params: [0.0, KIND_SHADOW, 4.0, 0.0], ..base(KIND_SHADOW) };
    let atlas_glyph = Instance { radii: [1.0, 0.0, 0.0, 0.0], uv: [128.0, 64.0, 9.0, 12.0], ..base(KIND_GLYPH) };
    let outline_glyph = Instance { radii: [12.5, 40.25, 0.75, 1.5], border: [3.0, 17.0, 0.5, 0.0], ..base(KIND_GLYPH) };
    let segment = Instance { radii: [10.0, 20.0, 30.0, 40.0], params: [1.5, KIND_SEGMENT, 1.0, 0.0], ..base(KIND_SEGMENT) };
    let triangle = Instance { radii: [10.0, 20.0, 30.0, 40.0], uv: [15.0, 25.0, 0.0, 0.0], params: [7.0, KIND_TRIANGLE, 0.0, 0.0], ..base(KIND_TRIANGLE) };
    let image = Instance { uv: [64.0, 32.0, 16.0, 16.0], params: [0.0, KIND_IMAGE, 1.0, 1.0], ..base(KIND_IMAGE) };
    let wrapped = Instance { border: [12.0, 34.0, 50.0, 60.0], params: [0.0, KIND_IMAGE, 1.0, 3.0], ..image };
    let spec = LayerSpec { opacity: 0.5, ..LayerSpec::default() };
    let layer = Instance::begin_layer([0.0, 0.0, 120.0, 90.0], [5.0, 6.0, 100.0, 200.0], spec);
    let turned = layer.turned(0.3, [50.0, 60.0]);
    let cutout = Instance { radii: [40.0, 50.0, 3.0, 5.0], ..layer };
    let cached = Instance { radii: pack_u64_f32(0x0004_0003_0002_0001), uv: pack_u64_f32(77), params: [0.0, KIND_LAYER, 0.0, 1.0], ..layer };
    let effect = Instance { border: [7.0, 9.0, 0.0, 0.0], uv: [1.5, -2.0, 3.0, 4.0], params: [1.0, KIND_EFFECT, 2.0, 1.0], ..base(KIND_EFFECT) };
    let blur = Instance { radii: [8.0; 4], params: [6.0, KIND_BACKDROP_BLUR, 0.0, 1.0], ..base(KIND_BACKDROP_BLUR) };
    let open = Instance { clip: NO_CLIP, fade: [0; 4], ..rect };
    let half_open = Instance { clip: [-1e6, 30.0, 1e6, 300.0], ..rect };
    vec![
        ("rect", rect), ("band shadow", band), ("atlas glyph", atlas_glyph), ("outline glyph", outline_glyph),
        ("segment", segment), ("triangle", triangle), ("image", image), ("wrapped image", wrapped),
        ("layer", layer), ("turned layer", turned), ("cutout layer", cutout), ("cached layer", cached),
        ("effect", effect), ("backdrop blur", blur), ("layer end", Instance::end_layer()),
        ("open clip", open), ("half-open clip", half_open),
    ]
}

/// Kinds dev's `El::cache` signature already hashed relative to the layer's origin (no point
/// outside `rect` and the clip).
const RELATIVE_ON_DEV: &[&str] = &[
    "rect", "band shadow", "atlas glyph", "image", "layer", "cached layer", "effect", "backdrop blur", "layer end",
    "open clip", "half-open clip",
];
/// Kinds whose points dev's signature hashed by their absolute bits, so every scroll missed.
const MISSED_ON_DEV: &[&str] = &["outline glyph", "segment", "triangle", "wrapped image", "turned layer", "cutout layer"];

/// `close_cached_layer`'s signature loop on dev, transcribed.
fn dev_hash(inst: &Instance, origin: [f32; 2]) -> u64 {
    let mut h = rune_motion::Fx::default();
    let q = |v: f32| (v * 64.0).round() as i64;
    h.write_i64(q(inst.rect[0] - origin[0]));
    h.write_i64(q(inst.rect[1] - origin[1]));
    h.write_i64(q(inst.rect[2]));
    h.write_i64(q(inst.rect[3]));
    for r in inst.radii { h.write_u32(r.to_bits()); }
    for f in inst.fill { h.write_u32(f.to_bits()); }
    for b in inst.border { h.write_u32(b.to_bits()); }
    for p in inst.params { h.write_u32(p.to_bits()); }
    for u in inst.uv { h.write_u32(u.to_bits()); }
    for k in 0..4 {
        let cv = inst.clip[k];
        if cv.abs() < 1e6 {
            h.write_i64(q(cv - origin[k & 1]));
        } else {
            h.write_u32(cv.to_bits());
        }
    }
    for fd in inst.fade { h.write_u32(fd); }
    h.finish()
}

fn hash(inst: &Instance, origin: [f32; 2]) -> u64 {
    let mut h = rune_motion::Fx::default();
    inst.hash_relative(origin, &mut h);
    h.finish()
}

fn moved(inst: &Instance, d: [f32; 2]) -> Instance {
    let mut m = *inst;
    m.translate(d[0], d[1]);
    m
}

fn words(i: &Instance) -> [u32; INSTANCE_WORDS] { bytemuck::cast(*i) }

const MOVES: [[f32; 2]; 4] = [[0.0, -37.0], [3.5, 120.25], [-0.015625, 8.0], [-640.0, -1024.5]];
const ORIGIN: [f32; 2] = [4.0, 18.0];

#[test]
fn kinds_without_outside_points_hash_as_dev_did() {
    for (name, inst) in samples() {
        if !RELATIVE_ON_DEV.contains(&name) { continue; }
        assert_eq!(inst.points(), Points::default(), "{name}");
        assert_eq!(hash(&inst, ORIGIN), dev_hash(&inst, ORIGIN), "{name}");
        for d in MOVES {
            assert_eq!(dev_hash(&moved(&inst, d), [ORIGIN[0] + d[0], ORIGIN[1] + d[1]]), dev_hash(&inst, ORIGIN), "{name} {d:?}");
        }
    }
}

#[test]
fn every_kind_moved_with_its_origin_hashes_alike() {
    for (name, inst) in samples() {
        for d in MOVES {
            let at = [ORIGIN[0] + d[0], ORIGIN[1] + d[1]];
            assert_eq!(hash(&moved(&inst, d), at), hash(&inst, ORIGIN), "{name} {d:?}");
            if MISSED_ON_DEV.contains(&name) {
                assert_ne!(dev_hash(&moved(&inst, d), at), dev_hash(&inst, ORIGIN), "dev missed {name} {d:?}");
            }
        }
    }
    let named: Vec<&str> = samples().into_iter().map(|s| s.0).collect();
    assert!(named.iter().all(|n| RELATIVE_ON_DEV.contains(n) || MISSED_ON_DEV.contains(n)));
}

#[test]
fn the_hash_still_sees_what_a_point_draws() {
    let all = samples();
    let get = |n: &str| all.iter().find(|s| s.0 == n).unwrap().1;
    let mut changed = Vec::new();
    for (name, field, word) in [
        ("segment", "radii", 2), ("triangle", "uv", 1), ("wrapped image", "border", 0), ("turned layer", "border", 3),
        ("cutout layer", "radii", 1), ("outline glyph", "radii", 0), ("cached layer", "radii", 0),
    ] {
        let mut i = get(name);
        let v = match field { "radii" => &mut i.radii, "uv" => &mut i.uv, _ => &mut i.border };
        v[word] += 1.0;
        changed.push((name, i));
    }
    for (name, i) in changed {
        assert_ne!(hash(&i, ORIGIN), hash(&get(name), ORIGIN), "{name}");
    }
    // An open clip edge isn't a closed one at the same place.
    assert_ne!(hash(&get("open clip"), ORIGIN), hash(&get("rect"), ORIGIN));
}

/// What dev moved, from `cpu_boot/raster/turn.rs`'s `shifted` (the widest of its copies), with
/// the clip moved by edge.
fn dev_shifted(i: &Instance, d: [f32; 2], name: &str) -> Instance {
    let mut m = *i;
    m.rect[0] += d[0];
    m.rect[1] += d[1];
    // differs from dev: an open edge of a half-open clip stays put; dev moved all four edges.
    for k in 0..4 {
        if m.clip[k].abs() < 1e6 { m.clip[k] += d[k & 1]; }
    }
    let pair = |v: &mut [f32; 4]| { v[0] += d[0]; v[1] += d[1]; };
    match name {
        "outline glyph" => pair(&mut m.radii),
        // differs from dev: an unwrapped image's `border` (unused, all zero) stays put.
        "wrapped image" => pair(&mut m.border),
        "segment" => m.radii = [m.radii[0] + d[0], m.radii[1] + d[1], m.radii[2] + d[0], m.radii[3] + d[1]],
        "triangle" => {
            m.radii = [m.radii[0] + d[0], m.radii[1] + d[1], m.radii[2] + d[0], m.radii[3] + d[1]];
            pair(&mut m.uv);
        }
        // differs from dev: a layer without a hole keeps its zero `radii`, so `end_layer` still folds it.
        "cutout layer" => pair(&mut m.radii),
        "turned layer" => { m.border[2] += d[0]; m.border[3] += d[1]; }
        _ => {}
    }
    m
}

#[test]
fn translate_moves_every_point_and_nothing_else() {
    for (name, inst) in samples() {
        for d in MOVES {
            assert_eq!(words(&moved(&inst, d)), words(&dev_shifted(&inst, d, name)), "{name} {d:?}");
            let mut geometry = inst;
            geometry.translate_geometry(d[0], d[1]);
            assert_eq!(geometry.clip.map(f32::to_bits), inst.clip.map(f32::to_bits), "{name}: geometry leaves the clip");
            assert_eq!(geometry.fade, inst.fade, "{name}");
        }
    }
}

#[test]
fn a_still_axis_keeps_its_bits() {
    let mut i = Instance { rect: [-0.0, 3.0, 1.0, 1.0], clip: [-0.0, 0.0, 4.0, 4.0], ..base(KIND_RECT) };
    let before = words(&i);
    i.translate(0.0, 0.0);
    assert_eq!(words(&i), before);
    i.translate(0.0, 2.0);
    assert_eq!(i.rect[0].to_bits(), (-0.0f32).to_bits());
    assert_eq!(i.clip[0].to_bits(), (-0.0f32).to_bits());
    assert_eq!(i.rect[1], 5.0);
}

/// `crates/rune-gpu/src/springs.wgsl` moves a sprung instance's points by its offset; this is the
/// same table for the kinds it handles.
#[test]
fn springs_move_the_same_points() {
    let wgsl = include_str!("../../../../rune-gpu/src/springs.wgsl");
    assert!(
        wgsl.contains("if (kind > 1.5 && kind < 2.5 && i.radii.w > 0.0)")
            && wgsl.contains("i.radii = vec4<f32>(i.radii.xy + offset, i.radii.zw);"),
        "springs.wgsl must translate outline glyph pen in radii.xy"
    );
    for (name, inst) in samples() {
        let spring = |i: &Instance, o: [f32; 2]| {
            let mut i = *i;
            let kind = i.params[1];
            i.rect[0] += o[0];
            i.rect[1] += o[1];
            if kind > 1.5 && kind < 2.5 && i.radii[3] > 0.0 {
                i.radii[0] += o[0];
                i.radii[1] += o[1];
            }
            if kind > 4.5 && kind < 6.5 {
                i.radii = [i.radii[0] + o[0], i.radii[1] + o[1], i.radii[2] + o[0], i.radii[3] + o[1]];
                if kind > 5.5 { i.uv[0] += o[0]; i.uv[1] += o[1]; }
            }
            if kind > 6.5 && kind < 7.5 && i.params[3] > 1.5 {
                i.border[0] += o[0];
                i.border[1] += o[1];
            }
            i
        };
        // Springs don't move layers (their contents move).
        if name.contains("layer") { continue; }
        let mut ours = inst;
        ours.translate_geometry(3.0, -5.0);
        assert_eq!(words(&ours), words(&spring(&inst, [3.0, -5.0])), "{name}");
    }
}

#[test]
fn atlas_glyph_and_unwrapped_image_keep_non_point_payloads_on_translate() {
    let all = samples();
    let get = |n: &str| all.iter().find(|s| s.0 == n).unwrap().1;
    let atlas = get("atlas glyph");
    let mut moved_atlas = atlas;
    moved_atlas.translate_geometry(7.0, -11.0);
    assert_eq!(moved_atlas.radii.map(f32::to_bits), atlas.radii.map(f32::to_bits));
    assert_eq!(moved_atlas.rect[0], atlas.rect[0] + 7.0);
    assert_eq!(moved_atlas.rect[1], atlas.rect[1] - 11.0);

    let image = get("image");
    let mut moved_image = image;
    moved_image.translate_geometry(7.0, -11.0);
    assert_eq!(moved_image.border.map(f32::to_bits), image.border.map(f32::to_bits));
}
