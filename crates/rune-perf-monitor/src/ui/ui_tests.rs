use std::collections::BTreeMap;
use std::time::Duration;

use rune::time::Instant;
use rune::{Cx, El, Env, FrameOutcome, FrameStage, Runtime, StageBoundary, col};

use super::*;
use crate::{CacheCounts, Capture, Control, MemorySample, MonitorConfig, Usage};

fn at_ms(base: Instant, ms: u64) -> Instant {
    base + Duration::from_millis(ms)
}

fn mem_sample(at: Instant, resident_mb: u64, heap_mb: i64) -> MemorySample {
    let mut usage = Usage::default();
    usage.resident = Some(resident_mb * 1024 * 1024);
    usage.resident_peak = Some((resident_mb + 12) * 1024 * 1024);
    usage.anonymous_resident = Some(resident_mb.saturating_sub(16) * 1024 * 1024);
    usage.private_commit = Some((resident_mb + 20) * 1024 * 1024);
    MemorySample { at, usage, heap_live_bytes: Some(heap_mb * 1024 * 1024) }
}

fn push_drawn(panel: &PerfPanelState, at: Instant, seq: u64, work_ms: f64) {
    let obs = panel.observer();
    obs.observe_encoded_parts_for_test(
        at,
        seq,
        FrameOutcome::Drawn,
        Some(work_ms * 0.6),
        Some(work_ms * 0.4),
        None,
        None,
    );
}

fn push_drawn_with_stage(
    panel: &PerfPanelState,
    at: Instant,
    seq: u64,
    stage: FrameStage,
    work_ms: f64,
) {
    let obs = panel.observer();
    let dur = Duration::from_secs_f64(work_ms / 1_000.0);
    obs.observe_stage_parts_for_test(at, stage, StageBoundary::Begin, Some(seq));
    obs.observe_stage_parts_for_test(at + dur, stage, StageBoundary::End, Some(seq));
    obs.observe_encoded_parts_for_test(
        at + dur,
        seq,
        FrameOutcome::Drawn,
        Some(work_ms * 0.7),
        Some(work_ms * 0.3),
        Some(Duration::from_millis(2)),
        None,
    );
}

// ---- Minimal RFC 8259 JSON parser (zero external crate deps) ------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum JsonVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(BTreeMap<String, JsonVal>),
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn parse(input: &'a str) -> Result<JsonVal, String> {
        let mut p = Self { bytes: input.as_bytes(), pos: 0 };
        let val = p.value()?;
        p.ws();
        if p.pos != p.bytes.len() {
            return Err(format!("trailing bytes at {}", p.pos));
        }
        Ok(val)
    }

    fn ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn expect(&mut self, ch: u8) -> Result<(), String> {
        self.ws();
        match self.peek() {
            Some(b) if b == ch => {
                self.pos += 1;
                Ok(())
            }
            other => Err(format!("expected {:?}, got {other:?} at {}", ch as char, self.pos)),
        }
    }

    fn value(&mut self) -> Result<JsonVal, String> {
        self.ws();
        match self.peek() {
            Some(b'n') => self.lit(b"null", JsonVal::Null),
            Some(b't') => self.lit(b"true", JsonVal::Bool(true)),
            Some(b'f') => self.lit(b"false", JsonVal::Bool(false)),
            Some(b'"') => self.string().map(JsonVal::Str),
            Some(b'[') => self.array(),
            Some(b'{') => self.object(),
            Some(b'-' | b'0'..=b'9') => self.number(),
            other => Err(format!("unexpected byte {other:?} at {}", self.pos)),
        }
    }

    fn lit(&mut self, expected: &[u8], out: JsonVal) -> Result<JsonVal, String> {
        if self.bytes.get(self.pos..self.pos + expected.len()) == Some(expected) {
            self.pos += expected.len();
            Ok(out)
        } else {
            Err(format!("invalid literal at {}", self.pos))
        }
    }

    fn string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out = String::new();
        while let Some(&b) = self.bytes.get(self.pos) {
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let esc = *self.bytes.get(self.pos).ok_or("eof in escape")?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = self.bytes.get(self.pos..self.pos + 4).ok_or("short \\u")?;
                            self.pos += 4;
                            let s = std::str::from_utf8(hex).map_err(|e| e.to_string())?;
                            let code = u16::from_str_radix(s, 16).map_err(|e| e.to_string())?;
                            let ch = char::from_u32(u32::from(code)).ok_or("bad scalar")?;
                            out.push(ch);
                        }
                        other => return Err(format!("bad escape {other}")),
                    }
                }
                0x00..=0x1F => return Err(format!("unescaped control byte {b:#x}")),
                _ => {
                    let start = self.pos - 1;
                    while self.pos < self.bytes.len()
                        && !matches!(self.bytes[self.pos], b'"' | b'\\' | 0x00..=0x1F)
                    {
                        self.pos += 1;
                    }
                    let chunk = std::str::from_utf8(&self.bytes[start..self.pos])
                        .map_err(|e| e.to_string())?;
                    out.push_str(chunk);
                }
            }
        }
        Err("unterminated string".to_owned())
    }

    fn number(&mut self) -> Result<JsonVal, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|e| e.to_string())?;
        let n: f64 = s.parse().map_err(|e: std::num::ParseFloatError| e.to_string())?;
        Ok(JsonVal::Num(n))
    }

    fn array(&mut self) -> Result<JsonVal, String> {
        self.expect(b'[')?;
        let mut items = Vec::new();
        self.ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonVal::Arr(items));
        }
        loop {
            items.push(self.value()?);
            self.ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonVal::Arr(items));
                }
                other => return Err(format!("expected , or ] got {other:?}")),
            }
        }
    }

    fn object(&mut self) -> Result<JsonVal, String> {
        self.expect(b'{')?;
        let mut map = BTreeMap::new();
        self.ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonVal::Obj(map));
        }
        loop {
            let key = self.string()?;
            self.expect(b':')?;
            let val = self.value()?;
            map.insert(key, val);
            self.ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonVal::Obj(map));
                }
                other => return Err(format!("expected , or }} got {other:?}")),
            }
        }
    }
}

