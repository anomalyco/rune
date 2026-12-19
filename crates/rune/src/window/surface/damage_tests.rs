use bytemuck::Zeroable;
use super::*;
#[derive(Default)] struct TrackedDamage { inner: Damage, last: Option<Vec<Instance>> }
#[allow(clippy::too_many_arguments)] impl TrackedDamage {
    fn plan(&mut self, i: &[Instance], s: (u32, u32), c: [f32; 4], sw: u64, a: GlyphAtlas, ip: bool) -> Plan { self.plan_with(i, s, c, sw, a, ip, whole_frames()) }
    fn plan_with(&mut self, i: &[Instance], s: (u32, u32), c: [f32; 4], sw: u64, a: GlyphAtlas, ip: bool, w: bool) -> Plan { let p = self.inner.plan_with(self.last.as_deref(), i, s, c, sw, a, [0.0; 2], ip, w); if s.0 > 0 && s.1 > 0 { self.last = Some(i.to_vec()); } p }
    fn can_patch_loop(&self, i: &[Instance], p: &[u32], s: (u32, u32), c: [f32; 4], sw: u64, a: GlyphAtlas) -> Result<(), &'static str> { self.inner.can_patch_loop(self.last.as_deref(), i, p, s, c, sw, a, [0.0; 2]) }
    fn can_patch_loop_with(&self, i: &[Instance], p: &[u32], s: (u32, u32), c: [f32; 4], sw: u64, a: GlyphAtlas, w: bool) -> Result<(), &'static str> { self.inner.can_patch_loop_with(self.last.as_deref(), i, p, s, c, sw, a, [0.0; 2], w) }
    fn reset(&mut self) { self.inner.reset(); }
}
use crate::render::{KIND_BACKDROP_BLUR, KIND_DASHED, KIND_EFFECT, KIND_GLYPH, KIND_GRADIENT, KIND_IMAGE, KIND_INSET, KIND_RADIAL, KIND_RECT, KIND_SEGMENT, KIND_SHADOW, KIND_TRIANGLE, Kind, LayerSpec, NO_CLIP, cpu_boot};

fn old_bounds(i: &Instance, size: (u32, u32)) -> Option<[u32; 4]> {
    let kind = i.params[1];
    if (8.5..9.5).contains(&kind) { return None; }
    let grow = match kind {
        k if (0.5..1.5).contains(&k) => i.params[2] * 3.0 + 1.0,
        k if (1.5..2.5).contains(&k) => 0.0,
        k if (2.5..3.5).contains(&k) || (4.5..9.5).contains(&k) => 1.0,
        _ => 1.0 + i.params[2] * 2.0,
    };
    let [x, y, w, h] = i.rect;
    let (mut x0, mut y0, mut x1, mut y1) = (x - grow, y - grow, x + w + grow, y + h + grow);
    if (1.5..2.5).contains(&kind) && i.params[0] != 0.0 {
        let (cx, cy, r) = (x + w * 0.5, y + h * 0.5, (w * w + h * h).sqrt() * 0.5);
        (x0, y0, x1, y1) = (cx - r, cy - r, cx + r, cy + r);
    }
    let c = i.clip;
    let (x0, y0) = ((x0.max(c[0]) - 1.0).floor().max(0.0), (y0.max(c[1]) - 1.0).floor().max(0.0));
    let (x1, y1) = ((x1.min(c[2]) + 1.0).ceil().min(size.0 as f32), (y1.min(c[3]) + 1.0).ceil().min(size.1 as f32));
    (x1 > x0 && y1 > y0).then_some([x0 as u32, y0 as u32, x1 as u32, y1 as u32])
}

fn contains(outer: [i32; 4], inner: [i32; 4]) -> bool {
    if inner[2] <= inner[0] || inner[3] <= inner[1] { return true; }
    outer[2] > outer[0] && outer[3] > outer[1]
        && outer[0] <= inner[0] && outer[1] <= inner[1]
        && outer[2] >= inner[2] && outer[3] >= inner[3]
}

