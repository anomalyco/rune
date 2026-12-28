use super::*;
use rune_core::machine::Effects;

const S1: (u32, u32) = (640, 360);
const S2: (u32, u32) = (1280, 720);
const FRAME: f64 = 1.0 / 30.0;

// ---------------------------------------------------------------------------
// 1. Exhaustive walk: LayerChannel vs literal origin/dev 5-field reference
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum LayerOp {
    AskNone,
    AskS1,
    AskS2,
    FollowOk,
    FollowErr,
    PresentOk(u32),
    BlitOrPresentErr,
    Flush,
}

#[derive(Clone, Debug)]
struct DevLayerRef {
    // Literal transcription of origin/dev's Inbox layer fields + Decoder::layer.
    layer: Option<(u32, u32)>,
    layer_surface: Option<u64>,
    layer_shown: Option<((u32, u32), u32)>,
    layer_presented: Option<(f64, u32)>,
    layer_refused: bool,
    decoder_layer: Option<(u64, (u32, u32))>,
    next_id: u64,
}

impl Default for DevLayerRef {
    fn default() -> Self {
        Self {
            layer: None,
            layer_surface: None,
            layer_shown: None,
            layer_presented: None,
            layer_refused: false,
            decoder_layer: None,
            next_id: 1,
        }
    }
}

impl DevLayerRef {
    fn apply(&mut self, op: LayerOp, pts: f64) -> bool {
        match op {
            LayerOp::AskNone | LayerOp::AskS1 | LayerOp::AskS2 => {
                let ask = match op {
                    LayerOp::AskNone => None,
                    LayerOp::AskS1 => Some(S1),
                    LayerOp::AskS2 => Some(S2),
                    _ => unreachable!(),
                };
                // differs from dev: once Refused, decoder_layer is already torn down, so Ask
                // neither stores a new request nor pokes the decoder.
                if self.layer_refused {
                    return false;
                }
                let changed = self.layer != ask;
                self.layer = ask;
                changed
            }
            LayerOp::FollowOk => {
                let Some(size) = self.layer.filter(|_| !self.layer_refused) else {
                    if self.layer.is_none() && self.decoder_layer.take().is_some() {
                        self.layer_surface = None;
                        self.layer_shown = None;
                    }
                    return false;
                };
                match &mut self.decoder_layer {
                    Some((_, cur)) => *cur = size,
                    None => {
                        let id = self.next_id;
                        self.next_id += 1;
                        self.layer_surface = Some(id);
                        self.decoder_layer = Some((id, size));
                    }
                }
                false
            }
            LayerOp::FollowErr => {
                let Some(_) = self.layer.filter(|_| !self.layer_refused) else {
                    if self.layer.is_none() && self.decoder_layer.take().is_some() {
                        self.layer_surface = None;
                        self.layer_shown = None;
                    }
                    return false;
                };
                self.layer_refused = true;
                self.layer_surface = None;
                self.layer_shown = None;
                self.decoder_layer = None;
                false
            }
            LayerOp::PresentOk(generation) => {
                if let Some((_, size)) = self.decoder_layer
                    && self.layer.is_some()
                    && !self.layer_refused
                {
                    self.layer_presented = Some((pts, generation));
                    self.layer_shown = Some((size, generation));
                }
                false
            }
            LayerOp::BlitOrPresentErr => {
                if self.decoder_layer.is_some() && self.layer.is_some() && !self.layer_refused {
                    self.layer_refused = true;
                    // differs from dev: blit/present refusal atomically clears layer_surface,
                    // layer_shown, and decoder_layer instead of leaving stale surface/shown
                    // alongside layer_refused = true.
                    self.layer_surface = None;
                    self.layer_shown = None;
                    self.decoder_layer = None;
                }
                false
            }
            LayerOp::Flush => {
                // differs from dev: Inbox::flush clears stale layer_shown and layer_presented
                // atomically instead of leaving pre-seek layer state behind.
                self.layer_shown = None;
                self.layer_presented = None;
                false
            }
        }
    }