// ---- Lifecycle, lease & zero-idle invariants ----------------------------------------------------

#[test]
fn hidden_panel_holds_zero_leases_gate_and_wakes() {
    let base = rune::time::now();
    let mut feed = PerfProcessFeed::new();
    let mut panel = PerfPanelState::default();

    assert!(!panel.is_visible());
    assert!(!panel.has_active_lease());
    assert!(!panel.gate().enabled());
    assert_eq!(feed.active_leases(), 0);

    for step in 0..5u64 {
        let out = panel.poll_with_clock(&mut feed, at_ms(base, step * 500), step as f64 * 0.5, false);
        assert!(!out.changed);
        assert_eq!(out.wake_at, None);
        assert!(!out.cancel_wake);
        assert_eq!(feed.active_leases(), 0);
        assert!(!panel.gate().enabled());
    }
}

#[test]
fn drop_releases_lease_and_disables_gate() {
    let base = rune::time::now();
    let mut feed = PerfProcessFeed::new();
    let gate;
    {
        let mut panel = PerfPanelState::default();
        gate = panel.gate();
        let _ = panel.show(&mut feed, base, 0.0);
        assert_eq!(feed.active_leases(), 1);
        assert!(gate.enabled());
    }
    assert_eq!(feed.active_leases(), 0);
    assert!(!gate.enabled());
}

#[test]
fn multi_window_lease_refcounting_and_freeze_release() {
    let base = rune::time::now();
    let mut feed = PerfProcessFeed::new();
    let mut w1 = PerfPanelState::default();
    let mut w2 = PerfPanelState::default();

    assert_eq!(feed.active_leases(), 0);

    let _ = w1.show(&mut feed, base, 0.0);
    assert_eq!(feed.active_leases(), 1);
    assert!(w1.has_active_lease());
    assert!(!w2.has_active_lease());

    let _ = w2.show(&mut feed, at_ms(base, 50), 0.05);
    assert_eq!(feed.active_leases(), 2);
    assert!(w1.has_active_lease());
    assert!(w2.has_active_lease());

    // Closing W1 keeps the shared ProcessSampler lease held for W2.
    w1.close();
    assert_eq!(feed.active_leases(), 1);
    assert!(!w1.has_active_lease());
    assert!(w2.has_active_lease());

    // Freezing W2 drops the last active lease immediately.
    w2.control(Control::Freeze, at_ms(base, 100), &feed);
    assert_eq!(feed.active_leases(), 0);
    assert!(!w2.has_active_lease());
    assert!(!w2.gate().enabled());

    // Resuming W2 re-acquires its lease.
    w2.control(Control::Resume, at_ms(base, 150), &feed);
    assert_eq!(feed.active_leases(), 1);
    assert!(w2.has_active_lease());
    assert!(w2.gate().enabled());

    // Hiding W2 drops the final lease to 0 and clears cached sampler reading.
    w2.hide(Some(feed.history()));
    assert_eq!(feed.active_leases(), 0);
    assert!(feed.sampler().latest().is_none());
}

