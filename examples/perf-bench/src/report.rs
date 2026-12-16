//! Timing, allocation, JSON scorecard, and side-by-side Markdown comparison reporting.

use std::fmt::Write as _;
use std::path::Path;

use procwatch::alloc::{live_bytes, thread_traffic};
use rune_json::Value;

pub(crate) const SCHEMA: &str = "rune.bench.v1";

#[derive(Clone, Debug)]
pub(crate) struct BenchResult {
    pub name: &'static str,
    pub category: &'static str,
    pub unit: &'static str,
    pub runs: usize,
    pub ops_per_run: usize,
    pub median_ns: f64,
    pub p95_ns: f64,
    pub min_ns: f64,
    pub mean_ns: f64,
    pub allocs: f64,
    pub alloc_bytes: f64,
    pub heap_live_bytes: i64,
    pub notes: String,
}

#[derive(Clone, Debug)]
pub(crate) struct BaselineRow {
    pub name: String,
    pub unit: String,
    pub median_ns: f64,
    pub allocs: f64,
    pub alloc_bytes: f64,
    pub heap_live_bytes: i64,
}

#[derive(Clone, Debug)]
pub(crate) struct Scorecard {
    pub git_rev: &'static str,
    pub platform: String,
    pub profile: &'static str,
    pub results: Vec<BenchResult>,
}

/// Runs `warmup` unmeasured iterations followed by `runs` measured iterations, returning median,
/// p95, min, and mean wall time per operation (`ops_per_run`), per-op allocation counts and bytes,
/// and steady-state process live heap bytes.
pub(crate) fn measure(
    name: &'static str,
    category: &'static str,
    unit: &'static str,
    warmup: usize,
    runs: usize,
    ops_per_run: usize,
    mut step: impl FnMut(usize),
    notes: String,
) -> BenchResult {
    let runs = runs.max(1);
    let ops = ops_per_run.max(1);
    for i in 0..warmup {
        step(i);
    }
    let mut samples_ns = Vec::with_capacity(runs);
    let mut allocs_total: u64 = 0;
    let mut bytes_total: u64 = 0;
    for i in 0..runs {
        let traffic0 = thread_traffic().unwrap_or_default();
        let start = rune::time::now();
        step(warmup + i);
        let elapsed_ns = start.elapsed().as_secs_f64() * 1e9;
        let traffic1 = thread_traffic().unwrap_or_default();
        let delta = traffic1.delta_since(traffic0);
        samples_ns.push(elapsed_ns / ops as f64);
        allocs_total = allocs_total.saturating_add(delta.requests);
        bytes_total = bytes_total.saturating_add(delta.bytes);
    }
    let heap_live_bytes = live_bytes().unwrap_or(0);
    samples_ns.sort_unstable_by(f64::total_cmp);
    let median_ns = percentile_sorted(&samples_ns, 0.50);
    let p95_ns = percentile_sorted(&samples_ns, 0.95);
    let min_ns = samples_ns[0];
    let mean_ns = samples_ns.iter().sum::<f64>() / samples_ns.len() as f64;
    let denom = (runs * ops) as f64;
    BenchResult {
        name,
        category,
        unit,
        runs,
        ops_per_run: ops,
        median_ns,
        p95_ns,
        min_ns,
        mean_ns,
        allocs: allocs_total as f64 / denom,
        alloc_bytes: bytes_total as f64 / denom,
        heap_live_bytes,
        notes,
    }
}

fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    if (p - 0.5).abs() < f64::EPSILON && sorted.len() % 2 == 0 {
        let hi = sorted.len() / 2;
        return (sorted[hi - 1] + sorted[hi]) * 0.5;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

pub(crate) fn value_in_unit(ns: f64, unit: &str) -> f64 {
    match unit {
        "ms" => ns / 1e6,
        "us" => ns / 1e3,
        _ => ns,
    }
}

pub(crate) fn format_time(ns: f64, unit: &str) -> String {
    let v = value_in_unit(ns, unit);
    match unit {
        "ms" => format!("{v:.3} ms"),
        "us" => format!("{v:.2} µs"),
        _ => format!("{v:.1} ns"),
    }
}

pub(crate) fn format_bytes(bytes: f64) -> String {
    let abs = bytes.abs();
    if abs >= 1024.0 * 1024.0 {
        format!("{:.2} MiB", bytes / (1024.0 * 1024.0))
    } else if abs >= 1024.0 {
        format!("{:.1} KiB", bytes / 1024.0)
    } else {
        format!("{bytes:.0} B")
    }
}

pub(crate) fn format_delta_bytes(delta: f64) -> String {
    if delta.abs() < 0.5 {
        return "0 B".into();
    }
    let sign = if delta > 0.0 { "+" } else { "-" };
    format!("{sign}{}", format_bytes(delta.abs()))
}

pub(crate) const fn build_git_rev() -> &'static str {
    match option_env!("RUNE_BENCH_GIT_REV") {
        Some(rev) if !rev.is_empty() => rev,
        _ => "unknown",
    }
}

pub(crate) fn platform_label() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

pub(crate) const fn build_profile() -> &'static str {
    match option_env!("RUNE_BENCH_PROFILE") {
        Some(profile) if !profile.is_empty() => profile,
        _ if cfg!(debug_assertions) => "debug",
        _ => "release",
    }
}

fn json_f64(value: f64) -> Value {
    if value.is_finite() {
        Value::Float(value)
    } else {
        Value::Null
    }
}

