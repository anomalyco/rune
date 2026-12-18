use std::time::Duration;

use rune_present::pacing::frame_cap::{FrameCap, FrameCapDecision, STEERED_IDLE};

use super::*;
use crate::el::PassiveShapeMode;
use crate::frame::clock::FrameClock;
use crate::frame::host_step::{self, Acquire, FrameHost, Gate, Outcome, RenderPrep, StepInfo};
use crate::platform::web_math::{WebDrawKind, handover_machine::web_wants_frame, web_frame_gate};
use crate::render::Instance;
use crate::runtime::{AnimSource, RuntimeCore};
use crate::time::Instant;
use crate::window::{Presented, Rest, RestEffect, RestEvent, rest};
use crate::{
    Color, Cx, El, Env, KeyboardCurve, Runtime, ScrollSpec, TextEdit, TextStyle, col, el,
    text_input,
};

const INTER: &[u8] = include_bytes!("../../../assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../assets/IBMPlexMono-Regular.ttf");

fn pinned_text() -> crate::text::TextSystem {
    let mut text = crate::text::TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    text.set_respect_user_font_smoothing(false);
    text
}

struct NoteState {
    edit: TextEdit,
    blink: bool,
    dot_lit: bool,
    dot_x: f32,
    flip_dot_on_poll: bool,
    shift_dot_on_poll: Option<f32>,
}

fn note_poll(s: &mut NoteState, _: f64, tx: &mut crate::Tx) -> bool {
    if std::mem::take(&mut s.flip_dot_on_poll) {
        s.dot_lit = !s.dot_lit;
        tx.instant();
        return true;
    }
    if let Some(next_x) = s.shift_dot_on_poll.take() {
        s.dot_x = next_x;
        tx.instant();
        return true;
    }
    false
}

fn note_view(s: &NoteState, _: &mut Cx<NoteState>) -> El {
    let dot_color = if s.dot_lit { Color::WHITE } else { Color::BLACK };
    col()
        .key("root")
        .size(320.0, 160.0)
        .child(el().key("dot").size(1.0, 1.0).offset(s.dot_x, 0.0).fill(dot_color))
        .child(
            col()
                .key("scroll")
                .size(320.0, 140.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    text_input(&s.edit, TextStyle::new(12.0, 400.0).mono())
                        .key("note")
                        .label("note")
                        .w(280.0)
                        .viewport_text_fill(false)
                        .caret(Color::WHITE, Color::BLACK)
                        .caret_blink(s.blink)
                        .on_edit(|st: &mut NoteState| &mut st.edit),
                ),
        )
}

fn make_long_note(lines: usize) -> String {
    (0..lines).map(|i| format!("line {i:05} ok")).collect::<Vec<_>>().join("\n")
}

fn make_note_runtime(start: Instant, lines: usize, blink: bool) -> Runtime<NoteState> {
    let mut edit = TextEdit::new(make_long_note(lines));
    edit.set_selection(0, 0);
    edit.focused = true;
    let state = NoteState {
        edit,
        blink,
        dot_lit: false,
        dot_x: 0.0,
        flip_dot_on_poll: false,
        shift_dot_on_poll: None,
    };
    let mut rt = Runtime::with_text(state, note_view, (320.0, 160.0), Env::new(true, 1.0), pinned_text());
    rt.poll = Some(note_poll);
    rt.set_system_reduced_motion(false);
    rt.set_system_caret_blink(if blink { Some((0.50, 0.50)) } else { None });
    rt.window_focus(true);
    rt.set_live_visible(true);
    rt.wall_start = Some(start);
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.set_srgb_blend(true);
    rt
}

fn seek_runtime_clock(rt: &mut Runtime<NoteState>, start: Instant, at: Instant) {
    if let Some(clock) = rt.frame.test_clock_mut() {
        clock.seek(at.saturating_duration_since(start).as_secs_f64());
    }
}

fn surface_config(width: u32, height: u32) -> rune_gpu::SurfaceConfiguration {
    rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8Unorm,
        width,
        height,
        present_mode: rune_gpu::PresentMode::Fifo,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: Vec::new(),
        color_space: Default::default(),
    }
}

fn simulate_gpu_upload(core: &mut RuntimeCore) {
    core.text.atlas.dirty = None;
    for p in &mut core.text.atlas.pages { p.dirty = None; }
    let _ = core.text.atlas.take_fills();
    for p in &mut core.images.pages { p.dirty = None; }
}

fn shaped_paragraph_count(rt: &Runtime<NoteState>) -> usize {
    let node = rt.core().tree.nodes.iter().find(|n| n.named("note")).expect("note input mounted");
    let Some(crate::text::TextLayout::Paragraphs(p)) = node.text_layout() else {
        panic!("expected ParagraphLayout on multiline note");
    };
    p.paragraphs.iter().filter(|q| q.is_shaped()).count()
}