#[test]
fn warmup_to_steady_publication_and_trailing_flush_transitions() {
    let base = rune::time::now();
    let mut feed = PerfProcessFeed::new();
    let mut panel = PerfPanelState::default();

    let open = panel.show(&mut feed, base, 0.0);
    assert!(open.changed);
    assert!(panel.is_warming());
    assert!(!panel.is_steady());
    let rev0 = panel.pub_rev();

    // New frame inside 250 ms warmup window arms a one-shot trailing flush instead of publishing immediately.
    push_drawn(&panel, at_ms(base, 50), 1, 2.0);
    let mid_warm = panel.poll_with_clock(&mut feed, at_ms(base, 50), 0.05, true);
    assert!(!mid_warm.changed);
    assert!(mid_warm.wake_at.is_some());
    assert!((mid_warm.wake_at.unwrap() - 0.25).abs() < 1e-3);
    assert_eq!(panel.pub_rev(), rev0);

    // At 250 ms warmup elapses -> publishes frame (still warming on native until first memory sample).
    let at_250 = panel.poll_with_clock(&mut feed, at_ms(base, 250), 0.25, true);
    assert!(at_250.changed);
    assert_eq!(panel.pub_rev(), rev0 + 1);
    #[cfg(not(target_arch = "wasm32"))]
    assert!(panel.is_warming());

    // Push OS memory sample and advance another 250 ms -> transitions to Steady!
    assert!(feed.push_sample(mem_sample(at_ms(base, 400), 128, 64)));
    let at_500 = panel.poll_with_clock(&mut feed, at_ms(base, 500), 0.50, true);
    assert!(at_500.changed);
    assert!(panel.is_steady());
    assert!(!panel.is_warming());
    let rev_steady = panel.pub_rev();

    // In Steady mode, a frame at +400 ms (< 1000 ms) does NOT publish immediately; arms 1.0 s trailing flush.
    push_drawn(&panel, at_ms(base, 900), 2, 2.2);
    let mid_steady = panel.poll_with_clock(&mut feed, at_ms(base, 900), 0.90, true);
    assert!(!mid_steady.changed);
    assert_eq!(panel.pub_rev(), rev_steady);
    assert!(mid_steady.wake_at.is_some());
    assert!((mid_steady.wake_at.unwrap() - 1.50).abs() < 1e-3);

    // At +1000 ms (t = 1500 ms) steady publish fires.
    let flush_steady = panel.poll_with_clock(&mut feed, at_ms(base, 1_500), 1.50, false);
    assert!(flush_steady.changed);
    assert_eq!(panel.pub_rev(), rev_steady + 1);

    // Clear resets frames -> re-enters Warming on next publish.
    panel.control(Control::Clear, at_ms(base, 1_600), &feed);
    let after_clear = panel.poll_with_clock(&mut feed, at_ms(base, 1_600), 1.60, true);
    assert!(after_clear.changed);
    assert!(panel.is_warming());
}

