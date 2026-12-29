use super::super::{Control, Kind};
use super::audio_tracks::{
    AndroidAudioTrackSync, AudioTrackSession, android_mime_codec, sync, to_audio_track_info,
};
use super::bridge::{AndroidActiveAudioTrack, AndroidAudioTrack};
use std::cell::{Cell, RefCell};

struct FakeTrackSession {
    tracks: Vec<AndroidAudioTrack>,
    active: Cell<AndroidActiveAudioTrack>,
    accept_select: Cell<bool>,
    select_calls: RefCell<Vec<u64>>,
    list_calls: Cell<usize>,
}

impl FakeTrackSession {
    fn new(tracks: Vec<AndroidAudioTrack>, active: AndroidActiveAudioTrack) -> Self {
        Self {
            tracks,
            active: Cell::new(active),
            accept_select: Cell::new(true),
            select_calls: RefCell::new(Vec::new()),
            list_calls: Cell::new(0),
        }
    }
}

impl AudioTrackSession for FakeTrackSession {
    fn audio_tracks(&self) -> (Vec<AndroidAudioTrack>, AndroidActiveAudioTrack) {
        self.list_calls.set(self.list_calls.get() + 1);
        (self.tracks.clone(), self.active.get())
    }

    fn active_audio_track(&self) -> AndroidActiveAudioTrack {
        self.active.get()
    }

    fn select_audio_track(&self, id: u64) -> bool {
        self.select_calls.borrow_mut().push(id);
        if self.accept_select.get() {
            self.active.set(AndroidActiveAudioTrack::Pending);
            true
        } else {
            false
        }
    }
}

fn sample_tracks() -> Vec<AndroidAudioTrack> {
    vec![
        AndroidAudioTrack {
            id: 1,
            mime: "audio/mp4a-latm".into(),
            language: Some(" eng ".into()),
            label: Some("English".into()),
            channels: Some(2),
            is_default: true,
        },
        AndroidAudioTrack {
            id: 2,
            mime: "audio/eac3".into(),
            language: Some("jpn".into()),
            label: Some("   ".into()),
            channels: Some(6),
            is_default: false,
        },
    ]
}

#[test]
fn android_mime_codec_and_track_info_normalize_metadata() {
    assert_eq!(android_mime_codec("audio/mp4a-latm").as_deref(), Some("aac"));
    assert_eq!(android_mime_codec("AUDIO/MPEG").as_deref(), Some("mp3"));
    assert_eq!(android_mime_codec("audio/mpeg-L2").as_deref(), Some("mp2"));
    assert_eq!(android_mime_codec("audio/opus").as_deref(), Some("opus"));
    assert_eq!(android_mime_codec("audio/vorbis").as_deref(), Some("vorbis"));
    assert_eq!(android_mime_codec("audio/flac").as_deref(), Some("flac"));
    assert_eq!(android_mime_codec("audio/ac3").as_deref(), Some("ac3"));
    assert_eq!(android_mime_codec("audio/eac3-joc").as_deref(), Some("eac3"));
    assert_eq!(android_mime_codec("audio/vnd.dts.hd").as_deref(), Some("dts"));
    assert_eq!(android_mime_codec("audio/raw").as_deref(), Some("pcm"));
    assert_eq!(android_mime_codec("audio/x-custom").as_deref(), Some("custom"));
    assert_eq!(android_mime_codec("video/avc"), None);
    assert_eq!(android_mime_codec("  "), None);

    let info = to_audio_track_info(AndroidAudioTrack {
        id: 3,
        mime: "audio/mp4a-latm".into(),
        language: Some("  ".into()),
        label: Some(" Commentary ".into()),
        channels: Some(0),
        is_default: false,
    });
    assert_eq!(info.id, 3);
    assert_eq!(info.language, None);
    assert_eq!(info.label.as_deref(), Some("Commentary"));
    assert_eq!(info.channels, None);
    assert_eq!(info.codec.as_deref(), Some("aac"));
    assert!(!info.is_default);
}

