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

#[test]
fn push_or_toggle_falls_back_only_for_play_and_pause() {
    let (session, sink, _) = mock_session();
    session.set_actions(&[MediaAction::TogglePlayPause]);
    sink.push(MediaCommand::Play);
    sink.push_or_toggle(MediaCommand::Play);
    sink.push_or_toggle(MediaCommand::Pause);
    sink.push_or_toggle(MediaCommand::Stop);
    sink.push_or_toggle(MediaCommand::NextTrack);
    assert_eq!(
        session.drain_commands(),
        vec![MediaCommand::TogglePlayPause, MediaCommand::TogglePlayPause]
    );

    session.set_actions(&[MediaAction::Play, MediaAction::TogglePlayPause]);
    sink.push_or_toggle(MediaCommand::Play);
    sink.push_or_toggle(MediaCommand::Pause);
    assert_eq!(
        session.drain_commands(),
        vec![MediaCommand::Play, MediaCommand::TogglePlayPause]
    );

    session.set_actions(&[MediaAction::Play, MediaAction::Pause]);
    sink.push_or_toggle(MediaCommand::Play);
    sink.push_or_toggle(MediaCommand::Pause);
    assert_eq!(session.drain_commands(), vec![MediaCommand::Play, MediaCommand::Pause]);

    session.set_actions(&[MediaAction::NextTrack]);
    sink.push_or_toggle(MediaCommand::Play);
    sink.push_or_toggle(MediaCommand::Pause);
    assert!(session.drain_commands().is_empty());
}

#[test]
fn resolve_play_pause_pauses_while_playing_or_buffering() {
    let discrete = ActionSet::from_slice(&[MediaAction::Play, MediaAction::Pause]);
    assert_eq!(resolve_play_pause(discrete, MediaPlaybackState::Playing), MediaCommand::Pause);
    assert_eq!(resolve_play_pause(discrete, MediaPlaybackState::Buffering), MediaCommand::Pause);
    assert_eq!(resolve_play_pause(discrete, MediaPlaybackState::Paused), MediaCommand::Play);
    assert_eq!(resolve_play_pause(discrete, MediaPlaybackState::Stopped), MediaCommand::Play);

    let with_toggle = ActionSet::from_slice(&[
        MediaAction::Play,
        MediaAction::Pause,
        MediaAction::TogglePlayPause,
    ]);
    assert_eq!(
        resolve_play_pause(with_toggle, MediaPlaybackState::Buffering),
        MediaCommand::TogglePlayPause
    );
    assert_eq!(
        resolve_play_pause(with_toggle, MediaPlaybackState::Paused),
        MediaCommand::TogglePlayPause
    );
}

#[test]
fn same_track_keeps_identity_across_duration_and_artwork_updates() {
    let base = NowPlaying::new().title("Song").artist("Artist").album("Album").track_number(2);
    assert!(!same_track(None, &base));

    let with_duration = base.clone().duration(200.0);
    let with_art = with_duration
        .clone()
        .artwork(MediaArtwork::url("https://example.com/cover.png"))
        .queue(1, 4);
    assert!(same_track(Some(&base), &with_duration));
    assert!(same_track(Some(&with_duration), &with_art));

    assert!(!same_track(Some(&base), &base.clone().title("Other")));
    assert!(!same_track(Some(&base), &base.clone().artist("Other")));
    assert!(!same_track(Some(&base), &base.clone().album("Other")));
    assert!(!same_track(Some(&base), &base.clone().track_number(3)));

    let q1 = base.clone().track_id("q-1");
    let q1_renamed = q1.clone().title("Song (Remastered)").duration(210.0);
    let q2 = base.clone().track_id("q-2");
    assert!(same_track(Some(&q1), &q1_renamed));
    assert!(!same_track(Some(&q1), &q2));
    assert!(!same_track(Some(&base), &q1));
    assert!(!same_track(Some(&q1), &base));

    assert_eq!(NowPlaying::new().track_id("").track_id, None);
    let mut raw = NowPlaying::new();
    raw.track_id = Some(String::new());
    assert_eq!(raw.sanitized().track_id, None);
}

