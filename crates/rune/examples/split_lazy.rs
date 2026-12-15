//! Lazy feature loading with `rune::split::slot`, manifest-backed `prefetch_idle`, an app-owned
//! `InspectorRegistry`, and `LazyView` placeholder / error / ready states.
//!
//! Compiles with or without the `split` Cargo feature:
//! - Default features: `cargo run -p rune --example split_lazy`
//! - With `#[rune::split]`: `cargo run -p rune --features split --example split_lazy`
//! - Deterministic headless scenes:
//!   `cargo run -p rune --example split_lazy -- --snap placeholder.png --scene placeholder`
//!   `cargo run -p rune --example split_lazy -- --snap failed.png --scene failed`
//!   `cargo run -p rune --example split_lazy -- --snap ready.png --scene ready`

use rune::lazy::{LazyError, LazyOptions, LazySlot, LazyView};
use rune::split::{DEFAULT_SPLIT_SLOT_OPTIONS, SplitError, SplitSlot, prefetch_idle, slot};
use rune::{App, AppSpec, Color, Cx, El, TextStyle, Tx, Waker, col, el, oklch, row, text};

/// App-owned feature registry returned across the lazy `#[rune::split]` boundary.
///
/// Keeping feature descriptors and panel renderers behind a registry struct returned from the
/// split entrypoint keeps the main chunk free of heavy inspector widgets until first open.
#[derive(Clone, Debug)]
struct InspectorEntry {
    label: &'static str,
    value: &'static str,
}

#[derive(Clone, Debug)]
struct InspectorRegistry {
    title: &'static str,
    chunk: &'static str,
    entries: Vec<InspectorEntry>,
}

fn build_inspector_registry() -> InspectorRegistry {
    InspectorRegistry {
        title: "Scene Inspector",
        chunk: "inspector",
        entries: vec![
            InspectorEntry {
                label: "Chunk boundary",
                value: "#[rune::split(\"inspector\")]",
            },
            InspectorEntry {
                label: "Retry policy",
                value: "2x exponential backoff on Fetch / Compile / Timeout; fail-fast on Stale",
            },
            InspectorEntry {
                label: "Idle prefetch",
                value: "Manifest-backed requestIdleCallback (50 ms setTimeout fallback)",
            },
        ],
    }
}

#[cfg(feature = "split")]
#[rune::split("inspector")]
async fn load_inspector_registry() -> InspectorRegistry {
    build_inspector_registry()
}

#[cfg(not(feature = "split"))]
async fn load_inspector_registry() -> Result<InspectorRegistry, SplitError> {
    rune::split::hook::dispatch("inspector", || async { build_inspector_registry() }).await
}

struct State {
    inspector: SplitSlot<InspectorRegistry>,
}

impl State {
    fn new() -> Self {
        Self {
            inspector: slot(load_inspector_registry),
        }
    }
}

fn setup(s: &mut State, waker: Waker) {
    s.inspector.set_waker(waker);
    prefetch_idle();
}

fn poll(s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    s.inspector.poll(tx)
}

fn scene_placeholder(s: &mut State) {
    let inner: &mut LazySlot<InspectorRegistry, SplitError> = &mut s.inspector;
    let _ = inner.load(0.0);
}

fn scene_failed(s: &mut State) {
    let inner: &mut LazySlot<InspectorRegistry, SplitError> = &mut s.inspector;
    inner.set_options(LazyOptions::new().with_max_retries(0));
    if let Some(attempt) = inner.load(0.0).started_attempt() {
        let _ = inner.fail(attempt, SplitError::Fetch(503), 0.0);
    }
    inner.set_options(DEFAULT_SPLIT_SLOT_OPTIONS);
}

fn scene_ready(s: &mut State) {
    let inner: &mut LazySlot<InspectorRegistry, SplitError> = &mut s.inspector;
    if let Some(attempt) = inner.load(0.0).started_attempt() {
        let _ = inner.resolve(attempt, build_inspector_registry());
    }
}

fn action_button(key: &'static str, label: &'static str, accent: Color, ink: Color) -> El {
    row()
        .key(key)
        .px(12.0)
        .h(30.0)
        .radius(6.0)
        .center_y()
        .fill(accent)
        .hover(Color::WHITE.alpha(0.1))
        .press(Color::BLACK.alpha(0.12))
        .role("button")
        .label(label)
        .child(text(label).font(TextStyle::new(13.0, 500.0)).color(ink))
}

