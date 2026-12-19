use std::time::Duration;

use rune::time::Instant;
use rune::{FrameCacheCounts, FrameObservation, FrameOutcome};

use super::*;
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(BTreeMap<String, Json>),
}

impl Json {
    fn as_obj(&self) -> &BTreeMap<String, Json> {
        match self {
            Self::Obj(m) => m,
            o => panic!("expected obj, got {o:?}"),
        }
    }
    fn as_arr(&self) -> &[Json] {
        match self {
            Self::Arr(v) => v,
            o => panic!("expected arr, got {o:?}"),
        }
    }
    fn as_str(&self) -> &str {
        match self {
            Self::Str(s) => s,
            o => panic!("expected str, got {o:?}"),
        }
    }
    fn as_f64(&self) -> f64 {
        match self {
            Self::Num(n) => *n,
            o => panic!("expected num, got {o:?}"),
        }
    }
    fn get(&self, key: &str) -> &Json {
        self.as_obj()
            .get(key)
            .unwrap_or_else(|| panic!("missing JSON key {key:?}"))
    }
}

fn parse_json(input: &str) -> Json {
    struct P<'a> {
        b: &'a [u8],
        i: usize,
    }
    impl P<'_> {
        fn ws(&mut self) {
            while matches!(self.b.get(self.i), Some(b' ' | b'\t' | b'\r' | b'\n')) {
                self.i += 1;
            }
        }
        fn eat(&mut self, c: u8) {
            self.ws();
            assert_eq!(self.b.get(self.i).copied(), Some(c));
            self.i += 1;
        }
        fn val(&mut self) -> Json {
            self.ws();
            match self.b[self.i] {
                b'{' => {
                    self.i += 1;
                    self.ws();
                    let mut m = BTreeMap::new();
                    if self.b[self.i] == b'}' {
                        self.i += 1;
                        return Json::Obj(m);
                    }
                    loop {
                        let k = self.str_val();
                        self.eat(b':');
                        let v = self.val();
                        assert!(m.insert(k, v).is_none(), "duplicate JSON key");
                        self.ws();
                        if self.b[self.i] == b',' {
                            self.i += 1;
                        } else {
                            self.eat(b'}');
                            return Json::Obj(m);
                        }
                    }
                }
                b'[' => {
                    self.i += 1;
                    self.ws();
                    let mut a = Vec::new();
                    if self.b[self.i] == b']' {
                        self.i += 1;
                        return Json::Arr(a);
                    }
                    loop {
                        a.push(self.val());
                        self.ws();
                        if self.b[self.i] == b',' {
                            self.i += 1;
                        } else {
                            self.eat(b']');
                            return Json::Arr(a);
                        }
                    }
                }
                b'"' => Json::Str(self.str_val()),
                b't' => {
                    assert_eq!(&self.b[self.i..self.i + 4], b"true");
                    self.i += 4;
                    Json::Bool(true)
                }
                b'f' => {
                    assert_eq!(&self.b[self.i..self.i + 5], b"false");
                    self.i += 5;
                    Json::Bool(false)
                }
                b'n' => {
                    assert_eq!(&self.b[self.i..self.i + 4], b"null");
                    self.i += 4;
                    Json::Null
                }
                _ => {
                    let s = self.i;
                    while matches!(
                        self.b.get(self.i),
                        Some(b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')
                    ) {
                        self.i += 1;
                    }
                    let raw = std::str::from_utf8(&self.b[s..self.i]).unwrap();
                    Json::Num(raw.parse::<f64>().unwrap())
                }
            }
        }
        fn str_val(&mut self) -> String {
            self.eat(b'"');
            let mut out = String::new();
            while self.i < self.b.len() {
                let c = self.b[self.i];
                self.i += 1;
                match c {
                    b'"' => return out,
                    b'\\' => {
                        let e = self.b[self.i];
                        self.i += 1;
                        match e {
                            b'"' | b'\\' | b'/' => out.push(e as char),
                            b'b' => out.push('\u{0008}'),
                            b'f' => out.push('\u{000C}'),
                            b'n' => out.push('\n'),
                            b'r' => out.push('\r'),
                            b't' => out.push('\t'),
                            b'u' => {
                                let hex = std::str::from_utf8(&self.b[self.i..self.i + 4]).unwrap();
                                self.i += 4;
                                out.push(
                                    char::from_u32(u32::from_str_radix(hex, 16).unwrap()).unwrap(),
                                );
                            }
                            _ => panic!("bad escape"),
                        }
                    }
                    _ => out.push(c as char),
                }
            }
            panic!("unterminated string");
        }
    }
    let mut p = P {
        b: input.as_bytes(),
        i: 0,
    };
    let v = p.val();
    p.ws();
    assert_eq!(p.i, p.b.len(), "trailing JSON bytes");
    v
}

