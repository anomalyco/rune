//! Column 3 (`Memory`) section shared by [`super::layout_full`]'s `BottomFull` and `RightFull`
//! decks: primary OS working-set header with leak-slope highlight, clean `MemorySpark` tray,
//! domain-pure `Heap | Native` hatched composition bar, `2×2` vitals grid (`Heap`, `Native`,
//! `GPU` / `CPU atlas`, `Alloc`), and platform-aware `RSS`/`Peak` + `Rest` footer.

mod rows;

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use rune::{Color, Direction, El, Shape, Side, TextStyle, col, el, row, text};

pub(crate) use self::rows::{build_memory_footer, format_memory_tooltip, resolve_gfx_gauge};

use crate::Capture;
use crate::ui::charts::{ChartOpts, PerfChartKind};
use crate::ui::dock::PerfLayout;
use crate::ui::format::{
    format_1_key, format_alloc_mean, format_alloc_mean_key, format_bytes_mb, format_bytes_mb_key,
};
use crate::ui::snapshot::{
    MemoryPoint, PrimaryMemory, PrimaryMemoryKind, ProcessStatus, is_heap_exceeding_primary,
    memory_breakdown, primary_memory,
};
use crate::ui::theme::{PerfTheme, typo};
use crate::ui::waterfall::{build_hatch_swatch_shape, push_hatch_rect};
use crate::ui::{
    PanelViewCtx, chart_el, chart_tray, f32_canon_bits, f64_canon_bits, h_rule, hash_gauges,
};

