use super::super::phases::{Event, Item, step};
use super::super::{Control, Kind, MediaSource, Meta, PlayerState};
use super::bridge::{
    AndroidAudioFocusState, AndroidSessionStatus, AndroidSourceSpec, STATUS_FLAG_BUFFERING,
    STATUS_FOCUS_SHIFT,
};
use super::state::{AndroidMediaHost, meta_from_status, run_android_turn};
use crate::native_surface::{ByteFrame, Orient};
use std::time::Duration;

#[derive(Default)]
struct MockAndroidHost {
    running: bool,
    item: Option<Item>,
    meta: Option<Meta>,
    rate: f32,
    current_time: f64,
    buffering: bool,
    audio_focus: AndroidAudioFocusState,
    rate_calls: Vec<f32>,
}

impl AndroidMediaHost for MockAndroidHost {
    type Frame = ByteFrame;

    fn has_session(&self) -> bool {
        self.running
    }

    fn start_session(
        &mut self,
        _source: &AndroidSourceSpec,
        _headers: &[(String, String)],
        _kind: Kind,
        _muted: bool,
        _volume: f32,
    ) -> Result<(), String> {
        self.running = true;
        Ok(())
    }

    fn stop_session(&mut self) {
        self.running = false;
    }

    fn item(&self) -> Item {
        self.item.clone().unwrap_or(Item::Loading)
    }

    fn meta(&self) -> Option<Meta> {
        self.meta
    }

    fn set_muted(&mut self, _muted: bool) {}

    fn set_volume(&mut self, _volume: f32) {}

    fn seek_to(&mut self, _at: f64, _exact: bool, _rate: f32) {}

    fn set_rate(&mut self, rate: f32) {
        self.rate = rate;
        self.rate_calls.push(rate);
        self.audio_focus = AndroidAudioFocusState::Active;
    }

    fn restart(&mut self, _rate: f32) {
        self.audio_focus = AndroidAudioFocusState::Active;
    }

    fn current_time(&self) -> f64 {
        self.current_time
    }

    fn seeking(&self) -> bool {
        false
    }

    fn ended(&self) -> bool {
        false
    }

    fn buffering(&self) -> bool {
        self.buffering
    }

    fn audio_focus(&self) -> AndroidAudioFocusState {
        self.audio_focus
    }

    fn take_frame(&mut self) -> Option<Result<(ByteFrame, Orient, f64), String>> {
        None
    }

    fn push_frame(&mut self, _frame: ByteFrame, _orient: Orient, _frame_id: u64) -> Result<(), String> {
        Ok(())
    }
}

fn start_playing(kind: Kind) -> (Control, MockAndroidHost, MediaSource, rune_core::time::Instant) {
    let mut ctl = Control { kind, muted: false, ..Control::default() };
    let src = MediaSource::Url("https://example.com/clip.m4a".into());
    let now = rune_core::time::now();
    let status = AndroidSessionStatus {
        ready: true,
        duration_us: 60_000_000,
        width: if kind == Kind::Video { 640 } else { 0 },
        height: if kind == Kind::Video { 360 } else { 0 },
        has_audio: true,
        ..AndroidSessionStatus::default()
    };
    let mut host = MockAndroidHost {
        item: Some(Item::Ready),
        meta: Some(meta_from_status(&status, kind).unwrap()),
        ..MockAndroidHost::default()
    };
    step(&mut ctl, Event::Play);
    run_android_turn(&mut ctl, &src, &[], &mut host, now, kind == Kind::Video);
    assert_eq!((ctl.state(), ctl.playing(), host.rate), (PlayerState::Playing, true, 1.0));
    host.rate_calls.clear();
    (ctl, host, src, now + Duration::from_millis(16))
}

