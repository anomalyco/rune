//! Buffering state and waker/generation tests for the Windows Media Foundation backend.

use super::inbox::Inbox;
use super::state::{EosEvent, step_eos};
use super::*;
use crate::native_surface::{ByteFrame, ColorInfo, Format, Orient};
use crate::video::phases;
use machine::Anchor;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const FRAME: f64 = 1.0 / 30.0;

fn make_rig() -> (Player, Arc<Pipe>) {
    let player = Player::file("missing.mp4");
    let pipe = Pipe::new(Inbox::default());
    let meta = Meta { duration: 10.0, size: Some((2, 2)), frame: Some(FRAME), sound: false };
    let picture = mf::Picture {
        coded: (2, 2),
        crop: (0, 0, 2, 2),
        natural: (2, 2),
        format: Format::Nv12Video,
        color: ColorInfo::default(),
        hdr_peak_nits: None,
        orient: Orient::UP,
        frame_duration: Some(FRAME),
    };
    player.shared.ctl.lock().unwrap().open(Ok(meta));
    {
        let mut native = player.shared.native.lock().unwrap();
        native.pipe = Some(pipe.clone());
        native.facts = Some(Facts {
            meta,
            picture: Some(picture),
            sound: None,
            hardware: false,
            gpu: false,
        });
        native.rate = 1.0;
    }
    (player, pipe)
}

fn picture(generation: u32, pts: f64) -> Decoded {
    let bytes = ByteFrame {
        width: 2,
        height: 2,
        format: Format::Nv12Video,
        color: ColorInfo::default(),
        planes: [vec![16; 4], vec![128; 2]],
    };
    Decoded { generation, pts, picture: Pic::Cpu(bytes) }
}

fn sync_and_settle(player: &Player) {
    let changed = {
        let native = player.shared.native.lock().unwrap();
        let mut c = player.shared.ctl.lock().unwrap();
        native.sync_buffering(&mut c)
    };
    player.shared.settle(changed);
}

#[test]
fn phase_is_buffering_only_while_opening_or_buffering_to_play() {
    let now = rune_core::time::now();
    assert!(!Phase::Idle { at: 0.0, seek: None }.is_buffering());
    assert!(Phase::Opening { at: 0.0, play: true, seeking: false }.is_buffering());
    assert!(Phase::Opening { at: 2.0, play: true, seeking: true }.is_buffering());
    assert!(!Phase::Opening { at: 0.0, play: false, seeking: false }.is_buffering());
    assert!(Phase::Buffering { at: 2.0, play: true, seeking: false }.is_buffering());
    assert!(Phase::Buffering { at: 2.0, play: true, seeking: true }.is_buffering());
    assert!(!Phase::Buffering { at: 2.0, play: false, seeking: true }.is_buffering());
    assert!(!Phase::Playing { clock: Anchor { at: now, pos: 0.0, rate: 1.0 } }.is_buffering());
    assert!(!Phase::Paused { at: 1.0 }.is_buffering());
    assert!(!Phase::Ended { at: 10.0 }.is_buffering());
    assert!(!Phase::Failed.is_buffering());
}

