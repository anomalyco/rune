//! Opt-in native Rust GPU performance monitor UI (`feature = "ui"`).
//!
//! Renders passive GPU vector charts (`El::shape_with_rev` + `rune::Shape`) with zero JavaScript
//! or scripting-engine dependencies, zero persistent `.backdrop_blur()`, and strict one-way
//! layering (`app -> rune-perf-monitor -> rune`).
//!
//! When [`PerfPanelState`] is hidden or closed, no [`crate::SamplingLease`] is held,
//! [`rune::FrameGate`] stays disabled, zero redraw wakes are scheduled, and [`PerfPanel::view`]
//! returns an empty zero-size element without allocating chart closures.

mod charts;
mod dock;
mod donut;
mod export;
mod fast_paths;
mod format;
mod layout_full;
mod layout_tape;
mod lifecycle;
mod memory_section;
mod observer;
mod pace;
mod ring;
mod sections;
mod snapshot;
mod sparkline;
mod stage_section;
mod state;
mod theme;
mod waterfall;
mod widgets;

#[cfg(test)]
mod dock_tests;
#[cfg(test)]
mod fast_paths_tests;
#[cfg(test)]
mod memory_tests;
#[cfg(test)]
mod render_tests;
#[cfg(test)]
mod ui_tests;
#[cfg(test)]
mod waterfall_tests;

pub use charts::ChartOpts;
pub use charts::PerfChartKind;
pub use charts::STAGE_DEFS;
pub use charts::StageMode;
pub use charts::StageSlice;
pub use charts::build_live_shape;
pub use charts::build_shape;
pub use charts::compute_frame_ceil;
pub use dock::PerfLayout;
pub use donut::extract_stage_slices;
pub use export::DEFAULT_PANEL_TITLE;
pub use export::SUMMARY_SCHEMA_VERSION;
pub use export::format_summary_json;
pub use export::format_summary_text;
pub use fast_paths::format_remount_fast_path;
pub use fast_paths::format_remount_fast_path_help;
pub use fast_paths::format_upload_fast_path;
pub use fast_paths::format_upload_fast_path_help;
pub use format::capture_label;
pub use format::format_1;
pub use format::format_2;
pub use format::format_activity;
pub use format::format_alloc_mean;
pub use format::format_bin_range;
pub use format::format_bin_short;
pub use format::format_bytes_gauge;
pub use format::format_bytes_mb;
pub use format::format_cache_pct;
pub use format::format_rest_drop_mb;
pub use format::format_signed_rate;
pub use format::format_span_us;
pub use format::group_label;
pub use format::stage_pretty_label;
pub use format::stage_to_group_key;
pub use layout_full::BOTTOM_AUTO_TAPE_HEIGHT;
pub use layout_full::BOTTOM_FULL_HEIGHT;
pub use layout_full::BOTTOM_FULL_MAX_FRACTION;
pub use layout_full::BOTTOM_FULL_MIN_HEIGHT;
pub use layout_full::RIGHT_AUTO_TAPE_WIDTH;
pub use layout_full::RIGHT_FULL_MAX_WIDTH;
pub use layout_full::RIGHT_FULL_MIN_WIDTH;
pub use layout_full::bottom_full_height;
pub use layout_full::right_full_width;
pub use layout_tape::BOTTOM_TAPE_HEIGHT;
pub use layout_tape::RIGHT_TAPE_WIDTH;
pub use lifecycle::CaptureLease;
pub use lifecycle::ControlSync;
pub use lifecycle::IdleTimer;
pub use lifecycle::LifecycleCounters;
pub use lifecycle::PUBLISH_INTERVAL;
pub use lifecycle::PanelEffect;
pub use lifecycle::PanelEvent;
pub use lifecycle::PanelLifecycle;
pub use lifecycle::PublishedPhase;
pub use lifecycle::WARMUP_INTERVAL;
pub use lifecycle::step_lifecycle;
pub use observer::MEMORY_SAMPLE_INTERVAL;
pub use observer::PerfObserverHandle;
pub use observer::PerfProcessFeed;
pub use observer::WindowMonitorSnapshot;
pub use observer::launch_origin;
pub use ring::BASE_CEIL_MS;
pub use ring::CEIL_HOLD_DOWN;
pub use ring::CEIL_RUNGS;
pub use ring::CeilEvent;
pub use ring::CeilState;
pub use ring::DEFAULT_BUDGET_MS;
pub use ring::LiveBar;
pub use ring::LiveRing;
pub use ring::PLOT_CAPACITY;
pub use ring::PixelGrid;
pub use ring::base_ceil_for_budget;
pub use ring::ceil_rung_for_max;
pub use ring::push_collinear_pt;
pub use ring::sanitize_budget_ms;
pub use ring::step_ceil;
pub use snapshot::BinMetrics;
pub use snapshot::CacheMetrics;
pub use snapshot::FrameDetail;
pub use snapshot::FramePoint;
pub use snapshot::LatencyMetrics;
pub use snapshot::MemoryBreakdown;
pub use snapshot::MemoryPoint;
pub use snapshot::PanelSnapshot;
pub use snapshot::PrimaryMemory;
pub use snapshot::PrimaryMemoryKind;
pub use snapshot::ProcessMetrics;
pub use snapshot::ProcessStatus;
pub use snapshot::StageBreakdown;
pub use snapshot::VerdictKind;
pub use snapshot::WindowMetrics;
pub use snapshot::is_heap_exceeding_primary;
pub use snapshot::memory_breakdown;
pub use snapshot::primary_memory;
pub use snapshot::project_snapshot;
pub use snapshot::project_snapshot_with_origin;
pub use snapshot::project_window_metrics;
pub use snapshot::project_window_metrics_with_origin;
pub use state::PERF_WAKE_KEY;
pub use state::PanelPollOutcome;
pub use state::PerfPanelState;
pub use theme::CARD_CORNER_RADIUS;
pub use theme::PerfTheme;