fn t(base: Instant, us: u64) -> Instant {
    base + Duration::from_micros(us)
}

fn mk_remount(producer: u64, bounded: u64, style: u64, interior: u64) -> RemountFastPathSnapshot {
    RemountFastPathSnapshot::new(
        producer,
        bounded,
        RemountBlockerCounts {
            boundary_style: style,
            interior_hazard: interior,
            ..RemountBlockerCounts::default()
        },
    )
}

fn mk_upload(
    dev_ep: u64,
    stats_ep: u64,
    write_calls: u64,
    patched: u64,
    hits: u64,
    fallbacks: u64,
    layer_rejects: u64,
) -> UploadFastPathSnapshot {
    let mut snap = UploadFastPathSnapshot::new();
    snap.write_calls = write_calls;
    snap.patched_calls = patched;
    snap.prefix_hits = hits;
    snap.prefix_fallbacks = fallbacks;
    snap.skipped_prefix_instances = hits * 200;
    snap.skipped_prefix_bytes = hits * 200 * 128;
    snap.scanned_instances = (write_calls - hits) * 100;
    snap.scanned_bytes = (write_calls - hits) * 100 * 128;
    snap.compared_instances = (write_calls - hits) * 100 + hits * 3;
    snap.proof_compared_instances = hits * 3;
    snap.uploaded_spans = write_calls;
    snap.uploaded_instances = write_calls * 10;
    snap.uploaded_bytes = write_calls * 10 * 128;
    snap.reject_reasons = UploadRejectCounts {
        layer_or_effect_active: layer_rejects,
        atlas_epoch_changed: fallbacks.saturating_sub(layer_rejects),
        ..UploadRejectCounts::default()
    };
    snap.with_producer(dev_ep, stats_ep)
}

fn feed_frame(
    mon: &mut WindowMonitor,
    at: Instant,
    gate_epoch: u64,
    seq: u64,
    work_ms: f64,
    remount: RemountFastPathSnapshot,
    upload: Option<UploadFastPathSnapshot>,
) {
    let fp = FrameFastPaths::new(gate_epoch, seq, remount, upload);
    mon.observe(FrameObservation::FastPaths(&fp));
    mon.observe_encoded_parts(
        at,
        seq,
        FrameOutcome::Drawn,
        Some(work_ms),
        Some(0.0),
        None,
        None,
    );
}

#[test]
fn hidden_monitor_allocates_zero_fast_path_state_and_omits_fast_paths_identically() {
    assert!(std::mem::size_of::<ExportFrame>() <= 184);
    assert_eq!(std::mem::size_of::<FrameCacheCounts>(), 16);

    let base = rune::time::now();
    let mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    let base_retained = mon.retained_bytes();
    assert_eq!(base_retained, std::mem::size_of::<LatencyHistogram>());

    let alloc0 = procwatch::alloc::thread_allocations();
    assert_eq!(mon.snapshot(base).fast_paths(), None);
    assert_eq!(procwatch::alloc::thread_allocations(), alloc0);

    let mut legacy = WindowMonitor::new(MonitorConfig::default()).unwrap();
    legacy.set_visible(true);
    legacy.set_export_recording(true);
    legacy.observe_encoded_parts(
        t(base, 1_000),
        1,
        FrameOutcome::Drawn,
        Some(1.5),
        Some(0.5),
        None,
        None,
    );

    let raw_absent = legacy
        .capture_export_at(t(base, 1_000), ExportMeta::default(), None, "off")
        .to_json_string();
    assert!(
        !raw_absent.contains("\"fastPaths\""),
        "old output must stay identical when fastPaths is absent: {raw_absent}"
    );
    let parsed = parse_json(&raw_absent);
    assert_eq!(parsed.get("frames").get("cols").as_arr().len(), 16);
    assert_eq!(
        parsed.get("frames").get("rows").as_arr()[0].as_arr().len(),
        16
    );
}

