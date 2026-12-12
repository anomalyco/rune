use std::sync::Arc;

use super::{GlyphProbe, Paint};
use crate::motion_gate::{self, Finding, Run};
use crate::runtime::HashMap;
use crate::{Color, Curve, Cx, Easing, El, ElementInfo, Env, Runtime, Spring, col, el, row, text};

fn sample_scene(
    view: fn(&(), &mut Cx<()>) -> El,
    scale: f32,
) -> (Vec<ElementInfo>, HashMap<(String, bool), Paint>) {
    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, scale));
    rt.core_mut().enable_paint_rank();
    rt.frame(0.0);
    (rt.elements(), rt.core().paints())
}

fn path_of(els: &[ElementInfo], key: &str) -> String {
    els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap().path.clone()
}

fn shift_glyph_y(g: &mut GlyphProbe, dy: f32) {
    g.bounds[1] += dy;
    g.bounds[3] += dy;
    g.origins = Arc::from(g.origins.iter().map(|&[x, y]| [x, y + dy]).collect::<Vec<_>>());
}

fn shift_mid_glyph_x(g: &mut GlyphProbe, dx: f32) {
    assert!(g.origins.len() >= 3, "label must have an interior glyph");
    let mid = g.origins.len() / 2;
    let mut origins = g.origins.to_vec();
    origins[mid][0] += dx;
    g.origins = Arc::from(origins);
}

fn pixel_jitter_findings(rec: &motion_gate::Recording) -> Vec<Finding> {
    motion_gate::check(rec).into_iter().filter(|f| f.kind == "pixel-jitter").collect()
}

fn label_view(_: &(), _: &mut Cx<()>) -> El {
    col().size(400.0, 200.0).child(text("Steady label").key("label").color(Color::WHITE))
}

fn icon_box_view(_: &(), _: &mut Cx<()>) -> El {
    col().size(400.0, 200.0).pl(100.0).child(el().key("icon").size(20.0, 20.0).fill(Color::WHITE))
}

fn record_x_deltas(
    deltas_px: &[f32],
    input_frames: &[usize],
    instant_frames: &[usize],
    scale: f32,
) -> motion_gate::Recording {
    let (els, base_paints) = sample_scene(icon_box_view, scale);
    let icon_path = path_of(&els, "icon");
    let mut rec = motion_gate::Recording::new((400.0, 200.0), 120.0);
    rec.start = 0;

    let mut x_px = 0.0f32;
    let push_frame = |rec: &mut motion_gate::Recording, x_px: f32, instant: bool| {
        let mut frame_els = els.clone();
        let mut paints = base_paints.clone();
        if x_px != 0.0 {
            let e = frame_els.iter_mut().find(|e| e.key.as_deref() == Some("icon")).unwrap();
            e.rect[0] += x_px / scale;
            e.visible[0] += x_px / scale;
            if let Some(p) = paints.get_mut(&(icon_path.clone(), false)) {
                if let Some(ref mut ex) = p.exact_px {
                    ex[0] += x_px;
                    ex[2] += x_px;
                }
                if let Some(ref mut b) = p.box_px {
                    b[0] += x_px;
                    b[2] += x_px;
                }
            }
        }
        let why = if instant { crate::runtime::CommitWhy::INSTANT } else { 0 };
        rec.commits(false, why);
        rec.sample_with(&frame_els, Some(&paints));
    };

    push_frame(&mut rec, 0.0, false);
    for (idx, &d_px) in deltas_px.iter().enumerate() {
        let frame = idx + 1;
        if input_frames.contains(&frame) {
            rec.input("toggle");
        }
        x_px += d_px;
        push_frame(&mut rec, x_px, instant_frames.contains(&frame));
    }
    rec
}

