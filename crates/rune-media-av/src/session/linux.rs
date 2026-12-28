//! Linux MPRIS2 media-session backend (`org.mpris.MediaPlayer2` and
//! `org.mpris.MediaPlayer2.Player`) served over the session D-Bus via `rune-dbus`.

#![forbid(unsafe_code)]

use super::{
    ActionSet, CommandSink, MediaAction, MediaArtwork, MediaCommand, MediaPlayback,
    MediaPlaybackState, MediaRepeatMode, MediaSessionConfig, MediaSessionError, NowPlaying,
    RateRange, SessionBackend, SkipIntervals, resolve_play_pause, same_track, sanitize_mpris_name,
};
use crate::lock::lock;
use rune_dbus::{
    CallContext, Connection, Decoder, EncodedBody, Interface, MethodError, ObjectPath, PollSource,
    TryRecv, Value, VarDict, WakeSender, dbus_properties, fdo, poll_until, wake_channel,
};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const MPRIS_PATH: &str = "/org/mpris/MediaPlayer2";
const ROOT_IFACE: &str = "org.mpris.MediaPlayer2";
const PLAYER_IFACE: &str = "org.mpris.MediaPlayer2.Player";
const NO_TRACK_PATH: &str = "/org/mpris/MediaPlayer2/TrackList/NoTrack";
const RPC_TIMEOUT: Duration = Duration::from_secs(2);
const SEEK_SIGNAL_THRESHOLD_SECS: f64 = 0.5;

pub(super) struct Model {
    identity: String,
    desktop_entry: Option<String>,
    pub(super) actions: ActionSet,
    metadata: Option<NowPlaying>,
    track_seq: u64,
    pub(super) playback: MediaPlayback,
    last_rate: f64,
    pub(super) repeat_mode: MediaRepeatMode,
    pub(super) rate_range: RateRange,
    anchor_at: Instant,
}

impl Model {
    #[cfg(test)]
    pub(super) fn for_test() -> Self {
        Self {
            identity: "Test".to_owned(),
            desktop_entry: None,
            actions: ActionSet::default(),
            metadata: None,
            track_seq: 0,
            playback: MediaPlayback::stopped(),
            last_rate: 1.0,
            repeat_mode: MediaRepeatMode::Off,
            rate_range: RateRange::default(),
            anchor_at: rune_core::time::now(),
        }
    }

    pub(super) fn current_position_secs(&self) -> f64 {
        let rate = self.playback.effective_rate();
        let pos = if rate > 0.0 {
            self.playback.position + self.anchor_at.elapsed().as_secs_f64() * rate
        } else {
            self.playback.position
        };
        if let Some(dur) = self.metadata.as_ref().and_then(|m| m.duration) {
            pos.clamp(0.0, dur)
        } else {
            pos.max(0.0)
        }
    }

    fn current_position_us(&self) -> i64 {
        secs_to_us(self.current_position_secs())
    }

