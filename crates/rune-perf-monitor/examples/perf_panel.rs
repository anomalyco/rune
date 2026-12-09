//! Standalone minimal Rune app mounting native `rune_perf_monitor::ui::PerfPanel` with zero
//! JavaScript / Psychoscript dependency.
//!
//! Run with:
//! `cargo run -p rune-perf-monitor --features ui --example perf_panel`
//!
//! Headless snapshot scenes (`bottom-tape`, `bottom-full`, `right-tape`, `right-full`, `hidden`):
//! `cargo run -p rune-perf-monitor --features ui --example perf_panel -- --snap perf.png --scene bottom-full`

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use rune::tok::{self, type_};
use rune::{App, AppSpec, Cx, El, Key, KeyEvent, Tx, Waker, col, el, row, spacer, text};
use rune_perf_monitor::ui::{
    BinMetrics, CacheMetrics, FrameDetail, FramePoint, LatencyMetrics, MemoryPoint, PERF_WAKE_KEY,
    PanelSnapshot, PerfAction, PerfAttribution, PerfByteGauge, PerfLayout, PerfPanel,
    PerfPanelState, PerfProcessFeed, PerfSpanEntry, PerfTheme, ProcessMetrics, ProcessStatus,
    StageBreakdown, VerdictKind, WindowMetrics, format_summary_json, format_summary_text,
};
use rune_perf_monitor::{Activity, CacheCounts, Capture, Control, Readiness};

thread_local! {
    static INIT_PANEL: RefCell<Option<PerfPanelState>> = const { RefCell::new(None) };
}

const DEMO_SPANS: &[PerfSpanEntry<'static>] = &[
    PerfSpanEntry::new("scene.cull", 420)
        .with_stage("view")
        .with_share_pct(29.0),
    PerfSpanEntry::new("physics.step", 610)
        .with_stage("runtime")
        .with_share_pct(42.0),
    PerfSpanEntry::new("audio.mix", 185)
        .with_stage("runtime")
        .with_share_pct(13.0),
];

const DEMO_GAUGES: &[PerfByteGauge<'static>] = &[
    PerfByteGauge::new("demo.mesh_cache", 18 * 1024 * 1024).with_detail("GPU vertex/index staging"),
    PerfByteGauge::new("demo.texture_pool", 9 * 1024 * 1024).with_detail("Decoded RGBA surfaces"),
    PerfByteGauge::new("demo.undo_ring", 768 * 1024).with_detail("Bounded edit history"),
];

struct DemoState {
    feed: PerfProcessFeed,
    perf: PerfPanelState,
    pending_wake: Option<f64>,
    burst: bool,
    tick: u64,
    status_note: String,
    dark_override: Option<bool>,
}

impl DemoState {
    fn init() -> Self {
        let mut feed = PerfProcessFeed::new();
        let mut perf = INIT_PANEL
            .with(|slot| slot.borrow_mut().take())
            .unwrap_or_else(|| PerfPanelState::default().with_layout(PerfLayout::BottomFull));
        let initial = perf.show(&mut feed, rune::time::now(), 0.0);
        Self {
            feed,
            perf,
            pending_wake: initial.wake_at,
            burst: false,
            tick: 0,
            status_note: "Panel open — zero scripting VM loaded.".to_owned(),
            dark_override: None,
        }
    }

    fn attribution() -> PerfAttribution<'static> {
        PerfAttribution {
            spans: DEMO_SPANS,
            gauges: DEMO_GAUGES,
        }
    }

    fn handle_perf_action(&mut self, action: PerfAction, _tx: &mut Tx) {
        let now = rune::time::now();
        if let Some(host_action) = self.perf.apply_action(action, now, &self.feed) {
            let Some(snap) = self.perf.snapshot() else {
                return;
            };
            match host_action {
                PerfAction::CopySummary => {
                    let summary =
                        format_summary_text(Some("Demo Monitor"), &snap, Self::attribution());
                    let first_line = summary.lines().nth(1).unwrap_or("summary ready");
                    self.status_note =
                        format!("Copied summary ({} B): {first_line}", summary.len());
                }
                PerfAction::ExportTrace => {
                    let json =
                        format_summary_json(Some("Demo Monitor"), &snap, Self::attribution());
                    self.status_note = format!("Prepared JSON summary ({} bytes).", json.len());
                }
                _ => {}
            }
        } else if action == PerfAction::Close {
            self.status_note = format!(
                "Panel hidden (active leases: {}).",
                self.feed.active_leases()
            );
        } else if let PerfAction::SetLayout(layout) = action {
            self.status_note = format!("Layout: {}", layout.label());
        }
    }

    fn toggle_panel(&mut self, tx: &mut Tx) {
        self.pending_wake = None;
        let next = !self.perf.is_visible();
        let outcome = self
            .perf
            .set_visible(next, &mut self.feed, rune::time::now(), tx.clock());
        outcome.apply_tx(tx);
        self.status_note = format!(
            "Panel {} (active leases: {}).",
            if next { "shown" } else { "hidden" },
            self.feed.active_leases()
        );
    }
}