use std::borrow::Cow;
use std::rc::Rc;

use rune::{Cx, El, Tx, el};

use crate::stages::stage_name_by_index;
use crate::{Control, FastPathsReport, HostSpanSummary, HostSpanTable};

/// Action intent returned to the host application when a user activates a control in [`PerfPanel`].
///
/// The panel performs no file I/O, clipboard writes, or slot switching on its own. Call
/// [`PerfPanelState::apply_action`] to handle built-in state intents, or intercept any variant to
/// coordinate custom window docking, save dialogs, and toasts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PerfAction {
    /// Switch to one of the four docked layouts.
    SetLayout(PerfLayout),
    /// Toggle between rolling-average and worst-spike stage attribution.
    SetStageMode(StageMode),
    /// Apply a capture control command (`Arm`, `Freeze`, `Resume`, `Clear`).
    Control(Control),
    /// Request copying a plain-text performance summary (see [`format_summary_text`]).
    CopySummary,
    /// Request exporting a structured trace (see [`format_summary_json`] / [`crate::CaptureExport`]).
    ExportTrace,
    /// Request hiding or closing the monitor for this window.
    Close,
}

/// Optional host-supplied sub-span timing row displayed in expanded layouts and summary exports.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PerfSpanEntry<'a> {
    pub name: &'a str,
    pub stage: Option<&'a str>,
    pub duration_us: u64,
    pub share_pct: Option<f32>,
}

impl<'a> PerfSpanEntry<'a> {
    /// Creates a span attribution entry with `name` and exclusive `duration_us`.
    #[inline]
    pub const fn new(name: &'a str, duration_us: u64) -> Self {
        Self {
            name,
            stage: None,
            duration_us,
            share_pct: None,
        }
    }

    /// Attaches the enclosing stage label (e.g. `"runtime"` or `"view"`).
    #[inline]
    pub const fn with_stage(mut self, stage: &'a str) -> Self {
        self.stage = Some(stage);
        self
    }

    /// Attaches an optional percentage share (`0.0..=100.0`).
    #[inline]
    pub const fn with_share_pct(mut self, pct: f32) -> Self {
        self.share_pct = Some(pct);
        self
    }