#[test]
fn baseline_on_first_sample_ordinary_and_cpu_intervals_and_older_consumer_compat() {
    let base = rune::time::now();
    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    mon.set_visible(true);
    mon.set_export_recording(true);

    // Sample 1 carries pre-existing cumulative totals from before observation began -> baseline!
    feed_frame(
        &mut mon,
        t(base, 1_000),
        1,
        10,
        2.0,
        mk_remount(42, 500, 120, 80),
        Some(mk_upload(7, 3, 10_000, 400, 6_000, 500, 350)),
    );
    let fp1 = mon
        .snapshot(t(base, 1_000))
        .fast_paths()
        .expect("baseline seeded");
    assert_eq!(fp1.remount.observed_samples, 1);
    assert_eq!(
        (
            fp1.remount.bounded,
            fp1.remount.blocked(),
            fp1.remount.classified()
        ),
        (0, 0, 0)
    );
    assert_eq!(fp1.remount.bounded_rate(), None);
    let u1 = fp1.upload.expect("gpu upload seeded");
    assert_eq!(
        (u1.observed_samples, u1.write_calls, u1.candidate_calls()),
        (1, 0, 0)
    );
    assert_eq!(
        (u1.candidate_hit_rate(), u1.write_call_hit_rate()),
        (None, None)
    );

    // Sample 2 & 3 advance remounts (+6 bounded, +2 style, +0 interior) and upload write_calls
    // (+10 total = +5 hits, +1 fallback, +3 no-candidate, +1 patched).
    feed_frame(
        &mut mon,
        t(base, 2_000),
        1,
        11,
        2.2,
        mk_remount(42, 503, 121, 80),
        Some(mk_upload(7, 3, 10_005, 401, 6_002, 501, 351)),
    );
    feed_frame(
        &mut mon,
        t(base, 3_000),
        1,
        12,
        2.4,
        mk_remount(42, 506, 122, 80),
        Some(mk_upload(7, 3, 10_010, 401, 6_005, 501, 351)),
    );

    let exp = mon.capture_export_at(t(base, 3_000), ExportMeta::default(), None, "active");
    let raw = exp.to_json_string();
    // Privacy check: internal producer IDs (`42`, `deviceEpoch`, `windowId`) never appear in fastPaths!
    let parsed = parse_json(&raw);
    let fp_json = parsed.get("fastPaths");
    assert!(!fp_json.as_obj().contains_key("windowId"));
    assert!(!fp_json.as_obj().contains_key("deviceEpoch"));

    let rem_j = fp_json.get("remount");
    assert_eq!(rem_j.get("observedSamples").as_f64(), 3.0);
    assert_eq!(rem_j.get("intervalResets").as_f64(), 0.0);
    assert_eq!(rem_j.get("bounded").as_f64(), 6.0);
    assert_eq!(rem_j.get("blocked").as_f64(), 2.0);
    assert_eq!(rem_j.get("classified").as_f64(), 8.0);
    assert!((rem_j.get("boundedRate").as_f64() - 0.75).abs() < 1e-9);
    assert_eq!(rem_j.get("blockers").get("boundaryStyle").as_f64(), 2.0);
    assert_eq!(rem_j.get("blockers").get("interiorHazard").as_f64(), 0.0);

    let up_j = fp_json.get("upload");
    assert_eq!(up_j.get("observedSamples").as_f64(), 3.0);
    assert_eq!(up_j.get("writeCalls").as_f64(), 10.0);
    assert_eq!(up_j.get("prefixHits").as_f64(), 5.0);
    assert_eq!(up_j.get("prefixFallbacks").as_f64(), 1.0);
    assert_eq!(up_j.get("candidateCalls").as_f64(), 6.0);
    assert_eq!(up_j.get("noCandidateCalls").as_f64(), 3.0);
    assert_eq!(up_j.get("patchedCalls").as_f64(), 1.0);
    assert!((up_j.get("candidateHitRate").as_f64() - (5.0 / 6.0)).abs() < 1e-9);
    assert!((up_j.get("writeCallHitRate").as_f64() - 0.5).abs() < 1e-9);
    assert_eq!(
        up_j.get("rejectReasons")
            .get("layerOrEffectActive")
            .as_f64(),
        1.0
    );

    // Simulated older `rune.perf.v1` consumer ignoring unknown top-level keys reads exact v1 fields.
    assert_eq!(parsed.get("schema").as_str(), EXPORT_SCHEMA_VERSION);
    assert_eq!(
        parsed
            .get("summary")
            .get("rollingWindow")
            .get("samples")
            .as_f64(),
        3.0
    );
    assert_eq!(parsed.get("frames").get("cols").as_arr().len(), 16);
    assert_eq!(parsed.get("frames").get("rows").as_arr().len(), 3);

    // CPU-only capture omits `upload` completely.
    let mut cpu_mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    cpu_mon.set_visible(true);
    feed_frame(
        &mut cpu_mon,
        t(base, 1_000),
        1,
        1,
        1.5,
        mk_remount(9, 10, 2, 0),
        None,
    );
    feed_frame(
        &mut cpu_mon,
        t(base, 2_000),
        1,
        2,
        1.5,
        mk_remount(9, 14, 3, 0),
        None,
    );
    let cpu_json = parse_json(
        &cpu_mon
            .capture_export_at(t(base, 2_000), ExportMeta::default(), None, "off")
            .to_json_string(),
    );
    let cpu_fp = cpu_json.get("fastPaths").as_obj();
    assert!(cpu_fp.contains_key("remount"));
    assert!(
        !cpu_fp.contains_key("upload"),
        "CPU-only window must omit upload group"
    );

    // Hiding and calling release_export_ring reclaims the boxed observer.
    let before_release = cpu_mon.retained_bytes();
    cpu_mon.set_visible(false);
    cpu_mon.release_export_ring();
    assert_eq!(
        before_release - cpu_mon.retained_bytes(),
        std::mem::size_of::<crate::fast_paths::FastPathObserver>()
    );
}