    pub(super) fn playback_status(&self) -> &'static str {
        match self.playback.state {
            // Report buffering as "Playing" (with `Rate` = 0.0) so panels keep the pause button
            // and freeze the position clock during a stall.
            MediaPlaybackState::Playing | MediaPlaybackState::Buffering => "Playing",
            MediaPlaybackState::Paused => "Paused",
            MediaPlaybackState::Stopped => "Stopped",
        }
    }

    pub(super) fn mpris_rate(&self) -> f64 {
        match self.playback.state {
            MediaPlaybackState::Playing => self.playback.effective_rate(),
            // Keep `Rate` = 0.0 while buffering (reported as "Playing") so desktop panels freeze
            // the position clock during a stall.
            MediaPlaybackState::Buffering => 0.0,
            // MPRIS2 forbids `Rate` = 0.0 while paused or stopped; `PlaybackStatus` conveys the
            // pause or stop, and retaining the last playing speed avoids spurious `Rate` changes
            // across pause and resume.
            MediaPlaybackState::Paused | MediaPlaybackState::Stopped => self.last_rate,
        }
    }

    pub(super) fn apply_playback(&mut self, playback: MediaPlayback) -> (VarDict, Option<i64>) {
        let prev_status = self.playback_status();
        let prev_rate = self.mpris_rate();
        let projected = self.current_position_secs();
        if playback.state == MediaPlaybackState::Playing {
            let rate = playback.effective_rate();
            if rate > 0.0 {
                self.last_rate = rate;
            }
        }
        self.playback = playback;
        self.anchor_at = rune_core::time::now();
        let next_status = self.playback_status();
        let next_rate = self.mpris_rate();

        let mut changed = VarDict::new();
        if prev_status != next_status {
            changed.insert("PlaybackStatus".to_owned(), Value::Str(next_status.to_owned()));
        }
        if (prev_rate - next_rate).abs() > f64::EPSILON {
            changed.insert("Rate".to_owned(), Value::F64(next_rate));
        }
        let seeked = (playback.position - projected).abs() > SEEK_SIGNAL_THRESHOLD_SECS;
        (changed, seeked.then(|| secs_to_us(playback.position)))
    }

    pub(super) fn apply_rate_range(&mut self, range: RateRange) -> VarDict {
        let prev = self.rate_range;
        if prev == range {
            return VarDict::new();
        }
        let prev_rate = self.mpris_rate();
        self.rate_range = range;
        self.last_rate = self.last_rate.clamp(f64::from(range.min), f64::from(range.max));
        let next_rate = self.mpris_rate();
        let mut dict = VarDict::new();
        if prev.min != range.min {
            dict.insert("MinimumRate".to_owned(), Value::F64(f64::from(range.min)));
        }
        if prev.max != range.max {
            dict.insert("MaximumRate".to_owned(), Value::F64(f64::from(range.max)));
        }
        if (prev_rate - next_rate).abs() > f64::EPSILON {
            dict.insert("Rate".to_owned(), Value::F64(next_rate));
        }
        dict
    }

    pub(super) fn set_metadata(&mut self, metadata: Option<&NowPlaying>) {
        if let Some(next) = metadata
            && !same_track(self.metadata.as_ref(), next)
        {
            self.track_seq = self.track_seq.wrapping_add(1);
        }
        self.metadata = metadata.cloned();
    }

    pub(super) fn track_path(&self) -> ObjectPath {
        if self.metadata.is_none() {
            ObjectPath::from_static(NO_TRACK_PATH)
        } else {
            ObjectPath::new(format!("/dev/rune/MediaPlayer2/Track/{}", self.track_seq))
                .unwrap_or_else(|_| ObjectPath::from_static(NO_TRACK_PATH))
        }
    }

    fn metadata_dict(&self) -> VarDict {
        let mut dict = VarDict::new();
        dict.insert("mpris:trackid".to_owned(), Value::ObjectPath(self.track_path()));
        let Some(meta) = &self.metadata else {
            return dict;
        };
        if let Some(duration) = meta.duration {
            dict.insert("mpris:length".to_owned(), Value::I64(secs_to_us(duration)));
        }
        if let Some(MediaArtwork::Url { url, .. }) = &meta.artwork
            && !url.is_empty()
        {
            dict.insert("mpris:artUrl".to_owned(), Value::Str(url.clone()));
        }
        if let Some(title) = &meta.title {
            dict.insert("xesam:title".to_owned(), Value::Str(title.clone()));
        }
        if let Some(artist) = &meta.artist {
            dict.insert("xesam:artist".to_owned(), Value::from(vec![artist.clone()]));
        }
        if let Some(album) = &meta.album {
            dict.insert("xesam:album".to_owned(), Value::Str(album.clone()));
        }
        if let Some(album_artist) = &meta.album_artist {
            dict.insert("xesam:albumArtist".to_owned(), Value::from(vec![album_artist.clone()]));
        }
        if let Some(track) = meta.track_number {
            let n = i32::try_from(track).unwrap_or(i32::MAX);
            dict.insert("xesam:trackNumber".to_owned(), Value::I32(n));
        }
        dict
    }

    fn can_play(&self) -> bool {
        self.actions.contains(MediaAction::Play)
            || self.actions.contains(MediaAction::TogglePlayPause)
    }

    fn can_pause(&self) -> bool {
        self.actions.contains(MediaAction::Pause)
            || self.actions.contains(MediaAction::TogglePlayPause)
    }

    fn can_seek(&self) -> bool {
        self.actions.contains(MediaAction::SeekTo)
            || self.actions.contains(MediaAction::SkipForward)
            || self.actions.contains(MediaAction::SkipBackward)
    }
}