#[test]
fn audio_focus_status_flags_decode_all_states_and_preserve_default() {
    assert_eq!(AndroidSessionStatus::default().audio_focus, AndroidAudioFocusState::Active);
    assert_eq!(AndroidAudioFocusState::from_status_flags(0b1_1111), AndroidAudioFocusState::Active);
    assert_eq!(
        AndroidAudioFocusState::from_status_flags((1 << STATUS_FOCUS_SHIFT) | 0b0_1001),
        AndroidAudioFocusState::PausedPermanent
    );
    assert_eq!(
        AndroidAudioFocusState::from_status_flags((2 << STATUS_FOCUS_SHIFT) | 0b0_1001),
        AndroidAudioFocusState::PausedTransient
    );
    assert_eq!(
        AndroidAudioFocusState::from_status_flags((3 << STATUS_FOCUS_SHIFT) | 0b0_1001),
        AndroidAudioFocusState::Resumed
    );
}

#[test]
fn permanent_audio_focus_loss_pauses_control_and_play_recovers() {
    for kind in [Kind::Audio, Kind::Video] {
        let (mut ctl, mut host, src, now) = start_playing(kind);
        let gen_before = ctl.generation;

        // Native focusListener handles AUDIOFOCUS_LOSS: pauses native playback and notifies Rust.
        host.rate = 0.0;
        host.current_time = 12.5;
        host.audio_focus = AndroidAudioFocusState::PausedPermanent;
        let pv = kind == Kind::Video;
        assert!(!run_android_turn(&mut ctl, &src, &[], &mut host, now, pv));
        assert_eq!((ctl.state(), ctl.playing(), ctl.time), (PlayerState::Ready, false, 12.5));
        assert!(ctl.generation > gen_before && host.rate_calls.is_empty());

        // Repeated idle turns do not double-bump generation or send spurious set_rate calls.
        let gen_paused = ctl.generation;
        assert!(!run_android_turn(&mut ctl, &src, &[], &mut host, now + Duration::from_millis(16), pv));
        assert_eq!(ctl.generation, gen_paused);
        assert!(host.rate_calls.is_empty());

        // App calling play() re-issues SetRate(1.0) so Kotlin re-requests focus and resumes.
        step(&mut ctl, Event::Play);
        assert!(run_android_turn(&mut ctl, &src, &[], &mut host, now + Duration::from_millis(32), pv));
        assert_eq!((ctl.state(), ctl.playing(), host.rate), (PlayerState::Playing, true, 1.0));
        assert_eq!((host.rate_calls, host.audio_focus), (vec![1.0], AndroidAudioFocusState::Active));
    }
}

#[test]
fn explicit_play_before_processing_focus_loss_wins_for_video() {
    for loss in [AndroidAudioFocusState::PausedPermanent, AndroidAudioFocusState::PausedTransient] {
        let (mut ctl, mut host, src, now) = start_playing(Kind::Video);
        host.rate = 0.0;
        host.audio_focus = loss;
        // App calls play() after native focus loss, before the next video pull/turn runs.
        step(&mut ctl, Event::Play);
        assert!(run_android_turn(&mut ctl, &src, &[], &mut host, now, false));
        assert_eq!((ctl.state(), ctl.playing(), host.rate), (PlayerState::Playing, true, 1.0));
        assert_eq!(host.rate_calls, vec![1.0]);
        assert_eq!((host.audio_focus, ctl.focus_interrupted), (AndroidAudioFocusState::Active, false));
        // A later focus loss still pauses once the explicit play() has been consumed.
        host.rate_calls.clear();
        host.rate = 0.0;
        host.audio_focus = loss;
        assert!(!run_android_turn(&mut ctl, &src, &[], &mut host, now + Duration::from_millis(16), true));
        assert_eq!((ctl.state(), ctl.playing()), (PlayerState::Ready, false));
    }
}