#[test]
fn cross_boundary_reasons_export_interval_deltas_and_detect_a_subcounter_reset() {
    let base = rune::time::now();
    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    mon.set_visible(true);
    mon.set_export_recording(true);
    let sample = |mon: &mut WindowMonitor, seq, total, reasons| {
        let snapshot = RemountFastPathSnapshot::new(
            1,
            0,
            RemountBlockerCounts {
                cross_boundary: total,
                cross_boundary_reasons: reasons,
                ..Default::default()
            },
        );
        feed_frame(mon, t(base, seq * 1_000), 1, seq, 1.0, snapshot, None);
    };
    sample(
        &mut mon,
        1,
        10,
        CrossBoundaryCounts {
            layout_read: 10,
            ..Default::default()
        },
    );
    let cumulative = CrossBoundaryCounts {
        layout_read: 11,
        scrollport_state: 2,
        exterior_hazard: 3,
        interior_hazard: 4,
        ancestor_hazard: 5,
        overlay_portal: 6,
        shadow_check: 7,
    };
    sample(&mut mon, 2, 38, cumulative);
    let exp = mon.capture_export_at(t(base, 2_000), ExportMeta::default(), None, "active");
    let json = parse_json(&exp.to_json_string());
    let remount = json.get("fastPaths").get("remount");
    let reasons = remount.get("crossBoundaryReasons");
    let expected = [
        ("layoutRead", 1.0),
        ("scrollportState", 2.0),
        ("exteriorHazard", 3.0),
        ("interiorHazard", 4.0),
        ("ancestorHazard", 5.0),
        ("overlayPortal", 6.0),
        ("shadowCheck", 7.0),
    ];
    assert_eq!(reasons.as_obj().len(), expected.len());
    for (key, delta) in expected {
        assert_eq!(reasons.get(key).as_f64(), delta, "{key}");
    }
    let sum = reasons.as_obj().values().map(Json::as_f64).sum::<f64>();
    assert_eq!(remount.get("blockers").get("crossBoundary").as_f64(), sum);
    assert_eq!(remount.get("blocked").as_f64(), sum);

    // The total increases, but a decrease in one reason starts a fresh interval.
    let reset = CrossBoundaryCounts {
        layout_read: 13,
        shadow_check: 6,
        ..cumulative
    };
    sample(&mut mon, 3, 39, reset);
    let report = mon.snapshot(t(base, 3_000)).fast_paths().unwrap().remount;
    assert_eq!(report.interval_resets, 1);
    assert_eq!(report.blockers.cross_boundary, 0);
    assert_eq!(
        report.blockers.cross_boundary_reasons,
        CrossBoundaryCounts::default()
    );

    sample(
        &mut mon,
        4,
        40,
        CrossBoundaryCounts {
            shadow_check: 7,
            ..reset
        },
    );
    let report = mon.snapshot(t(base, 4_000)).fast_paths().unwrap().remount;
    assert_eq!(report.interval_resets, 1);
    assert_eq!(report.blockers.cross_boundary, 1);
    assert_eq!(
        report.blockers.cross_boundary_reasons,
        CrossBoundaryCounts {
            shadow_check: 1,
            ..Default::default()
        }
    );
}