fn secs_to_us(secs: f64) -> i64 {
    if !secs.is_finite() || secs <= 0.0 {
        return 0;
    }
    let us = secs * 1_000_000.0;
    if us >= i64::MAX as f64 { i64::MAX } else { us.round() as i64 }
}

pub(super) const fn loop_status_str(mode: MediaRepeatMode) -> &'static str {
    match mode {
        MediaRepeatMode::Off => "None",
        MediaRepeatMode::One => "Track",
        MediaRepeatMode::All => "Playlist",
    }
}

pub(super) fn parse_loop_status(value: &str) -> Option<MediaRepeatMode> {
    match value {
        "None" => Some(MediaRepeatMode::Off),
        "Track" => Some(MediaRepeatMode::One),
        "Playlist" => Some(MediaRepeatMode::All),
        _ => None,
    }
}

pub(super) struct RootInterface {
    pub(super) model: Arc<Mutex<Model>>,
    pub(super) sink: CommandSink,
}

impl Interface for RootInterface {
    fn name(&self) -> &'static str {
        ROOT_IFACE
    }

    fn expected_method_signature(&self, member: &str) -> Option<&'static str> {
        match member {
            "Raise" | "Quit" => Some(""),
            _ => None,
        }
    }

    fn call(
        &self,
        _ctx: &CallContext<'_>,
        member: &str,
        _args: &mut Decoder<'_>,
    ) -> Result<EncodedBody, MethodError> {
        match member {
            "Raise" => {
                self.sink.push(MediaCommand::Raise);
                Ok(EncodedBody::empty())
            }
            "Quit" => {
                self.sink.push(MediaCommand::Quit);
                Ok(EncodedBody::empty())
            }
            _ => Err(MethodError::unknown_method(format!("Unknown method {member}"))),
        }
    }

    fn introspect_methods(&self, out: &mut String) {
        out.push_str("    <method name=\"Raise\"/>\n    <method name=\"Quit\"/>\n");
    }

    dbus_properties!(self, get: {
        "CanQuit": "b" => Ok::<_, MethodError>(lock(&self.model).actions.contains(MediaAction::Quit)),
        "CanRaise": "b" => Ok::<_, MethodError>(lock(&self.model).actions.contains(MediaAction::Raise)),
        "HasTrackList": "b" => Ok::<_, MethodError>(false),
        "Identity": "s" => Ok::<_, MethodError>(lock(&self.model).identity.clone()),
        "DesktopEntry": "s" => lock(&self.model)
            .desktop_entry
            .clone()
            .ok_or_else(|| MethodError::unknown_property("DesktopEntry")),
        "SupportedUriSchemes": "as" => Ok::<_, MethodError>(Vec::<String>::new()),
        "SupportedMimeTypes": "as" => Ok::<_, MethodError>(Vec::<String>::new()),
    });
}

pub(super) struct PlayerInterface {
    pub(super) model: Arc<Mutex<Model>>,
    pub(super) sink: CommandSink,
}

