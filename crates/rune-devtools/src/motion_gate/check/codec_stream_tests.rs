use std::io::{self, Write};
use std::sync::Arc;

use rune_json::Value;

use crate::color::Color;

use super::RECORDING_VERSION;
use super::super::paint::{COLORS, GlyphProbe, Paint, SIZES};
use super::super::recording::{FrameMeta, LumaFrame, PoseSample, Recording, Snap, Track};
use super::super::witness::{
    ActionContract, AlphaWitness, AnchorExemption, AnchorWitness, EdgePortSpec, ExclusiveInkSpec,
    ExpectedEffect, FoldWitness, RasterSeamSpec, RevealGateSpec, RevealPredicate, ViewportWitness,
    enc_witnesses,
};
use super::super::{Handover, ScrollSample, raster};

fn obj_keys(v: &Value) -> Vec<&str> {
    v.as_object()
        .expect("expected JSON object")
        .iter()
        .map(|(k, _)| k.as_str())
        .collect()
}

fn rich_recording() -> Recording {
    let mut rec = Recording::new((800.0, 600.0), 120.0);
    rec.frames = 4;
    rec.start = 1;
    rec.loads = vec![0, 2];
    rec.inputs = vec![(1, "tap \"go\"\\now\n\t\x01".to_owned())];
    rec.awake = vec![true, false, true, false];
    rec.quiet_from = Some(3);
    rec.semantic_end = Some(2);
    rec.drain_ticks = 64;
    rec.frame_budget_ms = Some(8.333);
    rec.counts_roll = true;
    rec.scrolled = vec![(false, 0), (true, 7)];
    rec.instant = vec![true, false];
    rec.tips = vec![Some([1.0, 2.0, 3.0, 4.0]), None];
    rec.handovers = vec![Handover {
        frame: 1,
        from: "a/\"src\"".to_owned(),
        to: "b/dst".to_owned(),
        from_rect: [0.0, 1.0, 20.0, 10.0],
        to_rect: [5.0, 6.0, 25.0, 15.0],
    }];
    rec.scroll_tracks = vec![vec![
        ScrollSample {
            path: "list/0".to_owned(),
            offset_y: 12.5,
            max_y: 400.0,
            pinned: true,
            raw_offset_y: 12.25,
            slack_y: 0.25,
            viewport_h: 200.0,
            viewport_rect: [0.0, 40.0, 300.0, 200.0],
            input_delta_y: -4.0,
            committed_keep_y: 1.5,
            user_scrolling: true,
            painted_thumb: Some([292.0, 50.0, 6.0, 40.0]),
            painted_track: Some([290.0, 40.0, 10.0, 200.0]),
            thumb_spec: Some((24.0, 2.0, 1.0)),
        },
        ScrollSample::default(),
    ]];
    rec.frame_cpu_ms = vec![0.0, -0.0, 1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY];
    rec.frame_meta = vec![
        FrameMeta {
            timestamp_s: -0.0,
            scale: 2.0,
            script_step: Some("step-1".to_owned()),
            wake_sources: 3,
            wake_reason: Some("timer".to_owned()),
            wake_deadline_s: Some(1.25),
            has_pending_wakes: true,
            animating: true,
            commit_why: 5,
        },
        FrameMeta {
            timestamp_s: f64::INFINITY,
            scale: f32::NEG_INFINITY,
            script_step: None,
            wake_sources: 0,
            wake_reason: None,
            wake_deadline_s: Some(f64::NAN),
            has_pending_wakes: false,
            animating: false,
            commit_why: 0,
        },
        FrameMeta::default(),
    ];

    // Grid large enough to cross the 8 KiB buffered sink via small integer tokens alone.
    let big_lab: Vec<[i16; 3]> = (0_i32..1_200)
        .map(|i| {
            let v = (i * 29 - 16_000) as i16;
            [v, -v, if i % 2 == 0 { i16::MIN } else { i16::MAX }]
        })
        .collect();
    let grid_a = Arc::new(raster::Grid::from_raw_lab(40, 30, big_lab));
    let grid_b = Arc::new(raster::Grid::from_raw_lab(1, 1, vec![[0, -1, 8192]]));
    rec.grids = vec![Some(grid_a.clone()), None, Some(grid_a), Some(grid_b)];

    // Luma payload > 8 KiB followed by a smaller distinct frame to verify hex buffer clearing.
    let luma_big = Arc::new(LumaFrame {
        w: 128,
        h: 64,
        luma: (0..(128 * 64)).map(|i| (i & 0xff) as u8).collect(),
    });
    let luma_small = Arc::new(LumaFrame { w: 2, h: 2, luma: vec![0x00, 0x0a, 0xab, 0xff] });
    rec.luma_frames = vec![Some(luma_big.clone()), None, Some(luma_big), Some(luma_small)];

    let mut colors = [Color::TRANSPARENT; COLORS];
    colors[0] = Color { r: 0.25, g: 0.5, b: 0.75, a: 1.0 };
    let mut sizes = [0.0; SIZES];
    sizes[0] = 4.0;
    let paint = Paint {
        colors,
        sizes,
        corners: [2.0, 4.0, 6.0, 8.0],
        gradient_end: Color { r: 1.0, g: 0.0, b: -0.0, a: f32::NAN },
        effect: Some([1.0, 2.0, 3.0, 4.0]),
        image: Some((7, u64::MAX)),
        rank: 9,
        intent: 1,
        own_intent: 2,
        instant: true,
        at_once: 4,
        pointer: [0.5, 0.25],
        exact_px: Some([10.5, 20.5, 30.5, 40.5]),
        box_px: None,
        glyph_px: Some(GlyphProbe {
            bounds: [1.0, 2.0, 3.0, 4.0],
            origins: Arc::from([[1.25, 2.5], [3.75, 4.0]]),
        }),
    };
    let pose = PoseSample {
        target: [1.0, 2.0, 3.0, 4.0],
        velocity: [-1.0, 0.0, f32::INFINITY, f32::NEG_INFINITY],
        target_op: 0.75,
        vel_op: -0.25,
        spring_id: 42,
        transition_epoch: 3,
        intent: 8,
        last_retarget: Some(1),
        endpoints: Some([0.0, 0.0, 100.0, 50.0]),
    };
    let snap = Snap {
        rect: [10.0, 20.0, 100.0, 40.0],
        vis: [10.0, 20.0, 80.0, 40.0],
        text_rect: Some([12.0, 22.0, 50.0, 16.0]),
        raw_ink: None,
        clip: [0.0, 0.0, 800.0, 600.0],
        op: 0.9,
        eff_op: f32::NAN,
        scale: 1.5,
        flags: 0x5a,
        phase: 0.5,
        scrolled: [0.0, 12.0],
        stuck: -2.0,
        draw_order: 11,
    };
    rec.tracks = vec![
        Track {
            path: "root/row".to_owned(),
            semantic_id: "root/row".to_owned(),
            parent: None,
            role: "group",
            frames: vec![(0, snap), (1, Snap::default())],
            text: Some("hello\u{2026}".to_owned()),
            words: vec![(0, "hello".to_owned())],
            edits: vec![(1, "hello!".to_owned())],
            paint: vec![Some(paint), None],
            poses: vec![Some(pose), None],
            last_live: Some((0, snap)),
            lost_samples: vec![(2, snap)],
        },
        Track {
            path: "root/bar".to_owned(),
            semantic_id: "root/bar".to_owned(),
            parent: Some(0),
            role: "scroll-bar",
            frames: vec![(0, Snap::default())],
            text: None,
            words: Vec::new(),
            edits: Vec::new(),
            paint: vec![Some(Paint::default())],
            poses: vec![Some(PoseSample::default())],
            last_live: None,
            lost_samples: Vec::new(),
        },
    ];
    rec.index.insert("root/row".to_owned(), 0);
    rec.index.insert("root/bar".to_owned(), 1);

    rec.witnesses.finish_snap_all = true;
    rec.watch_anchor(AnchorWitness::new("hdr", "root/row").in_viewport("list/0").during(0, 2));
    rec.watch_anchor(AnchorWitness::new("bare", "root/bar"));
    rec.exempt_anchor(AnchorExemption::new("list/0", "jump", (1, 2), Some(-10.0)));
    rec.exempt_anchor(AnchorExemption::new("list/0", "reset", (2, 3), None));
    rec.watch_fold(FoldWitness::new("list", "row").with_header("hdr").during(0, 3));
    rec.watch_viewport(ViewportWitness::new("list").with_thumb("trk", "thm").snap_device_pixels(true));
    rec.watch_alpha(AlphaWitness::new("root/row").during(0, 1));
    rec.declare_exclusive_ink(
        ExclusiveInkSpec::new("tok", ["a", "b"])
            .allow_coincident_crossfade(true)
            .continuous()
            .promise_destination(2, "b")
            .during(0, 3),
    );
    rec.declare_exclusive_ink(ExclusiveInkSpec::new("tok2", ["c"]));
    rec.require_reveal_after(
        RevealGateSpec::new(
            "dep",
            vec![
                RevealPredicate::Retired { selector: "old".to_owned(), max_op: 0.05 },
                RevealPredicate::AtRest { selector: "still".to_owned(), tol_pt: 0.5 },
            ],
        )
        .alpha_floor(0.1)
        .during(1, 3),
    );
    rec.watch_edge_ports(EdgePortSpec::new("e1", "n1", "n2").max_gap_px(1.5).during(0, 2));
    rec.watch_raster_seam(RasterSeamSpec::new("s1").line_drop_pt(10.0).max_luma_step(0.2));
    rec.expect_action(ActionContract::new(
        "g",
        0,
        2,
        ExpectedEffect::GeometryDelta { selector: "a".to_owned(), min_delta_pt: 4.0 },
    ));
    rec.expect_action(ActionContract::new(
        "c",
        1,
        2,
        ExpectedEffect::ClipDelta { selector: "b".to_owned(), min_delta_pt: 2.0 },
    ));
    rec.expect_action(ActionContract::new(
        "p",
        1,
        3,
        ExpectedEffect::PresenceChange { selector: "c".to_owned(), mounted: true },
    ));
    rec.expect_action(ActionContract::new(
        "o",
        2,
        4,
        ExpectedEffect::OpacityDelta { selector: "d".to_owned(), min_delta: 0.25 },
    ));
    rec.expect_action(ActionContract::new(
        "any",
        2,
        5,
        ExpectedEffect::AnyPresentedChange { selector: "e".to_owned() },
    ));
    rec.invariants = vec![(1, "root/row".to_owned(), "ok".to_owned(), 2)];
    rec
}