#[test]
fn on_rest_cancels_wake_without_scheduling_another() {
    let base = rune::time::now();
    let mut feed = PerfProcessFeed::new();
    let _ = feed.push_sample(mem_sample(base, 120, 60));
    let mut panel = PerfPanelState::default();
    let open = panel.show(&mut feed, base, 0.0);
    assert!(open.wake_at.is_some());
    push_drawn(&panel, at_ms(base, 300), 1, 1.5);
    let _ = panel.poll_with_clock(&mut feed, at_ms(base, 300), 0.3, true);
    assert!(matches!(
        panel.lifecycle(),
        PanelLifecycle::Visible { timer: IdleTimer::IdleSettle { .. }, .. }
    ));

    panel.on_rest(at_ms(base, 10_300), None);
    if let PanelLifecycle::Visible { timer, control_sync, .. } = panel.lifecycle() {
        assert_eq!(*timer, IdleTimer::Quiet);
        assert_eq!(*control_sync, ControlSync::ActivityOnly);
    } else {
        panic!("expected visible lifecycle");
    }
}

#[test]
fn idle_settle_is_non_rearming_and_suppresses_self_only_draw() {
    let base = rune::time::now();
    let mut feed = PerfProcessFeed::new();
    let _ = feed.push_sample(mem_sample(base, 128, 64));
    let mut panel = PerfPanelState::default();
    let _ = panel.show(&mut feed, base, 0.0);

    // One real app frame transitions into steady state.
    push_drawn(&panel, at_ms(base, 300), 1, 2.0);
    let p1 = panel.poll_with_clock(&mut feed, at_ms(base, 300), 0.3, true);
    assert!(p1.changed);
    assert!(panel.is_steady());

    // Once the 2.15 s idle-settle timer fires with no new draws, activity settles to Idle,
    // timer clears to Quiet (non-rearming), and self-draw suppression arms (`app_changed = false`).
    let p_idle = panel.poll_with_clock(&mut feed, at_ms(base, 2_500), 2.5, false);
    assert!(p_idle.changed);
    assert_eq!(p_idle.wake_at, None);
    assert!(matches!(
        panel.lifecycle(),
        PanelLifecycle::Visible { timer: IdleTimer::Quiet, .. }
    ));
    let rev_idle = panel.pub_rev();

    // The unprompted self-draw (no input_to_frame, no trigger freeze) must not bump raw_gen.
    push_drawn(&panel, at_ms(base, 2_505), 2, 1.1);
    let p_after_self = panel.poll_with_clock(&mut feed, at_ms(base, 3_600), 3.6, false);
    assert!(!p_after_self.changed);
    assert_eq!(p_after_self.wake_at, None);
    assert_eq!(panel.pub_rev(), rev_idle);

    // A subsequent real draw (after the single-shot suppression was consumed) DOES publish.
    push_drawn(&panel, at_ms(base, 3_610), 3, 2.4);
    let p_real = panel.poll_with_clock(&mut feed, at_ms(base, 3_610), 3.61, true);
    assert!(p_real.changed);
    assert_eq!(panel.pub_rev(), rev_idle + 1);
}

#[test]
fn freeze_holds_ring_and_process_snapshot_immutable() {
    let base = rune::time::now();
    let mut feed = PerfProcessFeed::new();
    assert!(feed.push_sample(mem_sample(base, 100, 50)));
    let mut panel = PerfPanelState::default();
    let _ = panel.show(&mut feed, base, 0.0);

    push_drawn(&panel, at_ms(base, 10), 1, 1.8);
    push_drawn(&panel, at_ms(base, 20), 2, 3.1);
    let _ = panel.poll_with_clock(&mut feed, at_ms(base, 300), 0.3, true);

    panel.control(Control::Freeze, at_ms(base, 350), &feed);
    let _ = panel.poll_with_clock(&mut feed, at_ms(base, 350), 0.35, true);
    assert!(panel.is_frozen());
    assert_eq!(feed.active_leases(), 0);

    let frozen_bars = panel.live_ring_bars();
    let frozen_snap = panel.snapshot().unwrap();
    assert_eq!(frozen_bars.len(), 2);
    assert_eq!(
        frozen_snap.process.latest().unwrap().resident_bytes,
        Some(100 * 1024 * 1024)
    );

    // Feed new frames and a much larger memory sample while frozen: neither mutates displayed data.
    push_drawn(&panel, at_ms(base, 400), 3, 25.0);
    push_drawn(&panel, at_ms(base, 420), 4, 30.0);
    assert!(feed.push_sample(mem_sample(at_ms(base, 1_500), 260, 140)));
    let poll_frozen = panel.poll_with_clock(&mut feed, at_ms(base, 2_000), 2.0, true);
    assert!(!poll_frozen.changed);
    assert_eq!(panel.live_ring_bars(), frozen_bars);
    assert_eq!(
        panel.snapshot().unwrap().process.latest().unwrap().resident_bytes,
        Some(100 * 1024 * 1024)
    );

    // Resume re-acquires lease and accepts new frames and updated process memory.
    panel.control(Control::Resume, at_ms(base, 2_100), &feed);
    assert!(!panel.is_frozen());
    assert_eq!(feed.active_leases(), 1);
    push_drawn(&panel, at_ms(base, 2_120), 5, 2.5);
    let poll_resumed = panel.poll_with_clock(&mut feed, at_ms(base, 2_150), 2.15, true);
    assert!(poll_resumed.changed);
    assert_eq!(panel.live_ring_bars().len(), 3);
    assert_eq!(
        panel.snapshot().unwrap().process.latest().unwrap().resident_bytes,
        Some(260 * 1024 * 1024)
    );
}

