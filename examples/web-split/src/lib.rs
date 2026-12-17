// Unconditional crate-wide deny (never skipped on wasm32): rejects all handwritten `unsafe`
// while permitting `#[rune::split]`'s macro-generated `#[allow(unsafe_code)]` FFI shim.
#![deny(unsafe_code)]

//! Real-world WebAssembly code-splitting example (`examples/web-split`).
//!
//! Keeps the initial `app_bg.wasm` shell minimal (Overview tab + tab bar + `LazyView` placeholders
//! and error recovery) while loading `settings` and `dashboard` chunks on demand via
//! `#[rune::split]` and extracting their shared UI primitives once into `shared.<hash12>.wasm`.

mod dashboard;
mod settings;
mod shared;

use rune::lazy::{LazyError, LazyOptions, LazySlot, LazyView};
use rune::split::{DEFAULT_SPLIT_SLOT_OPTIONS, SplitError, SplitSlot, slot};
use rune::{App, AppSpec, Color, Cx, El, TextStyle, Tx, Waker, col, el, oklch, row, text};

/// Active navigation tab in the shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Overview,
    Settings,
    Dashboard,
}

/// App-owned module descriptor returned across each lazy `#[rune::split]` boundary.
#[derive(Clone, Copy)]
pub struct PageModule {
    pub id: &'static str,
    pub title: &'static str,
    pub summary: &'static str,
    pub render: fn(&State, &mut Cx<State>) -> El,
}

/// Root shell state shared across Overview and lazily loaded feature chunks.
pub struct State {
    pub tab: Tab,
    pub telemetry_enabled: bool,
    pub compact_density: bool,
    pub auto_prefetch: bool,
    pub retention_days: u32,
    pub range_idx: usize,
    pub filter_errors_only: bool,
    pub selected_region: usize,
    pub settings: SplitSlot<PageModule>,
    pub dashboard: SplitSlot<PageModule>,
}

