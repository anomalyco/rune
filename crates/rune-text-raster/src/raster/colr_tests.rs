use super::*;

const EMPTY_SFNT: [u8; 12] = [0x00, 0x01, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0, 0];

fn layer_bits(layer: &[[f32; 4]]) -> Vec<[u32; 4]> {
    layer.iter().map(|px| px.map(f32::to_bits)).collect()
}

fn seed_layer(w: usize, h: usize) -> Vec<[f32; 4]> {
    (0..w * h)
        .map(|i| match i % 3 {
            0 => [0.0; 4],
            1 => [0.15, 0.25, 0.35, 0.5],
            _ => [0.8, 0.2, 0.1, 1.0],
        })
        .collect()
}

fn sample_lut() -> [[f32; 4]; 64] {
    std::array::from_fn(|i| match i % 4 {
        0 => [0.0, 0.0, 0.0, 0.0],
        1 => premul([0.9, 0.4, 0.1, 0.35]),
        2 => premul([0.2, 0.7, 0.9, 0.75]),
        _ => premul([0.6, 0.1, 0.8, 1.0]),
    })
}

#[test]
fn full_clip_shade_matches_explicit_unit_cover_bit_for_bit() {
    let (w, h) = (9usize, 7usize);
    let initial = seed_layer(w, h);
    let colour = |x: f32, y: f32| {
        let k = (x as usize + y as usize * 3) % 3;
        match k {
            0 => [0.0; 4],
            1 => premul([0.25, 0.6, 0.9, 0.45]),
            _ => premul([0.95, 0.3, 0.2, 1.0]),
        }
    };

    for bounds in [[0, 0, w, h], [2, 1, 7, 6], [4, 4, 4, 4]] {
        let bw = bounds[2] - bounds[0];
        let bh = bounds[3] - bounds[1];
        let full_clip = Clip { cover: Vec::new(), bounds, full: true };
        let unit_clip = Clip { cover: vec![1.0; bw * bh], bounds, full: false };

        let mut got = initial.clone();
        let mut expected = initial.clone();
        shade(&mut got, w, &full_clip, colour);
        shade(&mut expected, w, &unit_clip, colour);

        assert_eq!(layer_bits(&got), layer_bits(&expected), "bounds={bounds:?}");
        for y in 0..h {
            for x in 0..w {
                if x < bounds[0] || x >= bounds[2] || y < bounds[1] || y >= bounds[3] {
                    assert_eq!(got[y * w + x].map(f32::to_bits), initial[y * w + x].map(f32::to_bits));
                }
            }
        }
    }
}

#[test]
fn full_clip_shade_line_matches_explicit_unit_cover_and_reuses_ts() {
    let (w, h) = (8usize, 6usize);
    let initial = seed_layer(w, h);
    let lut = sample_lut();
    let mut ts_full = vec![99.0f32; 128];
    let mut ts_unit = Vec::new();
    let cap_before = ts_full.capacity();

    for extend in [Extend::Pad, Extend::Repeat, Extend::Reflect] {
        for bounds in [[0, 0, w, h], [1, 2, 7, 5], [3, 3, 3, 3]] {
            let bw = bounds[2] - bounds[0];
            let bh = bounds[3] - bounds[1];
            let full_clip = Clip { cover: Vec::new(), bounds, full: true };
            let unit_clip = Clip { cover: vec![1.0; bw * bh], bounds, full: false };

            let mut got = initial.clone();
            let mut expected = initial.clone();
            let line = |x0: f32, y: f32, row_ts: &mut [f32]| {
                for (i, t) in row_ts.iter_mut().enumerate() {
                    let idx = i + y as usize * 5;
                    *t = if idx % 7 == 0 {
                        f32::NAN
                    } else {
                        (x0 + i as f32) * 0.27 - 0.5 + y * 0.13
                    };
                }
            };

            shade_line(&mut got, w, &full_clip, &lut, extend, &mut ts_full, line);
            shade_line(&mut expected, w, &unit_clip, &lut, extend, &mut ts_unit, line);

            assert_eq!(ts_full.len(), bw);
            assert_eq!(layer_bits(&got), layer_bits(&expected), "extend={extend:?} bounds={bounds:?}");
        }
    }
    assert_eq!(ts_full.capacity(), cap_before);
}