fn demo_seeded_snapshot() -> Rc<PanelSnapshot> {
    let frames: Vec<FramePoint> = (0..120u64)
        .map(|i| {
            let wave = ((i as f64) * 0.27).sin() * 1.1 + 2.4;
            let spike = if i == 42 || i == 96 { 4.2 } else { 0.0 };
            let work = (wave + spike).max(0.8);
            FramePoint {
                seq: i + 1,
                at_ms: (i as f64) * 8.33,
                work_ms: Some(work),
                input_to_frame_ms: (i % 9 == 0).then_some(2.1),
                ui_alloc_bytes: Some(8_192 + ((i * 1_931) % 32_768)),
                rolling_p995: Some(BinMetrics {
                    lower_ms: 4.1,
                    upper_exclusive_ms: Some(4.15),
                }),
            }
        })
        .collect();
    let mean_stages = StageBreakdown {
        group_ms: [
            ("host", 0.92),
            ("view", 0.54),
            ("layout", 0.48),
            ("text", 0.36),
            ("paint", 0.41),
            ("encodeSubmit", 0.29),
            ("pacing", 0.0),
            ("other", 0.04),
        ],
    };
    let spike_detail = FrameDetail {
        point: FramePoint {
            seq: 97,
            at_ms: 800.0,
            work_ms: Some(7.4),
            input_to_frame_ms: Some(3.8),
            ui_alloc_bytes: Some(42_000),
            rolling_p995: Some(BinMetrics {
                lower_ms: 4.1,
                upper_exclusive_ms: Some(4.15),
            }),
        },
        stages: Some(StageBreakdown {
            group_ms: [
                ("host", 2.9),
                ("view", 1.2),
                ("layout", 1.4),
                ("text", 0.7),
                ("paint", 0.8),
                ("encodeSubmit", 0.4),
                ("pacing", 0.0),
                ("other", 0.0),
            ],
        }),
    };
    let samples: Vec<MemoryPoint> = (0..18u64)
        .map(|i| {
            let base = 112 * 1024 * 1024 + i * 512 * 1024;
            MemoryPoint {
                at_ms: (i as f64) * 1_000.0,
                resident_bytes: Some(base + 14 * 1024 * 1024),
                resident_peak_bytes: Some(138 * 1024 * 1024),
                anonymous_resident_bytes: Some(base),
                private_commit_bytes: Some(base + 18 * 1024 * 1024),
                heap_live_bytes: Some((64 * 1024 * 1024 + i * 256 * 1024) as i64),
                ..MemoryPoint::default()
            }
        })
        .collect();

    Rc::new(PanelSnapshot {
        window: WindowMetrics {
            revision: 1,
            capture: Capture::Live,
            readiness: Readiness::Ready,
            activity: Activity::Active { drawn_hz: 120.0 },
            latency: LatencyMetrics {
                count: 240,
                minimum_samples: 200,
                budget_ms: 5.0,
                breaches: 2,
                verdict: VerdictKind::Calm,
                p50: Some(BinMetrics {
                    lower_ms: 2.35,
                    upper_exclusive_ms: Some(2.40),
                }),
                p95: Some(BinMetrics {
                    lower_ms: 3.45,
                    upper_exclusive_ms: Some(3.50),
                }),
                p99: Some(BinMetrics {
                    lower_ms: 3.95,
                    upper_exclusive_ms: Some(4.00),
                }),
                p995: Some(BinMetrics {
                    lower_ms: 4.10,
                    upper_exclusive_ms: Some(4.15),
                }),
                mean_ms: Some(2.85),
                max_ms: Some(7.40),
            },
            ceil_ms: Some(8.0),
            mean_alloc_bytes: Some(18_432.0),
            input_to_frame_p95_ms: Some(2.4),
            latest_input_ms: Some(2.1),
            dominant_breach_stage: None,
            eligible_stage_frames: 240,
            mean_stages: Some(mean_stages),
            held_peak: Some(spike_detail),
            worst: Some(spike_detail),
            caches: CacheMetrics {
                memo: CacheCounts::new(912, 48),
                paint: CacheCounts::new(880, 32),
                app: CacheCounts::new(410, 14),
            },
            frames,
        },
        process: ProcessMetrics {
            revision: 1,
            status: ProcessStatus::Available,
            samples,
            rss_slope_bytes_per_sec: Some(120_000.0),
            last_rest_reclaim_at_ms: Some(9_000.0),
            last_rest_drop_bytes: Some(6 * 1024 * 1024),
        },
    })
}

