use std::time::Duration;

use super::*;
use crate::el::{icon, text, text_input};
use crate::live::Live;
use crate::memo::memo;
use crate::render::KIND_GLYPH;
use crate::runtime::AnimSource;
use crate::text::Icon;
use crate::{AnimLoop, AnimPlayback, Color, Cycle, InlineIcon, PillStyle, TextEdit, TextStyle};

static RAMP_ICON: Icon = Icon {
    name: "icon-playback-ramp",
    view: 24.0,
    body: r#"<rect x="2" y="2" width="20" height="20" fill="currentColor"><animate attributeName="opacity" values="0.1;1.0" dur="0.4s" repeatCount="1" fill="freeze"/></rect>"#,
};

static SPIN_ICON: Icon = Icon {
    name: "icon-playback-spin",
    view: 24.0,
    body: r#"<rect x="10" y="2" width="4" height="10" rx="2" fill="currentColor"><animateTransform attributeName="transform" type="rotate" from="0 12 12" to="360 12 12" dur="0.5s" repeatCount="indefinite"/></rect>"#,
};

fn set_wall_clock<S: 'static>(rt: &mut Runtime<S>, secs: f64) {
    rt.wall_start = Some(crate::time::now() - Duration::from_secs_f64(secs));
}

fn icon_glyph_indices<S: 'static>(rt: &Runtime<S>) -> Vec<usize> {
    rt.instances
        .iter()
        .enumerate()
        .filter_map(|(i, q)| (q.params[1] == KIND_GLYPH).then_some(i))
        .collect()
}