#[test]
fn armed_trigger_freezes_on_breach_and_drops_lease() {
    let base = rune::time::now();
    let mut feed = PerfProcessFeed::new();
    let mut panel = PerfPanelState::new(MonitorConfig {
        work_budget: Duration::from_millis(5),
        minimum_samples: 5,
        ..Default::default()
    })
    .unwrap();
    let _ = panel.show(&mut feed, base, 0.0);
    panel.control(Control::Arm, at_ms(base, 10), &feed);
    assert_eq!(feed.active_leases(), 1);

    // Sub-budget frame stays armed.
    push_drawn(&panel, at_ms(base, 20), 1, 3.0);
    assert!(!panel.is_frozen());

    // Breach frame auto-freezes monitor; next poll drops lease and publishes immediately.
    push_drawn(&panel, at_ms(base, 30), 2, 6.5);
    assert!(panel.is_frozen());
    let out = panel.poll_with_clock(&mut feed, at_ms(base, 35), 0.035, true);
    assert!(out.changed);
    assert_eq!(feed.active_leases(), 0);
    assert_eq!(panel.snapshot().unwrap().window.capture, Capture::Frozen);
}

// ---- Ring, ceiling hysteresis, layout & formatting ----------------------------------------------

#[test]
fn ceil_state_rises_immediately_and_holds_down_for_hysteresis() {
    let base = rune::time::now();
    let mut ceil = CeilState::new(5.0);
    assert_eq!(ceil.rung_ms(), 8.0);

    // Upward spike commits immediately.
    step_ceil(&mut ceil, CeilEvent::Sample { raw_rung: 32.0, now: at_ms(base, 100) });
    assert_eq!(ceil.rung_ms(), 32.0);

    // Lower reading enters HoldingDown and keeps 32.0 ms until CEIL_HOLD_DOWN expires.
    step_ceil(&mut ceil, CeilEvent::Sample { raw_rung: 8.0, now: at_ms(base, 200) });
    assert_eq!(ceil.rung_ms(), 32.0);
    step_ceil(&mut ceil, CeilEvent::Sample { raw_rung: 8.0, now: at_ms(base, 1_999) });
    assert_eq!(ceil.rung_ms(), 32.0);

    // At 200 + 1800 = 2000 ms it steps down.
    step_ceil(&mut ceil, CeilEvent::Sample { raw_rung: 8.0, now: at_ms(base, 2_000) });
    assert_eq!(ceil.rung_ms(), 8.0);

    // Clear resets immediately.
    step_ceil(&mut ceil, CeilEvent::Sample { raw_rung: 48.0, now: at_ms(base, 2_100) });
    step_ceil(&mut ceil, CeilEvent::Frozen);
    assert_eq!(ceil.rung_ms(), 48.0);
    step_ceil(&mut ceil, CeilEvent::Clear { base_ceil: 8.0 });
    assert_eq!(ceil.rung_ms(), 8.0);
}