fn assert_instances_bit_exact(actual: &RuntimeCore, expected: &RuntimeCore, label: &str) {
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&actual.instances),
        bytemuck::cast_slice::<Instance, u8>(&expected.instances),
        "{label}: instances differ (actual len={}, expected len={})",
        actual.instances.len(),
        expected.instances.len(),
    );
}

/// Deterministic, clock-injected stand-in for `platform::web::frame::WebFrameHost` exercising
/// `web_quiet_candidate`, `web_frame_unchanged`, `classify_web_presented_record`, `Presented`,
/// `FrameCap`, and `Rest` through `frame::host_step::run`.
struct MockWebTextFillHost {
    rt: Runtime<NoteState>,
    clock: FrameClock,
    config: rune_gpu::SurfaceConfiguration,
    last_presented: Option<Presented>,
    frame_touch: WebFrameTouch,
    touch: WebFrameTouch,
    frame_cap: FrameCap,
    rest: Rest,
    start: Instant,
    step_at: Instant,
    srgb_blend: bool,
    checking_gpu: bool,
    compositor_draws_own: bool,
    compositor_animating: bool,
    in_canvas_visible: bool,
    in_canvas_dirty: bool,
    in_canvas_animating: bool,
    has_pending_native_view_focus: bool,
    urgent_frame: bool,
    redraw_requested: bool,
    gpu_draws: u32,
    skipped_frames: u32,
    rest_give_backs: u32,
    rest_soft_trims: u32,
    after_presented_delivered: u32,
}

impl MockWebTextFillHost {
    fn new(start: Instant, lines: usize, blink: bool, frame_cap: FrameCap) -> Self {
        Self {
            rt: make_note_runtime(start, lines, blink),
            clock: FrameClock::new(start),
            config: surface_config(320, 160),
            last_presented: None,
            frame_touch: WebFrameTouch::Full,
            touch: WebFrameTouch::Untouched,
            frame_cap,
            rest: Rest::default(),
            start,
            step_at: start,
            srgb_blend: true,
            checking_gpu: false,
            compositor_draws_own: false,
            compositor_animating: false,
            in_canvas_visible: false,
            in_canvas_dirty: false,
            in_canvas_animating: false,
            has_pending_native_view_focus: false,
            urgent_frame: false,
            redraw_requested: true,
            gpu_draws: 0,
            skipped_frames: 0,
            rest_give_backs: 0,
            rest_soft_trims: 0,
            after_presented_delivered: 0,
        }
    }

    fn run_at(&mut self, at: Instant) -> Outcome {
        self.step_at = at;
        seek_runtime_clock(&mut self.rt, self.start, at);
        self.redraw_requested = false;
        host_step::run(self)
    }

    fn step_rest(&mut self, event: RestEvent) {
        for effect in rest::step(&mut self.rest, event) {
            match effect {
                RestEffect::TrimUnused => self.rest_soft_trims += 1,
                RestEffect::GiveBackUnused | RestEffect::GiveBackAll => self.rest_give_backs += 1,
            }
        }
    }
}

impl FrameHost for MockWebTextFillHost {
    type Drawable = ();
    type Prepared = ();

    fn gate(&mut self) -> Gate {
        let touch = self.frame_touch.take();
        self.touch = touch;
        let rt = self.rt.core();
        let quiet = web_quiet_candidate(WebQuietGate {
            draw: WebDrawKind::Gpu,
            touch,
            pose_only: false,
            has_valid_presented: Presented::is_valid(&self.last_presented),
            has_shown_presented: Presented::has_shown(&self.last_presented),
            text_fill_only_animating: rt.text_fill_only_animating(),
            frame_cap_urgent: self.frame_cap.is_urgent(),
            checking_gpu: self.checking_gpu,
            compositor_draws_own: self.compositor_draws_own,
            compositor_animating: self.compositor_animating,
            in_canvas_dirty: self.in_canvas_dirty,
            in_canvas_visible: self.in_canvas_visible,
            has_pending_native_view_focus: self.has_pending_native_view_focus,
            srgb_matches: self.srgb_blend == rt.srgb_blend(),
            has_busy_retained: rt.has_busy_retained_layers(),
            wants_pending_pose_arm: rt.wants_pending_pose_arm(),
            has_pending_input: rt.has_pending_input(),
            keys_queued: rt.keys_queued(),
            drag_ends_pending: rt.drag_ends_pending(),
            live_pending: rt.live_pending(),
            urgent_frame: rt.host.urgent_frame,
            families_behind: rt.text.families_behind(),
            async_fallbacks_ready: rt.text.async_fallbacks_ready(),
            stale: rt.stale(),
            has_window_frame: rt.host.window_frame.is_some(),
            has_window_opacity: rt.host.window_opacity.is_some(),
            has_pending_captures: rt.has_pending_frame_captures()
                || rt.has_pending_subtree_captures(),
            has_pending_after_presented: rt.has_pending_after_presented(),
        });
        web_frame_gate(false, WebDrawKind::Gpu, quiet)
    }

