use super::state::run_web_turn;
use super::tests::{Command, FakeMediaHost};
use crate::video::phases::{Event, step};
use crate::video::{Control, Kind, MediaSource, Player, Shared, WakerSlot};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

/// Serializes unit tests that inspect and drain the process-wide `PRE_ENABLE_VIDEO` queue.
static PRE_ENABLE_TEST_LOCK: Mutex<()> = Mutex::new(());

fn make_shared(kind: Kind, url: &str) -> Arc<Shared> {
    Arc::new(Shared {
        source: MediaSource::Url(url.into()),
        headers: Vec::new(),
        audio: None,
        kind,
        video_only: false,
        ctl: Mutex::new(Control { muted: kind == Kind::Video, kind, ..Control::default() }),
        wakes: Mutex::new(Vec::new()),
        waker: WakerSlot::default(),
        notified: AtomicU64::new(0),
        native: Mutex::new(crate::video::backend::Native::default()),
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        text_tracks: Default::default(),
        grade: Default::default(),
        backend: &crate::video::BACKEND,
    })
}

fn count_queued(clip: &Arc<Shared>) -> usize {
    let weak = Arc::downgrade(clip);
    crate::lock::lock(&super::PRE_ENABLE_VIDEO)
        .iter()
        .filter(|entry| entry.ptr_eq(&weak))
        .count()
}

#[test]
fn pre_enable_video_queue_deduplicates_prunes_and_drains_on_enable() {
    let _guard = crate::lock::lock(&PRE_ENABLE_TEST_LOCK);
    crate::lock::lock(&super::PRE_ENABLE_VIDEO).clear();

    let playing_video = make_shared(Kind::Video, "https://cdn.example.com/pre-enable.mp4");
    let paused_later = make_shared(Kind::Video, "https://cdn.example.com/paused-later.mp4");
    let has_elem_paused = make_shared(Kind::Video, "https://cdn.example.com/has-elem.mp4");
    let unplayed_video = make_shared(Kind::Video, "https://cdn.example.com/unplayed.mp4");
    let audio_clip = make_shared(Kind::Audio, "https://cdn.example.com/audio.m4a");
    let dropped_early = make_shared(Kind::Video, "https://cdn.example.com/dropped-early.mp4");
    let dropped_before_drain = make_shared(Kind::Video, "https://cdn.example.com/dropped-late.mp4");

    for clip in [&playing_video, &paused_later, &has_elem_paused, &audio_clip, &dropped_early, &dropped_before_drain] {
        step(&mut crate::lock::lock(&clip.ctl), Event::Play);
    }

    super::queue_pre_enable_video(&dropped_early);
    drop(dropped_early);
    // Repeated play/edits on the same clip deduplicate via Weak::ptr_eq and prune dead entries.
    super::queue_pre_enable_video(&playing_video);
    super::queue_pre_enable_video(&playing_video);
    super::queue_pre_enable_video(&paused_later);
    super::queue_pre_enable_video(&has_elem_paused);
    super::queue_pre_enable_video(&unplayed_video);
    super::queue_pre_enable_video(&audio_clip);
    super::queue_pre_enable_video(&dropped_before_drain);

    assert_eq!(count_queued(&playing_video), 1);
    assert_eq!(count_queued(&paused_later), 1);
    assert_eq!(count_queued(&has_elem_paused), 1);
    assert_eq!(count_queued(&dropped_before_drain), 1);
    assert_eq!(count_queued(&unplayed_video), 0);
    assert_eq!(count_queued(&audio_clip), 0);

    // Pause two clips and drop one before web::enable() drains the queue.
    step(&mut crate::lock::lock(&paused_later.ctl), Event::Pause);
    step(&mut crate::lock::lock(&has_elem_paused.ctl), Event::Pause);
    drop(dropped_before_drain);

    let tracked = [&playing_video, &paused_later, &has_elem_paused, &unplayed_video, &audio_clip];
    let mut driven: Vec<Arc<Shared>> = Vec::new();
    let mut host = FakeMediaHost::new(Kind::Video, true);
    let t0 = rune_core::time::now();
    super::drain_pre_enable_video(
        |clip| std::ptr::eq(clip, Arc::as_ptr(&has_elem_paused)),
        |clip| {
            if tracked.iter().any(|t| Arc::ptr_eq(clip, t)) {
                driven.push(Arc::clone(clip));
            }
            if Arc::ptr_eq(clip, &playing_video) {
                let mut ctl = crate::lock::lock(&clip.ctl);
                assert!(run_web_turn(&mut ctl, &clip.source, &clip.headers, &mut host, t0, false));
            }
        },
    );

    assert_eq!(driven.len(), 2, "only playing video and element-backed video must be driven");
    assert!(Arc::ptr_eq(&driven[0], &playing_video));
    assert!(Arc::ptr_eq(&driven[1], &has_elem_paused));
    assert!(host.commands.contains(&Command::Create {
        url: "https://cdn.example.com/pre-enable.mp4".into(),
        kind: Kind::Video,
        muted: true,
        volume: 1.0,
    }));
    assert!(host.commands.contains(&Command::PrimePlay(1.0)));

    // Queue is drained cleanly (zero steady-state retention) and repeat drains do not re-drive.
    assert_eq!(count_queued(&playing_video), 0);
    let mut second_drain = 0usize;
    super::drain_pre_enable_video(|_| false, |clip| {
        if tracked.iter().any(|t| Arc::ptr_eq(clip, t)) {
            second_drain += 1;
        }
    });
    assert_eq!(second_drain, 0);
}