#[test]
fn explicit_freeze_trigger_freeze_clear_and_no_live_fallback_when_frozen_missing() {
    let base = rune::time::now();
    let cfg = MonitorConfig {
        work_budget: Duration::from_millis(5),
        ..MonitorConfig::default()
    };

    // 1. Freeze BEFORE any observation -> `fast_paths` is `None`, and NEVER falls back to live!
    let mut empty_frozen = WindowMonitor::new(cfg).unwrap();
    empty_frozen.set_visible(true);
    empty_frozen.control(Control::Freeze, t(base, 500));
    feed_frame(
        &mut empty_frozen,
        t(base, 1_000),
        1,
        1,
        2.0,
        mk_remount(1, 50, 0, 0),
        Some(mk_upload(1, 1, 20, 0, 10, 0, 0)),
    );
    assert_eq!(empty_frozen.snapshot(t(base, 2_000)).fast_paths(), None);
    assert!(
        !empty_frozen
            .capture_export_at(t(base, 2_000), ExportMeta::default(), None, "off")
            .to_json_string()
            .contains("\"fastPaths\"")
    );

    // 2. Explicit freeze between frames pins last completed observation; post-freeze frames ignored.
    let mut mon = WindowMonitor::new(cfg).unwrap();
    mon.set_visible(true);
    feed_frame(
        &mut mon,
        t(base, 1_000),
        1,
        1,
        2.0,
        mk_remount(1, 10, 0, 0),
        Some(mk_upload(1, 1, 10, 0, 5, 0, 0)),
    );
    feed_frame(
        &mut mon,
        t(base, 2_000),
        1,
        2,
        2.0,
        mk_remount(1, 15, 2, 0),
        Some(mk_upload(1, 1, 14, 0, 8, 1, 1)),
    );
    mon.control(Control::Freeze, t(base, 2_500));
    // Subsequent frame while frozen must NOT alter frozen fast_paths.
    feed_frame(
        &mut mon,
        t(base, 3_000),
        1,
        3,
        2.0,
        mk_remount(1, 99, 99, 0),
        Some(mk_upload(1, 1, 99, 0, 99, 0, 0)),
    );
    let pinned = mon.snapshot(t(base, 4_000)).fast_paths().unwrap();
    assert_eq!((pinned.remount.bounded, pinned.remount.blocked()), (5, 2));
    assert_eq!(pinned.upload.unwrap().write_calls, 4);

    // Clear while frozen wipes frozen data to `None` with zero fallback.
    mon.control(Control::Clear, t(base, 4_500));
    assert_eq!(mon.snapshot(t(base, 5_000)).fast_paths(), None);

    // 3. Armed trigger freeze INCLUDES the triggering frame (`FastPaths` delivered before `Encoded`).
    mon.control(Control::Arm, t(base, 6_000));
    feed_frame(
        &mut mon,
        t(base, 7_000),
        3,
        10,
        2.0,
        mk_remount(1, 100, 10, 0),
        Some(mk_upload(1, 1, 50, 0, 20, 2, 2)),
    );
    // Triggering breach frame (8.0 ms >= 5.0 ms budget) advances bounded +4 and hits +3:
    feed_frame(
        &mut mon,
        t(base, 8_000),
        3,
        11,
        8.0,
        mk_remount(1, 104, 11, 0),
        Some(mk_upload(1, 1, 54, 0, 23, 3, 3)),
    );
    assert_eq!(mon.snapshot(t(base, 8_000)).capture(), Capture::Frozen);
    // Post-trigger frame must be ignored.
    feed_frame(
        &mut mon,
        t(base, 9_000),
        3,
        12,
        2.0,
        mk_remount(1, 200, 50, 0),
        Some(mk_upload(1, 1, 90, 0, 60, 3, 3)),
    );
    let trig_fp = mon
        .snapshot(t(base, 9_000))
        .fast_paths()
        .expect("trigger frozen");
    assert_eq!(
        (
            trig_fp.remount.observed_samples,
            trig_fp.remount.bounded,
            trig_fp.remount.blocked()
        ),
        (2, 4, 1)
    );
    let trig_u = trig_fp.upload.unwrap();
    assert_eq!(
        (
            trig_u.observed_samples,
            trig_u.write_calls,
            trig_u.prefix_hits,
            trig_u.prefix_fallbacks
        ),
        (2, 4, 3, 1)
    );
}

