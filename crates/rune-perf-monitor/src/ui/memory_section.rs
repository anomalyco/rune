//! Column 3 (`Memory`) section shared by [`super::layout_full`]'s `BottomFull` and `RightFull`
//! decks: primary OS working-set header with leak-slope highlight, passive `El::shape_with_rev`
//! `MemorySpark` tray and domain-pure `Heap | Native` hatched composition bar, `2×2` vitals grid
//! (`Heap`, `Native`, `GPU` / `CPU atlas`, `Alloc`), and platform-aware `RSS`/`Peak` + `Rest`
//! footer.

mod rows;
mod shapes;

use rune::{Color, Direction, El, Side, TextStyle, col, el, row, text};

pub(crate) use self::rows::{
    ALLOC_TOOLTIP, build_memory_footer, format_heap_tooltip, format_memory_tooltip,
    format_native_tooltip, resolve_gfx_gauge,
};
pub(crate) use self::shapes::MemoryShapes;
#[cfg(test)]
pub(crate) use self::shapes::{QuantizedPrimaryMemory, hash_displayed_gauges};

use self::shapes::{QuantizedPrimaryMemory as QPrimaryMemory, hash_displayed_gauges as q_gauges};
use crate::Capture;
use crate::ui::dock::PerfLayout;
use crate::ui::format::{format_1_key, format_alloc_mean, format_alloc_mean_key, format_bytes_mb};
use crate::ui::sections::{HEADER_NOTE_GAP, header_left_cluster, metric_pair, section_header};
use crate::ui::snapshot::{
    PrimaryMemoryKind, ProcessStatus, is_heap_exceeding_primary, memory_breakdown, primary_memory,
};
use crate::ui::stage_section::quantize_half_px;
use crate::ui::theme::{PerfTheme, typo};
use crate::ui::waterfall::build_hatch_swatch_shape;
use crate::ui::{PanelViewCtx, chart_tray, h_rule};

#[cfg(test)]
thread_local! {
    static MEMORY_COL_BUILDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn memory_col_builds() -> u64 {
    MEMORY_COL_BUILDS.get()
}

/// UI frame allocation rate threshold above which the `Alloc` readout turns amber (`100 KB/f`).
pub(crate) const ALLOC_WARN_BYTES: f64 = 100.0 * 1024.0;

#[inline]
fn ltr(content: impl rune::IntoTextStr, font: TextStyle, color: Color) -> El {
    text(content)
        .font(font)
        .color(color)
        .nowrap()
        .dir(Direction::Ltr)
}

#[derive(Hash)]
struct MemoryColKey<'a> {
    theme: PerfTheme,
    layout: PerfLayout,
    observer_id: usize,
    col_w_half_px: u32,
    spark_h_half_px: u32,
    trailing_reserve_half_px: u32,
    proc_status: ProcessStatus,
    primary: Option<QPrimaryMemory>,
    climbing: bool,
    slope_present: bool,
    slope_key: u64,
    rest_drop: Option<i64>,
    renderer: rune::RendererKind,
    gauges_digest: u64,
    alloc_key: u64,
    alloc_warn: bool,
    export_busy: bool,
    frozen: bool,
    close_hint: Option<&'a str>,
}