struct CountingWriter {
    bytes: Vec<u8>,
    writes: usize,
    flushes: usize,
    fail_on_write: Option<usize>,
    fail_on_flush: bool,
}

impl CountingWriter {
    fn new() -> Self {
        Self { bytes: Vec::new(), writes: 0, flushes: 0, fail_on_write: None, fail_on_flush: false }
    }
}

impl Write for CountingWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.writes += 1;
        if self.fail_on_write == Some(self.writes) {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "write boom"));
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flushes += 1;
        if self.fail_on_flush {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "flush boom"));
        }
        Ok(())
    }
}

#[test]
fn default_recording_matches_exact_compact_json_and_buffers_single_write() {
    let rec = Recording::default();
    let expected = format!(
        "{{\"version\":{RECORDING_VERSION},\"size\":[0.0,0.0],\"hz\":0.0,\"frames\":0,\"start\":0,\
         \"loads\":[],\"inputs\":[],\"awake\":[],\"quiet_from\":null,\"semantic_end\":null,\
         \"drain_ticks\":120,\"frame_budget_ms\":null,\"counts_roll\":false,\"scrolled\":[],\
         \"instant\":[],\"tips\":[],\"handovers\":[],\"scroll_tracks\":[],\"frame_cpu_ms\":[],\
         \"frame_meta\":[],\"grid_pool\":[],\"grids\":[],\"luma_pool\":[],\"luma_frames\":[],\
         \"tracks\":[],\"witnesses\":{{\"finish_snap_all\":false,\"anchors\":[],\
         \"anchor_exemptions\":[],\"folds\":[],\"viewports\":[],\"alphas\":[],\
         \"exclusive_ink\":[],\"reveal_gates\":[],\"edge_ports\":[],\"raster_seams\":[],\
         \"actions\":[]}},\"invariants\":[]}}"
    );
    let json = rec.to_json();
    assert_eq!(json, expected);

    let mut out = CountingWriter::new();
    rec.write_json(&mut out).expect("write default recording");
    assert_eq!(out.bytes, expected.as_bytes());
    assert_eq!(out.writes, 1, "small recording should coalesce into one buffered write");
    assert_eq!(out.flushes, 1);
}