#[test]
fn motion_gate_pixel_jitter_rule_catches_stationary_glyph_and_box_shifts() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(400.0, 200.0)
            .child(text("Steady").key("label").color(Color::WHITE))
            .child(el().key("card").size(80.0, 24.0).fill(Color::WHITE))
    }
    let (els, base_paints) = sample_scene(view, 1.5);
    let (label_path, card_path) = (path_of(&els, "label"), path_of(&els, "card"));

    // 1. Stationary text glyph shift (> 1.00 px) and box shift (>= 0.25 px).
    let mut rec = motion_gate::Recording::new((400.0, 200.0), 60.0);
    rec.start = 0;
    for step in 0..4usize {
        rec.commits(false, 0);
        let mut paints = base_paints.clone();
        if step == 2 {
            if let Some(p) = paints.get_mut(&(label_path.clone(), false))
                && let Some(ref mut g) = p.glyph_px
            {
                shift_glyph_y(g, 2.0);
            }
            if let Some(p) = paints.get_mut(&(card_path.clone(), false))
                && let Some(ref mut b) = p.box_px
            {
                b[1] += 1.0;
                b[3] += 1.0;
            }
        }
        rec.sample_with(&els, Some(&paints));
    }
    let findings = pixel_jitter_findings(&rec);
    assert_eq!(findings.len(), 2, "expected glyph + box pixel-jitter findings, got {findings:?}");
    assert!(findings.iter().any(|f| f.frame == 2 && f.detail.contains("glyph")), "{findings:?}");
    assert!(findings.iter().any(|f| f.frame == 2 && f.detail.contains("box")), "{findings:?}");

    // 2. Interior glyph shift > 1.00 px (same outer bounds, middle glyph moved by +2.0 px).
    let mut rec_h = motion_gate::Recording::new((400.0, 200.0), 60.0);
    rec_h.start = 0;
    for step in 0..3usize {
        rec_h.commits(false, 0);
        let mut paints = base_paints.clone();
        if step == 1
            && let Some(p) = paints.get_mut(&(label_path.clone(), false))
            && let Some(ref mut g) = p.glyph_px
        {
            shift_mid_glyph_x(g, 2.0);
        }
        rec_h.sample_with(&els, Some(&paints));
    }
    let interior = pixel_jitter_findings(&rec_h);
    assert_eq!(interior.len(), 1, "expected interior glyph finding, got {interior:?}");
    assert!(interior[0].detail.contains("interior glyph"), "{}", interior[0].detail);

    // 3. Sub-threshold interior glyph drift (< 0.25 px, including crossing a 0.125 px boundary)
    // must not trigger a false positive.
    let mut rec_sub = motion_gate::Recording::new((400.0, 200.0), 60.0);
    rec_sub.start = 0;
    for step in 0..3usize {
        rec_sub.commits(false, 0);
        let mut paints = base_paints.clone();
        if let Some(p) = paints.get_mut(&(label_path.clone(), false))
            && let Some(ref mut g) = p.glyph_px
        {
            let mid = g.origins.len() / 2;
            let mut origins = g.origins.to_vec();
            let base_x = origins[mid][0].floor() + 0.1249;
            origins[mid][0] = match step {
                0 => base_x,
                1 => base_x + 0.0002,
                _ => base_x + 0.001,
            };
            g.origins = Arc::from(origins);
        }
        rec_sub.sample_with(&els, Some(&paints));
    }
    let sub_findings = pixel_jitter_findings(&rec_sub);
    assert!(sub_findings.is_empty(), "sub-threshold drift must not trigger pixel-jitter: {sub_findings:?}");
}