#[test]
fn icon_playback_play_pause_mid_flight_reverse_restart_and_loop_step_parity() {
    struct S {
        playback: AnimPlayback,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        el().key("root").size(64.0, 64.0).child(
            icon(&RAMP_ICON, 24.0)
                .key("ic")
                .color(Color::WHITE)
                .icon_playback(s.playback),
        )
    }

    let mut rt = Runtime::new(S { playback: AnimPlayback::play().once() }, view, (64.0, 64.0), Env::new(true, 1.0));
    set_wall_clock(&mut rt, 0.0);
    assert!(!rt.frame(0.0), "30 Hz playing icon sleeps on timer wake");
    let due1 = rt.wake_deadline().expect("playing icon arms timer wake");
    assert!((due1 - 1.0 / 30.0).abs() < 1e-3, "expected 30 Hz wake, got {due1}");

    let slot = icon_glyph_indices(&rt)[0];
    let uv0 = rt.instances[slot].uv;
    let paint0 = rt.core().paint_count();

    // Advance on loop_step (zero repaint) and verify UV flips.
    set_wall_clock(&mut rt, 0.1);
    let patched = rt.core_mut().loop_step(0.1).expect("loop_step advances playing icon");
    assert_eq!(patched, vec![slot as u32]);
    let uv_mid = rt.instances[slot].uv;
    assert_ne!(uv_mid, uv0, "playing icon must flip atlas UV");
    assert_eq!(rt.core().paint_count(), paint0, "loop_step skips full repaint");

    // Pause mid-flight: stops waking and holds current pixels without jumping back to 0.
    rt.state.playback = AnimPlayback::paused();
    rt.invalidate();
    set_wall_clock(&mut rt, 0.1);
    assert!(!rt.frame(0.0), "paused icon must not hold display link");
    assert!(rt.wake_deadline().is_none(), "paused icon must not arm timer wake");
    let slot_paused = icon_glyph_indices(&rt)[0];
    let uv_paused = rt.instances[slot_paused].uv;
    assert_eq!(uv_paused, uv_mid, "pausing mid-flight holds current frame without jumping");

    // Advance time while paused: still zero wakes and unchanged UV.
    set_wall_clock(&mut rt, 0.5);
    assert!(!rt.frame(0.4));
    assert!(rt.wake_deadline().is_none());
    assert_eq!(rt.instances[icon_glyph_indices(&rt)[0]].uv, uv_paused);

    // Reverse smoothly from paused mid-flight position (~0.1s) back to 0.0.
    rt.state.playback = AnimPlayback::play().once().reverse();
    rt.invalidate();
    set_wall_clock(&mut rt, 0.5);
    assert!(!rt.frame(0.0));
    assert!(rt.wake_deadline().is_some(), "reversing from mid-flight must arm wake");

    // Step past 0.1s remaining in reverse: reaches 0.0 and stops waking.
    set_wall_clock(&mut rt, 0.7);
    assert!(!rt.frame(0.2));
    assert!(rt.wake_deadline().is_none(), "reverse Once reaching 0.0 must finish and sleep");

    // Restart with a new token replays without unmounting.
    rt.state.playback = AnimPlayback::play().once().restart(1);
    rt.invalidate();
    set_wall_clock(&mut rt, 0.7);
    assert!(!rt.frame(0.0));
    assert!(rt.wake_deadline().is_some(), "new restart token must replay from 0.0");

    // Parity check via loop_step_checked on reverse playback.
    let mut checked = Runtime::new(
        S { playback: AnimPlayback::play().once().reverse().speed(-1.5) },
        view,
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    assert!(!checked.frame(0.0));
    let dt = 1.0 / 30.0 + 0.001;
    assert_eq!(checked.core_mut().loop_step_checked(dt), Err("checked against an ordinary frame"));
    assert!(!checked.frame(dt));
    assert_eq!(checked.core_mut().loop_checked(), Some((0, 0.0)), "reverse loop_step must match ordinary frame");
}

#[test]
fn icon_playback_loop_modes_speed_and_anim_rate_composition() {
    struct S {
        playback: AnimPlayback,
        fps: f32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        el().key("root").size(64.0, 64.0).child(
            icon(&RAMP_ICON, 24.0)
                .key("ic")
                .color(Color::WHITE)
                .icon_anim_fps(s.fps)
                .icon_playback(s.playback),
        )
    }

    // 1. Finite icon forced into Loop at 2x speed with 60 Hz AnimRate stays live well past 0.4s.
    let mut rt = Runtime::new(
        S { playback: AnimPlayback::play().loop_mode(AnimLoop::Loop).speed(2.0), fps: 60.0 },
        view,
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    set_wall_clock(&mut rt, 0.0);
    assert!(!rt.frame(0.0));
    let due = rt.wake_deadline().expect("60 Hz looping icon arms wake");
    assert!((due - 1.0 / 60.0).abs() < 1e-3, "expected 60 Hz wake, got {due}");

    set_wall_clock(&mut rt, 1.5);
    assert!(!rt.frame(1.5));
    assert!(rt.wake_deadline().is_some(), "AnimLoop::Loop on finite clip must stay live past clip duration");

    // 2. PingPong composed with Cycle::DISPLAY_RATE rides display link and matches loop_step_checked.
    let mut pp = Runtime::new(
        S { playback: AnimPlayback::play().ping_pong(), fps: Cycle::DISPLAY_RATE },
        view,
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    assert!(pp.frame(0.0), "PingPong + DISPLAY_RATE rides display link");
    assert_ne!(pp.motion.anim_sources() & AnimSource::ICON_ANIM, 0);
    assert_eq!(pp.core_mut().loop_step_checked(0.05), Err("checked against an ordinary frame"));
    assert!(pp.frame(0.05));
    assert_eq!(pp.core_mut().loop_checked(), Some((0, 0.0)), "PingPong loop_step must match ordinary frame");

    // 3. Indefinite spinner constrained to AnimLoop::Once stops after one 0.5s cycle.
    fn once_spin_view(_: &(), _: &mut Cx<()>) -> El {
        el().key("root").size(64.0, 64.0).child(
            icon(&SPIN_ICON, 24.0)
                .key("spin")
                .color(Color::WHITE)
                .icon_playback(AnimPlayback::play().once()),
        )
    }
    let mut once_rt = Runtime::new((), once_spin_view, (64.0, 64.0), Env::new(true, 1.0));
    assert!(!once_rt.frame(0.0));
    assert!(once_rt.wake_deadline().is_some(), "Once on indefinite spinner is active during first cycle");
    assert!(!once_rt.frame(0.6));
    assert!(once_rt.wake_deadline().is_none(), "Once on indefinite spinner must finish and sleep after 0.5s");
}

#[test]
fn live_icon_progress_scrubs_at_120hz_via_live_only_without_view_rebuilds_and_supports_smooth() {
    struct S {
        progress: Live<f32>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        el().key("root")
            .size(64.0, 64.0)
            .on_pointer_move_local(|s: &mut S, p, tx| {
                s.progress.set((p.x / 64.0).clamp(0.0, 1.0));
                tx.live_only();
            })
            .child(
                icon(&RAMP_ICON, 24.0)
                    .key("ic")
                    .color(Color::WHITE)
                    .live_icon_progress(&s.progress),
            )
    }

    let mut rt = Runtime::new(S { progress: Live::new(0.0) }, view, (64.0, 64.0), Env::new(true, 1.0));
    rt.check_live_only(false);
    assert!(!rt.frame(0.0), "scrubbed icon rests at progress 0.0 with no display-link hold");
    assert!(rt.wake_deadline().is_none(), "scrubbed icon arms no timer wake");
    let commits0 = rt.core().commit.commits;
    let slot0 = icon_glyph_indices(&rt)[0];
    let uv0 = rt.instances[slot0].uv;

    // Drive 120 Hz pointer-move scrubs via Tx::live_only(): zero view rebuilds, atlas UV flips.
    rt.pointer_move(32.0, 32.0);
    assert_eq!(rt.core().commit.commits, commits0, "Tx::live_only scrub must not rebuild view");
    assert!(!rt.frame(1.0 / 120.0), "scrubbed frame settles immediately");
    assert_eq!(rt.core().commit.commits, commits0);
    let uv_half = rt.instances[icon_glyph_indices(&rt)[0]].uv;
    assert_ne!(uv_half, uv0, "scrubbing to 0.5 must update rendered icon quad UV");

    rt.pointer_move(63.0, 32.0);
    assert!(!rt.frame(1.0 / 120.0));
    assert!(rt.state.progress.get() > 0.95, "pointer move inside right edge must update live progress");
    assert_eq!(rt.core().commit.commits, commits0);
    assert!(rt.live_only_events() >= 2, "both 120 Hz scrub moves must take Tx::live_only fast path");
    let uv_full = rt.instances[icon_glyph_indices(&rt)[0]].uv;
    assert_ne!(uv_full, uv_half, "scrubbing near 1.0 must update rendered icon quad UV again");
    assert!(rt.live_only_warnings().is_empty(), "live_icon_progress must emit zero stale-view warnings");

    // Smoothed Live<f32> spring animates smoothly across frames and settles to idle.
    fn smooth_view(s: &S, _: &mut Cx<S>) -> El {
        el().key("root").size(64.0, 64.0).child(
            icon(&RAMP_ICON, 24.0)
                .key("ic")
                .color(Color::WHITE)
                .live_icon_progress(s.progress.smooth(rune_motion::motion::SNAPPY)),
        )
    }
    let mut srt = Runtime::new(S { progress: Live::new(0.0) }, smooth_view, (64.0, 64.0), Env::new(true, 1.0));
    assert!(!srt.frame(0.0));
    let suv0 = srt.instances[icon_glyph_indices(&srt)[0]].uv;
    srt.state.progress.set(1.0);
    assert!(srt.frame(0.016), "smoothed live_icon_progress spring must animate");
    assert_ne!(srt.instances[icon_glyph_indices(&srt)[0]].uv, suv0, "spring step updates icon quad");
    let mut settled = false;
    for _ in 0..120 {
        if !srt.frame(1.0 / 60.0) {
            settled = true;
            break;
        }
    }
    assert!(settled, "smoothed live_icon_progress spring must settle to idle");
}

#[test]
fn reduced_motion_pauses_play_snaps_opt_in_and_honors_explicit_and_live_seeks() {
    struct S {
        playback: AnimPlayback,
        live: Option<Live<f32>>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut ic = icon(&RAMP_ICON, 24.0)
            .key("ic")
            .color(Color::WHITE)
            .icon_playback(s.playback);
        if let Some(live) = &s.live {
            ic = ic.live_icon_progress(live);
        }
        el().key("root").size(64.0, 64.0).child(ic)
    }

    let mut rt = Runtime::new(
        S { playback: AnimPlayback::play().once(), live: None },
        view,
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(true);
    assert!(!rt.frame(0.0), "reduced motion must pause decorative Play");
    assert!(rt.wake_deadline().is_none(), "reduced motion must arm no timer wake");
    let uv_rest = rt.instances[icon_glyph_indices(&rt)[0]].uv;

    // Explicit progress(0.75) IS honored under reduced motion and flips away from resting frame.
    rt.state.playback = AnimPlayback::progress(0.75);
    rt.invalidate();
    assert!(!rt.frame(0.0));
    assert!(rt.wake_deadline().is_none());
    let uv_seek = rt.instances[icon_glyph_indices(&rt)[0]].uv;
    assert_ne!(uv_seek, uv_rest, "explicit progress seek must render scrubbed pose under reduced motion");

    // Explicit seconds(0.2) is also honored under reduced motion.
    rt.state.playback = AnimPlayback::seconds(0.2);
    rt.invalidate();
    assert!(!rt.frame(0.0));
    let uv_secs = rt.instances[icon_glyph_indices(&rt)[0]].uv;
    assert_ne!(uv_secs, uv_seek, "explicit seconds seek must render requested timestamp under reduced motion");

    // snap_on_reduced_motion(true) snaps Once forward playback to end frame without wakes.
    rt.state.playback = AnimPlayback::play().once().snap_on_reduced_motion(true);
    rt.invalidate();
    assert!(!rt.frame(0.0));
    assert!(rt.wake_deadline().is_none());
    let uv_snap = rt.instances[icon_glyph_indices(&rt)[0]].uv;
    assert_ne!(uv_snap, uv_secs, "snap_on_reduced_motion must jump to target endpoint under reduced motion");

    // Live<f32> scrubbing is also honored under reduced motion with zero view rebuilds.
    let live = Live::new(0.25);
    rt.state.live = Some(live.clone());
    rt.invalidate();
    assert!(!rt.frame(0.0));
    let uv_live0 = rt.instances[icon_glyph_indices(&rt)[0]].uv;
    let commits_before = rt.core().commit.commits;
    live.set(0.9);
    assert!(!rt.frame(0.016));
    assert_eq!(rt.core().commit.commits, commits_before, "live scrub under reduced motion needs zero rebuilds");
    assert_ne!(rt.instances[icon_glyph_indices(&rt)[0]].uv, uv_live0, "live scrub updates pixels under reduced motion");
}

#[test]
fn inline_icon_pill_style_and_memo_plumb_icon_playback_independently() {
    // Verify PillStyle::icon_playback and PillStyle::icon_progress stay const-constructible & Copy.
    const PAUSED_PILL: PillStyle = PillStyle::new().icon(&SPIN_ICON).icon_playback(AnimPlayback::paused());
    const SCRUB_PILL: PillStyle = PillStyle::new().icon(&RAMP_ICON).icon_progress(0.5);
    let _copy_check = (PAUSED_PILL, SCRUB_PILL);

    // 1. Two pills in ONE text element using the SAME icon with DIFFERENT playback stay isolated.
    fn two_pills_view(_: &(), _: &mut Cx<()>) -> El {
        el().key("root").size(320.0, 64.0).child(
            text("one two")
                .key("t")
                .font(TextStyle::new(14.0, 400.0))
                .color(Color::WHITE)
                .pill(0..3, PillStyle::new().icon(&RAMP_ICON).icon_playback(AnimPlayback::play().once()))
                .pill(4..7, PillStyle::new().icon(&RAMP_ICON).icon_progress(0.5)),
        )
    }
    let mut rt = Runtime::new((), two_pills_view, (320.0, 64.0), Env::new(true, 1.0));
    set_wall_clock(&mut rt, 0.0);
    assert!(!rt.frame(0.0));
    let due = rt.wake_deadline().expect("playing pill arms timer wake");
    let before_uvs: Vec<_> = icon_glyph_indices(&rt).into_iter().map(|i| rt.instances[i].uv).collect();
    // Advance on loop_step: ONLY the playing pill icon slot is patched; the progress(0.5) pill stays still.
    set_wall_clock(&mut rt, due + 0.001);
    let patched = rt.core_mut().loop_step(due + 0.001).expect("loop_step advances playing pill");
    assert_eq!(patched.len(), 1, "only the playing pill should patch; static progress(0.5) pill stays unchanged");
    let after_uvs: Vec<_> = icon_glyph_indices(&rt).into_iter().map(|i| rt.instances[i].uv).collect();
    let changed_count = before_uvs.iter().zip(&after_uvs).filter(|(a, b)| a != b).count();
    assert_eq!(changed_count, 1, "exactly one of the two same-icon pills must change");

    // 2. InlineIcon::playback & InlineIcon::progress respect explicit progress without wakes.
    fn inline_view(_: &(), _: &mut Cx<()>) -> El {
        el().key("root").size(240.0, 64.0).child(
            text("check status")
                .key("inline")
                .font(TextStyle::new(14.0, 400.0))
                .color(Color::WHITE)
                .inline_icon(0, InlineIcon::glyph(&RAMP_ICON).progress(0.5)),
        )
    }
    let mut inline_rt = Runtime::new((), inline_view, (240.0, 64.0), Env::new(true, 1.0));
    assert!(!inline_rt.frame(0.0));
    assert!(inline_rt.wake_deadline().is_none(), "InlineIcon::progress(0.5) is static and wakes nothing");

    // 3. Text input pill_style plumbs icon_playback cleanly.
    struct FieldState {
        edit: TextEdit,
    }
    fn field_view(s: &FieldState, _: &mut Cx<FieldState>) -> El {
        el().key("root").size(240.0, 64.0).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("inp")
                .color(Color::WHITE)
                .pill_style(|_| PillStyle::new().icon(&SPIN_ICON).icon_playback(AnimPlayback::paused())),
        )
    }
    let mut edit = TextEdit::default();
    edit.insert_pill("a", "tag");
    let mut field_rt = Runtime::new(FieldState { edit }, field_view, (240.0, 64.0), Env::new(true, 1.0));
    assert!(!field_rt.frame(0.0));
    assert!(field_rt.wake_deadline().is_none(), "paused pill icon in text_input wakes nothing");

    // 4. Changing El::icon_playback on a memo root invalidates memo reuse.
    struct MemoS {
        progress: f32,
    }
    fn memo_view(s: &MemoS, _: &mut Cx<MemoS>) -> El {
        memo("icon-playback-memo", (), || icon(&RAMP_ICON, 24.0).color(Color::WHITE)).icon_progress(s.progress)
    }
    let mut mrt = Runtime::new(MemoS { progress: 0.0 }, memo_view, (120.0, 64.0), Env::new(true, 1.0));
    assert!(!mrt.frame(0.0));
    let muv0 = mrt.instances[icon_glyph_indices(&mrt)[0]].uv;
    mrt.state.progress = 1.0;
    mrt.invalidate();
    assert!(!mrt.frame(0.0));
    let muv1 = mrt.instances[icon_glyph_indices(&mrt)[0]].uv;
    assert_ne!(muv1, muv0, "changing icon_progress on memo root must invalidate memo and re-render icon");
}