#[test]
fn damage_bounds_contain_exact_drawn_pixels_and_tighten_overestimates() {
    let size = (256u32, 256u32);
    let (w, h) = (size.0 as i32, size.1 as i32);
    let mut atlas = crate::text::Atlas::new();
    atlas.data.resize((crate::text::ATLAS_SIZE * crate::text::ATLAS_SIZE) as usize, 0);
    for y in 0..16usize {
        for x in 0..16usize {
            atlas.data[y * crate::text::ATLAS_SIZE as usize + x] = 255;
        }
    }
    let mut images = crate::pixels::ImageAtlas::default();
    let px = crate::Pixels::new();
    px.set(16, 16, vec![255u8; 16 * 16 * 4]);
    let placed = images.place(&px, [16.0, 16.0]).expect("place test image");
    let base = |kind: Kind, rect: [f32; 4]| Instance {
        rect,
        fill: [1.0, 0.4, 0.2, 1.0],
        border: [0.2, 0.8, 1.0, 1.0],
        params: [0.0, kind.as_f32(), 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let cases: Vec<(&str, Instance, bool)> = vec![
        ("rect_plain", base(Kind::Rect, [30.3, 40.7, 50.0, 30.0]), true),
        ("rect_border_soft", Instance { params: [3.0, KIND_RECT, 2.0, 1.0], radii: [8.0; 4], ..base(Kind::Rect, [40.0, 40.0, 60.0, 40.0]) }, true),
        ("rect_clipped", Instance { clip: [45.2, 48.6, 82.4, 70.1], ..base(Kind::Rect, [30.0, 40.0, 80.0, 50.0]) }, true),
        ("rect_banded", Instance { params: [2.0, KIND_RECT, 0.0, 1.0], uv: [-1.0, -1.0, -101.0, 6.0], ..base(Kind::Rect, [50.0, 60.0, 100.0, 80.0]) }, true),
        ("shadow_plain", Instance { params: [0.0, KIND_SHADOW, 6.0, 1.0], radii: [8.0; 4], ..base(Kind::Shadow, [60.0, 60.0, 80.0, 50.0]) }, true),
        ("shadow_banded", Instance { params: [0.0, KIND_SHADOW, 6.0, 1.0], uv: [90.0, -19.0, -119.0, 99.0], ..base(Kind::Shadow, [40.0, 50.0, 100.0, 80.0]) }, true),
        ("glyph_upright", base(Kind::Glyph, [70.0, 70.0, 16.0, 16.0]), true),
        ("glyph_rot_15deg", Instance { params: [0.26, KIND_GLYPH, 0.0, 1.0], uv: [0.0, 0.0, 16.0, 16.0], ..base(Kind::Glyph, [80.0, 80.0, 40.0, 12.0]) }, true),
        ("glyph_rot_45deg", Instance { params: [std::f32::consts::FRAC_PI_4, KIND_GLYPH, 0.0, 1.0], uv: [0.0, 0.0, 16.0, 16.0], ..base(Kind::Glyph, [80.0, 80.0, 40.0, 12.0]) }, true),
        ("glyph_rot_90deg", Instance { params: [std::f32::consts::FRAC_PI_2, KIND_GLYPH, 0.0, 1.0], uv: [0.0, 0.0, 16.0, 16.0], ..base(Kind::Glyph, [80.0, 80.0, 40.0, 12.0]) }, true),
        ("inset", Instance { params: [2.0, KIND_INSET, 4.0, 1.0], uv: [2.0, 2.0, 0.0, 0.0], ..base(Kind::Inset, [50.0, 50.0, 60.0, 40.0]) }, true),
        ("gradient", Instance { uv: [0.1, 0.2, 0.9, 1.0], params: [0.0, KIND_GRADIENT, 1.5, 1.0], ..base(Kind::Gradient, [30.0, 30.0, 50.0, 50.0]) }, true),
        ("segment", Instance { radii: [40.0, 40.0, 110.0, 85.0], params: [3.0, KIND_SEGMENT, 1.0, 1.0], ..base(Kind::Segment, [36.0, 36.0, 78.0, 53.0]) }, true),
        ("triangle", Instance { radii: [50.0, 40.0, 120.0, 60.0], uv: [70.0, 110.0, 0.0, 0.0], params: [7.0, KIND_TRIANGLE, 0.0, 1.0], ..base(Kind::Triangle, [50.0, 40.0, 70.0, 70.0]) }, true),
        ("image", Instance { params: [placed.page as f32, KIND_IMAGE, 0.0, 1.0], uv: [placed.rect[0] as f32, placed.rect[1] as f32, placed.rect[2] as f32, placed.rect[3] as f32], ..base(Kind::Image, [80.0, 80.0, 24.0, 24.0]) }, true),
        ("layer_plain", Instance::begin_layer([40.0, 50.0, 80.0, 60.0], NO_CLIP, LayerSpec::default()), false),
        ("layer_turned", Instance::begin_layer([60.0, 60.0, 80.0, 40.0], NO_CLIP, LayerSpec::default()).turned(0.6, [100.0, 80.0]), false),
        ("layer_end", Instance::end_layer(), false),
        ("dashed", Instance { params: [3.0, KIND_DASHED, 0.5, 1.0], uv: [6.0, 4.0, 0.0, 0.0], ..base(Kind::Dashed, [40.0, 40.0, 80.0, 60.0]) }, true),
        ("radial", Instance { params: [0.0, KIND_RADIAL, 1.0, 1.0], uv: [40.0, 30.0, 40.0, 30.0], ..base(Kind::Radial, [40.0, 40.0, 80.0, 60.0]) }, true),
        ("effect_bleed16", Instance { params: [0.0, KIND_EFFECT, 16.0, 1.0], ..base(Kind::Effect, [60.0, 60.0, 40.0, 30.0]) }, false),
        ("backdrop_blur", Instance { params: [12.0, KIND_BACKDROP_BLUR, 0.0, 1.0], ..base(Kind::BackdropBlur, [50.0, 50.0, 70.0, 50.0]) }, false),
    ];
    let mut tighter = Vec::new();
    for (name, inst, paintable) in &cases {
        let new_r = bounds(inst, size).map_or([0; 4], |r| r.map(|v| v as i32));
        let old_r = old_bounds(inst, size).map_or([0; 4], |r| r.map(|v| v as i32));
        let pb = inst.pixel_bounds(w, h);
        assert!(contains(new_r, pb), "{name}: damage {new_r:?} missed pixel_bounds {pb:?}");
        if *paintable {
            let mut buf = vec![0u8; (w * h * 4) as usize];
            let scene = cpu_boot::Scene::new(std::slice::from_ref(inst), &atlas, &images, size, [0.0; 4]);
            cpu_boot::paint(&scene, &mut cpu_boot::Target::new(&mut buf, size.0, size.1), 1).expect("paint");
            let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
            for y in 0..h {
                for x in 0..w {
                    let at = ((y * w + x) * 4) as usize;
                    if buf[at..at + 4] != [0, 0, 0, 0] {
                        x0 = x0.min(x); y0 = y0.min(y); x1 = x1.max(x + 1); y1 = y1.max(y + 1);
                    }
                }
            }
            let painted = if x1 > x0 && y1 > y0 { [x0, y0, x1, y1] } else { [0; 4] };
            assert!(contains(new_r, painted), "{name}: damage {new_r:?} missed CPU-painted {painted:?}");
        }
        if matches!(inst.kind(), Some(Kind::Effect | Kind::BackdropBlur)) {
            let lb = inst.layer_bounds();
            let lb_px = [lb[0].max(0.0).floor() as i32, lb[1].max(0.0).floor() as i32, lb[2].min(w as f32).ceil() as i32, lb[3].min(h as f32).ceil() as i32];
            assert!(contains(new_r, lb_px), "{name}: damage {new_r:?} missed layer_bounds {lb_px:?}");
        }
        let new_a = i64::from((new_r[2] - new_r[0]).max(0)) * i64::from((new_r[3] - new_r[1]).max(0));
        let old_a = i64::from((old_r[2] - old_r[0]).max(0)) * i64::from((old_r[3] - old_r[1]).max(0));
        if new_a < old_a {
            assert!(contains(old_r, new_r), "{name}: tighter damage must be subset of old");
            tighter.push(*name);
        }
    }
    assert!(tighter.contains(&"rect_banded"), "tighter: {tighter:?}");
    assert!(tighter.contains(&"shadow_banded"), "tighter: {tighter:?}");
    assert!(tighter.contains(&"glyph_rot_15deg"), "tighter: {tighter:?}");
    assert!(tighter.contains(&"effect_bleed16"), "tighter: {tighter:?}");
}

#[test]
fn changed_order_check_handles_inserts_deletes_duplicates_and_reorders() {
    let r = |x: f32| Instance {
        rect: [x, 10.0, 20.0, 20.0],
        fill: [1.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let mut s = Scratch::default();
    let size = (256, 256);

    // Partial in-place update keeps order.
    let old = [r(0.0), r(30.0), r(60.0), r(90.0)];
    let mut new = old;
    new[2] = r(65.0);
    assert!(matches!(changed(&old, &new, size, &mut s), Area::Rects(ref rs) if !rs.is_empty()));

    // Insert and delete with duplicates preserve order of remaining items.
    let old_dup = [r(0.0), r(30.0), r(30.0), r(60.0), r(90.0)];
    let new_dup = [r(0.0), r(15.0), r(30.0), r(30.0), r(90.0)];
    assert!(matches!(changed(&old_dup, &new_dup, size, &mut s), Area::Rects(ref rs) if !rs.is_empty()));

    // Swapping two nearby unchanged instances bounds to their union, excluding untouched siblings.
    let swapped = [r(0.0), r(60.0), r(30.0), r(90.0)];
    assert_eq!(changed(&old, &swapped, size, &mut s), Area::Rects(vec![[28, 8, 82, 32]]));

    // Swapping two unchanged instances spanning > MOST of the target still falls back to `Area::All`.
    let corner_a = Instance { rect: [0.0, 0.0, 20.0, 20.0], ..r(0.0) };
    let corner_b = Instance { rect: [236.0, 236.0, 20.0, 20.0], ..r(0.0) };
    assert_eq!(changed(&[corner_a, corner_b], &[corner_b, corner_a], size, &mut s), Area::All);
}

#[test]
fn glyph_atlas_changes_force_full_redraw_without_breaking_partial_updates() {
    let size = (400, 200);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let swap = 1;
    let glyph = |x: f32, uv: [f32; 4]| Instance {
        rect: [x, 20.0, 16.0, 16.0],
        fill: [1.0; 4],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        uv,
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let caret = |x: f32| Instance {
        rect: [x, 20.0, 2.0, 16.0],
        fill: [1.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };

    let mut rt = crate::Runtime::new((), |_, _| crate::el().size(200.0, 100.0), (200.0, 100.0), crate::Env::new(false, 2.0));
    let text = &mut rt.text;
    let base_instances = [glyph(10.0, [1.0, 1.0, 16.0, 16.0]), caret(30.0)];

    // First frame always draws whole and records the baseline atlas state.
    let mut damage = TrackedDamage::default();
    assert!(matches!(
        damage.plan(&base_instances, size, clear, swap, GlyphAtlas::of(&text.atlas), true),
        Plan::All(_)
    ));

    // Unchanged instances and clean atlas keep the 1x1 partial present.
    assert_eq!(
        damage.plan(&base_instances, size, clear, swap, GlyphAtlas::of(&text.atlas), true),
        Plan::Part { draw: vec![[0, 0, 1, 1]], present: vec![[0, 0, 1, 1]] }
    );

    // Dirty CPU rows on page 0 with unchanged instances must draw whole.
    text.atlas.dirty = Some((0, 16));
    assert!(
        matches!(damage.plan(&base_instances, size, clear, swap, GlyphAtlas::of(&text.atlas), true), Plan::All(_)),
        "dirty page 0 glyph rows with unchanged instances must redraw whole"
    );
    text.atlas.dirty = None;

    // GPU-filled glyph advances `rasterized` and queues fills without marking CPU rows dirty.
    // Explicitly select an outline-backed smoothing mode because macOS defaults to `FontSmoothing::On`.
    text.set_font_smoothing(crate::FontSmoothing::WindfoilChromium);
    text.atlas.outlines.set_support(crate::text::outline::Support::Drawn);
    let mut quads = Vec::new();
    let rasterized_before = text.atlas.rasterized();
    text.glyphs("A", crate::TextStyle::new(16.0, 400.0), 2.0, [0.0, 0.0], &mut quads);
    assert!(text.atlas.rasterized() > rasterized_before, "expected glyph rasterization");
    assert!(text.atlas.dirty.is_none(), "GPU-filled masks leave CPU rows clean");
    assert!(text.atlas.has_pending_fills(), "expected queued GPU fill");

    // Typing a new glyph whose instance was added stays partial (no eviction occurred).
    let with_new_glyph = [base_instances[0], base_instances[1], glyph(50.0, [20.0, 1.0, 16.0, 16.0])];
    assert!(
        matches!(damage.plan(&with_new_glyph, size, clear, swap, GlyphAtlas::of(&text.atlas), true), Plan::Part { .. }),
        "adding a newly rasterized glyph without eviction must stay partial"
    );
    assert!(!text.atlas.take_fills().is_empty());

    // GPU-filled glyph with unchanged instances must draw whole (both before and after fills drain).
    text.glyphs("B", crate::TextStyle::new(16.0, 400.0), 2.0, [0.0, 0.0], &mut quads);
    assert!(text.atlas.dirty.is_none() && text.atlas.has_pending_fills());
    let before_drain = GlyphAtlas::of(&text.atlas);
    assert!(!text.atlas.take_fills().is_empty());
    let after_drain = GlyphAtlas::of(&text.atlas);
    assert!(!after_drain.pending_fills && !after_drain.dirty_rows);

    let mut d_before = TrackedDamage::default();
    let baseline = GlyphAtlas { resets: before_drain.resets, rasterized: before_drain.rasterized - 1, dirty_rows: false, pending_fills: false };
    let _ = d_before.plan(&with_new_glyph, size, clear, swap, baseline, true);
    assert!(
        matches!(d_before.plan(&with_new_glyph, size, clear, swap, before_drain, true), Plan::All(_)),
        "pending GPU fills with unchanged instances must redraw whole"
    );

    let mut d_after = TrackedDamage::default();
    let _ = d_after.plan(&with_new_glyph, size, clear, swap, baseline, true);
    assert!(
        matches!(d_after.plan(&with_new_glyph, size, clear, swap, after_drain, true), Plan::All(_)),
        "new glyph rasterization with unchanged instances must redraw whole even after fills drain"
    );

    // Re-queued fills without advancing `rasterized` (e.g. `rows_uploaded`) must draw whole
    // both when instances are unchanged and when another instance (like a caret) moves.
    let _ = damage.plan(&with_new_glyph, size, clear, swap, GlyphAtlas::of(&text.atlas), true);
    text.atlas.rows_uploaded(0, (0, crate::text::ATLAS_SIZE));
    assert!(text.atlas.dirty.is_none() && text.atlas.has_pending_fills());
    let refilled = GlyphAtlas::of(&text.atlas);
    assert!(
        matches!(damage.plan(&with_new_glyph, size, clear, swap, refilled, true), Plan::All(_)),
        "re-queued GPU fills with unchanged instances must redraw whole"
    );
    let caret_moved = [with_new_glyph[0], caret(40.0), with_new_glyph[2]];
    assert!(
        matches!(damage.plan(&caret_moved, size, clear, swap, refilled, true), Plan::All(_)),
        "re-queued GPU fills without new rasterizations must redraw whole even if a caret moved"
    );
    assert!(!text.atlas.take_fills().is_empty());

    // Dirty CPU rows on a secondary atlas page with unchanged instances must draw whole,
    // and an atlas page eviction (`resets` incremented, `dirty` cleared) must draw whole
    // even when instances are unchanged or only another instance changed.
    const ICON: crate::text::Icon = crate::text::Icon {
        name: "box",
        view: 16.0,
        body: r#"<rect x="1" y="1" width="14" height="14" fill="currentColor"/>"#,
    };
    for i in 0..=text.atlas.steady_pages() as u32 {
        assert!(text.icon_quad(&ICON, 1500 + i, [0.0, 0.0]).is_some());
    }
    text.begin_frame();
    text.atlas.dirty = None;
    for page in &mut text.atlas.pages { page.dirty = None; }
    let _ = text.atlas.take_fills();
    assert!(!text.atlas.pages.is_empty(), "expected secondary glyph atlas page");
    let _ = damage.plan(&caret_moved, size, clear, swap, GlyphAtlas::of(&text.atlas), true);

    text.atlas.pages[0].dirty = Some((0, 16));
    assert!(
        matches!(damage.plan(&caret_moved, size, clear, swap, GlyphAtlas::of(&text.atlas), true), Plan::All(_)),
        "dirty secondary glyph page with unchanged instances must redraw whole"
    );
    text.atlas.pages[0].dirty = None;

    let (rasterized_before, resets_before) = (text.atlas.rasterized(), text.atlas.resets());
    let _ = damage.plan(&caret_moved, size, clear, swap, GlyphAtlas::of(&text.atlas), true);
    text.begin_frame();
    assert!(text.atlas.resets() > resets_before, "expected atlas page eviction");
    assert_eq!(text.atlas.rasterized(), rasterized_before);
    assert!(text.atlas.dirty.is_none() && text.atlas.pages.iter().all(|p| p.dirty.is_none()));
    let after_reset = GlyphAtlas::of(&text.atlas);

    assert!(
        matches!(damage.plan(&caret_moved, size, clear, swap, after_reset, true), Plan::All(_)),
        "atlas reset with unchanged instances must redraw whole even with dirty cleared"
    );
    let mut d_reset_partial = TrackedDamage::default();
    let before_reset = GlyphAtlas { resets: resets_before, rasterized: rasterized_before, dirty_rows: false, pending_fills: false };
    let _ = d_reset_partial.plan(&caret_moved, size, clear, swap, before_reset, true);
    assert!(
        matches!(d_reset_partial.plan(&with_new_glyph, size, clear, swap, after_reset, true), Plan::All(_)),
        "atlas reset must redraw whole even when another instance also changed"
    );

    // Animated icon in-place double-buffered update: dirty rows decline `can_patch_loop` so the
    // frame falls through to `plan`, where a lone flipped icon still stays partial.
    let icon_a = [glyph(10.0, [1.0, 1.0, 18.0, 18.0])];
    let icon_b = [glyph(10.0, [20.0, 1.0, 18.0, 18.0])];
    let clean = GlyphAtlas { resets: 3, rasterized: 10, dirty_rows: false, pending_fills: false };
    let icon_dirty = GlyphAtlas { dirty_rows: true, ..clean };
    let mut d_icon = TrackedDamage::default();
    let _ = d_icon.plan(&icon_a, size, clear, swap, clean, true);
    assert_eq!(d_icon.can_patch_loop(&icon_b, &[0], size, clear, swap, icon_dirty), Err("glyph atlas"));
    assert!(d_icon.can_patch_loop(&icon_a, &[0], size, clear, swap, icon_dirty).is_err());
    assert!(d_icon.can_patch_loop(&icon_a, &[], size, clear, swap, icon_dirty).is_err());
    assert!(d_icon.can_patch_loop(&icon_b, &[0], size, clear, swap, GlyphAtlas { pending_fills: true, ..clean }).is_err());
    assert!(d_icon.can_patch_loop(&icon_b, &[0], size, clear, swap, GlyphAtlas { resets: 4, ..clean }).is_err());
    assert!(d_icon.can_patch_loop(&icon_b, &[0], size, clear, swap, GlyphAtlas { rasterized: 11, ..clean }).is_err());
    assert!(
        matches!(d_icon.plan(&icon_b, size, clear, swap, icon_dirty, true), Plan::Part { .. }),
        "animated icon UV flip with dirty rows must stay partial"
    );
}

#[test]
fn damage_plan_redraws_whole_for_translucent_clear_and_keeps_partial_for_opaque() {
    let size = (240u32, 80u32);
    let swap = 1u64;
    let atlas = GlyphAtlas::default();
    let frame1 = [Instance { rect: [10.0, 10.0, 90.0, 24.0], fill: [1.0; 4], params: [0.0, KIND_RECT, 0.0, 1.0], clip: NO_CLIP, ..Instance::zeroed() }];
    let frame2 = [Instance { rect: [10.0, 10.0, 48.0, 24.0], fill: [1.0; 4], params: [0.0, KIND_RECT, 0.0, 1.0], clip: NO_CLIP, ..Instance::zeroed() }];

    // Transparent black clear ([0.0; 4], e.g. transparent windows / active WindowBackdrop):
    // `render::damaged` clears damaged rects with a non-blending pipeline, so partial damage stays active.
    let mut transparent = TrackedDamage::default();
    let _ = transparent.plan(&frame1, size, [0.0; 4], swap, atlas, true);
    assert!(
        matches!(transparent.plan(&frame2, size, [0.0; 4], swap, atlas, true), Plan::Part { .. }),
        "transparent [0.0; 4] clear must allow partial damage",
    );

    // Non-zero translucent clears (0 < alpha < 1 or non-zero RGB with alpha 0) must still draw whole.
    for translucent_clear in [[0.0, 0.0, 0.0, 0.5], [0.1, 0.1, 0.1, 0.0]] {
        let mut translucent = TrackedDamage::default();
        let _ = translucent.plan(&frame1, size, translucent_clear, swap, atlas, true);
        assert_eq!(
            translucent.plan(&frame2, size, translucent_clear, swap, atlas, true),
            Plan::All("translucent clear"),
            "non-zero translucent clear {translucent_clear:?} must draw whole",
        );
    }

    // Opaque clear (alpha 1.0): partial damage stays active as before.
    let mut opaque = TrackedDamage::default();
    let _ = opaque.plan(&frame1, size, [0.1, 0.1, 0.1, 1.0], swap, atlas, true);
    assert!(
        matches!(opaque.plan(&frame2, size, [0.1, 0.1, 0.1, 1.0], swap, atlas, true), Plan::Part { .. }),
        "opaque clear must keep partial damage",
    );
}

#[test]
fn damage_invalidates_on_first_frame_resize_swap_generation_reset_in_place_and_empty_size() {
    use crate::window::surface::configure::{configured_key, generation_for_key};

    let size = (400u32, 240u32);
    let clear = [0.1, 0.1, 0.1, 1.0];
    let atlas = GlyphAtlas::default();
    let rect = |x: f32, y: f32| Instance { rect: [x, y, 24.0, 24.0], fill: [1.0; 4], params: [0.0, KIND_RECT, 0.0, 1.0], clip: NO_CLIP, ..Instance::zeroed() };
    let frame_a = [rect(10.0, 10.0), rect(80.0, 20.0)];
    let frame_b = [rect(10.0, 10.0), rect(100.0, 20.0)];

    // Unique synthetic surface key for testing monotonic configure generation tracking.
    let key = 0xDEAD_BEEF_2488usize;
    let gen0 = generation_for_key(key);
    let gen1 = configured_key(key);
    assert!(gen1 > gen0 && generation_for_key(key) == gen1);

    let mut damage = TrackedDamage::default();
    // 1. First frame always draws whole.
    assert!(matches!(damage.plan(&frame_a, size, clear, gen1, atlas, true), Plan::All(_)));

    // 2. Small change on same swap generation plans a tight partial rect.
    match damage.plan(&frame_b, size, clear, gen1, atlas, true) {
        Plan::Part { draw, .. } => {
            assert_eq!(draw.len(), 1);
            assert!(draw[0][0] >= 70 && draw[0][0] + draw[0][2] <= 130, "unexpected partial rect: {draw:?}");
        }
        other => panic!("expected partial plan, got {other:?}"),
    }

    // 3. Surface reconfiguration bumps generation -> forces whole redraw even at identical size.
    let gen2 = configured_key(key);
    assert!(gen2 > gen1 && generation_for_key(key) == gen2);
    assert!(
        matches!(damage.plan(&frame_a, size, clear, gen2, atlas, true), Plan::All(_)),
        "surface generation bump must force whole redraw",
    );
    // Partial resumes once synchronized with gen2.
    assert!(matches!(damage.plan(&frame_b, size, clear, gen2, atlas, true), Plan::Part { .. }));

    // 4. Resize forces whole redraw.
    assert!(
        matches!(damage.plan(&frame_a, (420, 240), clear, gen2, atlas, true), Plan::All(_)),
        "resize must force whole redraw",
    );
    assert!(matches!(damage.plan(&frame_b, (420, 240), clear, gen2, atlas, true), Plan::Part { .. }));

    // 5. Explicit reset (DPI scale change, device loss, occlusion uncover) forces whole redraw.
    damage.reset();
    assert!(
        matches!(damage.plan(&frame_a, (420, 240), clear, gen2, atlas, true), Plan::All(_)),
        "reset must force whole redraw",
    );
    assert!(matches!(damage.plan(&frame_b, (420, 240), clear, gen2, atlas, true), Plan::Part { .. }));

    // 6. in_place == false (alpha pass, dirty images, compositor_draws_own) forces whole redraw.
    assert!(
        matches!(damage.plan(&frame_a, (420, 240), clear, gen2, atlas, false), Plan::All("not in place")),
        "in_place=false must force whole redraw",
    );

    // 7. Zero-dimension target safely forces whole redraw and resets shape.
    assert_eq!(damage.plan(&frame_a, (0, 240), clear, gen2, atlas, true), Plan::All("empty"));
    assert!(matches!(damage.plan(&frame_a, (420, 240), clear, gen2, atlas, true), Plan::All(_)));
}

#[test]
fn changed_layer_marker_expands_damage_to_full_scope_and_keeps_unaffected_groups_tight() {
    let size = (400u32, 300u32);
    let rect = |x: f32, y: f32, w: f32, h: f32| Instance { rect: [x, y, w, h], fill: [1.0, 0.2, 0.2, 1.0], params: [0.0, KIND_RECT, 0.0, 1.0], clip: NO_CLIP, ..Instance::zeroed() };
    let shadow = |x: f32, y: f32, w: f32, h: f32, sigma: f32| Instance { rect: [x, y, w, h], fill: [0.0, 0.0, 0.0, 0.8], params: [0.0, KIND_SHADOW, sigma, 1.0], clip: NO_CLIP, ..Instance::zeroed() };
    let layer = |r: [f32; 4], clip: [f32; 4], opacity: f32| Instance::begin_layer(r, clip, LayerSpec { opacity, ..Default::default() });
    let covers = |rects: &[[u32; 4]], target: [u32; 4]| rects.iter().any(|r| r[0] <= target[0] && r[1] <= target[1] && r[2] >= target[2] && r[3] >= target[3]);
    let mut s = Scratch::default();

    // 1. Opacity change on a group whose shadow and overflowing child extend past its own box
    //    (all enclosed instances live in the common suffix after the changed marker).
    let box_r = [60.0, 60.0, 80.0, 30.0];
    let sh = shadow(60.0, 60.0, 80.0, 30.0, 10.0);
    let overflow = rect(220.0, 70.0, 20.0, 20.0);
    let old_opacity = [layer(box_r, NO_CLIP, 0.5), sh, rect(60.0, 60.0, 80.0, 30.0), overflow, Instance::end_layer()];
    let new_opacity = [layer(box_r, NO_CLIP, 0.6), sh, rect(60.0, 60.0, 80.0, 30.0), overflow, Instance::end_layer()];
    let sh_b = bounds(&sh, size).unwrap();
    let ov_b = bounds(&overflow, size).unwrap();
    match changed(&old_opacity, &new_opacity, size, &mut s) {
        Area::Rects(ref rs) => {
            assert!(covers(rs, sh_b), "damage {rs:?} missed shadow {sh_b:?}");
            assert!(covers(rs, ov_b), "damage {rs:?} missed overflowing child {ov_b:?}");
        }
        other => panic!("expected partial rects, got {other:?}"),
    }

    // 2. Group appearing and disappearing both cover the full scope (including shadow and overflow).
    let flat = [sh, rect(60.0, 60.0, 80.0, 30.0), overflow];
    for (label, a, b) in [("appear", &flat[..], &old_opacity[..]), ("disappear", &old_opacity[..], &flat[..])] {
        match changed(a, b, size, &mut s) {
            Area::Rects(ref rs) => {
                assert!(covers(rs, sh_b), "{label}: damage {rs:?} missed shadow {sh_b:?}");
                assert!(covers(rs, ov_b), "{label}: damage {rs:?} missed overflowing child {ov_b:?}");
            }
            other => panic!("{label}: expected partial rects, got {other:?}"),
        }
    }

    // 3. Nested groups: changing the outer opacity covers the inner group's shadow & overflow,
    //    while changing only the inner opacity stays tight and skips an unrelated outer sibling.
    let distant_outer = rect(340.0, 240.0, 20.0, 20.0);
    let inner_box = [150.0, 120.0, 30.0, 20.0];
    let inner_sh = shadow(150.0, 120.0, 30.0, 20.0, 8.0);
    let inner_sh_b = bounds(&inner_sh, size).unwrap();
    let make_nested = |outer_op: f32, inner_op: f32| vec![layer(box_r, NO_CLIP, outer_op), distant_outer, layer(inner_box, NO_CLIP, inner_op), inner_sh, rect(150.0, 120.0, 30.0, 20.0), Instance::end_layer(), Instance::end_layer()];
    match changed(&make_nested(0.5, 0.7), &make_nested(0.6, 0.7), size, &mut s) {
        Area::Rects(ref rs) => {
            assert!(covers(rs, bounds(&distant_outer, size).unwrap()), "outer change missed sibling: {rs:?}");
            assert!(covers(rs, inner_sh_b), "outer change missed nested shadow: {rs:?}");
        }
        other => panic!("outer nested change: expected rects, got {other:?}"),
    }
    match changed(&make_nested(0.5, 0.7), &make_nested(0.5, 0.8), size, &mut s) {
        Area::Rects(ref rs) => {
            assert!(covers(rs, inner_sh_b), "inner change missed its own shadow: {rs:?}");
            let dist_b = bounds(&distant_outer, size).unwrap();
            assert!(!covers(rs, dist_b), "inner change must not damage unrelated outer sibling: {rs:?}");
        }
        other => panic!("inner nested change: expected rects, got {other:?}"),
    }

    // 4. Unaffected group between two changed siblings stays untouched.
    let before_a = rect(10.0, 10.0, 10.0, 10.0);
    let before_b = rect(12.0, 10.0, 10.0, 10.0);
    let mid_group = [layer([180.0, 120.0, 40.0, 40.0], NO_CLIP, 0.5), shadow(180.0, 120.0, 40.0, 40.0, 12.0), Instance::end_layer()];
    let after_a = rect(360.0, 260.0, 10.0, 10.0);
    let after_b = rect(362.0, 260.0, 10.0, 10.0);
    let mut seq_a = vec![before_a];
    seq_a.extend_from_slice(&mid_group);
    seq_a.push(after_a);
    let mut seq_b = vec![before_b];
    seq_b.extend_from_slice(&mid_group);
    seq_b.push(after_b);
    match changed(&seq_a, &seq_b, size, &mut s) {
        Area::Rects(ref rs) => {
            let mid_b = bounds(&mid_group[1], size).unwrap();
            assert!(!covers(rs, mid_b), "unaffected group must not be damaged: {rs:?}");
        }
        other => panic!("unaffected group: expected rects, got {other:?}"),
    }

    // 5. Clipped group: an overflowing child outside the layer's clip does not inflate damage.
    let clip = [60.0, 60.0, 140.0, 90.0];
    let clipped_a = [layer(box_r, clip, 0.5), rect(60.0, 60.0, 80.0, 30.0), overflow, Instance::end_layer()];
    let clipped_b = [layer(box_r, clip, 0.6), rect(60.0, 60.0, 80.0, 30.0), overflow, Instance::end_layer()];
    match changed(&clipped_a, &clipped_b, size, &mut s) {
        Area::Rects(ref rs) => {
            assert!(!covers(rs, ov_b), "clipped layer must not expand damage to clipped-out child: {rs:?}");
        }
        other => panic!("clipped group: expected rects, got {other:?}"),
    }

    // 6. Duplicate identical layer markers where only the second disappears: the second's scope
    //    must still be covered even when the first appears earlier in the differing slice.
    let dup_layer = layer([20.0, 20.0, 20.0, 20.0], NO_CLIP, 0.5);
    let second_child = rect(260.0, 180.0, 24.0, 24.0);
    let dup_a = [before_a, dup_layer, rect(20.0, 20.0, 20.0, 20.0), Instance::end_layer(), dup_layer, second_child, Instance::end_layer()];
    let dup_b = [before_b, dup_layer, rect(20.0, 20.0, 20.0, 20.0), Instance::end_layer(), second_child];
    match changed(&dup_a, &dup_b, size, &mut s) {
        Area::Rects(ref rs) => {
            let sec_b = bounds(&second_child, size).unwrap();
            assert!(covers(rs, sec_b), "disappearing duplicate layer missed its child: {rs:?}");
        }
        other => panic!("duplicate layer markers: expected rects, got {other:?}"),
    }

    // 7. An unchanged instance crossing a layer end while another layer appears is still damaged.
    let moved = rect(300.0, 200.0, 20.0, 20.0);
    let cross_a = [layer(box_r, NO_CLIP, 0.5), rect(60.0, 60.0, 20.0, 20.0), Instance::end_layer(), moved];
    let cross_b = [
        layer(box_r, NO_CLIP, 0.5),
        rect(60.0, 60.0, 20.0, 20.0),
        moved,
        Instance::end_layer(),
        layer([10.0, 10.0, 20.0, 20.0], NO_CLIP, 0.3),
        rect(10.0, 10.0, 20.0, 20.0),
        Instance::end_layer(),
    ];
    match changed(&cross_a, &cross_b, size, &mut s) {
        Area::Rects(ref rs) => {
            let moved_b = bounds(&moved, size).unwrap();
            assert!(covers(rs, moved_b), "instance crossing layer end must be damaged: {rs:?}");
        }
        Area::All => {}
        other => panic!("cross-boundary move: unexpected {other:?}"),
    }

    // 8. An unclosed changed layer marker falls back safely to a whole redraw.
    let unclosed_a = [layer(box_r, NO_CLIP, 0.5), rect(60.0, 60.0, 80.0, 30.0)];
    let unclosed_b = [layer(box_r, NO_CLIP, 0.6), rect(60.0, 60.0, 80.0, 30.0)];
    assert_eq!(changed(&unclosed_a, &unclosed_b, size, &mut s), Area::All);
}

#[test]
fn whole_frames_env_escape_hatch_disables_window_and_overlay_damage() {
    use std::ffi::OsStr;

    assert!(parse_whole_frames(Some(OsStr::new("1"))));
    assert!(!parse_whole_frames(Some(OsStr::new("0"))));
    assert!(!parse_whole_frames(Some(OsStr::new(""))));
    assert!(!parse_whole_frames(None));
    for raw in ["1", "true", "TRUE", " on ", "yes", "Yes"] {
        assert_eq!(parse_web_whole_frames_str(raw), Some(true), "expected true for {raw:?}");
    }
    for raw in ["0", "false", "FALSE", " off ", "no", "No"] {
        assert_eq!(parse_web_whole_frames_str(raw), Some(false), "expected false for {raw:?}");
    }
    for raw in ["", "   ", "2", "maybe"] {
        assert_eq!(parse_web_whole_frames_str(raw), None, "expected None for {raw:?}");
    }
    assert!(!resolve_whole_frames(None, false));
    assert!(resolve_whole_frames(None, true));
    assert!(resolve_whole_frames(Some(true), false));
    assert!(!resolve_whole_frames(Some(false), true));

    let size = (200, 80);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let atlas = GlyphAtlas::default();
    let frame_a = [Instance { rect: [10.0, 10.0, 20.0, 20.0], fill: [1.0, 0.0, 0.0, 1.0], params: [0.0, KIND_RECT, 0.0, 1.0], clip: NO_CLIP, ..Instance::zeroed() }];
    let frame_b = [Instance { rect: [40.0, 10.0, 20.0, 20.0], fill: [0.0, 1.0, 0.0, 1.0], params: [0.0, KIND_RECT, 0.0, 1.0], clip: NO_CLIP, ..Instance::zeroed() }];

    // Window planner: baseline established, then whole_frames=true forces Plan::All and blocks loop patch.
    let mut damage = TrackedDamage::default();
    assert!(matches!(damage.plan_with(&frame_a, size, clear, 1, atlas, true, false), Plan::All(_)));
    assert!(matches!(damage.plan_with(&frame_b, size, clear, 1, atlas, true, false), Plan::Part { .. }));
    assert_eq!(damage.plan_with(&frame_a, size, clear, 1, atlas, true, true), Plan::All("whole frames"));
    assert_eq!(damage.can_patch_loop_with(&frame_b, &[0], size, clear, 1, atlas, true), Err("whole frames"));

    // Overlay present-only planner: whole_frames=true returns None and clears baseline.
    #[cfg(not(target_arch = "wasm32"))]
    {
        let input = PresentInput { size, swap: 1, fade_stops: [0.0; 2], atlas, instances_only: true };
        let mut present = PresentDamage::default();
        assert!(present.plan_and_commit_with(&frame_a, input, false).is_none());
        assert!(present.plan_and_commit_with(&frame_b, input, false).is_some());
        assert!(present.plan_and_commit_with(&frame_a, input, true).is_none());
        // After a whole_frames reset, the following normal frame also presents whole once to re-seed.
        assert!(present.plan_and_commit_with(&frame_b, input, false).is_none());
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn overlay_present_damage_trigger_requires_layer_and_extension() {
    assert!(overlay_present_damage_with(true, true, false).is_some());
    assert!(overlay_present_damage_with(false, true, false).is_none());
    assert!(overlay_present_damage_with(true, false, false).is_none());
    assert!(overlay_present_damage_with(false, false, false).is_none());
    assert!(overlay_present_damage_with(true, true, true).is_none());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn present_damage_tracks_incremental_changes_and_whole_fallbacks() {
    let size = (400, 40);
    let make_rect = |x: f32, y: f32, w: f32, h: f32, fill: [f32; 4]| Instance { rect: [x, y, w, h], fill, params: [0.0, KIND_RECT, 0.0, 1.0], clip: NO_CLIP, ..Instance::zeroed() };
    let bg = make_rect(0.0, 0.0, 400.0, 40.0, [0.1, 0.1, 0.1, 0.8]);
    let digit_1 = make_rect(200.0, 10.0, 12.0, 16.0, [1.0, 1.0, 1.0, 1.0]);
    let digit_2 = make_rect(200.0, 10.0, 12.0, 16.0, [0.9, 0.9, 0.9, 1.0]);
    let dot = make_rect(20.0, 14.0, 8.0, 8.0, [0.2, 0.9, 0.3, 1.0]);
    let base_input = PresentInput { size, swap: 1, fade_stops: [0.0, 0.0], atlas: GlyphAtlas::default(), instances_only: true };

    let mut planner = PresentDamage::default();
    let f1 = [bg, dot, digit_1];
    let f2 = [bg, dot, digit_2];

    // 1. First frame always presents whole.
    assert!(planner.plan_and_commit_with(&f1, base_input, false).is_none());

    // 2. Single changed clock digit produces a narrow present rect around the digit only.
    let rects = planner.plan_and_commit_with(&f2, base_input, false).expect("narrow present rects");
    assert_eq!(rects.len(), 1);
    assert!(contains(rects[0], [200, 10, 212, 26]), "digit rect not covered: {rects:?}");
    assert!(rects[0][2] - rects[0][0] < 40, "expected narrow rect, got {rects:?}");

    // 3. Unchanged frame presents 1x1 pixel sentinel (empty slice would damage whole surface).
    assert_eq!(planner.plan_and_commit_with(&f2, base_input, false), Some(vec![[0, 0, 1, 1]]));

    // 4. Non-instances-only frame (compositor, blur, prewarm, dirty image) presents whole AND
    //    forces the following frame to present whole too before partial presents resume.
    assert!(planner.plan_and_commit_with(&f1, PresentInput { instances_only: false, ..base_input }, false).is_none());
    assert!(planner.plan_and_commit_with(&f1, base_input, false).is_none());
    assert!(planner.plan_and_commit_with(&f2, base_input, false).is_some());

    // 5. New swap chain generation, size change, or scroll-fade stop change presents whole.
    assert!(planner.plan_and_commit_with(&f1, PresentInput { swap: 2, ..base_input }, false).is_none());
    let swap2 = PresentInput { swap: 2, ..base_input };
    assert!(planner.plan_and_commit_with(&f2, swap2, false).is_some());
    assert!(planner.plan_and_commit_with(&f1, PresentInput { size: (420, 40), ..swap2 }, false).is_none());
    assert!(planner.plan_and_commit_with(&f2, swap2, false).is_none());
    assert!(planner.plan_and_commit_with(&f1, PresentInput { fade_stops: [0.25, 0.75], ..swap2 }, false).is_none());

    // 6. Glyph atlas reset and refill force whole presents.
    let mut atlas = GlyphAtlas { resets: 1, rasterized: 5, dirty_rows: false, pending_fills: false };
    let at_input = PresentInput { atlas, ..swap2 };
    assert!(planner.plan_and_commit_with(&f1, at_input, false).is_none());
    assert!(planner.plan_and_commit_with(&f2, at_input, false).is_some());
    // Pending fill with unchanged rasterized count = atlas refill -> whole.
    atlas.pending_fills = true;
    assert!(planner.plan_and_commit_with(&f1, PresentInput { atlas, ..swap2 }, false).is_none());
    atlas.pending_fills = false;
    // Unchanged instances with dirty_rows -> whole.
    atlas.dirty_rows = true;
    assert!(planner.plan_and_commit_with(&f1, PresentInput { atlas, ..swap2 }, false).is_none());
    atlas.dirty_rows = false;
    // Atlas eviction/reset -> whole.
    atlas.resets = 2;
    assert!(planner.plan_and_commit_with(&f2, PresentInput { atlas, ..swap2 }, false).is_none());

    // 7. Local reorder bounds to its union; surface-spanning reorder, >60% area, and reset present whole.
    let re_input = PresentInput { atlas, ..swap2 };
    // Replacing `bg` (100% > 60%) presents whole and seeds `[dot, digit_1]`.
    assert!(planner.plan_and_commit_with(&[dot, digit_1], re_input, false).is_none());
    // Reordering two localized instances (24.5% of 400x40) bounds to their single union rect.
    assert_eq!(planner.plan_and_commit_with(&[digit_1, dot], re_input, false), Some(vec![[18, 8, 214, 28]]));
    // Reordering opposite corners (100% > 60%) presents whole.
    let left = make_rect(0.0, 0.0, 10.0, 10.0, [1.0; 4]);
    let right = make_rect(390.0, 30.0, 10.0, 10.0, [1.0; 4]);
    assert!(planner.plan_and_commit_with(&[left, right], re_input, false).is_some());
    assert!(planner.plan_and_commit_with(&[right, left], re_input, false).is_none());
    // Adding `bg` (100% > 60%) presents whole.
    assert!(planner.plan_and_commit_with(&[bg], re_input, false).is_none());
    // Small addition over `bg` stays partial.
    assert!(planner.plan_and_commit_with(&[bg, dot], re_input, false).is_some());
    // Explicit reset (hide / reconfigure / GPU loss) forces next frame whole.
    planner.reset();
    assert!(planner.plan_and_commit_with(&[bg, dot], re_input, false).is_none());

    // 8. Changed Layer group covers overflowing child; unclosed changed layer falls back to whole.
    let layer_a = Instance::begin_layer([10.0, 5.0, 20.0, 20.0], NO_CLIP, LayerSpec { opacity: 0.5, ..LayerSpec::default() });
    let layer_b = Instance::begin_layer([10.0, 5.0, 20.0, 20.0], NO_CLIP, LayerSpec { opacity: 0.9, ..LayerSpec::default() });
    let child = make_rect(80.0, 10.0, 20.0, 18.0, [0.4, 0.6, 1.0, 1.0]);
    assert!(planner.plan_and_commit_with(&[layer_a, child, Instance::end_layer()], re_input, false).is_none());
    let group_rects = planner
        .plan_and_commit_with(&[layer_b, child, Instance::end_layer()], re_input, false)
        .expect("changed group should produce bounded rects");
    assert!(
        group_rects.iter().any(|&r| contains(r, [80, 10, 100, 28])),
        "changed group scope must cover child: {group_rects:?}"
    );
    assert!(planner.plan_and_commit_with(&[layer_a, child], re_input, false).is_none());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn present_damage_rects_cover_all_differing_pixels_against_cpu_painter() {
    let size = (240u32, 44u32);
    let atlas = crate::text::Atlas::new();
    let images = crate::pixels::ImageAtlas::default();
    let make_rect = |x: f32, y: f32, w: f32, h: f32, fill: [f32; 4]| Instance { rect: [x, y, w, h], fill, params: [0.0, KIND_RECT, 0.0, 1.0], clip: NO_CLIP, ..Instance::zeroed() };
    let pill = make_rect(4.0, 4.0, 232.0, 36.0, [0.12, 0.14, 0.18, 0.85]);
    let dot_a = make_rect(18.0, 16.0, 12.0, 12.0, [0.2, 0.85, 0.4, 1.0]);
    let dot_b = make_rect(18.0, 16.0, 12.0, 12.0, [0.95, 0.3, 0.25, 1.0]);
    let group_child = make_rect(180.0, 10.0, 36.0, 24.0, [0.9, 0.9, 1.0, 1.0]);
    let frame_a = [pill, dot_a, Instance::begin_layer([180.0, 10.0, 36.0, 24.0], NO_CLIP, LayerSpec { opacity: 0.4, ..LayerSpec::default() }), group_child, Instance::end_layer()];
    let frame_b = [pill, dot_b, Instance::begin_layer([180.0, 10.0, 36.0, 24.0], NO_CLIP, LayerSpec { opacity: 0.95, ..LayerSpec::default() }), group_child, Instance::end_layer()];
    let input = PresentInput { size, swap: 1, fade_stops: [0.0, 0.0], atlas: GlyphAtlas::of(&atlas), instances_only: true };
    let mut planner = PresentDamage::default();
    assert!(planner.plan_and_commit_with(&frame_a, input, false).is_none());
    let rects = planner.plan_and_commit_with(&frame_b, input, false).expect("partial present rects");

    let mut px_a = vec![0u8; (size.0 * size.1 * 4) as usize];
    let mut px_b = vec![0u8; (size.0 * size.1 * 4) as usize];
    cpu_boot::paint(&cpu_boot::Scene::new(&frame_a, &atlas, &images, size, [0.0; 4]), &mut cpu_boot::Target::new(&mut px_a, size.0, size.1), 1).expect("paint a");
    cpu_boot::paint(&cpu_boot::Scene::new(&frame_b, &atlas, &images, size, [0.0; 4]), &mut cpu_boot::Target::new(&mut px_b, size.0, size.1), 1).expect("paint b");

    let mut diff_pixels = 0usize;
    for y in 0..size.1 as i32 {
        for x in 0..size.0 as i32 {
            let off = ((y as u32 * size.0 + x as u32) * 4) as usize;
            if px_a[off..off + 4] != px_b[off..off + 4] {
                diff_pixels += 1;
                assert!(
                    rects.iter().any(|r| x >= r[0] && x < r[2] && y >= r[1] && y < r[3]),
                    "differing pixel ({x}, {y}) fell outside present rects {rects:?}"
                );
            }
        }
    }
    assert!(diff_pixels > 0, "frames must actually differ in rendered pixels");
}

#[test]
fn overlay_card_layout_change_bounds_reorder_and_many_to_single_union_rect() {
    let size = (592u32, 1080u32);
    let rect = |x: f32, y: f32, w: f32, h: f32, fill: [f32; 4]| Instance { rect: [x, y, w, h], fill, params: [0.0, KIND_RECT, 0.0, 1.0], clip: NO_CLIP, ..Instance::zeroed() };
    let glyph = |x: f32, y: f32| Instance { rect: [x, y, 12.0, 16.0], fill: [1.0; 4], params: [0.0, KIND_GLYPH, 0.0, 1.0], clip: NO_CLIP, ..Instance::zeroed() };
    let header = rect(20.0, 8.0, 180.0, 24.0, [0.2, 0.2, 0.2, 0.9]);
    let footer = rect(20.0, 1044.0, 180.0, 24.0, [0.2, 0.2, 0.2, 0.9]);
    let row_a = rect(40.0, 90.0, 500.0, 32.0, [0.3, 0.3, 0.35, 1.0]);
    let row_b = rect(40.0, 140.0, 500.0, 32.0, [0.35, 0.35, 0.4, 1.0]);
    let row_new = rect(40.0, 190.0, 500.0, 32.0, [0.4, 0.45, 0.5, 1.0]);
    let card_old = rect(23.0, 60.0, 546.0, 560.0, [0.1, 0.1, 0.12, 0.95]);
    let card_new = rect(23.0, 60.0, 546.0, 608.0, [0.1, 0.1, 0.12, 0.95]);
    let layer_old = Instance::begin_layer([23.0, 60.0, 546.0, 560.0], NO_CLIP, LayerSpec { opacity: 0.95, ..Default::default() });
    let layer_new = Instance::begin_layer([23.0, 60.0, 546.0, 608.0], NO_CLIP, LayerSpec { opacity: 0.95, ..Default::default() });

    // Card growing by one row (~52% of 592x1080) with reordered middle items and a balanced Layer
    // whose matching LayerEnd lives in the common suffix -> single tight union rect; header/footer untouched.
    let frame_a = vec![header, layer_old, card_old, row_a, row_b, Instance::end_layer(), footer];
    let frame_b = vec![header, layer_new, card_new, row_b, row_new, row_a, Instance::end_layer(), footer];
    let mut damage = TrackedDamage::default();
    let atlas = GlyphAtlas::default();
    assert!(matches!(damage.plan_with(&frame_a, size, [0.0; 4], 1, atlas, true, false), Plan::All(_)));
    match damage.plan_with(&frame_b, size, [0.0; 4], 1, atlas, true, false) {
        Plan::Part { draw, present } => {
            assert_eq!(present, vec![[21, 58, 571, 670]]);
            assert_eq!(draw, vec![[21, 58, 550, 612]]);
            assert!(present[0][1] > 32 && present[0][3] < 1044, "outside chrome must stay untouched: {present:?}");
        }
        other => panic!("expected partial card union, got {other:?}"),
    }

    // > MANY glyph instances added inside the card still bound to the card union.
    let mut many_card = vec![header, card_new];
    for i in 0..=(MANY as u32) {
        let (col, row) = (i % 32, (i / 32) % 33);
        many_card.push(glyph(30.0 + col as f32 * 16.0, 70.0 + row as f32 * 16.0));
    }
    many_card.push(footer);
    let mut s = Scratch::default();
    assert_eq!(changed(&[header, card_old, footer], &many_card, size, &mut s), Area::Rects(vec![[21, 58, 571, 670]]));

    #[cfg(not(target_arch = "wasm32"))]
    {
        let input = PresentInput { size, swap: 1, fade_stops: [0.0; 2], atlas, instances_only: true };
        let mut planner = PresentDamage::default();
        assert!(planner.plan_and_commit_with(&frame_a, input, false).is_none());
        assert_eq!(planner.plan_and_commit_with(&frame_b, input, false), Some(vec![[21, 58, 571, 670]]));
        assert_eq!(planner.plan_and_commit_with(&many_card, input, false), Some(vec![[21, 58, 571, 670]]));

        // > MANY instances spanning > MOST of the surface (e.g. full scroll) fall back to whole.
        let scrolled: Vec<Instance> = (0..(MANY as u32 + 40))
            .map(|i| glyph(10.0 + (i % 32) as f32 * 18.0, 10.0 + (i / 32) as f32 * 32.0))
            .collect();
        assert!(planner.plan_and_commit_with(&scrolled, input, false).is_none());

        // Removing > MANY spanning instances bails directly to `middle_union` -> whole; reordering them also presents whole.
        let top_left = rect(10.0, 10.0, 20.0, 20.0, [1.0; 4]);
        let bot_right = rect(560.0, 1050.0, 20.0, 20.0, [1.0; 4]);
        assert!(planner.plan_and_commit_with(&[top_left, bot_right], input, false).is_none());
        assert!(planner.plan_and_commit_with(&[bot_right, top_left], input, false).is_none());
    }
}

#[test]
fn middle_union_falls_back_to_all_on_unsafe_layers_effects_and_nans() {
    let size = (400u32, 400u32);
    let rect = |x: f32, y: f32| Instance { rect: [x, y, 20.0, 20.0], fill: [1.0; 4], params: [0.0, KIND_RECT, 0.0, 1.0], clip: NO_CLIP, ..Instance::zeroed() };
    let layer = |clip: [f32; 4], spec: LayerSpec| Instance::begin_layer([10.0, 10.0, 60.0, 60.0], clip, spec);
    let a = rect(10.0, 10.0);
    let b = rect(40.0, 10.0);
    let mut s = Scratch::default();

    // Closing a prefix layer inside a reordered slice -> Area::All.
    let p_layer = layer(NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() });
    assert_eq!(changed(&[p_layer, a, Instance::end_layer(), b], &[p_layer, b, Instance::end_layer(), a], size, &mut s), Area::All);

    // Mismatched suffix layer tail (old opens a layer that steals a LayerEnd from suffix) -> Area::All.
    let inner = layer(NO_CLIP, LayerSpec { opacity: 0.8, ..Default::default() });
    let suffix = rect(300.0, 300.0);
    let old_mis = [p_layer, inner, a, b, Instance::end_layer(), suffix, Instance::end_layer()];
    let new_mis = [p_layer, b, a, Instance::end_layer(), suffix, Instance::end_layer()];
    assert_eq!(changed(&old_mis, &new_mis, size, &mut s), Area::All);

    // Unclosed layer inside a > MANY insertion -> Area::All.
    let mut many_unclosed = vec![inner];
    many_unclosed.extend((0..270u32).map(|i| rect(10.0 + (i % 10) as f32 * 4.0, 10.0 + (i / 10) as f32 * 2.0)));
    assert_eq!(changed(&[a], &many_unclosed, size, &mut s), Area::All);

    // Non-pointwise layers (blur, rotation, custom element shader) in middle or open in prefix -> Area::All.
    let blurred = layer(NO_CLIP, LayerSpec { blur: 4.0, ..Default::default() });
    let turned = layer(NO_CLIP, LayerSpec::default()).turned(0.5, [40.0, 40.0]);
    let mut shaded = layer(NO_CLIP, LayerSpec::default());
    shaded.params[3] = crate::render::LAYER_SHADER_PARAM;
    for unsafe_l in [blurred, turned, shaded] {
        assert_eq!(changed(&[unsafe_l, a, b, Instance::end_layer()], &[unsafe_l, b, a, Instance::end_layer()], size, &mut s), Area::All);
        assert_eq!(changed(&[a, unsafe_l, b, Instance::end_layer()], &[unsafe_l, b, Instance::end_layer(), a], size, &mut s), Area::All);
    }

    // BackdropBlur, Effect, and NaN rect/clip inside a reordered slice -> Area::All.
    let blur_inst = Instance { params: [8.0, KIND_BACKDROP_BLUR, 0.0, 1.0], ..a };
    let fx_inst = Instance { params: [0.0, KIND_EFFECT, 4.0, 1.0], ..a };
    let nan_rect = Instance { rect: [f32::NAN, 10.0, 20.0, 20.0], ..a };
    let nan_clip = Instance { clip: [0.0, f32::NAN, 100.0, 100.0], ..a };
    for bad in [blur_inst, fx_inst, nan_rect, nan_clip] {
        assert_eq!(changed(&[bad, b], &[b, bad], size, &mut s), Area::All);
    }

    // Clipped balanced layer whose LayerEnd is in the suffix clips out an overflowing suffix child.
    let clip = [10.0, 10.0, 80.0, 80.0];
    let cl_a = layer(clip, LayerSpec { opacity: 0.5, ..Default::default() });
    let cl_b = layer(clip, LayerSpec { opacity: 0.7, ..Default::default() });
    let inside_suf = rect(55.0, 55.0);
    let overflow_suf = rect(320.0, 320.0);
    assert_eq!(
        changed(
            &[cl_a, a, b, inside_suf, overflow_suf, Instance::end_layer()],
            &[cl_b, b, a, inside_suf, overflow_suf, Instance::end_layer()],
            size,
            &mut s,
        ),
        Area::Rects(vec![[9, 9, 77, 77]]),
    );
}

#[test]
fn over_256_changed_rects_in_separate_panes_cluster_instead_of_collapsing() {
    let size = (1200u32, 800u32);
    let mk = |x: f32, y: f32, c: f32| Instance {
        rect: [x, y, 8.0, 8.0], fill: [c, 1.0, 1.0, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0], clip: NO_CLIP, ..Instance::zeroed()
    };
    let build = |c: f32| -> Vec<Instance> {
        let mut v = Vec::with_capacity(180);
        for i in 0..60u32 {
            let (col, row) = ((i % 6) as f32 * 10.0, (i / 6) as f32 * 10.0);
            v.push(mk(10.0 + col, 10.0 + row, c));
            v.push(mk(1120.0 + col, 10.0 + row, c));
            v.push(mk(300.0 + (i % 30) as f32 * 10.0, 760.0 + (i / 30) as f32 * 10.0, c));
        }
        v
    };
    let (old, new) = (build(0.2), build(0.8)); // 180 removed + 180 added = 360 > 256 rects.
    let mut s = Scratch::default();
    let Area::Rects(rects) = changed(&old, &new, size, &mut s) else { panic!("expected Area::Rects") };
    assert_eq!(rects.len(), 3, "three distant panes must cluster into 3 tight rects: {rects:?}");
    let sum: u64 = rects.iter().map(|&r| area_u64(r)).sum();
    assert!((sum as f32) < 0.1 * (1200.0 * 800.0), "clustered area must stay well below MOST: {sum}");
    let (out, _, _) = classify_changed(&old, &new, size, GlyphAtlas::default(), 0, &mut s);
    assert!(matches!(out, Area::Rects(r) if r.len() == 3), "must not collapse to Area::All");
    let full = |c: f32| (0..480u32).map(|i| mk((i % 24) as f32 * 50.0, (i / 24) as f32 * 40.0, c)).collect::<Vec<_>>();
    let (all, why, _) = classify_changed(&full(0.2), &full(0.8), size, GlyphAtlas::default(), 0, &mut s);
    assert_eq!((all, why), (Area::All, "most of it changed"));
}

#[test]
fn low_uma_partial_damage_cap_preserves_82_percent_main_pane_and_caps_over_88_percent() {
    use rune_render_core::damaged::RetainedDamagePolicy;
    assert_eq!(most_pct_for_policy(RetainedDamagePolicy::LowFillRateUma), LOW_UMA_MOST_PCT);
    for other in [RetainedDamagePolicy::Standard, RetainedDamagePolicy::Disabled, RetainedDamagePolicy::AppleTbdr, RetainedDamagePolicy::MobileTbdr] {
        assert_eq!(most_pct_for_policy(other), MOST_PCT);
    }
    let (size, clear, atlas) = ((1000u32, 1000u32), [0.1, 0.1, 0.1, 1.0], GlyphAtlas::default());
    let rect = |x: f32, y: f32, w: f32, h: f32, fill: [f32; 4]| Instance { rect: [x, y, w, h], fill, params: [0.0, KIND_RECT, 0.0, 1.0], clip: NO_CLIP, ..Instance::zeroed() };
    let glyph = |x: f32, y: f32, fill: [f32; 4]| Instance { rect: [x, y, 18.0, 26.0], fill, params: [0.0, KIND_GLYPH, 0.0, 1.0], clip: NO_CLIP, ..Instance::zeroed() };
    let sidebar = rect(0.0, 0.0, 178.0, 1000.0, [0.1, 0.1, 0.1, 1.0]);
    let plan_full = |prev: &[Instance], next: &[Instance], sz: (u32, u32), imgs: &[DirtyAtlasRect], surfs: &[[u32; 4]], pct: u32| -> InlinePlan {
        let mut dmg = Damage::default();
        let _ = dmg.plan_with_images_surfaces_scroll_hint_and_most_inline(None, prev, sz, clear, 1, atlas, [0.0; 2], true, &[], &[], 0, false, false, pct);
        dmg.plan_with_images_surfaces_scroll_hint_and_most_inline(Some(prev), next, sz, clear, 1, atlas, [0.0; 2], true, imgs, surfs, 0, false, false, pct).plan
    };
    let assert_part_main_pane = |plan: InlinePlan, label: &str| match plan {
        InlinePlan::Part { draw, present } => {
            assert_eq!(present.as_slice(), &[[180, 0, 1000, 1000]], "{label}: unexpected present {present:?}");
            assert_eq!(draw.as_slice(), &[[180, 0, 820, 1000]], "{label}: unexpected draw {draw:?}");
        }
        other => panic!("{label}: expected InlinePlan::Part, got {other:?}"),
    };

    // 1. 82% main-pane diff (<= 1,024 instances) plus dirty image & native-surface merges stay Part on LOW_UMA_MOST_PCT.
    let img = Instance { rect: [200.0, 20.0, 64.0, 64.0], uv: [0.0, 0.0, 64.0, 64.0], params: [0.0, KIND_IMAGE, 0.0, 1.0], clip: NO_CLIP, ..Instance::zeroed() };
    let dirty_img = [DirtyAtlasRect { page: 0, rect: [0, 0, 64, 64], slot: [0, 0, 64, 64] }];
    let small_a = [sidebar, img, rect(182.0, 2.0, 816.0, 996.0, [0.2, 0.2, 0.2, 1.0])];
    let small_b = [sidebar, img, rect(182.0, 2.0, 816.0, 996.0, [0.3, 0.3, 0.3, 1.0])];
    assert_part_main_pane(plan_full(&small_a, &small_b, size, &[], &[], LOW_UMA_MOST_PCT), "82% <= MANY low-uma");
    assert_part_main_pane(plan_full(&small_a, &small_b, size, &dirty_img, &[[180, 0, 240, 60]], LOW_UMA_MOST_PCT), "82% + image/surface merge low-uma");
    assert_eq!(plan_full(&small_a, &small_b, size, &[], &[], MOST_PCT), InlinePlan::All("most of it changed"));

    // 2. Same-length fast-path clustering (> 256 changed rects, 62.9% disjoint tiles whose single union is 96.2% > 88%):
    //    must thread most_pct into cluster_many_inline so LOW_UMA_MOST_PCT stays Part (~71.2%) instead of collapsing at 60%.
    let tiles = |c: f32| -> Vec<Instance> {
        let mut v = Vec::with_capacity(56 * 3);
        for col in [0u32, 1, 2, 4, 5, 6, 7] {
            for row in 0..8u32 {
                let (x0, y0) = (col as f32 * 125.0 + 9.0, row as f32 * 125.0 + 9.0);
                for k in 0..3u32 {
                    let h = if k == 2 { 32.0 } else { 31.0 };
                    v.push(rect(x0 + 2.0, y0 + k as f32 * 35.0 + 2.0, 102.0, h, [c, 0.4, 0.5, 1.0]));
                }
            }
        }
        v
    };
    let (tiles_a, tiles_b) = (tiles(0.2), tiles(0.8)); // 168 diffs -> 336 > 256 rects on same-len fast path.
    assert!(matches!(plan_full(&tiles_a, &tiles_b, size, &[], &[], LOW_UMA_MOST_PCT), InlinePlan::Part { .. }));
    assert_eq!(plan_full(&tiles_a, &tiles_b, size, &[], &[], MOST_PCT), InlinePlan::All("most of it changed"));

    // 3. 82% main-pane diff (> 1,024 glyph instances, equal-len and unequal-len): Part on LOW_UMA_MOST_PCT, All at MOST_PCT.
    let glyph_grid = |x0: f32, cols: u32, c: f32| -> Vec<Instance> {
        let mut v = Vec::with_capacity(1 + (cols * 28) as usize);
        v.push(sidebar);
        for row in 0..28u32 { for col in 0..cols { v.push(glyph(x0 + col as f32 * 20.0, 1.0 + row as f32 * 36.0, [c; 4])); } }
        v
    };
    let (many_a, many_b) = (glyph_grid(181.0, 41, 0.2), glyph_grid(181.0, 41, 0.8)); // 1,148 > MANY glyphs.
    assert!(many_a.len() - 1 > MANY);
    assert_part_main_pane(plan_full(&many_a, &many_b, size, &[], &[], LOW_UMA_MOST_PCT), "82% > MANY same-len low-uma");
    assert_part_main_pane(plan_full(&[sidebar], &many_b, size, &[], &[], LOW_UMA_MOST_PCT), "82% > MANY add low-uma");
    assert_eq!(plan_full(&many_a, &many_b, size, &[], &[], MOST_PCT), InlinePlan::All("many changed"));
    assert_eq!(plan_full(&[sidebar], &many_b, size, &[], &[], MOST_PCT), InlinePlan::All("many changed"));

    // 4. Exact u128 1-pixel boundary on 5000x4000 (20,000,000 px; 88% == 17,600,000 px where f32 rounds 17,600,001 down)
    //    plus > 88% (92%) > MANY glyph grid.
    let big = (5000u32, 4000u32);
    assert!(!exceeds_most_pct(17_600_000, big, LOW_UMA_MOST_PCT) && exceeds_most_pct(17_600_001, big, LOW_UMA_MOST_PCT));
    let exact_a = [rect(2.0, 2.0, 4396.0, 3996.0, [0.2; 4])]; // [0,0,4400,4000] == 17,600,000 px == 88.000000%
    let exact_b = [rect(2.0, 2.0, 4396.0, 3996.0, [0.8; 4])];
    assert!(matches!(plan_full(&exact_a, &exact_b, big, &[], &[], LOW_UMA_MOST_PCT), InlinePlan::Part { .. }));
    let over1_a = [rect(2.0, 2.0, 4394.0, 3996.0, [0.2; 4]), rect(4452.0, 2.0, 377.0, 17.0, [0.2; 4])]; // 4398*4000 + 381*21 == 17,600,001 px
    let over1_b = [rect(2.0, 2.0, 4394.0, 3996.0, [0.8; 4]), rect(4452.0, 2.0, 377.0, 17.0, [0.8; 4])];
    assert_eq!(plan_full(&over1_a, &over1_b, big, &[], &[], LOW_UMA_MOST_PCT), InlinePlan::All("most of it changed"));
    let (many_full_a, many_full_b) = (glyph_grid(41.0, 46, 0.2), glyph_grid(41.0, 46, 0.8)); // 1,288 > MANY, 92%.
    assert_eq!(plan_full(&many_full_a, &many_full_b, size, &[], &[], LOW_UMA_MOST_PCT), InlinePlan::All("many changed"));
}