fn setup_scene(s: &mut DemoState, layout: Option<PerfLayout>) {
    s.pending_wake = None;
    match layout {
        Some(l) => {
            s.perf.set_layout(l);
            s.perf.install_seeded(demo_seeded_snapshot());
        }
        None => {
            s.perf.close();
        }
    }
}

fn chip(
    key: &'static str,
    label: &'static str,
    active: bool,
    dark: bool,
    on_press: impl Fn(&mut DemoState, &mut Tx) + 'static,
) -> El {
    let t = tok::theme(dark);
    let bg = if active { t.control_off } else { t.bg };
    row()
        .key(key)
        .role("button")
        .label_static(label)
        .checked(active)
        .focusable(true)
        .press_on_return()
        .px(10.0)
        .h(26.0)
        .radius(6.0)
        .fill(bg)
        .border(0.5, t.text.alpha(0.16))
        .hover(t.text.alpha(0.08))
        .items_center()
        .on_press_tx(on_press)
        .child(text(label).color(t.text).nowrap())
}

fn view(s: &DemoState, cx: &mut Cx<DemoState>) -> El {
    let dark = s.dark_override.unwrap_or_else(|| cx.system_dark());
    let t = tok::theme(dark);
    let layout = s.perf.layout();
    let visible = s.perf.is_visible();

    let controls = row()
        .key("demo-controls")
        .gap(6.0)
        .flex_wrap()
        .items_center()
        .child(chip(
            "btn-vis",
            if visible { "Hide panel" } else { "Show panel" },
            visible,
            dark,
            |st, tx| {
                st.toggle_panel(tx);
            },
        ))
        .child(chip(
            "btn-bt",
            "Bottom tape",
            visible && layout == PerfLayout::BottomTape,
            dark,
            |st, _| {
                st.perf.set_layout(PerfLayout::BottomTape);
            },
        ))
        .child(chip(
            "btn-bf",
            "Bottom full",
            visible && layout == PerfLayout::BottomFull,
            dark,
            |st, _| {
                st.perf.set_layout(PerfLayout::BottomFull);
            },
        ))
        .child(chip(
            "btn-rt",
            "Right tape",
            visible && layout == PerfLayout::RightTape,
            dark,
            |st, _| {
                st.perf.set_layout(PerfLayout::RightTape);
            },
        ))
        .child(chip(
            "btn-rf",
            "Right full",
            visible && layout == PerfLayout::RightFull,
            dark,
            |st, _| {
                st.perf.set_layout(PerfLayout::RightFull);
            },
        ))
        .child(chip(
            "btn-freeze",
            if s.perf.is_frozen() {
                "Resume"
            } else {
                "Freeze"
            },
            s.perf.is_frozen(),
            dark,
            |st, _| {
                let cmd = if st.perf.is_frozen() {
                    Control::Resume
                } else {
                    Control::Freeze
                };
                st.perf.control(cmd, rune::time::now(), &st.feed);
            },
        ))
        .child(chip(
            "btn-burst",
            if s.burst { "Burst: on" } else { "Burst: off" },
            s.burst,
            dark,
            |st, tx| {
                st.burst = !st.burst;
                if st.burst {
                    tx.wake_after(Duration::from_millis(16));
                }
            },
        ))
        .child(chip(
            "btn-theme",
            if dark { "Light theme" } else { "Dark theme" },
            false,
            dark,
            move |st, _| {
                st.dark_override = Some(!dark);
            },
        ));

    let main_pane = col()
        .key("demo-main")
        .grow(1.0)
        .shrink()
        .min_w(280.0)
        .h_full()
        .padding(20.0)
        .gap(12.0)
        .child(
            text("Native PerfPanel Example")
                .font(type_::TITLE)
                .color(t.text),
        )
        .child(
            text(format!(
                "Active process leases: {} · FrameGate enabled: {} · Tick: {}",
                s.feed.active_leases(),
                s.perf.gate().enabled(),
                s.tick
            ))
            .color(t.text.alpha(0.7)),
        )
        .child(controls)
        .child(text(s.status_note.clone()).color(t.text.alpha(0.6)))
        .child(spacer())
        .child(
            text("Shortcut: Ctrl/Cmd+Shift+F3 toggles monitor · L cycles layouts")
                .color(t.text.alpha(0.45)),
        );

    let panel = PerfPanel::new(&s.perf)
        .title("Demo Monitor")
        .theme(PerfTheme::for_dark(dark))
        .attribution(DemoState::attribution())
        .view(cx, |st: &mut DemoState, action, tx| {
            st.handle_perf_action(action, tx)
        });

    let root = el()
        .key("demo-root")
        .w_full()
        .h_full()
        .fill(t.bg)
        .padding(8.0);
    if !visible {
        root.child(main_pane).child(panel)
    } else if layout.is_bottom() {
        root.child(
            col()
                .w_full()
                .h_full()
                .gap(8.0)
                .child(main_pane)
                .child(panel),
        )
    } else {
        root.child(
            row()
                .w_full()
                .h_full()
                .gap(8.0)
                .child(main_pane)
                .child(panel),
        )
    }
}