#[test]
fn pre_enable_video_preload_queues_drains_and_clears_flag() {
    let _guard = crate::lock::lock(&PRE_ENABLE_TEST_LOCK);
    crate::lock::lock(&super::PRE_ENABLE_VIDEO).clear();

    // Player::preload() before enable_playback() marks Control::preloaded and queues the clip.
    let player = Player::url("https://cdn.example.com/preload-player.mp4");
    assert!(!crate::lock::lock(&player.shared.ctl).preloaded);
    player.preload();
    player.preload();
    assert!(crate::lock::lock(&player.shared.ctl).preloaded);
    assert_eq!(count_queued(&player.shared), 1, "repeated preload() must deduplicate");

    // Also exercise run_web_turn on a clean Shared so this test passes even under unsupported builds.
    let clean = make_shared(Kind::Video, "https://cdn.example.com/preload-clean.mp4");
    crate::lock::lock(&clean.ctl).preloaded = true;
    super::queue_pre_enable_video(&clean);
    assert_eq!(count_queued(&clean), 1);

    let mut driven: Vec<Arc<Shared>> = Vec::new();
    let mut host = FakeMediaHost::new(Kind::Video, true);
    let t0 = rune_core::time::now();
    super::drain_pre_enable_video(
        |_| false,
        |clip| {
            if Arc::ptr_eq(clip, &player.shared) || Arc::ptr_eq(clip, &clean) {
                driven.push(Arc::clone(clip));
            }
            if Arc::ptr_eq(clip, &clean) {
                let mut ctl = crate::lock::lock(&clip.ctl);
                assert!(!ctl.preloaded, "drain must atomically clear preloaded before driving");
                assert!(run_web_turn(&mut ctl, &clip.source, &clip.headers, &mut host, t0, false));
            }
        },
    );

    assert_eq!(driven.len(), 2);
    assert!(Arc::ptr_eq(&driven[0], &player.shared));
    assert!(Arc::ptr_eq(&driven[1], &clean));
    assert!(!crate::lock::lock(&player.shared.ctl).preloaded);
    assert!(!crate::lock::lock(&clean.ctl).preloaded);
    assert!(host.commands.contains(&Command::Create {
        url: "https://cdn.example.com/preload-clean.mp4".into(),
        kind: Kind::Video,
        muted: true,
        volume: 1.0,
    }));
    assert!(
        !host.commands.iter().any(|cmd| matches!(cmd, Command::PrimePlay(_))),
        "preload-only clip must create <video> without priming play"
    );

    // Second drain does not re-drive once preloaded was consumed.
    let mut redriven = 0usize;
    super::drain_pre_enable_video(|_| false, |clip| {
        if Arc::ptr_eq(clip, &player.shared) || Arc::ptr_eq(clip, &clean) {
            redriven += 1;
        }
    });
    assert_eq!(redriven, 0);
}