    fn step_quiet(&mut self) -> StepInfo {
        RuntimeCore::with_passive_shape_mode_in(
            self, |h| h.rt.core_mut(), PassiveShapeMode::Hold, Self::step_runtime,
        )
    }

    fn on_quiet_will_draw(&mut self) {
        let _ = self.rt.core_mut().repaint_dirty_versioned_shapes();
    }

    fn is_unchanged(&mut self, info: &StepInfo) -> bool {
        let rt = self.rt.core();
        let touch = if self.frame_touch.is_untouched() { self.touch } else { WebFrameTouch::Full };
        web_frame_unchanged(
            self.last_presented.as_ref(),
            rt,
            &self.config,
            WebUnchangedInput {
                looped: false,
                pose_only: false,
                touch,
                animating: info.animating,
                in_canvas_animating: self.in_canvas_animating,
                in_canvas_visible: self.in_canvas_visible,
                in_canvas_dirty: self.in_canvas_dirty,
                checking_gpu: self.checking_gpu,
                compositor_draws_own: self.compositor_draws_own,
                compositor_animating: self.compositor_animating,
                srgb_matches: self.srgb_blend == rt.srgb_blend(),
                urgent_frame: self.urgent_frame,
                has_pending_native_view_focus: self.has_pending_native_view_focus,
            },
        )
    }

    fn on_unchanged(&mut self, info: &StepInfo) {
        self.skipped_frames += 1;
        self.rt.core_mut().restore_unchanged_upload_prefix();
        let _ = self.rt.core_mut().apply_pending_cold_trim();
        let now = self.step_at;
        let rt = self.rt.core();
        let wants = web_wants_frame(
            info.animating, rt.has_pending_input(), rt.live_pending(), self.compositor_animating,
        );
        let urgent = self.urgent_frame
            || rt.has_pending_frame_captures()
            || rt.has_pending_after_presented();
        let active = info.animating
            || wants
            || urgent
            || rt.retained_present_animating()
            || rt.has_pending_input()
            || !self.frame_touch.is_untouched();
        if active {
            Presented::clear_valid(&mut self.last_presented);
            self.frame_cap.note_unchanged_active(now);
            for event in rest::after_draw_events(now, false) {
                self.step_rest(event);
            }
            if urgent {
                self.frame_cap.clear_deferred();
                self.redraw_requested = true;
            } else if matches!(self.frame_cap.request_at(now), FrameCapDecision::Allow) {
                self.redraw_requested = true;
            }
        } else {
            if !self.compositor_animating
                && !self.checking_gpu
                && !rt.stale()
                && rt.host.window_frame.is_none()
                && !rt.has_busy_retained_layers()
                && !self.compositor_draws_own
            {
                Presented::mark_valid(&mut self.last_presented);
            } else {
                self.last_presented = None;
            }
            self.frame_cap.clear_deferred();
        }
    }

    fn acquire(&mut self) -> Acquire<()> { Acquire::Ready(()) }

    fn step_runtime(&mut self) -> StepInfo {
        let (core, mut app) = self.rt.split_mut();
        let (animating, dt) =
            self.clock.advance_core(core, &mut app, self.step_at, self.compositor_animating);
        self.urgent_frame = self.rt.core_mut().take_urgent_frame();
        let animating = animating || self.in_canvas_animating;
        StepInfo { runtime_animating: animating, animating, dt, update_ms: 0.0, presents_at: None }
    }

    fn prepare_render(&mut self, (): (), _info: &mut StepInfo) -> RenderPrep<()> {
        simulate_gpu_upload(self.rt.core_mut());
        RenderPrep::Ready(())
    }

    fn render(&mut self, (): &mut (), _info: &StepInfo) -> bool { self.compositor_animating }

    fn submit_and_present(&mut self, (): (), _info: &StepInfo) -> Instant {
        self.gpu_draws += 1;
        self.step_at
    }

    fn present_targets(&mut self) -> (Option<&mut FrameClock>, &mut RuntimeCore) {
        (Some(&mut self.clock), self.rt.core_mut())
    }

