//! Lazy `dashboard` feature chunk (`#[rune::split("dashboard")]`).
//!
//! All telemetry charts, range pickers, and incident rows in this module stay out of
//! `app_bg.wasm` until the user first opens the Dashboard tab.

#[cfg(not(feature = "split"))]
use rune::split::SplitError;
use rune::{Color, Cx, El, TextStyle, Tx, col, el, row, text};

use crate::shared::{
    SHARED_DESCRIPTORS, shared_badge_pill, shared_colors, shared_kv_table, shared_metric_strip,
    shared_section_card,
};
use crate::{PageModule, State};

const RANGES: &[(&str, &str, &str)] = &[
    ("1h", "99.98%", "14 ms"),
    ("24h", "99.95%", "19 ms"),
    ("7d", "99.91%", "22 ms"),
];

const REGIONS: &[&str] = &["global", "us-east", "eu-central", "ap-south"];

/// Loads the `dashboard` chunk on demand and returns its [`PageModule`] descriptor.
#[cfg(feature = "split")]
#[rune::split("dashboard")]
pub async fn load_dashboard() -> PageModule {
    build_module()
}

/// Fallback when compiled without `--features split`: dispatches through `rune::split::hook`.
#[cfg(not(feature = "split"))]
pub async fn load_dashboard() -> Result<PageModule, SplitError> {
    rune::split::hook::dispatch("dashboard", || async { build_module() }).await
}

#[inline(never)]
pub(crate) fn build_module() -> PageModule {
    PageModule {
        id: "dashboard",
        title: "Delivery Dashboard",
        summary: "Lazy chunk owning time-range selectors, region filters, and live chunk metrics.",
        render: render_dashboard,
    }
}

#[inline(never)]
fn range_button(idx: usize, key: &'static str, label: &'static str, selected: bool, dark: bool) -> El {
    let c = shared_colors(dark);
    let bg = if selected { c.accent } else { c.inset };
    let fg = if selected { Color::WHITE } else { c.ink };

    row()
        .key(key)
        .px(12.0)
        .h(28.0)
        .radius(6.0)
        .center_y()
        .fill(bg)
        .border(1.0, if selected { c.accent } else { c.border })
        .hover(Color::WHITE.alpha(0.08))
        .press(Color::BLACK.alpha(0.10))
        .role("button")
        .label(format!("Range {label}"))
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            st.range_idx = idx;
        })
        .child(text(label).font(TextStyle::new(12.5, 600.0).mono()).color(fg))
}

#[inline(never)]
fn render_dashboard(s: &State, cx: &mut Cx<State>) -> El {
    let dark = cx.system_dark();
    let c = shared_colors(dark);

    let (range_label, availability, p95_fetch) = RANGES[s.range_idx % RANGES.len()];
    let region = REGIONS[s.selected_region % REGIONS.len()];
    let mode_text = if s.filter_errors_only { "Errors only" } else { "All events" };

    let window_detail = format!("Window: {range_label}");
    let region_detail = format!("Region: {region}");
    let metrics = [
        ("Chunk hit rate", availability.to_owned(), window_detail.as_str()),
        ("p95 chunk fetch", p95_fetch.to_owned(), region_detail.as_str()),
        ("Stream filter", mode_text.to_owned(), SHARED_DESCRIPTORS[1].owner_hint),
    ];

    let toolbar = row()
        .w_full()
        .center_y()
        .gap(8.0)
        .child(range_button(0, "range-1h", "1h", s.range_idx == 0, dark))
        .child(range_button(1, "range-24h", "24h", s.range_idx == 1, dark))
        .child(range_button(2, "range-7d", "7d", s.range_idx == 2, dark))
        .child(el().grow(1.0))
        .child(
            row()
                .key("region-cycle")
                .px(10.0)
                .h(28.0)
                .radius(6.0)
                .center_y()
                .fill(c.inset)
                .border(1.0, c.border)
                .hover(Color::WHITE.alpha(0.06))
                .press(Color::BLACK.alpha(0.10))
                .role("button")
                .label(format!("Region: {region}"))
                .on_press(|st: &mut State, _tx: &mut Tx| {
                    st.selected_region = (st.selected_region + 1) % REGIONS.len();
                })
                .child(
                    text(format!("region: {region}"))
                        .font(TextStyle::new(12.0, 500.0).mono())
                        .color(c.ink),
                ),
        )
        .child(
            row()
                .key("toggle-errors-only")
                .px(10.0)
                .h(28.0)
                .radius(6.0)
                .center_y()
                .fill(if s.filter_errors_only { c.warn } else { c.inset })
                .border(1.0, if s.filter_errors_only { c.warn } else { c.border })
                .hover(Color::WHITE.alpha(0.06))
                .press(Color::BLACK.alpha(0.10))
                .role("button")
                .label(format!("Errors only: {}", if s.filter_errors_only { "On" } else { "Off" }))
                .on_press(|st: &mut State, _tx: &mut Tx| {
                    st.filter_errors_only = !st.filter_errors_only;
                })
                .child(
                    text(mode_text)
                        .font(TextStyle::new(12.0, 600.0))
                        .color(if s.filter_errors_only { Color::BLACK } else { c.ink }),
                ),
        );

    #[cfg(target_arch = "wasm32")]
    let interop_label = format!("{}/5 ok", crate::shared::probe_host_interop("dashboard"));
    #[cfg_attr(not(target_arch = "wasm32"), allow(unused_mut))]
    let mut kv_rows = if s.filter_errors_only {
        vec![
            ("Stale build mismatch", "0 retries (fail-fast)"),
            ("HTTP 503 transient", "2x exponential backoff"),
            (SHARED_DESCRIPTORS[2].id, SHARED_DESCRIPTORS[2].label),
        ]
    } else {
        vec![
            ("Boundary macro", "#[rune::split(\"dashboard\")]"),
            (SHARED_DESCRIPTORS[1].id, SHARED_DESCRIPTORS[1].label),
            (SHARED_DESCRIPTORS[3].id, SHARED_DESCRIPTORS[3].label),
            ("Primary chunk owner", "dashboard.<hash12>.wasm"),
        ]
    };

    #[cfg(target_arch = "wasm32")]
    kv_rows.push(("Host interop probe", interop_label.as_str()));


    let body = col()
        .w_full()
        .gap(12.0)
        .child(shared_metric_strip("dashboard-metrics", &metrics, dark))
        .child(toolbar)
        .child(shared_kv_table("dashboard-audit-kv", &kv_rows, dark));

    shared_section_card(
        "dashboard-card",
        "Delivery Dashboard",
        "Loaded lazily from the dashboard chunk; reuses shared.<hash12>.wasm primitives without bloating app_bg.wasm.",
        shared_badge_pill("chunk: dashboard", c.ok),
        body,
        dark,
    )
}