impl State {
    pub fn new() -> Self {
        Self {
            tab: Tab::Overview,
            telemetry_enabled: true,
            compact_density: false,
            auto_prefetch: true,
            retention_days: 30,
            range_idx: 0,
            filter_errors_only: false,
            selected_region: 0,
            settings: slot(settings::load_settings),
            dashboard: slot(dashboard::load_dashboard),
        }
    }
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

fn setup(s: &mut State, waker: Waker) {
    s.settings.set_waker(waker.clone());
    s.dashboard.set_waker(waker);
}

fn poll(s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    let settings_changed = s.settings.poll(tx);
    let dashboard_changed = s.dashboard.poll(tx);
    settings_changed || dashboard_changed
}

fn scene_overview(s: &mut State) {
    s.tab = Tab::Overview;
}

fn scene_loading(s: &mut State) {
    s.tab = Tab::Settings;
    let inner: &mut LazySlot<PageModule, SplitError> = &mut s.settings;
    drop(inner.load(0.0));
}

fn scene_failed(s: &mut State) {
    s.tab = Tab::Settings;
    let inner: &mut LazySlot<PageModule, SplitError> = &mut s.settings;
    inner.set_options(LazyOptions::new().with_max_retries(0));
    if let Some(attempt) = inner.load(0.0).started_attempt() {
        drop(inner.fail(attempt, SplitError::Fetch(503), 0.0));
    }
    inner.set_options(DEFAULT_SPLIT_SLOT_OPTIONS);
}

#[cfg(not(target_arch = "wasm32"))]
fn scene_settings(s: &mut State) {
    s.tab = Tab::Settings;
    let inner: &mut LazySlot<PageModule, SplitError> = &mut s.settings;
    if let Some(attempt) = inner.load(0.0).started_attempt() {
        drop(inner.resolve(attempt, settings::build_module()));
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn scene_dashboard(s: &mut State) {
    s.tab = Tab::Dashboard;
    let inner: &mut LazySlot<PageModule, SplitError> = &mut s.dashboard;
    if let Some(attempt) = inner.load(0.0).started_attempt() {
        drop(inner.resolve(attempt, dashboard::build_module()));
    }
}

struct ShellColors { bg: Color, card: Color, ink: Color, muted: Color, border: Color, accent: Color, danger: Color }

fn shell_colors(dark: bool) -> ShellColors {
    if dark {
        ShellColors {
            bg: oklch(0.15, 0.01, 260.0), card: oklch(0.21, 0.01, 260.0), ink: oklch(0.95, 0.0, 0.0),
            muted: oklch(0.70, 0.01, 260.0), border: oklch(0.32, 0.01, 260.0),
            accent: oklch(0.60, 0.16, 255.0), danger: oklch(0.64, 0.19, 25.0),
        }
    } else {
        ShellColors {
            bg: oklch(0.97, 0.005, 260.0), card: oklch(1.0, 0.0, 0.0), ink: oklch(0.20, 0.01, 260.0),
            muted: oklch(0.46, 0.01, 260.0), border: oklch(0.86, 0.01, 260.0),
            accent: oklch(0.52, 0.17, 255.0), danger: oklch(0.55, 0.20, 25.0),
        }
    }
}

fn tab_button(
    key: &'static str,
    label: &'static str,
    active: bool,
    c: &ShellColors,
    on_press: fn(&mut State, &mut Tx),
) -> El {
    row()
        .key(key).px(14.0).h(32.0).radius(8.0).center_y()
        .fill(if active { c.accent } else { c.card })
        .border(1.0, if active { c.accent } else { c.border })
        .hover(Color::WHITE.alpha(0.08)).press(Color::BLACK.alpha(0.10))
        .role("button").label(label).on_press(on_press)
        .child(text(label).font(TextStyle::new(13.0, 600.0)).color(if active { Color::WHITE } else { c.ink }))
}

fn placeholder_card(key: &'static str, title: &'static str, c: &ShellColors) -> El {
    col()
        .key(key).w_full().padding(16.0).gap(10.0).radius(12.0).fill(c.card).border(1.0, c.border)
        .child(text(title).font(TextStyle::new(15.0, 600.0)).color(c.ink))
        .child(el().w(240.0).h(12.0).radius(4.0).fill(c.border))
        .child(el().w(360.0).h(12.0).radius(4.0).fill(c.border.alpha(0.7)))
        .child(el().w(280.0).h(12.0).radius(4.0).fill(c.border.alpha(0.45)))
}

fn failed_card(
    panel_key: &'static str,
    retry_key: &'static str,
    feature_name: &'static str,
    err: &LazyError<SplitError>,
    c: &ShellColors,
    on_retry: fn(&mut State, &mut Tx),
) -> El {
    let hint = match err {
        LazyError::Load(SplitError::Stale { .. }) => {
            "App updated since page load — reload the page to fetch matching chunks."
        }
        LazyError::TimedOut => "Chunk load timed out. Check your connection and retry.",
        LazyError::Load(_) => "Transient chunk load error. Press Retry to try again.",
    };
    let retry_btn = row()
        .key(retry_key).px(12.0).h(30.0).radius(6.0).center_y().fill(c.accent)
        .hover(Color::WHITE.alpha(0.10)).press(Color::BLACK.alpha(0.12))
        .role("button").label("Retry").on_press(on_retry)
        .child(text("Retry").font(TextStyle::new(13.0, 600.0)).color(Color::WHITE));
    col()
        .key(panel_key).w_full().padding(16.0).gap(10.0).radius(12.0)
        .fill(c.card).border(1.0, c.danger.alpha(0.65))
        .child(text(format!("{feature_name} failed to load")).font(TextStyle::new(15.0, 600.0)).color(c.danger))
        .child(text(format!("{err}")).font(TextStyle::new(12.5, 400.0).mono()).color(c.ink).wrap())
        .child(text(hint).font(TextStyle::new(12.5, 400.0)).color(c.muted).wrap())
        .child(row().child(retry_btn))
}

fn overview_card(c: &ShellColors) -> El {
    col()
        .key("overview-panel").w_full().padding(16.0).gap(10.0).radius(12.0)
        .fill(c.card).border(1.0, c.border)
        .child(text("Web Split Shell").font(TextStyle::new(16.0, 600.0)).color(c.ink))
        .child(
            text("This initial shell owns only the Overview tab and tab bar. Opening Settings or Dashboard fetches its feature chunk and shared.<hash12>.wasm on demand.")
                .font(TextStyle::new(13.0, 400.0)).color(c.muted).wrap(),
        )
}

fn view(s: &State, cx: &mut Cx<State>) -> El {
    #[cfg(feature = "planted-regression")]
    if core::hint::black_box(false) {
        let leak: fn(&State, &mut Cx<State>) -> El =
            core::hint::black_box(settings::planted_shell_leak_probe);
        return leak(s, cx);
    }

    let c = shell_colors(cx.system_dark());
    let tabs = row()
        .key("tab-bar").w_full().center_y().gap(8.0)
        .child(tab_button("tab-overview", "Overview", s.tab == Tab::Overview, &c, |st, _tx| {
            st.tab = Tab::Overview;
        }))
        .child(tab_button("tab-settings", "Settings", s.tab == Tab::Settings, &c, |st, tx| {
            st.tab = Tab::Settings;
            st.settings.load(tx);
        }))
        .child(tab_button("tab-dashboard", "Dashboard", s.tab == Tab::Dashboard, &c, |st, tx| {
            st.tab = Tab::Dashboard;
            st.dashboard.load(tx);
        }));

    let body = match s.tab {
        Tab::Overview => overview_card(&c),
        Tab::Settings => LazyView::new(&s.settings)
            .region("settings-panel", "Settings")
            .announce_failed(|err| format!("Settings failed to load: {err}"))
            .placeholder(|| placeholder_card("placeholder-settings", "Loading Settings chunk…", &c))
            .failed(|err| failed_card("failed-settings", "retry-settings", "Settings", err, &c, |st, tx| {
                st.settings.retry(tx);
            }))
            .ready(|m| (m.render)(s, cx))
            .finish(),
        Tab::Dashboard => LazyView::new(&s.dashboard)
            .region("dashboard-panel", "Dashboard")
            .announce_failed(|err| format!("Dashboard failed to load: {err}"))
            .placeholder(|| placeholder_card("placeholder-dashboard", "Loading Dashboard chunk…", &c))
            .failed(|err| failed_card("failed-dashboard", "retry-dashboard", "Dashboard", err, &c, |st, tx| {
                st.dashboard.retry(tx);
            }))
            .ready(|m| (m.render)(s, cx))
            .finish(),
    };

    col().key("web-split-root").w_full().h_full().padding(20.0).gap(16.0).fill(c.bg).child(tabs).child(body)
}

/// Builds the configured `web-split` [`App`] for desktop, web, or headless testing.
pub fn app() -> App<State> {
    #[cfg(not(target_arch = "wasm32"))]
    let scenes: &[(&str, fn(&mut State))] = &[
        ("overview", scene_overview),
        ("loading", scene_loading),
        ("failed", scene_failed),
        ("settings", scene_settings),
        ("dashboard", scene_dashboard),
    ];
    #[cfg(target_arch = "wasm32")]
    let scenes: &[(&str, fn(&mut State))] = &[
        ("overview", scene_overview),
        ("loading", scene_loading),
        ("failed", scene_failed),
    ];
    App::new(AppSpec {
        setup: Some(setup),
        poll: Some(poll),
        scenes,
        ..AppSpec::new("Rune Web Split", (760.0, 520.0), State::new, view)
    })
}

/// Starts the `web-split` app on native desktop/headless or `wasm32`.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen::prelude::wasm_bindgen(start))]
pub fn start() {
    app().run();
}