    fn settle(&mut self, submitted: Instant, info: &StepInfo) {
        let rt = self.rt.core();
        match classify_web_presented_record(WebPresentedRecordInput {
            drawn: true,
            animating: info.animating,
            text_fill_only_animating: rt.text_fill_only_animating(),
            in_canvas_animating: self.in_canvas_animating,
            in_canvas_visible: self.in_canvas_visible,
            in_canvas_dirty: self.in_canvas_dirty,
            comp_animating: self.compositor_animating,
            compositor_draws_own: self.compositor_draws_own,
            checking_gpu: self.checking_gpu,
            stale: rt.stale(),
            has_window_frame: rt.host.window_frame.is_some(),
            has_window_opacity: rt.host.window_opacity.is_some(),
            pose_only: false,
            has_busy_retained: rt.has_busy_retained_layers(),
            has_pending_input: rt.has_pending_input(),
            keys_queued: rt.keys_queued(),
            drag_ends_pending: rt.drag_ends_pending(),
            live_pending: rt.live_pending(),
            families_behind: rt.text.families_behind(),
            async_fallbacks_ready: rt.text.async_fallbacks_ready(),
            has_pending_captures: rt.has_pending_frame_captures()
                || rt.has_pending_subtree_captures(),
            has_pending_after_presented: rt.has_pending_after_presented(),
            has_pending_native_view_focus: self.has_pending_native_view_focus,
            wants_pending_pose_arm: rt.wants_pending_pose_arm(),
        }) {
            WebPresentedRecord::RecordResting => Presented::record_core(
                &mut self.last_presented, rt, &self.config, self.compositor_draws_own,
            ),
            WebPresentedRecord::RecordTextFillShown => Presented::record_shown_core(
                &mut self.last_presented, rt, &self.config, self.compositor_draws_own,
            ),
            WebPresentedRecord::Clear => self.last_presented = None,
        }
        self.frame_cap.note_presented(self.step_at, submitted);
        for event in rest::after_draw_events(submitted.max(self.step_at), false) {
            self.step_rest(event);
        }
        for id in self.rt.core_mut().take_after_presented() {
            self.rt.core_mut().answer_after_presented(id, crate::PresentedOutcome::Presented(None));
            self.after_presented_delivered += 1;
        }
        let rt = self.rt.core();
        let wants = web_wants_frame(
            info.animating, rt.has_pending_input(), rt.live_pending(), self.compositor_animating,
        );
        let urgent = self.urgent_frame
            || rt.has_pending_frame_captures()
            || rt.has_pending_after_presented();
        if urgent {
            self.frame_cap.clear_deferred();
            self.redraw_requested = true;
        } else if wants || !self.frame_touch.is_untouched() {
            if matches!(self.frame_cap.request_at(submitted), FrameCapDecision::Allow) {
                self.redraw_requested = true;
            }
        } else {
            self.frame_cap.clear_deferred();
        }
    }
}

// Suite 1: Multi-paragraph offscreen text fill + 500 ms hard caret blink

#[test]
fn text_fill_pause_skips_unchanged_frames_across_caret_blinks() {
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let start = crate::time::now();
    let lines = 12_000;
    let mut host = MockWebTextFillHost::new(start, lines, true, FrameCap::default());
    let mut reference = make_note_runtime(start, lines, true);
    let mut ref_clock = FrameClock::new(start);
    let step_ref = |r: &mut Runtime<NoteState>, c: &mut FrameClock, at: Instant| {
        seek_runtime_clock(r, start, at);
        let (core, mut app) = r.split_mut();
        let _ = c.advance_core(core, &mut app, at, false);
        c.presented_core(core, at);
    };

    assert_eq!(host.run_at(start), Outcome::Presented);
    step_ref(&mut reference, &mut ref_clock, start);
    assert!(host.rt.core().text_fill_only_animating());
    assert!(Presented::has_shown(&host.last_presented));
    assert!(!Presented::is_valid(&host.last_presented));
    assert_instances_bit_exact(host.rt.core(), reference.core(), "initial frame");

    let shaped_before = shaped_paragraph_count(&host.rt);
    let (mut pause_draws, mut pause_skips, ticks) = (0u32, 0u32, 150u32);
    for i in 1..=ticks {
        let now = start + Duration::from_millis(u64::from(i) * 16);
        let outcome = host.run_at(now);
        step_ref(&mut reference, &mut ref_clock, now);
        match outcome {
            Outcome::Unchanged => pause_skips += 1,
            Outcome::Presented => pause_draws += 1,
            other => panic!("unexpected outcome {other:?} at tick {i}"),
        }
        assert_instances_bit_exact(
            host.rt.core(),
            reference.core(),
            &format!("tick {i} ({outcome:?})"),
        );
    }

    let shaped_after = shaped_paragraph_count(&host.rt);
    assert!(shaped_after > shaped_before, "text fill must advance ({shaped_before} -> {shaped_after})");
    assert!((3..=6).contains(&pause_draws), "expected 4-5 caret blinks over 2.4 s, got {pause_draws}");
    assert!(pause_skips * 100 > ticks * 95, "expected >95% skip rate ({pause_skips}/{ticks})");

    let edit_at = start + Duration::from_millis(u64::from(ticks + 1) * 16);
    host.rt.update(|s, _| s.edit.insert("!"));
    host.frame_touch.mark_full();
    reference.update(|s, _| s.edit.insert("!"));
    assert_eq!(host.run_at(edit_at), Outcome::Presented);
    step_ref(&mut reference, &mut ref_clock, edit_at);
    assert_instances_bit_exact(host.rt.core(), reference.core(), "post-pause edit");
}