pub(crate) fn to_json_value(card: &Scorecard) -> Value {
    let rows: Vec<Value> = card
        .results
        .iter()
        .map(|r| {
            let mut obj = vec![
                ("name".into(), Value::from(r.name)),
                ("category".into(), Value::from(r.category)),
                ("unit".into(), Value::from(r.unit)),
                ("runs".into(), Value::from(r.runs as u64)),
                ("opsPerRun".into(), Value::from(r.ops_per_run as u64)),
                ("medianNs".into(), json_f64(r.median_ns)),
                ("p95Ns".into(), json_f64(r.p95_ns)),
                ("minNs".into(), json_f64(r.min_ns)),
                ("meanNs".into(), json_f64(r.mean_ns)),
                ("median".into(), json_f64(value_in_unit(r.median_ns, r.unit))),
                ("p95".into(), json_f64(value_in_unit(r.p95_ns, r.unit))),
                ("allocs".into(), json_f64(r.allocs)),
                ("allocBytes".into(), json_f64(r.alloc_bytes)),
                ("heapLiveBytes".into(), Value::from(r.heap_live_bytes)),
            ];
            if !r.notes.is_empty() {
                obj.push(("notes".into(), Value::from(r.notes.as_str())));
            }
            Value::Object(obj)
        })
        .collect();
    Value::Object(vec![
        ("schema".into(), Value::from(SCHEMA)),
        ("gitRev".into(), Value::from(card.git_rev)),
        ("binaryRev".into(), Value::from(card.git_rev)),
        ("platform".into(), Value::from(card.platform.as_str())),
        ("profile".into(), Value::from(card.profile)),
        ("binaryProfile".into(), Value::from(card.profile)),
        ("results".into(), Value::Array(rows)),
    ])
}

pub(crate) fn load_baseline(path: &Path) -> Result<Vec<BaselineRow>, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read baseline {}: {e}", path.display()))?;
    let val = rune_json::parse_owned(&raw)
        .map_err(|e| format!("failed to parse baseline JSON {}: {e}", path.display()))?;
    let items = val
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("baseline {} missing 'results' array", path.display()))?;
    let mut rows = Vec::with_capacity(items.len());
    for item in items {
        let Some(name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        let unit = item
            .get("unit")
            .and_then(Value::as_str)
            .unwrap_or("ms")
            .to_string();
        let median_ns = item
            .get("medianNs")
            .and_then(Value::as_f64)
            .or_else(|| {
                item.get("median")
                    .and_then(Value::as_f64)
                    .map(|v| match unit.as_str() {
                        "ms" => v * 1e6,
                        "us" => v * 1e3,
                        _ => v,
                    })
            })
            .unwrap_or(0.0);
        let allocs = item.get("allocs").and_then(Value::as_f64).unwrap_or(0.0);
        let alloc_bytes = item
            .get("allocBytes")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let heap_live_bytes = item
            .get("heapLiveBytes")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        rows.push(BaselineRow {
            name: name.to_string(),
            unit,
            median_ns,
            allocs,
            alloc_bytes,
            heap_live_bytes,
        });
    }
    Ok(rows)
}

pub(crate) fn render_table(card: &Scorecard) -> String {
    let mut out = String::new();
    writeln!(
        out,
        "Rune perf-bench ({}, rev {}, profile {})",
        card.platform, card.git_rev, card.profile
    )
    .ok();
    writeln!(
        out,
        "| Benchmark | Median | p95 | Allocs/op | Alloc bytes/op | Live heap | Runs |"
    )
    .ok();
    writeln!(out, "| --- | ---: | ---: | ---: | ---: | ---: | ---: |").ok();
    for r in &card.results {
        writeln!(
            out,
            "| `{}` | {} | {} | {:.1} | {} | {} | {} |",
            r.name,
            format_time(r.median_ns, r.unit),
            format_time(r.p95_ns, r.unit),
            r.allocs,
            format_bytes(r.alloc_bytes),
            format_bytes(r.heap_live_bytes as f64),
            r.runs,
        )
        .ok();
    }
    out
}

pub(crate) fn render_comparison(card: &Scorecard, baseline: &[BaselineRow]) -> String {
    let mut out = String::new();
    writeln!(
        out,
        "Rune perf-bench comparison ({}, rev {}, profile {})",
        card.platform, card.git_rev, card.profile
    )
    .ok();
    writeln!(
        out,
        "| Benchmark | Baseline | Candidate | Speedup | Alloc Δ | Heap Δ |"
    )
    .ok();
    writeln!(out, "| --- | ---: | ---: | ---: | ---: | ---: |").ok();
    for r in &card.results {
        if let Some(b) = baseline.iter().find(|row| row.name == r.name) {
            let unit = if b.unit.is_empty() {
                r.unit
            } else {
                b.unit.as_str()
            };
            let speedup = if r.median_ns > 0.0 {
                format!("{:.2}x", b.median_ns / r.median_ns)
            } else {
                "n/a".into()
            };
            let alloc_delta = r.allocs - b.allocs;
            let bytes_delta = r.alloc_bytes - b.alloc_bytes;
            let heap_delta = (r.heap_live_bytes - b.heap_live_bytes) as f64;
            let alloc_col = format!("{alloc_delta:+.1} ({})", format_delta_bytes(bytes_delta));
            writeln!(
                out,
                "| `{}` | {} | {} | {} | {} | {} |",
                r.name,
                format_time(b.median_ns, unit),
                format_time(r.median_ns, unit),
                speedup,
                alloc_col,
                format_delta_bytes(heap_delta),
            )
            .ok();
        } else {
            writeln!(
                out,
                "| `{}` | — | {} | new | {:.1} ({}) | {} |",
                r.name,
                format_time(r.median_ns, r.unit),
                r.allocs,
                format_bytes(r.alloc_bytes),
                format_bytes(r.heap_live_bytes as f64),
            )
            .ok();
        }
    }
    out
}
