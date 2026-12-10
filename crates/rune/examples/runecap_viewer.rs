//! Offline visual `.runecap` v1 time-travel frame viewer and suspicious-frame inspector.
//!
//! Opens any saved `.runecap` v1 file offline (strictly bounds-checked up to 16 MiB with
//! header/count/flag/BLAKE3 validation), lands automatically on the earliest suspicious frame,
//! scrubs at up to 240 Hz, and inspects exact element deltas (`dx`, `dy`, `dw`, `dh`, `Δopacity`),
//! motion trails, frame-interval spikes, freeze-time semantics, and privacy/truncation omissions.
//!
//! Usage:
//!   cargo run -p rune --example runecap_viewer -- path/to/capture.runecap
//!   cargo run -p rune --example runecap_viewer -- --demo

#![forbid(unsafe_code)]

use std::fs::File;
use std::io::Read;
use std::path::Path;

use rune::rewind::capture::viewer::CaptureViewer;
use rune::rewind::capture::{
    CaptureIdentity, CaptureOptions, CoverageReport, FrameIntervalSample, MAX_DECODE_BYTES,
    OmittedInputs, PerfObservation, PrivacyReport, RUNECAP_VERSION, Runecap, SemanticDelta,
    SemanticFlags, SemanticNode, SemanticNodeUpdate, SemanticSnapshot, TimelineDelta,
    TimelineElement, TimelineFrame, TruncationReport, encode_runecap,
};
use rune::{App, AppSpec, Cx, El, KeyEvent, Tx};

struct ViewerApp {
    viewer: CaptureViewer,
}

fn read_bounded(path: &Path) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|e| format!("failed to open {}: {e}", path.display()))?;
    let limit = (MAX_DECODE_BYTES as u64).saturating_add(1);
    let mut buf = Vec::new();
    file.take(limit)
        .read_to_end(&mut buf)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    if buf.len() > MAX_DECODE_BYTES {
        return Err(format!(
            "{} exceeds safety limit of {MAX_DECODE_BYTES} bytes",
            path.display()
        ));
    }
    Ok(buf)
}

fn load_path_into(viewer: &mut CaptureViewer, path: &Path, tx: Option<&mut Tx>) {
    let label = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    match read_bounded(path) {
        Ok(bytes) => viewer.load_bytes(bytes, Some(label), tx),
        Err(msg) => viewer.set_error(msg, Some(label)),
    }
}

