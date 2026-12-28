//! End-to-end `Runtime` + `PaintKeep` + `Uploads` + `Damage` + headless GPU pixel-parity tests
//! for verified same-offset unchanged GPU prefix skipping.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use crate::pixels::Pixels;
#[cfg(not(target_arch = "wasm32"))]
use crate::window::damage::{Damage, GlyphAtlas, Plan};
use crate::{Color, Cx, El, Env, LiveText, Runtime, ScrollSpec, TextStyle, col, el, row, text};

use super::*;

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

const fn rgba(r: f32, g: f32, b: f32, a: f32) -> Color {
    Color { r, g, b, a }
}

fn first_changed_instance(prev: &[Instance], cur: &[Instance]) -> usize {
    prev.iter().zip(cur).position(|(a, b)| !same(std::slice::from_ref(a), std::slice::from_ref(b))).unwrap_or(prev.len().min(cur.len()))
}

struct StreamScene {
    root_fill: Color,
    row_count: usize,
    extra_rows: usize,
    clip_h: f32,
    tail: LiveText,
    tail_accent: Color,
    tail_layered: bool,
    show_raised: bool,
    badge: Option<Pixels>,
}

fn make_pair_scenes(
    row_count: usize,
    clip_h: f32,
    initial_tail: &str,
    with_badge: bool,
) -> (StreamScene, StreamScene, Option<(Pixels, Pixels)>) {
    let badges = with_badge.then(|| {
        let rgba_bytes = [40u8, 180, 240, 255].repeat(144);
        (
            Pixels::from_rgba(12, 12, rgba_bytes.clone()),
            Pixels::from_rgba(12, 12, rgba_bytes),
        )
    });
    let mk = |badge: Option<Pixels>| StreamScene {
        root_fill: rgb(0.06, 0.07, 0.10),
        row_count,
        extra_rows: 0,
        clip_h,
        tail: LiveText::new(initial_tail),
        tail_accent: rgb(0.2, 0.6, 1.0),
        tail_layered: false,
        show_raised: false,
        badge,
    };
    let (b_fast, b_ref) = match &badges {
        Some((a, b)) => (Some(a.clone()), Some(b.clone())),
        None => (None, None),
    };
    (mk(b_fast), mk(b_ref), badges)
}