impl Interface for PlayerInterface {
    fn name(&self) -> &'static str {
        PLAYER_IFACE
    }

    fn expected_method_signature(&self, member: &str) -> Option<&'static str> {
        match member {
            "Next" | "Previous" | "Pause" | "PlayPause" | "Stop" | "Play" => Some(""),
            "Seek" => Some("x"),
            "SetPosition" => Some("ox"),
            "OpenUri" => Some("s"),
            _ => None,
        }
    }

    fn call(
        &self,
        _ctx: &CallContext<'_>,
        member: &str,
        args: &mut Decoder<'_>,
    ) -> Result<EncodedBody, MethodError> {
        match member {
            "Next" => self.sink.push(MediaCommand::NextTrack),
            "Previous" => self.sink.push(MediaCommand::PreviousTrack),
            "Stop" => self.sink.push(MediaCommand::Stop),
            "Play" => self.sink.push_or_toggle(MediaCommand::Play),
            "Pause" => self.sink.push_or_toggle(MediaCommand::Pause),
            "PlayPause" => {
                let actions = self.sink.actions();
                let state = lock(&self.model).playback.state;
                self.sink.push(resolve_play_pause(actions, state));
            }
            "Seek" => {
                let offset_us = args
                    .read_i64()
                    .map_err(|e| MethodError::invalid_args(e.to_string()))?;
                let delta_secs = (offset_us as f64) / 1_000_000.0;
                let actions = self.sink.actions();
                if offset_us >= 0 && actions.contains(MediaAction::SkipForward) {
                    self.sink.push(MediaCommand::SkipForward(Some(delta_secs)));
                } else if offset_us < 0 && actions.contains(MediaAction::SkipBackward) {
                    self.sink.push(MediaCommand::SkipBackward(Some(-delta_secs)));
                } else if actions.contains(MediaAction::SeekTo) {
                    let target = (lock(&self.model).current_position_secs() + delta_secs).max(0.0);
                    self.sink.push(MediaCommand::SeekTo(target));
                }
            }
            "SetPosition" => {
                let track_id = args
                    .read_object_path()
                    .map_err(|e| MethodError::invalid_args(e.to_string()))?;
                let pos_us = args
                    .read_i64()
                    .map_err(|e| MethodError::invalid_args(e.to_string()))?;
                if pos_us >= 0 {
                    let matches_track = lock(&self.model).track_path().as_str() == track_id.as_str();
                    if matches_track {
                        self.sink.push(MediaCommand::SeekTo((pos_us as f64) / 1_000_000.0));
                    }
                }
            }
            "OpenUri" => return Err(MethodError::not_supported("OpenUri is not supported")),
            _ => return Err(MethodError::unknown_method(format!("Unknown method {member}"))),
        }
        Ok(EncodedBody::empty())
    }

    fn introspect_methods(&self, out: &mut String) {
        out.push_str(
            "    <method name=\"Next\"/>\n\
             \x20   <method name=\"Previous\"/>\n\
             \x20   <method name=\"Pause\"/>\n\
             \x20   <method name=\"PlayPause\"/>\n\
             \x20   <method name=\"Stop\"/>\n\
             \x20   <method name=\"Play\"/>\n\
             \x20   <method name=\"Seek\"><arg name=\"Offset\" type=\"x\" direction=\"in\"/></method>\n\
             \x20   <method name=\"SetPosition\"><arg name=\"TrackId\" type=\"o\" direction=\"in\"/><arg name=\"Position\" type=\"x\" direction=\"in\"/></method>\n\
             \x20   <method name=\"OpenUri\"><arg name=\"Uri\" type=\"s\" direction=\"in\"/></method>\n\
             \x20   <signal name=\"Seeked\"><arg name=\"Position\" type=\"x\"/></signal>\n",
        );
    }

    dbus_properties!(
        self,
        get: {
            "PlaybackStatus": "s" => Ok::<_, MethodError>(lock(&self.model).playback_status().to_owned()),
            "LoopStatus": "s" => {
                let m = lock(&self.model);
                if m.actions.contains(MediaAction::Repeat) {
                    Ok(loop_status_str(m.repeat_mode).to_owned())
                } else {
                    Err(MethodError::unknown_property("LoopStatus"))
                }
            },
            "Rate": "d" => Ok::<_, MethodError>(lock(&self.model).mpris_rate()),
            "Metadata": "a{sv}" => Ok::<_, MethodError>(lock(&self.model).metadata_dict()),
            "Volume": "d" => Ok::<_, MethodError>(1.0_f64),
            "Position": "x" => Ok::<_, MethodError>(lock(&self.model).current_position_us()),
            "MinimumRate": "d" => Ok::<_, MethodError>(f64::from(lock(&self.model).rate_range.min)),
            "MaximumRate": "d" => Ok::<_, MethodError>(f64::from(lock(&self.model).rate_range.max)),
            "CanGoNext": "b" => Ok::<_, MethodError>(lock(&self.model).actions.contains(MediaAction::NextTrack)),
            "CanGoPrevious": "b" => Ok::<_, MethodError>(lock(&self.model).actions.contains(MediaAction::PreviousTrack)),
            "CanPlay": "b" => Ok::<_, MethodError>(lock(&self.model).can_play()),
            "CanPause": "b" => Ok::<_, MethodError>(lock(&self.model).can_pause()),
            "CanSeek": "b" => Ok::<_, MethodError>(lock(&self.model).can_seek()),
            "CanControl": "b" => Ok::<_, MethodError>(true),
        },
        set: {
            "Rate": Value::F64(raw) => {
                if !raw.is_finite() || raw < 0.0 {
                    Err(MethodError::invalid_args(format!("invalid Rate: {raw}")))
                } else if raw == 0.0 {
                    // MPRIS2 specifies that setting `Rate` to 0 acts like calling `Pause`.
                    self.sink.push_or_toggle(MediaCommand::Pause);
                    Ok(())
                } else if !self.sink.actions().contains(MediaAction::PlaybackRate) {
                    Err(MethodError::not_supported("Rate changes are not enabled"))
                } else {
                    let range = lock(&self.model).rate_range;
                    let clamped = (raw as f32).clamp(range.min, range.max);
                    self.sink.push(MediaCommand::SetPlaybackRate(clamped));
                    Ok(())
                }
            },
            "LoopStatus": Value::Str(ref raw) => {
                if !self.sink.actions().contains(MediaAction::Repeat) {
                    Err(MethodError::not_supported("LoopStatus is not enabled"))
                } else if let Some(mode) = parse_loop_status(raw) {
                    self.sink.push(MediaCommand::SetRepeatMode(mode));
                    Ok(())
                } else {
                    Err(MethodError::invalid_args(format!("invalid LoopStatus: {raw}")))
                }
            },
        }
    );
}