#[test]
fn mask_path_clears_reused_mask_and_handles_full_clip_without_cover() {
    let full = Clip { cover: Vec::new(), bounds: [0, 0, 20, 20], full: true };
    let rect = [
        Command::MoveTo(Vector::new(4.0, 5.0)),
        Command::LineTo(Vector::new(12.0, 5.0)),
        Command::LineTo(Vector::new(12.0, 13.0)),
        Command::LineTo(Vector::new(4.0, 13.0)),
        Command::Close,
    ];

    let mut fresh_raster = Scratch::new();
    let expected = mask_path(&rect, Some(&full), &mut fresh_raster, &mut Vec::new());

    let mut reused_raster = Scratch::new();
    let mut poisoned_mask = vec![0xAAu8; 4096];
    let got = mask_path(&rect, Some(&full), &mut reused_raster, &mut poisoned_mask);

    assert!(!got.full);
    assert_eq!(got.bounds, expected.bounds);
    assert_eq!(got.cover, expected.cover);

    let outside = [
        Command::MoveTo(Vector::new(30.0, 30.0)),
        Command::LineTo(Vector::new(40.0, 30.0)),
        Command::LineTo(Vector::new(40.0, 40.0)),
        Command::Close,
    ];
    let empty = mask_path(&outside, Some(&full), &mut reused_raster, &mut poisoned_mask);
    assert!(!empty.full);
    assert_eq!(empty.bounds, [0; 4]);
    assert!(empty.cover.is_empty());
}

#[test]
fn colr_scratch_hooks_trim_and_release_to_zero() {
    shrink_idle_scratch();
    let empty_font = FontRef::from_data(&EMPTY_SFNT).expect("valid empty SFNT header");
    assert!(rasterize_rgba(&empty_font, 1, 16.0, &[]).is_none());

    with_colr_scratch(|s| {
        s.path.extend_from_slice(&[
            Command::MoveTo(Vector::new(0.0, 0.0)),
            Command::LineTo(Vector::new(8.0, 0.0)),
            Command::LineTo(Vector::new(8.0, 8.0)),
            Command::Close,
        ]);
        s.mask.resize(ACTIVE_MASK_CAP * 3, 0);
        Mask::with_scratch(&s.path, &mut s.raster)
            .size(8, 8)
            .render_into(&mut s.mask[..64], None);
        s.ts.resize(ACTIVE_TS_CAP * 3, 1.0);
        s.layer.resize(ACTIVE_LAYER_CAP * 3, [1.0; 4]);
        s.coords.push(F2Dot14::from_raw(0));
    });

    COLR_SCRATCH.with(|cell| {
        let s = cell.borrow();
        assert!(s.hooks_registered);
        assert!(s.raster.heap_bytes() > 0);
        assert!(s.path.is_empty() && s.path.capacity() > 0);
        assert!(s.mask.is_empty() && s.mask.capacity() >= ACTIVE_MASK_CAP * 3);
        assert!(s.ts.is_empty() && s.ts.capacity() >= ACTIVE_TS_CAP * 3);
        assert!(s.layer.is_empty() && s.layer.capacity() >= ACTIVE_LAYER_CAP * 3);
        assert!(s.coords.is_empty() && s.coords.capacity() > 0);
    });

    rune_core::rest_hooks::run_thread_trim_hooks();

    COLR_SCRATCH.with(|cell| {
        let s = cell.borrow();
        assert!(s.mask.capacity() < ACTIVE_MASK_CAP * 3);
        assert!(s.ts.capacity() < ACTIVE_TS_CAP * 3);
        assert!(s.layer.capacity() < ACTIVE_LAYER_CAP * 3);
    });

    rune_core::rest_hooks::run_thread_rest_hooks();

    COLR_SCRATCH.with(|cell| {
        let s = cell.borrow();
        assert!(s.hooks_registered);
        assert_eq!(s.glyph.allocated_bytes(), 0);
        assert_eq!(s.raster.heap_bytes(), 0);
        assert_eq!(s.path.capacity(), 0);
        assert_eq!(s.mask.capacity(), 0);
        assert_eq!(s.ts.capacity(), 0);
        assert_eq!(s.layer.capacity(), 0);
        assert_eq!(s.coords.capacity(), 0);
    });

    with_colr_scratch(|s| {
        s.layer.push([0.5; 4]);
        s.mask.push(255);
    });
    shrink_idle_scratch();

    COLR_SCRATCH.with(|cell| {
        let s = cell.borrow();
        assert_eq!(s.layer.capacity(), 0);
        assert_eq!(s.mask.capacity(), 0);
    });
}