#[test]
fn stationary_text_label_1px_glyph_jitter_triggers_pixel_jitter() {
    for scale in [1.0f32, 1.5, 2.0] {
        let (els, base_paints) = sample_scene(label_view, scale);
        let label_path = path_of(&els, "label");

        // A 1.00 px glyph shift on a stationary text row must never be silently ignored on
        // virtual-clock runs.
        let mut rec_y = motion_gate::Recording::new((400.0, 200.0), 60.0);
        rec_y.start = 0;
        for step in 0..4usize {
            rec_y.commits(false, 0);
            let mut paints = base_paints.clone();
            if step == 2
                && let Some(p) = paints.get_mut(&(label_path.clone(), false))
                && let Some(ref mut g) = p.glyph_px
            {
                shift_glyph_y(g, 1.0);
            }
            rec_y.sample_with(&els, Some(&paints));
        }
        let findings_y = pixel_jitter_findings(&rec_y);
        assert_eq!(
            findings_y.len(),
            1,
            "scale={scale}: 1.00 px stationary glyph y jitter must trigger pixel-jitter: {findings_y:?}"
        );
        assert_eq!(findings_y[0].frame, 2, "{findings_y:?}");

        // Interior 1.00 px glyph shift on a stationary text label is also caught.
        let mut rec_x = motion_gate::Recording::new((400.0, 200.0), 60.0);
        rec_x.start = 0;
        for step in 0..4usize {
            rec_x.commits(false, 0);
            let mut paints = base_paints.clone();
            if step == 2
                && let Some(p) = paints.get_mut(&(label_path.clone(), false))
                && let Some(ref mut g) = p.glyph_px
            {
                shift_mid_glyph_x(g, 1.0);
            }
            rec_x.sample_with(&els, Some(&paints));
        }
        let findings_x = pixel_jitter_findings(&rec_x);
        assert_eq!(
            findings_x.len(),
            1,
            "scale={scale}: 1.00 px interior glyph jitter must trigger pixel-jitter: {findings_x:?}"
        );
        assert_eq!(findings_x[0].frame, 2, "{findings_x:?}");

        // Sub-threshold (< 0.25 px) sub-pixel variance still passes cleanly.
        let mut rec_sub = motion_gate::Recording::new((400.0, 200.0), 60.0);
        rec_sub.start = 0;
        for step in 0..4usize {
            rec_sub.commits(false, 0);
            let mut paints = base_paints.clone();
            if step == 2
                && let Some(p) = paints.get_mut(&(label_path.clone(), false))
                && let Some(ref mut g) = p.glyph_px
            {
                shift_glyph_y(g, 0.15);
            }
            rec_sub.sample_with(&els, Some(&paints));
        }
        assert!(
            pixel_jitter_findings(&rec_sub).is_empty(),
            "scale={scale}: sub-threshold 0.15 px shift must pass"
        );
    }
}

#[test]
fn exact_layout_rect_1px_jitter_still_triggers_pixel_jitter() {
    let scale = 1.5f32;
    let (els, base_paints) = sample_scene(label_view, scale);
    let label_path = path_of(&els, "label");
    let shift_label_frame = |dy_px: f32| {
        let mut frame_els = els.clone();
        let mut paints = base_paints.clone();
        if dy_px != 0.0 {
            let e = frame_els.iter_mut().find(|e| e.key.as_deref() == Some("label")).unwrap();
            e.rect[1] += dy_px / scale;
            e.visible[1] += dy_px / scale;
            if let Some(p) = paints.get_mut(&(label_path.clone(), false)) {
                if let Some(ref mut ex) = p.exact_px {
                    ex[1] += dy_px;
                    ex[3] += dy_px;
                }
                if let Some(ref mut b) = p.box_px {
                    b[1] += dy_px;
                    b[3] += dy_px;
                }
                if let Some(ref mut g) = p.glyph_px {
                    shift_glyph_y(g, dy_px);
                }
            }
        }
        (frame_els, paints)
    };

    // 1. Exact layout rect jitters +1.0 px on frame 2 and snaps back on frame 3: caught.
    let mut rec = motion_gate::Recording::new((400.0, 200.0), 60.0);
    rec.start = 0;
    for step in 0..4usize {
        rec.commits(false, 0);
        let (frame_els, paints) = shift_label_frame(if step == 2 { 1.0 } else { 0.0 });
        rec.sample_with(&frame_els, Some(&paints));
    }
    let findings = pixel_jitter_findings(&rec);
    assert_eq!(findings.len(), 1, "1.0 px exact layout rect jitter must trigger pixel-jitter: {findings:?}");
    assert_eq!(findings[0].frame, 2, "{findings:?}");
    assert!(findings[0].detail.contains("exact rect"), "{findings:?}");

    // 2. Smooth monotonic exact-rect motion (+1.0 px per frame, no reversal) must NOT trigger.
    let mut rec_smooth = motion_gate::Recording::new((400.0, 200.0), 60.0);
    rec_smooth.start = 0;
    for step in 0..6usize {
        rec_smooth.commits(false, 0);
        let (frame_els, paints) = shift_label_frame(step as f32);
        rec_smooth.sample_with(&frame_els, Some(&paints));
    }
    let smooth_findings = pixel_jitter_findings(&rec_smooth);
    assert!(smooth_findings.is_empty(), "monotonic motion must not trigger pixel-jitter: {smooth_findings:?}");
}