    /// Duration in milliseconds.
    #[inline]
    pub fn duration_ms(&self) -> f64 {
        (self.duration_us as f64) / 1_000.0
    }

    /// Converts a finalized [`HostSpanSummary`] using its allowlisted [`HostSpanTable`].
    pub fn from_host_summary(
        summary: &HostSpanSummary,
        table: &HostSpanTable,
    ) -> Vec<PerfSpanEntry<'static>> {
        let total = summary.total_measured_us();
        summary
            .entries()
            .iter()
            .filter_map(|entry| {
                let name = table.name_by_index(usize::from(entry.span_id))?;
                let stage = stage_name_by_index(usize::from(entry.stage_idx));
                let share =
                    (total > 0).then(|| (f64::from(entry.us) / (total as f64) * 100.0) as f32);
                Some(PerfSpanEntry {
                    name,
                    stage: Some(stage),
                    duration_us: u64::from(entry.us),
                    share_pct: share,
                })
            })
            .collect()
    }
}

/// Optional host-supplied memory byte gauge row displayed in expanded layouts and summary exports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PerfByteGauge<'a> {
    pub name: &'a str,
    pub bytes: u64,
    pub detail: Option<&'a str>,
}

impl<'a> PerfByteGauge<'a> {
    /// Creates a byte gauge entry with `name` and live `bytes`.
    #[inline]
    pub const fn new(name: &'a str, bytes: u64) -> Self {
        Self {
            name,
            bytes,
            detail: None,
        }
    }

    /// Attaches an optional tooltip detail string.
    #[inline]
    pub const fn with_detail(mut self, detail: &'a str) -> Self {
        self.detail = Some(detail);
        self
    }
}

/// Optional app-agnostic attribution slices passed into [`PerfPanel::attribution`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PerfAttribution<'a> {
    pub spans: &'a [PerfSpanEntry<'a>],
    pub gauges: &'a [PerfByteGauge<'a>],
}

impl PerfAttribution<'_> {
    /// Returns `true` when both `spans` and `gauges` are empty.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.spans.is_empty() && self.gauges.is_empty()
    }
}

/// Builder for mounting the native GPU performance monitor UI inside any Rune view function.
///
/// Renders zero nodes and allocates no chart or handler closures when `state` is hidden.
#[derive(Clone)]
pub struct PerfPanel<'a> {
    state: &'a PerfPanelState,
    title: &'a str,
    theme: Option<PerfTheme>,
    attribution: PerfAttribution<'a>,
    fast_paths: Option<Option<FastPathsReport>>,
    renderer_override: Option<rune::RendererKind>,
    display_hz_override: Option<f64>,
    export_enabled: bool,
    export_busy: bool,
    viewport: Option<[f32; 2]>,
    auto_compact: bool,
    close_shortcut_hint: Option<Cow<'a, str>>,
}

impl<'a> PerfPanel<'a> {
    /// Creates a panel view builder bound to `state` with default title `"Rune Performance"`.
    #[inline]
    pub const fn new(state: &'a PerfPanelState) -> Self {
        Self {
            state,
            title: DEFAULT_PANEL_TITLE,
            theme: None,
            attribution: PerfAttribution {
                spans: &[],
                gauges: &[],
            },
            fast_paths: None,
            renderer_override: None,
            display_hz_override: None,
            export_enabled: true,
            export_busy: false,
            viewport: None,
            auto_compact: true,
            close_shortcut_hint: None,
        }
    }

    /// Sets a custom accessible panel region label (defaults to [`DEFAULT_PANEL_TITLE`]).
    #[inline]
    pub fn title(mut self, title: &'a str) -> Self {
        self.title = if title.is_empty() {
            DEFAULT_PANEL_TITLE
        } else {
            title
        };
        self
    }

    /// Overrides the panel color theme (defaults to `PerfTheme::for_dark(cx.system_dark())`).
    #[inline]
    pub const fn theme(mut self, theme: PerfTheme) -> Self {
        self.theme = Some(theme);
        self
    }

    /// Supplies optional host span timings and memory byte gauges.
    #[inline]
    pub const fn attribution(mut self, attribution: PerfAttribution<'a>) -> Self {
        self.attribution = attribution;
        self
    }