#[test]
fn text_fill_completion_promotes_presented_and_stops_raf() {
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let start = crate::time::now();
    let mut host = MockWebTextFillHost::new(start, 2_500, false, FrameCap::default());

    assert_eq!(host.run_at(start), Outcome::Presented);
    assert_eq!(host.gpu_draws, 1);
    assert!(host.rt.core().text_fill_only_animating());
    assert!(Presented::has_shown(&host.last_presented) && !Presented::is_valid(&host.last_presented));
    assert!(host.redraw_requested);

    let mut tick = 1u64;
    while host.redraw_requested && tick <= 600 {
        let outcome = host.run_at(start + Duration::from_millis(tick * 16));
        assert_eq!(outcome, Outcome::Unchanged, "unchanged tick {tick} must skip");
        tick += 1;
    }

    assert!(!host.rt.core().animating && !host.rt.core().text_fill_only_animating());
    assert!(!host.redraw_requested && !host.frame_cap.deferred(), "rAF must stop on completion");
    assert!(Presented::is_valid(&host.last_presented), "completion must promote shown -> valid");
    assert_eq!(host.gpu_draws, 1, "completion must not submit a redundant GPU frame");
    assert!(host.skipped_frames >= 1);
}

// Suite 2: 1-pixel visual change & commit.dirty / relayout fail-closed

#[test]
fn one_pixel_visual_change_and_stale_flags_fail_closed_during_text_fill() {
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let start = crate::time::now();
    let mut host = MockWebTextFillHost::new(start, 8_000, false, FrameCap::default());

    assert_eq!(host.run_at(start), Outcome::Presented);
    assert!(host.rt.core().text_fill_only_animating());
    assert_eq!(host.run_at(start + Duration::from_millis(16)), Outcome::Unchanged);

    // 1x1 pixel color change during Gate::QuietTimer poll -> detected by 128-bit digest.
    host.rt.state.flip_dot_on_poll = true;
    assert_eq!(host.run_at(start + Duration::from_millis(32)), Outcome::Presented);
    assert!(host.rt.core().text_fill_only_animating());

    // 1-pixel offset shift via poll + tx.instant() on a Gate::QuietTimer tick (zero layout or
    // spring animation change) -> detected purely by the 128-bit instance digest.
    host.rt.state.shift_dot_on_poll = Some(1.0);
    assert_eq!(host.run_at(start + Duration::from_millis(48)), Outcome::Presented);
    assert!(host.rt.core().text_fill_only_animating());

    let base = WebUnchangedInput {
        looped: false,
        pose_only: false,
        touch: WebFrameTouch::Untouched,
        animating: true,
        in_canvas_animating: false,
        in_canvas_visible: false,
        in_canvas_dirty: false,
        checking_gpu: false,
        compositor_draws_own: false,
        compositor_animating: false,
        srgb_matches: true,
        urgent_frame: false,
        has_pending_native_view_focus: false,
    };
    host.rt.core_mut().commit.dirty = true;
    assert!(!web_frame_unchanged(host.last_presented.as_ref(), host.rt.core(), &host.config, base));
    host.rt.core_mut().commit.dirty = false;

    host.rt.core_mut().set_relayout_for_test(true);
    assert!(!web_frame_unchanged(host.last_presented.as_ref(), host.rt.core(), &host.config, base));
    host.rt.core_mut().set_relayout_for_test(false);

    host.rt.core_mut().text.atlas.dirty = Some((0, 4));
    assert!(!web_frame_unchanged(host.last_presented.as_ref(), host.rt.core(), &host.config, base));
    host.rt.core_mut().text.atlas.dirty = None;
    assert!(web_frame_unchanged(host.last_presented.as_ref(), host.rt.core(), &host.config, base));
}

// Suite 3: All transition disqualifiers