#[test]
fn stationary_text_label_over_1px_pixel_shift_still_triggers_pixel_jitter() {
    let (els, base_paints) = sample_scene(label_view, 2.0);
    let label_path = path_of(&els, "label");

    // 1. Single-frame 2.0 px glyph shift on stationary label: caught.
    let mut rec_jump = motion_gate::Recording::new((400.0, 200.0), 60.0);
    rec_jump.start = 0;
    for step in 0..4usize {
        rec_jump.commits(false, 0);
        let mut paints = base_paints.clone();
        if step == 2
            && let Some(p) = paints.get_mut(&(label_path.clone(), false))
            && let Some(ref mut g) = p.glyph_px
        {
            shift_glyph_y(g, 2.0);
        }
        rec_jump.sample_with(&els, Some(&paints));
    }
    let jump_findings = pixel_jitter_findings(&rec_jump);
    assert_eq!(jump_findings.len(), 1, "2.0 px stationary glyph shift must trigger pixel-jitter: {jump_findings:?}");
    assert_eq!(jump_findings[0].frame, 2, "{jump_findings:?}");
    assert!(jump_findings[0].detail.contains("glyph"), "{jump_findings:?}");

    // 2. Cumulative sub-threshold +0.18 px then +0.18 px stationary glyph drift (0.36 px total): caught on frame 3.
    let mut rec_creep = motion_gate::Recording::new((400.0, 200.0), 60.0);
    rec_creep.start = 0;
    for step in 0..4usize {
        rec_creep.commits(false, 0);
        let mut paints = base_paints.clone();
        let shift = match step {
            0 | 1 => 0.0,
            2 => 0.18,
            _ => 0.36,
        };
        if shift > 0.0
            && let Some(p) = paints.get_mut(&(label_path.clone(), false))
            && let Some(ref mut g) = p.glyph_px
        {
            shift_glyph_y(g, shift);
        }
        rec_creep.sample_with(&els, Some(&paints));
    }
    let creep_findings = pixel_jitter_findings(&rec_creep);
    assert_eq!(creep_findings.len(), 1, "cumulative stationary glyph drift must trigger pixel-jitter: {creep_findings:?}");
    assert_eq!(creep_findings[0].frame, 3, "{creep_findings:?}");

    // 3. Stationary label whose painted box_px shifts by 1.0 px while exact_px holds still: caught.
    let mut rec_box = motion_gate::Recording::new((400.0, 200.0), 60.0);
    rec_box.start = 0;
    for step in 0..4usize {
        rec_box.commits(false, 0);
        let mut paints = base_paints.clone();
        if step == 2
            && let Some(p) = paints.get_mut(&(label_path.clone(), false))
            && let Some(ref mut b) = p.box_px
        {
            b[1] += 1.0;
            b[3] += 1.0;
        }
        rec_box.sample_with(&els, Some(&paints));
    }
    let box_findings = pixel_jitter_findings(&rec_box);
    assert_eq!(box_findings.len(), 1, "1.0 px stationary box_px shift on text label must trigger pixel-jitter: {box_findings:?}");
    assert_eq!(box_findings[0].frame, 2, "{box_findings:?}");
    assert!(box_findings[0].detail.contains("box"), "{box_findings:?}");
}

#[test]
fn press_scale_release_settling_produces_zero_pixel_jitter() {
    fn view(_: &u8, _: &mut Cx<u8>) -> El {
        col().w_full().h_full().child(
            row()
                .key("btn")
                .h(32.0)
                .px(12.0)
                .center()
                .press_scale(0.98)
                .on_press(|_: &mut u8| {})
                .child(text("Save")),
        )
    }

    for scale in [1.0f32, 1.5, 2.0] {
        let mut run = Run::new(Runtime::new(0u8, view, (400.0, 200.0), Env::new(false, scale)), 120.0);
        run.step();
        run.act("press", |rt| {
            let (x, y) = rt.find("btn").unwrap();
            rt.pointer_down(x, y);
        });
        run.play(0.4);
        run.act("release", |rt| {
            let (x, y) = rt.find("btn").unwrap();
            rt.pointer_up(x, y);
        });
        run.play(1.0);
        assert!(
            run.rec.tracks.iter().any(|t| t.paint.iter().flatten().any(|p| p.glyph_px.is_some())),
            "scale={scale}: label must record glyph pixel probes"
        );
        let findings = run.finish();
        assert!(findings.is_empty(), "scale={scale}: unexpected findings on press_scale settle: {findings:#?}");
    }

    // Also cover a slow ease-in press curve whose initial frame stays within |sc - 1| <= 1e-5
    // while actively scaling away from 1.0 on a fractional origin.
    fn ease_in_view(_: &u8, _: &mut Cx<u8>) -> El {
        col().w_full().h_full().child(
            row()
                .key("btn")
                .absolute(80.4, 104.5)
                .h(32.0)
                .px(12.0)
                .center()
                .press_scale(0.98)
                .press_motion(Curve::tween(0.2, Easing::EASE_IN), Curve::tween(0.16, Easing::EASE_OUT))
                .on_press(|_: &mut u8| {})
                .child(text("Save").color(Color::WHITE)),
        )
    }
    for scale in [1.0f32, 1.5] {
        let mut run = Run::new(Runtime::new(0u8, ease_in_view, (400.0, 200.0), Env::new(true, scale)), 120.0);
        run.step();
        run.act("press", |rt| {
            let (x, y) = rt.find("btn").unwrap();
            rt.pointer_down(x, y);
        });
        run.play(0.3);
        run.act("release", |rt| {
            let (x, y) = rt.find("btn").unwrap();
            rt.pointer_up(x, y);
        });
        run.play(0.5);
        let jitter: Vec<_> = run.finish().into_iter().filter(|f| f.kind == "pixel-jitter").collect();
        assert!(jitter.is_empty(), "scale={scale}: ease-in press_scale triggered pixel-jitter: {jitter:#?}");
    }
}