#[test]
fn native_status_reports_buffering_as_playing_with_zero_rate() {
    assert_eq!(MediaPlaybackState::Playing.native_status(), NativePlaybackStatus::Playing);
    assert_eq!(MediaPlaybackState::Buffering.native_status(), NativePlaybackStatus::Playing);
    assert_eq!(MediaPlaybackState::Paused.native_status(), NativePlaybackStatus::Paused);
    assert_eq!(MediaPlaybackState::Stopped.native_status(), NativePlaybackStatus::Stopped);

    let buffering = MediaPlayback::buffering(20.0);
    assert_eq!(buffering.state.native_status(), NativePlaybackStatus::Playing);
    assert_eq!(buffering.effective_rate(), 0.0);
    assert_eq!(buffering.position, 20.0);
    assert_eq!(buffering.rate, 1.0);
}

#[cfg(all(target_os = "windows", feature = "windows-media"))]
#[test]
fn windows_smtc_maps_buffering_to_playing() {
    assert_eq!(
        windows::smtc_playback_status(MediaPlaybackState::Playing),
        windows::smtc_playback_status(MediaPlaybackState::Buffering),
    );
    assert_ne!(
        windows::smtc_playback_status(MediaPlaybackState::Buffering),
        windows::smtc_playback_status(MediaPlaybackState::Paused),
    );
    assert_ne!(
        windows::smtc_playback_status(MediaPlaybackState::Paused),
        windows::smtc_playback_status(MediaPlaybackState::Stopped),
    );
}

#[cfg(all(target_os = "macos", feature = "macos-media"))]
#[test]
fn macos_now_playing_maps_buffering_to_playing() {
    assert_eq!(
        apple::macos_playback_state(MediaPlaybackState::Playing),
        apple::macos_playback_state(MediaPlaybackState::Buffering),
    );
    assert_ne!(
        apple::macos_playback_state(MediaPlaybackState::Buffering),
        apple::macos_playback_state(MediaPlaybackState::Paused),
    );
    assert_ne!(
        apple::macos_playback_state(MediaPlaybackState::Paused),
        apple::macos_playback_state(MediaPlaybackState::Stopped),
    );
}

#[cfg(target_os = "linux")]
#[test]
fn linux_model_buffering_and_stable_track_id() {
    let mut model = linux::Model::for_test();
    assert_eq!(model.track_path().as_str(), "/org/mpris/MediaPlayer2/TrackList/NoTrack");

    let song = NowPlaying::new().title("Song").artist("Artist");
    model.set_metadata(Some(&song));
    assert_eq!(model.track_path().as_str(), "/dev/rune/MediaPlayer2/Track/1");

    let with_dur = song.clone().duration(200.0);
    model.set_metadata(Some(&with_dur));
    assert_eq!(model.track_path().as_str(), "/dev/rune/MediaPlayer2/Track/1");

    let with_art = with_dur.artwork(MediaArtwork::url("https://example.com/cover.png"));
    model.set_metadata(Some(&with_art));
    assert_eq!(model.track_path().as_str(), "/dev/rune/MediaPlayer2/Track/1");

    let next = NowPlaying::new().title("Next").artist("Artist");
    model.set_metadata(Some(&next));
    assert_eq!(model.track_path().as_str(), "/dev/rune/MediaPlayer2/Track/2");

    model.set_metadata(None);
    assert_eq!(model.track_path().as_str(), "/org/mpris/MediaPlayer2/TrackList/NoTrack");

    model.set_metadata(Some(&next));
    assert_eq!(model.track_path().as_str(), "/dev/rune/MediaPlayer2/Track/3");

    model.playback = MediaPlayback::buffering(5.0);
    assert_eq!(model.playback_status(), "Playing");
    assert_eq!(model.playback.effective_rate(), 0.0);
    assert_eq!(model.current_position_secs(), 5.0);

    model.playback = MediaPlayback::paused(5.0);
    assert_eq!(model.playback_status(), "Paused");

    model.playback = MediaPlayback::stopped();
    assert_eq!(model.playback_status(), "Stopped");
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