fn poll(s: &mut DemoState, _clock: f64, tx: &mut Tx) -> bool {
    if let Some(due) = s.pending_wake.take() {
        tx.wake_at_key(PERF_WAKE_KEY, due);
    }
    let mut app_changed = false;
    if s.burst {
        s.tick = s.tick.wrapping_add(1);
        app_changed = true;
        tx.wake_after(Duration::from_millis(16));
    }
    let perf_changed = s.perf.poll(&mut s.feed, tx, rune::time::now(), app_changed);
    app_changed || perf_changed
}

fn on_key(s: &mut DemoState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if matches!(ev.key, Key::Function(3)) && ev.mods.shift && (ev.mods.cmd || ev.mods.ctrl) {
        s.toggle_panel(tx);
        return true;
    }
    if matches!(&ev.key, Key::Text(t) if t.eq_ignore_ascii_case("l"))
        && !ev.mods.cmd
        && !ev.mods.ctrl
        && !ev.mods.alt
    {
        let next = s.perf.layout().next();
        s.perf.set_layout(next);
        s.status_note = format!("Layout: {}", next.label());
        return true;
    }
    false
}

fn setup(s: &mut DemoState, waker: Waker) {
    s.perf.observer().set_waker(Some(waker));
}

fn on_rest(s: &mut DemoState, tx: &mut Tx) -> bool {
    s.perf.on_rest(rune::time::now(), Some(tx));
    false
}

fn on_close(s: &mut DemoState, tx: &mut Tx) {
    s.pending_wake = None;
    s.perf.close();
    tx.cancel_wake(PERF_WAKE_KEY);
}

fn main() {
    let panel = PerfPanelState::default().with_layout(PerfLayout::BottomFull);
    let observer = panel.observer();
    let gate = observer.gate();
    INIT_PANEL.with(|slot| *slot.borrow_mut() = Some(panel));

    let spec = AppSpec::<DemoState> {
        scenes: &[
            ("bottom-tape", |s| {
                setup_scene(s, Some(PerfLayout::BottomTape))
            }),
            ("bottom-full", |s| {
                setup_scene(s, Some(PerfLayout::BottomFull))
            }),
            ("right-tape", |s| {
                setup_scene(s, Some(PerfLayout::RightTape))
            }),
            ("right-full", |s| {
                setup_scene(s, Some(PerfLayout::RightFull))
            }),
            ("hidden", |s| setup_scene(s, None)),
        ],
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(on_key),
        ..AppSpec::new(
            "Rune PerfPanel Demo",
            (1_040.0, 680.0),
            DemoState::init,
            view,
        )
    };

    App::new(spec)
        .on_frame_observation_when(gate, move |ev| observer.observe(ev))
        .on_rest(on_rest)
        .on_close(on_close)
        .run();
}
