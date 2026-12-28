use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
struct Recorded {
    actions: Vec<(ActionSet, SkipIntervals)>,
    metadata: Vec<Option<NowPlaying>>,
    playback: Vec<MediaPlayback>,
}

struct MockBackend {
    recorded: Arc<Mutex<Recorded>>,
}

impl SessionBackend for MockBackend {
    fn set_actions(&self, actions: ActionSet, intervals: SkipIntervals) {
        lock(&self.recorded).actions.push((actions, intervals));
    }

    fn set_now_playing(&self, metadata: Option<&NowPlaying>) {
        lock(&self.recorded).metadata.push(metadata.cloned());
    }

    fn set_playback(&self, playback: MediaPlayback) {
        lock(&self.recorded).playback.push(playback);
    }
}

fn mock_session() -> (MediaSession, CommandSink, Arc<Mutex<Recorded>>) {
    let recorded = Arc::new(Mutex::new(Recorded::default()));
    let sink = CommandSink::default();
    let session = MediaSession::from_backend(
        Box::new(MockBackend { recorded: Arc::clone(&recorded) }),
        sink.clone(),
    );
    (session, sink, recorded)
}

#[test]
fn now_playing_sanitizes_invalid_values() {
    let meta = NowPlaying::new()
        .title("Track")
        .artist("Artist")
        .album("Album")
        .album_artist("Album Artist")
        .duration(-5.0)
        .track_number(0)
        .queue(9, 3);
    assert_eq!(meta.title.as_deref(), Some("Track"));
    assert_eq!(meta.duration, None);
    assert_eq!(meta.track_number, None);
    assert_eq!(meta.queue_index, Some(2));
    assert_eq!(meta.queue_count, Some(3));

    let nan = NowPlaying::new().duration(f64::NAN).queue(0, 0);
    assert_eq!(nan.duration, None);
    assert_eq!(nan.queue_index, None);
    assert_eq!(nan.queue_count, None);
}

#[test]
fn buffering_and_paused_report_zero_effective_rate() {
    assert_eq!(MediaPlayback::stopped().effective_rate(), 0.0);
    assert_eq!(MediaPlayback::paused(12.5).effective_rate(), 0.0);
    assert_eq!(MediaPlayback::buffering(12.5).effective_rate(), 0.0);
    assert!((MediaPlayback::playing(12.5, 1.5).effective_rate() - 1.5).abs() < 1e-6);
    assert_eq!(MediaPlayback::playing(-3.0, f32::NAN).position, 0.0);
    assert!((MediaPlayback::playing(0.0, f32::NAN).effective_rate() - 1.0).abs() < 1e-6);
}

#[test]
fn explicit_actions_exclude_skip_intervals_and_filter_commands() {
    let (session, sink, recorded) = mock_session();
    session.set_actions(&[
        MediaAction::Play,
        MediaAction::Pause,
        MediaAction::NextTrack,
        MediaAction::PreviousTrack,
        MediaAction::SeekTo,
    ]);
    // Duplicate call is deduplicated.
    session.set_actions(&[
        MediaAction::Play,
        MediaAction::Pause,
        MediaAction::NextTrack,
        MediaAction::PreviousTrack,
        MediaAction::SeekTo,
    ]);
    assert_eq!(lock(&recorded).actions.len(), 1);
    let (set, _) = lock(&recorded).actions[0];
    assert!(set.contains(MediaAction::NextTrack));
    assert!(set.contains(MediaAction::PreviousTrack));
    assert!(!set.contains(MediaAction::SkipForward));
    assert!(!set.contains(MediaAction::SkipBackward));

    // Disabled and invalid commands are dropped.
    sink.push(MediaCommand::SkipForward(Some(15.0)));
    sink.push(MediaCommand::Stop);
    sink.push(MediaCommand::SeekTo(f64::NAN));
    sink.push(MediaCommand::SeekTo(-1.0));
    sink.push(MediaCommand::Play);
    sink.push(MediaCommand::SeekTo(42.5));
    sink.push(MediaCommand::NextTrack);

    assert_eq!(
        session.drain_commands(),
        vec![MediaCommand::Play, MediaCommand::SeekTo(42.5), MediaCommand::NextTrack]
    );
    assert_eq!(session.next_command(), None);
}

#[test]
fn command_queue_is_bounded_and_wakes_on_push_and_late_registration() {
    let (session, sink, _) = mock_session();
    session.set_actions(&[MediaAction::SeekTo]);

    for i in 0..(MAX_QUEUED_COMMANDS + 10) {
        sink.push(MediaCommand::SeekTo(i as f64));
    }

    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    session.set_waker(Arc::new(move || {
        w.fetch_add(1, Ordering::Relaxed);
    }));
    // Already-queued commands trigger one immediate wake.
    assert_eq!(wakes.load(Ordering::Relaxed), 1);

    let drained = session.drain_commands();
    assert_eq!(drained.len(), MAX_QUEUED_COMMANDS);
    assert_eq!(drained.first(), Some(&MediaCommand::SeekTo(10.0)));
    assert_eq!(drained.last(), Some(&MediaCommand::SeekTo((MAX_QUEUED_COMMANDS + 9) as f64)));

    sink.push(MediaCommand::SeekTo(99.0));
    assert_eq!(wakes.load(Ordering::Relaxed), 2);
}