    fn status(&self, running: bool, generation: u32) -> LayerQuery<u64> {
        let showing = running
            && !self.layer_refused
            && self.layer.is_some_and(|size| self.layer_shown == Some((size, generation)));
        LayerQuery { surface: self.layer_surface, showing, refused: self.layer_refused }
    }

    fn is_showing(&self, size: (u32, u32), generation: u32) -> bool {
        // differs from dev: requires the active ask to match `size` so a pending Ask(None) or
        // resize immediately reports not showing.
        !self.layer_refused && self.layer == Some(size) && self.layer_shown == Some((size, generation))
    }

    fn presented(&self, generation: u32) -> Option<f64> {
        self.layer_presented.filter(|(_, g)| *g == generation).map(|(p, _)| p)
    }
}

#[derive(Clone, Debug)]
struct ProdLayerHarness {
    channel: LayerChannel<u64>,
    decoder_layer: Option<(u64, (u32, u32))>,
    next_id: u64,
}

impl Default for ProdLayerHarness {
    fn default() -> Self {
        Self { channel: LayerChannel::default(), decoder_layer: None, next_id: 1 }
    }
}

impl ProdLayerHarness {
    fn apply(&mut self, op: LayerOp, pts: f64) -> bool {
        match op {
            LayerOp::AskNone => !step_layer(&mut self.channel, LayerEvent::Ask(None)).is_empty(),
            LayerOp::AskS1 => !step_layer(&mut self.channel, LayerEvent::Ask(Some(S1))).is_empty(),
            LayerOp::AskS2 => !step_layer(&mut self.channel, LayerEvent::Ask(Some(S2))).is_empty(),
            LayerOp::FollowOk => {
                match self.channel.follow_action(self.decoder_layer.is_some()) {
                    LayerAction::None => {}
                    LayerAction::Create(size) => {
                        let id = self.next_id;
                        self.next_id += 1;
                        self.decoder_layer = Some((id, size));
                        step_layer(&mut self.channel, LayerEvent::Attach(id));
                    }
                    LayerAction::Resize(size) => {
                        if let Some((_, cur)) = &mut self.decoder_layer {
                            *cur = size;
                        }
                    }
                    LayerAction::Destroy => {
                        self.decoder_layer = None;
                        step_layer(&mut self.channel, LayerEvent::Detach);
                    }
                }
                false
            }
            LayerOp::FollowErr => {
                match self.channel.follow_action(self.decoder_layer.is_some()) {
                    LayerAction::None => {}
                    LayerAction::Create(_) | LayerAction::Resize(_) => {
                        self.decoder_layer = None;
                        step_layer(&mut self.channel, LayerEvent::Refuse);
                    }
                    LayerAction::Destroy => {
                        self.decoder_layer = None;
                        step_layer(&mut self.channel, LayerEvent::Detach);
                    }
                }
                false
            }
            LayerOp::PresentOk(generation) => {
                if let Some((_, size)) = self.decoder_layer
                    && self.channel.wants_present()
                {
                    step_layer(&mut self.channel, LayerEvent::NotePresented { pts, generation });
                    step_layer(&mut self.channel, LayerEvent::MarkShown { size, generation });
                }
                false
            }
            LayerOp::BlitOrPresentErr => {
                if self.decoder_layer.is_some() && self.channel.wants_present() {
                    self.decoder_layer = None;
                    step_layer(&mut self.channel, LayerEvent::Refuse);
                }
                false
            }
            LayerOp::Flush => {
                step_layer(&mut self.channel, LayerEvent::Flush);
                false
            }
        }
    }