#[test]
fn pre_enable_video_preload_and_play_deduplicate_into_single_drive() {
    let _guard = crate::lock::lock(&PRE_ENABLE_TEST_LOCK);
    crate::lock::lock(&super::PRE_ENABLE_VIDEO).clear();

    // Order 1: preload() then play() (plus web::apply's queue_pre_enable_video).
    let preload_then_play = Player::url("https://cdn.example.com/preload-then-play.mp4");
    preload_then_play.preload();
    preload_then_play.play();
    super::queue_pre_enable_video(&preload_then_play.shared);
    assert_eq!(count_queued(&preload_then_play.shared), 1);

    // Order 2: play() then preload(), plus preload() + play() + pause() (still driven for preload).
    let play_then_preload = make_shared(Kind::Video, "https://cdn.example.com/play-then-preload.mp4");
    step(&mut crate::lock::lock(&play_then_preload.ctl), Event::Play);
    super::queue_pre_enable_video(&play_then_preload);
    crate::lock::lock(&play_then_preload.ctl).preloaded = true;
    super::queue_pre_enable_video(&play_then_preload);
    assert_eq!(count_queued(&play_then_preload), 1);

    let preloaded_then_paused = Player::url("https://cdn.example.com/preload-then-pause.mp4");
    preloaded_then_paused.preload();
    preloaded_then_paused.play();
    preloaded_then_paused.pause();
    assert_eq!(count_queued(&preloaded_then_paused.shared), 1);

    let tracked = [&preload_then_play.shared, &play_then_preload, &preloaded_then_paused.shared];
    let mut driven: Vec<Arc<Shared>> = Vec::new();
    let mut host = FakeMediaHost::new(Kind::Video, true);
    let t0 = rune_core::time::now();
    super::drain_pre_enable_video(
        |_| false,
        |clip| {
            if tracked.iter().any(|t| Arc::ptr_eq(clip, t)) {
                driven.push(Arc::clone(clip));
            }
            if Arc::ptr_eq(clip, &play_then_preload) {
                let mut ctl = crate::lock::lock(&clip.ctl);
                assert!(run_web_turn(&mut ctl, &clip.source, &clip.headers, &mut host, t0, false));
            }
        },
    );

    assert_eq!(driven.len(), 3, "each unique clip must be driven exactly once");
    assert!(Arc::ptr_eq(&driven[0], &preload_then_play.shared));
    assert!(Arc::ptr_eq(&driven[1], &play_then_preload));
    assert!(Arc::ptr_eq(&driven[2], &preloaded_then_paused.shared));
    assert!(!crate::lock::lock(&preload_then_play.shared.ctl).preloaded);
    assert!(!crate::lock::lock(&play_then_preload.ctl).preloaded);
    assert!(!crate::lock::lock(&preloaded_then_paused.shared.ctl).preloaded);
    assert!(host.commands.contains(&Command::PrimePlay(1.0)));
}

#[test]
fn pre_enable_audio_preload_is_ignored() {
    let _guard = crate::lock::lock(&PRE_ENABLE_TEST_LOCK);
    crate::lock::lock(&super::PRE_ENABLE_VIDEO).clear();

    let audio = Player::audio(MediaSource::Url("https://cdn.example.com/audio-preload.m4a".into()));
    audio.preload();
    assert!(!crate::lock::lock(&audio.shared.ctl).preloaded);
    assert_eq!(count_queued(&audio.shared), 0);

    // Even if `preloaded` were set directly on an audio clip, queue_pre_enable_video ignores it.
    let audio_shared = make_shared(Kind::Audio, "https://cdn.example.com/audio-direct.m4a");
    crate::lock::lock(&audio_shared.ctl).preloaded = true;
    super::queue_pre_enable_video(&audio_shared);
    assert_eq!(count_queued(&audio_shared), 0);

    let mut driven = 0usize;
    super::drain_pre_enable_video(|_| false, |clip| {
        if Arc::ptr_eq(clip, &audio.shared) || Arc::ptr_eq(clip, &audio_shared) {
            driven += 1;
        }
    });
    assert_eq!(driven, 0);
}