pub(crate) fn render_memory_section<S: 'static>(
    ctx: &PanelViewCtx<'_, S>,
    layout: PerfLayout,
    col_w: f32,
    spark_h: f32,
    trailing_reserve: f32,
) -> El {
    let (key_prefix, mem_key, wait_key, mbody_key, spark_tray_key, vitals_key, mfoot_key) =
        if layout.is_right() {
            (
                "rf",
                "rf-memory",
                "rf-mbody-wait",
                "rf-mbody",
                "rf-mspark-tray",
                "rf-mvitals",
                "rf-mfoot",
            )
        } else {
            (
                "bf",
                "bf-memory",
                "bf-mbody-wait",
                "bf-mbody",
                "bf-mspark-tray",
                "bf-mvitals",
                "bf-mfoot",
            )
        };
    let theme = &ctx.theme;
    let w = &ctx.snapshot.window;
    let p = &ctx.snapshot.process;
    let pm = p
        .latest()
        .map(|s| primary_memory(s, cfg!(target_os = "windows")));
    let qpm = pm.as_ref().map(QPrimaryMemory::from_primary);
    let slope_mb = p.slope_mb_per_sec();
    let climbing = slope_mb.is_some_and(|s| s >= 0.25);
    let slope_present = slope_mb.is_some();
    let rest_drop = p.rest_drop_mb();
    let exact_spark_h = spark_h.round().max(36.0);
    let col_w_half_px = quantize_half_px(col_w);
    let spark_h_half_px = quantize_half_px(exact_spark_h);
    let trailing_reserve_half_px = quantize_half_px(trailing_reserve.max(0.0));
    let q_col_w = (col_w_half_px as f32) * 0.5;
    let q_trailing_reserve = (trailing_reserve_half_px as f32) * 0.5;
    let alloc_warn = w
        .mean_alloc_bytes
        .is_some_and(|b| b.is_finite() && b > ALLOC_WARN_BYTES);
    let alloc_key = format_alloc_mean_key(w.mean_alloc_bytes);
    let gauges_digest = q_gauges(ctx.attribution.gauges);
    let slope_key = format_1_key(slope_mb);

    if p.status == ProcessStatus::Available
        && let Some(m) = pm
    {
        let bd = memory_breakdown(&m);
        let trimmed = is_heap_exceeding_primary(&m);
        let bar_w_half_px = quantize_half_px((q_col_w - 24.0).max(2.0));
        let spark_w_half_px = quantize_half_px((q_col_w - 30.0).max(1.0));
        let spark_inner_h_half_px = quantize_half_px((exact_spark_h - 6.0).max(1.0));
        let mem_shapes = ctx.observer.memory_shapes(layout);
        mem_shapes.sync_spark(
            &ctx.snapshot,
            spark_w_half_px,
            spark_inner_h_half_px,
            *theme,
        );
        mem_shapes.sync_comp_bar(bd.map(|b| b.heap_frac), trimmed, bar_w_half_px, *theme);
    }

    let observer_id = ctx.observer.identity();
    let mem_ver = MemoryColKey {
        theme: *theme,
        layout,
        observer_id,
        col_w_half_px,
        spark_h_half_px,
        trailing_reserve_half_px,
        proc_status: p.status,
        primary: qpm,
        climbing,
        slope_present,
        slope_key,
        rest_drop,
        renderer: ctx.renderer_kind,
        gauges_digest,
        alloc_key,
        alloc_warn,
        export_busy: ctx.export_busy,
        frozen: w.capture == Capture::Frozen,
        close_hint: ctx.close_shortcut_hint,
    };

    rune::memo(mem_key, mem_ver, || {
        #[cfg(test)]
        MEMORY_COL_BUILDS.with(|c| c.set(c.get().wrapping_add(1)));

        let bd = pm.as_ref().and_then(memory_breakdown);

        // Header (25 pt): `Memory` (omitted when tight) + baseline-locked `{primary_mb} MB` +
        // conditional amber `+{slope:.1}/s` left; pixel-locked right dock reserve right.
        let show_title = q_trailing_reserve <= 0.0 || (q_col_w - q_trailing_reserve) >= 170.0;
        let primary_str = pm
            .map(|m| format_bytes_mb(m.bytes, false))
            .unwrap_or_else(|| "—".to_owned());
        let mut readout = row()
            .gap(HEADER_NOTE_GAP)
            .items_baseline()
            .shrink_by(0.0)
            .child(ltr(primary_str, typo::HEADER_VALUE, theme.text_chrome));
        if climbing && let Some(s) = slope_mb {
            readout = readout.child(ltr(
                format!("+{s:.1}/s"),
                typo::HEADER_NOTE_MED,
                theme.amber,
            ));
        }
        let mut hdr_left = header_left_cluster(
            [key_prefix, "-mhdr-l"].concat(),
            show_title.then_some("Memory"),
            Some(readout),
            theme,
        );
        if let Some(m) = pm {
            hdr_left = hdr_left
                .help(format_memory_tooltip(&m, slope_mb, rest_drop))
                .help_delay(0.0)
                .help_side(Side::Top);
        }
        let header = section_header(
            [key_prefix, "-mhdr"].concat(),
            hdr_left,
            None,
            q_trailing_reserve,
        );

        // Body: 54 pt clean MemorySpark tray + 6 pt domain-pure composition bar + 2×2 vitals grid.
        let body = if p.status != ProcessStatus::Available {
            let wait_ver = (
                p.status,
                ctx.renderer_kind,
                gauges_digest,
                alloc_key,
                alloc_warn,
                exact_spark_h as i32,
                *theme,
            );
            rune::memo(wait_key, wait_ver, || {
                let placeholder = if p.status == ProcessStatus::Unsupported {
                    "Process memory unavailable on web"
                } else {
                    "Waiting for memory sample"
                };
                let tray = chart_tray(
                    &[key_prefix, "-mplaceholder"].concat(),
                    theme,
                    5.0,
                    6.0,
                    col().w_full().h_full().center().child(ltr(
                        placeholder,
                        typo::MICRO,
                        theme.text_faint,
                    )),
                )
                .w_full()
                .h(exact_spark_h);
                let gfx = resolve_gfx_gauge(ctx.renderer_kind, ctx.attribution.gauges);
                let alloc_str = format_alloc_mean(w.mean_alloc_bytes);
                let row2 = render_vitals_row2(key_prefix, &gfx, &alloc_str, alloc_warn, theme);
                col()
                    .key(wait_key)
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .px(12.0)
                    .pt(3.0)
                    .pb(4.0)
                    .gap(6.0)
                    .child(tray)
                    .child(row2)
            })
        } else if let (Some(pm), Some(qpm)) = (pm, qpm) {
            let heap_u64 = pm.heap_bytes.and_then(|b| u64::try_from(b).ok());
            let trimmed = qpm.heap_trimmed;
            let spark_ver = (observer_id, qpm.kind, exact_spark_h as i32, *theme);
            let vitals_ver = (
                observer_id,
                qpm.kind,
                qpm.bytes_key,
                qpm.heap_key,
                qpm.heap_present,
                trimmed,
                qpm.breakdown,
                ctx.renderer_kind,
                gauges_digest,
                alloc_key,
                alloc_warn,
                *theme,
            );
            let mem_body_ver = (spark_ver, vitals_ver);
            rune::memo(mbody_key, mem_body_ver, || {
                let mem_shapes = ctx.observer.memory_shapes(layout);
                let spark = rune::memo(spark_tray_key, spark_ver, || {
                    let spark_help = match pm.kind {
                        PrimaryMemoryKind::PrivateWs => {
                            "Process memory history\nSolid: Private WS · Dashed: live heap"
                        }
                        PrimaryMemoryKind::Footprint => {
                            "Process memory history\nSolid: footprint · Dashed: peak & live heap"
                        }
                        PrimaryMemoryKind::Rss => {
                            "Process memory history\nSolid: RSS · Dashed: peak & live heap"
                        }
                    };
                    chart_tray(
                        spark_tray_key,
                        theme,
                        5.0,
                        3.0,
                        mem_shapes.spark_el([key_prefix, "-mspark"].concat()),
                    )
                    .w_full()
                    .h(exact_spark_h)
                    .help(spark_help)
                    .help_delay(0.0)
                    .help_side(Side::Top)
                });

                let vitals = rune::memo(vitals_key, vitals_ver, || {
                    let gfx = resolve_gfx_gauge(ctx.renderer_kind, ctx.attribution.gauges);
                    let comp_tip = match bd {
                        Some(b) => format!(
                            "{} breakdown\nHeap {} ({}%) · Native {} ({}%)\n{} ({}) tracked separately",
                            pm.label,
                            format_bytes_mb(Some(b.heap_bytes), false),
                            b.heap_pct,
                            format_bytes_mb(Some(b.non_heap_bytes), false),
                            b.overhead_pct,
                            gfx.label,
                            gfx.value,
                        ),
                        None if trimmed => {
                            "Process memory breakdown\nLive heap exceeds resident WS\n(pages trimmed or paged out)"
                                .to_owned()
                        }
                        None => format!(
                            "{} breakdown\n{} ({}) tracked separately",
                            pm.label, gfx.label, gfx.value
                        ),
                    };
                    let comp_bar = mem_shapes.comp_bar_el(
                        [key_prefix, "-msplit"].concat(),
                        theme.bg_base,
                        comp_tip,
                    );

                    let mut heap_val = format_bytes_mb(heap_u64, false);
                    if bd.is_none() && trimmed {
                        heap_val.push('*');
                    }
                    let native_bytes = bd.map(|b| b.non_heap_bytes);
                    let native_val = format_bytes_mb(native_bytes, false);
                    let heap_tip = format_heap_tooltip(&pm);
                    let native_tip = format_native_tooltip(&pm);

                    let surf2 = theme.surface_2();
                    let hatch = theme.hatch_stroke();
                    let heap_cell = row()
                        .key([key_prefix, "-v-heap"].concat())
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .items_center()
                        .justify_between()
                        .gap(4.0)
                        .help(heap_tip)
                        .help_delay(0.0)
                        .help_side(Side::Top)
                        .child(
                            row()
                                .gap(4.0)
                                .items_center()
                                .shrink_by(0.0)
                                .child(
                                    el().size(4.5, 4.5)
                                        .radius(1.0)
                                        .fill(theme.stage_peak())
                                        .shrink_by(0.0),
                                )
                                .child(ltr("Heap", typo::ROW_LABEL_NARROW, theme.text_muted)),
                        )
                        .child(ltr(heap_val, typo::ROW_VALUE_NARROW, theme.text_chrome));

                    let native_cell = row()
                        .key([key_prefix, "-v-native"].concat())
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .items_center()
                        .justify_between()
                        .gap(4.0)
                        .help(native_tip)
                        .help_delay(0.0)
                        .help_side(Side::Top)
                        .child(
                            row()
                                .gap(4.0)
                                .items_center()
                                .shrink_by(0.0)
                                .child(
                                    el().size(4.5, 4.5)
                                        .radius(1.0)
                                        .clip_rounded(1.0)
                                        .shrink_by(0.0)
                                        .shape(build_hatch_swatch_shape([4.5, 4.5], surf2, hatch)),
                                )
                                .child(ltr("Native", typo::ROW_LABEL_NARROW, theme.text_muted)),
                        )
                        .child(ltr(native_val, typo::ROW_VALUE_NARROW, theme.text_muted));

                    let row1 = row()
                        .key([key_prefix, "-v-r1"].concat())
                        .w_full()
                        .h(14.0)
                        .gap(12.0)
                        .items_center()
                        .shrink_by(0.0)
                        .child(heap_cell)
                        .child(native_cell);

                    let alloc_str = format_alloc_mean(w.mean_alloc_bytes);
                    let row2 = render_vitals_row2(key_prefix, &gfx, &alloc_str, alloc_warn, theme);

                    col()
                        .key(vitals_key)
                        .w_full()
                        .gap(5.0)
                        .shrink_by(0.0)
                        .child(comp_bar)
                        .child(
                            col()
                                .w_full()
                                .gap(3.0)
                                .shrink_by(0.0)
                                .child(row1)
                                .child(row2),
                        )
                });

                col()
                    .key(mbody_key)
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .px(12.0)
                    .pt(3.0)
                    .pb(4.0)
                    .gap(5.0)
                    .child(spark)
                    .child(vitals)
            })
        } else {
            col().key(mbody_key).w_full().grow(1.0).min_h(0.0)
        };

        // Footer (24 pt): platform-aware `RSS {rss}` (Windows) / `Peak {peak}` (macOS/Linux) left +
        // `Rest {delta}` (or `Commit`/`Anon` before first rest) right — full breakdown in tooltip.
        let foot_ver = (qpm, rest_drop, slope_present, slope_key, *theme);
        let footer = rune::memo(mfoot_key, foot_ver, || {
            let mut r = row()
                .key(mfoot_key)
                .w_full()
                .h(24.0)
                .px(12.0)
                .items_center()
                .justify_between()
                .gap(6.0)
                .shrink_by(0.0);
            if let Some(m) = pm {
                let f = build_memory_footer(&m, rest_drop);
                let tip = format_memory_tooltip(&m, slope_mb, rest_drop);
                let left = metric_pair(
                    [key_prefix, "-mf-l"].concat(),
                    f.left_label,
                    f.left_value,
                    theme.text_muted,
                    theme,
                )
                .help(tip.clone())
                .help_delay(0.0)
                .help_side(Side::Top);
                let right = metric_pair(
                    [key_prefix, "-mf-r"].concat(),
                    f.right_label,
                    f.right_value,
                    theme.text_muted,
                    theme,
                )
                .help(tip)
                .help_delay(0.0)
                .help_side(Side::Top);
                r = r.child(left).child(right);
            } else {
                r = r.child(ltr("—", typo::META, theme.text_faint));
            }
            r
        });

        col()
            .key(mem_key)
            .w_full()
            .h_full()
            .pt(3.0)
            .child(header)
            .child(body)
            .child(h_rule(&[key_prefix, "-mrule"].concat(), theme))
            .child(footer)
    })
}