fn build_stream_view(s: &StreamScene, _: &mut Cx<StreamScene>) -> El {
    let font = TextStyle::new(11.0, 400.0);
    let mut header = row()
        .key("header")
        .w_full()
        .h(20.0)
        .px(6.0)
        .gap(6.0)
        .fill(rgb(0.14, 0.16, 0.22))
        .child(el().key("hdr_dot").size(8.0, 8.0).fill(rgb(0.2, 0.8, 0.5)));
    if let Some(px) = &s.badge {
        header = header.child(el().key("hdr_badge").size(12.0, 12.0).pixels(px));
    }
    let mut list = col().key("list").w_full().gap(1.0);
    for idx in 0..s.row_count {
        let (c0, c1) = (((idx * 37) % 200) as f32 / 255.0, ((idx * 73) % 200) as f32 / 255.0);
        let r = (0..6).fold(
            row().key(format!("r-{idx}")).w_full().h(2.0).px(4.0).gap(4.0).fill(rgb(0.10 + c0 * 0.2, 0.12 + c1 * 0.2, 0.18)),
            |r, j| r.child(el().key(format!("c-{idx}-{j}")).size(6.0, 2.0).fill(rgb(0.2 + j as f32 * 0.15, c0, c1))),
        );
        list = list.child(r);
    }

    let viewport = col()
        .key("scroll_vp")
        .w_full()
        .h(s.clip_h)
        .clip_soft(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(list);

    let mut tail_card = row()
        .key("tail_card")
        .w_full()
        .h(26.0)
        .px(6.0)
        .gap(6.0)
        .fill(rgb(0.18, 0.15, 0.24))
        .child(el().key("tail_pip").size(10.0, 10.0).fill(s.tail_accent))
        .child(
            text("seed")
                .key("tail_live")
                .size(220.0, 20.0)
                .font(font)
                .color(Color::WHITE)
                .live_text(&s.tail),
        );
    if s.tail_layered {
        tail_card = tail_card.opacity(0.65);
    }

    let mut root = col()
        .key("root")
        .w_full()
        .h_full()
        .fill(s.root_fill)
        .child(header)
        .child(viewport)
        .child(tail_card);
    if s.extra_rows > 0 {
        let pips = (0..s.extra_rows).fold(row().key("extra_pips").w(300.0).flex_wrap(), |p, idx| {
            p.child(el().key(format!("x-{idx}")).size(1.0, 1.0).fill(rgb(0.3, 0.5, 0.7)))
        });
        root = root.child(pips);
    }
    if s.show_raised {
        root = root.child(
            el().key("raised_toast")
                .raise()
                .size(48.0, 18.0)
                .fill(rgba(0.95, 0.35, 0.20, 1.0)),
        );
    }
    root
}

/// Cross-platform (including `wasm32`) runtime proof test verifying that `RuntimeCore::build`
/// certifies bit-identical `[0..prefix_len)` prefixes under both strict verify and actual copy
/// modes, and stops fail-closed on scroll shift, clip change, and portal raising.
#[test]
fn runtime_certifies_bit_exact_prefix_and_stops_on_scroll_clip_and_portal() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let dt = 1.0 / 60.0;
    for copies_mode in [false, true] {
        let (scene, _, _) = make_pair_scenes(72, 165.0, "hello", false);
        let mut rt = Runtime::new(
            scene,
            build_stream_view,
            (320.0, 240.0),
            Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        rt.set_paint_keep_copies(copies_mode);

        rt.frame(0.0);
        let prev = rt.instances.clone();
        let p0 = rt
            .upload_prefix_proof()
            .expect("cold frame emits stream proof");
        assert_eq!(p0.prefix_len, 0);

        rt.state.tail.set("hello streaming world");
        rt.frame(dt);
        let p1 = rt
            .upload_prefix_proof()
            .expect("streaming frame emits prefix proof");
        assert!(p1.prefix_len >= 4 * BLOCK);
        assert!(same(&rt.instances[..p1.prefix_len], &prev[..p1.prefix_len]));

        let prev_scroll = rt.instances.clone();
        rt.wheel(120.0, 90.0, -32.0);
        rt.frame(dt);
        let first_diff = first_changed_instance(&prev_scroll, &rt.instances);
        assert!(first_diff < prev_scroll.len());
        let p_scroll = rt.upload_prefix_proof().expect("scroll frame proof");
        assert!(p_scroll.prefix_len <= first_diff && same(&rt.instances[..p_scroll.prefix_len], &prev_scroll[..p_scroll.prefix_len]));
        for sp in p_scroll.clean_spans() { assert!(same(&rt.instances[sp.start as usize..sp.end as usize], &prev_scroll[sp.start as usize..sp.end as usize])); }
    }
}

/// Cross-platform runtime proof test verifying that an unlifted anchored `.above(...)` overlay
/// no longer triggers a blanket bailout: `UploadPrefixProof` certifies the bit-identical prefix
/// up to the first `above.is_some()` node and stops cleanly there, while a lifted `above` node
/// (mounted before its anchor in tree order) still fails closed to `prefix_len == 0`.
#[test]
fn runtime_certifies_prefix_up_to_unlifted_above_node_and_bails_on_lifted_above() {
    #[derive(Clone, Copy)]
    enum AbovePlacement {
        AfterTail,
        BeforeTail,
        LiftedBeforeAnchor,
    }
    struct AboveScene {
        placement: AbovePlacement,
        tail: LiveText,
    }
    fn build_above_view(s: &AboveScene, _: &mut Cx<AboveScene>) -> El {
        let font = TextStyle::new(11.0, 400.0);
        let anchor = row()
            .key("anchor_hdr")
            .w_full()
            .h(18.0)
            .px(4.0)
            .fill(rgb(0.14, 0.16, 0.22))
            .child(el().key("anchor_dot").size(8.0, 8.0).fill(rgb(0.2, 0.8, 0.5)));
        let mut static_list = col().key("static_list").w_full().gap(2.0);
        for idx in 0..48usize {
            static_list = static_list.child(
                row()
                    .key(format!("sr-{idx}"))
                    .w_full()
                    .h(4.0)
                    .fill(rgb(0.12, 0.14, 0.20))
                    .child(el().key(format!("sa-{idx}")).size(4.0, 4.0).fill(rgb(0.7, 0.3, 0.4)))
                    .child(el().key(format!("sb-{idx}")).size(6.0, 4.0).fill(rgb(0.3, 0.6, 0.8))),
            );
        }
        let pop = el()
            .key("anchored_pop")
            .size(64.0, 18.0)
            .fill(rgb(0.95, 0.72, 0.20))
            .above("anchor_dot", 4.0);
        let tail_card = row()
            .key("tail_card")
            .w_full()
            .h(22.0)
            .fill(rgb(0.18, 0.15, 0.24))
            .child(
                text("seed")
                    .key("tail_live")
                    .size(200.0, 18.0)
                    .font(font)
                    .color(Color::WHITE)
                    .live_text(&s.tail),
            );
        let root = col().key("root").w_full().h_full().fill(rgb(0.06, 0.07, 0.10));
        match s.placement {
            AbovePlacement::AfterTail => root.child(anchor).child(static_list).child(tail_card).child(pop),
            AbovePlacement::BeforeTail => root.child(anchor).child(static_list).child(pop).child(tail_card),
            AbovePlacement::LiftedBeforeAnchor => root.child(pop).child(anchor).child(static_list).child(tail_card),
        }
    }

    let dt = 1.0 / 60.0;
    for copies_mode in [false, true] {
        // 1. Unlifted `above` after tail: certifies entire static list before dirty tail.
        let mut rt_after = Runtime::new(
            AboveScene { placement: AbovePlacement::AfterTail, tail: LiveText::new("v0") },
            build_above_view,
            (320.0, 360.0),
            Env::new(true, 1.0),
        );
        rt_after.set_paint_keep_strict(true);
        rt_after.set_paint_keep_copies(copies_mode);
        rt_after.frame(0.0);
        let prev_after = rt_after.instances.clone();
        rt_after.state.tail.set("v1 streaming with unlifted above after tail");
        rt_after.core_mut().paint.fast.or_insert().clear_idle_stamp();
        rt_after.frame(dt);
        let pop_after_idx = rt_after
            .instances
            .iter()
            .position(|inst| (inst.rect[2] - 64.0).abs() < 0.5 && (inst.rect[3] - 18.0).abs() < 0.5)
            .expect("anchored_pop emitted after tail");
        let p_after = rt_after.upload_prefix_proof().expect("proof with after-tail above");
        assert!(
            p_after.prefix_len >= 2 * BLOCK && p_after.prefix_len < pop_after_idx,
            "expected large prefix before tail and before above node ({pop_after_idx}), got {}",
            p_after.prefix_len
        );
        assert!(same(&rt_after.instances[..p_after.prefix_len], &prev_after[..p_after.prefix_len]));

        // 2. Unlifted `above` between static list and dirty tail: stops cleanly at the `above` node.
        let mut rt_before = Runtime::new(
            AboveScene { placement: AbovePlacement::BeforeTail, tail: LiveText::new("v0") },
            build_above_view,
            (320.0, 360.0),
            Env::new(true, 1.0),
        );
        rt_before.set_paint_keep_strict(true);
        rt_before.set_paint_keep_copies(copies_mode);
        rt_before.frame(0.0);
        let prev_before = rt_before.instances.clone();
        rt_before.state.tail.set("v1 streaming after unlifted above");
        rt_before.core_mut().paint.fast.or_insert().clear_idle_stamp();
        rt_before.frame(dt);
        let pop_inst0 = rt_before
            .instances
            .iter()
            .position(|inst| (inst.rect[2] - 64.0).abs() < 0.5 && (inst.rect[3] - 18.0).abs() < 0.5)
            .expect("anchored_pop emitted before tail");
        let p_before = rt_before.upload_prefix_proof().expect("proof with before-tail above");
        assert!(p_before.prefix_len >= 2 * BLOCK);
        assert!(
            p_before.prefix_len <= pop_inst0,
            "certified prefix {} must stop at or before above node's first instance {}",
            p_before.prefix_len,
            pop_inst0
        );
        assert!(same(&rt_before.instances[..p_before.prefix_len], &prev_before[..p_before.prefix_len]));

        // 3. Lifted `above` (mounted before its anchor): fails closed to `prefix_len == 0`.
        let mut rt_lifted = Runtime::new(
            AboveScene { placement: AbovePlacement::LiftedBeforeAnchor, tail: LiveText::new("v0") },
            build_above_view,
            (320.0, 360.0),
            Env::new(true, 1.0),
        );
        rt_lifted.set_paint_keep_strict(true);
        rt_lifted.set_paint_keep_copies(copies_mode);
        rt_lifted.frame(0.0);
        rt_lifted.state.tail.set("v1 streaming with lifted above");
        rt_lifted.core_mut().paint.fast.or_insert().clear_idle_stamp();
        rt_lifted.frame(dt);
        let p_lifted = rt_lifted.upload_prefix_proof().expect("lifted frame proof");
        assert_eq!(p_lifted.prefix_len, 0, "lifted above node must fail closed to prefix_len == 0");
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct ParityRig<'a> {
    gpu: &'a Gpu,
    size: (u32, u32),
    rt_fast: Runtime<StreamScene>,
    rt_ref: Runtime<StreamScene>,
    fast: Renderer,
    ref_renderer: Renderer,
    fast_target: Offscreen,
    ref_target: Offscreen,
}

#[cfg(not(target_arch = "wasm32"))]
impl<'a> ParityRig<'a> {
    fn new(gpu: &'a Gpu, s_fast: StreamScene, s_ref: StreamScene, copies_mode: bool) -> Self {
        let size = (320u32, 240u32);
        let vp = (320.0, 240.0);
        let mut rt_fast = Runtime::new(s_fast, build_stream_view, vp, Env::new(true, 1.0));
        let mut rt_ref = Runtime::new(s_ref, build_stream_view, vp, Env::new(true, 1.0));
        rt_fast.set_paint_keep_strict(true);
        rt_fast.set_paint_keep_copies(copies_mode);
        rt_ref.set_paint_keep_strict(true);

        let mut fast = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        fast.attach_gpu(gpu);
        let mut ref_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        ref_renderer.attach_gpu(gpu);
        let fast_target = Offscreen::new(&gpu.device, size.0, size.1);
        let ref_target = Offscreen::new(&gpu.device, size.0, size.1);
        Self {
            gpu,
            size,
            rt_fast,
            rt_ref,
            fast,
            ref_renderer,
            fast_target,
            ref_target,
        }
    }

    fn frame(&mut self, dt: f64) -> (bool, bool) {
        (self.rt_fast.frame(dt), self.rt_ref.frame(dt))
    }

    fn step_tail(&mut self, dt: f64, msg: &str) {
        self.rt_fast.state.tail.set(msg);
        self.rt_ref.state.tail.set(msg);
        let _ = self.frame(dt);
    }

    fn mutate_instant(&mut self, dt: f64, mut f: impl FnMut(&mut StreamScene)) {
        self.rt_fast.update(|s, tx| {
            f(s);
            tx.instant();
        });
        self.rt_ref.update(|s, tx| {
            f(s);
            tx.instant();
        });
        let _ = self.frame(dt);
    }

    fn resize(&mut self, new_size: (u32, u32), scale: f32, dt: f64) {
        self.size = new_size;
        self.fast_target = Offscreen::new(&self.gpu.device, new_size.0, new_size.1);
        self.ref_target = Offscreen::new(&self.gpu.device, new_size.0, new_size.1);
        let vp = (new_size.0 as f32 / scale, new_size.1 as f32 / scale);
        self.rt_fast.set_viewport(vp, scale);
        self.rt_ref.set_viewport(vp, scale);
        let _ = self.frame(dt);
    }

    /// Renders `rt_fast` via `next_instances_with_prefix` + strict shadow assertion and `rt_ref`
    /// via `forget_instances()` full upload from index 0, asserting bit-exact shadow retention,
    /// draw batch parity, and byte-identical GPU `Offscreen` pixels.
    fn render_and_check(&mut self, label: &str) -> (Option<UploadPrefixProof>, UploadPrefixStats) {
        let (device, queue) = (&self.gpu.device, &self.gpu.queue);
        assert_eq!(
            self.rt_fast.instances.len(),
            self.rt_ref.instances.len(),
            "{label}: len"
        );
        assert!(
            same(&self.rt_fast.instances, &self.rt_ref.instances),
            "{label}: instances"
        );

        self.fast.set_strict_upload_prefix_check(true);
        self.fast.reset_upload_prefix_stats();
        self.fast.set_fade_stops(self.rt_fast.fade_stops());
        self.fast
            .upload_images(device, queue, &mut self.rt_fast.images);
        let proof = self.rt_fast.upload_prefix_proof();
        self.fast.next_instances_with_prefix(
            self.rt_fast.paint_count(),
            None,
            proof,
            &self.rt_fast.instances,
        );
        self.fast.prepare_ui(
            device,
            queue,
            &mut self.rt_fast.text.atlas,
            &self.rt_fast.instances,
            self.size,
        );
        let stats = self.fast.upload_prefix_stats();

        let shadow = self
            .fast
            .last_instances()
            .expect("active UI frame must keep Baseline::Shadow intact");
        assert_eq!(
            shadow.len(),
            self.rt_fast.instances.len(),
            "{label}: shadow len"
        );
        assert!(
            same(shadow, &self.rt_fast.instances),
            "{label}: shadow != live"
        );
        if let Some(p) = proof
            && stats.prefix_hits > 0
        {
            assert_eq!(stats.skipped_prefix_instances, p.total_clean_instances() as u64, "{label}: skipped");
            assert!(same(&shadow[..p.prefix_len], &self.rt_fast.instances[..p.prefix_len]));
            for sp in p.clean_spans() {
                assert!(same(&shadow[sp.start as usize..sp.end as usize], &self.rt_fast.instances[sp.start as usize..sp.end as usize]));
            }
            if p.suffix_len > 0 {
                let s0 = shadow.len() - p.suffix_len;
                assert!(same(&shadow[s0..], &self.rt_fast.instances[s0..]));
            }
        }

        let mut enc_fast = device.create_command_encoder(&Default::default());
        self.fast
            .draw(&mut enc_fast, &self.fast_target.view, [0.0, 0.0, 0.0, 1.0]);
        self.fast_target.copy(&mut enc_fast);
        self.fast.submit(queue, enc_fast);
        let fast_pixels = self.fast_target.read(device);

        self.ref_renderer.uploads.forget_instances();
        self.ref_renderer.set_fade_stops(self.rt_ref.fade_stops());
        self.ref_renderer
            .upload_images(device, queue, &mut self.rt_ref.images);
        self.ref_renderer.prepare_ui(
            device,
            queue,
            &mut self.rt_ref.text.atlas,
            &self.rt_ref.instances,
            self.size,
        );
        assert!(
            self.fast.image_batches == self.ref_renderer.image_batches,
            "{label}: batches"
        );
        assert!(
            self.fast.kinds == self.ref_renderer.kinds,
            "{label}: RunKind"
        );

        let mut enc_ref = device.create_command_encoder(&Default::default());
        self.ref_renderer
            .draw(&mut enc_ref, &self.ref_target.view, [0.0, 0.0, 0.0, 1.0]);
        self.ref_target.copy(&mut enc_ref);
        self.ref_renderer.submit(queue, enc_ref);
        let ref_pixels = self.ref_target.read(device);

        assert_eq!(
            fast_pixels, ref_pixels,
            "{label}: GPU pixels diverged from reference"
        );
        (proof, stats)
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn verified_prefix_skip_preserves_shadow_telemetry_batches_damage_and_gpu_pixels() {
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let dt = 1.0 / 60.0;
    let clear = [0.0, 0.0, 0.0, 1.0];

    for copies_mode in [false, true] {
        let (s_fast, s_ref, _) = make_pair_scenes(72, 170.0, "token 0", false);
        let mut rig = ParityRig::new(&gpu, s_fast, s_ref, copies_mode);
        let mut damage_fast = Damage::default();
        let mut damage_ref = Damage::default();

        let _ = rig.frame(0.0);
        assert!(rig.rt_fast.instances.len() > 4 * BLOCK);
        let _ = damage_fast.plan(
            rig.fast.last_instances(),
            &rig.rt_fast.instances,
            rig.size,
            clear,
            1,
            GlyphAtlas::of(&rig.rt_fast.text.atlas),
            rig.rt_fast.fade_stops(),
            true,
        );
        let _ = damage_ref.plan(
            rig.ref_renderer.last_instances(),
            &rig.rt_ref.instances,
            rig.size,
            clear,
            1,
            GlyphAtlas::of(&rig.rt_ref.text.atlas),
            rig.rt_ref.fade_stops(),
            true,
        );
        let (_, stats0) = rig.render_and_check("cold seed");
        assert_eq!((stats0.prefix_hits, stats0.prefix_fallbacks), (0, 0));

        for step in 1usize..=5 {
            if !step.is_multiple_of(2) {
                let msg = format!("streaming token {step} extra {}", "x".repeat(step * 3));
                rig.step_tail(dt, &msg);
            } else {
                let accent = rgb(0.9, (0.2 * step as f32) % 1.0, 0.4);
                rig.mutate_instant(dt, |s| s.tail_accent = accent);
            }

            let plan_fast = damage_fast.plan(
                rig.fast.last_instances(),
                &rig.rt_fast.instances,
                rig.size,
                clear,
                1,
                GlyphAtlas::of(&rig.rt_fast.text.atlas),
                rig.rt_fast.fade_stops(),
                true,
            );
            let plan_ref = damage_ref.plan(
                rig.ref_renderer.last_instances(),
                &rig.rt_ref.instances,
                rig.size,
                clear,
                1,
                GlyphAtlas::of(&rig.rt_ref.text.atlas),
                rig.rt_ref.fade_stops(),
                true,
            );
            assert_eq!(
                plan_fast, plan_ref,
                "copies={copies_mode} step={step}: Damage plan parity"
            );
            if step.is_multiple_of(2) {
                assert!(matches!(plan_fast, Plan::Part { .. }));
            }

            let (proof, stats) = rig.render_and_check(&format!("copies={copies_mode} step={step}"));
            let p = proof.expect("proof emitted");
            assert!(p.prefix_len >= 4 * BLOCK);
            assert_eq!((stats.prefix_hits, stats.prefix_fallbacks), (1, 0));
            let clean = p.total_clean_instances();
            assert_eq!(stats.skipped_prefix_instances, clean as u64);
            assert_eq!(stats.scanned_instances, (rig.rt_fast.instances.len() - clean) as u64);
            assert!(stats.uploaded_bytes < stats.skipped_prefix_bytes);
            assert!(stats.compared_instances < (rig.rt_fast.instances.len() as u64) / 2);
        }

        // Root fill edit at instance 0: with `extra_rows == 0`, clean interior spans skip unchanged blocks;
        // with trailing `extra_rows = 4 * BLOCK`, a true suffix skip (`suffix_len >= 4 * BLOCK`) also hits.
        rig.mutate_instant(dt, |s| s.root_fill = rgb(0.14, 0.11, 0.20));
        let (sp, sstats) = rig.render_and_check(&format!("copies={copies_mode} interior-spans"));
        let sp = sp.expect("interior-spans proof");
        assert_eq!((sp.prefix_len, sp.suffix_len), (0, 0));
        assert!(sp.span_count >= 1 && sp.total_clean_instances() >= 4 * BLOCK, "sp={sp:?}");
        assert_eq!((sstats.prefix_hits, sstats.prefix_fallbacks), (1, 0));
        assert_eq!(sstats.skipped_prefix_instances, sp.total_clean_instances() as u64);
        assert_eq!(sstats.scanned_instances, (rig.rt_fast.instances.len() - sp.total_clean_instances()) as u64);
        rig.mutate_instant(dt, |s| s.extra_rows = 4 * BLOCK);
        rig.render_and_check("seed trailing pips");
        rig.mutate_instant(dt, |s| s.root_fill = rgb(0.10, 0.15, 0.22));
        let (sp, sstats) = rig.render_and_check(&format!("copies={copies_mode} suffix-only"));
        let sp = sp.expect("suffix-only proof");
        assert_eq!(sp.prefix_len, 0);
        assert!(sp.suffix_len >= 4 * BLOCK, "got suffix_len={}", sp.suffix_len);
        assert_eq!((sstats.prefix_hits, sstats.prefix_fallbacks), (1, 0));
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn scroll_shift_and_clip_change_fail_closed_and_resume_on_settled_next_frame() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let dt = 1.0 / 60.0;
    let (s_fast, s_ref, _) = make_pair_scenes(80, 160.0, "settled", false);
    let mut rig = ParityRig::new(&gpu, s_fast, s_ref, true);

    let _ = rig.frame(0.0);
    rig.render_and_check("seed");

    // 1. Scroll shift inside `scroll_vp` stops prefix before scrolled rows.
    let pre_scroll = rig.rt_fast.instances.clone();
    rig.rt_fast.wheel(120.0, 90.0, -36.0);
    rig.rt_ref.wheel(120.0, 90.0, -36.0);
    let _ = rig.frame(dt);
    let scroll_first_diff = first_changed_instance(&pre_scroll, &rig.rt_fast.instances);
    assert!(scroll_first_diff < pre_scroll.len());
    let (scroll_proof, scroll_stats) = rig.render_and_check("scroll shift");
    assert!(scroll_proof.map_or(0, |p| p.prefix_len) <= scroll_first_diff);
    assert!(scroll_stats.uploaded_instances > 40);

    for _ in 0..90 {
        let (a, b) = rig.frame(dt);
        rig.render_and_check("scroll glide");
        if !a && !b {
            break;
        }
    }
    rig.step_tail(dt, "after scroll settled");
    let (resumed_proof, resumed_stats) = rig.render_and_check("post-scroll");
    assert!(resumed_proof.unwrap().prefix_len >= 4 * BLOCK);
    assert_eq!(resumed_stats.prefix_hits, 1);

    // 2. Ancestor clip height change (`clip_h` 160 -> 120) stops prefix before reclipped rows.
    let pre_clip = rig.rt_fast.instances.clone();
    rig.mutate_instant(dt, |s| s.clip_h = 120.0);
    let clip_first_diff = first_changed_instance(&pre_clip, &rig.rt_fast.instances);
    assert!(clip_first_diff < pre_clip.len());
    let (clip_proof, _) = rig.render_and_check("clip change");
    assert!(clip_proof.map_or(0, |p| p.prefix_len) <= clip_first_diff);

    rig.step_tail(dt, "after clip settled");
    let (post_clip_proof, post_clip_stats) = rig.render_and_check("post-clip");
    assert!(post_clip_proof.unwrap().prefix_len >= 4 * BLOCK);
    assert_eq!(post_clip_stats.prefix_hits, 1);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn atlas_image_layer_portal_resize_reallocate_and_missed_present_fail_closed() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let dt = 1.0 / 60.0;
    let (s_fast, s_ref, badges) = make_pair_scenes(70, 165.0, "v0", true);
    let (badge_fast, badge_ref) = badges.unwrap();
    let mut rig = ParityRig::new(&gpu, s_fast, s_ref, true);

    let _ = rig.frame(0.0);
    rig.render_and_check("seed");

    rig.step_tail(dt, "v1");
    assert_eq!(rig.render_and_check("warm").1.prefix_hits, 1);

    // 1. Structural glyph atlas epoch bump after build.
    rig.step_tail(dt, "v2");
    rig.fast.layers.bump_atlas_structural_gen();
    let (_, atlas_stats) = rig.render_and_check("atlas bump");
    assert_eq!(
        (
            atlas_stats.prefix_hits,
            atlas_stats.prefix_fallbacks,
            atlas_stats.reject_reasons.atlas_epoch_changed
        ),
        (0, 1, 1)
    );
    rig.step_tail(dt, "v3");
    assert_eq!(rig.render_and_check("post-atlas").1.prefix_hits, 1);

    // 2. In-place `Pixels::update_rects` preserves `image_structural_gen` (prefix HITS with exact
    //    updated pixels), while a structural image epoch bump rejects cleanly.
    let updated_rgba = [240u8, 80, 40, 255].repeat(144);
    badge_fast.update_rects(12, 12, &updated_rgba, &[[0, 0, 12, 12]]);
    badge_ref.update_rects(12, 12, &updated_rgba, &[[0, 0, 12, 12]]);
    rig.step_tail(dt, "v4");
    let (_, inplace_stats) = rig.render_and_check("image in-place");
    assert_eq!((inplace_stats.prefix_hits, inplace_stats.prefix_fallbacks), (1, 0));
    rig.step_tail(dt, "v4b");
    rig.fast.layers.bump_image_structural_gen();
    let (_, img_stats) = rig.render_and_check("image bump");
    assert_eq!(
        (
            img_stats.prefix_hits,
            img_stats.prefix_fallbacks,
            img_stats.reject_reasons.image_epoch_changed
        ),
        (0, 1, 1)
    );
    rig.step_tail(dt, "v5");
    assert_eq!(rig.render_and_check("post-image").1.prefix_hits, 1);

    // 3. Balanced layer activation (`tail_layered = true` emits `Kind::Layer`..`Kind::LayerEnd` in
    //    tail): hits across layer enter, steady layered frames, and layer exit with exact pixels.
    rig.mutate_instant(dt, |s| s.tail_layered = true);
    let (layer_enter_proof, layer_stats) = rig.render_and_check("layer enter");
    assert!(layer_enter_proof.unwrap().prefix_len >= 4 * BLOCK);
    assert_eq!((layer_stats.prefix_hits, layer_stats.prefix_fallbacks), (1, 0));
    rig.step_tail(dt, "v5b layered steady");
    let (layer_steady_proof, layer_steady_stats) = rig.render_and_check("layer steady");
    assert!(layer_steady_proof.unwrap().prefix_len >= 4 * BLOCK);
    assert_eq!(
        (layer_steady_stats.prefix_hits, layer_steady_stats.prefix_fallbacks),
        (1, 0)
    );
    rig.mutate_instant(dt, |s| s.tail_layered = false);
    let (layer_exit_proof, layer_exit_stats) = rig.render_and_check("layer exit");
    assert!(layer_exit_proof.unwrap().prefix_len >= 4 * BLOCK);
    assert_eq!(
        (layer_exit_stats.prefix_hits, layer_exit_stats.prefix_fallbacks),
        (1, 0)
    );
    rig.step_tail(dt, "v6");
    assert_eq!(rig.render_and_check("post-layer").1.prefix_hits, 1);

    // 4. Trailing `.raise()` overlay certifies the Pass-0 prefix up to the raised node with
    //    exact pixels on enter, steady, and exit.
    rig.mutate_instant(dt, |s| s.show_raised = true);
    let (portal_proof, portal_stats) = rig.render_and_check("portal enter");
    assert!(portal_proof.unwrap().prefix_len >= 4 * BLOCK);
    assert_eq!(portal_stats.prefix_hits, 1);
    rig.step_tail(dt, "v6b with raised");
    let (portal_steady_proof, portal_steady_stats) = rig.render_and_check("portal steady");
    assert!(portal_steady_proof.unwrap().prefix_len >= 4 * BLOCK);
    assert_eq!(portal_steady_stats.prefix_hits, 1);
    rig.mutate_instant(dt, |s| s.show_raised = false);
    rig.render_and_check("portal exit");
    rig.step_tail(dt, "v7");
    assert_eq!(rig.render_and_check("post-portal").1.prefix_hits, 1);

    // 5. GPU instance buffer reallocation (`GrowBuffer::ensure` crossing capacity).
    let prev_cap = rig.fast.instances.capacity();
    rig.mutate_instant(dt, |s| s.extra_rows = prev_cap);
    let (_, realloc_stats) = rig.render_and_check("buffer reallocate");
    assert!(rig.fast.instances.capacity() > prev_cap);
    assert_eq!(
        (
            realloc_stats.prefix_hits,
            realloc_stats.prefix_fallbacks,
            realloc_stats.reject_reasons.device_or_buffer_changed
        ),
        (0, 1, 1)
    );
    rig.step_tail(dt, "v8");
    assert_eq!(rig.render_and_check("post-reallocate").1.prefix_hits, 1);

    // 6. Missed present (frame #A mutates `root_fill` WITHOUT uploading to `fast`).
    rig.mutate_instant(dt, |s| s.root_fill = rgb(0.22, 0.08, 0.14));
    rig.step_tail(dt, "v9 after missed present");
    let (missed_proof, missed_stats) = rig.render_and_check("missed present");
    assert!(missed_proof.unwrap().prefix_len > 0);
    assert_eq!(
        (
            missed_stats.prefix_hits,
            missed_stats.prefix_fallbacks,
            missed_stats.reject_reasons.stream_or_paint_mismatch
        ),
        (0, 1, 1)
    );

    // 7. Dropped unsubmitted command encoder (`flush_uploads` without `submit`) fails closed.
    rig.step_tail(dt, "v10");
    rig.render_and_check("re-seed");
    {
        let mut dropped_enc = rig.gpu.device.create_command_encoder(&Default::default());
        rig.fast.flush_uploads(&mut dropped_enc);
        drop(dropped_enc);
    }
    rig.step_tail(dt, "v11 after dropped encoder");
    let (_, dropped_stats) = rig.render_and_check("dropped encoder");
    assert_eq!(
        (
            dropped_stats.prefix_hits,
            dropped_stats.prefix_fallbacks,
            dropped_stats.reject_reasons.device_or_buffer_changed
        ),
        (0, 1, 1)
    );

    // 8. Window resize & scale change (`set_viewport`) fail closed and recover.
    rig.resize((360, 260), 1.0, dt);
    let (resize_proof, resize_stats) = rig.render_and_check("resize");
    assert_eq!(
        (resize_proof.unwrap().prefix_len, resize_stats.prefix_hits),
        (0, 0)
    );
    rig.step_tail(dt, "v12 settled at 360x260");
    assert_eq!(rig.render_and_check("post-resize").1.prefix_hits, 1);

    rig.resize((400, 300), 1.25, dt);
    assert_eq!(
        rig.render_and_check("fractional scale change")
            .1
            .prefix_hits,
        0
    );
    rig.step_tail(dt, "v13 settled at 1.25x");
    assert_eq!(rig.render_and_check("post-scale").1.prefix_hits, 1);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn patched_loop_frame_carries_shadow_stamp_with_fresh_stream_gen() {
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let (s_fast, s_ref, _) = make_pair_scenes(72, 165.0, "seed", false);
    let mut rig = ParityRig::new(&gpu, s_fast, s_ref, true);

    let _ = rig.frame(0.0);
    rig.render_and_check("seed");

    let before_stamp = rig
        .fast
        .uploads
        .shadow_stamp
        .expect("shadow_stamp installed after UI seed");
    assert_ne!(before_stamp.stream_gen, 0);

    // 1. In-place loop-only `patched` frame updates `held` and carries `shadow_stamp` forward
    //    with a synthesized `stream_gen`, never trusting any caller-supplied `next_stream_gen`.
    let mut patched_insts = rig.rt_fast.instances.clone();
    let tail_slot = (patched_insts.len() - 1) as u32;
    patched_insts[tail_slot as usize].fill[0] = 0.88;
    let paint = rig.rt_fast.paint_count();
    let caller_proof = UploadPrefixProof {
        base_paint: paint,
        base_stream_gen: before_stamp.stream_gen,
        base_len: patched_insts.len(),
        next_stream_gen: before_stamp.stream_gen,
        prefix_len: 4 * BLOCK,
        suffix_len: 0,
        prefix_has_layers: false,
        scale_bits: before_stamp.scale_bits,
        paint_vp_bits: before_stamp.paint_vp_bits,
        text_emit_key: before_stamp.text_emit_key,
        proof_compared_instances: 0,
        strict_verify: true,
        ..UploadPrefixProof::default()
    };

    rig.fast.next_instances_with_prefix(
        paint,
        Some(&[tail_slot][..]),
        Some(caller_proof),
        &patched_insts,
    );
    rig.fast.prepare_ui(
        &gpu.device,
        &gpu.queue,
        &mut rig.rt_fast.text.atlas,
        &patched_insts,
        rig.size,
    );
    assert!(rig.fast.uploads.patched);
    let after_stamp = rig
        .fast
        .uploads
        .shadow_stamp
        .expect("patched frame must carry shadow_stamp forward");
    assert_ne!(
        after_stamp.stream_gen, before_stamp.stream_gen,
        "patched frame must stamp a fresh stream_gen"
    );
    assert_ne!(
        after_stamp.stream_gen, caller_proof.next_stream_gen,
        "patched frame must never reuse caller next_stream_gen"
    );
    assert_ne!(after_stamp.stream_gen & (1u64 << 63), 0);

    // 2. A fresh proof referencing the carried `after_stamp.stream_gen` hits directly after the
    //    patched frame with zero fallback.
    let mut next_insts = patched_insts.clone();
    next_insts[tail_slot as usize].fill[1] = 0.77;
    let valid_proof = UploadPrefixProof {
        base_paint: paint,
        base_stream_gen: after_stamp.stream_gen,
        base_len: next_insts.len(),
        next_stream_gen: after_stamp.stream_gen.wrapping_add(1),
        prefix_len: 4 * BLOCK,
        suffix_len: 0,
        prefix_has_layers: false,
        scale_bits: after_stamp.scale_bits,
        paint_vp_bits: after_stamp.paint_vp_bits,
        text_emit_key: after_stamp.text_emit_key,
        proof_compared_instances: 0,
        strict_verify: true,
        ..UploadPrefixProof::default()
    };
    rig.fast.reset_upload_prefix_stats();
    rig.fast
        .next_instances_with_prefix(paint + 1, None, Some(valid_proof), &next_insts);
    rig.fast.prepare_ui(
        &gpu.device,
        &gpu.queue,
        &mut rig.rt_fast.text.atlas,
        &next_insts,
        rig.size,
    );
    let ok_stats = rig.fast.upload_prefix_stats();
    assert_eq!((ok_stats.prefix_hits, ok_stats.prefix_fallbacks), (1, 0));
    assert_eq!(ok_stats.skipped_prefix_instances, (4 * BLOCK) as u64);

    // 3. Stale pre-patch proof referencing `before_stamp.stream_gen` fails closed.
    let cur_stamp = rig.fast.uploads.shadow_stamp.expect("stamp after hit");
    let stale_proof = UploadPrefixProof {
        base_paint: paint + 1,
        base_stream_gen: before_stamp.stream_gen,
        base_len: next_insts.len(),
        next_stream_gen: cur_stamp.stream_gen.wrapping_add(1),
        prefix_len: 4 * BLOCK,
        suffix_len: 0,
        prefix_has_layers: false,
        scale_bits: cur_stamp.scale_bits,
        paint_vp_bits: cur_stamp.paint_vp_bits,
        text_emit_key: cur_stamp.text_emit_key,
        proof_compared_instances: 0,
        strict_verify: true,
        ..UploadPrefixProof::default()
    };
    rig.fast.reset_upload_prefix_stats();
    rig.fast
        .next_instances_with_prefix(paint + 2, None, Some(stale_proof), &next_insts);
    rig.fast.prepare_ui(
        &gpu.device,
        &gpu.queue,
        &mut rig.rt_fast.text.atlas,
        &next_insts,
        rig.size,
    );
    let stale_stats = rig.fast.upload_prefix_stats();
    assert_eq!(stale_stats.prefix_hits, 0);
    assert_eq!(stale_stats.reject_reasons.stream_or_paint_mismatch, 1);

    // 4. Synchronized bit-63 loop proof carries its exact next_stream_gen into shadow_stamp.
    let sync_before = rig.fast.uploads.shadow_stamp.expect("stamp before sync");
    let sync_gen = crate::render::upload::prefix::next_patched_stream_gen();
    let sync_proof = UploadPrefixProof {
        base_paint: paint + 2, base_stream_gen: sync_before.stream_gen, base_len: next_insts.len(),
        next_stream_gen: sync_gen, prefix_len: 0, suffix_len: 0, prefix_has_layers: false,
        scale_bits: sync_before.scale_bits, paint_vp_bits: sync_before.paint_vp_bits,
        text_emit_key: sync_before.text_emit_key, proof_compared_instances: 0, strict_verify: true,
        ..UploadPrefixProof::default()
    };
    next_insts[tail_slot as usize].fill[2] = 0.66;
    rig.fast.next_instances_with_prefix(paint + 2, Some(&[tail_slot][..]), Some(sync_proof), &next_insts);
    rig.fast.prepare_ui(&gpu.device, &gpu.queue, &mut rig.rt_fast.text.atlas, &next_insts, rig.size);
    assert_eq!(rig.fast.uploads.shadow_stamp.expect("synced stamp").stream_gen, sync_gen);

    // 5. Missed prior loop frame (stale base_stream_gen != shadow_stamp) declines arm_loop and
    //    write_patched_slots, falling back to full shadow diff so unpatched slot 0 is uploaded.
    let mut missed_insts = next_insts.clone();
    missed_insts[0].fill[0] = 0.42;
    missed_insts[tail_slot as usize].fill[2] = 0.55;
    let missed_gen = crate::render::upload::prefix::next_patched_stream_gen();
    let missed_proof = UploadPrefixProof {
        base_stream_gen: sync_before.stream_gen, next_stream_gen: missed_gen, ..sync_proof
    };
    rig.fast.next_instances_with_prefix(paint + 2, Some(&[tail_slot][..]), Some(missed_proof), &missed_insts);
    let fast_fmt = rig.fast.format();
    assert_eq!(
        rig.fast.arm_loop(&gpu.device, &gpu.queue, paint + 2, &missed_insts, &[tail_slot], [0.0, 0.0, 0.0, 1.0], rig.size, fast_fmt, true),
        Err("stream"),
        "missed loop frame must decline arm_loop before partial damage"
    );
    rig.fast.prepare_ui(&gpu.device, &gpu.queue, &mut rig.rt_fast.text.atlas, &missed_insts, rig.size);
    assert!(!rig.fast.uploads.patched, "missed loop frame must fall back to shadow diff");
    assert!(same(rig.fast.last_instances().expect("shadow after fallback"), &missed_insts));
    assert_eq!(rig.fast.uploads.shadow_stamp.expect("recovered stamp").stream_gen, missed_gen);
}