#[test]
fn live_ring_wraps_cleanly_and_collapses_collinear_points() {
    let mut ring = LiveRing::new();
    assert!(ring.is_empty());
    for i in 0..(PLOT_CAPACITY + 25) {
        ring.push(LiveBar {
            work_ms: (i as f32) * 0.1,
            p995_ms: 2.0,
            alloc_bytes: Some((i as u64) * 100),
        });
    }
    assert_eq!(ring.len(), PLOT_CAPACITY);
    assert!((ring.get_oldest(0).unwrap().work_ms - 2.5).abs() < 1e-4);
    assert_eq!(ring.get_oldest(PLOT_CAPACITY), None);
    let tail: Vec<_> = ring.iter_tail(3).collect();
    assert_eq!(tail.len(), 3);
    assert_eq!(ring.max_alloc_bytes(), ((PLOT_CAPACITY + 24) as u64) * 100);

    let grid = PixelGrid::for_span(300.0, 2.0);
    assert!(grid.visible >= 1 && grid.visible <= PLOT_CAPACITY);
    assert!(grid.slot_pos(0, 10) < grid.slot_pos(9, 10));

    let mut pts = Vec::new();
    push_collinear_pt(&mut pts, 0.0, 10.0);
    push_collinear_pt(&mut pts, 5.0, 10.0);
    push_collinear_pt(&mut pts, 12.0, 10.0);
    push_collinear_pt(&mut pts, 18.0, 4.0);
    assert_eq!(pts, vec![[0.0, 10.0], [12.0, 10.0], [18.0, 4.0]]);
}

#[test]
fn layout_cycle_and_toggles_cover_all_four_variants() {
    let l = PerfLayout::default();
    assert_eq!(l, PerfLayout::BottomTape);
    assert!(l.is_bottom() && l.is_compact());
    assert_eq!(l.next(), PerfLayout::BottomFull);
    assert_eq!(l.next().next(), PerfLayout::RightTape);
    assert_eq!(l.next().next().next(), PerfLayout::RightFull);
    assert_eq!(l.next().next().next().next(), PerfLayout::BottomTape);

    assert_eq!(PerfLayout::BottomTape.toggle_compact(), PerfLayout::BottomFull);
    assert_eq!(PerfLayout::BottomFull.toggle_compact(), PerfLayout::BottomTape);
    assert_eq!(PerfLayout::RightTape.toggle_compact(), PerfLayout::RightFull);
    assert_eq!(PerfLayout::RightFull.toggle_compact(), PerfLayout::RightTape);

    assert_eq!(PerfLayout::BottomTape.toggle_edge(), PerfLayout::RightTape);
    assert_eq!(PerfLayout::BottomFull.toggle_edge(), PerfLayout::RightFull);
    assert_eq!(PerfLayout::RightTape.toggle_edge(), PerfLayout::BottomTape);
    assert_eq!(PerfLayout::RightFull.toggle_edge(), PerfLayout::BottomFull);
}

#[test]
fn formatting_guards_and_apples_to_apples_memory_pairing() {
    assert_eq!(format_1(Some(-0.001)), "0.0");
    assert_eq!(format_2(Some(-0.0001)), "0.00");
    assert_eq!(format_signed_rate(Some(-0.01), false), "0.0 MB/s");
    assert_eq!(format_signed_rate(Some(1.25), true), "+1.25 MB/s");
    // Sub-budget value in [4.95, 5.0) must NEVER round up to "5.0".
    let near_budget = BinMetrics { lower_ms: 4.96, upper_exclusive_ms: Some(5.0) };
    assert_eq!(format_bin_short(Some(near_budget), 5.0), "4.96");

    let mac = MemoryPoint {
        footprint_bytes: Some(150 * 1024 * 1024),
        footprint_peak_bytes: Some(180 * 1024 * 1024),
        resident_bytes: Some(210 * 1024 * 1024),
        resident_peak_bytes: Some(250 * 1024 * 1024),
        heap_live_bytes: Some(75 * 1024 * 1024),
        ..MemoryPoint::default()
    };
    let pm_mac = primary_memory(&mac, false);
    assert_eq!(pm_mac.kind, PrimaryMemoryKind::Footprint);
    assert_eq!(pm_mac.peak_bytes, Some(180 * 1024 * 1024));
    assert_eq!(memory_breakdown(&pm_mac).unwrap().heap_pct, 50);

    let win = MemoryPoint {
        resident_bytes: Some(160 * 1024 * 1024),
        resident_peak_bytes: Some(200 * 1024 * 1024),
        anonymous_resident_bytes: Some(120 * 1024 * 1024),
        private_commit_bytes: Some(140 * 1024 * 1024),
        heap_live_bytes: Some(60 * 1024 * 1024),
        ..MemoryPoint::default()
    };
    let pm_win = primary_memory(&win, true);
    assert_eq!(pm_win.kind, PrimaryMemoryKind::PrivateWs);
    assert_eq!(pm_win.bytes, Some(120 * 1024 * 1024));
    assert_eq!(pm_win.shared_bytes, Some(40 * 1024 * 1024));

    let pm_linux = primary_memory(&win, false);
    assert_eq!(pm_linux.kind, PrimaryMemoryKind::Rss);
    assert_eq!(pm_linux.secondary_label, "Commit");
}