#[test]
fn rich_recording_matches_write_json_round_trips_and_preserves_insertion_order() {
    let rec = rich_recording();
    let json = rec.to_json();
    assert!(json.len() > 24 * 1024, "fixture must span multiple 8 KiB sink flushes");

    let mut out = CountingWriter::new();
    rec.write_json(&mut out).expect("write rich recording");
    assert_eq!(out.bytes, json.as_bytes());
    assert!(out.writes >= 3, "expected multiple flushes, got {}", out.writes);
    assert_eq!(out.flushes, 1);

    let decoded = Recording::from_json(&json).expect("from_json");
    assert_eq!(decoded.to_json(), json);
    let mut reader = out.bytes.as_slice();
    let read_back = Recording::read_json(&mut reader).expect("read_json");
    assert_eq!(read_back.to_json(), json);

    // Deduplicated pools retain Arc identity and clear reused hex scratch buffer cleanly.
    assert!(Arc::ptr_eq(
        decoded.grids[0].as_ref().expect("grid 0"),
        decoded.grids[2].as_ref().expect("grid 2"),
    ));
    assert!(decoded.grids[1].is_none());
    assert!(Arc::ptr_eq(
        decoded.luma_frames[0].as_ref().expect("luma 0"),
        decoded.luma_frames[2].as_ref().expect("luma 2"),
    ));
    assert!(decoded.luma_frames[1].is_none());
    assert_eq!(decoded.luma_frames[3].as_ref().expect("luma 3").luma, [0x00, 0x0a, 0xab, 0xff]);
    assert_eq!(decoded.witnesses, rec.witnesses);

    // Special float sentinels and signed zero match prior enc_f32 / enc_f64 formatting.
    assert!(json.contains("\"frame_cpu_ms\":[0.0,-0.0,1.0,null,\"+inf\",\"-inf\"]"));
    assert!(json.contains("\"timestamp_s\":-0.0,"));
    assert!(json.contains("\"timestamp_s\":\"+inf\",\"scale\":\"-inf\","));
    assert!(json.contains("\"luma\":\"000aabff\""));

    let parsed = rune_json::parse_owned(&json).expect("parse streamed JSON");
    assert_eq!(
        rune_json::to_string(&parsed["witnesses"]).expect("re-encode witnesses"),
        rune_json::to_string(&enc_witnesses(&rec.witnesses)).expect("enc_witnesses"),
    );

    // `rune_json::Value::Object` preserves `Vec` insertion order (not `BTreeMap` sorting).
    assert_eq!(
        obj_keys(&parsed),
        [
            "version", "size", "hz", "frames", "start", "loads", "inputs", "awake", "quiet_from",
            "semantic_end", "drain_ticks", "frame_budget_ms", "counts_roll", "scrolled", "instant",
            "tips", "handovers", "scroll_tracks", "frame_cpu_ms", "frame_meta", "grid_pool",
            "grids", "luma_pool", "luma_frames", "tracks", "witnesses", "invariants",
        ]
    );
    assert_eq!(obj_keys(&parsed["handovers"][0]), ["frame", "from", "to", "from_rect", "to_rect"]);
    assert_eq!(
        obj_keys(&parsed["scroll_tracks"][0][0]),
        [
            "path", "offset_y", "max_y", "pinned", "raw_offset_y", "slack_y", "viewport_h",
            "viewport_rect", "input_delta_y", "committed_keep_y", "user_scrolling",
            "painted_thumb", "painted_track", "thumb_spec",
        ]
    );
    assert_eq!(
        obj_keys(&parsed["frame_meta"][0]),
        [
            "timestamp_s", "scale", "script_step", "wake_sources", "wake_reason",
            "wake_deadline_s", "has_pending_wakes", "animating", "commit_why",
        ]
    );
    assert_eq!(obj_keys(&parsed["grid_pool"][0]), ["w", "h", "lab"]);
    assert_eq!(obj_keys(&parsed["luma_pool"][0]), ["w", "h", "luma"]);
    assert_eq!(
        obj_keys(&parsed["tracks"][0]),
        [
            "path", "semantic_id", "parent", "role", "text", "words", "edits", "frames", "paint",
            "poses", "last_live", "lost_samples",
        ]
    );
    assert_eq!(
        obj_keys(&parsed["tracks"][0]["frames"][0][1]),
        [
            "rect", "vis", "text_rect", "raw_ink", "clip", "op", "eff_op", "scale", "flags",
            "phase", "scrolled", "stuck", "draw_order",
        ]
    );
    assert_eq!(
        obj_keys(&parsed["tracks"][0]["paint"][0]),
        [
            "colors", "sizes", "corners", "gradient_end", "effect", "image", "rank", "intent",
            "own_intent", "instant", "at_once", "pointer", "exact_px", "box_px", "glyph_px",
        ]
    );
    assert_eq!(obj_keys(&parsed["tracks"][0]["paint"][0]["glyph_px"]), ["bounds", "origins"]);
    assert_eq!(
        obj_keys(&parsed["tracks"][0]["poses"][0]),
        [
            "target", "velocity", "target_op", "vel_op", "spring_id", "transition_epoch",
            "intent", "last_retarget", "endpoints",
        ]
    );
}