    /// Overrides the fast-path counter aggregate (retained for API compatibility; fast-path
    /// counters remain in structured trace exports and public formatters).
    #[inline]
    pub const fn fast_paths(mut self, fast_paths: Option<FastPathsReport>) -> Self {
        self.fast_paths = Some(fast_paths);
        self
    }

    /// Overrides the active renderer chip (`GPU` / `CPU`); defaults to `cx.renderer_kind()`.
    #[inline]
    pub const fn renderer(mut self, renderer: rune::RendererKind) -> Self {
        self.renderer_override = Some(renderer);
        self
    }

    /// Overrides the display refresh rate (Hz) used for refresh-anchored display pace and vsync
    /// budget reference lines; defaults to live `FrameEncoded::refresh_hz` or `60 Hz`.
    #[inline]
    pub const fn display_hz(mut self, display_hz: f64) -> Self {
        self.display_hz_override = Some(display_hz);
        self
    }

    /// Shows or hides the trace export button (defaults to `true`).
    #[inline]
    pub const fn export_enabled(mut self, enabled: bool) -> Self {
        self.export_enabled = enabled;
        self
    }

    /// Marks trace export as in progress, disabling the export button until finished.
    #[inline]
    pub const fn export_busy(mut self, busy: bool) -> Self {
        self.export_busy = busy;
        self
    }

    /// Overrides the responsive layout reference viewport `(width, height)` in logical points.
    /// Defaults to `cx.window_size()`. Non-positive or non-finite components are treated as
    /// unspecified (keeping default `166 pt` [`PerfLayout::BottomFull`] height and disabling
    /// auto-compact collapse along that axis).
    #[inline]
    pub const fn viewport(mut self, width: f32, height: f32) -> Self {
        self.viewport = Some([width, height]);
        self
    }

    /// Enables or disables automatic compact-tape collapse in small viewports (defaults to
    /// `true`): collapses `BottomFull -> BottomTape` when available height `< 340 pt` and
    /// `RightFull -> RightTape` when `right_full_width(width) < 220 pt` without mutating
    /// [`PerfPanelState::layout`].
    #[inline]
    pub const fn auto_compact(mut self, enabled: bool) -> Self {
        self.auto_compact = enabled;
        self
    }