#[test]
fn ancestor_scale_change_skips_descendant_pixel_jitter() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(400.0, 200.0).child(
            row()
                .key("wrap")
                .h(32.0)
                .px(12.0)
                .center()
                .child(text("Steady").key("label").color(Color::WHITE)),
        )
    }
    let (els, base_paints) = sample_scene(view, 1.5);
    let label_path = path_of(&els, "label");

    let mut rec = motion_gate::Recording::new((400.0, 200.0), 60.0);
    rec.start = 0;
    for step in 0..4usize {
        rec.commits(false, 0);
        let mut frame_els = els.clone();
        if step == 1 {
            // Ancestor scales while descendant keeps composed scale 1.0 (e.g. screen_text).
            frame_els.iter_mut().find(|e| e.key.as_deref() == Some("wrap")).unwrap().scale = 0.98;
        }
        let mut paints = base_paints.clone();
        if (step == 1 || step == 3)
            && let Some(p) = paints.get_mut(&(label_path.clone(), false))
            && let Some(ref mut g) = p.glyph_px
        {
            shift_glyph_y(g, 2.0);
        }
        rec.sample_with(&frame_els, Some(&paints));
    }
    let findings = pixel_jitter_findings(&rec);
    assert_eq!(findings.len(), 1, "expected jitter only when ancestor scale holds still: {findings:?}");
    assert_eq!(findings[0].frame, 3, "frame 1/2 skipped while ancestor scaled; frame 3 caught: {findings:?}");
}