#[test]
fn skip_intervals_and_clear_update_backend() {
    let (session, _, recorded) = mock_session();
    session.set_skip_intervals(30.0, -5.0);
    session.set_now_playing(Some(NowPlaying::new().title("Song").duration(180.0)));
    session.set_playback(MediaPlayback::playing(10.0, 1.0));
    session.clear();

    let rec = lock(&recorded);
    assert_eq!(rec.actions.len(), 1);
    assert_eq!(rec.actions[0].1.forward, 30.0);
    assert_eq!(rec.actions[0].1.backward, DEFAULT_SKIP_INTERVAL_SECS);
    assert_eq!(rec.metadata.len(), 2);
    assert!(rec.metadata[0].is_some());
    assert!(rec.metadata[1].is_none());
    assert_eq!(rec.playback.last(), Some(&MediaPlayback::stopped()));
}

#[test]
fn command_apply_handles_single_track_and_defers_queue_commands() {
    let player = Player::audio("missing-test-track.wav");
    assert!(MediaCommand::Play.apply(&player));
    assert!(MediaCommand::Pause.apply(&player));
    assert!(MediaCommand::TogglePlayPause.apply(&player));
    assert!(MediaCommand::SeekTo(5.0).apply(&player));
    assert!(MediaCommand::SkipForward(Some(10.0)).apply(&player));
    assert!(MediaCommand::SkipBackward(None).apply(&player));
    assert!(MediaCommand::Stop.apply(&player));
    assert!(!MediaCommand::NextTrack.apply(&player));
    assert!(!MediaCommand::PreviousTrack.apply(&player));
}

#[test]
fn sanitize_mpris_name_produces_valid_dbus_element() {
    assert_eq!(sanitize_mpris_name("dev.rune.music-app"), "dev_rune_music_app");
    assert_eq!(sanitize_mpris_name("123player"), "_123player");
    assert_eq!(sanitize_mpris_name("---"), "rune");
    assert_eq!(sanitize_mpris_name(""), "rune");
    assert_eq!(sanitize_mpris_name(&"a".repeat(200)).len(), 128);
}

#[test]
fn config_builders_ignore_empty_and_zero() {
    let cfg = MediaSessionConfig::new("com.example.app", "Example")
        .desktop_entry("")
        .windows_hwnd(0);
    assert_eq!(cfg.desktop_entry, None);
    assert_eq!(cfg.windows_hwnd, None);
    let cfg = cfg.desktop_entry("example").windows_hwnd(42);
    assert_eq!(cfg.desktop_entry.as_deref(), Some("example"));
    assert_eq!(cfg.windows_hwnd, Some(42));
}

#[derive(Default)]
struct RecordedAndroid {
    on_command: Option<Arc<dyn Fn(MediaCommand) + Send + Sync>>,
    playback: Vec<(MediaPlayback, u16)>,
}

struct MockAndroidHandle {
    recorded: Arc<Mutex<RecordedAndroid>>,
}

impl android::bridge::AndroidMediaSessionHandle for MockAndroidHandle {
    fn update_metadata(&self, _metadata: Option<&NowPlaying>) {}

    fn update_playback(&self, playback: MediaPlayback, actions_mask: u16) {
        lock(&self.recorded).playback.push((playback, actions_mask));
    }
}

struct MockAndroidFactory {
    recorded: Arc<Mutex<RecordedAndroid>>,
}

impl android::bridge::AndroidMediaSessionFactory for MockAndroidFactory {
    fn open(
        &self,
        _tag: &str,
        on_command: Arc<dyn Fn(MediaCommand) + Send + Sync>,
    ) -> Result<Box<dyn android::bridge::AndroidMediaSessionHandle>, String> {
        lock(&self.recorded).on_command = Some(on_command);
        Ok(Box::new(MockAndroidHandle { recorded: Arc::clone(&self.recorded) }))
    }
}

fn mock_android_session() -> (MediaSession, Arc<dyn Fn(MediaCommand) + Send + Sync>, Arc<Mutex<RecordedAndroid>>) {
    let recorded = Arc::new(Mutex::new(RecordedAndroid::default()));
    let factory = MockAndroidFactory { recorded: Arc::clone(&recorded) };
    let sink = CommandSink::default();
    let cfg = MediaSessionConfig::new("dev.rune.test", "Rune Test");
    let backend = android::open_with_factory(&factory, &cfg, sink.clone())
        .expect("open mock Android MediaSession");
    let session = MediaSession::from_backend(backend, sink);
    let on_command = lock(&recorded).on_command.clone().expect("callback registered");
    (session, on_command, recorded)
}