#[test]
fn transition_disqualifiers_fail_closed_in_gate_unchanged_and_settle() {
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let g = WebQuietGate {
        draw: WebDrawKind::Gpu,
        touch: WebFrameTouch::Untouched,
        pose_only: false,
        has_valid_presented: false,
        has_shown_presented: true,
        text_fill_only_animating: true,
        frame_cap_urgent: false,
        checking_gpu: false,
        compositor_draws_own: false,
        compositor_animating: false,
        in_canvas_dirty: false,
        in_canvas_visible: false,
        has_pending_native_view_focus: false,
        srgb_matches: true,
        has_busy_retained: false,
        wants_pending_pose_arm: false,
        has_pending_input: false,
        keys_queued: false,
        drag_ends_pending: false,
        live_pending: false,
        urgent_frame: false,
        families_behind: false,
        async_fallbacks_ready: false,
        stale: false,
        has_window_frame: false,
        has_window_opacity: false,
        has_pending_captures: false,
        has_pending_after_presented: false,
    };
    assert!(web_quiet_candidate(g));
    for (name, bad) in [
        ("non-gpu", WebQuietGate { draw: WebDrawKind::Cpu, ..g }),
        ("touch full", WebQuietGate { touch: WebFrameTouch::Full, ..g }),
        ("touch scroll", WebQuietGate { touch: WebFrameTouch::ScrollOnly, ..g }),
        ("pose_only", WebQuietGate { pose_only: true, ..g }),
        ("no shown", WebQuietGate { has_shown_presented: false, ..g }),
        ("not text_fill_only", WebQuietGate { text_fill_only_animating: false, ..g }),
        ("frame_cap_urgent", WebQuietGate { frame_cap_urgent: true, ..g }),
        ("checking_gpu", WebQuietGate { checking_gpu: true, ..g }),
        ("compositor_draws_own", WebQuietGate { compositor_draws_own: true, ..g }),
        ("compositor_animating", WebQuietGate { compositor_animating: true, ..g }),
        ("in_canvas_dirty", WebQuietGate { in_canvas_dirty: true, ..g }),
        ("in_canvas_visible", WebQuietGate { in_canvas_visible: true, ..g }),
        ("native_view_focus", WebQuietGate { has_pending_native_view_focus: true, ..g }),
        ("srgb mismatch", WebQuietGate { srgb_matches: false, ..g }),
        ("busy_retained", WebQuietGate { has_busy_retained: true, ..g }),
        ("wants_pose_arm", WebQuietGate { wants_pending_pose_arm: true, ..g }),
        ("pending_input", WebQuietGate { has_pending_input: true, ..g }),
        ("keys_queued", WebQuietGate { keys_queued: true, ..g }),
        ("drag_ends_pending", WebQuietGate { drag_ends_pending: true, ..g }),
        ("live_pending", WebQuietGate { live_pending: true, ..g }),
        ("urgent_frame", WebQuietGate { urgent_frame: true, ..g }),
        ("families_behind", WebQuietGate { families_behind: true, ..g }),
        ("async_fallbacks", WebQuietGate { async_fallbacks_ready: true, ..g }),
        ("stale", WebQuietGate { stale: true, ..g }),
        ("window_frame", WebQuietGate { has_window_frame: true, ..g }),
        ("window_opacity", WebQuietGate { has_window_opacity: true, ..g }),
        ("captures", WebQuietGate { has_pending_captures: true, ..g }),
        ("after_presented", WebQuietGate { has_pending_after_presented: true, ..g }),
    ] {
        assert!(!web_quiet_candidate(bad), "web_quiet_candidate must reject {name}");
    }

    let r = WebPresentedRecordInput {
        drawn: true,
        animating: true,
        text_fill_only_animating: true,
        in_canvas_animating: false,
        in_canvas_visible: false,
        in_canvas_dirty: false,
        comp_animating: false,
        compositor_draws_own: false,
        checking_gpu: false,
        stale: false,
        has_window_frame: false,
        has_window_opacity: false,
        pose_only: false,
        has_busy_retained: false,
        has_pending_input: false,
        keys_queued: false,
        drag_ends_pending: false,
        live_pending: false,
        families_behind: false,
        async_fallbacks_ready: false,
        has_pending_captures: false,
        has_pending_after_presented: false,
        has_pending_native_view_focus: false,
        wants_pending_pose_arm: false,
    };
    assert_eq!(classify_web_presented_record(r), WebPresentedRecord::RecordTextFillShown);
    assert_eq!(
        classify_web_presented_record(WebPresentedRecordInput {
            animating: false, text_fill_only_animating: false, ..r
        }),
        WebPresentedRecord::RecordResting,
    );
    for (name, bad) in [
        ("not drawn", WebPresentedRecordInput { drawn: false, ..r }),
        ("in_canvas_animating", WebPresentedRecordInput { in_canvas_animating: true, ..r }),
        ("in_canvas_visible", WebPresentedRecordInput { in_canvas_visible: true, ..r }),
        ("compositor_draws_own", WebPresentedRecordInput { compositor_draws_own: true, ..r }),
        ("comp_animating", WebPresentedRecordInput { comp_animating: true, ..r }),
        ("checking_gpu", WebPresentedRecordInput { checking_gpu: true, ..r }),
        ("families_behind", WebPresentedRecordInput { families_behind: true, ..r }),
        ("has_pending_captures", WebPresentedRecordInput { has_pending_captures: true, ..r }),
        ("after_presented", WebPresentedRecordInput { has_pending_after_presented: true, ..r }),
        ("window_opacity", WebPresentedRecordInput { has_window_opacity: true, ..r }),
    ] {
        assert_eq!(classify_web_presented_record(bad), WebPresentedRecord::Clear, "clear on {name}");
    }

    let start = crate::time::now();
    // 50_000 lines keeps lazy text fill active across all disqualifier ticks on Apple Silicon after #9446's lazy glyph masks and ASCII breaker speedup.
    let mut host = MockWebTextFillHost::new(start, 50_000, false, FrameCap::default());
    assert_eq!(host.run_at(start), Outcome::Presented);
    let mut t = start + Duration::from_millis(16);
    assert_eq!(host.run_at(t), Outcome::Unchanged);

    // Focus change, scroll, resize, after_presented, capture_frame, compositor, and in_canvas.
    host.rt.window_focus(false);
    host.frame_touch.mark_full();
    t += Duration::from_millis(16);
    assert_eq!(host.run_at(t), Outcome::Presented);

    host.frame_touch.mark_scroll();
    t += Duration::from_millis(16);
    assert_eq!(host.run_at(t), Outcome::Presented);

    host.rt.set_viewport((360.0, 180.0), 1.0);
    host.config = surface_config(360, 180);
    host.frame_touch.mark_full();
    t += Duration::from_millis(16);
    assert_eq!(host.run_at(t), Outcome::Presented);

    host.rt.update(|_, tx| tx.after_presented(|_: &mut NoteState, _, _| {}));
    t += Duration::from_millis(16);
    assert_eq!(host.run_at(t), Outcome::Presented);
    assert_eq!(host.after_presented_delivered, 1);

    host.rt.update(|_, tx| tx.capture_frame(|_: &mut NoteState, _, _| {}));
    t += Duration::from_millis(16);
    assert_eq!(host.run_at(t), Outcome::Presented);
    let _ = host.rt.core_mut().take_frame_captures();

    host.compositor_draws_own = true;
    t += Duration::from_millis(16);
    assert_eq!(host.run_at(t), Outcome::Presented);
    assert!(host.last_presented.is_none());
    host.compositor_draws_own = false;

    t += Duration::from_millis(16);
    assert_eq!(host.run_at(t), Outcome::Presented);
    assert!(Presented::has_shown(&host.last_presented));
    host.in_canvas_visible = true;
    t += Duration::from_millis(16);
    assert_eq!(host.run_at(t), Outcome::Presented);
}