#[test]
fn interrupted_sidebar_spring_retarget_turnaround_passes_pixel_jitter() {
    fn sidebar_header_view(open: &bool, _: &mut Cx<bool>) -> El {
        let sidebar_spring = Spring::new(0.4, 0.0);
        let header_spring = Spring::new(0.2, 0.0);
        let header = row()
            .key("header-icons")
            .h(40.0)
            .pl(if *open { 12.0 } else { 100.0 })
            .motion(header_spring)
            .child(el().key("icon-a").size(20.0, 20.0).fill(Color::WHITE))
            .child(el().key("icon-b").size(20.0, 20.0).fill(Color::WHITE))
            .child(text("Title").key("header-title").color(Color::WHITE));
        row()
            .key("split")
            .w_full()
            .h_full()
            .motion(sidebar_spring)
            .child(el().key("sidebar").w(if *open { 276.0 } else { 0.0 }).h_full().fill(Color::WHITE).motion(sidebar_spring))
            .child(col().key("main").grow(1.0).h_full().motion(sidebar_spring).child(header))
    }

    for (hz, scale) in [(60.0, 2.0f32), (120.0, 2.0), (120.0, 1.0)] {
        let mut run = Run::new(Runtime::new(true, sidebar_header_view, (800.0, 240.0), Env::new(true, scale)), hz);
        run.idle(0.5);
        run.step();
        for toggle in 0..4usize {
            run.act("toggle sidebar", |rt| rt.update(|open, _| *open = !*open));
            if toggle < 3 {
                run.play(0.08);
            }
        }
        run.play(0.6);
        let findings = pixel_jitter_findings(&run.rec);
        assert!(
            findings.is_empty(),
            "hz={hz}, scale={scale}: interrupted sidebar spring slide must not trigger pixel-jitter: {findings:#?}"
        );
    }

    // 1. Direct momentum turnaround (-1.20 px then +2.64 px continuing monotonically) on the
    // retarget input frame after prior positive travel from an earlier toggle.
    let rec_on_input = record_x_deltas(&[3.0, 0.5, -1.20, 2.64, 6.48, 10.0], &[3], &[], 2.0);
    let findings = pixel_jitter_findings(&rec_on_input);
    assert!(findings.is_empty(), "retarget turnaround on input frame must pass: {findings:?}");

    // 2. Post-input momentum turnaround after a mid-run instant frame reset on the toggle frame.
    let rec_after_reset = record_x_deltas(&[-10.0, -8.0, -1.20, 2.64, 6.48], &[2], &[2], 2.0);
    let findings = pixel_jitter_findings(&rec_after_reset);
    assert!(findings.is_empty(), "retarget turnaround after mid-run instant reset must pass: {findings:?}");

    // 3. Coupled layout springs (sidebar width + header padding) reversing smoothly once after
    // a user toggle and continuing monotonically in the new direction.
    let rec_coupled = record_x_deltas(&[0.0, 0.55, -0.44, -3.28, -6.78], &[2], &[], 2.0);
    let findings = pixel_jitter_findings(&rec_coupled);
    assert!(findings.is_empty(), "coupled spring retarget turnaround must pass: {findings:?}");
}

#[test]
fn stationary_out_and_back_and_oscillation_exact_rect_jitter_still_caught() {
    // 1. Stationary out-and-back exact-rect jitter with no user input: caught.
    let rec_plain = record_x_deltas(&[0.0, -1.0, 1.0, 0.0], &[], &[], 2.0);
    let findings = pixel_jitter_findings(&rec_plain);
    assert_eq!(findings.len(), 1, "stationary -1/+1 exact jitter must trigger: {findings:?}");
    assert_eq!(findings[0].frame, 2, "{findings:?}");
    assert!(findings[0].detail.contains("exact rect x0"), "{findings:?}");

    // 2. Stationary element twitching out and back to rest ON a user click frame: still caught.
    let rec_on_click = record_x_deltas(&[0.0, 1.0, -1.0, 0.0], &[2], &[], 2.0);
    let findings = pixel_jitter_findings(&rec_on_click);
    assert_eq!(findings.len(), 1, "stationary out-and-back twitch on click must still trigger: {findings:?}");
    assert_eq!(findings[0].frame, 2, "{findings:?}");

    // 3. Repeated back-and-forth oscillation (even started on a user input frame): still caught.
    let rec_buzz = record_x_deltas(&[0.0, -1.0, 1.0, -1.0, 1.0, 0.0], &[2], &[], 2.0);
    let findings = pixel_jitter_findings(&rec_buzz);
    assert_eq!(findings.len(), 1, "exact-rect oscillation must still trigger: {findings:?}");
    assert_eq!(findings[0].frame, 2, "{findings:?}");

    // 4. Mid-flight 1-frame backward layout glitch with no user input: still caught.
    let rec_mid = record_x_deltas(&[5.0, 5.0, -1.0, 7.0, 5.0], &[], &[], 2.0);
    let findings = pixel_jitter_findings(&rec_mid);
    assert_eq!(findings.len(), 1, "mid-flight backward glitch without input must trigger: {findings:?}");
    assert_eq!(findings[0].frame, 3, "{findings:?}");

    // 5. Late mid-flight backward glitch AFTER a smooth retarget turnaround already consumed its
    // one-turnaround budget: turnaround passes, late glitch is caught.
    let rec_late = record_x_deltas(&[5.0, 2.0, -1.20, 2.64, 6.48, 8.0, 8.0, -1.0, 9.0, 8.0], &[2], &[], 2.0);
    let findings = pixel_jitter_findings(&rec_late);
    assert_eq!(findings.len(), 1, "late mid-flight glitch after retarget must trigger: {findings:?}");
    assert_eq!(findings[0].frame, 8, "only the late glitch (frame 8) should fire: {findings:?}");
}