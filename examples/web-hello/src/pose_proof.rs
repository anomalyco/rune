//! Browser GPU pose-only scroll fixture, selected only by `?pose-proof=retained` or
//! `?pose-proof=plain` (optional `&gpu-first=1` to skip CPU-first handover).
//!
//! Renders an identical 120-row card list framed by fixed prefix/suffix chrome, opting the
//! scroller into `.retained_layer(...)` only in `retained` mode so Chromium can verify:
//! - zero view rebuilds and 16-byte GPU pose-only writes on both WebGPU and WebGL2,
//! - exact pixel parity between `retained` and `plain` at identical scroll offsets,
//! - real `update_ms` / `encode_ms` frame-time wins, and
//! - seamless GPU device/context loss -> CPU fallback -> recovery -> re-arm.

use std::cell::Cell;

use rune::present::{PopulatedRange, RetainedLayerId, RetainedLayerSpec, ScrollConfig};
use rune::tok::{self, type_};
use rune::{App, AppSpec, Color, CpuFirst, Cx, El, ScrollSpec, col, el, row, text};
use wasm_bindgen::prelude::*;

#[wasm_bindgen(inline_js = "
export function poseProofMode() {
    return new URLSearchParams(location.search).get('pose-proof') || '';
}
export function poseGpuFirst() {
    return new URLSearchParams(location.search).get('gpu-first') === '1';
}
export function reportPoseFrame(
    draws, views, wheelFrames, poseFrames, pose16bWrites, poseBytes, rejectedTotal, rejectionsJson, rendererKind
) {
    window.__poseProof = {
        ...(window.__poseProof || {}),
        draws,
        views,
        wheelFrames: Number(wheelFrames),
        poseFrames: Number(poseFrames),
        pose16bWrites: Number(pose16bWrites),
        poseBytes: Number(poseBytes),
        rejectedTotal: Number(rejectedTotal),
        rejections: JSON.parse(rejectionsJson),
        rendererKind,
    };
}
export function reportPoseEncoded(seq, updateMs, encodeMs) {
    const p = (window.__poseProof ||= {});
    const samples = (p.frameTimes ||= []);
    samples.push({ seq, updateMs, encodeMs });
}
")]
extern "C" {
    #[wasm_bindgen(js_name = poseProofMode)]
    fn mode() -> String;
    #[wasm_bindgen(js_name = poseGpuFirst)]
    fn gpu_first() -> bool;
    #[wasm_bindgen(js_name = reportPoseFrame)]
    fn report_frame(
        draws: u32,
        views: u32,
        wheel_frames: u64,
        pose_frames: u64,
        pose_16b_writes: u64,
        pose_bytes: u64,
        rejected_total: u64,
        rejections_json: &str,
        renderer_kind: &str,
    );
    #[wasm_bindgen(js_name = reportPoseEncoded)]
    fn report_encoded(seq: u64, update_ms: f64, encode_ms: f64);
}

pub fn enabled() -> bool {
    matches!(mode().as_str(), "retained" | "plain")
}

const ROWS: usize = 120;
const ROW_H: f32 = 44.0;
const ROW_GAP: f32 = 6.0;
const CONTENT_H: f32 = (ROWS as f32) * ROW_H + ((ROWS - 1) as f32) * ROW_GAP + 24.0;

struct State {
    retained: bool,
    views: Cell<u32>,
    draws: Cell<u32>,
    renderer_kind: Cell<&'static str>,
}

fn init() -> State {
    State {
        retained: mode() == "retained",
        views: Cell::new(0),
        draws: Cell::new(0),
        renderer_kind: Cell::new("cpu"),
    }
}

fn view(s: &State, cx: &mut Cx<State>) -> El {
    s.views.set(s.views.get() + 1);
    s.renderer_kind.set(match cx.renderer_kind() {
        rune::RendererKind::Gpu => "gpu",
        rune::RendererKind::Cpu => "cpu",
        _ => "other",
    });
    let t = tok::theme(cx.system_dark());
    let mut list = col().w_full().py(12.0).px(12.0).gap(ROW_GAP);
    for i in 0..ROWS {
        let accent = Color {
            r: 0.18 + ((i * 7) % 10) as f32 * 0.05,
            g: 0.24 + ((i * 3) % 8) as f32 * 0.05,
            b: 0.42 + ((i * 5) % 6) as f32 * 0.05,
            a: 1.0,
        };
        list = list.child(
            row()
                .key(format!("card-{i}"))
                .w_full()
                .h(ROW_H)
                .px(12.0)
                .gap(10.0)
                .center_y()
                .radius(8.0)
                .fill(t.card)
                .child(el().size(18.0, 18.0).radius(4.0).fill(accent))
                .child(
                    text(format!("Row {i:03} — retained pose scroll proof item"))
                        .font(type_::BODY)
                        .color(t.text)
                        .grow(1.0),
                )
                .child(
                    el().px(8.0)
                        .py(3.0)
                        .radius(4.0)
                        .fill(accent)
                        .child(text(format!("#{i:03}")).font(type_::LABEL).color(Color::WHITE)),
                ),
        );
    }
    let mut scroller = col()
        .key("pose-scroll")
        .w_full()
        .grow(1.0)
        .shrink()
        .scroll(ScrollSpec::default())
        .child(list);
    if s.retained {
        scroller = scroller.retained_layer(
            RetainedLayerSpec::new(RetainedLayerId(1)).with_scroll(ScrollConfig::vertical(
                PopulatedRange::vertical(0.0, CONTENT_H),
                0.0,
            )),
        );
    }
    col()
        .w_full()
        .h_full()
        .fill(t.bg)
        .child(
            row()
                .key("pose-header")
                .w_full()
                .h(48.0)
                .px(16.0)
                .center_y()
                .fill(t.card)
                .child(text("Pose Proof Header").font(type_::TITLE).color(t.text)),
        )
        .child(scroller)
        .child(
            row()
                .key("pose-footer")
                .w_full()
                .h(40.0)
                .px(16.0)
                .center_y()
                .fill(t.card)
                .child(text("Pose Proof Footer").font(type_::LABEL).color(t.text_secondary)),
        )
}

pub fn run() {
    let mut app = App::new(AppSpec::new("Pose Proof", (480.0, 640.0), init, view));
    if gpu_first() {
        app = app.cpu_first(CpuFirst::Off);
    }
    app = app
        .on_frame_encoded(|f| {
            report_encoded(
                f.seq(),
                f.update_ms().unwrap_or(-1.0),
                f.encode_ms().unwrap_or(-1.0),
            );
        })
        .on_frame_drawn(|rt| {
            let draws = rt.state.draws.get() + 1;
            rt.state.draws.set(draws);
            let tel = rt.present_pose_telemetry();
            let kind = rt.state.renderer_kind.get();
            let rej = format!("{:?}", tel.rejections);
            report_frame(
                draws,
                rt.state.views.get(),
                tel.wheel_frames_total,
                tel.pose_only_frames,
                tel.pose_only_16b_writes,
                tel.pose_only_bytes_written,
                tel.rejected_total,
                &rej,
                kind,
            );
        });
    app.run();
}