    /// Appends an optional keyboard shortcut hint to the close button tooltip
    /// (for example `"Ctrl+Shift+F3"` -> `"Hide performance monitor (Ctrl+Shift+F3)"`).
    /// Empty or whitespace-only hints are ignored.
    pub fn close_shortcut_hint(mut self, hint: impl Into<Cow<'a, str>>) -> Self {
        self.close_shortcut_hint = match hint.into() {
            // A borrowed hint re-borrows its trimmed slice: no copy even when it had padding.
            Cow::Borrowed(s) => Some(s.trim()).filter(|t| !t.is_empty()).map(Cow::Borrowed),
            Cow::Owned(s) => {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    None
                } else if trimmed.len() == s.len() {
                    Some(Cow::Owned(s))
                } else {
                    Some(Cow::Owned(trimmed.to_owned()))
                }
            }
        };
        self
    }

    /// Builds the [`El`] subtree for the current [`PerfLayout`], emitting [`PerfAction`] intents
    /// through `on_action`. Returns an empty `0 × 0` element while hidden.
    pub fn view<S: 'static>(
        self,
        cx: &Cx<S>,
        on_action: impl Fn(&mut S, PerfAction, &mut Tx) + 'static,
    ) -> El {
        if !self.state.is_visible() {
            return hidden_panel();
        }
        let window_size = cx.window_size();
        let theme = self
            .theme
            .unwrap_or_else(|| PerfTheme::for_dark(cx.system_dark()));
        let renderer_kind = self
            .renderer_override
            .unwrap_or_else(|| cx.renderer_kind());
        let action_sink = self.state.action_sink();
        action_sink.set(on_action);
        self.view_inner(window_size, theme, renderer_kind, action_sink)
    }

    #[inline(never)]
    fn view_inner(
        self,
        (win_w, win_h): (f32, f32),
        theme: PerfTheme,
        renderer_kind: rune::RendererKind,
        action_sink: state::ActionSink,
    ) -> El {
        let snapshot = self
            .state
            .snapshot()
            .unwrap_or_else(|| Rc::new(PanelSnapshot::default()));
        let [raw_w, raw_h] = self.viewport.unwrap_or([win_w, win_h]);
        let avail_w = (raw_w.is_finite() && raw_w > 0.0).then_some(raw_w);
        let avail_h = (raw_h.is_finite() && raw_h > 0.0).then_some(raw_h);
        let viewport = [
            avail_w.unwrap_or(240.0).max(240.0),
            avail_h.unwrap_or(200.0).max(200.0),
        ];
        let saved_layout = self.state.layout();
        let forced_compact = self.auto_compact
            && saved_layout.is_forced_compact(avail_w.unwrap_or(0.0), avail_h.unwrap_or(0.0));
        let effective_layout = if self.auto_compact {
            saved_layout.effective_for_viewport(avail_w.unwrap_or(0.0), avail_h.unwrap_or(0.0))
        } else {
            saved_layout
        };
        let _ = self.fast_paths;
        let live_bars = self.state.allows_live_bars();
        let observer = self.state.observer();
        let display_hz = self
            .display_hz_override
            .filter(|hz| hz.is_finite() && *hz > 0.0)
            .or_else(|| self.state.display_hz());
        let pace = pace::compute_display_pace(
            display_hz,
            snapshot.window.latency.count,
            snapshot.window.latency.p95,
        );
        let budget_ms = pace.vsync_ms as f32;
        let stage_mode = self.state.stage_mode();
        let published_spans = self.state.published_host_spans();
        let has_host_span_table = published_spans.is_some_and(|ps| ps.has_table);
        let (resolved_spans, host_spans_top_system): (
            &[PerfSpanEntry<'_>],
            Option<(&'static str, u32)>,
        ) = match (stage_mode, published_spans) {
            // Live monitor with registered host spans: Spike mode strictly uses the active spike
            // frame's exact sequence attribution without falling back to avg or recent spans.
            (StageMode::Spike, Some(ps)) => (&ps.spike_spans, ps.spike_top_system),
            (StageMode::Avg, Some(ps)) if !self.attribution.spans.is_empty() => {
                (self.attribution.spans, ps.avg_top_system)
            }
            (StageMode::Avg, Some(ps)) => (&ps.avg_spans, ps.avg_top_system),
            (_, None) => (self.attribution.spans, None),
        };
        let view_ctx = PanelViewCtx {
            title: self.title,
            theme,
            pub_rev: self.state.pub_rev(),
            snapshot,
            observer,
            budget_ms,
            live_bars,
            stage_mode,
            renderer_kind,
            pace,
            attribution: self.attribution,
            resolved_spans,
            host_spans_top_system,
            has_host_span_table,
            export_enabled: self.export_enabled,
            export_busy: self.export_busy,
            viewport,
            avail_height: avail_h,
            saved_layout,
            forced_compact,
            close_shortcut_hint: self.close_shortcut_hint.as_deref(),
            on_action: action_sink,
        };
        match effective_layout {
            PerfLayout::BottomTape => layout_tape::render_bottom_tape(&view_ctx),
            PerfLayout::BottomFull => layout_full::render_bottom_full(&view_ctx),
            PerfLayout::RightTape => layout_tape::render_right_tape(&view_ctx),
            PerfLayout::RightFull => layout_full::render_right_full(&view_ctx),
        }
    }
}

#[inline(never)]
fn hidden_panel() -> El {
    el().key("perf-panel-hidden").size(0.0, 0.0)
}

pub(crate) use widgets::{
    PanelViewCtx, bottom_dock_width, chart_el, chart_tray, export_icon_button, f32_canon_bits,
    f64_canon_bits, frame_footer_controls, freeze_icon_button, ghost_button, h_rule, hash_gauges,
    hash_spans, pinned_bottom_dock, pinned_right_dock, right_full_dock_width, sep_dot, v_rule,
    v_rule_h,
};