// Suite 4: Exhaustive AnimSource + unflagged animating matrix

#[test]
fn anim_source_matrix_and_unflagged_sources_clear_text_fill_only_animating() {
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let start = crate::time::now();
    let mut host = MockWebTextFillHost::new(start, 6_000, false, FrameCap::default());
    assert_eq!(host.run_at(start), Outcome::Presented);
    assert!(host.rt.core().text_fill_only_animating());

    const ALL_SOURCES: [(&str, u16); 14] = [
        ("TRACKS", AnimSource::TRACKS),
        ("GROWTH", AnimSource::GROWTH),
        ("SCROLL", AnimSource::SCROLL),
        ("REVEAL", AnimSource::REVEAL),
        ("LOOP", AnimSource::LOOP),
        ("SCALE_SETTLE", AnimSource::SCALE_SETTLE),
        ("VIDEO", AnimSource::VIDEO),
        ("TEXT_FLIGHT", AnimSource::TEXT_FLIGHT),
        ("LIVE", AnimSource::LIVE),
        ("VIRTUAL_FILL", AnimSource::VIRTUAL_FILL),
        ("TEXT_FILL", AnimSource::TEXT_FILL),
        ("ICON_ANIM", AnimSource::ICON_ANIM),
        ("SHADER_CLOCK", AnimSource::SHADER_CLOCK),
        ("CARET_PULSE", AnimSource::CARET_PULSE),
    ];
    for (name, bit) in ALL_SOURCES {
        host.rt.core_mut().set_anim_state_for_test(true, bit, false);
        assert_eq!(
            host.rt.core().text_fill_only_animating(),
            bit == AnimSource::TEXT_FILL,
            "single AnimSource::{name}"
        );
        if bit != AnimSource::TEXT_FILL {
            host.rt.core_mut().set_anim_state_for_test(true, AnimSource::TEXT_FILL | bit, false);
            assert!(!host.rt.core().text_fill_only_animating(), "TEXT_FILL | {name}");
        }
    }

    host.rt.core_mut().set_anim_state_for_test(true, 0, false);
    assert!(!host.rt.core().text_fill_only_animating());
    host.rt.core_mut().set_anim_state_for_test(false, AnimSource::TEXT_FILL, false);
    assert!(!host.rt.core().text_fill_only_animating());
    host.rt.core_mut().set_anim_state_for_test(true, AnimSource::TEXT_FILL, true);
    assert!(!host.rt.core().text_fill_only_animating());

    // Live unflagged animation source (keyboard inset) clears text_fill_only_animating through step.
    host.rt.animate_keyboard_inset(240.0, 0.25, KeyboardCurve::Linear);
    host.frame_touch.mark_full();
    assert_eq!(host.run_at(start + Duration::from_millis(16)), Outcome::Presented);
    assert!(host.rt.core().animating && !host.rt.core().text_fill_only_animating());
}