#[test]
fn renderer_recreation_counter_reset_gate_gap_window_switch_and_two_window_isolation() {
    let base = rune::time::now();
    let mut w1 = WindowMonitor::new(MonitorConfig::default()).unwrap();
    let mut w2 = WindowMonitor::new(MonitorConfig::default()).unwrap();
    w1.set_visible(true);
    w2.set_visible(true);

    // Seed w1 (producer 101, renderer (1, 1)) and w2 (producer 202, renderer (1, 9)) concurrently.
    feed_frame(
        &mut w1,
        t(base, 1_000),
        1,
        1,
        1.5,
        mk_remount(101, 10, 0, 0),
        Some(mk_upload(1, 1, 100, 0, 80, 0, 0)),
    );
    feed_frame(
        &mut w1,
        t(base, 2_000),
        1,
        2,
        1.5,
        mk_remount(101, 16, 2, 0),
        Some(mk_upload(1, 1, 110, 0, 88, 1, 1)),
    );

    feed_frame(
        &mut w2,
        t(base, 1_500),
        1,
        1,
        1.5,
        mk_remount(202, 40, 5, 0),
        Some(mk_upload(1, 9, 500, 0, 100, 10, 10)),
    );
    feed_frame(
        &mut w2,
        t(base, 2_500),
        1,
        2,
        1.5,
        mk_remount(202, 41, 8, 0),
        Some(mk_upload(1, 9, 503, 0, 101, 12, 12)),
    );

    assert_eq!(
        w1.snapshot(t(base, 2_500))
            .fast_paths()
            .unwrap()
            .remount
            .bounded,
        6
    );
    assert_eq!(
        w2.snapshot(t(base, 2_500))
            .fast_paths()
            .unwrap()
            .remount
            .bounded,
        1
    );

    // 1. Renderer recreation on w1 (`(1, 1) -> (2, 2)`, totals restart near 0): upload starts a new
    //    interval (`interval_resets == 1`) without subtracting 110 from 2, while unbroken remount continues!
    feed_frame(
        &mut w1,
        t(base, 3_000),
        1,
        3,
        1.5,
        mk_remount(101, 18, 2, 0),
        Some(mk_upload(2, 2, 2, 0, 1, 0, 0)),
    );
    feed_frame(
        &mut w1,
        t(base, 4_000),
        1,
        4,
        1.5,
        mk_remount(101, 20, 2, 0),
        Some(mk_upload(2, 2, 5, 0, 3, 0, 0)),
    );
    let after_recreate = w1.snapshot(t(base, 4_000)).fast_paths().unwrap();
    assert_eq!(
        (
            after_recreate.remount.observed_samples,
            after_recreate.remount.bounded,
            after_recreate.remount.interval_resets
        ),
        (4, 10, 0)
    );
    let up_rec = after_recreate.upload.unwrap();
    assert_eq!(
        (
            up_rec.observed_samples,
            up_rec.write_calls,
            up_rec.prefix_hits,
            up_rec.interval_resets
        ),
        (2, 3, 2, 1)
    );

    // 2. Counter reset on same producer (`write_calls` drops 5 -> 3, even though 3 > baseline 2!):
    feed_frame(
        &mut w1,
        t(base, 5_000),
        1,
        5,
        1.5,
        mk_remount(101, 21, 2, 0),
        Some(mk_upload(2, 2, 3, 0, 1, 0, 0)),
    );
    let after_reset = w1.snapshot(t(base, 5_000)).fast_paths().unwrap();
    assert_eq!(after_reset.upload.unwrap().observed_samples, 1);
    assert_eq!(after_reset.upload.unwrap().write_calls, 0);
    assert_eq!(after_reset.upload.unwrap().interval_resets, 2);

    // 3. Gate gap (`gate_epoch` 1 -> 3): resets BOTH remount and upload intervals.
    feed_frame(
        &mut w1,
        t(base, 6_000),
        3,
        8,
        1.5,
        mk_remount(101, 50, 9, 0),
        Some(mk_upload(2, 2, 20, 0, 10, 0, 0)),
    );
    let after_gap = w1.snapshot(t(base, 6_000)).fast_paths().unwrap();
    assert_eq!(
        (
            after_gap.remount.observed_samples,
            after_gap.remount.bounded,
            after_gap.remount.interval_resets
        ),
        (1, 0, 1)
    );
    assert_eq!(
        (
            after_gap.upload.unwrap().observed_samples,
            after_gap.upload.unwrap().interval_resets
        ),
        (1, 3)
    );

    // 4. Window switch (`producer_id` 101 -> 303 with lower counters): resets BOTH without cross-producer subtraction.
    feed_frame(
        &mut w1,
        t(base, 7_000),
        3,
        9,
        1.5,
        mk_remount(303, 2, 0, 0),
        Some(mk_upload(2, 5, 1, 0, 0, 0, 0)),
    );
    feed_frame(
        &mut w1,
        t(base, 8_000),
        3,
        10,
        1.5,
        mk_remount(303, 5, 1, 0),
        Some(mk_upload(2, 5, 4, 0, 2, 0, 0)),
    );
    let after_switch = w1.snapshot(t(base, 8_000)).fast_paths().unwrap();
    assert_eq!(
        (
            after_switch.remount.observed_samples,
            after_switch.remount.bounded,
            after_switch.remount.blocked(),
            after_switch.remount.interval_resets
        ),
        (2, 3, 1, 2)
    );
    assert_eq!(
        (
            after_switch.upload.unwrap().observed_samples,
            after_switch.upload.unwrap().write_calls
        ),
        (2, 3)
    );

    // 5. Re-arm from `Live` resets boundaries cleanly.
    w1.control(Control::Arm, t(base, 8_500));
    assert_eq!(w1.snapshot(t(base, 8_500)).fast_paths(), None);
}