#[test]
fn android_play_and_pause_fall_back_to_toggle_when_only_toggle_enabled() {
    let (session, on_command, recorded) = mock_android_session();
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    session.set_waker(Arc::new(move || {
        w.fetch_add(1, Ordering::Relaxed);
    }));

    session.set_actions(&[
        MediaAction::TogglePlayPause,
        MediaAction::NextTrack,
        MediaAction::SeekTo,
    ]);
    session.set_playback(MediaPlayback::playing(5.0, 1.0));

    let expected_mask =
        MediaAction::TogglePlayPause.bit() | MediaAction::NextTrack.bit() | MediaAction::SeekTo.bit();
    assert_eq!(lock(&recorded).playback.last().map(|&(_, mask)| mask), Some(expected_mask));

    // While playing, Android dispatches `onPause` for play/pause and headset buttons.
    on_command(MediaCommand::Pause);
    assert_eq!(session.drain_commands(), vec![MediaCommand::TogglePlayPause]);
    assert_eq!(wakes.load(Ordering::Relaxed), 1);

    // While paused, Android dispatches `onPlay` for play/pause and headset buttons.
    session.set_playback(MediaPlayback::paused(5.0));
    on_command(MediaCommand::Play);
    assert_eq!(session.drain_commands(), vec![MediaCommand::TogglePlayPause]);
    assert_eq!(wakes.load(Ordering::Relaxed), 2);

    // Enabled non-toggle commands still pass through, and disabled commands stay dropped.
    on_command(MediaCommand::NextTrack);
    on_command(MediaCommand::Stop);
    on_command(MediaCommand::PreviousTrack);
    assert_eq!(session.drain_commands(), vec![MediaCommand::NextTrack]);
    assert_eq!(wakes.load(Ordering::Relaxed), 3);
}

#[test]
fn android_explicit_play_pause_keep_precedence_and_filter_disabled() {
    let (session, on_command, _) = mock_android_session();

    // Explicit Play/Pause keep exact commands when enabled.
    session.set_actions(&[MediaAction::Play, MediaAction::Pause]);
    on_command(MediaCommand::Play);
    on_command(MediaCommand::Pause);
    assert_eq!(session.drain_commands(), vec![MediaCommand::Play, MediaCommand::Pause]);

    // Explicit Play/Pause win over TogglePlayPause when both are enabled.
    session.set_actions(&[MediaAction::Play, MediaAction::Pause, MediaAction::TogglePlayPause]);
    on_command(MediaCommand::Play);
    on_command(MediaCommand::Pause);
    assert_eq!(session.drain_commands(), vec![MediaCommand::Play, MediaCommand::Pause]);

    // Mixed: enabled Play stays Play, disabled Pause falls back to TogglePlayPause.
    session.set_actions(&[MediaAction::Play, MediaAction::TogglePlayPause]);
    on_command(MediaCommand::Play);
    on_command(MediaCommand::Pause);
    assert_eq!(session.drain_commands(), vec![MediaCommand::Play, MediaCommand::TogglePlayPause]);

    // Single action without TogglePlayPause drops the opposite command.
    session.set_actions(&[MediaAction::Play]);
    on_command(MediaCommand::Play);
    on_command(MediaCommand::Pause);
    assert_eq!(session.drain_commands(), vec![MediaCommand::Play]);

    session.set_actions(&[MediaAction::Pause]);
    on_command(MediaCommand::Play);
    on_command(MediaCommand::Pause);
    assert_eq!(session.drain_commands(), vec![MediaCommand::Pause]);

    // No actions enabled drops both.
    session.set_actions(&[]);
    on_command(MediaCommand::Play);
    on_command(MediaCommand::Pause);
    assert_eq!(session.drain_commands(), Vec::<MediaCommand>::new());
}

#[cfg(all(target_os = "macos", feature = "macos-media"))]
#[test]
fn macos_session_opens_updates_and_drops_cleanly() {
    assert!(MediaSession::is_supported());
    let session = MediaSession::open(MediaSessionConfig::new("dev.rune.test", "Rune Test"))
        .expect("open macOS MediaSession");
    session.set_actions(&[
        MediaAction::Play,
        MediaAction::Pause,
        MediaAction::NextTrack,
        MediaAction::PreviousTrack,
        MediaAction::SeekTo,
    ]);
    session.set_now_playing(Some(
        NowPlaying::new()
            .title("Test Track")
            .artist("Rune")
            .album("Tests")
            .duration(120.0)
            .track_number(1)
            .queue(0, 2),
    ));
    session.set_playback(MediaPlayback::playing(15.0, 1.0));
    session.set_playback(MediaPlayback::buffering(16.0));
    session.set_playback(MediaPlayback::paused(16.0));
    session.clear();
    drop(session);
}
