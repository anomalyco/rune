use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
struct Recorded {
    actions: Vec<(ActionSet, SkipIntervals)>,
    metadata: Vec<Option<NowPlaying>>,
    playback: Vec<MediaPlayback>,
    repeat_modes: Vec<MediaRepeatMode>,
    rate_ranges: Vec<PlaybackRateRange>,
    custom_actions: Vec<Vec<MediaCustomAction>>,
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

    fn set_repeat_mode(&self, mode: MediaRepeatMode) {
        lock(&self.recorded).repeat_modes.push(mode);
    }

    fn set_playback_rate_range(&self, range: PlaybackRateRange) {
        lock(&self.recorded).rate_ranges.push(range);
    }

    fn set_custom_actions(&self, actions: &[MediaCustomAction]) {
        lock(&self.recorded).custom_actions.push(actions.to_vec());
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
    assert!(MediaCommand::SetPlaybackRate(1.5).apply(&player));
    assert!(!MediaCommand::NextTrack.apply(&player));
    assert!(!MediaCommand::PreviousTrack.apply(&player));
    assert!(!MediaCommand::SetRepeatMode(MediaRepeatMode::One).apply(&player));
    assert!(!MediaCommand::Raise.apply(&player));
    assert!(!MediaCommand::Quit.apply(&player));
    assert!(!MediaCommand::Custom(7).apply(&player));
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
fn repeat_mode_and_raise_quit_are_gated_and_deduplicated() {
    let (session, sink, recorded) = mock_session();
    assert_eq!(session.repeat_mode(), MediaRepeatMode::Off);

    // Setting the default mode is a no-op; changes propagate and deduplicate.
    session.set_repeat_mode(MediaRepeatMode::Off);
    session.set_repeat_mode(MediaRepeatMode::One);
    session.set_repeat_mode(MediaRepeatMode::One);
    session.set_repeat_mode(MediaRepeatMode::All);
    assert_eq!(session.repeat_mode(), MediaRepeatMode::All);
    assert_eq!(
        lock(&recorded).repeat_modes,
        vec![MediaRepeatMode::One, MediaRepeatMode::All]
    );

    // Commands are dropped until their actions are enabled.
    sink.push(MediaCommand::SetRepeatMode(MediaRepeatMode::One));
    sink.push(MediaCommand::Raise);
    sink.push(MediaCommand::Quit);
    assert!(session.drain_commands().is_empty());

    session.set_actions(&[MediaAction::Repeat, MediaAction::Raise, MediaAction::Quit]);
    sink.push(MediaCommand::SetRepeatMode(MediaRepeatMode::One));
    sink.push(MediaCommand::Raise);
    sink.push(MediaCommand::Quit);
    assert_eq!(
        session.drain_commands(),
        vec![
            MediaCommand::SetRepeatMode(MediaRepeatMode::One),
            MediaCommand::Raise,
            MediaCommand::Quit,
        ]
    );

    // `clear()` preserves session-level repeat mode.
    session.clear();
    assert_eq!(session.repeat_mode(), MediaRepeatMode::All);
}

#[test]
fn playback_rate_range_sanitizes_deduplicates_gates_and_clamps() {
    let (session, sink, recorded) = mock_session();
    assert_eq!(session.playback_rate_range(), (0.5, 2.0));

    // Setting the default range is deduplicated.
    session.set_playback_rate_range(0.5, 2.0);
    assert!(lock(&recorded).rate_ranges.is_empty());

    // Non-finite and non-positive bounds keep the existing bound; out-of-range values clamp.
    session.set_playback_rate_range(f32::NAN, 4.0);
    assert_eq!(session.playback_rate_range(), (0.5, 4.0));
    session.set_playback_rate_range(-1.0, 0.0);
    assert_eq!(session.playback_rate_range(), (0.5, 4.0));
    session.set_playback_rate_range(0.001, 100.0);
    assert_eq!(session.playback_rate_range(), (0.01, 64.0));
    session.set_playback_rate_range(1.5, 0.5);
    assert_eq!(session.playback_rate_range(), (1.0, 1.0));
    session.set_playback_rate_range(0.5, 2.0);
    session.set_playback_rate_range(0.5, 2.0);
    assert_eq!(session.playback_rate_range(), (0.5, 2.0));
    assert_eq!(lock(&recorded).rate_ranges.len(), 4);

    // Commands are dropped until `MediaAction::PlaybackRate` is enabled.
    sink.push(MediaCommand::SetPlaybackRate(1.5));
    assert!(session.drain_commands().is_empty());
    assert_eq!(MediaCommand::SetPlaybackRate(1.5).action(), MediaAction::PlaybackRate);

    // When enabled, invalid rates are dropped and out-of-range positive rates clamp.
    session.set_actions(&[MediaAction::PlaybackRate]);
    sink.push(MediaCommand::SetPlaybackRate(f32::NAN));
    sink.push(MediaCommand::SetPlaybackRate(0.0));
    sink.push(MediaCommand::SetPlaybackRate(-1.0));
    sink.push(MediaCommand::SetPlaybackRate(0.25));
    sink.push(MediaCommand::SetPlaybackRate(1.25));
    sink.push(MediaCommand::SetPlaybackRate(3.0));
    assert_eq!(
        session.drain_commands(),
        vec![
            MediaCommand::SetPlaybackRate(0.5),
            MediaCommand::SetPlaybackRate(1.25),
            MediaCommand::SetPlaybackRate(2.0),
        ]
    );

    // `clear()` preserves session-level playback rate range.
    session.clear();
    assert_eq!(session.playback_rate_range(), (0.5, 2.0));

    // Discrete stops for Apple `supportedPlaybackRates`.
    assert_eq!(
        supported_playback_rates(PlaybackRateRange { min: 0.5, max: 2.0 }),
        vec![0.5, 0.75, 1.0, 1.25, 1.5, 2.0]
    );
    assert_eq!(supported_playback_rates(PlaybackRateRange { min: 1.0, max: 1.0 }), vec![1.0]);
    assert_eq!(
        supported_playback_rates(PlaybackRateRange { min: 0.6, max: 1.8 }),
        vec![0.6, 0.75, 1.0, 1.25, 1.5, 1.8]
    );
}

#[test]
fn custom_actions_sanitize_deduplicate_cap_and_gate_commands() {
    let (session, sink, recorded) = mock_session();
    assert!(session.custom_actions().is_empty());

    // Unregistered custom commands are dropped even if `MediaAction::Custom` is listed.
    session.set_actions(&[MediaAction::Custom]);
    sink.push(MediaCommand::Custom(1));
    assert!(session.drain_commands().is_empty());

    // Empty labels, missing icons, and duplicate IDs are filtered out.
    session.set_actions(&[]);
    let repeat = MediaCustomAction::new(1, "Repeat", "ic_repeat_one");
    let like = MediaCustomAction::with_android_icon_res(u32::MAX, "Like", 0x7f08_0001);
    session.set_custom_actions(&[
        MediaCustomAction::new(10, "", "ic_empty"),
        MediaCustomAction::new(11, "No icon", ""),
        MediaCustomAction::with_android_icon_res(12, "Zero res", 0),
        repeat.clone(),
        MediaCustomAction::new(1, "Duplicate", "ic_other"),
        like.clone(),
    ]);
    // Duplicate call is deduplicated.
    session.set_custom_actions(&[repeat.clone(), like.clone()]);

    assert_eq!(session.custom_actions(), vec![repeat.clone(), like.clone()]);
    assert_eq!(lock(&recorded).custom_actions.len(), 1);

    // Registered custom IDs arrive without needing `MediaAction::Custom` in `set_actions`.
    sink.push(MediaCommand::Custom(1));
    sink.push(MediaCommand::Custom(u32::MAX));
    sink.push(MediaCommand::Custom(99));
    assert_eq!(
        session.drain_commands(),
        vec![MediaCommand::Custom(1), MediaCommand::Custom(u32::MAX)]
    );
    assert_eq!(MediaCommand::Custom(1).action(), MediaAction::Custom);

    // Clearing stops delivering previously registered IDs.
    session.set_custom_actions(&[]);
    sink.push(MediaCommand::Custom(1));
    assert!(session.drain_commands().is_empty());

    // Excess actions are capped at `MAX_CUSTOM_ACTIONS`.
    let many: Vec<_> = (0..(MAX_CUSTOM_ACTIONS as u32 + 5))
        .map(|id| MediaCustomAction::new(id, "Btn", "ic_btn"))
        .collect();
    session.set_custom_actions(&many);
    assert_eq!(session.custom_actions().len(), MAX_CUSTOM_ACTIONS);
}

#[cfg(target_os = "linux")]
#[test]
fn linux_mpris_loop_status_and_root_flags() {
    use rune_dbus::{Interface, Value, VarDict};

    assert_eq!(linux::loop_status_str(MediaRepeatMode::Off), "None");
    assert_eq!(linux::loop_status_str(MediaRepeatMode::One), "Track");
    assert_eq!(linux::loop_status_str(MediaRepeatMode::All), "Playlist");
    assert_eq!(linux::parse_loop_status("None"), Some(MediaRepeatMode::Off));
    assert_eq!(linux::parse_loop_status("Track"), Some(MediaRepeatMode::One));
    assert_eq!(linux::parse_loop_status("Playlist"), Some(MediaRepeatMode::All));
    assert_eq!(linux::parse_loop_status("Invalid"), None);

    let model = Arc::new(Mutex::new(linux::Model::for_test()));
    let sink = CommandSink::default();
    let root = linux::RootInterface { model: Arc::clone(&model), sink: sink.clone() };
    let player = linux::PlayerInterface { model: Arc::clone(&model), sink: sink.clone() };

    // Disabled by default: `LoopStatus` is omitted from `GetAll` and rejects writes.
    assert!(matches!(root.get_property("CanRaise"), Some(Ok(Value::Bool(false)))));
    assert!(matches!(root.get_property("CanQuit"), Some(Ok(Value::Bool(false)))));
    assert!(matches!(player.get_property("LoopStatus"), Some(Err(_))));
    let mut all = VarDict::new();
    player.get_all_properties(&mut all);
    assert!(!all.contains_key("LoopStatus"));
    assert!(matches!(
        player.set_property("LoopStatus", Value::Str("Track".to_owned())),
        Some(Err(_))
    ));

    // Enable `Repeat`, `Raise`, and `Quit`.
    let enabled =
        ActionSet::from_slice(&[MediaAction::Repeat, MediaAction::Raise, MediaAction::Quit]);
    {
        let mut m = lock(&model);
        m.actions = enabled;
        m.repeat_mode = MediaRepeatMode::All;
    }
    sink.set_actions(enabled);

    assert!(matches!(root.get_property("CanRaise"), Some(Ok(Value::Bool(true)))));
    assert!(matches!(root.get_property("CanQuit"), Some(Ok(Value::Bool(true)))));
    assert!(matches!(
        player.get_property("LoopStatus"),
        Some(Ok(Value::Str(ref s))) if s == "Playlist"
    ));
    assert!(matches!(
        player.set_property("LoopStatus", Value::Str("Track".to_owned())),
        Some(Ok(()))
    ));
    assert!(matches!(
        player.set_property("LoopStatus", Value::Str("Bogus".to_owned())),
        Some(Err(_))
    ));
    assert_eq!(sink.drain(), vec![MediaCommand::SetRepeatMode(MediaRepeatMode::One)]);
}

#[cfg(target_os = "linux")]
#[test]
fn linux_mpris_rate_and_bounds() {
    use rune_dbus::{Interface, Value};

    let model = Arc::new(Mutex::new(linux::Model::for_test()));
    let sink = CommandSink::default();
    let player = linux::PlayerInterface { model: Arc::clone(&model), sink: sink.clone() };

    // Introspection advertises `Rate` as `readwrite`.
    let mut xml = String::new();
    player.introspect_properties(&mut xml);
    assert!(xml.contains(r#"<property name="Rate" type="d" access="readwrite"/>"#));

    // With `PlaybackRate` disabled, `MinimumRate` and `MaximumRate` are both `1.0`.
    assert!(matches!(player.get_property("MinimumRate"), Some(Ok(Value::F64(v))) if v == 1.0));
    assert!(matches!(player.get_property("MaximumRate"), Some(Ok(Value::F64(v))) if v == 1.0));
    assert!(matches!(player.set_property("Rate", Value::F64(1.5)), Some(Err(_))));
    assert!(matches!(player.set_property("Rate", Value::F64(-1.0)), Some(Err(_))));
    assert!(matches!(player.set_property("Rate", Value::F64(f64::NAN)), Some(Err(_))));
    assert!(matches!(player.set_property("Rate", Value::Str("1.5".to_owned())), Some(Err(_))));

    // Setting `Rate` to `0.0` acts like `Pause` (including `TogglePlayPause` fallback).
    let toggle_only = ActionSet::from_slice(&[MediaAction::TogglePlayPause]);
    lock(&model).actions = toggle_only;
    sink.set_actions(toggle_only);
    assert!(matches!(player.set_property("Rate", Value::F64(0.0)), Some(Ok(()))));
    assert_eq!(sink.drain(), vec![MediaCommand::TogglePlayPause]);

    // Enabling `PlaybackRate` exposes the configured range and accepts in-range rates.
    let enabled = ActionSet::from_slice(&[MediaAction::Pause, MediaAction::PlaybackRate]);
    lock(&model).actions = enabled;
    sink.set_actions(enabled);
    assert!(matches!(player.get_property("MinimumRate"), Some(Ok(Value::F64(v))) if v == 0.5));
    assert!(matches!(player.get_property("MaximumRate"), Some(Ok(Value::F64(v))) if v == 2.0));
    assert!(matches!(player.set_property("Rate", Value::F64(1.5)), Some(Ok(()))));
    assert!(matches!(player.set_property("Rate", Value::F64(0.25)), Some(Err(_))));
    assert!(matches!(player.set_property("Rate", Value::F64(2.5)), Some(Err(_))));
    assert!(matches!(player.set_property("Rate", Value::F64(0.0)), Some(Ok(()))));
    assert_eq!(
        sink.drain(),
        vec![MediaCommand::SetPlaybackRate(1.5), MediaCommand::Pause]
    );

    // Custom decimal bounds (`0.1..=3.0`) accept both literal `f64` and echoed `f32` values.
    let custom = PlaybackRateRange { min: 0.1, max: 3.0 };
    lock(&model).rate_range = custom;
    sink.set_rate_range(custom);
    assert!(matches!(
        player.get_property("MinimumRate"),
        Some(Ok(Value::F64(v))) if (v - f64::from(0.1_f32)).abs() < 1e-12
    ));
    assert!(matches!(player.get_property("MaximumRate"), Some(Ok(Value::F64(v))) if v == 3.0));
    assert!(matches!(player.set_property("Rate", Value::F64(0.1)), Some(Ok(()))));
    assert!(matches!(player.set_property("Rate", Value::F64(3.0)), Some(Ok(()))));
    assert!(matches!(player.set_property("Rate", Value::F64(0.05)), Some(Err(_))));
    assert!(matches!(player.set_property("Rate", Value::F64(3.5)), Some(Err(_))));
    assert_eq!(
        sink.drain(),
        vec![MediaCommand::SetPlaybackRate(0.1), MediaCommand::SetPlaybackRate(3.0)]
    );

    // Disabling `PlaybackRate` reverts `MinimumRate` and `MaximumRate` to `1.0`.
    let disabled = ActionSet::from_slice(&[MediaAction::Pause]);
    lock(&model).actions = disabled;
    sink.set_actions(disabled);
    assert!(matches!(player.get_property("MinimumRate"), Some(Ok(Value::F64(v))) if v == 1.0));
    assert!(matches!(player.get_property("MaximumRate"), Some(Ok(Value::F64(v))) if v == 1.0));
    assert!(matches!(player.set_property("Rate", Value::F64(1.5)), Some(Err(_))));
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

#[cfg(all(target_os = "windows", feature = "windows-media"))]
#[test]
fn windows_playback_status_reports_buffering_as_playing() {
    // `Windows.Media.MediaPlaybackStatus`: Stopped = 2, Playing = 3, Paused = 4.
    assert_eq!(windows::playback_status(MediaPlaybackState::Playing), 3);
    assert_eq!(windows::playback_status(MediaPlaybackState::Buffering), 3);
    assert_eq!(windows::playback_status(MediaPlaybackState::Paused), 4);
    assert_eq!(windows::playback_status(MediaPlaybackState::Stopped), 2);
    assert_eq!(MediaPlayback::buffering(20.0).effective_rate(), 0.0);
    // `Windows.Media.MediaPlaybackAutoRepeatMode`: None = 0, Track = 1, List = 2.
    assert_eq!(windows::auto_repeat_mode(MediaRepeatMode::Off), 0);
    assert_eq!(windows::auto_repeat_mode(MediaRepeatMode::One), 1);
    assert_eq!(windows::auto_repeat_mode(MediaRepeatMode::All), 2);
    assert_eq!(windows::repeat_mode_from_smtc(0), Some(MediaRepeatMode::Off));
    assert_eq!(windows::repeat_mode_from_smtc(1), Some(MediaRepeatMode::One));
    assert_eq!(windows::repeat_mode_from_smtc(2), Some(MediaRepeatMode::All));
    assert_eq!(windows::repeat_mode_from_smtc(99), None);
}

#[cfg(all(target_os = "macos", feature = "macos-media"))]
#[test]
fn macos_playback_state_reports_buffering_as_playing() {
    assert_eq!(
        apple::macos_playback_state(MediaPlaybackState::Playing),
        apple::PLAYBACK_STATE_PLAYING
    );
    assert_eq!(
        apple::macos_playback_state(MediaPlaybackState::Buffering),
        apple::PLAYBACK_STATE_PLAYING
    );
    assert_eq!(
        apple::macos_playback_state(MediaPlaybackState::Paused),
        apple::PLAYBACK_STATE_PAUSED
    );
    assert_eq!(
        apple::macos_playback_state(MediaPlaybackState::Stopped),
        apple::PLAYBACK_STATE_STOPPED
    );
    assert_eq!(MediaPlayback::buffering(20.0).effective_rate(), 0.0);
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
        MediaAction::Repeat,
    ]);
    assert_eq!(apple::mp_repeat_type(MediaRepeatMode::Off), apple::REPEAT_TYPE_OFF);
    assert_eq!(apple::mp_repeat_type(MediaRepeatMode::One), apple::REPEAT_TYPE_ONE);
    assert_eq!(apple::mp_repeat_type(MediaRepeatMode::All), apple::REPEAT_TYPE_ALL);
    assert_eq!(apple::repeat_mode_from_mp(apple::REPEAT_TYPE_ONE), Some(MediaRepeatMode::One));
    assert_eq!(apple::repeat_mode_from_mp(99), None);
    session.set_repeat_mode(MediaRepeatMode::One);
    assert_eq!(apple::current_macos_repeat_type(), Some(apple::REPEAT_TYPE_ONE));
    session.set_repeat_mode(MediaRepeatMode::All);
    assert_eq!(apple::current_macos_repeat_type(), Some(apple::REPEAT_TYPE_ALL));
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
    assert_eq!(apple::current_macos_playback_state(), Some(apple::PLAYBACK_STATE_PLAYING));
    session.set_playback(MediaPlayback::buffering(16.0));
    assert_eq!(apple::current_macos_playback_state(), Some(apple::PLAYBACK_STATE_PLAYING));
    session.set_playback(MediaPlayback::paused(16.0));
    assert_eq!(apple::current_macos_playback_state(), Some(apple::PLAYBACK_STATE_PAUSED));
    session.clear();
    assert_eq!(apple::current_macos_playback_state(), Some(apple::PLAYBACK_STATE_STOPPED));
    drop(session);
    assert_eq!(apple::current_macos_repeat_type(), Some(apple::REPEAT_TYPE_OFF));
}