#[test]
fn buffering_tracks_open_stall_resume_pause_end_and_failure() {
    let (player, pipe) = make_rig();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    player.set_waker(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::SeqCst);
    }));
    wakes.store(0, Ordering::SeqCst);

    // Opening while playing reports buffering and wakes once.
    phases::step(&mut player.shared.ctl.lock().unwrap(), phases::Event::Play);
    {
        let mut native = player.shared.native.lock().unwrap();
        native.phase = Phase::Opening { at: 0.0, play: true, seeking: false };
        native.playing = true;
    }
    sync_and_settle(&player);
    assert_eq!(player.state(), PlayerState::Playing);
    assert!(player.is_buffering());
    assert!(wakes.load(Ordering::SeqCst) >= 1);

    // Transition to Buffering (still playing) keeps buffering true without extra generation bump.
    let gen_before = player.shared.ctl.lock().unwrap().generation;
    player.shared.native.lock().unwrap().phase =
        Phase::Buffering { at: 2.0, play: true, seeking: false };
    sync_and_settle(&player);
    assert!(player.is_buffering());
    assert_eq!(player.shared.ctl.lock().unwrap().generation, gen_before);

    // First decoded frame lands -> Playing, buffering clears and wakes.
    let start = rune_core::time::now();
    let seek_gen = player.shared.native.lock().unwrap().seeks.current().0;
    pipe.lock().push(picture(seek_gen, 2.0));
    {
        let mut native = player.shared.native.lock().unwrap();
        let mut c = player.shared.ctl.lock().unwrap();
        native.show(&player.shared, &mut c, player.surface(), start, 0.0);
        assert!(native.sync_buffering(&mut c));
    }
    player.shared.settle(false);
    assert!(!player.is_buffering());
    assert_eq!(player.state(), PlayerState::Playing);

    // Queue runs dry past the stall threshold -> Buffering (not seeking), state stays Playing.
    let gen_playing = player.shared.ctl.lock().unwrap().generation;
    let wakes_playing = wakes.load(Ordering::SeqCst);
    {
        let mut native = player.shared.native.lock().unwrap();
        let mut c = player.shared.ctl.lock().unwrap();
        native.show(
            &player.shared,
            &mut c,
            player.surface(),
            start + Duration::from_millis(500),
            0.0,
        );
        assert!(native.sync_buffering(&mut c));
    }
    player.shared.settle(false);
    assert!(player.is_buffering());
    assert!(!player.is_seeking());
    assert_eq!(player.state(), PlayerState::Playing);
    assert_ne!(player.shared.ctl.lock().unwrap().generation, gen_playing);
    assert!(wakes.load(Ordering::SeqCst) > wakes_playing);

    // Pausing while stalled clears buffering immediately.
    phases::step(&mut player.shared.ctl.lock().unwrap(), phases::Event::Pause);
    assert!(!player.is_buffering());

    // Resuming while still in Buffering reports buffering again; EOS clears it.
    phases::step(&mut player.shared.ctl.lock().unwrap(), phases::Event::Play);
    {
        let mut native = player.shared.native.lock().unwrap();
        let mut c = player.shared.ctl.lock().unwrap();
        native.reconcile(&player.shared, &mut c, start + Duration::from_millis(600), false);
        native.sync_buffering(&mut c);
    }
    assert!(player.is_buffering());

    step_eos(&mut pipe.lock().eos, EosEvent::ClipEnded { generation: seek_gen, audio_end: None });
    {
        let mut native = player.shared.native.lock().unwrap();
        let mut c = player.shared.ctl.lock().unwrap();
        native.show(
            &player.shared,
            &mut c,
            player.surface(),
            start + Duration::from_millis(700),
            0.0,
        );
        native.sync_buffering(&mut c);
    }
    assert_eq!(player.state(), PlayerState::Ended);
    assert!(!player.is_buffering());

    // Failure also clears buffering.
    let (failing, _) = make_rig();
    phases::step(&mut failing.shared.ctl.lock().unwrap(), phases::Event::Play);
    failing.shared.native.lock().unwrap().phase =
        Phase::Buffering { at: 0.0, play: true, seeking: false };
    assert!(failing.is_buffering());
    failing.shared.ctl.lock().unwrap().fail("network error".into());
    assert!(!failing.is_buffering());
}

#[test]
fn headless_without_pipe_never_reports_buffering() {
    let player = Player::file("missing.mp4");
    phases::step(&mut player.shared.ctl.lock().unwrap(), phases::Event::Play);
    player.shared.native.lock().unwrap().phase =
        Phase::Buffering { at: 0.0, play: true, seeking: false };
    if !playback_enabled() {
        assert!(!player.is_buffering());
    }
}