#[test]
fn transient_audio_focus_loss_auto_resumes_on_gain_and_respects_explicit_controls() {
    // 1. Transient loss pauses Control; AUDIOFOCUS_GAIN resumes at the clip's current rate.
    let (mut ctl, mut host, src, now) = start_playing(Kind::Audio);
    host.rate = 0.0;
    host.current_time = 8.0;
    host.audio_focus = AndroidAudioFocusState::PausedTransient;
    assert!(!run_android_turn(&mut ctl, &src, &[], &mut host, now, false));
    assert_eq!(ctl.state(), PlayerState::Ready);
    assert!(!ctl.playing());
    assert!(ctl.focus_interrupted);

    // Rate edited while paused during the interruption is applied when focus returns.
    step(&mut ctl, Event::Rate(1.5));
    let gen_paused = ctl.generation;
    host.rate = 1.0;
    host.audio_focus = AndroidAudioFocusState::Resumed;
    assert!(run_android_turn(&mut ctl, &src, &[], &mut host, now + Duration::from_millis(16), false));
    assert_eq!((ctl.state(), ctl.playing(), ctl.focus_interrupted), (PlayerState::Playing, true, false));
    assert!(ctl.generation > gen_paused);
    assert_eq!((host.rate, host.audio_focus), (1.5, AndroidAudioFocusState::Active));
    assert_eq!(host.rate_calls, vec![1.5]);

    // 2. Explicit play() during a transient interruption recovers immediately without clobber.
    host.rate_calls.clear();
    host.rate = 0.0;
    host.audio_focus = AndroidAudioFocusState::PausedTransient;
    assert!(!run_android_turn(&mut ctl, &src, &[], &mut host, now + Duration::from_millis(32), false));
    assert_eq!(ctl.state(), PlayerState::Ready);
    step(&mut ctl, Event::Play);
    assert!(run_android_turn(&mut ctl, &src, &[], &mut host, now + Duration::from_millis(48), false));
    assert_eq!(ctl.state(), PlayerState::Playing);
    assert_eq!(host.rate, 1.5);
    assert_eq!(host.rate_calls, vec![1.5]);

    // 3. Explicit pause() during a transient interruption cancels auto-resume via set_rate(0.0).
    host.rate_calls.clear();
    host.rate = 0.0;
    host.audio_focus = AndroidAudioFocusState::PausedTransient;
    assert!(!run_android_turn(&mut ctl, &src, &[], &mut host, now + Duration::from_millis(64), false));
    assert!(ctl.focus_interrupted);
    step(&mut ctl, Event::Pause);
    assert!(!ctl.focus_interrupted);
    assert!(!run_android_turn(&mut ctl, &src, &[], &mut host, now + Duration::from_millis(80), false));
    assert_eq!(ctl.state(), PlayerState::Ready);
    assert_eq!(host.rate_calls, vec![0.0]);
    assert_eq!(host.audio_focus, AndroidAudioFocusState::Active);

    // 4. Even if AUDIOFOCUS_GAIN raced with explicit pause(), explicit pause wins.
    host.rate_calls.clear();
    host.rate = 1.5;
    host.audio_focus = AndroidAudioFocusState::Resumed;
    assert!(!run_android_turn(&mut ctl, &src, &[], &mut host, now + Duration::from_millis(96), false));
    assert_eq!((ctl.state(), ctl.playing(), host.rate), (PlayerState::Ready, false, 0.0));
    assert_eq!(host.rate_calls, vec![0.0]);
}

#[test]
fn background_playback_opt_in_skips_pause_for_audio_only() {
    use super::state::should_pause_for_background;
    let mut audio = Control { kind: Kind::Audio, muted: false, ..Control::default() };
    assert!(should_pause_for_background(&audio));
    audio.background_playback = true;
    assert!(!should_pause_for_background(&audio));

    let mut video = Control { kind: Kind::Video, ..Control::default() };
    assert!(should_pause_for_background(&video));
    video.background_playback = true;
    assert!(should_pause_for_background(&video));

    let audio_player = super::super::Player::audio("https://example.com/track.m4a");
    assert!(!audio_player.background_playback());
    audio_player.set_background_playback(true);
    assert!(audio_player.background_playback());
    audio_player.set_background_playback(false);
    assert!(!audio_player.background_playback());

    let video_player = super::super::Player::url("https://example.com/clip.mp4");
    video_player.set_background_playback(true);
    assert!(!video_player.background_playback());
}