#[test]
fn pacing_watchdog_phase_shift_and_signed_lead_round_trip_in_perf_json() {
    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    mon.set_visible(true);
    let base = rune::time::now();
    let rem = mk_remount(1, 1, 0, 0);

    let mut p0 = PacingFastPathSnapshot::new().with_producer(3);
    p0.hw_period_us = 8_333;
    p0.effective_period_us = 8_333;
    p0.watchdog_rebuilds = 1;
    p0.ca_target_phase_shifts = 2;
    p0.last_tick_age_us = 900;
    p0.last_raw_lead_us = 1_500;
    p0.last_tick_interval_us = 16_667;
    let fp0 = FrameFastPaths::new(1, 0, rem, None).with_pacing(Some(p0));
    mon.observe(FrameObservation::FastPaths(&fp0));

    // Gauge drops (including negative `last_raw_lead_us = -700`) preserve the interval while
    // `watchdog_rebuilds` and `ca_target_phase_shifts` project as interval deltas.
    let mut p1 = p0;
    p1.watchdog_rebuilds = 3;
    p1.ca_target_phase_shifts = 9;
    p1.last_tick_age_us = 220;
    p1.last_raw_lead_us = -700;
    p1.last_tick_interval_us = 8_333;
    let fp1 = FrameFastPaths::new(1, 1, rem, None).with_pacing(Some(p1));
    mon.observe(FrameObservation::FastPaths(&fp1));

    let report = mon.snapshot(t(base, 1_000)).fast_paths().unwrap().pacing.unwrap();
    assert_eq!(report.interval_resets, 0);
    assert_eq!(report.watchdog_rebuilds, 2);
    assert_eq!(report.ca_target_phase_shifts, 7);
    assert_eq!(report.last_tick_age_us, 220);
    assert_eq!(report.last_raw_lead_us, -700);
    assert_eq!(report.last_tick_interval_us, 8_333);

    let raw = mon
        .capture_export_at(t(base, 1_000), ExportMeta::default(), None, "active")
        .to_json_string();
    let pc = parse_json(&raw);
    let p_obj = pc.get("fastPaths").get("pacing");
    assert_eq!(p_obj.get("intervalResets").as_f64(), 0.0);
    assert_eq!(p_obj.get("watchdogRebuilds").as_f64(), 2.0);
    assert_eq!(p_obj.get("caTargetPhaseShifts").as_f64(), 7.0);
    assert_eq!(p_obj.get("lastTickAgeUs").as_f64(), 220.0);
    assert_eq!(p_obj.get("lastRawLeadUs").as_f64(), -700.0);
    assert_eq!(p_obj.get("lastTickIntervalUs").as_f64(), 8_333.0);

    // Regressing a monotonic watchdog counter triggers an interval reset.
    let mut p2 = p1;
    p2.watchdog_rebuilds = 0;
    let fp2 = FrameFastPaths::new(1, 2, rem, None).with_pacing(Some(p2));
    mon.observe(FrameObservation::FastPaths(&fp2));
    let after_reset = mon.snapshot(t(base, 2_000)).fast_paths().unwrap().pacing.unwrap();
    assert_eq!(after_reset.interval_resets, 1);
}