    fn check_invariants(&self, trace: &[LayerOp]) {
        // Production invariant: decoder_layer exists iff LayerChannel::Active.
        assert_eq!(
            self.decoder_layer.is_some(),
            matches!(self.channel, LayerChannel::Active { .. }),
            "decoder_layer out of sync with channel {:?} after {trace:?}",
            self.channel
        );
        for running in [false, true] {
            for g in [1u32, 2] {
                let st = self.channel.status(running, g);
                if st.refused {
                    assert_eq!(st.surface, None, "refused cannot expose surface: {trace:?}");
                    assert!(!st.showing, "refused cannot be showing: {trace:?}");
                    assert!(!self.channel.wants_present(), "refused cannot want present: {trace:?}");
                }
                if st.showing {
                    assert!(st.surface.is_some(), "showing requires live surface: {trace:?}");
                    assert!(!st.refused, "showing cannot be refused: {trace:?}");
                    assert!(running, "showing requires running: {trace:?}");
                }
            }
        }
    }
}

#[test]
fn layer_channel_exhaustive_walk_matches_reference_and_preserves_invariants() {
    let alphabet = [
        LayerOp::AskNone,
        LayerOp::AskS1,
        LayerOp::AskS2,
        LayerOp::FollowOk,
        LayerOp::FollowErr,
        LayerOp::PresentOk(1),
        LayerOp::PresentOk(2),
        LayerOp::BlitOrPresentErr,
        LayerOp::Flush,
    ];
    fn walk(
        depth: usize,
        alphabet: &[LayerOp],
        dev: &DevLayerRef,
        prod: &ProdLayerHarness,
        trace: &mut Vec<LayerOp>,
    ) {
        if depth == 0 {
            return;
        }
        for &op in alphabet {
            let mut d = dev.clone();
            let mut p = prod.clone();
            let pts = (trace.len() + 1) as f64;
            trace.push(op);
            let dev_poke = d.apply(op, pts);
            let prod_poke = p.apply(op, pts);
            assert_eq!(prod_poke, dev_poke, "poke mismatch after {trace:?}");
            p.check_invariants(trace);
            for running in [false, true] {
                for g in [1u32, 2] {
                    assert_eq!(p.channel.status(running, g), d.status(running, g), "status({running}, {g}) after {trace:?}");
                    assert_eq!(p.channel.presented(g), d.presented(g), "presented({g}) after {trace:?}");
                    for sz in [S1, S2] {
                        assert_eq!(
                            p.channel.is_showing(sz, g),
                            d.is_showing(sz, g),
                            "is_showing({sz:?}, {g}) after {trace:?}"
                        );
                    }
                }
            }
            walk(depth - 1, alphabet, &d, &p, trace);
            trace.pop();
        }
    }

    let mut trace = Vec::new();
    // 9^5 = 59,049 sequences (all interleaved UI/decoder/error/flush orderings up to length 5).
    walk(5, &alphabet, &DevLayerRef::default(), &ProdLayerHarness::default(), &mut trace);
}

#[test]
fn layer_flush_clears_shown_and_presented_while_keeping_live_surface_or_refusal() {
    // Active layer: Flush resets shown & last_presented atomically, preserving surface & ask.
    let mut ch = LayerChannel::default();
    assert_eq!(step_layer(&mut ch, LayerEvent::Ask(Some(S1))), Effects::one(LayerEffect::PokeDecoder));
    step_layer(&mut ch, LayerEvent::Attach(42));
    step_layer(&mut ch, LayerEvent::NotePresented { pts: 3.5, generation: 1 });
    step_layer(&mut ch, LayerEvent::MarkShown { size: S1, generation: 1 });
    assert!(ch.status(true, 1).showing);
    assert_eq!(ch.presented(1), Some(3.5));

    step_layer(&mut ch, LayerEvent::Flush);
    let st = ch.status(true, 1);
    assert_eq!(st.surface, Some(42), "live layer handle survives seek flush");
    assert!(!st.showing, "flush must clear stale layer_shown");
    assert!(!st.refused);
    assert_eq!(ch.presented(1), None, "flush must clear stale layer_presented");
    assert_eq!(ch.ask(), Some(S1));

    // Refused layer: Refuse clears surface & shown while keeping last_presented until Flush.
    step_layer(&mut ch, LayerEvent::NotePresented { pts: 4.0, generation: 2 });
    step_layer(&mut ch, LayerEvent::MarkShown { size: S1, generation: 2 });
    step_layer(&mut ch, LayerEvent::Refuse);
    let st = ch.status(true, 2);
    assert_eq!(st, LayerQuery { surface: None, showing: false, refused: true });
    assert_eq!(ch.presented(2), Some(4.0), "unlayer after refusal still sees last presented PTS");
    step_layer(&mut ch, LayerEvent::Flush);
    assert!(ch.status(true, 2).refused, "refusal persists across seek flush");
    assert_eq!(ch.presented(2), None, "flush clears last_presented even when refused");
}