enum WorkerMsg {
    PropertiesChanged {
        iface: &'static str,
        changed: VarDict,
        invalidated: &'static [&'static str],
    },
    Seeked(i64),
}

struct LinuxBackend {
    model: Arc<Mutex<Model>>,
    tx: Mutex<Option<WakeSender<WorkerMsg>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

pub(super) fn is_supported() -> bool {
    true
}

fn claim_bus_name(conn: &Connection, app_id: &str) -> Result<String, MediaSessionError> {
    let suffix = sanitize_mpris_name(app_id);
    let primary = format!("org.mpris.MediaPlayer2.{suffix}");
    let reply = conn
        .request_name(&primary, fdo::REQUEST_NAME_DO_NOT_QUEUE, RPC_TIMEOUT)
        .map_err(|e| MediaSessionError::Backend(format!("RequestName failed: {e}")))?;
    if matches!(reply, fdo::REQUEST_NAME_REPLY_PRIMARY_OWNER | fdo::REQUEST_NAME_REPLY_ALREADY_OWNER)
    {
        return Ok(primary);
    }
    let fallback = format!("{primary}.instance{}", std::process::id());
    let reply = conn
        .request_name(&fallback, fdo::REQUEST_NAME_DO_NOT_QUEUE, RPC_TIMEOUT)
        .map_err(|e| MediaSessionError::Backend(format!("RequestName failed: {e}")))?;
    if matches!(reply, fdo::REQUEST_NAME_REPLY_PRIMARY_OWNER | fdo::REQUEST_NAME_REPLY_ALREADY_OWNER)
    {
        Ok(fallback)
    } else {
        Err(MediaSessionError::Unavailable(format!("MPRIS bus name {fallback} is already owned")))
    }
}

pub(super) fn open(
    config: &MediaSessionConfig,
    sink: CommandSink,
) -> Result<Box<dyn SessionBackend>, MediaSessionError> {
    let identity = if config.display_name.is_empty() {
        config.app_id.clone()
    } else {
        config.display_name.clone()
    };
    let model = Arc::new(Mutex::new(Model {
        identity,
        desktop_entry: config.desktop_entry.clone(),
        actions: ActionSet::default(),
        metadata: None,
        track_seq: 0,
        playback: MediaPlayback::stopped(),
        last_rate: 1.0,
        repeat_mode: MediaRepeatMode::Off,
        rate_range: RateRange::default(),
        anchor_at: rune_core::time::now(),
    }));
    let (tx, rx) = wake_channel::<WorkerMsg>()
        .map_err(|e| MediaSessionError::Backend(format!("wake_channel failed: {e}")))?;
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), MediaSessionError>>(1);
    let app_id = config.app_id.clone();
    let worker_model = Arc::clone(&model);