#[test]
fn refused_audio_focus_on_initial_play_pauses_and_retry_requests_again() {
    for kind in [Kind::Audio, Kind::Video] {
        let mut ctl = Control { kind, muted: false, ..Control::default() };
        let src = MediaSource::Url("https://example.com/clip.m4a".into());
        let now = rune_core::time::now();
        let pv = kind == Kind::Video;
        let status = AndroidSessionStatus {
            ready: true,
            duration_us: 40_000_000,
            width: if pv { 640 } else { 0 },
            height: if pv { 360 } else { 0 },
            has_audio: true,
            ..AndroidSessionStatus::default()
        };
        let mut host = MockAndroidHost {
            item: Some(Item::Loading),
            current_time: 3.88,
            ..MockAndroidHost::default()
        };

        // App calls play() while still loading, then the session becomes ready and sends SetRate(1.0).
        step(&mut ctl, Event::Play);
        assert!(run_android_turn(&mut ctl, &src, &[], &mut host, now, pv));
        host.item = Some(Item::Ready);
        host.meta = Some(meta_from_status(&status, kind).unwrap());
        assert!(run_android_turn(&mut ctl, &src, &[], &mut host, now + Duration::from_millis(16), pv));
        assert_eq!(host.rate_calls, vec![1.0]);
        host.rate_calls.clear();

        // Native worker receives AUDIOFOCUS_REQUEST_FAILED: keeps track paused and reports PausedPermanent.
        let gen_before = ctl.generation;
        host.rate = 0.0;
        host.audio_focus = AndroidAudioFocusState::PausedPermanent;
        assert!(!run_android_turn(&mut ctl, &src, &[], &mut host, now + Duration::from_millis(32), pv));
        assert_eq!((ctl.state(), ctl.playing(), ctl.focus_interrupted), (PlayerState::Ready, false, false));
        assert_eq!(ctl.time, 3.88);
        assert!(ctl.generation > gen_before);
        assert!(host.rate_calls.is_empty());

        // Next play() after the call ends re-issues SetRate(1.0) so Kotlin requests focus again.
        step(&mut ctl, Event::Play);
        assert!(run_android_turn(&mut ctl, &src, &[], &mut host, now + Duration::from_millis(48), pv));
        assert_eq!((ctl.state(), ctl.playing(), host.rate), (PlayerState::Playing, true, 1.0));
        assert_eq!(host.rate_calls, vec![1.0]);
    }
}

#[test]
fn buffering_flag_is_disjoint_from_focus_and_syncs_generation_while_playing() {
    assert!(!AndroidSessionStatus::default().buffering);
    // Bit 7 must not perturb the 2-bit audio-focus field at bits 5..6.
    for code in 0..=3i64 {
        let with_buf = (code << STATUS_FOCUS_SHIFT) | STATUS_FLAG_BUFFERING;
        let without_buf = code << STATUS_FOCUS_SHIFT;
        assert_eq!(
            AndroidAudioFocusState::from_status_flags(with_buf),
            AndroidAudioFocusState::from_status_flags(without_buf),
        );
    }

    let (mut ctl, mut host, src, now) = start_playing(Kind::Audio);
    assert!(!ctl.buffering);

    // Entering buffering keeps state() == Playing and bumps generation once to wake the app.
    let gen0 = ctl.generation;
    host.buffering = true;
    assert!(run_android_turn(&mut ctl, &src, &[], &mut host, now, false));
    assert_eq!(ctl.state(), PlayerState::Playing);
    assert!(ctl.buffering);
    assert!(ctl.generation > gen0);

    let gen1 = ctl.generation;
    assert!(run_android_turn(&mut ctl, &src, &[], &mut host, now + Duration::from_millis(16), false));
    assert_eq!(ctl.generation, gen1);

    // Leaving buffering bumps generation once.
    host.buffering = false;
    assert!(run_android_turn(&mut ctl, &src, &[], &mut host, now + Duration::from_millis(32), false));
    assert!(!ctl.buffering);
    assert!(ctl.generation > gen1);

    // Pausing clears buffering even if the host still reports a stalled read.
    host.buffering = true;
    assert!(run_android_turn(&mut ctl, &src, &[], &mut host, now + Duration::from_millis(48), false));
    assert!(ctl.buffering);
    let gen2 = ctl.generation;
    step(&mut ctl, Event::Pause);
    assert!(!ctl.buffering);
    assert!(ctl.generation > gen2);
    assert!(!run_android_turn(&mut ctl, &src, &[], &mut host, now + Duration::from_millis(64), false));
    assert!(!ctl.buffering);
}