// ---------------------------------------------------------------------------
// 2. Exhaustive walk: EosPhase vs literal origin/dev 3-field reference
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum EosOp {
    VideoEnded,
    ClipEnded(Option<f64>),
    AudioMutedCurrent,
    AudioMutedStale,
    LoopReset,
    SeekNextGen,
}

#[derive(Clone, Copy, Debug)]
struct DevEosRef {
    generation: u32,
    ended: Option<u32>,
    video_ended: Option<u32>,
    audio_end: Option<f64>,
}

impl Default for DevEosRef {
    fn default() -> Self {
        Self { generation: 1, ended: None, video_ended: None, audio_end: None }
    }
}

impl DevEosRef {
    fn apply(&mut self, op: EosOp) -> bool {
        match op {
            EosOp::SeekNextGen => {
                // Inbox::flush resets all EOS fields before decoder switches generation.
                self.generation += 1;
                self.ended = None;
                self.video_ended = None;
                self.audio_end = None;
                false
            }
            EosOp::LoopReset => {
                self.ended = None;
                self.video_ended = None;
                self.audio_end = None;
                false
            }
            EosOp::VideoEnded => {
                if self.ended != Some(self.generation) {
                    self.video_ended = Some(self.generation);
                }
                false
            }
            EosOp::ClipEnded(audio_end) => {
                self.ended = Some(self.generation);
                // differs from dev: Ended implies video_ended for that generation and scopes
                // audio_end inside Ended so stale fields from earlier generations cannot coexist.
                self.video_ended = Some(self.generation);
                self.audio_end = audio_end;
                false
            }
            EosOp::AudioMutedCurrent => {
                if self.ended == Some(self.generation) {
                    self.audio_end.take().is_some()
                } else {
                    false
                }
            }
            EosOp::AudioMutedStale => {
                // differs from dev: muting against a stale generation never mutates the current
                // generation's audio_end (dev did `s.audio_end.take().is_some() && s.ended == Some(gen)`).
                false
            }
        }
    }
}

#[test]
fn eos_phase_exhaustive_walk_matches_reference() {
    let alphabet = [
        EosOp::VideoEnded,
        EosOp::ClipEnded(None),
        EosOp::ClipEnded(Some(12.5)),
        EosOp::AudioMutedCurrent,
        EosOp::AudioMutedStale,
        EosOp::LoopReset,
        EosOp::SeekNextGen,
    ];
    fn walk(
        depth: usize,
        alphabet: &[EosOp],
        dev: DevEosRef,
        prod: EosPhase,
        generation: u32,
        trace: &mut Vec<EosOp>,
    ) {
        if depth == 0 {
            return;
        }
        for &op in alphabet {
            let mut d = dev;
            let mut p = prod;
            let mut g_cur = generation;
            trace.push(op);
            let dev_wake = d.apply(op);
            let ev = match op {
                EosOp::VideoEnded => EosEvent::VideoEnded { generation: g_cur },
                EosOp::ClipEnded(audio_end) => EosEvent::ClipEnded { generation: g_cur, audio_end },
                EosOp::AudioMutedCurrent => EosEvent::AudioMuted { generation: g_cur },
                EosOp::AudioMutedStale => EosEvent::AudioMuted { generation: g_cur.wrapping_sub(1) },
                EosOp::LoopReset => EosEvent::Reset,
                EosOp::SeekNextGen => {
                    g_cur += 1;
                    EosEvent::Reset
                }
            };
            let prod_wake = !step_eos(&mut p, ev).is_empty();
            assert_eq!(prod_wake, dev_wake, "wake mismatch after {trace:?}");
            for g in [g_cur.saturating_sub(1), g_cur, g_cur + 1] {
                assert_eq!(p.is_ended(g), d.ended == Some(g), "is_ended({g}) after {trace:?}");
                assert_eq!(
                    p.is_video_ended(g),
                    d.video_ended == Some(g) || d.ended == Some(g),
                    "is_video_ended({g}) after {trace:?}"
                );
                let dev_audio = if d.ended == Some(g) { d.audio_end } else { None };
                assert_eq!(p.audio_end(g), dev_audio, "audio_end({g}) after {trace:?}");
            }
            walk(depth - 1, alphabet, d, p, g_cur, trace);
            trace.pop();
        }
    }
    let mut trace = Vec::new();
    // 7^5 = 16,807 sequences across seeks, loops, video/clip EOS, and current/stale audio mutes.
    walk(5, &alphabet, DevEosRef::default(), EosPhase::default(), 1, &mut trace);
}