#[test]
fn non_finite_root_fields_round_trip() {
    let mut rec = Recording::new((f32::NAN, f32::INFINITY), f64::NEG_INFINITY);
    rec.frame_budget_ms = Some(-0.0);
    let json = rec.to_json();
    let prefix = format!(
        "{{\"version\":{RECORDING_VERSION},\"size\":[null,\"+inf\"],\"hz\":\"-inf\","
    );
    assert!(json.starts_with(prefix.as_str()));
    assert!(json.contains("\"frame_budget_ms\":-0.0,"));
    let decoded = Recording::from_json(&json).expect("decode non-finite root");
    assert!(decoded.size.0.is_nan());
    assert_eq!(decoded.size.1, f32::INFINITY);
    assert_eq!(decoded.hz, f64::NEG_INFINITY);
    assert_eq!(decoded.frame_budget_ms.map(f32::to_bits), Some((-0.0_f32).to_bits()));
    assert_eq!(decoded.to_json(), json);
}

#[test]
fn write_json_propagates_write_and_flush_errors() {
    let rec = rich_recording();

    // Error on the very first write during streaming.
    let mut fail_first = CountingWriter::new();
    fail_first.fail_on_write = Some(1);
    let err = rec.write_json(&mut fail_first).expect_err("first write must fail");
    assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    assert_eq!(fail_first.writes, 1);
    assert_eq!(fail_first.flushes, 0);

    // Error mid-stream on the second write stops further writes and skips flush.
    let mut fail_mid = CountingWriter::new();
    fail_mid.fail_on_write = Some(2);
    let err = rec.write_json(&mut fail_mid).expect_err("mid-stream write must fail");
    assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    assert_eq!(fail_mid.writes, 2);
    assert_eq!(fail_mid.flushes, 0);

    // Error on the final trailing-buffer flush of a small recording.
    let mut fail_small = CountingWriter::new();
    fail_small.fail_on_write = Some(1);
    let err = Recording::default().write_json(&mut fail_small).expect_err("small write must fail");
    assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    assert_eq!(fail_small.flushes, 0);

    // Error on underlying `flush()` after all bytes are written.
    let mut fail_flush = CountingWriter::new();
    fail_flush.fail_on_flush = true;
    let err = rec.write_json(&mut fail_flush).expect_err("flush must fail");
    assert_eq!(err.kind(), io::ErrorKind::WriteZero);
    assert_eq!(fail_flush.flushes, 1);
}