#[test]
fn spatial_fast_path_deltas_resets_and_json_round_trip() {
    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    mon.set_visible(true);
    let base = rune::time::now();
    let rem = mk_remount(1, 1, 0, 0);

    let mut s0 = SpatialFastPathSnapshot::new().with_producer(77_001);
    s0.spatial_nodes_active = 4;
    s0.spatial_upload_bytes = 96;
    s0.chunk_hits = 10;
    s0.chunk_misses = 2;
    let fp0 = FrameFastPaths::new(1, 0, rem, None).with_spatial(Some(s0));
    mon.observe(FrameObservation::FastPaths(&fp0));

    // Gauge drop (`spatial_nodes_active` 4 -> 2) preserves the active interval.
    let mut s1 = s0;
    s1.spatial_nodes_active = 2;
    s1.spatial_upload_bytes = 144;
    s1.chunk_hits = 13;
    s1.chunk_misses = 3;
    let fp1 = FrameFastPaths::new(1, 1, rem, None).with_spatial(Some(s1));
    mon.observe(FrameObservation::FastPaths(&fp1));

    let rep = mon.snapshot(t(base, 1_000)).fast_paths().unwrap().spatial.unwrap();
    assert_eq!(rep.observed_samples, 2);
    assert_eq!(rep.interval_resets, 0);
    assert_eq!(rep.spatial_nodes_active, 2);
    assert_eq!(rep.spatial_upload_bytes, 48);
    assert_eq!(rep.chunk_hits, 3);
    assert_eq!(rep.chunk_misses, 1);

    let raw = mon
        .capture_export_at(t(base, 1_000), ExportMeta::default(), None, "active")
        .to_json_string();
    assert!(!raw.contains("77001"));
    let sp = parse_json(&raw);
    let obj = sp.get("fastPaths").get("spatial");
    assert_eq!(obj.get("observedSamples").as_f64(), 2.0);
    assert_eq!(obj.get("intervalResets").as_f64(), 0.0);
    assert_eq!(obj.get("spatialNodesActive").as_f64(), 2.0);
    assert_eq!(obj.get("spatialUploadBytes").as_f64(), 48.0);
    assert_eq!(obj.get("chunkHits").as_f64(), 3.0);
    assert_eq!(obj.get("chunkMisses").as_f64(), 1.0);

    // Decreasing a cumulative counter (e.g. chunk arena dropped on give_back) resets the interval.
    let mut s2 = s1;
    s2.spatial_nodes_active = 1;
    s2.chunk_hits = 0;
    let fp2 = FrameFastPaths::new(1, 2, rem, None).with_spatial(Some(s2));
    mon.observe(FrameObservation::FastPaths(&fp2));
    let after = mon.snapshot(t(base, 2_000)).fast_paths().unwrap().spatial.unwrap();
    assert_eq!(after.interval_resets, 1);
    assert_eq!(after.observed_samples, 1);
    assert_eq!(after.spatial_nodes_active, 1);
    assert_eq!(after.spatial_upload_bytes, 0);
    assert_eq!(after.chunk_hits, 0);
    assert_eq!(after.chunk_misses, 0);

    // Switching producer ID also resets the interval.
    let s3 = s2.with_producer(77_002);
    let fp3 = FrameFastPaths::new(1, 3, rem, None).with_spatial(Some(s3));
    mon.observe(FrameObservation::FastPaths(&fp3));
    let switched = mon.snapshot(t(base, 3_000)).fast_paths().unwrap().spatial.unwrap();
    assert_eq!(switched.interval_resets, 2);
}