// ---------------------------------------------------------------------------
// 3. Exhaustive walk: Landing vs literal origin/dev 4-field + NEG_INFINITY ref
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct DevLandingRef {
    skip_before: f64,
    passed: Option<f64>,
    kept: bool,
    went_back: bool,
}

impl DevLandingRef {
    fn at(skip_before: f64) -> Self {
        Self { skip_before, passed: None, kept: false, went_back: false }
    }
    fn keyframe() -> Self {
        Self::at(f64::NEG_INFINITY)
    }
    fn keeps(&mut self, time: f64, frame: f64) -> bool {
        let keep = time + frame * 0.5 >= self.skip_before;
        if keep {
            self.kept = true;
        } else {
            self.passed = Some(self.passed.map_or(time, |p| p.max(time)));
        }
        keep
    }
    fn ended(&mut self) -> Option<f64> {
        if self.kept || self.went_back {
            return None;
        }
        let last = self.passed?;
        *self = Self { skip_before: last, passed: None, kept: false, went_back: true };
        Some(last)
    }
}

#[derive(Clone, Copy, Debug)]
enum LandingOp {
    Frame(f64),
    Eos,
}

#[test]
fn landing_exhaustive_walk_matches_dev_exactly() {
    let alphabet = [
        LandingOp::Frame(-0.02),
        LandingOp::Frame(0.5),
        LandingOp::Frame(0.95),
        LandingOp::Frame(0.99),
        LandingOp::Frame(1.05),
        LandingOp::Eos,
    ];
    fn walk(depth: usize, alphabet: &[LandingOp], dev: DevLandingRef, prod: Landing, trace: &mut Vec<LandingOp>) {
        if depth == 0 {
            return;
        }
        for &op in alphabet {
            let mut d = dev;
            let mut p = prod;
            trace.push(op);
            match op {
                LandingOp::Frame(t) => {
                    assert_eq!(p.keeps(t, FRAME), d.keeps(t, FRAME), "keeps({t}) after {trace:?}");
                }
                LandingOp::Eos => {
                    assert_eq!(p.ended(), d.ended(), "ended() after {trace:?}");
                }
            }
            assert_eq!(p.landed(), d.kept, "landed() after {trace:?}");
            let expected_skip = d.skip_before.is_finite().then_some(d.skip_before);
            assert_eq!(p.skip_before(), expected_skip, "skip_before() after {trace:?}");
            walk(depth - 1, alphabet, d, p, trace);
            trace.pop();
        }
    }
    for (dev_init, prod_init) in [
        (DevLandingRef::at(1.0), Landing::at(1.0)),
        (DevLandingRef::keyframe(), Landing::keyframe()),
    ] {
        let mut trace = Vec::new();
        // 6^5 = 7,776 sequences per mode (15,552 total), zero departures from dev.
        walk(5, &alphabet, dev_init, prod_init, &mut trace);
    }
}