fn view(s: &State, cx: &mut Cx<State>) -> El {
    let dark = cx.system_dark();
    let (bg, card, ink, muted, border, accent, danger) = if dark {
        (
            oklch(0.17, 0.01, 260.0),
            oklch(0.22, 0.01, 260.0),
            oklch(0.95, 0.0, 0.0),
            oklch(0.70, 0.01, 260.0),
            oklch(0.32, 0.01, 260.0),
            oklch(0.58, 0.16, 255.0),
            oklch(0.64, 0.19, 25.0),
        )
    } else {
        (
            oklch(0.97, 0.005, 260.0),
            oklch(1.0, 0.0, 0.0),
            oklch(0.20, 0.01, 260.0),
            oklch(0.48, 0.01, 260.0),
            oklch(0.86, 0.01, 260.0),
            oklch(0.52, 0.17, 255.0),
            oklch(0.55, 0.20, 25.0),
        )
    };

    let header = row()
        .w_full()
        .center_y()
        .gap(10.0)
        .child(
            text("Split + Lazy Slot")
                .font(TextStyle::new(18.0, 600.0))
                .color(ink),
        )
        .child(el().grow(1.0))
        .child(
            action_button("open-inspector", "Open inspector", accent, Color::WHITE).on_press(
                |s: &mut State, tx: &mut Tx| {
                    s.inspector.load(tx);
                },
            ),
        )
        .child(
            action_button("reset-inspector", "Reset", border, ink).on_press(
                |s: &mut State, tx: &mut Tx| {
                    s.inspector.reset(tx);
                },
            ),
        );

    let panel = LazyView::new(&s.inspector)
        .idle(|| {
            col()
                .key("panel-idle")
                .w_full()
                .padding(16.0)
                .gap(8.0)
                .radius(10.0)
                .fill(card)
                .border(1.0, border)
                .child(
                    text("Inspector chunk is idle")
                        .font(TextStyle::new(15.0, 600.0))
                        .color(ink),
                )
                .child(
                    text("Press \"Open inspector\" to load the split boundary on demand. On web --split builds, setup() also queues idle prefetch.")
                        .font(TextStyle::new(13.0, 400.0))
                        .color(muted)
                        .wrap(),
                )
        })
        .loading(|| {
            col()
                .key("panel-placeholder")
                .w_full()
                .padding(16.0)
                .gap(10.0)
                .radius(10.0)
                .fill(card)
                .border(1.0, border)
                .child(
                    text("Loading inspector chunk…")
                        .font(TextStyle::new(15.0, 600.0))
                        .color(ink),
                )
                .child(el().w(240.0).h(12.0).radius(4.0).fill(border))
                .child(el().w(340.0).h(12.0).radius(4.0).fill(border.alpha(0.7)))
                .child(el().w(280.0).h(12.0).radius(4.0).fill(border.alpha(0.5)))
        })
        .failed(|err| {
            let hint = match err {
                LazyError::Load(SplitError::Stale { .. }) => {
                    "App updated since page load — reload the page to fetch matching chunks."
                }
                LazyError::TimedOut => "Chunk load timed out. Check your connection and retry.",
                LazyError::Load(_) => "Transient chunk load error. Press Retry to try again.",
            };
            col()
                .key("panel-failed")
                .w_full()
                .padding(16.0)
                .gap(10.0)
                .radius(10.0)
                .fill(card)
                .border(1.0, danger.alpha(0.6))
                .child(
                    text("Inspector failed to load")
                        .font(TextStyle::new(15.0, 600.0))
                        .color(danger),
                )
                .child(
                    text(format!("{err}"))
                        .font(TextStyle::new(13.0, 400.0).mono())
                        .color(ink)
                        .wrap(),
                )
                .child(
                    text(hint)
                        .font(TextStyle::new(13.0, 400.0))
                        .color(muted)
                        .wrap(),
                )
                .child(
                    row().gap(8.0).child(
                        action_button("retry-inspector", "Retry", accent, Color::WHITE).on_press(
                            |s: &mut State, tx: &mut Tx| {
                                s.inspector.retry(tx);
                            },
                        ),
                    ),
                )
        })
        .ready(|registry| {
            let mut body = col()
                .key("panel-ready")
                .w_full()
                .padding(16.0)
                .gap(10.0)
                .radius(10.0)
                .fill(card)
                .border(1.0, border)
                .child(
                    row()
                        .w_full()
                        .center_y()
                        .gap(8.0)
                        .child(
                            text(registry.title)
                                .font(TextStyle::new(15.0, 600.0))
                                .color(ink),
                        )
                        .child(el().grow(1.0))
                        .child(
                            text(format!("chunk: {}", registry.chunk))
                                .font(TextStyle::new(12.0, 500.0).mono())
                                .color(muted),
                        ),
                );
            for entry in &registry.entries {
                body = body.child(
                    col()
                        .w_full()
                        .padding(10.0)
                        .gap(4.0)
                        .radius(6.0)
                        .fill(bg)
                        .child(
                            text(entry.label)
                                .font(TextStyle::new(12.0, 600.0))
                                .color(muted),
                        )
                        .child(
                            text(entry.value)
                                .font(TextStyle::new(13.0, 400.0).mono())
                                .color(ink)
                                .wrap(),
                        ),
                );
            }
            body
        })
        .finish();

    col()
        .w_full()
        .h_full()
        .padding(20.0)
        .gap(16.0)
        .fill(bg)
        .child(header)
        .child(panel)
}

fn main() {
    let spec = AppSpec {
        setup: Some(setup),
        poll: Some(poll),
        scenes: &[
            ("placeholder", scene_placeholder),
            ("failed", scene_failed),
            ("ready", scene_ready),
        ],
        ..AppSpec::new("Split + Lazy Slot", (640.0, 380.0), State::new, view)
    };
    App::new(spec).run();
}