// Suite 5: FrameCap (ambient_fps / unfocused_fps) pacing + >2.5 s unfocused Rest

#[test]
fn frame_cap_paces_skipped_text_fill_and_preserves_rest_past_two_point_five_seconds() {
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let start = crate::time::now();
    let ambient = Duration::from_millis(100);
    let unfocused = Duration::from_millis(250);
    let mut cap = FrameCap::new(Some(ambient), Some(unfocused), true);

    let _ = cap.note_input(start);
    cap.note_presented(start, start);
    assert_eq!(cap.request_at(start + Duration::from_millis(16)), FrameCapDecision::Allow);

    // Skipped active ticks advance last_frame without SteeringEvent::Presented so ambient_fps
    // engages after STEERED_IDLE with period/4 phase lock: 620 ms is within 25 ms of the 600 ms
    // target (500 ms + 100 ms), so the phase-locked anchor snaps to 600 ms (next due = 700 ms).
    cap.note_unchanged_active(start + Duration::from_millis(500));
    let after_idle = start + STEERED_IDLE + Duration::from_millis(20);
    cap.note_unchanged_active(after_idle);
    assert_eq!(
        cap.request_at(after_idle + Duration::from_millis(16)),
        FrameCapDecision::Defer { until: start + Duration::from_millis(700) },
    );
    // Landing 15 ms (<= period/4 = 25 ms) past 700 ms preserves the 700 ms anchor -> 800 ms.
    let jittered = start + Duration::from_millis(715);
    cap.note_unchanged_active(jittered);
    assert_eq!(
        cap.request_at(jittered + Duration::from_millis(1)),
        FrameCapDecision::Defer { until: start + Duration::from_millis(800) },
    );
    // Landing 40 ms (> period/4 = 25 ms) past 800 ms resets the anchor to 840 ms -> 940 ms.
    let stalled = start + Duration::from_millis(840);
    cap.note_unchanged_active(stalled);
    assert_eq!(
        cap.request_at(stalled + Duration::from_millis(1)),
        FrameCapDecision::Defer { until: start + Duration::from_millis(940) },
    );

    // Unfocused host runs skipped active text fill > 2.5 s at 4 fps: Rest stays Drawing (0 give-backs).
    let mut host_cap = FrameCap::new(Some(ambient), Some(unfocused), false);
    // 50_000 lines keeps lazy text fill active past 11 1.5 ms budget frames on Apple Silicon after #9446's lazy glyph masks and ASCII breaker speedup.
    let mut host = MockWebTextFillHost::new(start, 50_000, false, host_cap);
    assert_eq!(host.run_at(start), Outcome::Presented);
    assert_eq!(host.rest_give_backs, 0);

    let mut now = start;
    for _ in 0..11 {
        now += unfocused; // 11 * 250 ms = 2.75 s > REST_AFTER (2.0 s)
        assert!(host.frame_cap.take_due(now));
        assert_eq!(host.run_at(now), Outcome::Unchanged);
        assert_eq!(host.rest_give_backs, 0);
        assert!(matches!(host.rest, Rest::Drawing { .. }));
    }
    assert!(now.saturating_duration_since(start) > rest::REST_AFTER);
    assert_eq!(host.rest_soft_trims, 0);

    host.step_rest(RestEvent::Woke { now: now + rest::REST_AFTER });
    assert_eq!(host.rest_give_backs, 1);

    host_cap.arm_urgent();
    assert!(host_cap.is_urgent());
    host_cap.note_unchanged_active(now);
    assert!(!host_cap.is_urgent());
}