// ---------------------------------------------------------------------------
// 4. Exhaustive walk: AudioSkip vs literal origin/dev NEG_INFINITY sentinel
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum AudioSkipOp {
    VideoKept(f64),
    UnmuteAt(f64),
    LoopEpoch(f64),
    RetryLast(f64),
}

#[test]
fn audio_skip_exhaustive_walk_matches_dev_exactly() {
    let alphabet = [
        AudioSkipOp::VideoKept(1.2),
        AudioSkipOp::VideoKept(3.5),
        AudioSkipOp::UnmuteAt(0.8),
        AudioSkipOp::UnmuteAt(2.5),
        AudioSkipOp::LoopEpoch(10.0),
        AudioSkipOp::RetryLast(9.9),
    ];
    fn walk(depth: usize, alphabet: &[AudioSkipOp], dev: f64, prod: AudioSkip, trace: &mut Vec<AudioSkipOp>) {
        if depth == 0 {
            return;
        }
        for &op in alphabet {
            let mut d = dev;
            let mut p = prod;
            trace.push(op);
            match op {
                AudioSkipOp::VideoKept(pts) => {
                    if d.is_infinite() {
                        d = pts;
                    }
                    p.on_video_kept(pts);
                }
                AudioSkipOp::UnmuteAt(pos) => {
                    d = d.max(pos);
                    p.advance_to(pos);
                }
                AudioSkipOp::LoopEpoch(epoch) => {
                    d = epoch;
                    p = AudioSkip::Before(epoch);
                }
                AudioSkipOp::RetryLast(last) => {
                    d = last;
                    p = AudioSkip::Before(last);
                }
            }
            assert_eq!(p.push_threshold(), d, "threshold after {trace:?}");
            for sample_end in [-1.0, 0.0, 1.2, 2.5, 9.9, 10.5] {
                assert_eq!(
                    sample_end <= p.push_threshold(),
                    sample_end <= d,
                    "sample drop decision at {sample_end} after {trace:?}"
                );
            }
            walk(depth - 1, alphabet, d, p, trace);
            trace.pop();
        }
    }
    for (exact, has_video, target) in [
        (false, true, 5.0),
        (true, true, 5.0),
        (false, false, 5.0),
        (true, false, 5.0),
    ] {
        let dev_init = if exact || !has_video { target } else { f64::NEG_INFINITY };
        let prod_init = AudioSkip::for_seek(target, exact, has_video);
        assert_eq!(prod_init.push_threshold(), dev_init);
        let mut trace = Vec::new();
        walk(4, &alphabet, dev_init, prod_init, &mut trace);
    }
}

// ---------------------------------------------------------------------------
// 5. Exhaustive verification: StreamTrack + clip_done + decode policy helpers
// ---------------------------------------------------------------------------

#[test]
fn stream_track_and_clip_done_match_dev_for_every_combination() {
    let tracks = [StreamTrack::Absent, StreamTrack::Open { index: 0 }, StreamTrack::Ended { index: 0 }];
    let audio_tracks = [StreamTrack::Absent, StreamTrack::Open { index: 1 }, StreamTrack::Ended { index: 1 }];
    for v in tracks {
        for a in audio_tracks {
            for output_open in [false, true] {
                let dev_done = !v.is_open() && (!a.is_open() || (v.is_present() && !output_open));
                assert_eq!(clip_done(v, a, output_open), dev_done, "v={v:?} a={a:?} out={output_open}");
            }
        }
    }

    // Absent track stays Absent across mark_ended and reopen.
    let mut absent = StreamTrack::from_index(None);
    assert!(!absent.is_present() && !absent.is_open() && !absent.is_ended() && absent.index().is_none());
    absent.mark_ended();
    assert_eq!(absent, StreamTrack::Absent);
    absent.reopen();
    assert_eq!(absent, StreamTrack::Absent);

    // Present track cycles Open -> Ended -> Open while preserving stream index.
    let mut track = StreamTrack::from_index(Some(7));
    assert!(track.is_present() && track.is_open() && !track.is_ended());
    assert!(track.matches_stream(7) && !track.matches_stream(8));
    track.mark_ended();
    assert!(track.is_present() && !track.is_open() && track.is_ended());
    assert_eq!(track.index(), Some(7));
    assert!(track.matches_stream(7));
    track.reopen();
    assert!(track.is_open() && !track.is_ended());
    assert_eq!(track.index(), Some(7));
}