#[cfg(test)]
thread_local! {
    static MEMORY_COL_BUILDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn memory_col_builds() -> u64 {
    MEMORY_COL_BUILDS.get()
}

fn hash_memory_samples(samples: &[MemoryPoint]) -> u64 {
    let mut h = DefaultHasher::new();
    samples.len().hash(&mut h);
    for s in samples {
        let at_bits = if s.at_ms.is_finite() {
            f64_canon_bits(s.at_ms)
        } else {
            u64::MAX
        };
        (
            at_bits,
            s.footprint_bytes,
            s.footprint_peak_bytes,
            s.resident_bytes,
            s.resident_peak_bytes,
            s.anonymous_resident_bytes,
            s.heap_live_bytes,
        )
            .hash(&mut h);
    }
    h.finish()
}

#[derive(Hash)]
struct MemoryColKey<'a> {
    theme: PerfTheme,
    layout: PerfLayout,
    observer_id: usize,
    col_w_bits: u32,
    spark_h_bits: u32,
    trailing_reserve_bits: u32,
    proc_rev: u64,
    proc_status: ProcessStatus,
    sample_count: usize,
    static_samples_digest: u64,
    latest_spark: Option<(
        u64,
        Option<u64>,
        Option<u64>,
        Option<u64>,
        Option<u64>,
        Option<u64>,
        Option<i64>,
    )>,
    primary: Option<PrimaryMemory>,
    climbing: bool,
    slope_present: bool,
    slope_key: u64,
    rest_drop: Option<i64>,
    rest_reclaim_at_bits: Option<u64>,
    renderer: rune::RendererKind,
    gauges_digest: u64,
    alloc_key: u64,
    alloc_warn: bool,
    export_busy: bool,
    frozen: bool,
    close_hint: Option<&'a str>,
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

/// Draws the domain-pure `6 pt` OS memory composition bar (`[■ Heap | ▨ Native 45° hatch]`).
fn build_composition_bar_shape(
    size: [f32; 2],
    heap_frac: Option<f32>,
    trimmed_heap: bool,
    theme: &PerfTheme,
) -> Shape {
    let [w, h] = size;
    if !(w.is_finite() && h.is_finite() && w >= 2.0 && h >= 1.0) {
        return Shape::new();
    }
    let gap = 1.5f32;
    let peak = theme.stage_peak();
    let surf2 = theme.surface_2();
    let hatch = theme.hatch_stroke();
    match heap_frac.filter(|f| f.is_finite()) {
        Some(frac) => {
            let f = frac.clamp(0.0, 1.0);
            if f <= 0.01 {
                return push_hatch_rect(Shape::new(), [0.0, 0.0, w, h], 1.5, surf2, hatch, 4.2);
            }
            if f >= 0.99 {
                return Shape::new().rounded_rect([0.0, 0.0, w, h], 1.5, peak);
            }
            let avail = (w - gap).max(2.0);
            let heap_w = (avail * f).clamp(3.0, (avail - 3.0).max(3.0));
            let native_x = (heap_w + gap).min(w);
            let native_w = (w - native_x).max(0.0);
            let s = Shape::new().rounded_rect([0.0, 0.0, heap_w, h], 1.5, peak);
            if native_w > 0.5 {
                push_hatch_rect(s, [native_x, 0.0, native_w, h], 1.5, surf2, hatch, 4.2)
            } else {
                s
            }
        }
        None if trimmed_heap => Shape::new().rounded_rect([0.0, 0.0, w, h], 1.5, peak),
        _ => push_hatch_rect(Shape::new(), [0.0, 0.0, w, h], 1.5, surf2, hatch, 4.2),
    }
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
    let slope_mb = p.slope_mb_per_sec();
    let climbing = slope_mb.is_some_and(|s| s >= 0.25);
    let rest_drop = p.rest_drop_mb();
    let exact_spark_h = spark_h.round().max(36.0);
    let alloc_warn = w
        .mean_alloc_bytes
        .is_some_and(|b| b.is_finite() && b > ALLOC_WARN_BYTES);
    let alloc_key = format_alloc_mean_key(w.mean_alloc_bytes);
    let gauges_digest = hash_gauges(ctx.attribution.gauges);
    let latest_spark = p.latest().map(|s| {
        let at_bits = if s.at_ms.is_finite() {
            f64_canon_bits(s.at_ms)
        } else {
            u64::MAX
        };
        (
            at_bits,
            s.footprint_bytes,
            s.footprint_peak_bytes,
            s.resident_bytes,
            s.resident_peak_bytes,
            s.anonymous_resident_bytes,
            s.heap_live_bytes,
        )
    });
    let static_samples_digest = if ctx.live_bars {
        0
    } else {
        hash_memory_samples(&p.samples)
    };
    let rest_reclaim_at_bits = p
        .last_rest_reclaim_at_ms
        .filter(|v| v.is_finite())
        .map(f64_canon_bits);
    let slope_key = format_1_key(slope_mb);

    let observer_id = ctx.observer.identity();
    let mem_ver = MemoryColKey {
        theme: *theme,
        layout,
        observer_id,
        col_w_bits: f32_canon_bits(col_w),
        spark_h_bits: f32_canon_bits(exact_spark_h),
        trailing_reserve_bits: f32_canon_bits(trailing_reserve.max(0.0)),
        proc_rev: p.revision,
        proc_status: p.status,
        sample_count: p.samples.len(),
        static_samples_digest,
        latest_spark,
        primary: pm,
        climbing,
        slope_present: slope_mb.is_some(),
        slope_key,
        rest_drop,
        rest_reclaim_at_bits,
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

        // Header (25 pt): `Memory` (omitted when tight) + `{primary_mb} MB` + conditional amber
        // `+{slope:.1}/s` left; pixel-locked right dock reserve right.
        let show_title = trailing_reserve <= 0.0 || (col_w - trailing_reserve) >= 170.0;
        let primary_str = pm
            .map(|m| format_bytes_mb(m.bytes, false))
            .unwrap_or_else(|| "—".to_owned());
        let mut hdr_left = row()
            .key([key_prefix, "-mhdr-l"].concat())
            .gap(6.0)
            .items_center()
            .shrink()
            .min_w(0.0)
            .clip_soft(0.0);
        if show_title {
            hdr_left = hdr_left.child(ltr("Memory", typo::SECTION_TITLE, theme.text_muted));
        }
        hdr_left = hdr_left.child(ltr(primary_str, typo::PACE_NUM, theme.text_chrome));
        if climbing && let Some(s) = slope_mb {
            hdr_left = hdr_left.child(ltr(format!("+{s:.1}/s"), typo::MICRO_MED, theme.amber));
        }
        if let Some(m) = pm {
            hdr_left = hdr_left
                .help(format_memory_tooltip(&m, slope_mb, rest_drop))
                .help_delay(0.0)
                .help_side(Side::Top);
        }

        let mut header = row()
            .key([key_prefix, "-mhdr"].concat())
            .w_full()
            .h(25.0)
            .px(12.0)
            .items_center()
            .justify_between()
            .gap(6.0)
            .shrink_by(0.0)
            .child(hdr_left);
        if trailing_reserve > 0.0 {
            header = header.child(el().size(trailing_reserve, 1.0).shrink_by(0.0));
        }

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
        } else if let Some(pm) = pm {
            let heap_u64 = pm.heap_bytes.and_then(|b| u64::try_from(b).ok());
            let trimmed = is_heap_exceeding_primary(&pm);
            let spark_ver = (
                observer_id,
                static_samples_digest,
                p.revision,
                p.samples.len(),
                latest_spark,
                rest_reclaim_at_bits,
                climbing,
                pm.kind,
                exact_spark_h as i32,
                *theme,
            );
            let vitals_ver = (
                pm.kind,
                format_bytes_mb_key(pm.bytes),
                format_bytes_mb_key(heap_u64),
                trimmed,
                bd.map(|b| {
                    (
                        b.heap_pct,
                        b.overhead_pct,
                        format_bytes_mb_key(Some(b.non_heap_bytes)),
                        f32_canon_bits(b.heap_frac.clamp(0.0, 1.0)),
                    )
                }),
                ctx.renderer_kind,
                gauges_digest,
                alloc_key,
                alloc_warn,
                *theme,
            );
            let mem_body_ver = (spark_ver, vitals_ver);
            rune::memo(mbody_key, mem_body_ver, || {
                let spark = rune::memo(spark_tray_key, spark_ver, || {
                    let spark_help = match pm.kind {
                        PrimaryMemoryKind::PrivateWs => {
                            "Private WS (solid) and counted live heap (dashed)"
                        }
                        PrimaryMemoryKind::Footprint => {
                            "Physical footprint (solid), peak (dashed), and live heap (dashed)"
                        }
                        PrimaryMemoryKind::Rss => {
                            "Resident working set (solid), peak (dashed), and live heap (dashed)"
                        }
                    };
                    chart_tray(
                        spark_tray_key,
                        theme,
                        5.0,
                        3.0,
                        chart_el(
                            &[key_prefix, "-mspark"].concat(),
                            ctx,
                            PerfChartKind::MemorySpark,
                            ChartOpts::default(),
                        ),
                    )
                    .w_full()
                    .h(exact_spark_h)
                    .help(spark_help)
                    .help_delay(0.0)
                    .help_side(Side::Top)
                });

                let vitals = rune::memo(vitals_key, vitals_ver, || {
                    let gfx = resolve_gfx_gauge(ctx.renderer_kind, ctx.attribution.gauges);
                    let heap_frac = bd.map(|b| b.heap_frac);
                    let comp_theme = *theme;
                    let comp_tip = match bd {
                        Some(b) => format!(
                            "{} composition (domain-pure) · Heap {} ({}%) · Native {} ({}%) · {} ({}) reported separately",
                            pm.label,
                            format_bytes_mb(Some(b.heap_bytes), false),
                            b.heap_pct,
                            format_bytes_mb(Some(b.non_heap_bytes), false),
                            b.overhead_pct,
                            gfx.label,
                            gfx.value,
                        ),
                        None if trimmed => {
                            "Live heap exceeds resident working set (pages trimmed/paged out)"
                                .to_owned()
                        }
                        None => format!(
                            "{} composition · {} ({}) reported separately",
                            pm.label, gfx.label, gfx.value
                        ),
                    };
                    let comp_bar = el()
                        .key([key_prefix, "-msplit"].concat())
                        .w_full()
                        .h(6.0)
                        .radius(3.0)
                        .clip_rounded(3.0)
                        .fill(theme.bg_base)
                        .shrink_by(0.0)
                        .help(comp_tip)
                        .help_delay(0.0)
                        .help_side(Side::Top)
                        .shape_with(move |size, _| {
                            build_composition_bar_shape(size, heap_frac, trimmed, &comp_theme)
                        });

                    let mut heap_val = format_bytes_mb(heap_u64, false);
                    if bd.is_none() && trimmed {
                        heap_val.push('*');
                    }
                    let native_bytes = bd
                        .map(|b| b.non_heap_bytes)
                        .or_else(|| if heap_u64.is_none() { pm.bytes } else { None });
                    let native_val = format_bytes_mb(native_bytes, false);
                    let heap_tip = match bd {
                        Some(b) => format!(
                            "Live Rust heap · {} ({}% of {})",
                            format_bytes_mb(Some(b.heap_bytes), false),
                            b.heap_pct,
                            pm.label
                        ),
                        None if trimmed => {
                            "Live Rust heap · exceeds resident working set (pages trimmed/paged out)"
                                .to_owned()
                        }
                        None => "Live Rust heap".to_owned(),
                    };
                    let native_tip = match bd {
                        Some(b) => format!(
                            "Non-heap private memory · {} ({}% — allocator pages, driver, stacks)",
                            format_bytes_mb(Some(b.non_heap_bytes), false),
                            b.overhead_pct
                        ),
                        None => {
                            "Non-heap private memory (allocator pages, driver, stacks)".to_owned()
                        }
                    };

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
                        .child(ltr(heap_val, typo::ROW_VALUE, theme.text_chrome));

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
                                        .shape_with(move |size, _| {
                                            build_hatch_swatch_shape(size, surf2, hatch)
                                        }),
                                )
                                .child(ltr("Native", typo::ROW_LABEL_NARROW, theme.text_faint)),
                        )
                        .child(ltr(native_val, typo::ROW_VALUE, theme.text_muted));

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
        let foot_ver = (pm, rest_drop, slope_mb.is_some(), slope_key, *theme);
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
                let left = row()
                    .key([key_prefix, "-mf-l"].concat())
                    .gap(4.0)
                    .items_center()
                    .shrink_by(0.0)
                    .help(tip.clone())
                    .help_delay(0.0)
                    .help_side(Side::Top)
                    .child(ltr(f.left_label, typo::MICRO, theme.text_faint))
                    .child(ltr(f.left_value, typo::META_MED, theme.text_muted));
                let right = row()
                    .key([key_prefix, "-mf-r"].concat())
                    .gap(4.0)
                    .items_center()
                    .shrink_by(0.0)
                    .help(tip)
                    .help_delay(0.0)
                    .help_side(Side::Top)
                    .child(ltr(f.right_label, typo::MICRO, theme.text_faint))
                    .child(ltr(f.right_value, typo::META, theme.text_muted));
                r = r.child(left).child(right);
            } else {
                r = r.child(ltr("—", typo::MICRO, theme.text_faint));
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
            typo::ROW_VALUE,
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
        .help("UI frame allocation rate · Mean Rust heap allocated per drawn frame (> 100 KB/f amber)")
        .help_delay(0.0)
        .help_side(Side::Top)
        .child(ltr("Alloc", typo::ROW_LABEL_NARROW, theme.text_faint))
        .child(ltr(
            alloc_str.to_owned(),
            typo::ROW_VALUE,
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
