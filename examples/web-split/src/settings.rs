//! Lazy `settings` feature chunk (`#[rune::split("settings")]`).
//!
//! All widgets and interactive preference rows in this module stay out of `app_bg.wasm` until the
//! user first opens the Settings tab.

#[cfg(not(feature = "split"))]
use rune::split::SplitError;
use rune::{Color, Cx, El, TextStyle, Tx, col, el, row, text};

use crate::shared::{
    SHARED_DESCRIPTORS, shared_badge_pill, shared_colors, shared_kv_table, shared_metric_strip,
    shared_section_card,
};
use crate::{PageModule, State};

const RETENTION_STEPS: &[u32] = &[7, 30, 90, 365];

/// Loads the `settings` chunk on demand and returns its [`PageModule`] descriptor.
#[cfg(feature = "split")]
#[rune::split("settings")]
pub async fn load_settings() -> PageModule {
    build_module()
}

/// Fallback when compiled without `--features split`: dispatches through `rune::split::hook`.
#[cfg(not(feature = "split"))]
pub async fn load_settings() -> Result<PageModule, SplitError> {
    rune::split::hook::dispatch("settings", || async { build_module() }).await
}

#[inline(never)]
pub(crate) fn build_module() -> PageModule {
    PageModule {
        id: "settings",
        title: "Workspace Settings",
        summary: "Lazy chunk owning preference toggles, retention policies, and shared audit cards.",
        render: render_settings,
    }
}

/// Deliberate regression probe wired behind `--features planted-regression` so
/// `scripts/check-web-split.mjs` can prove it rejects leaked chunk code in `app_bg.wasm`.
#[cfg(feature = "planted-regression")]
#[inline(never)]
pub(crate) fn planted_shell_leak_probe(s: &State, cx: &mut Cx<State>) -> El {
    render_settings(s, cx)
}

#[inline(never)]
fn setting_toggle_row(
    key: &'static str,
    title: &'static str,
    detail: &'static str,
    enabled: bool,
    dark: bool,
    on_toggle: fn(&mut State, &mut Tx),
) -> El {
    let c = shared_colors(dark);
    let pill_bg = if enabled { c.accent } else { c.border };
    let state_label = if enabled { "On" } else { "Off" };

    row()
        .key(key)
        .w_full()
        .px(12.0)
        .py(10.0)
        .radius(8.0)
        .center_y()
        .gap(12.0)
        .fill(c.inset)
        .border(1.0, c.border)
        .hover(Color::WHITE.alpha(0.04))
        .press(Color::BLACK.alpha(0.08))
        .role("button")
        .label(format!("{title}: {state_label}"))
        .on_press(on_toggle)
        .child(
            col()
                .grow(1.0)
                .gap(2.0)
                .child(
                    text(title)
                        .font(TextStyle::new(13.5, 600.0))
                        .color(c.ink),
                )
                .child(
                    text(detail)
                        .font(TextStyle::new(12.0, 400.0))
                        .color(c.muted)
                        .wrap(),
                ),
        )
        .child(
            row()
                .px(10.0)
                .h(24.0)
                .radius(12.0)
                .center_y()
                .fill(pill_bg)
                .child(
                    text(state_label)
                        .font(TextStyle::new(11.5, 600.0).mono())
                        .color(Color::WHITE),
                ),
        )
}

#[inline(never)]
fn render_settings(s: &State, cx: &mut Cx<State>) -> El {
    let dark = cx.system_dark();
    let c = shared_colors(dark);

    let active_toggles = usize::from(s.telemetry_enabled)
        + usize::from(s.compact_density)
        + usize::from(s.auto_prefetch);
    let metrics = [
        ("Active policies", format!("{active_toggles}/3"), "Live toggle state"),
        ("Retention window", format!("{}d", s.retention_days), "Audit log horizon"),
        (
            "Shared helpers",
            format!("{}", SHARED_DESCRIPTORS.len()),
            SHARED_DESCRIPTORS[0].owner_hint,
        ),
    ];

    let controls = col()
        .w_full()
        .gap(8.0)
        .child(setting_toggle_row(
            "toggle-telemetry",
            "Chunk timing telemetry",
            "Record fetch, compile, and table-patch timings per split boundary.",
            s.telemetry_enabled,
            dark,
            |st: &mut State, _tx: &mut Tx| {
                st.telemetry_enabled = !st.telemetry_enabled;
            },
        ))
        .child(setting_toggle_row(
            "toggle-compact",
            "Compact inspector density",
            "Tighten card padding when inspecting chunk manifests on narrow viewports.",
            s.compact_density,
            dark,
            |st: &mut State, _tx: &mut Tx| {
                st.compact_density = !st.compact_density;
            },
        ))
        .child(setting_toggle_row(
            "toggle-prefetch",
            "Idle chunk prefetch",
            "Warm unvisited feature chunks during browser requestIdleCallback slices.",
            s.auto_prefetch,
            dark,
            |st: &mut State, _tx: &mut Tx| {
                st.auto_prefetch = !st.auto_prefetch;
            },
        ))
        .child(
            row()
                .key("retention-cycle")
                .w_full()
                .px(12.0)
                .py(10.0)
                .radius(8.0)
                .center_y()
                .gap(12.0)
                .fill(c.inset)
                .border(1.0, c.border)
                .hover(Color::WHITE.alpha(0.04))
                .press(Color::BLACK.alpha(0.08))
                .role("button")
                .label(format!("Cycle retention window: {} days", s.retention_days))
                .on_press(|st: &mut State, _tx: &mut Tx| {
                    let pos = RETENTION_STEPS
                        .iter()
                        .position(|&d| d == st.retention_days)
                        .unwrap_or(0);
                    st.retention_days = RETENTION_STEPS[(pos + 1) % RETENTION_STEPS.len()];
                })
                .child(
                    text("Diagnostic retention horizon")
                        .font(TextStyle::new(13.5, 600.0))
                        .color(c.ink),
                )
                .child(el().grow(1.0))
                .child(shared_badge_pill(
                    &format!("{} days", s.retention_days),
                    c.ok,
                )),
        );

    #[cfg(target_arch = "wasm32")]
    let interop_label = format!("{}/5 ok", crate::shared::probe_host_interop("settings"));
    #[cfg(target_arch = "wasm32")]
    let kv_rows = [
        ("Boundary macro", "#[rune::split(\"settings\")]"),
        (SHARED_DESCRIPTORS[0].id, SHARED_DESCRIPTORS[0].label),
        (SHARED_DESCRIPTORS[2].id, SHARED_DESCRIPTORS[2].label),
        ("Primary chunk owner", "settings.<hash12>.wasm"),
        ("Host interop probe", interop_label.as_str()),
    ];
    #[cfg(not(target_arch = "wasm32"))]
    let kv_rows = [
        ("Boundary macro", "#[rune::split(\"settings\")]"),
        (SHARED_DESCRIPTORS[0].id, SHARED_DESCRIPTORS[0].label),
        (SHARED_DESCRIPTORS[2].id, SHARED_DESCRIPTORS[2].label),
        ("Primary chunk owner", "settings.<hash12>.wasm"),
    ];

    let body = col()
        .w_full()
        .gap(12.0)
        .child(shared_metric_strip("settings-metrics", &metrics, dark))
        .child(controls)
        .child(shared_kv_table("settings-audit-kv", &kv_rows, dark));

    shared_section_card(
        "settings-card",
        "Workspace Settings",
        "Loaded lazily from the settings chunk; shares card, metric, badge, and table primitives via shared.<hash12>.wasm.",
        shared_badge_pill("chunk: settings", c.accent),
        body,
        dark,
    )
}