// ---- Export formatting --------------------------------------------------------------------------

#[test]
fn export_formats_valid_json_and_generic_default_title() {
    let base = rune::time::now();
    let mut feed = PerfProcessFeed::new();
    let _ = feed.push_sample(mem_sample(base, 140, 70));
    let mut panel = PerfPanelState::default();
    let _ = panel.show(&mut feed, base, 0.0);
    push_drawn_with_stage(&panel, at_ms(base, 20), 1, FrameStage::Layout, 3.2);
    panel.record_cache(0, CacheCounts::new(90, 10));
    let _ = panel.poll_with_clock(&mut feed, at_ms(base, 300), 0.3, true);
    let snap = panel.snapshot().unwrap();

    let spans = [
        PerfSpanEntry::new("render\"pass\\1\nline", 450).with_stage("view").with_share_pct(35.0),
    ];
    let gauges = [
        PerfByteGauge::new("cache\tprimary", 4 * 1024 * 1024).with_detail("quoted \"detail\""),
    ];
    let attr = PerfAttribution { spans: &spans, gauges: &gauges };

    let default_txt = format_summary_text(None, &snap, attr);
    assert!(default_txt.starts_with("Rune Performance Snapshot\n"));
    assert!(!default_txt.to_ascii_lowercase().contains("opencode"));
    assert!(default_txt.contains("spans:"));
    assert!(default_txt.contains("gauges:"));

    let custom_title = "Custom \"Studio\" \\ Panel";
    let json = format_summary_json(Some(custom_title), &snap, attr);
    let parsed = JsonParser::parse(&json).expect("summary JSON must be valid RFC 8259");
    let JsonVal::Obj(root) = parsed else { panic!("expected JSON object") };
    assert_eq!(root.get("schema"), Some(&JsonVal::Str(SUMMARY_SCHEMA_VERSION.to_owned())));
    assert_eq!(root.get("title"), Some(&JsonVal::Str(custom_title.to_owned())));
    let JsonVal::Arr(js_spans) = root.get("spans").unwrap() else { panic!("expected spans array") };
    assert_eq!(js_spans.len(), 1);
    let JsonVal::Arr(js_gauges) = root.get("gauges").unwrap() else {
        panic!("expected gauges array")
    };
    assert_eq!(js_gauges.len(), 1);
}

// ---- GPU shapes & headless UI rendering ---------------------------------------------------------