    let handle = std::thread::Builder::new()
        .name("rune-mpris".into())
        .spawn(move || {
            let conn = match Connection::session_timeout(RPC_TIMEOUT) {
                Ok(c) => c,
                Err(e) => {
                    let _sent = ready_tx.send(Err(MediaSessionError::Unavailable(format!(
                        "D-Bus session bus unavailable: {e}"
                    ))));
                    return;
                }
            };
            conn.serve_at(
                MPRIS_PATH,
                RootInterface { model: Arc::clone(&worker_model), sink: sink.clone() },
            );
            conn.serve_at(MPRIS_PATH, PlayerInterface { model: worker_model, sink });
            let bus_name = match claim_bus_name(&conn, &app_id) {
                Ok(name) => name,
                Err(err) => {
                    conn.close();
                    let _sent = ready_tx.send(Err(err));
                    return;
                }
            };
            if ready_tx.send(Ok(())).is_err() {
                let _rel = conn.release_name(&bus_name, RPC_TIMEOUT);
                conn.close();
                return;
            }

            'worker: loop {
                rx.clear_wakeup();
                loop {
                    match rx.try_recv() {
                        TryRecv::Item(WorkerMsg::PropertiesChanged {
                            iface,
                            changed,
                            invalidated,
                        }) => {
                            let _emitted = conn.emit_properties_changed(
                                MPRIS_PATH,
                                iface,
                                changed,
                                invalidated,
                            );
                        }
                        TryRecv::Item(WorkerMsg::Seeked(pos_us)) => {
                            let _emitted = conn.emit_signal(
                                None,
                                MPRIS_PATH,
                                PLAYER_IFACE,
                                "Seeked",
                                &(pos_us,),
                            );
                        }
                        TryRecv::Empty => break,
                        TryRecv::Closed => break 'worker,
                    }
                }
                let mut sources = [PollSource::read(conn.as_fd()), PollSource::read(rx.as_fd())];
                if poll_until(&mut sources, None).is_err() {
                    break;
                }
                if sources[0].is_readable() && conn.pump_incoming().is_err() {
                    break;
                }
            }
            let _rel = conn.release_name(&bus_name, RPC_TIMEOUT);
            conn.close();
        })
        .map_err(|e| MediaSessionError::Backend(format!("failed to spawn MPRIS worker: {e}")))?;

    match ready_rx.recv() {
        Ok(Ok(())) => Ok(Box::new(LinuxBackend {
            model,
            tx: Mutex::new(Some(tx)),
            worker: Mutex::new(Some(handle)),
        })),
        Ok(Err(err)) => {
            let _joined = handle.join();
            Err(err)
        }
        Err(_) => {
            let _joined = handle.join();
            Err(MediaSessionError::Backend("MPRIS worker exited during startup".to_owned()))
        }
    }
}

impl LinuxBackend {
    fn send(&self, msg: WorkerMsg) {
        if let Some(tx) = lock(&self.tx).as_ref() {
            let _sent = tx.send(msg);
        }
    }
}