#[test]
fn decode_policy_helpers_preserve_scheduling_and_drain_math() {
    assert_eq!(next_read(false, false, true, 0), None);
    assert_eq!(next_read(true, false, true, 0), Some(Stream::Sound));
    assert_eq!(next_read(false, true, true, 0), Some(Stream::Picture));
    assert_eq!(next_read(true, true, false, 0), Some(Stream::Picture));
    assert_eq!(next_read(true, true, true, SOUND_BURST - 1), Some(Stream::Sound));
    assert_eq!(next_read(true, true, true, SOUND_BURST), Some(Stream::Picture));

    assert_eq!(drain_end(0.0, 10.0, Some(10.0), Some(12.5)), Some(12.5));
    assert_eq!(next_loop_epoch(0.0, 10.0, Some(12.5), Some(48_000)), 12.5);
    assert_eq!(next_loop_epoch(0.0, 10.0, None, Some(48_000)), 10.0);

    let t = muted_audio_target(Some(60.2), Some(61.0), 1.0, false, true).unwrap();
    assert!((t - (60.0 - MUTE_MARGIN)).abs() < 1e-6);
    assert!(!muted_audio_want(None, 10.0, muted_audio_target(Some(9.95), Some(9.967), 1.0 / 60.0, false, true)));
    assert!(!superseded(6.2, 5.0, 1.0 / 60.0, None));
    assert!(superseded(6.2, 5.0, 1.0 / 60.0, Some(Duration::from_millis(249))));
    assert!(!superseded(6.2, 5.0, 1.0 / 60.0, Some(LAYER_STARVED)));
}

#[test]
fn empty_audio_eos_fails_only_for_unstarted_audio_only_clips_before_end() {
    // Audio-only clip ending at start with zero decoded samples fails (known, unknown, or missing duration).
    assert!(empty_audio_eos(true, false, 0.0, 9.0));
    assert!(empty_audio_eos(true, false, 0.0, 0.0));
    assert!(empty_audio_eos(true, false, 0.0, f64::INFINITY));
    assert!(empty_audio_eos(true, false, 0.0, 0.02));
    // Mid-clip seek returning zero samples also fails.
    assert!(empty_audio_eos(true, false, 2.0, 9.0));
    assert!(empty_audio_eos(true, false, 2.0, f64::INFINITY));
    // Once any sample was decoded, EOS is normal.
    assert!(!empty_audio_eos(true, true, 0.0, 9.0));
    assert!(!empty_audio_eos(true, true, 2.0, 9.0));
    // Seeking to or within the final margin of a known clip end is normal EOS.
    assert!(!empty_audio_eos(true, false, 9.0, 9.0));
    assert!(!empty_audio_eos(true, false, 8.95, 9.0));
    assert!(!empty_audio_eos(true, false, 10.0, 9.0));
    assert!(!empty_audio_eos(true, false, 2.0, 0.0));
    // Video clips keep playing their pictures even if an audio track ends immediately.
    assert!(!empty_audio_eos(false, false, 0.0, 9.0));
}