fn build_demo_runecap() -> Vec<u8> {
    let frame_count = 90usize;
    let jump_frame = 38usize;
    let spike_frame = 64usize;
    let mut frames = Vec::with_capacity(frame_count);
    let mut intervals = Vec::with_capacity(frame_count);

    for k in 0..frame_count {
        let smooth_x = 40.0 + (k as f32) * 4.5;
        let card_y = if k == jump_frame {
            160.0 + 44.0
        } else {
            160.0 + ((k as f32) * 0.14).sin() * 18.0
        };
        let mut deltas = vec![TimelineDelta {
            id: 2,
            mask: 0b00011,
            values: [
                (smooth_x * 100.0).round() as i32,
                (card_y * 100.0).round() as i32,
                0,
                0,
                0,
            ],
            jump: k == jump_frame,
        }];
        if k == 20 {
            deltas.push(TimelineDelta {
                id: 3,
                mask: 0b11111,
                values: [46000, 4200, 18000, 5600, 1000],
                jump: false,
            });
        } else if k == 55 {
            deltas.push(TimelineDelta {
                id: 3,
                mask: 0b10000,
                values: [0, 0, 0, 0, 450],
                jump: false,
            });
        } else if k == 72 {
            deltas.push(TimelineDelta {
                id: 3,
                mask: 0,
                values: [0; 5],
                jump: false,
            });
        }
        frames.push(TimelineFrame {
            rel_ms: -((frame_count - 1 - k) as f64) * 8.33,
            deltas,
        });
        intervals.push(FrameIntervalSample {
            frame_index: k as u64,
            dt_ms: if k == spike_frame { 41.8 } else { 8.33 },
        });
    }

    let root = SemanticNode {
        id: 1,
        parent: None,
        role: "box".into(),
        static_name: Some("workspace_root".into()),
        rect_q: [0, 0, 72000, 44000],
        opacity_q: 1000,
        flags: SemanticFlags {
            clips: true,
            ..Default::default()
        },
    };
    let card = SemanticNode {
        id: 2,
        parent: Some(1),
        role: "button".into(),
        static_name: Some("floating_card".into()),
        rect_q: [44000, 16000, 14000, 7200],
        opacity_q: 1000,
        flags: SemanticFlags {
            focusable: true,
            focused: true,
            moving: true,
            ..Default::default()
        },
    };

    let mut cap = Runecap {
        schema_version: RUNECAP_VERSION,
        capture_kind: "observed_diagnostic".into(),
        exact_replay_supported: false,
        identity: CaptureIdentity {
            rune_version: env!("CARGO_PKG_VERSION").into(),
            target_os: std::env::consts::OS.into(),
            target_arch: std::env::consts::ARCH.into(),
            viewport_pt: [720.0, 440.0],
            device_scale: 2.0,
            dark_system: true,
            reduced_motion: false,
            commit_revision: 12,
            presented_frame: frame_count as u64,
            window_label: Some("demo".into()),
            build_id: Some("offline-demo".into()),
        },
        privacy: PrivacyReport {
            mode: "strict_allowlist".into(),
            raw_text_excluded: true,
            dynamic_keys_excluded: true,
            secure_input_excluded: true,
            ime_text_events_excluded: true,
            external_effects_excluded: true,
            omitted: OmittedInputs {
                ime_text_events: 0,
                key_events: 3,
                secure_events: 0,
                unmarked_keys: 2,
                secure_nodes: 0,
                external_payloads: 0,
            },
        },
        coverage: CoverageReport {
            observed_frames: frame_count as u64,
            retained_frames: frame_count as u32,
            dropped_oldest_frames: 0,
            observed_window_secs: 0.75,
            retained_window_secs: 0.75,
            observed_elements: 3,
            retained_elements: 3,
            observed_semantic_nodes: 2,
            retained_semantic_nodes: 2,
            dropped_semantic_nodes: 0,
            observed_semantic_deltas: 1,
            retained_semantic_deltas: 1,
            dropped_semantic_deltas: 0,
            observed_intervals: intervals.len() as u64,
            retained_intervals: intervals.len() as u32,
            dropped_intervals: 0,
            observed_perf_observations: 1,
            retained_perf_observations: 1,
            dropped_perf_observations: 0,
            observed_events: 0,
            retained_events: 0,
            dropped_events: 0,
        },
        truncation: TruncationReport {
            truncated: false,
            byte_budget: CaptureOptions::default().max_bytes,
            encoded_bytes: 0,
            reasons: Vec::new(),
        },
        timeline_elements: vec![
            TimelineElement {
                id: 1,
                static_name: Some("workspace_root".into()),
                initial_q: Some([0, 0, 72000, 44000, 1000]),
            },
            TimelineElement {
                id: 2,
                static_name: Some("floating_card".into()),
                initial_q: Some([4000, 16000, 14000, 7200, 1000]),
            },
            TimelineElement {
                id: 3,
                static_name: Some("toast_banner".into()),
                initial_q: None,
            },
        ],
        timeline_frames: frames,
        semantic: SemanticSnapshot {
            revision: 12,
            nodes: vec![root, card.clone()],
        },
        semantic_deltas: vec![SemanticDelta {
            base_revision: 11,
            revision: 12,
            added: Vec::new(),
            updated: vec![SemanticNodeUpdate {
                node: card,
                changed_fields: vec!["rect".into(), "flags".into()],
            }],
            removed: vec![3],
        }],
        frame_intervals: intervals,
        surface_counts: None,
        perf_observations: vec![PerfObservation {
            frame_index: spike_frame as u32,
            kind: "slow_commit".into(),
            value_ms: Some(41.8),
            detail_code: "layout_spike".into(),
        }],
        observed_events: Vec::new(),
        unsupported_features: Vec::new(),
    };
    encode_runecap(&mut cap, CaptureOptions::default().max_bytes).unwrap_or_default()
}

fn init() -> ViewerApp {
    let mut viewer = CaptureViewer::new();
    let mut after_double_dash = false;
    let mut demo = false;
    let mut path_arg: Option<String> = None;
    for arg in std::env::args().skip(1) {
        if !after_double_dash && arg == "--" {
            after_double_dash = true;
            continue;
        }
        if !after_double_dash && arg == "--demo" {
            demo = true;
            continue;
        }
        if !after_double_dash && arg.starts_with('-') {
            continue;
        }
        if path_arg.is_none() {
            path_arg = Some(arg);
        }
    }
    if demo {
        viewer.load_bytes(build_demo_runecap(), Some("demo.runecap".into()), None);
    } else if let Some(path) = path_arg {
        load_path_into(&mut viewer, Path::new(&path), None);
    }
    ViewerApp { viewer }
}

fn view(s: &ViewerApp, _: &mut Cx<ViewerApp>) -> El {
    s.viewer.view(|app: &mut ViewerApp| &mut app.viewer)
}

fn poll(s: &mut ViewerApp, now: f64, tx: &mut Tx) -> bool {
    s.viewer.poll(now, tx)
}

fn on_key(s: &mut ViewerApp, ev: &KeyEvent, tx: &mut Tx) -> bool {
    s.viewer.key(ev, tx)
}

fn main() {
    let spec = AppSpec::<ViewerApp> {
        min_size: Some((780.0, 520.0)),
        poll: Some(poll),
        on_key: Some(on_key),
        scenes: &[("demo", |s| {
            s.viewer
                .load_bytes(build_demo_runecap(), Some("demo.runecap".into()), None);
        })],
        ..AppSpec::new("Rune Capture Viewer", (1180.0, 740.0), init, view)
    };
    App::new(spec)
        .on_open_files(|s, paths, tx| {
            if let Some(first) = paths.first() {
                load_path_into(&mut s.viewer, first, Some(tx));
            }
        })
        .run();
}