impl SessionBackend for LinuxBackend {
    fn set_actions(&self, actions: ActionSet, _intervals: SkipIntervals) {
        let (player_changed, invalidated, root_changed) = {
            let mut m = lock(&self.model);
            let prev = m.actions;
            m.actions = actions;
            let mut player = VarDict::from([
                ("CanGoNext".to_owned(), Value::Bool(actions.contains(MediaAction::NextTrack))),
                (
                    "CanGoPrevious".to_owned(),
                    Value::Bool(actions.contains(MediaAction::PreviousTrack)),
                ),
                ("CanPlay".to_owned(), Value::Bool(m.can_play())),
                ("CanPause".to_owned(), Value::Bool(m.can_pause())),
                ("CanSeek".to_owned(), Value::Bool(m.can_seek())),
            ]);
            let had_repeat = prev.contains(MediaAction::Repeat);
            let has_repeat = actions.contains(MediaAction::Repeat);
            let invalidated: &'static [&'static str] = if has_repeat && !had_repeat {
                player.insert(
                    "LoopStatus".to_owned(),
                    Value::Str(loop_status_str(m.repeat_mode).to_owned()),
                );
                &[]
            } else if had_repeat && !has_repeat {
                &["LoopStatus"]
            } else {
                &[]
            };
            let mut root = VarDict::new();
            if prev.contains(MediaAction::Raise) != actions.contains(MediaAction::Raise) {
                root.insert("CanRaise".to_owned(), Value::Bool(actions.contains(MediaAction::Raise)));
            }
            if prev.contains(MediaAction::Quit) != actions.contains(MediaAction::Quit) {
                root.insert("CanQuit".to_owned(), Value::Bool(actions.contains(MediaAction::Quit)));
            }
            (player, invalidated, root)
        };
        if !root_changed.is_empty() {
            self.send(WorkerMsg::PropertiesChanged {
                iface: ROOT_IFACE,
                changed: root_changed,
                invalidated: &[],
            });
        }
        self.send(WorkerMsg::PropertiesChanged {
            iface: PLAYER_IFACE,
            changed: player_changed,
            invalidated,
        });
    }

    fn set_now_playing(&self, metadata: Option<&NowPlaying>) {
        let changed = {
            let mut m = lock(&self.model);
            m.set_metadata(metadata);
            VarDict::from([("Metadata".to_owned(), Value::from(m.metadata_dict()))])
        };
        self.send(WorkerMsg::PropertiesChanged {
            iface: PLAYER_IFACE,
            changed,
            invalidated: &[],
        });
    }

    fn set_playback(&self, playback: MediaPlayback) {
        let (changed, seeked_us) = lock(&self.model).apply_playback(playback);
        if !changed.is_empty() {
            self.send(WorkerMsg::PropertiesChanged {
                iface: PLAYER_IFACE,
                changed,
                invalidated: &[],
            });
        }
        if let Some(pos_us) = seeked_us {
            self.send(WorkerMsg::Seeked(pos_us));
        }
    }

    fn set_repeat_mode(&self, mode: MediaRepeatMode) {
        let changed = {
            let mut m = lock(&self.model);
            if m.repeat_mode == mode {
                return;
            }
            m.repeat_mode = mode;
            m.actions.contains(MediaAction::Repeat).then(|| {
                VarDict::from([(
                    "LoopStatus".to_owned(),
                    Value::Str(loop_status_str(mode).to_owned()),
                )])
            })
        };
        if let Some(changed) = changed {
            self.send(WorkerMsg::PropertiesChanged {
                iface: PLAYER_IFACE,
                changed,
                invalidated: &[],
            });
        }
    }

    fn set_rate_range(&self, range: RateRange) {
        let changed = lock(&self.model).apply_rate_range(range);
        if !changed.is_empty() {
            self.send(WorkerMsg::PropertiesChanged {
                iface: PLAYER_IFACE,
                changed,
                invalidated: &[],
            });
        }
    }
}

impl Drop for LinuxBackend {
    fn drop(&mut self) {
        // Dropping `WakeSender` closes the channel and wakes `poll_until`.
        lock(&self.tx).take();
        if let Some(handle) = lock(&self.worker).take() {
            let _joined = handle.join();
        }
    }
}