#[test]
fn next_loop_epoch_absorbs_codec_padding_overrun_without_drifting_picture_cadence() {
    // 3 s 30 fps H.264 + 48 kHz AAC (142 * 1024 / 48_000 = 3.029333... s, +29.33 ms overrun).
    let duration = 3.0;
    let frame = 1.0 / 30.0;
    let aac_len = (142.0 * 1024.0) / 48_000.0;

    // Both B-frame-shifted (0.0667..3.0333) and zero-based (0.0..2.9667) video streams keep exact
    // 1-frame cadence across 6 loops with zero cumulative epoch drift.
    for first_pts in [2.0 * frame, 0.0] {
        let mut epoch = 0.0;
        let mut prev_last_pts: Option<f64> = None;
        for pass in 0..6 {
            let expected_epoch = f64::from(pass) * duration;
            assert!((epoch - expected_epoch).abs() < 1e-12, "pass {pass}: epoch={epoch}");
            let first = epoch + first_pts;
            if let Some(last) = prev_last_pts {
                let gap = first - last;
                assert!(
                    (gap - frame).abs() < 1e-9,
                    "pass {pass} seam gap {gap:.6}s != frame {frame:.6}s (first_pts={first_pts})"
                );
            }
            prev_last_pts = Some(epoch + first_pts + 89.0 * frame);
            let audio_end = epoch + aac_len;
            let next = next_loop_epoch(epoch, duration, Some(audio_end), Some(48_000));
            let skip = AudioSkip::for_loop(next, Some(audio_end));
            // Next pass starts cleanly at `epoch + duration`; audio skip covers pass's padded tail
            // so pass N+1 drops its covered priming packet (3.0000..3.0213) and keeps 3.0213..3.0427.
            assert!((next - (epoch + duration)).abs() < 1e-12);
            assert!((skip.push_threshold() - audio_end).abs() < 1e-12);
            epoch = next;
        }
    }

    // 54 s 60 fps + 48 kHz AAC (2533 * 1024 / 48_000 = 54.037333... s).
    assert_eq!(next_loop_epoch(0.0, 54.0, Some(2533.0 * 1024.0 / 48_000.0), Some(48_000)), 54.0);
    // 44.1 kHz AAC / MP3, 48 kHz HE-AAC SBR (128 ms), and low-rate 16 kHz AAC (128 ms).
    assert_eq!(next_loop_epoch(0.0, 3.0, Some(3.0464), Some(44_100)), 3.0);
    assert_eq!(next_loop_epoch(0.0, 3.0, Some(3.128), Some(48_000)), 3.0);
    assert_eq!(next_loop_epoch(0.0, 5.0, Some(5.128), Some(16_000)), 5.0);
    // Unknown or zero sample rate falls back to EMPTY_AUDIO_EOS_MARGIN (100 ms).
    assert_eq!(next_loop_epoch(0.0, 3.0, Some(3.05), None), 3.0);
    assert_eq!(next_loop_epoch(0.0, 3.0, Some(3.05), Some(0)), 3.0);
    // Non-finite audio_end, shorter audio, and muted playback stay on epoch + duration.
    assert_eq!(next_loop_epoch(0.0, 3.0, Some(f64::NAN), Some(48_000)), 3.0);
    assert_eq!(next_loop_epoch(0.0, 3.0, Some(f64::INFINITY), Some(48_000)), 3.0);
    assert_eq!(next_loop_epoch(0.0, 3.0, Some(2.9), Some(48_000)), 3.0);
    assert_eq!(next_loop_epoch(0.0, 3.0, None, Some(48_000)), 3.0);
    assert_eq!(AudioSkip::for_loop(3.0, None), AudioSkip::Before(3.0));
    assert_eq!(AudioSkip::for_loop(3.0, Some(2.9)), AudioSkip::Before(3.0));
    assert_eq!(AudioSkip::for_loop(3.0, Some(f64::NAN)), AudioSkip::Before(3.0));

    // Genuine trailing audio past codec padding still extends the loop epoch (and skip cutoff).
    assert_eq!(next_loop_epoch(0.0, 10.0, Some(12.5), Some(48_000)), 12.5);
    assert_eq!(AudioSkip::for_loop(12.5, Some(12.5)), AudioSkip::Before(12.5));
    // Overrun reaching or exceeding the clip's own duration still extends so the next pass isn't
    // completely eclipsed by the previous pass's audio.
    assert_eq!(next_loop_epoch(0.0, 0.02, Some(0.0427), Some(48_000)), 0.0427);
}