fn render_vitals_row2(
    key_prefix: &str,
    gfx: &rows::GfxGaugeReadout,
    alloc_str: &str,
    alloc_warn: bool,
    theme: &PerfTheme,
) -> El {
    let gfx_cell = row()
        .key([key_prefix, "-v-gfx"].concat())
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .items_center()
        .justify_between()
        .gap(4.0)
        .help(gfx.tooltip.clone())
        .help_delay(0.0)
        .help_side(Side::Top)
        .child(ltr(gfx.label, typo::ROW_LABEL_NARROW, theme.text_muted))
        .child(ltr(
            gfx.value.clone(),
            typo::ROW_VALUE_NARROW,
            if gfx.has_value {
                theme.text_chrome
            } else {
                theme.text_faint
            },
        ));

    let alloc_cell = row()
        .key([key_prefix, "-v-alloc"].concat())
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .items_center()
        .justify_between()
        .gap(4.0)
        .help(ALLOC_TOOLTIP)
        .help_delay(0.0)
        .help_side(Side::Top)
        .child(ltr("Alloc", typo::ROW_LABEL_NARROW, theme.text_muted))
        .child(ltr(
            alloc_str.to_owned(),
            typo::ROW_VALUE_NARROW,
            if alloc_warn {
                theme.amber
            } else {
                theme.text_chrome
            },
        ));

    row()
        .key([key_prefix, "-v-r2"].concat())
        .w_full()
        .h(14.0)
        .gap(12.0)
        .items_center()
        .shrink_by(0.0)
        .child(gfx_cell)
        .child(alloc_cell)
}