#[test]
fn reentrant_colr_scratch_uses_owned_fallback() {
    shrink_idle_scratch();
    COLR_SCRATCH.with(|cell| {
        let _held = cell.borrow_mut();
        let len = with_colr_scratch(|s| {
            s.ts.push(1.0);
            s.ts.len()
        });
        assert_eq!(len, 1);
        shrink_idle_scratch();
    });
    shrink_idle_scratch();
}

#[cfg(panic = "unwind")]
#[test]
fn layer_guard_restores_cleared_root_buffer_on_unwind() {
    let mut slot = Vec::with_capacity(128);
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut guard = LayerGuard::take_zeroed(&mut slot, 32);
        guard[0].0[0] = [1.0, 0.5, 0.25, 1.0];
        guard.push((vec![[0.2; 4]; 32], CompositeMode::SrcOver));
        panic!("simulated paint panic");
    }));
    assert!(res.is_err());
    assert!(slot.is_empty());
    assert!(slot.capacity() >= 128);

    shrink_idle_scratch();
    let tls_res = std::panic::catch_unwind(|| {
        with_colr_scratch(|s| {
            s.layer.reserve(256);
            let mut guard = LayerGuard::take_zeroed(&mut s.layer, 64);
            guard[0].0[0] = [0.75; 4];
            guard.push((vec![[0.1; 4]; 64], CompositeMode::SrcOver));
            panic!("simulated tls paint panic");
        });
    });
    assert!(tls_res.is_err());
    COLR_SCRATCH.with(|cell| {
        let s = cell.borrow();
        assert!(s.layer.is_empty());
        assert!(s.layer.capacity() >= 256);
    });

    let mut big = Vec::with_capacity(MAX_LAYER_CAP * 4);
    let big_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let guard = LayerGuard::take_zeroed(&mut big, 16);
        assert_eq!(guard.len(), 1);
        panic!("simulated oversized paint panic");
    }));
    assert!(big_res.is_err());
    assert!(big.is_empty());
    assert!(big.capacity() < MAX_LAYER_CAP * 2);

    shrink_idle_scratch();
}

fn with_test_painter(w: u32, h: u32, f: impl FnOnce(&mut Painter<'_, '_>)) {
    let font = FontRef::from_data(&EMPTY_SFNT).unwrap();
    let mut scratch = ColrScratch::default();
    let len = (w as usize) * (h as usize);
    let mut painter = Painter {
        font,
        coords: &[],
        palette: Palette { records: &[] },
        w,
        h,
        transforms: vec![Transform::default()],
        glyph_scratch: &mut scratch.glyph,
        clips: vec![Clip { cover: Vec::new(), bounds: [0, 0, w as usize, h as usize], full: true }],
        layers: LayerGuard::take_zeroed(&mut scratch.layer, len),
        raster: &mut scratch.raster,
        path: &mut scratch.path,
        mask: &mut scratch.mask,
        ts: &mut scratch.ts,
        layer_pool: Vec::new(),
        live_bytes: len * std::mem::size_of::<[f32; 4]>(),
        pixels_used: len,
        aborted: false,
    };
    f(&mut painter);
}

#[test]
fn painter_enforces_layer_depth_live_bytes_and_pixel_budget() {
    // Small canvas hits MAX_COLR_LAYERS.
    with_test_painter(16, 16, |p| {
        for _ in 0..MAX_COLR_LAYERS + 4 {
            p.push_layer(CompositeMode::SrcOver);
        }
        assert!(p.aborted);
        assert_eq!(p.layers.len(), MAX_COLR_LAYERS);
    });

    // 1024x1024 canvas (16 MiB/layer) hits MAX_COLR_LIVE_BYTES (64 MiB -> 4 live layers).
    with_test_painter(1024, 1024, |p| {
        for _ in 0..8 {
            p.push_layer(CompositeMode::SrcOver);
        }
        assert!(p.aborted);
        assert_eq!(p.layers.len(), 4);
        assert!(p.live_bytes <= MAX_COLR_LIVE_BYTES);
    });

    // Repeated push/pop reuses pooled layer buffers and stops at MAX_COLR_PIXEL_BUDGET.
    with_test_painter(1024, 1024, |p| {
        for _ in 0..32 {
            p.push_layer(CompositeMode::SrcOver);
            p.pop_layer();
        }
        assert!(p.aborted);
        assert!(p.live_bytes <= 2 * 1024 * 1024 * std::mem::size_of::<[f32; 4]>());
        assert!(p.pixels_used <= MAX_COLR_PIXEL_BUDGET);
    });
}