#[test]
fn charts_build_for_all_kinds_themes_and_edge_sizes() {
    let base = rune::time::now();
    let mut feed = PerfProcessFeed::new();
    let _ = feed.push_sample(mem_sample(base, 120, 60));
    let _ = feed.push_sample(mem_sample(at_ms(base, 1_000), 124, 62));
    let _ = feed.push_sample(mem_sample(at_ms(base, 2_000), 122, 61));
    feed.record_rest_reclaim(at_ms(base, 1_500), 124 * 1024 * 1024, 120 * 1024 * 1024);

    let mut panel = PerfPanelState::default();
    let _ = panel.show(&mut feed, base, 0.0);
    push_drawn_with_stage(&panel, at_ms(base, 10), 1, FrameStage::Layout, 2.5);
    push_drawn_with_stage(&panel, at_ms(base, 20), 2, FrameStage::Paint, 9.2);
    let _ = panel.poll_with_clock(&mut feed, at_ms(base, 400), 0.4, true);
    let snap = panel.snapshot().unwrap();

    let kinds = [
        PerfChartKind::Histogram,
        PerfChartKind::Alloc,
        PerfChartKind::TapeH,
        PerfChartKind::TapeV,
        PerfChartKind::StageRing,
        PerfChartKind::MemorySpark,
        PerfChartKind::MemorySparkMini,
    ];
    for theme in [PerfTheme::dark(), PerfTheme::light()] {
        for kind in kinds {
            assert!(build_shape(kind, &snap, &theme, [0.0, 0.0], 1.0, &ChartOpts::default()).is_empty());
            assert!(build_shape(kind, &snap, &theme, [f32::NAN, 40.0], 2.0, &ChartOpts::default()).is_empty());
            let sh = build_shape(kind, &snap, &theme, [240.0, 80.0], 2.0, &ChartOpts::default());
            if kind != PerfChartKind::Alloc {
                assert!(!sh.is_empty(), "{kind:?} should emit geometry");
            }
        }
    }
}

struct Harness {
    panel: PerfPanelState,
    actions: Vec<PerfAction>,
}

fn harness_view(s: &Harness, cx: &mut Cx<Harness>) -> El {
    let spans = [PerfSpanEntry::new("host.tick", 320).with_stage("runtime")];
    let gauges = [PerfByteGauge::new("host.cache", 2 * 1024 * 1024)];
    col().w_full().h_full().child(
        PerfPanel::new(&s.panel)
            .attribution(PerfAttribution { spans: &spans, gauges: &gauges })
            .view(cx, |h: &mut Harness, act, _tx| h.actions.push(act)),
    )
}

#[test]
fn headless_runtime_renders_all_four_layouts_and_dispatches_actions() {
    let base = rune::time::now();
    let mut feed = PerfProcessFeed::new();
    let _ = feed.push_sample(mem_sample(base, 130, 65));
    let _ = feed.push_sample(mem_sample(at_ms(base, 1_000), 132, 66));

    let panel = PerfPanelState::default();
    let mut rt = Runtime::new(
        Harness { panel, actions: Vec::new() },
        harness_view,
        (1_100.0, 680.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(
        rt.presented("perf-panel-hidden").map(|(r, _)| (r[2], r[3])),
        Some((0.0, 0.0))
    );
    assert!(rt.find("perf-bottom-card").is_none());
    assert!(rt.find("perf-right-card").is_none());

    let _ = rt.state.panel.show(&mut feed, base, 0.0);
    push_drawn_with_stage(&rt.state.panel, at_ms(base, 20), 1, FrameStage::Paint, 3.0);
    let _ = rt.state.panel.poll_with_clock(&mut feed, at_ms(base, 400), 0.4, true);

    for layout in [
        PerfLayout::BottomTape,
        PerfLayout::BottomFull,
        PerfLayout::RightTape,
        PerfLayout::RightFull,
    ] {
        rt.state.panel.set_layout(layout);
        rt.frame(1.0 / 60.0);
        let tree = rt.accessibility_tree();
        let has_region = tree.nodes.iter().any(|(_, n)| n.label() == Some(DEFAULT_PANEL_TITLE));
        assert!(has_region, "missing accessible region label in {layout:?}");
    }

    // Verify BottomFull interactive controls emit expected PerfAction intents on press.
    rt.state.panel.set_layout(PerfLayout::BottomFull);
    rt.frame(1.0 / 60.0);
    for (key, expected) in [
        ("ctl-pause", PerfAction::Control(Control::Freeze)),
        ("ctl-copy", PerfAction::CopySummary),
        ("ctl-export", PerfAction::ExportTrace),
        ("bf-flip", PerfAction::SetLayout(PerfLayout::RightFull)),
        ("perf-bottom-close", PerfAction::Close),
    ] {
        rt.state.actions.clear();
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing control key {key}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.actions, vec![expected], "control {key} emitted wrong action");
    }

    // Cleanly close and verify zero lingering leases.
    rt.state.panel.close();
    assert_eq!(feed.active_leases(), 0);
}