#[test]
fn sync_discovers_once_switches_async_and_rolls_back_on_failure() {
    let mut ctl = Control { kind: Kind::Video, ..Control::default() };
    let mut state = AndroidAudioTrackSync::default();
    let session = FakeTrackSession::new(sample_tracks(), AndroidActiveAudioTrack::Track(1));

    let gen0 = ctl.generation;
    sync(&mut ctl, &mut state, &session, false);
    assert_eq!(session.list_calls.get(), 1);
    assert_eq!(ctl.audio_tracks.tracks.len(), 2);
    assert_eq!(ctl.audio_tracks.tracks[0].language.as_deref(), Some("eng"));
    assert_eq!(ctl.audio_tracks.tracks[1].label, None);
    assert_eq!(ctl.audio_tracks.tracks[1].codec.as_deref(), Some("eac3"));
    assert_eq!(ctl.audio_tracks.active, Some(1));
    assert_ne!(ctl.generation, gen0, "discovery must bump generation to wake listeners");

    // Subsequent idle turn does not re-query tracks.
    sync(&mut ctl, &mut state, &session, false);
    assert_eq!(session.list_calls.get(), 1);

    // Request switch to track 2 (async pending -> completes).
    ctl.audio_tracks.requested = Some(2);
    ctl.audio_tracks.active = Some(2);
    ctl.audio_tracks.request_gen = 1;
    sync(&mut ctl, &mut state, &session, false);
    assert_eq!(*session.select_calls.borrow(), vec![2]);
    assert!(state.awaiting_switch);
    assert_eq!(ctl.audio_tracks.active, Some(2));

    // Still pending keeps optimistic active track.
    sync(&mut ctl, &mut state, &session, false);
    assert_eq!(ctl.audio_tracks.active, Some(2));

    // Worker fails to open decoder for track 2 and rolls back to track 1.
    let gen_before_rb = ctl.generation;
    session.active.set(AndroidActiveAudioTrack::Track(1));
    sync(&mut ctl, &mut state, &session, false);
    assert!(!state.awaiting_switch);
    assert_eq!(ctl.audio_tracks.active, Some(1));
    assert_ne!(ctl.generation, gen_before_rb, "rollback must bump generation to wake listeners");

    // Synchronous rejection rolls back immediately.
    session.accept_select.set(false);
    ctl.audio_tracks.requested = Some(2);
    ctl.audio_tracks.active = Some(2);
    ctl.audio_tracks.request_gen = 2;
    sync(&mut ctl, &mut state, &session, false);
    assert!(!state.awaiting_switch);
    assert_eq!(ctl.audio_tracks.active, Some(1));

    // Rebuilt session re-reads tracks and re-applies requested track.
    session.accept_select.set(true);
    let mut rebuilt = AndroidAudioTrackSync::default();
    sync(&mut ctl, &mut rebuilt, &session, false);
    assert_eq!(session.list_calls.get(), 2);
    assert_eq!(*session.select_calls.borrow(), vec![2, 2, 2]);
    session.active.set(AndroidActiveAudioTrack::Track(2));
    sync(&mut ctl, &mut rebuilt, &session, false);
    assert_eq!(ctl.audio_tracks.active, Some(2));
}

#[test]
fn sync_skips_video_only_audio_only_paired_and_failed_clips() {
    let session = FakeTrackSession::new(sample_tracks(), AndroidActiveAudioTrack::Track(1));

    let mut vo = Control { kind: Kind::Video, video_only: true, ..Control::default() };
    sync(&mut vo, &mut AndroidAudioTrackSync::default(), &session, false);
    assert!(vo.audio_tracks.tracks.is_empty());

    let mut ao = Control { kind: Kind::Audio, ..Control::default() };
    sync(&mut ao, &mut AndroidAudioTrackSync::default(), &session, false);
    assert!(ao.audio_tracks.tracks.is_empty());

    let mut paired = Control { kind: Kind::Video, ..Control::default() };
    sync(&mut paired, &mut AndroidAudioTrackSync::default(), &session, true);
    assert!(paired.audio_tracks.tracks.is_empty());

    let mut failed = Control { kind: Kind::Video, ..Control::default() };
    failed.fail("boom".into());
    sync(&mut failed, &mut AndroidAudioTrackSync::default(), &session, false);
    assert!(failed.audio_tracks.tracks.is_empty());

    assert_eq!(session.list_calls.get(), 0);
}
